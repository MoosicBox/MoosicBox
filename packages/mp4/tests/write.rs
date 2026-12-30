//! What is written, box by box, and that it reads back as it was.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod common;

use common::{AVCC, aac, fragment, init, sample, scale, video};
use moosicbox_mp4::{
    AacConfig, BoxRef, Boxes, Edit, Error, Fragment, InitSegment, OpusConfig, OpusMapping,
    SampleEntry, TimedSample, Track, TrackFragment, VideoEntry,
};
use moosicbox_video_pipeline_models::{CodecConfig, Rational, Timestamp};
use pretty_assertions::assert_eq;

const fn whole(bytes: &[u8]) -> BoxRef<'_> {
    BoxRef {
        kind: *b"file",
        offset: 0,
        data_offset: 0,
        data: bytes,
    }
}

fn kinds(boxes: Boxes<'_>) -> Vec<String> {
    boxes
        .map(|x| String::from_utf8(x.unwrap().kind.to_vec()).unwrap())
        .collect()
}

/// The big-endian 32-bit numbers in `data`.
fn words(data: &[u8]) -> Vec<u32> {
    data.chunks(4)
        .map(|x| u32::from_be_bytes(x.try_into().unwrap()))
        .collect()
}

/// The init segment of a single track holding `entry`.
fn single(entry: SampleEntry) -> InitSegment {
    InitSegment::new(vec![Track::new(1, scale(48_000), entry)])
}

/// The data of the only sample entry of `init`, and its type.
fn entry_of(init: &InitSegment) -> ([u8; 4], Vec<u8>) {
    let bytes = init.to_vec().unwrap();
    let path = [*b"moov", *b"trak", *b"mdia", *b"minf", *b"stbl", *b"stsd"];
    let stsd = whole(&bytes).descendant(&path).unwrap();
    assert_eq!(stsd.data[..8], [0, 0, 0, 0, 0, 0, 0, 1]);
    let entry = Boxes::new(&stsd.data[8..], 0).next().unwrap().unwrap();
    (entry.kind, entry.data.to_vec())
}

#[test]
fn an_init_segment_has_the_boxes_of_a_fragmented_file() {
    let bytes = single(video(CodecConfig::Avc(AVCC.to_vec())))
        .with_duration(Timestamp::new(2, Rational::ONE))
        .to_vec()
        .unwrap();

    assert_eq!(kinds(Boxes::new(&bytes, 0)), ["ftyp", "moov"]);
    let file = whole(&bytes);
    assert_eq!(
        file.child(*b"ftyp").unwrap().data,
        b"iso6\0\0\0\0iso6isommp41dashcmfc"
    );
    let moov = file.child(*b"moov").unwrap();
    assert_eq!(kinds(moov.children()), ["mvhd", "trak", "mvex"]);
    let trak = moov.child(*b"trak").unwrap();
    assert_eq!(kinds(trak.children()), ["tkhd", "mdia"]);
    let mdia = trak.child(*b"mdia").unwrap();
    assert_eq!(kinds(mdia.children()), ["mdhd", "hdlr", "minf"]);
    let minf = mdia.child(*b"minf").unwrap();
    assert_eq!(kinds(minf.children()), ["vmhd", "dinf", "stbl"]);
    let stbl = minf.child(*b"stbl").unwrap();
    assert_eq!(
        kinds(stbl.children()),
        ["stsd", "stts", "stsc", "stco", "stsz"]
    );

    // The sizes the standard gives these boxes
    let mvhd = moov.child(*b"mvhd").unwrap().data;
    assert_eq!(mvhd.len(), 100);
    assert_eq!(words(mvhd)[3], 48_000);
    assert_eq!(words(mvhd)[24], 2); // next track id
    let tkhd = trak.child(*b"tkhd").unwrap().data;
    assert_eq!(tkhd.len(), 84);
    assert_eq!(words(tkhd)[0], 3); // enabled, in the movie
    // 720 pixels of 32:27 are 853.33 square ones
    assert_eq!(words(tkhd)[19..], [853 << 16 | 0x5555, 480 << 16]);
    assert_eq!(&mdia.child(*b"hdlr").unwrap().data[8..12], b"vide");

    let mvex = moov.child(*b"mvex").unwrap();
    assert_eq!(kinds(mvex.children()), ["mehd", "trex"]);
    assert_eq!(
        words(mvex.child(*b"mehd").unwrap().data),
        [1 << 24, 0, 96_000]
    );
    assert_eq!(
        words(mvex.child(*b"trex").unwrap().data),
        [0, 1, 1, 0, 0, 0]
    );
}

