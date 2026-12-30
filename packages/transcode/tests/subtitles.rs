//! Subtitles drawn into the video: when they show, and that every run shows the same.

mod common;

use common::{
    HEIGHT, NTSC_NANOS, Store, WIDTH, backends, check, make,
    mkv::{self, Block},
    ntsc_millis, open, pictures, plan, rung,
};
use moosicbox_transcode::{Error, Job, models::BurnIn};
use pretty_assertions::assert_eq;
use switchy_thread::sync::Arc;

/// The luma of a white subtitle; the pictures have none.
const WHITE: u8 = 235;

/// A subpicture unit that fills the screen with the first colour for `millis`.
fn unit(millis: u32, forced: bool) -> Vec<u8> {
    let [width, height] = [WIDTH, HEIGHT].map(|x| u8::try_from(x - 1).unwrap());
    // Both fields read the same lines, each filled to its end with colour 0.
    let lines = [0u8, 0].repeat(HEIGHT / 2);
    let control = u16::try_from(4 + lines.len()).unwrap();
    let start = [
        &[0x03, 0x00, 0x00, 0x04, 0xFF, 0xFF][..],
        &[0x05, 0, 0, width, 0, 0, height],
        &[0x06, 0, 4, 0, 4, if forced { 0x00 } else { 0x01 }, 0xFF],
    ]
    .concat();
    let stop = control + 4 + u16::try_from(start.len()).unwrap();
    let after = u16::try_from(millis * 90 / 1_024).unwrap();
    let sequences = [
        &[0, 0][..],
        &stop.to_be_bytes(),
        &start,
        &after.to_be_bytes(),
        &stop.to_be_bytes(),
        &[0x02, 0xFF],
    ]
    .concat();
    let size = control + u16::try_from(sequences.len()).unwrap();
    [
        &size.to_be_bytes()[..],
        &control.to_be_bytes(),
        &lines,
        &sequences,
    ]
    .concat()
}

/// Seven seconds with subtitles from 1.5 s to 3.3 s, stored `late` milliseconds after its
/// picture, and a forced one from 5 s to 5.5 s.
fn title(late: u64) -> Arc<Vec<u8>> {
    let mut blocks = pictures(211);
    for (time, millis, forced) in [(1_500, 1_800, false), (5_000, 500, true)] {
        let at = blocks.iter().position(|x| x.time > time + late).unwrap();
        blocks.insert(
            at,
            Block {
                track: 2,
                time,
                key: true,
                data: unit(millis, forced),
            },
        );
    }
    let size = [WIDTH, HEIGHT].map(|x| u32::try_from(x).unwrap());
    let idx = format!("size: {WIDTH}x{HEIGHT}\npalette: ffffff, 000000\n");
    let tracks = [
        mkv::video(1, "V_MPEG2", NTSC_NANOS, size[0], size[1]),
        mkv::vobsub(2, &idx),
    ];
    Arc::new(mkv::file(7_000, &tracks, &blocks))
}

const fn burn_in(forced_only: bool) -> Option<BurnIn> {
    Some(BurnIn {
        track: 2,
        forced_only,
    })
}

#[test]
fn subtitles_show_in_time_in_every_run() {
    for late in [0, 700] {
        let file = title(late);
        check(|| {
            let title = open(&file).unwrap();
            for forced_only in [false, true] {
                let mut plan = plan(&[rung("a", 48), rung("b", 24)]);
                let (plain, _) = make(&title, &plan, 0..7);
                plan.subtitles = burn_in(forced_only);
                let (whole, summary) = make(&title, &plan, 0..7);
                assert!(summary.is_complete(), "{summary:?}");
                for name in ["a", "b"] {
                    let levels = |store: &Store| -> Vec<_> {
                        (0..7).flat_map(|x| store.levels(name, x)).collect()
                    };
                    let levels = levels(&plain).into_iter().zip(levels(&whole));
                    for (index, (plain, level)) in levels.enumerate() {
                        let millis = ntsc_millis(index as u64);
                        // The end is in steps of 11 ms.
                        let shown = (!forced_only && (1_500..3_290).contains(&millis))
                            || (5_000..5_490).contains(&millis);
                        assert_eq!(level > plain, shown, "{name}: {millis} ms");
                        // Scaling blends the edge of the screen.
                        assert!(!shown || name == "b" || level == WHITE);
                    }
                }
                for start in 1..7 {
                    let (part, _) = make(&title, &plan, start..7);
                    for index in start..7 {
                        for name in ["a", "b"] {
                            assert!(
                                part.segment(name, index) == whole.segment(name, index),
                                "segment {index} of {name} from {start}"
                            );
                        }
                    }
                }
            }
        });
    }
}

#[test]
fn a_subtitle_stored_too_late_is_left_out_of_every_run() {
    let file = title(1_300);
    check(|| {
        let title = open(&file).unwrap();
        let mut plan = plan(&[rung("a", 48)]);
        plan.subtitles = burn_in(false);
        for start in [0, 1, 2, 3, 5] {
            let (store, _) = make(&title, &plan, start..7);
            for index in start..7 {
                assert!(!store.levels("a", index).contains(&WHITE));
            }
        }
    });
}

#[test]
fn only_tracks_of_bitmaps_can_be_drawn() {
    let file = title(0);
    check(|| {
        let title = open(&file).unwrap();
        let mut plan = plan(&[rung("a", 48)]);
        for track in [1, 3] {
            plan.subtitles = Some(BurnIn {
                track,
                forced_only: false,
            });
            let store = Arc::new(Store::default());
            let refused = Job::start(&title, &plan, 0..7, &backends(), store);
            assert!(matches!(refused, Err(Error::NoSubtitleTrack(x)) if x == track));
        }
    });
}
