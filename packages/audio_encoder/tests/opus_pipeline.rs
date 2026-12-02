#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "opus-native")]
//! The pipeline's Opus encoder: coding modes and packet durations from the output
//! format, controls applied at packet boundaries while it runs, and surround input as a
//! multistream whose channels reach the decoder in place.

use std::io::Cursor;

use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_encoder::{
    opus_stream::{
        EncoderControl, EncoderMode, MultistreamLayout, OpusEncodeMode, OpusMultistreamEncodeConfig,
    },
    pipeline::opus::{OpusControls, OpusEncoder, OpusSettings},
};
use moosicbox_audio_pipeline::{
    Chain, Data, Emitter, FormatInfo, Negotiated, Processor, Result,
    models::{ChannelLayout, Format, NodeDescriptor, PortKind, SampleFormat, StreamSpec},
    nodes::{CaptureSink, MemorySource},
    segment::processor_descriptor,
};
use moosicbox_ogg_opus::{OggOpusReader, OpusHead};
use moosicbox_opus_native::Bandwidth;
use symphonia::core::formats::probe::Hint;

/// `channels` planes of `frames` frames; channel `c` is a sine at `200 + 150c` Hz with
/// amplitude `0.1 (c + 1)`, so channels can be told apart after decoding.
fn planes(rate: u32, channels: usize, frames: usize) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|channel| {
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            (0..frames)
                .map(|i| {
                    let t = i as f64 / f64::from(rate);
                    ((std::f64::consts::TAU * (200.0 + 150.0 * channel as f64) * t).sin()
                        * 0.1
                        * (channel as f64 + 1.0)) as f32
                })
                .collect()
        })
        .collect()
}

fn encode(encoder: impl Processor, spec: StreamSpec, frames: usize) -> Vec<u8> {
    encode_through(encoder, spec, frames, None::<Passthrough>)
}

fn encode_through(
    encoder: impl Processor,
    spec: StreamSpec,
    frames: usize,
    before: Option<impl Processor>,
) -> Vec<u8> {
    let source = MemorySource::new(
        spec,
        planes(spec.sample_rate, usize::from(spec.channels.count()), frames),
    )
    .unwrap()
    .with_block_frames(480);
    let mut chain = Chain::new(source);
    if let Some(before) = before {
        chain.push(before);
    }
    chain.push(encoder);
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    captured.take_bytes()
}

/// Decoded planes and their spec.
fn decode(bytes: Vec<u8>) -> (StreamSpec, Vec<Vec<f32>>) {
    let mut hint = Hint::new();
    hint.with_extension("opus");
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let summary = chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let spec = summary
        .description
        .edges
        .iter()
        .rev()
        .find_map(|edge| match &edge.format {
            Some(Format::Pcm(spec)) => Some(*spec),
            _ => None,
        })
        .unwrap();
    let channels = usize::from(spec.channels.count());
    let interleaved = captured.take_interleaved();
    let planes = (0..channels)
        .map(|c| {
            interleaved
                .iter()
                .skip(c)
                .step_by(channels)
                .copied()
                .collect()
        })
        .collect();
    (spec, planes)
}

/// The audio packets of an Ogg Opus stream.
fn packets(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut reader = OggOpusReader::new(Cursor::new(bytes)).unwrap();
    let mut packets = vec![];
    while let Some(packet) = reader.next_packet().unwrap() {
        packets.push(packet.data);
    }
    packets
}

/// The coding mode a packet's TOC byte names.
fn packet_mode(packet: &[u8]) -> EncoderMode {
    match packet[0] >> 3 {
        0..=11 => EncoderMode::Silk,
        12..=15 => EncoderMode::Hybrid,
        _ => EncoderMode::Celt,
    }
}

fn rms(samples: &[f32]) -> f64 {
    let skip = samples.len() / 10;
    let middle = &samples[skip..samples.len() - skip];
    #[allow(clippy::cast_precision_loss)]
    (middle.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / middle.len() as f64).sqrt()
}

const fn stereo(rate: u32) -> StreamSpec {
    StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::F32)
}