#[test]
fn video_entries_hold_the_configuration_shape_and_colour() {
    let config = CodecConfig::Avc(AVCC.to_vec());
    let (kind, data) = entry_of(&single(video(config.clone())));

    assert_eq!(&kind, b"avc1");
    assert_eq!(data[6..8], [0, 1]);
    assert_eq!(data[24..28], [0x02, 0xD0, 0x01, 0xE0]); // 720x480
    let boxes: Vec<_> = Boxes::new(&data[78..], 0).map(Result::unwrap).collect();
    assert_eq!((boxes[0].kind, boxes[0].data), (*b"avcC", &AVCC[..]));
    let colour = [b"nclx".as_slice(), &[0, 6, 0, 6, 0, 6, 0]].concat();
    assert_eq!((boxes[1].kind, boxes[1].data), (*b"colr", &colour[..]));
    assert_eq!(
        (boxes[2].kind, words(boxes[2].data)),
        (*b"pasp", vec![32, 27])
    );

    // Square pixels and unknown colours are not worth a box
    let plain = VideoEntry {
        config,
        width: 640,
        height: 360,
        sample_aspect: Rational::ONE,
        color: None,
    };
    let (_, data) = entry_of(&single(SampleEntry::Video(plain)));
    assert_eq!(kinds(Boxes::new(&data[78..], 0)), ["avcC"]);
}

#[test]
fn aac_entries_describe_the_stream_in_descriptors() {
    let (kind, data) = entry_of(&single(aac()));

    assert_eq!(&kind, b"mp4a");
    // Stereo, 16 bits, 48 kHz
    assert_eq!(data[16..28], [0, 2, 0, 16, 0, 0, 0, 0, 0xBB, 0x80, 0, 0]);
    let esds = Boxes::new(&data[28..], 0).next().unwrap().unwrap();
    assert_eq!(
        esds.data,
        [
            0, 0, 0, 0, // version and flags
            0x03, 25, 0, 0, 0, // ES descriptor
            0x04, 17, 0x40, 0x15, 0, 0, 0, 0, 1, 0xF4, 0, 0, 1, 0xF4, 0, // decoder config
            0x05, 2, 0x11, 0x90, // AudioSpecificConfig
            0x06, 1, 2, // sync layer
        ]
    );
}

#[test]
fn opus_entries_hold_the_header_in_big_endian() {
    let (kind, data) = entry_of(&single(SampleEntry::Opus(OpusConfig::stereo(312))));
    assert_eq!(&kind, b"Opus");
    let dops = Boxes::new(&data[28..], 0).next().unwrap().unwrap();
    assert_eq!(dops.kind, *b"dOps");
    assert_eq!(dops.data, [0, 2, 1, 0x38, 0, 0, 0xBB, 0x80, 0, 0, 0]);

    let (_, data) = entry_of(&single(common::surround()));
    let dops = Boxes::new(&data[28..], 0).next().unwrap().unwrap();
    assert_eq!(
        dops.data,
        [
            0, 6, 1, 0x38, 0, 0, 0xAC, 0x44, 0xFF, 0, 1, 4, 2, 0, 4, 1, 2, 3, 5
        ]
    );
}

