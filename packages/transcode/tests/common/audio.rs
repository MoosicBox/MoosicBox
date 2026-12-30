//! Toy audio: tracks whose packets name their samples, and an encoder whose packets show what
//! it was given.

use std::{f64::consts::TAU, num::NonZeroU32};

use moosicbox_audio_pipeline::{
    AudioBlock, Data, Emitter, EncodedPacket, ErrorKind, FormatInfo, Negotiated, PipelineError,
    Processor, Result,
    models::{
        ChannelLayout, Codec, Epoch, Format, MediaPos, NodeDescriptor, NodeKind, PacketFormat,
        PortKind, SampleFormat, StreamSpec, TrackTag,
    },
    node::pcm_spec,
};
use moosicbox_matroska::Track;
use moosicbox_mp4::{AacConfig, OpusConfig, SampleEntry};
use moosicbox_transcode::{
    AudioBackends, AudioDecoder, AudioDecoderFactory, AudioEncoder, AudioEncoderFactory,
    models::{AudioRendition, AudioRenditionCodec},
};
use switchy_thread::sync::Arc;

use super::{id, mkv::Block};

/// A track of the toy codec.
pub const CODEC: &str = "A_TOY";
/// Another one, which nothing decodes.
pub const UNKNOWN: &str = "A_OTHER";

/// How the sound of a decoder that has just started is spoilt.
const SPOILT: f32 = 0.99;

/// A packet that does not decode.
const CORRUPT: u8 = 1;

/// A 300 Hz tone, half as loud and turned around in the second channel.
pub fn sound(rate: u32, channel: usize, sample: i64) -> f32 {
    if sample < 0 {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let turns = (sample * 300 % i64::from(rate)) as f64 / f64::from(rate);
    #[allow(clippy::cast_possible_truncation)]
    let value = (turns * TAU).sin() as f32 * 0.5;
    if channel == 0 { value } else { value * -0.5 }
}

/// `count` packets of `frames` samples of track `track`, the first one `lead` milliseconds
/// into the title, at times rounded to a millisecond.
pub fn packets(track: u8, rate: u32, frames: u32, count: u64, lead: u64) -> Vec<Block> {
    (0..count)
        .map(|k| {
            let start = k * u64::from(frames);
            let rate = u64::from(rate);
            Block {
                track,
                time: lead + (start * 1_000 + rate / 2) / rate,
                key: true,
                data: [&[0][..], &start.to_be_bytes(), &frames.to_be_bytes()].concat(),
            }
        })
        .collect()
}

pub fn corrupt(block: &mut Block) {
    block.data[0] = CORRUPT;
}

pub fn rendition(name: &str, track: u64, codec: AudioRenditionCodec) -> AudioRendition {
    AudioRendition {
        id: id(name),
        track,
        codec,
        layout: ChannelLayout::Stereo,
        kbps: NonZeroU32::new(96).unwrap(),
    }
}

pub fn backends() -> AudioBackends {
    AudioBackends {
        decoders: vec![Arc::new(Toy)],
        encoders: vec![Arc::new(Toy)],
    }
}

/// How many samples the toy encoder's output lags behind.
pub const fn delay(codec: AudioRenditionCodec) -> u32 {
    match codec {
        AudioRenditionCodec::Opus => 312,
        AudioRenditionCodec::Aac => 2_048,
    }
}

/// What the toy encoder tells of a packet: the first samples it was made of.
pub fn first_samples(packet: &[u8]) -> [f32; 2] {
    [0, 4].map(|at| f32::from_be_bytes(packet[at..at + 4].try_into().unwrap()))
}

#[derive(Debug)]
pub struct Toy;

impl AudioDecoderFactory for Toy {
    fn name(&self) -> &'static str {
        "toy"
    }

    fn open(&self, track: &Track) -> Result<Option<AudioDecoder>> {
        if track.codec_id != CODEC {
            return Ok(None);
        }
        let audio = track.audio.as_ref().unwrap();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let spec = StreamSpec::new(
            audio.sample_rate as u32,
            ChannelLayout::from_count(audio.channels.try_into().unwrap()),
            SampleFormat::S16,
        );
        Ok(Some(AudioDecoder {
            node: Box::new(ToyDecoder { spec, fresh: true }),
            input: Format::Packets(PacketFormat {
                codec: Codec::Other,
                spec,
                frames_per_packet: None,
            })
            .into(),
        }))
    }
}

