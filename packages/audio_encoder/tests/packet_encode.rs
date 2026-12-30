#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "aac", feature = "opus"))]
//! Encoders that emit packets for a muxer: packet timing, trims, configuration bytes, and
//! what the packets decode to.

use std::io::Cursor;

use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{DemuxedTrack, SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_encoder::pipeline::{
    AacPacketEncoder, OpusPacketEncoder,
    opus::{OpusEncoder, OpusSettings},
    packet_encoder,
};
use moosicbox_audio_pipeline::{
    Chain, CodecPrivate, Data, EncodedPacket, ErrorKind, FormatInfo, Item, Processor, SeekTarget,
    StreamEvent,
    models::{
        AudioCodecConfig, ChannelLayout, ChannelMask, Codec, Epoch, Format, MediaPos, OutputFormat,
        PacketFormat, PortKind, RateControl, SampleFormat, StreamSpec,
    },
    nodes::{CaptureSink, MemoryPacketSource, MemorySource},
};
use moosicbox_ogg_opus::{OggOpusReader, OggOpusWriter, OpusHead, OpusTags};
use symphonia::core::{
    codecs::{
        CodecParameters,
        audio::{AudioCodecParameters, well_known::CODEC_ID_AAC},
    },
    formats::{Track, probe::Hint},
};

/// A sweep in every channel, each with its own level and pace, so that a shift by a frame
/// or a swapped channel shows.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn planes(channels: usize, frames: usize, rate: u32) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|channel| {
            let level = 0.1 * (channel + 1) as f64;
            // An LFE codes only the lowest frequencies.
            let (start, slope) = if channel == 3 {
                (40.0, 0.0)
            } else {
                (200.0 + 50.0 * channel as f64, 900.0)
            };
            (0..frames)
                .map(|i| {
                    let t = i as f64 / f64::from(rate);
                    let phase = std::f64::consts::TAU * (slope * t).mul_add(t, start * t);
                    (level * phase.sin()) as f32
                })
                .collect()
        })
        .collect()
}

struct Encoded {
    format: PacketFormat,
    config: AudioCodecConfig,
    packets: Vec<EncodedPacket>,
}

/// The packets and their announced format, checking that there is one format and one end.
fn encoded(items: Vec<Item>) -> Encoded {
    let mut format = None;
    let mut packets = vec![];
    let mut ends = 0;
    for item in items {
        match item {
            Item::Event(StreamEvent::Format(info)) => {
                assert!(format.is_none(), "one format");
                let config = info
                    .private
                    .as_ref()
                    .and_then(|private| private.downcast_ref::<AudioCodecConfig>())
                    .expect("the codec's configuration")
                    .clone();
                let Format::Packets(packet_format) = info.format else {
                    panic!("{info:?}");
                };
                format = Some((packet_format, config));
            }
            Item::Event(StreamEvent::EndOfStream) => ends += 1,
            Item::Data(Data::Packet(packet)) => {
                assert_eq!(ends, 0, "packets after the end");
                packets.push(packet);
            }
            _ => {}
        }
    }
    assert_eq!(ends, 1);
    let (format, config) = format.expect("a format");
    Encoded {
        format,
        config,
        packets,
    }
}

fn encode(
    encoder: Box<dyn Processor>,
    spec: StreamSpec,
    planes: Vec<Vec<f32>>,
    block: usize,
) -> Encoded {
    let source = MemorySource::new(spec, planes)
        .unwrap()
        .with_block_frames(block);
    let mut chain = Chain::new(source);
    chain.push_boxed(encoder);
    let (sink, captured) = CaptureSink::new(PortKind::Packets);
    let mut segment = chain.into_segment(sink).unwrap();
    segment.run_to_end().unwrap();
    encoded(captured.take())
}

fn opus(settings: OpusSettings) -> Box<dyn Processor> {
    Box::new(OpusPacketEncoder::new(settings))
}

const fn spec(rate: u32, channels: ChannelLayout) -> StreamSpec {
    StreamSpec::new(rate, channels, SampleFormat::F32)
}

/// Checks that packets follow each other without gaps and hold exactly `frames` frames.
fn assert_timing(encoded: &Encoded, frames: u64) {
    let duration = encoded.format.frames_per_packet.unwrap();
    let mut audible = 0;
    for (index, packet) in encoded.packets.iter().enumerate() {
        assert_eq!(packet.duration, duration, "packet {index}");
        assert_eq!(packet.pts.rate().get(), encoded.format.spec.sample_rate);
        assert!(packet.keyframe);
        assert!(packet.trim_start + packet.trim_end <= duration);
        // What is trimmed from the start is before zero.
        assert_eq!(packet.pts.frames(), audible, "packet {index}");
        audible += u64::from(duration - packet.trim_start - packet.trim_end);
        if index + 1 < encoded.packets.len() {
            assert_eq!(packet.trim_end, 0, "only the last packet is padded");
        }
    }
    assert_eq!(audible, frames);
}

