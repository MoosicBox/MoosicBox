//! Property-based fuzzing of the demuxer.
//!
//! Any input must open or fail, and be read to an end, without a panic, an endless loop, or
//! more packet data than the input can hold. Inputs are arbitrary bytes, arbitrary
//! trees of elements the demuxer knows, and valid files with bytes changed, removed or
//! repeated.
//!
//! The default case count keeps `cargo test` fast. Set `PROPTEST_CASES` for a longer run,
//! e.g. `PROPTEST_CASES=200000 cargo test --release -p moosicbox_matroska --test fuzz`.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod common;

use std::io::Cursor;

use common::{Index, KEY};
use moosicbox_matroska::Demuxer;
use moosicbox_video_pipeline_models::{Rational, Timestamp};
use proptest::prelude::*;

/// Every element id with a meaning to the demuxer.
const IDS: [u32; 48] = [
    0x1A45_DFA3,
    0x1853_8067,
    0x114D_9B74,
    0x4DBB,
    0x53AB,
    0x53AC,
    0x1549_A966,
    0x002A_D7B1,
    0x4489,
    0x7BA9,
    0x1654_AE6B,
    0xAE,
    0xD7,
    0x73C5,
    0x83,
    0x0023_E383,
    0x86,
    0x63A2,
    0x56AA,
    0xE0,
    0x9A,
    0x9D,
    0xB0,
    0xBA,
    0x54AA,
    0x54B0,
    0x54BA,
    0x55B0,
    0x55B1,
    0xE1,
    0xB5,
    0x9F,
    0x6D80,
    0x6240,
    0x5031,
    0x5034,
    0x4254,
    0x4255,
    0x1C53_BB6B,
    0xBB,
    0xB7,
    0xF1,
    0x1F43_B675,
    0xE7,
    0xA3,
    0xA0,
    0xA1,
    0xEC,
];

/// Reads everything `bytes` has to give.
fn exercise(bytes: Vec<u8>, seeks: &[(i64, Option<u64>)]) {
    let length = bytes.len();
    let Ok(mut demuxer) = Demuxer::open(Cursor::new(bytes)) else {
        return;
    };
    for track in demuxer.tracks() {
        let _ = (
            track.video_codec(),
            track.codec_config(),
            track.frame_rate(),
        );
    }
    read(&mut demuxer, length);
    for (to, track) in seeks {
        let to = Timestamp::new(*to, Rational::MILLISECONDS);
        if demuxer.seek(to, *track).is_ok() {
            read(&mut demuxer, length);
        }
    }
}

fn read(demuxer: &mut Demuxer<Cursor<Vec<u8>>>, length: usize) {
    // A block has at least 6 bytes and at most 256 frames
    let most = (length / 6 + 1) * 256;
    let mut calls = 0;
    // Damaged blocks are errors with more after them
    while !matches!(demuxer.next_packet(), Ok(None)) {
        calls += 1;
        assert!(calls <= most, "the demuxer does not come to an end");
    }
}

fn seeks() -> impl Strategy<Value = Vec<(i64, Option<u64>)>> {
    let to = prop_oneof![3 => -100_i64..5_000, 1 => any::<i64>()];
    prop::collection::vec((to, prop::option::of(1_u64..4)), 0..4)
}

/// An element with whatever it may contain, of known or unknown size, or a wrong one.
fn tree() -> impl Strategy<Value = Vec<u8>> {
    let id = || prop::sample::select(IDS.to_vec());
    let leaf = (id(), prop::collection::vec(any::<u8>(), 0..12))
        .prop_map(|(id, data)| common::element(id, &data));
    leaf.prop_recursive(5, 64, 8, move |inner| {
        let children = prop::collection::vec(inner, 0..8);
        (id(), children, 0..12_u8).prop_map(|(id, children, size)| {
            let data = children.concat();
            match size {
                0 => common::unknown(id, &data),
                1 => [common::header(id, data.len() + 5), data].concat(),
                _ => common::element(id, &data),
            }
        })
    })
}

/// A valid file with something of everything.
fn valid() -> impl Strategy<Value = Vec<u8>> {
    let laced = || {
        common::file(&[
            common::info(1_000_000),
            common::tracks(),
            common::unknown(
                common::CLUSTER,
                &common::cluster_data(
                    10,
                    &[
                        common::simple(1, 0, KEY | 2, &[2, 1, 2, 1, 2, 2, 3]),
                        common::simple(2, 9, KEY | 6, &[2, 0x82, 0xBE, 4, 4, 5, 6]),
                        common::group(2, 20, 4, &[2, 7, 8, 9], &[common::number(0x9B, 30)]),
                    ],
                ),
            ),
        ])
    };
    prop::sample::select(vec![
        common::movie(Index::SeekHead),
        common::movie(Index::Unannounced),
        common::movie(Index::None),
        laced(),
    ])
}

proptest! {
    #[test]
    fn arbitrary_bytes_are_survived(
        bytes in prop::collection::vec(any::<u8>(), 0..400),
        header in any::<bool>(),
        seeks in seeks(),
    ) {
        let start = if header { common::ebml_header() } else { vec![] };
        exercise([start, bytes].concat(), &seeks);
    }

    #[test]
    fn arbitrary_elements_are_survived(
        elements in prop::collection::vec(tree(), 0..6),
        tracks in any::<bool>(),
        seeks in seeks(),
    ) {
        let start = if tracks { common::tracks() } else { vec![] };
        exercise(common::file(&[start, elements.concat()]), &seeks);
    }

    #[test]
    fn damaged_files_are_survived(
        bytes in valid(),
        changes in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..6),
        cut in prop::option::of((any::<prop::sample::Index>(), 1_usize..40)),
        repeat in any::<bool>(),
        seeks in seeks(),
    ) {
        let mut bytes = bytes;
        for (at, value) in changes {
            let at = at.index(bytes.len());
            bytes[at] = value;
        }
        if let Some((at, length)) = cut {
            let at = at.index(bytes.len());
            let end = (at + length).min(bytes.len());
            if repeat {
                let copy = bytes[at..end].to_vec();
                bytes.splice(at..at, copy);
            } else {
                bytes.drain(at..end);
            }
        }
        exercise(bytes, &seeks);
    }
}
