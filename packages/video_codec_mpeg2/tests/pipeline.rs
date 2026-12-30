//! The decoder as a backend of the video pipeline: opened by a registry, run by a
//! `DecodeNode`, and fed with the pipeline's Matroska fixtures.

mod common;

use std::{fs, fs::File, io::BufReader, path::Path, sync::Arc};

use common::{Bits, Kind, Picture, Sequence, Structure, flat_picture, group};
use moosicbox_matroska::{Demuxer, TrackKind};
use moosicbox_video_codec_mpeg2::{DecodeError, DecoderOptions, Mpeg2DecoderFactory};
use moosicbox_video_pipeline::{
    BackendPreference, Chain, CodecRegistry, Data, DecoderFactory, EncodedVideoPacket, ErrorKind,
    ErrorPolicy, Format, FramePool, FrameStreamSpec, PipelineError, PortKind, Pull, Segment,
    StreamEvent, VideoDecoder, VideoFrame,
    models::{
        BackendKind, CodecConfig, ColorInfo, Epoch, FieldInfo, FieldOrder, FrameSpec, PixelFormat,
        Rational, Timestamp, Unsupported, VideoCodec, VideoStreamSpec,
    },
    nodes::{CaptureSink, Captured, DecodeNode, MemorySource},
};
use pretty_assertions::assert_eq;

const SIZE: Sequence = Sequence::new(48, 32);
/// One frame at 30000/1001 Hz in ticks of 90 kHz.
const FRAME: i64 = 3_003;

fn ticks(ticks: i64) -> Timestamp {
    Timestamp::new(ticks, Rational::MPEG_CLOCK)
}

fn stream_of(width: u32, height: u32) -> VideoStreamSpec {
    let frame = FrameSpec::new(PixelFormat::Yuv420p, width, height).unwrap();
    VideoStreamSpec::new(VideoCodec::Mpeg2, frame, Rational::MPEG_CLOCK)
}

fn stream() -> VideoStreamSpec {
    stream_of(48, 32)
}

/// Shown as frame `number` of the stream.
fn picture(kind: Kind, temporal_reference: u32, number: i64, value: u8) -> EncodedVideoPacket {
    let picture = Picture::new(kind, Structure::Frame, temporal_reference);
    packet(flat_picture(picture, 3, 2, value), number)
}

fn packet(data: Vec<u8>, number: i64) -> EncodedVideoPacket {
    EncodedVideoPacket::new(data, ticks(number * FRAME))
}

/// `packet` as a keyframe, with `headers` before the picture.
fn keyframe(headers: &[Vec<u8>], packet: &EncodedVideoPacket) -> EncodedVideoPacket {
    let data = [&headers.concat(), packet.data.as_ref()].concat();
    EncodedVideoPacket::new(data, packet.pts).with_keyframe(true)
}

/// Two groups of I B B P in display order, each frame's level ten times its number and ten
/// more. The second group is open: its first pictures need the group before.
fn two_groups() -> Vec<EncodedVideoPacket> {
    vec![
        keyframe(
            &[SIZE.bytes(), group(true, false)],
            &picture(Kind::I, 0, 0, 10),
        ),
        picture(Kind::P, 3, 3, 40),
        picture(Kind::B, 1, 1, 20),
        picture(Kind::B, 2, 2, 30),
        keyframe(
            &[SIZE.bytes(), group(false, false)],
            &picture(Kind::I, 2, 6, 70),
        ),
        picture(Kind::B, 0, 4, 50),
        picture(Kind::B, 1, 5, 60),
        picture(Kind::P, 3, 7, 80),
    ]
}

fn registry() -> Arc<CodecRegistry> {
    let mut registry = CodecRegistry::new();
    registry.register_decoder(Mpeg2DecoderFactory::new(DecoderOptions {
        threads: 2,
        ..DecoderOptions::default()
    }));
    Arc::new(registry)
}

