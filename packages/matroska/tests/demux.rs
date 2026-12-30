//! Demuxing files written in the tests to the packets they were made of.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod common;

use std::{io::Cursor, time::Duration};

use common::{
    Index, KEY, block_data, cluster, element, file, group, info, master, movie, number, simple,
    text, track, tracks,
};
use moosicbox_matroska::{Crop, Demuxer, Error, Packet, Track, TrackKind};
use moosicbox_video_pipeline_models::{
    CodecConfig, ColorInfo, FieldInfo, FieldOrder, Rational, Timestamp, VideoCodec,
};
use pretty_assertions::assert_eq;

fn open(bytes: Vec<u8>) -> Demuxer<Cursor<Vec<u8>>> {
    Demuxer::open(Cursor::new(bytes)).unwrap()
}

const fn millis(ticks: i64) -> Timestamp {
    Timestamp::new(ticks, Rational::MILLISECONDS)
}

const fn nanos(ticks: i64) -> Timestamp {
    Timestamp::new(ticks, Rational::NANOSECONDS)
}

/// Each packet's track, timestamp in ticks, keyframe flag and data.
fn summary(packets: &[Packet]) -> Vec<(u64, i64, bool, Vec<u8>)> {
    packets
        .iter()
        .map(|x| (x.track, x.timestamp.ticks(), x.keyframe, x.data.to_vec()))
        .collect()
}

fn read_all(demuxer: &mut Demuxer<Cursor<Vec<u8>>>) -> Vec<Packet> {
    demuxer.packets().collect::<Result<_, _>>().unwrap()
}

/// The error opening a file of `segment` gives.
fn open_error(bytes: Vec<u8>) -> Error {
    Demuxer::open(Cursor::new(bytes)).unwrap_err()
}

/// A file of four tracks, described in detail.
fn described() -> Vec<u8> {
    let video = master(
        0xE0,
        &[
            number(0xB0, 720),
            number(0xBA, 480),
            number(0x54CC, 8),
            number(0x54DD, 8),
            number(0x54B0, 4),
            number(0x54BA, 3),
            number(0x54B2, 3),
            number(0x9A, 1),
            number(0x9D, 6),
            master(
                0x55B0,
                &[
                    number(0x55B1, 6),
                    number(0x55BA, 6),
                    number(0x55BB, 6),
                    number(0x55B9, 1),
                ],
            ),
        ],
    );
    let audio = master(
        0xE1,
        &[
            element(0xB5, &48_000_f32.to_be_bytes()),
            number(0x9F, 6),
            number(0x6264, 24),
        ],
    );
    file(&[
        info(1_000_000),
        master(
            common::TRACKS,
            &[
                track(
                    3,
                    1,
                    "V_MPEG2",
                    &[
                        element(0x63A2, &[0, 0, 1, 0xB3]),
                        number(0x0023_E383, 33_366_667),
                        video,
                    ],
                ),
                track(
                    7,
                    2,
                    "A_OPUS",
                    &[
                        audio,
                        text(0x536E, "Commentary"),
                        text(0x0022_B59C, "ger"),
                        text(0x0022_B59D, "de-AT"),
                        number(0x88, 0),
                        number(0x55AA, 1),
                        number(0x56AA, 6_500_000),
                        number(0x56BB, 80_000_000),
                    ],
                ),
                track(9, 17, "S_VOBSUB", &[number(0xB9, 0)]),
                track(10, 0x20, "D_X", &[]),
            ],
        ),
    ])
}

