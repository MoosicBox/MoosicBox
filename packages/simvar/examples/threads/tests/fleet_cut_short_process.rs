//! As `fleet_cut_short`, verifying runs in fresh processes
//! (`SIMULATOR_VERIFY_DETERMINISM=process`): no run cut short is replayed.
//!
//! A verified run is replayed by running this program again, so this test has its own `main`
//! (`harness = false`): started as a replay (`SIMULATOR_DIGEST_OUT` set), it runs the one run
//! asked for and reports what it observed.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod common;

use common::{CutShort, Recorder, assert_cut_short, set_env};

fn main() {
    if std::env::var_os("SIMULATOR_DIGEST_OUT").is_some() {
        simvar::run_simulation(CutShort::new(4)).unwrap();
        return;
    }
    set_env(&[
        ("SIMULATOR_RUNS", "8"),
        ("SIMULATOR_MAX_PARALLEL", "4"),
        ("SIMULATOR_VERIFY_DETERMINISM", "process"),
    ]);
    let recorder = Recorder::install();
    let results = simvar::run_simulation(CutShort::new(4)).unwrap();
    assert_cut_short(&results, &recorder.events(), 4);
    println!("fleet_cut_short_process: runs cut short were cancelled, not replayed");
}