/// A chain that decodes `packets`, failing at the first error unless `policy` says otherwise.
fn decoding(
    stream: VideoStreamSpec,
    packets: Vec<EncodedVideoPacket>,
    policy: ErrorPolicy,
) -> (Segment, Captured) {
    let mut chain = Chain::new(MemorySource::new(stream.into(), packets).unwrap());
    chain.push(DecodeNode::new(registry(), BackendPreference::any()).with_error_policy(policy));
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

fn formats(captured: &Captured) -> Vec<FrameStreamSpec> {
    captured
        .events()
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Format(Format::Frames(frames)) => Some(frames),
            _ => None,
        })
        .collect()
}

/// The visible samples, plane after plane.
fn packed(frame: &VideoFrame) -> Vec<u8> {
    (0..)
        .map_while(|index| frame.plane(index))
        .flat_map(|plane| plane.rows().flatten().copied().collect::<Vec<_>>())
        .collect()
}

/// Number, level, and epoch of each frame, which must be of one level throughout.
fn shown(frames: &[VideoFrame]) -> Vec<(i64, u8, u64)> {
    frames
        .iter()
        .map(|frame| {
            let samples = packed(frame);
            assert!(samples.iter().all(|&sample| sample == samples[0]));
            assert_eq!(frame.pts().base(), Rational::MPEG_CLOCK);
            (frame.pts().ticks() / FRAME, samples[0], frame.epoch().0)
        })
        .collect()
}

fn open(stream: &VideoStreamSpec) -> Result<Box<dyn VideoDecoder>, PipelineError> {
    Mpeg2DecoderFactory::default().open(stream)
}

fn config(bytes: Vec<u8>) -> CodecConfig {
    CodecConfig::Mpeg2SequenceHeader(bytes)
}

#[test]
fn the_registry_opens_it_for_mpeg2_only() {
    let registry = registry();
    let capabilities = &registry.decoder_capabilities()[0];
    assert_eq!(capabilities.kind, BackendKind::Native);
    assert_eq!(capabilities.codecs, [VideoCodec::Mpeg2].into());
    let selected = registry
        .open_decoder(&stream(), &BackendPreference::only(["mpeg2"]))
        .unwrap();
    assert_eq!(selected.backend, "mpeg2");
    assert_eq!(*selected.codec.spec(), stream());

    let refusal = |stream: &VideoStreamSpec| {
        let error = registry.open_decoder(stream, &BackendPreference::any());
        let moosicbox_video_pipeline::SelectError::NoBackend { rejected, .. } = error.unwrap_err()
        else {
            panic!("another error");
        };
        rejected[0].1.clone()
    };
    let mut other = stream();
    other.codec = VideoCodec::H264;
    assert_eq!(refusal(&other), Unsupported::Codec(VideoCodec::H264));
    let mut deep = stream();
    deep.frame.format = PixelFormat::Yuv420p10;
    assert_eq!(
        refusal(&deep),
        Unsupported::PixelFormat(PixelFormat::Yuv420p10)
    );
    assert!(matches!(
        refusal(&stream_of(16_384, 16)),
        Unsupported::Size { .. }
    ));
    // Neither side is too long, but there are too many pixels.
    let Unsupported::Unavailable(reason) = refusal(&stream_of(8_000, 8_000)) else {
        panic!("another reason");
    };
    assert!(reason.contains("8000x8000 pictures exceed"), "{reason}");
}

#[test]
fn bad_configurations_do_not_open() {
    let kind = |stream: &VideoStreamSpec| open(stream).err().map(|error| error.kind);
    let truncated = stream().with_config(config(SIZE.bytes()[..8].to_vec()));
    assert_eq!(kind(&truncated), Some(ErrorKind::Decode));
    let huge = stream().with_config(config(Sequence::new(4_095, 4_095).bytes()));
    assert_eq!(kind(&huge), Some(ErrorKind::Unsupported));
    let other = stream().with_config(CodecConfig::Avc(vec![1]));
    assert_eq!(kind(&other), Some(ErrorKind::Unsupported));
    let empty = stream().with_config(config(vec![]));
    assert_eq!(kind(&empty), None, "the header may come with the pictures");
}