#[test]
fn headers_describe_the_file_and_its_tracks() {
    let demuxer = open(described());

    let info = demuxer.info();
    assert_eq!(info.time_base, Rational::MILLISECONDS);
    assert_eq!(info.duration, Some(Duration::from_secs(2)));
    assert_eq!(info.title.as_deref(), Some("Title"));
    assert_eq!(info.muxing_app.as_deref(), Some("tests"));
    assert_eq!(info.writing_app.as_deref(), Some("writer"));

    let video = demuxer.track(3).unwrap();
    assert_eq!((video.kind, video.uid), (TrackKind::Video, 103));
    assert_eq!(video.video_codec(), Some(VideoCodec::Mpeg2));
    assert_eq!(
        video.codec_config(),
        Some(CodecConfig::Mpeg2SequenceHeader(vec![0, 0, 1, 0xB3]))
    );
    assert_eq!(video.frame_rate(), Rational::new(30_000, 1_001));
    assert_eq!(video.language, "eng");
    assert!(video.default && video.enabled && !video.forced && video.is_readable());
    let picture = video.video.as_ref().unwrap();
    assert_eq!((picture.pixel_width, picture.pixel_height), (720, 480));
    assert_eq!(
        picture.crop,
        Crop {
            left: 8,
            right: 8,
            ..Crop::default()
        }
    );
    // 704x480 shown at 4:3
    assert_eq!(picture.sample_aspect, Rational::new(10, 11));
    assert_eq!(
        picture.field,
        Some(FieldInfo {
            order: FieldOrder::BottomFirst,
            repeat_first_field: false
        })
    );
    assert_eq!(picture.color, Some(ColorInfo::NTSC));

    let audio = demuxer.track(7).unwrap();
    assert_eq!(audio.kind, TrackKind::Audio);
    assert_eq!(audio.video_codec(), None);
    assert_eq!(audio.codec_config(), None);
    assert_eq!(audio.name.as_deref(), Some("Commentary"));
    assert_eq!(audio.language, "de-AT");
    assert!(!audio.default && audio.forced);
    assert_eq!(audio.codec_delay, Duration::from_micros(6_500));
    assert_eq!(audio.seek_pre_roll, Duration::from_millis(80));
    let sound = audio.audio.as_ref().unwrap();
    assert!((sound.sample_rate - 48_000.0).abs() < f64::EPSILON);
    assert_eq!((sound.channels, sound.bit_depth), (6, Some(24)));

    assert_eq!(demuxer.tracks()[2].kind, TrackKind::Subtitle);
    assert!(!demuxer.tracks()[2].enabled);
    assert_eq!(demuxer.tracks()[3].kind, TrackKind::Other(0x20));
    assert!(demuxer.track(1).is_none());
}

#[test]
fn a_file_without_clusters_has_no_packets() {
    let mut demuxer = open(file(&[info(1_000_000), tracks()]));
    assert_eq!(read_all(&mut demuxer), []);
    assert_eq!(demuxer.seek(millis(5), None).unwrap(), None);
    assert_eq!(read_all(&mut demuxer), []);
}

#[test]
fn vc1_is_known_by_its_fourcc() {
    let mut private = vec![0; 40];
    private[16..20].copy_from_slice(b"WVC1");
    private.extend([1, 2]);
    let vfw = |x: &[u8]| track(1, 1, "V_MS/VFW/FOURCC", &[element(0x63A2, x)]);
    let demuxer = open(file(&[master(common::TRACKS, &[vfw(&private)])]));
    assert_eq!(
        demuxer.tracks()[0].codec_config(),
        Some(CodecConfig::Vc1(vec![1, 2]))
    );

    private[16..20].copy_from_slice(b"XVID");
    let demuxer = open(file(&[master(common::TRACKS, &[vfw(&private)])]));
    assert_eq!(demuxer.tracks()[0].video_codec(), None);
}