#[test]
fn each_mode_codes_its_packets_and_keeps_the_exact_length() {
    for (mode, expected, bitrate) in [
        (OpusEncodeMode::Celt, EncoderMode::Celt, 96_000),
        (OpusEncodeMode::Silk, EncoderMode::Silk, 24_000),
        (OpusEncodeMode::Hybrid, EncoderMode::Hybrid, 48_000),
    ] {
        let settings = OpusSettings {
            mode,
            bitrate: Some(bitrate),
            ..OpusSettings::default()
        };
        let format = settings.output_format();
        assert_eq!(OpusSettings::from_format(&format).unwrap(), settings);
        let bytes = encode(OpusEncoder::new(format), stereo(48_000), 48_000);
        let packets = packets(&bytes);
        assert!(
            packets.iter().all(|packet| packet_mode(packet) == expected),
            "{mode:?}: {:?}",
            packets.iter().map(|p| packet_mode(p)).collect::<Vec<_>>()
        );
        let (spec, planes) = decode(bytes);
        assert_eq!(spec.channels, ChannelLayout::Stereo);
        assert_eq!(planes[0].len(), 48_000, "{mode:?}: gapless length");
        assert!(rms(&planes[1]) > 0.08, "{mode:?}: audible");
    }
}

#[test]
fn the_packet_duration_follows_the_format() {
    for (ms, duration) in [(10.0, 480), (40.0, 1_920), (2.5, 120)] {
        let settings = OpusSettings {
            mode: OpusEncodeMode::Celt,
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            frame_tenths_ms: (ms * 10.0) as u32,
            ..OpusSettings::default()
        };
        let bytes = encode(
            OpusEncoder::new(settings.output_format()),
            stereo(48_000),
            24_000,
        );
        for packet in packets(&bytes) {
            assert_eq!(
                moosicbox_ogg_opus::packet_duration(&packet).unwrap(),
                duration,
                "{ms} ms"
            );
        }
        assert_eq!(decode(bytes).1[0].len(), 24_000, "{ms} ms");
    }
    let mut format = OpusSettings::default().output_format();
    format.params.extras.insert(
        moosicbox_audio_encoder::pipeline::opus::FRAME_MS.into(),
        "7".into(),
    );
    assert!(OpusSettings::from_format(&format).is_err());
}

/// Requests a control from the encoder once `after` frames have passed.
struct Passthrough;

impl Processor for Passthrough {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("passthrough", PortKind::Pcm, PortKind::Pcm)
    }
    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }
    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        out.emit(data)
    }
}

struct Trigger {
    controls: OpusControls,
    control: EncoderControl,
    after: usize,
    seen: usize,
}

impl Processor for Trigger {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("trigger", PortKind::Pcm, PortKind::Pcm)
    }
    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }
    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let before = self.seen;
        self.seen += data.frames() as usize;
        if before < self.after && self.seen >= self.after {
            self.controls.set(self.control);
        }
        out.emit(data)
    }
}

#[test]
fn controls_change_the_mode_at_a_packet_boundary_and_rejections_keep_the_stream() {
    let settings = OpusSettings {
        mode: OpusEncodeMode::Auto,
        bitrate: Some(16_000),
        ..OpusSettings::default()
    };
    let encoder = OpusEncoder::new(settings.output_format());
    let controls = encoder.controls();
    let trigger = Trigger {
        controls: controls.clone(),
        control: EncoderControl {
            bitrate: 96_000,
            bandwidth: Bandwidth::Fullband,
            mode: EncoderMode::Celt,
        },
        after: 24_000,
        seen: 0,
    };
    let bytes = encode_through(encoder, stereo(48_000), 48_000, Some(trigger));
    assert_eq!(controls.take_rejection(), None);
    let control = controls.control().unwrap();
    assert_eq!(control.mode, EncoderMode::Celt);
    assert_eq!(control.bitrate, 96_000);
    let modes: Vec<_> = packets(&bytes).iter().map(|p| packet_mode(p)).collect();
    // Low-rate Auto codes with SILK; from the boundary after the request, CELT.
    assert_ne!(modes[0], EncoderMode::Celt, "{modes:?}");
    let switch = modes
        .iter()
        .position(|mode| *mode == EncoderMode::Celt)
        .unwrap();
    assert!(
        (24..=26).contains(&switch),
        "switched at packet {switch}: {modes:?}"
    );
    assert!(
        modes[switch..]
            .iter()
            .all(|mode| *mode == EncoderMode::Celt)
    );
    assert_eq!(decode(bytes).1[0].len(), 48_000, "the clock is untouched");

    // A control the encoder cannot honour is reported; the stream goes on as before.
    let encoder = OpusEncoder::new(
        OpusSettings {
            mode: OpusEncodeMode::Celt,
            ..OpusSettings::default()
        }
        .output_format(),
    );
    let controls = encoder.controls();
    let trigger = Trigger {
        controls: controls.clone(),
        control: EncoderControl {
            bitrate: 0,
            bandwidth: Bandwidth::Fullband,
            mode: EncoderMode::Silk,
        },
        after: 4_800,
        seen: 0,
    };
    let bytes = encode_through(encoder, stereo(48_000), 24_000, Some(trigger));
    assert!(
        controls.take_rejection().is_some(),
        "the rejection is reported"
    );
    assert!(
        packets(&bytes)
            .iter()
            .all(|p| packet_mode(p) == EncoderMode::Celt)
    );
    assert_eq!(decode(bytes).1[0].len(), 24_000);
}

