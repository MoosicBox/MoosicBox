//! Demuxing real files, made by `packages/video_pipeline/test_fixtures/generate.sh`. Without
//! them there is nothing to test, and the tests pass.
//!
//! Where `title.mkv.packets.csv` lies next to `title.mkv`, the packets must be those it lists.
//! It is what this prints:
//!
//! ```text
//! ffprobe -v error -show_entries packet=stream_index,pts,size,flags -of csv=p=0 title.mkv
//! ```
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    collections::BTreeMap,
    fs::File,
    path::{Path, PathBuf},
};

use moosicbox_matroska::{Demuxer, Packet, Track, TrackKind};
use moosicbox_video_pipeline_models::{Rational, Timestamp};

/// The Matroska files in `directory` and below.
fn matroska_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for path in entries.map(|x| x.unwrap().path()) {
        if path.is_dir() {
            matroska_files(&path, files);
        } else if path.extension().is_some_and(|x| x == "mkv" || x == "webm") {
            files.push(path);
        }
    }
}

#[test]
fn generated_files_demux_and_seek() {
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../video_pipeline/test_fixtures/generated");
    let mut files = vec![];
    matroska_files(&directory, &mut files);
    if files.is_empty() {
        eprintln!("skipped: no Matroska files in {}", directory.display());
        return;
    }
    for path in files {
        check(&path);
    }
}

fn check(path: &Path) {
    let name = path.display();
    let mut demuxer =
        Demuxer::open(File::open(path).unwrap()).unwrap_or_else(|error| panic!("{name}: {error}"));
    let packets: Vec<_> = demuxer
        .packets()
        .collect::<Result<_, _>>()
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    let mut list = path.as_os_str().to_owned();
    list.push(".packets.csv");
    if let Ok(list) = std::fs::read_to_string(&list) {
        compare(&name.to_string(), demuxer.tracks(), &packets, &list);
    }
    let mut by_track = BTreeMap::<_, Vec<_>>::new();
    for packet in &packets {
        by_track.entry(packet.track).or_default().push(packet);
    }
    for (number, packets) in by_track {
        let track = demuxer.track(number).unwrap().clone();
        assert!(
            packets[0].keyframe,
            "{name}: track {number} starts with a keyframe"
        );
        if track.kind == TrackKind::Audio {
            let ordered = packets.is_sorted_by_key(|x| x.timestamp);
            assert!(ordered, "{name}: track {number} goes back in time");
        }
        if track.kind != TrackKind::Video {
            continue;
        }
        // Every keyframe is where a seek to it, and to just before the next one, goes
        demuxer.select_tracks([number]).unwrap();
        let keyframes: Vec<_> = packets.iter().filter(|x| x.keyframe).collect();
        for (index, keyframe) in keyframes.iter().enumerate() {
            let before_next = keyframes
                .get(index + 1)
                .map(|x| Timestamp::new(x.timestamp.ticks() - 1, x.timestamp.base()));
            for to in std::iter::once(keyframe.timestamp).chain(before_next) {
                let at = demuxer.seek(to, Some(number)).unwrap();
                assert!(at.is_some(), "{name}: seek to {to}");
                let packet = demuxer.next_packet().unwrap().unwrap();
                assert_eq!(Some(packet.timestamp), at, "{name}: seek to {to}");
                assert!(
                    packet.keyframe && packet.timestamp <= to,
                    "{name}: seek to {to}"
                );
            }
        }
    }
}

/// Checks `packets` against ffprobe's `list` of them: stream index, timestamp, size, flags.
fn compare(name: &str, tracks: &[Track], packets: &[Packet], list: &str) {
    let expected: Vec<Vec<_>> = list
        .lines()
        .map(|x| x.split(',').collect())
        .filter(|x: &Vec<_>| x.len() >= 4)
        .collect();
    assert_eq!(
        packets.len(),
        expected.len(),
        "{name}: the number of packets"
    );
    for (index, (packet, expected)) in packets.iter().zip(expected).enumerate() {
        let track = &tracks[expected[0].parse::<usize>().unwrap()];
        assert_eq!(packet.track, track.number, "{name}: packet {index}");
        assert_eq!(
            packet.data.len().to_string(),
            expected[2],
            "{name}: packet {index}"
        );
        let keyframe = expected[3].starts_with('K');
        assert_eq!(packet.keyframe, keyframe, "{name}: packet {index}");
        // ffprobe subtracts the codec's delay, rounded
        let delay = i64::try_from(track.codec_delay.as_nanos()).unwrap();
        let shown = packet
            .timestamp
            .checked_sub(Timestamp::new(delay, Rational::NANOSECONDS))
            .unwrap();
        if let Ok(ticks) = expected[1].parse::<i64>() {
            let difference = shown.ticks().abs_diff(ticks);
            assert!(
                difference <= 1,
                "{name}: packet {index} is at {ticks}, not {shown}"
            );
        }
    }
}