#[test]
fn simple_blocks_and_block_groups_become_packets() {
    let mut demuxer = open(file(&[
        info(1_000_000),
        tracks(),
        cluster(
            1_000,
            &[
                simple(1, 0, KEY, &[1]),
                simple(1, 80, 0x01, &[2, 2]),
                simple(1, -40, 0x08, &[]),
                group(
                    2,
                    5,
                    0,
                    &[3],
                    &[number(0x9B, 24), element(0x75A2, &[0xFF, 0x9C])],
                ),
                group(1, 120, 0x81, &[4], &[element(0xFB, &[0xD8])]),
                // A track the file does not list
                simple(5, 0, KEY, &[9]),
            ],
        ),
        cluster(2_000, &[simple(1, 0, KEY, &[5])]),
    ]));

    let packets = read_all(&mut demuxer);

    assert_eq!(
        summary(&packets),
        [
            (1, 1_000, true, vec![1]),
            (1, 1_080, false, vec![2, 2]),
            (1, 960, false, vec![]),
            (2, 1_005, true, vec![3]),
            (1, 1_120, false, vec![4]),
            (1, 2_000, true, vec![5]),
        ]
    );
    assert_eq!(packets[0].timestamp.base(), Rational::MILLISECONDS);
    assert_eq!(packets[0].duration, Some(nanos(40_000_000)));
    let flags: Vec<_> = packets
        .iter()
        .map(|x| (x.discardable, x.invisible))
        .collect();
    assert_eq!(flags[..3], [(false, false), (true, false), (false, true)]);
    assert_eq!(flags[4], (false, false));
    // The block's own duration, not the track's
    assert_eq!(packets[3].duration, Some(nanos(24_000_000)));
    assert_eq!(packets[3].discard_padding, Some(-100));
    // The end is the end
    assert_eq!(demuxer.next_packet().unwrap(), None);
    demuxer.rewind().unwrap();
    assert_eq!(read_all(&mut demuxer).len(), 6);
}

#[test]
fn laced_frames_follow_each_other_in_time() {
    let mut demuxer = open(file(&[
        info(1_000_000),
        tracks(),
        cluster(
            0,
            &[
                // Xiph: sizes 1 and 2, and the rest
                simple(2, 0, KEY | 0x02, &[2, 1, 2, 1, 2, 2, 3]),
                // EBML: sizes 2 and 2 - 1, and the rest
                simple(2, 96, KEY | 0x06, &[2, 0x82, 0xBE, 4, 4, 5, 6]),
                // Fixed, with a duration for all three
                group(
                    2,
                    192,
                    0x04,
                    &[2, 7, 8, 9],
                    &[number(0x9B, 30), element(0x75A2, &[5])],
                ),
            ],
        ),
    ]));

    let packets = read_all(&mut demuxer);

    assert_eq!(
        summary(&packets),
        [
            (2, 0, true, vec![1]),
            (2, 32, true, vec![2, 2]),
            (2, 64, true, vec![3]),
            (2, 96, true, vec![4, 4]),
            (2, 128, true, vec![5]),
            (2, 160, true, vec![6]),
            (2, 192, true, vec![7]),
            (2, 202, true, vec![8]),
            (2, 212, true, vec![9]),
        ]
    );
    assert_eq!(packets[7].duration, Some(nanos(10_000_000)));
    // Only the last frame's sound is cut
    assert_eq!(packets[7].discard_padding, None);
    assert_eq!(packets[8].discard_padding, Some(5));
}

#[test]
fn timestamps_are_in_the_files_scale() {
    // The 90 kHz clock is not a whole number of nanoseconds; muxers write 11111
    let mut demuxer = open(file(&[
        info(11_111),
        tracks(),
        cluster(
            90_000,
            &[
                simple(1, 3_600, KEY, &[1]),
                simple(2, 0, KEY | 0x04, &[1, 2, 3]),
            ],
        ),
    ]));

    let base = Rational::new(11_111, 1_000_000_000).unwrap();
    let packets = read_all(&mut demuxer);
    assert_eq!(packets[0].timestamp, Timestamp::new(93_600, base));
    assert_eq!(packets[0].timestamp.base(), base);
    // 32 ms later: 2880.03 ticks
    assert_eq!(packets[2].timestamp.ticks(), 92_880);
}