/// Decodes Opus packets by framing them as Ogg.
fn decode_opus(encoded: &Encoded, frames: u64) -> (StreamSpec, Vec<Vec<f32>>) {
    let head = OpusHead::parse(encoded.config.bytes()).unwrap();
    let tags = OpusTags {
        vendor: b"test".to_vec(),
        comments: vec![],
    };
    let mut writer = OggOpusWriter::new(Vec::new(), head, &tags, 1).unwrap();
    for packet in &encoded.packets {
        writer.write_packet(&packet.data).unwrap();
    }
    let bytes = writer.finish(frames).unwrap();
    let mut hint = Hint::new();
    hint.with_extension("opus");
    decode(Chain::new(SymphoniaDemuxer::new(
        Box::new(Cursor::new(bytes)),
        hint,
    )))
}

/// Decodes AAC packets as a demuxer would hand them over. Symphonia's AAC decoder leaves
/// the trimming to its caller.
fn decode_aac(encoded: &Encoded) -> (StreamSpec, Vec<Vec<f32>>) {
    let mut params = AudioCodecParameters::new();
    params
        .for_codec(CODEC_ID_AAC)
        .with_sample_rate(encoded.format.spec.sample_rate)
        .with_extra_data(encoded.config.bytes().to_vec().into_boxed_slice());
    let mut track = Track::new(0);
    track.with_codec_params(CodecParameters::Audio(params));
    let format = FormatInfo::new(Format::Packets(encoded.format.clone()))
        .with_private(CodecPrivate::new(DemuxedTrack { track }));
    let (spec, planes) = decode(Chain::new(
        MemoryPacketSource::new(format, encoded.packets.clone()).unwrap(),
    ));
    let sum = |trim: fn(&EncodedPacket) -> u32| -> usize {
        encoded.packets.iter().map(|p| trim(p) as usize).sum()
    };
    let (start, end) = (sum(|p| p.trim_start), sum(|p| p.trim_end));
    let planes = planes
        .into_iter()
        .map(|plane| plane[start..plane.len() - end].to_vec())
        .collect();
    (spec, planes)
}

fn decode(mut chain: Chain) -> (StreamSpec, Vec<Vec<f32>>) {
    let mut options = DecodeOptions::default();
    options.decoder.gapless = true;
    chain.push(SymphoniaDecoder::new(options));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let mut spec = None;
    let mut planes: Vec<Vec<f32>> = vec![];
    for item in captured.take() {
        if let Item::Data(Data::Pcm(block)) = item {
            spec = Some(*block.spec());
            planes.resize_with(block.channels(), Vec::new);
            for (plane, samples) in planes.iter_mut().zip(block.planes()) {
                plane.extend_from_slice(samples);
            }
        }
    }
    (spec.unwrap(), planes)
}

/// Signal over error, in dB, of `decoded` shifted by `lag` frames against `input`.
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn snr(input: &[f32], decoded: &[f32], lag: isize) -> f64 {
    let (mut signal, mut error) = (0.0, 0.0);
    for (index, sample) in input.iter().enumerate().skip(64).take(input.len() - 128) {
        let other = decoded[(index as isize + lag) as usize];
        signal += f64::from(*sample).powi(2);
        error += f64::from(sample - other).powi(2);
    }
    10.0 * (signal / error).log10()
}

/// Checks that every channel decoded in place, not a frame early or late.
fn assert_aligned(input: &[Vec<f32>], decoded: &[Vec<f32>], floor: f64) {
    assert_eq!(input.len(), decoded.len());
    for (channel, (input, decoded)) in input.iter().zip(decoded).enumerate() {
        assert_eq!(input.len(), decoded.len(), "channel {channel}");
        let exact = snr(input, decoded, 0);
        if channel == 3 {
            // An LFE gets few bits, and three frames are nothing at its pitch.
            assert!(exact > floor / 2.0, "LFE: {exact} dB");
            continue;
        }
        assert!(exact > floor, "channel {channel}: {exact} dB");
        for lag in [-3, -2, -1, 1, 2, 3] {
            let shifted = snr(input, decoded, lag);
            assert!(
                exact > shifted,
                "channel {channel}: {exact} dB, but {shifted} dB shifted by {lag}"
            );
        }
    }
}

