#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! The decode node around a toy codec: one byte per sample, `[channels, samples...]`.

use std::num::NonZeroU32;

use bytes::Bytes;
use moosicbox_audio_pipeline::{
    Chain, CodecPrivate, Data, EncodedPacket, ErrorKind, ErrorPolicy, FormatInfo, Item,
    PipelineError, Result, SeekTarget, StreamEvent,
    models::{
        ChannelLayout, Codec, Epoch, Format, MediaPos, PacketFormat, PortKind, SampleFormat,
        StreamSpec, TrackTag,
    },
    nodes::{
        AudioDecoderFactory, AudioDecoderRegistry, AudioPacketDecoder, CaptureSink, DecodeNode,
        DecodedAudio, MemoryPacketSource,
    },
};
use pretty_assertions::assert_eq;

const PACKET_FRAMES: u32 = 10;

struct Toy {
    resets: u8,
}

impl AudioPacketDecoder for Toy {
    fn name(&self) -> &'static str {
        "toy"
    }

    fn decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()> {
        let Some((&channels, samples)) = packet.split_first() else {
            return Err(PipelineError::new(ErrorKind::Decode, "empty packet"));
        };
        let spec = spec(ChannelLayout::from_count(u16::from(channels)));
        let frames = samples.len() / usize::from(channels);
        for (channel, plane) in output.extend(spec, frames)?.enumerate() {
            for (frame, sample) in plane.iter_mut().enumerate() {
                *sample = f32::from(samples[frame * usize::from(channels) + channel]);
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.resets += 1;
    }
}

struct ToyFactory {
    name: &'static str,
    refuses: bool,
}

impl AudioDecoderFactory for ToyFactory {
    fn name(&self) -> &'static str {
        self.name
    }

    fn supports(&self, format: &PacketFormat) -> bool {
        format.codec == Codec::Other
    }

    fn open(
        &self,
        _format: &PacketFormat,
        _private: Option<&CodecPrivate>,
    ) -> Result<Box<dyn AudioPacketDecoder>> {
        if self.refuses {
            return Err(PipelineError::new(ErrorKind::Unsupported, "not today"));
        }
        Ok(Box::new(Toy { resets: 0 }))
    }
}

const fn toy(name: &'static str, refuses: bool) -> ToyFactory {
    ToyFactory { name, refuses }
}

const fn spec(channels: ChannelLayout) -> StreamSpec {
    StreamSpec::new(48_000, channels, SampleFormat::U8)
}

const fn format(codec: Codec) -> PacketFormat {
    PacketFormat {
        codec,
        spec: spec(ChannelLayout::Mono),
        frames_per_packet: Some(PACKET_FRAMES),
    }
}

/// Mono packet `index`, whose samples are its frame numbers.
fn packet(index: u8) -> EncodedPacket {
    let first = index * 10;
    let mut data = vec![1];
    data.extend(first..first + 10);
    EncodedPacket {
        data: Bytes::from(data),
        pts: MediaPos::new(u64::from(first), NonZeroU32::new(48_000).unwrap()),
        duration: PACKET_FRAMES,
        trim_start: 0,
        trim_end: 0,
        keyframe: true,
        epoch: Epoch::INITIAL,
        track: TrackTag(7),
    }
}

fn chain(packets: Vec<EncodedPacket>, policy: ErrorPolicy) -> Chain {
    let source = MemoryPacketSource::new(
        FormatInfo::new(Format::Packets(format(Codec::Other))),
        packets,
    )
    .unwrap();
    let mut chain = Chain::new(source);
    chain.push(
        DecodeNode::new(AudioDecoderRegistry::new().with(toy("toy", false)))
            .with_error_policy(policy),
    );
    chain
}

/// The samples of channel 0, and each block's first position.
fn collect(items: Vec<Item>) -> (Vec<f32>, Vec<u64>) {
    let mut samples = vec![];
    let mut positions = vec![];
    for item in items {
        if let Item::Data(Data::Pcm(block)) = item {
            assert_eq!(block.track(), TrackTag(7));
            samples.extend_from_slice(block.plane(0));
            positions.push(block.pts().frames());
        }
    }
    (samples, positions)
}

fn run(packets: Vec<EncodedPacket>, policy: ErrorPolicy) -> Result<(Vec<f32>, Vec<u64>)> {
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain(packets, policy).into_segment(sink)?.run_to_end()?;
    Ok(collect(captured.take()))
}

fn ramp(range: std::ops::Range<u8>) -> Vec<f32> {
    range.map(f32::from).collect()
}