#[test]
fn unknown_sizes_end_where_the_next_element_cannot_be_inside() {
    let live =
        |x, blocks: &[Vec<u8>]| common::unknown(common::CLUSTER, &common::cluster_data(x, blocks));
    let segment = [
        info(1_000_000),
        tracks(),
        live(0, &[element(0xBF, &[0; 4]), simple(1, 0, KEY, &[1])]),
        live(40, &[simple(1, 0, 0, &[2]), element(common::VOID, &[0; 3])]),
        element(common::TAGS, &[]),
        cluster(80, &[simple(1, 0, 0, &[3])]),
        live(120, &[simple(1, 0, 0, &[4])]),
    ]
    .concat();
    let expected = [
        (1, 0, true, vec![1]),
        (1, 40, false, vec![2]),
        (1, 80, false, vec![3]),
        (1, 120, false, vec![4]),
    ];
    let live_file = [
        common::ebml_header(),
        common::unknown(common::SEGMENT, &segment),
    ]
    .concat();
    assert_eq!(summary(&read_all(&mut open(live_file.clone()))), expected);
    // Another file after it is not part of it
    let joined = [live_file, movie(Index::None)].concat();
    assert_eq!(summary(&read_all(&mut open(joined))), expected);
    // Nor is anything after a segment of known size
    let mut trailing = file(&[segment]);
    trailing.extend([0; 7]);
    assert_eq!(summary(&read_all(&mut open(trailing))), expected);
}

#[test]
fn unselected_tracks_are_left_out() {
    let mut demuxer = open(movie(Index::None));
    assert!(matches!(
        demuxer.select_tracks([1, 8]),
        Err(Error::NoSuchTrack(8))
    ));
    demuxer.select_tracks([2]).unwrap();
    let times: Vec<_> = read_all(&mut demuxer)
        .iter()
        .map(|x| (x.track, x.timestamp.ticks()))
        .collect();
    assert_eq!(
        times,
        [0, 500, 1_000, 1_500, 2_000, 2_500, 3_000, 3_500].map(|x| (2, x))
    );
}

#[test]
fn compressed_frames_are_decompressed() {
    let encoding = |order, scope, algorithm, settings: &[u8]| {
        master(
            0x6240,
            &[
                number(0x5031, order),
                number(0x5032, scope),
                master(
                    0x5034,
                    &[number(0x4254, algorithm), element(0x4255, settings)],
                ),
            ],
        )
    };
    let zlib = |x: &[u8]| {
        switchy_deflate::compress(
            switchy_deflate::Format::Zlib,
            switchy_deflate::Level::Fast,
            x,
        )
    };
    let tracks = master(
        common::TRACKS,
        &[
            track(
                1,
                17,
                "S_HDMV/PGS",
                &[
                    element(0x63A2, &zlib(&[1, 2, 3])),
                    master(0x6D80, &[encoding(0, 3, 0, &[])]),
                ],
            ),
            track(
                2,
                2,
                "A_AC3",
                &[
                    element(0x63A2, &[8]),
                    master(0x6D80, &[encoding(0, 1, 3, &[0x0B, 0x77])]),
                ],
            ),
            // Headers stripped, then compressed
            track(
                3,
                17,
                "S_X",
                &[master(
                    0x6D80,
                    &[encoding(0, 1, 3, &[6]), encoding(1, 1, 0, &[])],
                )],
            ),
            track(4, 17, "S_X", &[master(0x6D80, &[encoding(0, 1, 2, &[])])]),
            track(
                5,
                17,
                "S_X",
                &[master(0x6D80, &[master(0x6240, &[number(0x5033, 1)])])],
            ),
        ],
    );
    let mut demuxer = open(file(&[
        tracks,
        cluster(
            0,
            &[
                simple(1, 0, KEY, &zlib(&[5; 1_000])),
                simple(2, 0, KEY | 0x04, &[1, 1, 2]),
                simple(3, 0, KEY, &zlib(&[7, 8])),
                simple(4, 0, KEY, &[1]),
                simple(5, 0, KEY, &[1]),
                simple(1, 1, KEY, &[1, 2, 3]),
                simple(2, 2, KEY, &[3]),
            ],
        ),
    ]));

    assert_eq!(
        demuxer.tracks()[0].codec_private.as_deref(),
        Some(&[1, 2, 3][..])
    );
    assert_eq!(demuxer.tracks()[1].codec_private.as_deref(), Some(&[8][..]));
    let readable: Vec<_> = demuxer.tracks().iter().map(Track::is_readable).collect();
    assert_eq!(readable, [true, true, true, false, false]);
    let mut frame = || demuxer.next_packet().map(|x| x.unwrap().data.to_vec());
    assert_eq!(frame().unwrap(), [5; 1_000]);
    assert_eq!(frame().unwrap(), [0x0B, 0x77, 1]);
    assert_eq!(frame().unwrap(), [0x0B, 0x77, 2]);
    assert_eq!(frame().unwrap(), [6, 7, 8]);
    assert!(matches!(frame(), Err(Error::Unsupported(_))));
    assert!(matches!(frame(), Err(Error::Unsupported(_))));
    // Not zlib data
    assert!(matches!(frame(), Err(Error::Invalid { .. })));
    assert_eq!(frame().unwrap(), [0x0B, 0x77, 3]);
}