#[test]
fn opus_packets_are_those_of_the_ogg_stream() {
    let layouts = [
        ChannelLayout::Mono,
        ChannelLayout::Stereo,
        ChannelLayout::Surround5_1,
    ];
    for layout in layouts {
        for (frame_tenths_ms, frames) in [(200, 9_601), (200, 48_000), (100, 4_800), (25, 1_000)] {
            let settings = OpusSettings {
                frame_tenths_ms,
                ..OpusSettings::default()
            };
            let input = planes(usize::from(layout.count()), frames, 48_000);
            let encoded = encode(opus(settings), spec(48_000, layout), input.clone(), 1_000);
            assert_eq!(
                encoded.format,
                PacketFormat {
                    codec: Codec::Opus,
                    spec: spec(48_000, layout),
                    frames_per_packet: Some(frame_tenths_ms * 48 / 10),
                }
            );
            assert_timing(&encoded, frames as u64);

            let mut chain = Chain::new(
                MemorySource::new(spec(48_000, layout), input)
                    .unwrap()
                    .with_block_frames(777),
            );
            chain.push(OpusEncoder::new(settings.output_format()));
            let (sink, captured) = CaptureSink::new(PortKind::Bytes);
            chain.into_segment(sink).unwrap().run_to_end().unwrap();
            let mut reader = OggOpusReader::new(Cursor::new(captured.take_bytes())).unwrap();
            assert_eq!(
                encoded.config,
                AudioCodecConfig::OpusHead(reader.head().encode().unwrap())
            );
            for packet in &encoded.packets {
                let ogg = reader.next_packet().unwrap().expect("as many packets");
                assert_eq!(packet.data, ogg.data);
                assert_eq!(
                    (packet.duration, packet.trim_start, packet.trim_end),
                    (ogg.duration, ogg.trim_start, ogg.trim_end)
                );
            }
            assert!(reader.next_packet().unwrap().is_none());
        }
    }
}

#[test]
fn opus_head_states_the_exact_pre_skip() {
    let encoded = encode(
        opus(OpusSettings::default()),
        spec(48_000, ChannelLayout::Stereo),
        planes(2, 4_800, 48_000),
        960,
    );
    // Version 1, 2 channels, 120 frames (2.5 ms, CELT's lookahead), 48 kHz, no gain,
    // family 0.
    let mut expected = b"OpusHead\x01\x02".to_vec();
    expected.extend(120u16.to_le_bytes());
    expected.extend(48_000u32.to_le_bytes());
    expected.extend([0, 0, 0]);
    assert_eq!(encoded.config.bytes(), expected);
    assert_eq!(encoded.packets[0].trim_start, 120);

    let encoded = encode(
        opus(OpusSettings::default()),
        spec(48_000, ChannelLayout::Surround5_1),
        planes(6, 4_800, 48_000),
        960,
    );
    let mut expected = b"OpusHead\x01\x06".to_vec();
    expected.extend(120u16.to_le_bytes());
    expected.extend(48_000u32.to_le_bytes());
    // Family 1: 4 streams, 2 coupled, in Vorbis order.
    expected.extend([0, 0, 1, 4, 2, 0, 4, 1, 2, 3, 5]);
    assert_eq!(encoded.config.bytes(), expected);
}

#[test]
fn opus_decodes_in_place_without_a_frame_of_shift() {
    for (layout, bitrate) in [
        (ChannelLayout::Stereo, 128_000),
        (ChannelLayout::Surround5_1, 256_000),
    ] {
        let input = planes(usize::from(layout.count()), 24_000, 48_000);
        let settings = OpusSettings {
            bitrate: Some(bitrate),
            ..OpusSettings::default()
        };
        let encoded = encode(opus(settings), spec(48_000, layout), input.clone(), 1_024);
        let bytes: usize = encoded.packets.iter().map(|p| p.data.len()).sum();
        let expected = bitrate as usize / 8 / 50 * encoded.packets.len();
        assert!(
            bytes.abs_diff(expected) < expected / 20,
            "{bytes} bytes for {expected}"
        );
        let (decoded_spec, decoded) = decode_opus(&encoded, 24_000);
        assert_eq!(decoded_spec.channels, layout);
        assert_aligned(&input, &decoded, 15.0);
    }
}

