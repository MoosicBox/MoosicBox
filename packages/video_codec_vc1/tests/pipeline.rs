//! The decoder as a backend of the video pipeline: opened by a registry and run by a
//! `DecodeNode`.

mod common;

use std::sync::Arc;

use common::{FOUR, MINUS_SEVEN, QUARTER, Stream, TEN, shown};
use moosicbox_video_codec_vc1::Vc1DecoderFactory;
use moosicbox_video_pipeline::{
    BackendPreference, Chain, CodecRegistry, Data, DecoderFactory, EncodedVideoPacket, ErrorKind,
    ErrorPolicy, PortKind, Segment, VideoFrame,
    models::{
        BackendKind, CodecConfig, ColorInfo, ColorPrimaries, FrameSpec, PixelFormat, Rational,
        Timestamp, VideoCodec, VideoStreamSpec,
    },
    nodes::{CaptureSink, Captured, DecodeNode, MemorySource},
};
use pretty_assertions::assert_eq;

const PLAIN: Stream = Stream::PROGRESSIVE;

fn at(ticks: i64) -> Timestamp {
    Timestamp::new(ticks, Rational::MPEG_CLOCK)
}

fn stream(width: u32, height: u32) -> VideoStreamSpec {
    let frame = FrameSpec::new(PixelFormat::Yuv420p, width, height).unwrap();
    VideoStreamSpec::new(VideoCodec::Vc1, frame, Rational::MPEG_CLOCK)
}

/// I B P, then I P, in decoding order, each starting with the headers.
fn packets() -> Vec<EncodedVideoPacket> {
    let key = |level| [PLAIN.headers(), PLAIN.intra(level)].concat();
    let packet = |data: Vec<u8>, pts| EncodedVideoPacket::new(data, at(pts));
    vec![
        packet(key(FOUR), 0).with_keyframe(true),
        packet(PLAIN.intra(TEN), 2),
        packet(PLAIN.between(), 1).with_duration(at(1)),
        packet(key(MINUS_SEVEN), 3).with_keyframe(true),
        packet(PLAIN.skipped(QUARTER), 4),
    ]
}

fn decoding(packets: Vec<EncodedVideoPacket>, policy: ErrorPolicy) -> (Segment, Captured) {
    let mut registry = CodecRegistry::new();
    registry.register_decoder(Vc1DecoderFactory);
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

/// Time, luma level and epoch of each frame, which must be of one level throughout.
fn levels(frames: &[VideoFrame]) -> Vec<(i64, u8, u64)> {
    let level = |frame: &VideoFrame| {
        let plane = frame.plane(0).unwrap();
        let samples: Vec<u8> = plane.rows().flatten().copied().collect();
        assert!(samples.iter().all(|&sample| sample == samples[0]));
        samples[0]
    };
    frames
        .iter()
        .map(|frame| (frame.pts().ticks(), level(frame), frame.epoch().0))
        .collect()
}

#[test]
fn a_decode_node_shows_frames_in_order_and_again_after_a_seek() {
    let (mut segment, captured) = decoding(packets(), ErrorPolicy::Fail);
    segment.run_to_end().unwrap();
    assert_eq!(segment.seek(at(3)).unwrap(), at(3));
    segment.run_to_end().unwrap();
    let frames = frames(&captured);
    let [first, second, last] = [FOUR, TEN, MINUS_SEVEN].map(shown);
    assert_eq!(
        levels(&frames),
        [
            (0, first, 0),
            (1, 136, 0),
            (2, second, 0),
            (3, last, 0),
            (4, last, 0),
            (3, last, 1),
            (4, last, 1),
        ]
    );
    assert_eq!(frames[1].duration(), Some(at(1)));
}

#[test]
fn damaged_packets_are_skipped_or_end_the_run() {
    let mut packets = packets();
    // Its quantizer index is reserved.
    packets[2] = EncodedVideoPacket::new(vec![0, 0, 1, 0x0d, 0x80, 0, 0, 0x80], at(1));
    let (mut segment, captured) = decoding(packets.clone(), ErrorPolicy::default());
    segment.run_to_end().unwrap();
    let times: Vec<_> = levels(&frames(&captured))
        .iter()
        .map(|frame| frame.0)
        .collect();
    assert_eq!(times, [0, 2, 3, 4]);
    let (mut segment, _) = decoding(packets, ErrorPolicy::Fail);
    assert_eq!(segment.run_to_end().unwrap_err().kind, ErrorKind::Decode);
}

#[test]
fn the_headers_correct_the_container() {
    let mut container = stream(720, 480);
    container.frame.color = ColorInfo::NTSC;
    let config = |headers: Stream| CodecConfig::Vc1(headers.headers());
    let decoder = Vc1DecoderFactory
        .open(&container.clone().with_config(config(PLAIN)))
        .unwrap();
    let frame = decoder.spec().frame;
    assert_eq!((frame.width.get(), frame.height.get()), (32, 32));
    assert_eq!(frame.color, ColorInfo::NTSC);
    assert_eq!(decoder.spec().frame_rate, None);

    let named = Stream {
        display: true,
        ..PLAIN
    };
    let mut decoder = Vc1DecoderFactory
        .open(&container.with_config(config(named)))
        .unwrap();
    let expected = decoder.spec().clone();
    assert_eq!(expected.frame.color.primaries, ColorPrimaries::Bt709);
    assert_eq!(expected.frame_rate, Rational::new(24_000, 1_001));
    // A start in the middle goes back to the container's headers.
    let mut other = packets().remove(0);
    other.pts = at(9);
    decoder.send(other).unwrap();
    assert_eq!(decoder.spec().frame_rate, None);
    decoder.reset();
    assert_eq!(*decoder.spec(), expected);
}

#[test]
fn only_vc1_streams_of_the_advanced_profile_open() {
    let mut registry = CodecRegistry::new();
    registry.register_decoder(Vc1DecoderFactory);
    assert_eq!(registry.decoder_capabilities()[0].kind, BackendKind::Native);
    let open = |stream: &VideoStreamSpec| registry.open_decoder(stream, &BackendPreference::any());
    assert_eq!(open(&stream(1920, 1080)).unwrap().backend, "vc1");
    assert!(open(&stream(8_192, 16)).is_err());

    let kind = |stream: &VideoStreamSpec| Vc1DecoderFactory.open(stream).err().map(|e| e.kind);
    let mut other = stream(32, 32);
    other.codec = VideoCodec::H264;
    assert_eq!(kind(&other), Some(ErrorKind::Unsupported));
    let config = |bytes| stream(32, 32).with_config(CodecConfig::Vc1(bytes));
    let mut main_profile = PLAIN.headers();
    main_profile[4] = 0x40;
    assert_eq!(kind(&config(main_profile)), Some(ErrorKind::Unsupported));
    assert_eq!(
        kind(&config(PLAIN.headers()[..6].to_vec())),
        Some(ErrorKind::Decode)
    );
}
