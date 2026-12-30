//! The decoder as a backend of the video pipeline: opened by a registry and run by a
//! `DecodeNode`.

mod common;

use std::sync::Arc;

use common::{
    PROGRESSIVE, Shape, annex_b, expected_planes, key_slice, non_idr_field, pps, skipped_slice, sps,
};
use moosicbox_video_decoder_h264_soft::H264DecoderFactory;
use moosicbox_video_pipeline::{
    BackendPreference, Chain, CodecRegistry, Data, DecoderFactory, EncodedVideoPacket, ErrorKind,
    ErrorPolicy, PortKind, Segment, VideoFrame,
    models::{
        BackendKind, CodecConfig, ColorPrimaries, FieldOrder, FrameSpec, PixelFormat, Rational,
        Timestamp, VideoCodec, VideoStreamSpec,
    },
    nodes::{CaptureSink, Captured, DecodeNode, MemorySource},
};
use pretty_assertions::assert_eq;

fn at(ticks: i64) -> Timestamp {
    Timestamp::new(ticks, Rational::MPEG_CLOCK)
}

fn stream(width: u32, height: u32) -> VideoStreamSpec {
    let frame = FrameSpec::new(PixelFormat::Yuv420p, width, height).unwrap();
    VideoStreamSpec::new(VideoCodec::H264, frame, Rational::MPEG_CLOCK)
}

fn key(shape: Shape, seed: u32, pts: i64) -> EncodedVideoPacket {
    let data = annex_b(&[sps(shape), pps(), key_slice(shape, seed, None)]);
    EncodedVideoPacket::new(data, at(pts)).with_keyframe(true)
}

/// Two groups of a key picture and one that repeats it.
fn packets() -> Vec<EncodedVideoPacket> {
    let repeat = |pts| EncodedVideoPacket::new(annex_b(&[skipped_slice(1)]), at(pts));
    vec![
        key(PROGRESSIVE, 1, 0).with_duration(at(1)),
        repeat(1),
        key(PROGRESSIVE, 2, 2),
        repeat(3),
    ]
}

fn decoding(packets: Vec<EncodedVideoPacket>, policy: ErrorPolicy) -> (Segment, Captured) {
    let mut registry = CodecRegistry::new();
    registry.register_decoder(H264DecoderFactory::default());
    let mut chain = Chain::new(MemorySource::new(stream(32, 32).into(), packets).unwrap());
    let node = DecodeNode::new(Arc::new(registry), BackendPreference::any());
    chain.push(node.with_error_policy(policy));
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    (chain.into_segment(sink).unwrap(), captured)
}

fn frames(captured: &Captured) -> Vec<VideoFrame> {
    let frame = |data| match data {
        Data::Frame(frame) => frame,
        Data::Packet(_) => panic!("a packet"),
    };
    captured.data().into_iter().map(frame).collect()
}

fn planes(frame: &VideoFrame) -> Vec<Vec<u8>> {
    (0..)
        .map_while(|index| frame.plane(index))
        .map(|plane| plane.rows().flatten().copied().collect())
        .collect()
}

#[test]
fn a_decode_node_shows_every_frame_and_again_after_a_seek() {
    let (mut segment, captured) = decoding(packets(), ErrorPolicy::Fail);
    segment.run_to_end().unwrap();
    assert_eq!(segment.seek(at(2)).unwrap(), at(2));
    segment.run_to_end().unwrap();
    let frames = frames(&captured);
    let shown: Vec<_> = frames
        .iter()
        .map(|frame| (frame.pts().ticks(), frame.epoch().0))
        .collect();
    assert_eq!(shown, [(0, 0), (1, 0), (2, 0), (3, 0), (2, 1), (3, 1)]);
    for (frame, seed) in frames.iter().zip([1, 1, 2, 2, 2, 2]) {
        assert_eq!(planes(frame), expected_planes(PROGRESSIVE, seed));
    }
    assert_eq!(frames[0].duration(), Some(at(1)));
    let spec = frames[0].spec();
    // The stream crops what the container said.
    assert_eq!((spec.width.get(), spec.height.get()), (30, 32));
    assert_eq!(spec.color.primaries, ColorPrimaries::Bt709);
}

#[test]
fn two_fields_in_two_packets_are_one_frame() {
    let shape = Shape {
        interlaced: true,
        ..PROGRESSIVE
    };
    let first = annex_b(&[sps(shape), pps(), key_slice(shape, 3, Some(false))]);
    let second = annex_b(&[non_idr_field(shape, 3, true)]);
    let packets = vec![
        EncodedVideoPacket::new(first, at(5)).with_keyframe(true),
        EncodedVideoPacket::new(second, at(6)),
    ];
    let (mut segment, captured) = decoding(packets, ErrorPolicy::Fail);
    segment.run_to_end().unwrap();
    let frames = frames(&captured);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].pts(), at(5));
    assert_eq!(frames[0].field().order, FieldOrder::TopFirst);
    assert_eq!(planes(&frames[0]), expected_planes(shape, 3));
}

#[test]
fn damaged_packets_are_skipped_or_end_the_run() {
    let mut packets = packets();
    // A slice of a picture whose parameter sets were never sent.
    packets.remove(0);
    let (mut segment, captured) = decoding(packets.clone(), ErrorPolicy::default());
    segment.run_to_end().unwrap();
    let times: Vec<_> = frames(&captured).iter().map(|f| f.pts().ticks()).collect();
    assert_eq!(times, [2, 3]);
    let (mut segment, _) = decoding(packets, ErrorPolicy::Fail);
    assert_eq!(segment.run_to_end().unwrap_err().kind, ErrorKind::Decode);
}

#[test]
fn only_h264_streams_open() {
    let mut registry = CodecRegistry::new();
    registry.register_decoder(H264DecoderFactory::default());
    let capabilities = &registry.decoder_capabilities()[0];
    assert_eq!(capabilities.kind, BackendKind::Quarantined);
    let open = |stream: &VideoStreamSpec| registry.open_decoder(stream, &BackendPreference::any());
    assert_eq!(open(&stream(1920, 1080)).unwrap().backend, "h264-soft");
    assert!(open(&stream(16_384, 16)).is_err());

    let kind = |stream: &VideoStreamSpec| {
        let opened = H264DecoderFactory::default().open(stream);
        opened.err().map(|error| error.kind)
    };
    let mut other = stream(32, 32);
    other.codec = VideoCodec::Vc1;
    assert_eq!(kind(&other), Some(ErrorKind::Unsupported));
    let config = stream(32, 32).with_config(CodecConfig::Avc(vec![0; 4]));
    assert_eq!(kind(&config), Some(ErrorKind::Unsupported));
}
