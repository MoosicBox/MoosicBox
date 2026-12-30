//! Sound through the real encoders: decoded again, segments played one after the other are the
//! source's sound, sample for sample in its place.
#![cfg(all(feature = "aac", feature = "opus"))]

mod common;

use std::{f64::consts::TAU, io::Cursor};

use common::{
    Store, id,
    mkv::{self, Block},
    open, plan,
};
use moosicbox_audio_decoder::pipeline::{DemuxedTrack, SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{
    Chain, CodecPrivate, Data, EncodedPacket, FormatInfo, Item, Result,
    models::{
        ChannelLayout, Codec, Epoch, Format, MediaPos, PacketFormat, PortKind, SampleFormat,
        StreamSpec, TrackTag,
    },
    nodes::{
        AudioDecoderFactory, AudioDecoderRegistry, AudioPacketDecoder, CaptureSink, DecodedAudio,
        MemoryPacketSource,
    },
};
use moosicbox_mp4::{InitSegment, SampleEntry};
use moosicbox_ogg_opus::{OggOpusWriter, OpusHead, OpusTags};
use moosicbox_transcode::{
    AudioBackends, Backends, Job, PacketEncoderFactory,
    models::{AudioRendition, AudioRenditionCodec},
};
use pretty_assertions::assert_eq;
use switchy_thread::sync::Arc;
use symphonia::core::{
    codecs::{
        CodecParameters,
        audio::{AudioCodecParameters, well_known::CODEC_ID_AAC},
    },
    formats::{Track, probe::Hint},
};

const SECONDS: u32 = 4;

/// A slow sweep in each channel, at its own pace: any shift shows.
fn sweep(channel: usize, seconds: f64) -> f64 {
    let start = [220.0, 330.0][channel];
    0.4 * (TAU * 150.0_f64.mul_add(seconds * seconds, start * seconds)).sin()
}

/// The sweeps as 16-bit PCM in packets of `frames` samples, at times rounded to milliseconds.
fn pcm(rate: u32, frames: u32) -> Vec<Block> {
    let total = rate * SECONDS;
    (0..total.div_ceil(frames))
        .map(|k| {
            let samples = k * frames..((k + 1) * frames).min(total);
            Block {
                track: 1,
                time: (u64::from(samples.start) * 1_000 + u64::from(rate) / 2) / u64::from(rate),
                key: true,
                data: samples
                    .flat_map(|i| [0, 1].map(|x| sweep(x, f64::from(i) / f64::from(rate))))
                    .flat_map(|x| {
                        #[allow(clippy::cast_possible_truncation)]
                        let sample = (x * 32_767.0).round() as i16;
                        sample.to_le_bytes()
                    })
                    .collect(),
            }
        })
        .collect()
}

struct Pcm16;

impl AudioDecoderFactory for Pcm16 {
    fn name(&self) -> &'static str {
        "pcm16"
    }

    fn supports(&self, format: &PacketFormat) -> bool {
        format.codec == Codec::Pcm(SampleFormat::S16)
    }

    fn open(
        &self,
        format: &PacketFormat,
        _private: Option<&CodecPrivate>,
    ) -> Result<Box<dyn AudioPacketDecoder>> {
        Ok(Box::new(Pcm16Decoder(format.spec)))
    }
}

struct Pcm16Decoder(StreamSpec);