#[test]
fn surround_is_a_family_one_multistream_with_every_channel_in_place() {
    for (layout, channels) in [
        (ChannelLayout::Surround5_1, 6),
        (ChannelLayout::Surround7_1, 8),
    ] {
        let spec = StreamSpec::new(48_000, layout, SampleFormat::F32);
        let bytes = encode(
            OpusEncoder::new(OpusSettings::default().output_format()),
            spec,
            48_000,
        );
        let head_at = bytes
            .windows(8)
            .position(|window| window == b"OpusHead")
            .unwrap();
        let head = OpusHead::parse(&bytes[head_at..head_at + 19 + 2 + channels]).unwrap();
        assert_eq!(head.mapping_family, 1);
        assert_eq!(usize::from(head.channels), channels);
        let (decoded, planes) = decode(bytes);
        assert_eq!(
            decoded.channels, layout,
            "decoded in the input's speaker order"
        );
        // Channel c was encoded with amplitude 0.1 (c + 1): each comes back in place.
        for (channel, plane) in planes.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let expected = 0.1 * (channel as f64 + 1.0) / 2f64.sqrt();
            let actual = rms(plane);
            assert!(
                (actual - expected).abs() < expected * 0.25,
                "{layout:?} channel {channel}: rms {actual} for {expected}"
            );
        }
    }
}

#[test]
fn an_explicit_layout_writes_its_mapping() {
    let config = OpusMultistreamEncodeConfig {
        sample_rate: 48_000,
        frame_size: 960,
        layout: MultistreamLayout::new(3, 0, vec![0, 1, 2]).unwrap(),
        bitrates: vec![48_000; 3],
        mapping_family: 255,
    };
    let spec = StreamSpec::new(48_000, ChannelLayout::Discrete(3), SampleFormat::F32);
    let bytes = encode(OpusEncoder::multistream(config), spec, 24_000);
    let head_at = bytes
        .windows(8)
        .position(|window| window == b"OpusHead")
        .unwrap();
    let head = OpusHead::parse(&bytes[head_at..head_at + 24]).unwrap();
    assert_eq!(head.mapping_family, 255);
    assert_eq!((head.stream_count, head.coupled_count), (3, 0));
    assert_eq!(head.channel_mapping, vec![0, 1, 2]);
    let mut reader = OggOpusReader::new(Cursor::new(&bytes)).unwrap();
    let mut audible = 0;
    while let Some(packet) = reader.next_packet().unwrap() {
        audible += u64::from(packet.audible_samples());
    }
    assert_eq!(audible, 24_000);
}

#[test]
fn any_surround_channel_count_decodes_back_in_place() {
    for channels in [3_u16, 4, 5, 7] {
        let spec = StreamSpec::new(48_000, ChannelLayout::Discrete(channels), SampleFormat::F32);
        let bytes = encode(
            OpusEncoder::new(OpusSettings::default().output_format()),
            spec,
            24_000,
        );
        let (decoded, planes) = decode(bytes);
        assert_eq!(decoded.channels.count(), channels);
        let levels: Vec<f64> = planes.iter().map(|plane| rms(plane)).collect();
        assert!(
            levels.windows(2).all(|pair| pair[0] < pair[1]),
            "{channels}: {levels:?}"
        );
    }
}
