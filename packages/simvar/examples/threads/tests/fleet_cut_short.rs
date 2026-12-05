//! A fleet run that fails while others are in flight ends the fleet, cutting those runs
//! short: they are reported as cancelled, never as passes, and never verified (a replay of a
//! cut-short run would run to its end, and differ from it).
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod common;

use common::{CutShort, Recorder, assert_cut_short, set_env};

#[test]
fn runs_cut_short_by_a_failure_are_cancelled_and_not_verified() {
    set_env(&[
        ("SIMULATOR_RUNS", "8"),
        ("SIMULATOR_MAX_PARALLEL", "4"),
        ("SIMULATOR_VERIFY_DETERMINISM", "1"),
    ]);
    let recorder = Recorder::install();
    let results = simvar::run_simulation(CutShort::new(4)).unwrap();
    assert_cut_short(&results, &recorder.events(), 4);
}