#[test]
fn the_sequence_header_corrects_the_container() {
    // The container has another size and rate, and colours, which the header lacks.
    let mut container = stream_of(720, 480);
    container.frame.color = ColorInfo::NTSC;
    let expected = FrameSpec::new(PixelFormat::Yuv420p, 48, 32)
        .unwrap()
        .with_color(ColorInfo::NTSC);
    let decoder = open(&container.clone().with_config(config(SIZE.bytes()))).unwrap();
    assert_eq!(decoder.spec().frame, expected);
    assert_eq!(decoder.spec().frame_rate, Rational::new(30_000, 1_001));

    let film = Rational::new(24_000, 1_001).unwrap();
    let mut decoder = open(&container.clone().with_frame_rate(film)).unwrap();
    assert_eq!(
        decoder.spec().frame,
        container.frame,
        "nothing better known"
    );
    decoder.send(two_groups().remove(0)).unwrap();
    assert_eq!(decoder.spec().frame, expected);
    assert_eq!(decoder.spec().frame_rate, Some(film), "without pulldown");
    decoder.flush().unwrap();
    let frame = decoder.receive(&FramePool::default()).unwrap().unwrap();
    assert_eq!(*frame.spec(), expected);
}

#[test]
fn a_decode_node_shows_every_frame_in_order() {
    let (mut segment, captured) = decoding(stream(), two_groups(), ErrorPolicy::Fail);
    segment.run_to_end().unwrap();
    let frames = frames(&captured);
    let want = (0..8).map(|n| (i64::from(n), n * 10 + 10, 0));
    assert_eq!(shown(&frames), want.collect::<Vec<_>>());
    for frame in &frames {
        assert_eq!(frame.duration(), Some(ticks(FRAME)));
        assert_eq!(frame.field().order, FieldOrder::TopFirst);
    }
    assert_eq!(captured.events().last(), Some(&StreamEvent::EndOfStream));
    let formats = formats(&captured);
    assert_eq!(formats.last().unwrap().frame, *frames[0].spec());
    assert_eq!(formats.last().unwrap().time_base, Rational::MPEG_CLOCK);
}

#[test]
fn pulldown_reaches_the_frames() {
    let film = Picture {
        top_field_first: true,
        repeat_first_field: true,
        progressive_frame: true,
        frame_pred_frame_dct: true,
        ..Picture::new(Kind::I, Structure::Frame, 0)
    };
    let picture = packet(flat_picture(film, 3, 2, 50), 0);
    let packets = vec![keyframe(&[SIZE.bytes()], &picture)];
    let (mut segment, captured) = decoding(stream(), packets, ErrorPolicy::Fail);
    segment.run_to_end().unwrap();
    let frame = frames(&captured).remove(0);
    let field = FieldInfo {
        order: FieldOrder::Progressive,
        repeat_first_field: true,
    };
    assert_eq!(frame.field(), field);
    // Three fields, exactly, which 90 kHz cannot say.
    let field_period = Rational::new(1_001, 60_000).unwrap();
    assert_eq!(frame.duration(), Some(Timestamp::new(3, field_period)));
}

#[test]
fn two_fields_in_two_packets_are_one_frame() {
    let field = |structure, number| {
        let picture = Picture::new(Kind::I, structure, 0);
        packet(flat_picture(picture, 3, 1, 90), number)
    };
    let packets = vec![
        keyframe(&[SIZE.bytes()], &field(Structure::Top, 5)),
        field(Structure::Bottom, 6),
    ];
    let (mut segment, captured) = decoding(stream(), packets, ErrorPolicy::Fail);
    segment.run_to_end().unwrap();
    let frames = frames(&captured);
    assert_eq!(shown(&frames), [(5, 90, 0)]);
    assert_eq!(frames[0].field().order, FieldOrder::TopFirst);
}

