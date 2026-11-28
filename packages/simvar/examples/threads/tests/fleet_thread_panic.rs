//! A panic on a thread of a fleet run that no one joins fails that run (and, stopping on
//! failures, ends the fleet), rather than ending the fleet with no failure reported.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod common;

use std::time::Duration;

use common::set_env;
use simvar::{Sim, SimBootstrap, SimConfig};

/// A run whose client starts a thread that panics, and finishes without joining it.
struct DetachedPanic;

impl SimBootstrap for DetachedPanic {
    fn build_sim(&self, mut config: SimConfig) -> SimConfig {
        config.duration = Duration::from_secs(1);
        config
    }

    fn on_start(&self, sim: &mut impl Sim) {
        sim.client("detached", async move {
            drop(switchy_thread::thread::spawn(|| {
                panic!("a detached thread panicked")
            }));
            switchy_thread::thread::yield_now();
            Ok(())
        });
    }
}

#[test]
fn a_panic_on_an_unjoined_thread_fails_its_fleet_run() {
    set_env(&[("SIMULATOR_RUNS", "4"), ("SIMULATOR_MAX_PARALLEL", "1")]);
    let results = simvar::run_simulation(DetachedPanic).unwrap();
    let failed = results.iter().filter(|result| !result.is_success()).count();
    assert_eq!(failed, 1, "{results:?}");
    assert!(
        results
            .iter()
            .any(|result| result.to_string().contains("a detached thread panicked")),
        "{results:?}"
    );
}