#[test]
fn decodes_and_trims_delay_and_padding() {
    let mut packets: Vec<_> = (0..3).map(packet).collect();
    packets[0].trim_start = 4;
    packets[2].trim_end = 3;
    let (samples, positions) = run(packets, ErrorPolicy::Fail).unwrap();
    assert_eq!(samples, ramp(4..27));
    // The trimmed start is before zero.
    assert_eq!(positions, [0, 10, 20]);
}

#[test]
fn a_packet_that_is_all_delay_emits_nothing() {
    let mut packets: Vec<_> = (0..2).map(packet).collect();
    packets[0].trim_start = 10;
    assert_eq!(
        run(packets, ErrorPolicy::Fail).unwrap(),
        (ramp(10..20), vec![10])
    );
}

#[test]
fn a_corrupt_packet_becomes_silence_of_its_length() {
    let mut packets: Vec<_> = (0..3).map(packet).collect();
    packets[1].data = Bytes::new();
    let (samples, positions) = run(
        packets.clone(),
        ErrorPolicy::SkipPacket { max_consecutive: 1 },
    )
    .unwrap();
    let mut expected = ramp(0..10);
    expected.extend([0.0; 10]);
    expected.extend(ramp(20..30));
    assert_eq!(samples, expected);
    assert_eq!(positions, [0, 10, 20]);

    let error = run(packets.clone(), ErrorPolicy::Fail).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Decode);
    packets[2].data = Bytes::new();
    assert!(run(packets, ErrorPolicy::SkipPacket { max_consecutive: 1 }).is_err());
}

#[test]
fn seeks_drop_frames_before_the_target() {
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain((0..4).map(packet).collect(), ErrorPolicy::Fail)
        .into_segment(sink)
        .unwrap();
    let rate = NonZeroU32::new(48_000).unwrap();
    segment
        .seek(SeekTarget::Position(MediaPos::new(23, rate)), Epoch(1))
        .unwrap();
    segment.run_to_end().unwrap();
    let (samples, positions) = collect(captured.take());
    assert_eq!(samples, ramp(23..40));
    assert_eq!(positions, [23, 30]);
}

#[test]
fn announces_the_format_the_packets_turn_out_to_have() {
    let mut stereo = packet(1);
    stereo.data = Bytes::from_static(&[2, 1, 2, 3, 4]);
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain(vec![packet(0), stereo], ErrorPolicy::Fail)
        .into_segment(sink)
        .unwrap()
        .run_to_end()
        .unwrap();
    let mut layouts = vec![];
    for item in captured.take() {
        match item {
            Item::Event(StreamEvent::Format(info)) => {
                let Format::Pcm(spec) = info.format else {
                    panic!("{info:?}");
                };
                layouts.push(spec.channels);
            }
            Item::Data(Data::Pcm(block)) => {
                assert_eq!(block.spec().channels, layouts[layouts.len() - 1])
            }
            _ => {}
        }
    }
    assert_eq!(layouts, [ChannelLayout::Mono, ChannelLayout::Stereo]);
}

#[test]
fn the_registry_falls_through_to_the_next_backend_and_says_why_not() {
    let registry = AudioDecoderRegistry::new()
        .with(toy("first", true))
        .with(toy("second", false));
    assert!(registry.supports(&format(Codec::Other)));
    assert_eq!(format!("{registry:?}"), r#"["first", "second"]"#);
    registry.open(&format(Codec::Other), None).unwrap();

    let refused = AudioDecoderRegistry::new().with(toy("first", true));
    let error = refused.open(&format(Codec::Other), None).err().unwrap();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(error.message.contains("first: "), "{error}");
    assert!(error.message.contains("not today"), "{error}");
    assert!(!refused.supports(&format(Codec::Ac3)));
    let error = refused.open(&format(Codec::Ac3), None).err().unwrap();
    assert!(error.message.contains("Ac3"), "{error}");
}

#[test]
fn a_packet_cannot_change_format_inside() {
    let mut decoded = DecodedAudio::new();
    let _ = decoded.extend(spec(ChannelLayout::Mono), 2).unwrap().len();
    assert_eq!(decoded.frames(), 2);
    assert!(decoded.extend(spec(ChannelLayout::Stereo), 2).is_err());
    decoded.clear();
    assert_eq!((decoded.frames(), decoded.spec()), (0, None));
    assert!(decoded.extend(spec(ChannelLayout::Stereo), 2).is_ok());
}