#[test]
fn a_seek_drops_what_is_held_and_starts_at_a_keyframe() {
    let (mut segment, captured) = decoding(stream(), two_groups(), ErrorPolicy::Fail);
    segment.start().unwrap();
    for _ in 0..4 {
        assert_eq!(segment.step().unwrap(), Pull::More);
    }
    // Frame 3 is held for the frames before it, and never shown.
    assert_eq!(segment.seek(ticks(6 * FRAME)).unwrap(), ticks(6 * FRAME));
    segment.run_to_end().unwrap();
    // Sought after the end as well, when the decoder was flushed.
    segment.seek(ticks(0)).unwrap();
    segment.run_to_end().unwrap();
    let mut want = vec![(0, 10, 0), (1, 20, 0), (2, 30, 0)];
    // Frames 4 and 5 need the group before, which this run did not see.
    want.extend([(6, 70, 1), (7, 80, 1)]);
    want.extend((0..8).map(|n| (i64::from(n), n * 10 + 10, 2)));
    assert_eq!(shown(&frames(&captured)), want);
}

#[test]
fn a_seek_goes_back_to_the_containers_header() {
    // The first pictures rely on the container's header; the last have a larger one.
    let small = keyframe(&[], &picture(Kind::I, 0, 0, 10));
    let large = flat_picture(Picture::new(Kind::I, Structure::Frame, 0), 4, 2, 20);
    let packets = vec![
        small,
        keyframe(&[Sequence::new(64, 32).bytes()], &packet(large, 1)),
    ];
    let stream = stream().with_config(config(SIZE.bytes()));
    let (mut segment, captured) = decoding(stream, packets, ErrorPolicy::Fail);
    segment.run_to_end().unwrap();
    segment.seek(ticks(0)).unwrap();
    segment.run_to_end().unwrap();
    let frames = frames(&captured);
    assert_eq!(
        shown(&frames),
        [(0, 10, 0), (1, 20, 0), (0, 10, 1), (1, 20, 1)]
    );
    let widths = frames.iter().map(|frame| frame.spec().width.get());
    assert_eq!(widths.collect::<Vec<_>>(), [48, 64, 48, 64]);
    let announced = formats(&captured);
    let widths = announced.iter().map(|format| format.frame.width.get());
    assert!(widths.collect::<Vec<_>>().ends_with(&[48, 64, 48, 64]));
}

#[test]
fn malformed_pictures_are_skipped_and_undecodable_streams_fail() {
    let mut packets = two_groups();
    // A picture header with a reserved type.
    packets[2] = packet(vec![0, 0, 1, 0, 0, 0, 0, 0, 0], 1);
    let (mut segment, captured) = decoding(stream(), packets.clone(), ErrorPolicy::default());
    segment.run_to_end().unwrap();
    let numbers = shown(&frames(&captured)).into_iter().map(|(n, ..)| n);
    assert_eq!(numbers.collect::<Vec<_>>(), [0, 2, 3, 4, 5, 6, 7]);
    let (mut segment, _) = decoding(stream(), packets, ErrorPolicy::Fail);
    assert_eq!(segment.run_to_end().unwrap_err().kind, ErrorKind::Decode);

    // A sequence scalable extension: skipping packets would not help.
    let mut scalable = Bits::default();
    scalable.put(5, 4).put(0, 28);
    let headers = [SIZE.bytes(), scalable.unit(0xb5)];
    let packets = vec![keyframe(&headers, &picture(Kind::I, 0, 0, 10))];
    let (mut segment, _) = decoding(stream(), packets, ErrorPolicy::default());
    let error = segment.run_to_end().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    let source = std::error::Error::source(&error).unwrap();
    assert!(matches!(
        source.downcast_ref::<DecodeError>(),
        Some(DecodeError::Unsupported(_))
    ));
}

/// The video track of a Matroska file, whole.
fn demux(path: &Path) -> (VideoStreamSpec, Vec<EncodedVideoPacket>) {
    let mut demuxer = Demuxer::open(BufReader::new(File::open(path).unwrap())).unwrap();
    let track = demuxer
        .tracks()
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .unwrap()
        .clone();
    demuxer.select_tracks([track.number]).unwrap();
    let video = track.video.as_ref().unwrap();
    let frame = FrameSpec::new(PixelFormat::Yuv420p, video.pixel_width, video.pixel_height);
    let mut stream = VideoStreamSpec::new(
        track.video_codec().unwrap(),
        frame.unwrap(),
        demuxer.info().time_base,
    );
    stream.config = track.codec_config();
    assert!(stream.config.is_some());
    let mut packets = Vec::new();
    while let Some(packet) = demuxer.next_packet().unwrap() {
        packets.push(
            EncodedVideoPacket::new(packet.data, packet.timestamp).with_keyframe(packet.keyframe),
        );
    }
    (stream, packets)
}