struct ToyDecoder {
    spec: StreamSpec,
    fresh: bool,
}

fn descriptor(name: &str, input: PortKind, output: PortKind) -> NodeDescriptor {
    NodeDescriptor::new(name, NodeKind::Processor, Some(input), Some(output))
}

impl Processor for ToyDecoder {
    fn descriptor(&self) -> NodeDescriptor {
        descriptor("toy_decoder", PortKind::Packets, PortKind::Pcm)
    }

    fn negotiate(&mut self, _input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::Output(Format::Pcm(self.spec).into()))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Packet(packet) = data else {
            panic!("packets only");
        };
        if packet.data[0] == CORRUPT {
            return Err(PipelineError::new(ErrorKind::Decode, "corrupt packet"));
        }
        let start = u64::from_be_bytes(packet.data[1..9].try_into().unwrap());
        let frames = u32::from_be_bytes(packet.data[9..13].try_into().unwrap());
        let fresh = std::mem::take(&mut self.fresh) && start > 0;
        let planes: Vec<Vec<f32>> = (0..usize::from(self.spec.channels.count()))
            .map(|channel| {
                (0..i64::from(frames))
                    .map(|x| x + i64::try_from(start).unwrap())
                    .map(|x| {
                        if fresh {
                            SPOILT
                        } else {
                            sound(self.spec.sample_rate, channel, x)
                        }
                    })
                    .collect()
            })
            .collect();
        out.emit(Data::Pcm(AudioBlock::from_planes(
            self.spec, &planes, packet.pts,
        )))
    }
}

impl AudioEncoderFactory for Toy {
    fn name(&self) -> &'static str {
        "toy"
    }

    fn open(&self, rendition: &AudioRendition) -> Result<Option<AudioEncoder>> {
        let delay = delay(rendition.codec);
        let entry = match rendition.codec {
            AudioRenditionCodec::Opus => {
                SampleEntry::Opus(OpusConfig::stereo(delay.try_into().unwrap()))
            }
            AudioRenditionCodec::Aac => SampleEntry::Aac(AacConfig {
                audio_specific_config: vec![0x11, 0x90],
                channels: 2,
                sample_rate: 48_000,
                bitrate: 96_000,
            }),
        };
        Ok(Some(AudioEncoder {
            node: Box::new(ToyEncoder {
                samples: rendition.codec.packet_samples() as usize,
                held: [vec![], vec![]],
                hash: 0xCBF2_9CE4_8422_2325,
                packets: 0,
            }),
            entry,
            delay,
        }))
    }
}

/// Writes a packet's first samples, then a hash of all it was ever given.
struct ToyEncoder {
    samples: usize,
    held: [Vec<f32>; 2],
    hash: u64,
    packets: u64,
}

impl Processor for ToyEncoder {
    fn descriptor(&self) -> NodeDescriptor {
        descriptor("toy_encoder", PortKind::Pcm, PortKind::Packets)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        assert_eq!(
            (spec.sample_rate, spec.channels),
            (48_000, ChannelLayout::Stereo)
        );
        Ok(Negotiated::Output(
            Format::Packets(PacketFormat {
                codec: Codec::Opus,
                spec,
                frames_per_packet: Some(self.samples.try_into().unwrap()),
            })
            .into(),
        ))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            panic!("sound only");
        };
        for (held, plane) in self.held.iter_mut().zip(block.planes()) {
            held.extend(plane);
        }
        while self.held[0].len() >= self.samples {
            let mut bytes = vec![];
            for held in &mut self.held {
                let packet: Vec<f32> = held.drain(..self.samples).collect();
                bytes.extend(packet[0].to_be_bytes());
                for byte in packet.iter().flat_map(|x| x.to_be_bytes()) {
                    self.hash = (self.hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3);
                }
            }
            bytes.extend(self.hash.to_be_bytes());
            let rate = NonZeroU32::new(48_000).unwrap();
            let duration = u32::try_from(self.samples).unwrap();
            out.emit(Data::Packet(EncodedPacket {
                data: bytes.into(),
                pts: MediaPos::new(self.packets * u64::from(duration), rate),
                duration,
                trim_start: 0,
                trim_end: 0,
                keyframe: true,
                epoch: Epoch::INITIAL,
                track: TrackTag::default(),
            }))?;
            self.packets += 1;
        }
        Ok(())
    }
}
