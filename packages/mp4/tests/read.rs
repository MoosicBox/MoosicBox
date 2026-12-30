//! Reading layouts this crate does not write, and malformed files.
//!
//! The default case count of the fuzzing keeps `cargo test` fast. Set `PROPTEST_CASES` for a
//! longer run, e.g. `PROPTEST_CASES=200000 cargo test --release -p moosicbox_mp4 --test read`.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod common;

use common::{fragment, init, sample};
use moosicbox_mp4::{BoxRef, Boxes, Error, Fragment, InitSegment};
use proptest::prelude::*;

fn boxed(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let size = u32::try_from(data.len() + 8).unwrap();
    [&size.to_be_bytes(), &kind[..], data].concat()
}

fn words(kind: [u8; 4], words: &[u32]) -> Vec<u8> {
    let data: Vec<_> = words.iter().flat_map(|x| x.to_be_bytes()).collect();
    boxed(kind, &data)
}

/// A fragment of `runs` with the `tfhd` fields `header`, before four bytes of data.
fn file(header: &[u32], runs: &[Vec<u8>]) -> Vec<u8> {
    let traf = [
        words(*b"tfhd", header),
        words(*b"tfdt", &[0, 500]),
        runs.concat(),
    ];
    let moof = [words(*b"mfhd", &[0, 1]), boxed(*b"traf", &traf.concat())];
    [
        boxed(*b"moof", &moof.concat()),
        boxed(*b"mdat", &[1, 2, 3, 4]),
    ]
    .concat()
}

#[test]
fn boxes_come_in_three_size_forms() {
    let long = [&[0, 0, 0, 1], b"free", &17_u64.to_be_bytes()[..], &[7]].concat();
    let rest = [&[0, 0, 0, 0], b"mdat", &[8, 9][..]].concat();
    let bytes = [long, boxed(*b"free", &[]), rest].concat();
    let boxes: Vec<_> = Boxes::new(&bytes, 100).map(Result::unwrap).collect();
    let summary: Vec<_> = boxes
        .iter()
        .map(|x| (x.offset, x.data_offset, x.data))
        .collect();
    assert_eq!(
        summary,
        [(100, 116, &[7][..]), (117, 125, &[]), (125, 133, &[8, 9])]
    );
}

#[test]
fn boxes_with_impossible_sizes_end_the_walk() {
    for size in [2_u32, 7, 9, u32::MAX] {
        let bytes = [&size.to_be_bytes(), &b"free"[..]].concat();
        let mut boxes = Boxes::new(&bytes, 0);
        assert!(
            matches!(boxes.next(), Some(Err(Error::Malformed { offset: 0, .. }))),
            "{size}"
        );
        assert!(boxes.next().is_none());
    }
    assert!(Boxes::new(&[0; 5], 0).next().unwrap().is_err());
}

#[test]
fn defaults_fill_in_what_runs_leave_out() {
    // Defaults: 10 ticks, 1 byte, not a keyframe
    let header = [0x02_0038, 1, 10, 1, 0x0001_0000];
    let size = u32::try_from(file(&header, &[words(*b"trun", &[0x05, 2, 0, 0])]).len()).unwrap();
    // The first sample has its own flags, and a second run follows the first. Its header has
    // 16 bytes, so the data moves by 20 with its one field.
    let runs = [
        words(*b"trun", &[0x05, 2, size - 4 + 20, 0x0200_0000]),
        words(*b"trun", &[0x100, 1, 99]),
    ];
    let read = Fragment::read_all(&file(&header, &runs)).unwrap();
    let track = &read[0].tracks[0];
    assert_eq!((track.track_id, track.base_decode_time), (1, 500));
    assert_eq!(
        track.samples,
        [
            sample(&[1], 10, 0, true),
            sample(&[2], 10, 0, false),
            sample(&[3], 99, 0, false),
        ]
    );
}

#[test]
fn unsupported_and_broken_fragments_are_refused() {
    let run = |fields: &[u32]| vec![words(*b"trun", fields)];
    let read = |header: &[u32], runs: &[Vec<u8>]| Fragment::read_all(&file(header, runs));
    // Offsets from elsewhere
    assert!(matches!(read(&[0, 1], &[]), Err(Error::Unsupported(_))));
    assert!(matches!(
        read(&[1, 1, 0, 0], &[]),
        Err(Error::Unsupported(_))
    ));
    let malformed = [
        // Samples outside of the file, on either side
        run(&[0x201, 1, 0, 10_000]),
        run(&[0x201, 1, 1 << 31, 1]),
        // More samples than fields, or than bytes
        run(&[0x200, 3, 1]),
        run(&[0, u32::MAX]),
        // Not signed in version 0
        run(&[0x800, 1, 1 << 31]),
    ];
    for (index, runs) in malformed.iter().enumerate() {
        let result = read(&[0x02_0000, 1], runs);
        assert!(
            matches!(result, Err(Error::Malformed { .. })),
            "{index}: {result:?}"
        );
    }
}

#[test]
fn headers_without_their_boxes_are_refused() {
    assert!(matches!(
        InitSegment::from_bytes(&[]),
        Err(Error::Malformed { .. })
    ));
    let bytes = init().to_vec().unwrap();
    for kind in [
        b"mvhd", b"tkhd", b"mdhd", b"stsd", b"avcC", b"esds", b"dOps", b"elst",
    ] {
        let mut bytes = bytes.clone();
        let at = bytes.windows(4).position(|x| x == kind).unwrap();
        bytes[at] = b'?';
        let result = InitSegment::from_bytes(&bytes);
        assert!(matches!(result, Err(Error::Malformed { .. })), "{result:?}");
    }
    let mut other = bytes;
    let at = other.windows(4).position(|x| x == b"avc1").unwrap();
    other[at..at + 4].copy_from_slice(b"mp4v");
    assert!(matches!(
        InitSegment::from_bytes(&other),
        Err(Error::Unsupported(_))
    ));
}

/// Reads `bytes` in every way there is.
fn exercise(bytes: &[u8]) {
    fn walk(boxes: Boxes<'_>, depth: usize) {
        for child in boxes.map_while(Result::ok) {
            if depth < 8 {
                walk(BoxRef::children(&child), depth + 1);
            }
        }
    }
    walk(Boxes::new(bytes, 0), 0);
    let _ = InitSegment::from_bytes(bytes);
    if let Ok(fragments) = Fragment::read_all(bytes) {
        for track in fragments.iter().flat_map(|x| &x.tracks) {
            assert!(track.samples.len() <= bytes.len());
        }
    }
}

proptest! {
    #[test]
    fn arbitrary_bytes_are_survived(bytes in prop::collection::vec(any::<u8>(), 0..300)) {
        exercise(&bytes);
    }

    #[test]
    fn damaged_files_are_survived(
        changes in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
        fragments_only in any::<bool>(),
        end in any::<prop::sample::Index>(),
        cut in any::<bool>(),
    ) {
        let start = if fragments_only { vec![] } else { init().to_vec().unwrap() };
        let mut bytes = [start, fragment().to_vec().unwrap()].concat();
        for (at, value) in changes {
            let at = at.index(bytes.len());
            bytes[at] = value;
        }
        if cut {
            bytes.truncate(end.index(bytes.len()));
        }
        exercise(&bytes);
    }
}