/// Decodes the pipeline's fixture `file` through a chain and compares every frame with the
/// references of its elementary stream, `video`; then again from a keyframe in the middle.
fn check_fixture(file: &str, video: &str) {
    let generated =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../video_pipeline/test_fixtures/generated");
    if !generated.is_dir() {
        eprintln!("skipped: run packages/video_pipeline/test_fixtures/generate.sh");
        return;
    }
    let path = generated.join(file).with_extension("mkv");
    // Only mkvmerge's files may be missing by themselves.
    if file.starts_with("mkvmerge_") && !path.exists() {
        eprintln!("skipped: the fixtures were generated without mkvmerge");
        return;
    }
    let (stream, packets) = demux(&path);
    let mut times = packets.iter().map(|packet| packet.pts).collect::<Vec<_>>();
    times.sort_unstable();
    let middle = packets
        .iter()
        .filter(|packet| packet.keyframe)
        .map(|packet| packet.pts)
        .find(|&pts| pts > times[times.len() / 3])
        .unwrap();

    let (mut segment, captured) = decoding(stream, packets, ErrorPolicy::Fail);
    segment.run_to_end().unwrap();
    assert_eq!(segment.seek(middle).unwrap(), middle);
    segment.run_to_end().unwrap();
    let mut whole = frames(&captured);
    let resumed = whole.split_off(times.len());

    let shown = whole.iter().map(VideoFrame::pts).collect::<Vec<_>>();
    assert_eq!(shown, times);
    let list = fs::read_to_string(generated.join(video).with_extension("frames")).unwrap();
    // Index, type, interlaced, top_field_first, and repeat_first_field.
    let flags = list
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let columns = line.split(' ').collect::<Vec<_>>();
            (columns[2] == "1", columns[4] == "1")
        });
    let field = |frame: &VideoFrame| {
        let field = frame.field();
        (field.is_interlaced(), field.repeat_first_field)
    };
    assert_eq!(
        whole.iter().map(field).collect::<Vec<_>>(),
        flags.collect::<Vec<_>>()
    );
    // Absent with `--no-raw`.
    if let Ok(samples) = fs::read(generated.join(video).with_extension("yuv")) {
        for (index, frame) in whole.iter().enumerate() {
            let got = packed(frame);
            let want = &samples[index * got.len()..][..got.len()];
            let peak = got.iter().zip(want).map(|(got, want)| got.abs_diff(*want));
            // The limit the fixtures' README gives for another transform.
            assert!(peak.max().unwrap() <= 3, "frame {index}");
        }
    } else {
        eprintln!("samples not compared: generated with --no-raw");
    }

    // The same frames, sample by sample, from the keyframe on.
    let tail = &whole[whole.len() - resumed.len()..];
    assert_eq!(tail[0].pts(), middle);
    for (again, first) in resumed.iter().zip(tail) {
        assert_eq!(again.epoch(), Epoch(1));
        assert_eq!(again.pts(), first.pts());
        assert!(packed(again) == packed(first), "{:?}", again.pts());
    }
}

#[test]
fn interlaced_matroska_fixture() {
    check_fixture("mkv_mpeg2_interlaced_ac3", "mpeg2_480i_ntsc_interlaced");
}

#[test]
fn pal_matroska_fixture() {
    check_fixture("mkv_mpeg2_pal_ac3", "mpeg2_576i_pal_interlaced");
}

#[test]
fn telecined_matroska_fixture() {
    check_fixture("mkv_mpeg2_telecine_ac3", "mpeg2_480i_ntsc_telecine");
}

#[test]
fn mkvmerge_fixture() {
    check_fixture("mkvmerge_mpeg2_ac3", "mpeg2_480i_ntsc_telecine");
}
