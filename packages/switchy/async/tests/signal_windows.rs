//! Console events reach a Windows program that listens for them, and leave it time to clean up.
#![cfg(all(
    windows,
    feature = "signal",
    feature = "time",
    any(feature = "tokio", feature = "native"),
    not(feature = "simulator")
))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use switchy_async::{signal::windows, time::sleep};
use switchy_pty::{PtyOptions, PtyPair, PtySize, SpawnCommand};

/// Names, for the test run as a program in a console of its own, the file it reports in.
const REPORT: &str = "SWITCHY_SIGNAL_TEST_REPORT";
/// Longer than anything here takes.
const LONG: Duration = Duration::from_secs(60);

fn wait_for(report: &Path, wanted: &str) {
    let started = Instant::now();
    loop {
        let found = fs::read_to_string(report).unwrap_or_default();
        if found == wanted {
            return;
        }
        assert!(
            started.elapsed() < LONG,
            "reported {found:?}, not {wanted:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The program: it listens, and once its window closes takes a moment to clean up.
fn program(report: &str) {
    switchy_async::Builder::new()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut closed = windows::ctrl_close().unwrap();
            fs::write(report, "listening").unwrap();
            closed.recv().await;
            sleep(Duration::from_millis(500)).await;
            fs::write(report, "cleaned up").unwrap();
        });
}

#[test]
fn a_program_whose_window_closes_has_time_to_clean_up() {
    if let Ok(report) = std::env::var(REPORT) {
        return program(&report);
    }
    let report = std::env::temp_dir().join(format!("switchy-signal-{}", std::process::id()));
    let PtyPair { master, slave } = PtyPair::open_with(
        PtySize::new(80, 24),
        PtyOptions {
            inherit_cursor: false,
            ..PtyOptions::default()
        },
    )
    .unwrap();
    // Closing a console waits for its output to be read.
    let mut output = master.try_clone_reader().unwrap();
    let reading = std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));
    let mut command = SpawnCommand::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "a_program_whose_window_closes_has_time_to_clean_up",
        ])
        .env(REPORT, &report);
    let mut child = slave.spawn(&command).unwrap();
    wait_for(&report, "listening");
    drop(slave);
    drop(master);
    wait_for(&report, "cleaned up");
    child.wait().unwrap();
    let _ = reading.join().unwrap();
    fs::remove_file(&report).unwrap();
}