#[test]
fn opus_converts_rates_and_layouts_it_has_no_order_for() {
    // 44.1 kHz 3.1: resampled, and coded as 5.1 so that nothing is lost.
    let layout = ChannelLayout::from_mask(ChannelMask::SURROUND_3_0 | ChannelMask::LFE);
    let encoded = encode(
        opus(OpusSettings::default()),
        spec(44_100, layout),
        planes(4, 44_100, 44_100),
        1_024,
    );
    assert_eq!(
        encoded.format.spec,
        spec(48_000, ChannelLayout::Surround5_1)
    );
    assert_timing(&encoded, 48_000);
    // 5.0 has one.
    let layout = ChannelLayout::from_mask(ChannelMask::SURROUND_5_0);
    let input = planes(5, 24_000, 48_000);
    let encoded = encode(
        opus(OpusSettings::default()),
        spec(48_000, layout),
        input.clone(),
        1_024,
    );
    assert_eq!(encoded.format.spec.channels, layout);
    let (decoded_spec, decoded) = decode_opus(&encoded, 24_000);
    assert_eq!(decoded_spec.channels, layout);
    for (channel, (input, decoded)) in input.iter().zip(&decoded).enumerate() {
        let snr = snr(input, decoded, 0);
        assert!(snr > 15.0, "channel {channel}: {snr} dB");
    }
}

#[test]
fn aac_units_hold_exactly_the_input() {
    for (rate, frames) in [(48_000, 24_000), (44_100, 22_051), (48_000, 700)] {
        for layout in [ChannelLayout::Mono, ChannelLayout::Stereo] {
            let channels = usize::from(layout.count());
            let input = planes(channels, frames, rate);
            let encoded = encode(
                Box::new(AacPacketEncoder::new(Some(128_000))),
                spec(rate, layout),
                input.clone(),
                1_000,
            );
            assert_eq!(encoded.format.codec, Codec::Aac);
            assert_eq!(encoded.format.frames_per_packet, Some(1_024));
            let index = if rate == 48_000 { 3u16 } else { 4 };
            let config = 2 << 11 | index << 7 | layout.count() << 3;
            assert_eq!(
                encoded.config,
                AudioCodecConfig::AudioSpecificConfig(config.to_be_bytes().to_vec())
            );
            assert_timing(&encoded, frames as u64);
            // Two units of encoder delay.
            let trims: Vec<_> = encoded.packets.iter().map(|p| p.trim_start).collect();
            assert_eq!(&trims[..3], [1_024, 1_024, 0]);

            let (decoded_spec, decoded) = decode_aac(&encoded);
            assert_eq!(decoded_spec.channels, layout);
            assert_aligned(&input, &decoded, 15.0);
        }
    }
}

#[test]
fn seeks_start_over_at_the_new_position() {
    for (encoder, duration) in [
        (opus(OpusSettings::default()), 960),
        (
            Box::new(AacPacketEncoder::new(None)) as Box<dyn Processor>,
            1_024,
        ),
    ] {
        let source = MemorySource::new(
            spec(48_000, ChannelLayout::Stereo),
            planes(2, 96_000, 48_000),
        )
        .unwrap();
        let mut chain = Chain::new(source);
        chain.push_boxed(encoder);
        let (sink, captured) = CaptureSink::new(PortKind::Packets);
        let mut segment = chain.into_segment(sink).unwrap();
        for _ in 0..10 {
            segment.step().unwrap();
        }
        let before = captured.take();
        assert!(before.len() > 5);
        let target = MediaPos::new(48_000, std::num::NonZeroU32::new(48_000).unwrap());
        segment
            .seek(SeekTarget::Position(target), Epoch(1))
            .unwrap();
        segment.run_to_end().unwrap();
        let packets: Vec<_> = captured
            .take()
            .into_iter()
            .filter_map(|item| match item {
                Item::Data(Data::Packet(packet)) => Some(packet),
                _ => None,
            })
            .collect();
        let mut audible = 0;
        for (index, packet) in packets.iter().enumerate() {
            assert_eq!(packet.epoch, Epoch(1));
            assert_eq!(packet.duration, duration);
            assert_eq!(
                packet.pts.frames(),
                packets[0].pts.frames() + index as u64 * u64::from(duration)
            );
            if packet.trim_start < duration {
                assert_eq!(
                    packet.pts.frames() + u64::from(packet.trim_start),
                    48_000 + audible
                );
            }
            audible += u64::from(duration - packet.trim_start - packet.trim_end);
        }
        assert_eq!(audible, 48_000);
    }
}

