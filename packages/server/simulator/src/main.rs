//! `MoosicBox` server simulator binary.
//!
//! This binary runs the deterministic simulation of the `MoosicBox` server for testing purposes.
//! It coordinates the server host and client simulators (health checker and fault injector)
//! to verify system behavior under various conditions.
//!
//! # Usage
//!
//! ```sh
//! cargo run -p moosicbox_server_simulator
//! ```
//!
//! Runs execute one after another, unless `SIMULATOR_MAX_PARALLEL` says otherwise.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::process::ExitCode;

use moosicbox_server_simulator::{client, handle_actions, host};
use simvar::{Sim, SimBootstrap, run_simulation};

/// Main simulator bootstrap for running the `MoosicBox` server simulation.
///
/// Implements `SimBootstrap` to coordinate the server and client components.
pub struct Simulator;

impl SimBootstrap for Simulator {
    fn on_start(&self, sim: &mut impl Sim) {
        host::moosicbox_server::start(sim);

        client::health_checker::start(sim);
        client::fault_injector::start(sim);
    }

    fn on_step(&self, sim: &mut impl Sim) {
        handle_actions(sim);
    }
}

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    // The server keeps some of its state (profiles, databases, event listeners) for the whole
    // process. Runs next to each other would share it, and a seed would not always do the same.
    if std::env::var_os("SIMULATOR_MAX_PARALLEL").is_none() {
        // SAFETY: no other thread has started yet
        unsafe { std::env::set_var("SIMULATOR_MAX_PARALLEL", "1") };
    }

    let results = run_simulation(Simulator)?;

    // A run cut short (by a failure, which is reported too, or a stop) did not fail.
    if results.iter().any(simvar::SimResult::is_failure) {
        return Ok(ExitCode::FAILURE);
    }

    Ok(ExitCode::SUCCESS)
}