/// Seeks to `to` milliseconds, giving where that went and the packets of the next cluster.
fn seek(
    demuxer: &mut Demuxer<Cursor<Vec<u8>>>,
    to: i64,
    track: Option<u64>,
) -> (Option<i64>, Vec<(u64, i64)>) {
    let at = demuxer.seek(millis(to), track).unwrap();
    let packets = demuxer
        .packets()
        .take(4)
        .map(|x| x.unwrap())
        .map(|x| (x.track, x.timestamp.ticks()))
        .collect();
    (at.map(Timestamp::ticks), packets)
}

#[test]
fn seeks_go_to_the_keyframe_before() {
    for index in [Index::SeekHead, Index::Unannounced, Index::None] {
        let mut demuxer = open(movie(index));
        assert_eq!(
            demuxer.cues().len(),
            if index == Index::SeekHead { 4 } else { 0 }
        );
        // Without the video that precedes the keyframe in its cluster, with all of the audio
        let second = |x| vec![(2, x), (1, x + 200), (1, x + 400), (2, x + 500)];
        assert_eq!(
            seek(&mut demuxer, 2_700, None),
            (Some(2_200), second(2_000)),
            "{index:?}"
        );
        assert_eq!(
            seek(&mut demuxer, 2_200, Some(1)),
            (Some(2_200), second(2_000))
        );
        assert_eq!(
            seek(&mut demuxer, 2_199, None),
            (Some(1_200), second(1_000))
        );
        assert_eq!(
            seek(&mut demuxer, i64::MAX, None),
            (Some(3_200), second(3_000))
        );
        assert_eq!(
            demuxer.cues().len(),
            if index == Index::None { 0 } else { 4 }
        );
        // Audio is not in the index
        let (at, packets) = seek(&mut demuxer, 1_600, Some(2));
        assert_eq!((at, packets[0]), (Some(1_500), (1, 1_000)));
        assert_eq!(packets.iter().find(|x| x.0 == 2), Some(&(2, 1_500)));
        assert!(matches!(
            demuxer.seek(millis(0), Some(9)),
            Err(Error::NoSuchTrack(9))
        ));
    }
}

#[test]
fn seeks_before_the_first_keyframe_start_over() {
    let mut demuxer = open(movie(Index::None));
    let start = vec![(1, 0), (2, 0), (1, 200), (1, 400)];
    assert_eq!(seek(&mut demuxer, -1, None), (None, start.clone()));
    assert_eq!(seek(&mut demuxer, 0, None), (Some(0), start.clone()));
    // The keyframe at 0 is not in the index, but is found
    let mut demuxer = open(movie(Index::SeekHead));
    assert_eq!(seek(&mut demuxer, 100, None), (Some(0), start));
}