#[test]
fn nothing_in_is_nothing_out() {
    for encoder in [
        opus(OpusSettings::default()),
        Box::new(AacPacketEncoder::new(None)),
    ] {
        let encoded = encode(
            encoder,
            spec(48_000, ChannelLayout::Stereo),
            vec![vec![], vec![]],
            960,
        );
        assert_eq!(encoded.packets.len(), 0);
    }
}

#[test]
fn packet_encoders_are_built_from_output_formats() {
    for codec in [Codec::Aac, Codec::Opus] {
        let mut format = OutputFormat::new(codec);
        format.params.rate_control = Some(RateControl::ConstantBitrate {
            bits_per_second: 96_000,
        });
        let encoded = encode(
            packet_encoder(&format).unwrap(),
            spec(48_000, ChannelLayout::Stereo),
            planes(2, 48_000, 48_000),
            1_024,
        );
        assert_eq!(
            (encoded.format.codec, encoded.config.codec()),
            (codec, codec)
        );
        let bytes: usize = encoded.packets.iter().map(|p| p.data.len()).sum();
        assert!((11_000..13_500).contains(&bytes), "{codec:?}: {bytes}");
    }
    let error = packet_encoder(&OutputFormat::new(Codec::Flac))
        .err()
        .unwrap();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    let mut format = OutputFormat::new(Codec::Opus);
    format.params.extras.insert("mode".into(), "vinyl".into());
    assert!(packet_encoder(&format).is_err());
}

#[test]
fn audio_that_is_not_a_number_is_an_error() {
    let mut input = planes(2, 960, 48_000);
    input[1][100] = f32::NAN;
    let source = MemorySource::new(spec(48_000, ChannelLayout::Stereo), input).unwrap();
    let mut chain = Chain::new(source);
    chain.push_boxed(opus(OpusSettings::default()));
    let (sink, _captured) = CaptureSink::new(PortKind::Packets);
    let error = chain.into_segment(sink).unwrap().run_to_end().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Encode);
}

/// How far the sound around a splice is from the source's, and how far without preparing the
/// streams for it.
fn splice_error(channels: ChannelLayout, prepared: bool) -> f64 {
    const PACKET: usize = 960;
    /// Packets before the splice that the second encoder starts with.
    const EARLY: usize = 8;
    let settings = OpusSettings {
        bitrate: Some(80_000 * u32::from(channels.count())),
        ..OpusSettings::from_format(&OutputFormat::new(Codec::Opus)).unwrap()
    };
    let spec = spec(48_000, channels);
    let source = planes(channels.count().into(), PACKET * 150, 48_000);
    let encoder = |splice: usize| {
        let encoder = OpusPacketEncoder::new(settings);
        Box::new(if prepared {
            encoder.with_splices([splice as u64])
        } else {
            encoder
        })
    };
    let mut worst = 0.0f64;
    for splice in [50, 75, 100] {
        let mut whole = encode(encoder(splice), spec, source.clone(), PACKET);
        let from = splice - EARLY;
        let late = source.iter().map(|x| x[from * PACKET..].to_vec()).collect();
        let late = encode(encoder(EARLY), spec, late, PACKET);
        whole.packets.truncate(splice);
        whole.packets.extend_from_slice(&late.packets[EARLY..]);
        let (_, sound) = decode_opus(&whole, (PACKET * 150) as u64);
        for (channel, (plane, source)) in sound.iter().zip(&source).enumerate() {
            // The LFE is coded coarsely everywhere.
            if channel == 3 {
                continue;
            }
            // Packet `splice` is heard from the pre-skip before its place on.
            for start in (splice * PACKET - 480..(splice + 4) * PACKET).step_by(120) {
                let sum: f64 = (start..start + 120)
                    .map(|i| f64::from(plane[i] - source[i]).powi(2))
                    .sum();
                let level = 0.1 * (f64::from(u32::try_from(channel).unwrap()) + 1.0);
                worst = worst.max((sum / 120.0).sqrt() / level);
            }
        }
    }
    worst
}

#[test]
fn opus_streams_prepared_for_it_join_without_a_sound() {
    for channels in [ChannelLayout::Stereo, ChannelLayout::Surround5_1] {
        let (prepared, not) = (splice_error(channels, true), splice_error(channels, false));
        println!("{channels:?}: {prepared} prepared, {not} not");
        assert!(prepared < 0.06, "{channels:?}: {prepared}");
        assert!(not > 2.0 * prepared, "{channels:?}: {not} to {prepared}");
    }
}