impl AudioPacketDecoder for Pcm16Decoder {
    fn name(&self) -> &'static str {
        "pcm16"
    }

    fn decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()> {
        let channels = usize::from(self.0.channels.count());
        let frames = packet.len() / 2 / channels;
        for (channel, plane) in output.extend(self.0, frames)?.enumerate() {
            for (frame, sample) in plane.iter_mut().enumerate() {
                let at = (frame * channels + channel) * 2;
                *sample = f32::from(i16::from_le_bytes([packet[at], packet[at + 1]])) / 32_768.0;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {}
}

/// The sound a player makes of a rendition's segments.
fn play(store: &Store, name: &str) -> Vec<Vec<f32>> {
    let init = store.inits.lock().unwrap()[&id(name)].data.clone();
    let entry = InitSegment::from_bytes(&init)
        .unwrap()
        .tracks
        .remove(0)
        .entry;
    let packets: Vec<_> = store
        .indices(name)
        .into_iter()
        .flat_map(|index| store.fragment(name, index).tracks.remove(0).samples)
        .map(|sample| (sample.data, sample.duration))
        .collect();
    let mut chain = match entry {
        SampleEntry::Opus(opus) => {
            assert_eq!(opus.pre_skip, 0);
            let head = [
                &b"OpusHead\x01\x02"[..],
                &0u16.to_le_bytes(),
                &48_000u32.to_le_bytes(),
                &[0, 0, 0],
            ]
            .concat();
            let tags = OpusTags {
                vendor: b"test".to_vec(),
                comments: vec![],
            };
            let head = OpusHead::parse(&head).unwrap();
            let mut ogg = OggOpusWriter::new(vec![], head, &tags, 1).unwrap();
            for (packet, _) in &packets {
                ogg.write_packet(packet).unwrap();
            }
            let bytes = ogg.finish(packets.len() as u64 * 960).unwrap();
            let mut hint = Hint::new();
            hint.with_extension("opus");
            Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint))
        }
        SampleEntry::Aac(aac) => {
            let mut params = AudioCodecParameters::new();
            params
                .for_codec(CODEC_ID_AAC)
                .with_sample_rate(48_000)
                .with_extra_data(aac.audio_specific_config.into_boxed_slice());
            let mut track = Track::new(0);
            track.with_codec_params(CodecParameters::Audio(params));
            let format = Format::Packets(PacketFormat {
                codec: Codec::Aac,
                spec: StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32),
                frames_per_packet: Some(1_024),
            });
            let rate = 48_000.try_into().unwrap();
            let packets = (0..)
                .zip(&packets)
                .map(|(k, (data, duration))| EncodedPacket {
                    data: data.clone(),
                    pts: MediaPos::new(k * 1_024, rate),
                    duration: *duration,
                    trim_start: 0,
                    trim_end: 0,
                    keyframe: true,
                    epoch: Epoch::INITIAL,
                    track: TrackTag::default(),
                })
                .collect();
            let format =
                FormatInfo::new(format).with_private(CodecPrivate::new(DemuxedTrack { track }));
            Chain::new(MemoryPacketSource::new(format, packets).unwrap())
        }
        SampleEntry::Video(_) => panic!("not audio"),
    };
    chain.push(SymphoniaDecoder::new(
        moosicbox_audio_decoder::DecodeOptions::default(),
    ));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let mut planes = vec![vec![]; 2];
    for item in captured.take() {
        if let Item::Data(Data::Pcm(block)) = item {
            for (plane, samples) in planes.iter_mut().zip(block.planes()) {
                plane.extend_from_slice(samples);
            }
        }
    }
    planes
}

/// How far `sound` is from the sweep of `channel` from sample `from` on, as a root mean square
/// over 10 ms, if it came `shift` samples late.
fn off(sound: &[f32], channel: usize, from: usize, shift: i32) -> f64 {
    let sum: f64 = (from..from + 480)
        .map(|i| {
            let at = f64::from(i32::try_from(i).unwrap() - shift) / 48_000.0;
            (f64::from(sound[i]) - sweep(channel, at)).powi(2)
        })
        .sum();
    (sum / 480.0).sqrt()
}

#[test]
fn the_sound_is_where_it_was_also_where_segments_meet() {
    for (rate, frames) in [(48_000, 1_536), (44_100, 1_152)] {
        let track = mkv::pcm(1, rate, 2, 16);
        let file = mkv::file(SECONDS * 1_000, &[track], &pcm(rate, frames));
        let title = open(&Arc::new(file)).unwrap();
        let mut plan = plan(&[]);
        plan.audio = [AudioRenditionCodec::Opus, AudioRenditionCodec::Aac]
            .map(|codec| AudioRendition {
                kbps: 160.try_into().unwrap(),
                ..common::audio::rendition(&format!("{codec:?}"), 1, codec)
            })
            .into();
        let backends = Backends {
            audio: AudioBackends {
                decoders: AudioDecoderRegistry::new().with(Pcm16),
                encoders: vec![Arc::new(PacketEncoderFactory)],
            },
            ..Backends::default()
        };
        let make = |segments| {
            let store = Arc::new(Store::default());
            let job = Job::start(&title, &plan, segments, &backends, Arc::clone(&store) as _);
            let summary = job.unwrap().wait();
            assert!(summary.is_complete(), "{summary:?}");
            store
        };
        let whole = make(0..SECONDS.into());
        let resumed = make(2..SECONDS.into());
        for name in ["Opus", "Aac"] {
            for index in 2..u64::from(SECONDS) {
                assert!(
                    resumed.segment(name, index) == whole.segment(name, index),
                    "{name}"
                );
            }
            let sound = play(&whole, name);
            for (channel, plane) in sound.iter().enumerate() {
                assert!(plane.len() >= 48_000 * SECONDS as usize, "{}", plane.len());
                let mut worst = (0.0, 0);
                // Coders need a moment at the title's start, and its end is cut off.
                for from in (4_800..48_000 * SECONDS as usize - 4_800).step_by(240) {
                    let off = off(plane, channel, from, 0);
                    if off > worst.0 {
                        worst = (off, from);
                    }
                }
                println!("{rate} Hz, {name}, {channel}: at most {worst:?} off");
                assert!(worst.0 < 0.02, "{rate} Hz, {name}, {channel}: {worst:?}");
                // A sample earlier or later fits worse, before, at, and after a boundary.
                for from in [60_000, 95_760, 96_240, 130_000] {
                    let here = off(plane, channel, from, 0);
                    assert!(here < off(plane, channel, from, 1), "{name} at {from}");
                    assert!(here < off(plane, channel, from, -1), "{name} at {from}");
                }
            }
        }
    }
}