#[test]
fn a_wrong_index_is_not_trusted() {
    let clusters = [
        cluster(0, &[simple(1, 0, KEY, &[1])]),
        cluster(1_000, &[simple(1, 0, KEY, &[2])]),
    ];
    let front = [info(1_000_000), tracks()].concat();
    let second = front.len() + clusters[0].len();
    let with_cues = |points: &[(u64, u64, usize)]| {
        open(file(&[
            front.clone(),
            clusters.concat(),
            common::cues(points),
        ]))
    };
    // Positions that are no cluster, or outside of the file
    for position in [3, usize::MAX >> 1, usize::MAX] {
        let mut demuxer = with_cues(&[(1_000, 1, position)]);
        assert_eq!(
            seek(&mut demuxer, 1_500, None),
            (Some(1_000), vec![(1, 1_000)])
        );
    }
    // A time at which there is no frame
    let mut demuxer = with_cues(&[(500, 1, front.len())]);
    assert_eq!(seek(&mut demuxer, 700, None).1, [(1, 1_000)]);
    let mut demuxer = with_cues(&[(1_000, 1, second)]);
    assert_eq!(
        seek(&mut demuxer, 1_000, None),
        (Some(1_000), vec![(1, 1_000)])
    );
}

#[test]
fn headers_after_the_clusters_are_found() {
    let cluster = cluster(2, &[simple(1, 0, KEY, &[1])]);
    let front = |entries: &[(u32, usize)]| common::seek_head(entries);
    let first = front(&[(common::SEEK_HEAD, 0)]).len();
    let second = front(&[(common::INFO, 0), (common::TRACKS, 0)]).len();
    let at = first + cluster.len();
    let bytes = file(&[
        front(&[(common::SEEK_HEAD, at)]),
        cluster,
        front(&[
            (common::INFO, at + second),
            (common::TRACKS, at + second + info(500).len()),
        ]),
        info(500),
        tracks(),
    ]);

    let mut demuxer = open(bytes);

    assert_eq!(demuxer.tracks().len(), 2);
    assert_eq!(read_all(&mut demuxer)[0].timestamp, nanos(1_000));
}

#[test]
fn other_files_are_refused() {
    assert!(matches!(open_error(vec![]), Error::NotMatroska(_)));
    assert!(matches!(
        open_error(b"RIFF1234AVI ".to_vec()),
        Error::NotMatroska(_)
    ));
    let other = master(common::EBML, &[text(0x4282, "other")]);
    assert!(matches!(open_error(other), Error::NotMatroska(_)));
    for newer in [(0x42F7, 2), (0x4285, 5), (0x42F2, 5), (0x42F3, 9)] {
        let header = master(
            common::EBML,
            &[text(0x4282, "webm"), number(newer.0, newer.1)],
        );
        assert!(
            matches!(open_error(header), Error::Unsupported(_)),
            "{newer:?}"
        );
    }
}

#[test]
fn bad_headers_are_refused() {
    let tracks = |x: &[Vec<u8>]| file(&[master(common::TRACKS, x)]);
    assert!(matches!(
        open_error(file(&[info(1)])),
        Error::NotMatroska(_)
    ));
    assert!(matches!(open_error(tracks(&[])), Error::NotMatroska(_)));
    let bad = [
        // Two tracks with one number, one with none
        tracks(&[track(1, 1, "V_X", &[]), track(1, 1, "V_X", &[])]),
        tracks(&[track(0, 1, "V_X", &[])]),
        // No time passes, or more than there is
        file(&[info(0), common::tracks()]),
        file(&[info(1 << 33), common::tracks()]),
        tracks(&[track(1, 2, "A_X", &[master(0xE1, &[float_nan()])])]),
        tracks(&[track(1, 2, "A_X", &[master(0xE1, &[number(0x9F, 0)])])]),
        tracks(&[track(
            1,
            1,
            "V_X",
            &[master(0xE0, &[number(0xB0, 1 << 32)])],
        )]),
        file(&[common::unknown(common::TRACKS, &[])]),
    ];
    for (index, bytes) in bad.into_iter().enumerate() {
        assert!(
            matches!(open_error(bytes), Error::Invalid { .. }),
            "{index}"
        );
    }
}

fn float_nan() -> Vec<u8> {
    common::float(0xB5, f64::NAN)
}