#[test]
fn opus_heads_convert() {
    let mut head = b"OpusHead\x01\x02".to_vec();
    head.extend([0x38, 1, 0x80, 0xBB, 0, 0, 0, 0xFF, 0]);
    let expected = OpusConfig {
        output_gain: -256,
        ..OpusConfig::stereo(312)
    };
    assert_eq!(OpusConfig::from_opus_head(&head).unwrap(), expected);

    head[9] = 3;
    head[18] = 1;
    head.extend([2, 1, 0, 2, 1]);
    let mapping = OpusConfig::from_opus_head(&head).unwrap().mapping.unwrap();
    assert_eq!(
        mapping,
        OpusMapping {
            family: 1,
            streams: 2,
            coupled_streams: 1,
            channel_mapping: vec![0, 2, 1]
        }
    );

    // A channel from a stream there is none of, too few channels, too short, another version
    let with = |at: usize, value| {
        let mut head = head.clone();
        head[at] = value;
        head
    };
    assert!(OpusConfig::from_opus_head(&with(22, 3)).is_err());
    assert!(OpusConfig::from_opus_head(&with(22, 255)).is_ok());
    assert!(OpusConfig::from_opus_head(&head[..23]).is_err());
    assert!(OpusConfig::from_opus_head(&head[..18]).is_err());
    assert!(OpusConfig::from_opus_head(&with(0, 0)).is_err());
    assert!(matches!(
        OpusConfig::from_opus_head(&with(8, 0x10)),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn edits_present_a_part_of_the_track() {
    let track = |edit| Track::new(1, scale(48_000), aac()).with_edit(edit);
    let elst = |edit| {
        let bytes = InitSegment::new(vec![track(edit)]).to_vec().unwrap();
        let path = [*b"moov", *b"trak", *b"edts", *b"elst"];
        words(whole(&bytes).descendant(&path).unwrap().data)
    };
    let part = Edit {
        start: 2_048,
        duration: Some(48_000),
    };
    assert_eq!(elst(part), [1 << 24, 1, 0, 48_000, 0, 2_048, 1 << 16]);
    let rest = Edit {
        start: 312,
        duration: None,
    };
    assert_eq!(elst(rest), [1 << 24, 1, 0, 0, 0, 312, 1 << 16]);
}

#[test]
fn a_fragment_points_each_run_at_its_samples() {
    let bytes = fragment().to_vec().unwrap();

    assert_eq!(kinds(Boxes::new(&bytes, 0)), ["moof", "mdat"]);
    let moof = whole(&bytes).child(*b"moof").unwrap();
    assert_eq!(kinds(moof.children()), ["mfhd", "traf", "traf"]);
    assert_eq!(words(moof.child(*b"mfhd").unwrap().data), [0, 7]);
    let mdat = whole(&bytes).child(*b"mdat").unwrap();
    assert_eq!(mdat.data, [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 3, 4, 4]);

    let trafs: Vec<_> = moof.children().skip(1).map(Result::unwrap).collect();
    for traf in &trafs {
        assert_eq!(kinds(traf.children()), ["tfhd", "tfdt", "trun"]);
    }
    let video = trafs[0];
    // The base is the moof, and no other default is given
    assert_eq!(words(video.child(*b"tfhd").unwrap().data), [0x02_0000, 1]);
    assert_eq!(words(video.child(*b"tfdt").unwrap().data), [1 << 24, 2, 0]);
    let start = u32::try_from(mdat.data_offset).unwrap();
    assert_eq!(
        words(video.child(*b"trun").unwrap().data),
        [
            0xF01,
            3,
            start, //
            1_001,
            10,
            0x0200_0000,
            1_001, //
            1_001,
            3,
            0x0101_0000,
            2_002, //
            1_001,
            1,
            0x0101_0000,
            0,
        ]
    );
    // The audio follows the 14 bytes of video
    let audio = words(trafs[1].child(*b"trun").unwrap().data);
    assert_eq!(audio[..3], [0xF01, 2, start + 14]);

    let mut written = vec![];
    fragment().write_to(&mut written).unwrap();
    assert_eq!(written, bytes);
}

#[test]
fn negative_composition_offsets_take_version_1() {
    let mut fragment = fragment();
    fragment.tracks[0].samples[2].composition_offset = -1_001;
    let bytes = fragment.to_vec().unwrap();
    let trun = whole(&bytes)
        .descendant(&[*b"moof", *b"traf", *b"trun"])
        .unwrap();
    assert_eq!(words(trun.data)[0], 0x0100_0F01);
    assert_eq!(*words(trun.data).last().unwrap(), 0xFFFF_FC17);
    assert_eq!(Fragment::read_all(&bytes).unwrap(), [fragment]);
}

#[test]
fn what_is_written_reads_back() {
    let init = init();
    let mut file = vec![];
    init.write_to(&mut file).unwrap();
    assert_eq!(InitSegment::from_bytes(&file).unwrap(), init);
    assert_eq!(Fragment::read_all(&file).unwrap(), []);

    let second = Fragment {
        sequence: 8,
        ..fragment()
    };
    fragment().write_to(&mut file).unwrap();
    second.write_to(&mut file).unwrap();

    assert_eq!(InitSegment::from_bytes(&file).unwrap(), init);
    assert_eq!(Fragment::read_all(&file).unwrap(), [fragment(), second]);
}

/// Frames of 1001/30000 s with timestamps in milliseconds, numbered from `first`.
fn ntsc_frames(first: i64, count: i64) -> impl Iterator<Item = TimedSample> {
    let frame = Rational::new(1_001, 30_000).unwrap();
    (first..first + count).map(move |x| {
        let at = |x| {
            Timestamp::new(x, frame)
                .rescale(Rational::MILLISECONDS)
                .unwrap()
        };
        TimedSample {
            data: vec![0].into(),
            pts: at(x + 1),
            dts: at(x),
            duration: Timestamp::new(33, Rational::MILLISECONDS),
            keyframe: x == first,
        }
    })
}

#[test]
fn rounding_does_not_add_up() {
    // 3 ticks a millisecond: every frame lasts 99 or 102 ticks, 100.1 on average
    let run = TrackFragment::from_timed(1, scale(3_000), ntsc_frames(0, 3_000)).unwrap();
    assert_eq!(run.base_decode_time, 0);
    assert!(run.samples.iter().all(|x| matches!(x.duration, 99 | 102)));
    assert!(
        run.samples
            .iter()
            .all(|x| matches!(x.composition_offset, 99 | 102))
    );
    assert_eq!(run.end_decode_time(), 300_300);
    assert!(run.samples[0].keyframe && !run.samples[1].keyframe);

    // Frames keep their times in fragments that start elsewhere
    let late = TrackFragment::from_timed(1, scale(3_000), ntsc_frames(1_000, 500)).unwrap();
    assert_eq!(late.samples[1..499], run.samples[1_001..1_499]);
    let before: u64 = run.samples[..1_000]
        .iter()
        .map(|x| u64::from(x.duration))
        .sum();
    assert_eq!(late.base_decode_time, before);
}

#[test]
fn impossible_times_are_refused() {
    let at = |x| Timestamp::new(x, Rational::MILLISECONDS);
    let packet = |dts, duration| TimedSample::audio(vec![], at(dts), at(duration));
    let run = |samples: Vec<_>| TrackFragment::from_timed(1, scale(1_000), samples);
    assert!(run(vec![packet(0, 5), packet(5, 5)]).is_ok());
    assert!(run(vec![]).is_err());
    assert!(run(vec![packet(-1, 5)]).is_err());
    assert!(run(vec![packet(5, 5), packet(4, 5)]).is_err());
    assert!(run(vec![packet(5, -5)]).is_err());
    assert!(run(vec![packet(0, 1 << 32)]).is_err());
    assert!(run(vec![packet(i64::MAX, 1)]).is_err());
    let far = TimedSample {
        pts: at(1 << 31),
        ..packet(0, 1)
    };
    assert!(run(vec![far]).is_err());
}

#[test]
fn tracks_that_make_no_file_are_refused() {
    let refused = |init: InitSegment| matches!(init.to_vec(), Err(Error::Invalid(_)));
    let track = |id| Track::new(id, scale(48_000), aac());
    assert!(refused(InitSegment::new(vec![])));
    assert!(refused(InitSegment::new(vec![track(0)])));
    assert!(refused(InitSegment::new(vec![track(1), track(1)])));
    assert!(refused(InitSegment::new(vec![
        track(1).with_language(*b"EN ")
    ])));
    assert!(refused(InitSegment::new(vec![track(1).with_edit(Edit {
        start: 0,
        duration: Some(0)
    })])));
    assert!(refused(
        InitSegment::new(vec![track(1)]).with_duration(Timestamp::new(-1, Rational::ONE))
    ));

    let mpeg2 = single(video(CodecConfig::Mpeg2SequenceHeader(vec![0, 0, 1])));
    assert!(matches!(mpeg2.to_vec(), Err(Error::Unsupported(_))));
    // Annex B parameter sets are no avcC
    assert!(refused(single(video(CodecConfig::Avc(vec![0, 0, 0, 1])))));
    assert!(refused(single(video(CodecConfig::Av1(vec![])))));
    assert!(refused(single(SampleEntry::Aac(AacConfig {
        audio_specific_config: vec![],
        channels: 2,
        sample_rate: 48_000,
        bitrate: 0,
    }))));
    let opus = OpusConfig {
        channels: 3,
        ..OpusConfig::stereo(0)
    };
    assert!(refused(single(SampleEntry::Opus(opus))));
}

#[test]
fn fragments_without_samples_are_refused() {
    let refused = |x: Fragment| matches!(x.to_vec(), Err(Error::Invalid(_)));
    let track = |track_id, samples| TrackFragment {
        track_id,
        base_decode_time: 0,
        samples,
    };
    let one = || vec![sample(&[1], 1, 0, true)];
    let of = |tracks| Fragment {
        sequence: 1,
        tracks,
    };
    assert!(!refused(of(vec![track(1, one())])));
    assert!(refused(of(vec![])));
    assert!(refused(of(vec![track(1, vec![])])));
    assert!(refused(of(vec![track(0, one())])));
    assert!(refused(of(vec![track(1, one()), track(1, one())])));
}

#[test]
fn failing_outputs_give_their_error() {
    let mut full = [0_u8; 20];
    let mut output = &mut full[..];
    assert!(matches!(init().write_to(&mut output), Err(Error::Io(_))));
    assert!(matches!(
        fragment().write_to(&mut output),
        Err(Error::Io(_))
    ));
}