#[test]
fn headers_too_large_for_memory_are_refused() {
    // It says it is large, and the (sparse) file is
    struct Sparse(Cursor<Vec<u8>>, u64);
    impl std::io::Read for Sparse {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buffer)
        }
    }
    impl std::io::Seek for Sparse {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            match to {
                std::io::SeekFrom::End(_) => Ok(self.1),
                to => self.0.seek(to),
            }
        }
    }
    let size = 1 << 40;
    let bytes = [
        common::ebml_header(),
        common::unknown(common::SEGMENT, &common::header(common::TRACKS, size)),
    ]
    .concat();
    let result = Demuxer::open(Sparse(Cursor::new(bytes), 1 << 41));
    assert!(matches!(
        result,
        Err(Error::TooLarge {
            size: 0x100_0000_0000,
            ..
        })
    ));
}

#[test]
fn damage_inside_a_block_costs_only_that_block() {
    let mut demuxer = open(file(&[
        tracks(),
        cluster(
            0,
            &[
                simple(1, 0, KEY | 0x04, &[1, 1, 2, 3]),
                simple(1, 40, KEY, &[2]),
            ],
        ),
    ]));
    assert!(matches!(demuxer.next_packet(), Err(Error::Invalid { .. })));
    assert_eq!(
        demuxer.next_packet().unwrap().unwrap().timestamp,
        millis(40)
    );
    assert_eq!(demuxer.next_packet().unwrap(), None);
}

#[test]
fn damage_to_the_structure_ends_the_packets() {
    let good = simple(1, 0, KEY, &[1]);
    let bad: [Vec<u8>; 6] = [
        // Not an element, one larger than the cluster, one of unknown size
        vec![0; 12],
        common::header(0xA3, 1_000),
        common::unknown(0xA3, &[0x81, 0, 0, 0]),
        // Blocks without room for their header
        element(0xA3, &[0x81, 0]),
        master(0xA0, &[element(0xA1, &[0x81])]),
        // A child larger than its group
        master(0xA0, &[common::header(0xA1, 100)]),
    ];
    for (index, bad) in bad.into_iter().enumerate() {
        let mut demuxer = open(file(&[
            tracks(),
            cluster(0, &[good.clone(), bad]),
            element(common::TAGS, &[0; 200]),
        ]));
        assert!(demuxer.next_packet().unwrap().is_some());
        assert!(
            matches!(demuxer.next_packet(), Err(Error::Invalid { .. })),
            "{index}"
        );
        assert!(demuxer.next_packet().unwrap().is_none());
        // Going back works
        assert_eq!(demuxer.seek(millis(0), None).unwrap(), Some(millis(0)));
        assert!(demuxer.next_packet().unwrap().is_some());
    }

    // A block before its cluster's timestamp
    let untimed = element(
        common::CLUSTER,
        &element(0xA3, &block_data(1, 0, KEY, &[1])),
    );
    let mut demuxer = open(file(&[tracks(), untimed]));
    assert!(matches!(demuxer.next_packet(), Err(Error::Invalid { .. })));
}

#[test]
fn truncated_files_give_what_is_whole_and_an_error() {
    let bytes = movie(Index::None);
    let whole = read_all(&mut open(bytes.clone()));
    let mut last = 0;
    // Every cut at or after the first cluster, but for those inside its header, which leave
    // nothing to open
    let start = bytes.len() - 4 * cluster_size();
    for length in std::iter::once(start).chain(start + 12..bytes.len()) {
        let mut demuxer = open(bytes[..length].to_vec());
        let mut packets = vec![];
        let error = loop {
            match demuxer.next_packet() {
                Ok(packet) => packets.push(packet.expect("a cut is an error")),
                Err(error) => break error,
            }
        };
        assert!(
            matches!(error, Error::UnexpectedEof { .. }),
            "{length}: {error}"
        );
        assert_eq!(packets, whole[..packets.len()]);
        assert!(packets.len() >= last);
        last = packets.len();
        assert!(demuxer.next_packet().unwrap().is_none());
    }
    assert_eq!(last, whole.len() - 1);
}

/// The size of each of the clusters of [`movie`]: a header, a timestamp, and seven blocks.
const fn cluster_size() -> usize {
    12 + 17 + 7 * (9 + 4 + 2)
}
