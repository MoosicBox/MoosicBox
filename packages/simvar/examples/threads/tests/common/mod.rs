//! Shared by the fleet control tests: a bank that reports a fingerprint of each run, and an
//! observer that keeps every event.
//!
//! Each test file holds a single test: the harness reads its settings from the environment
//! once per process, so every test sets them first, in a process of its own.

// Each test binary uses only part of this module.
#![allow(dead_code)]

use std::{
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use simvar::{
    Sim, SimBootstrap, SimConfig, SimResult,
    observer::{RunId, RunKind, SimEvent, SimObserver},
};
use simvar_threads_example::{ACCOUNTS, STARTING_BALANCE, run_bank};

/// What a run did, as the bank reports it at its end: two runs that did the same thing
/// report the same fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint {
    /// The run's thread scheduler's hash of every decision.
    pub trace_hash: u64,
    /// The scheduling decisions made.
    pub decisions: u64,
    /// The run's simulated wall clock, in milliseconds since the Unix epoch.
    pub now_millis: u128,
    /// The bank's final total.
    pub total: u64,
}

/// The bank, reporting a [`Fingerprint`] of each run as telemetry before checking it.
#[derive(Debug, Clone, Copy)]
pub struct TracedBank {
    /// Lose updates under some interleavings (see `BankBootstrap::racy`).
    pub racy: bool,
}

impl SimBootstrap for TracedBank {
    fn build_sim(&self, mut config: SimConfig) -> SimConfig {
        config.duration = Duration::from_secs(1);
        config
    }

    fn on_start(&self, sim: &mut impl Sim) {
        let racy = self.racy;
        sim.client("bank", async move {
            let total: u64 = run_bank(false, racy).iter().sum();
            let scheduler = switchy_thread::simulator::scheduler();
            simvar::emit(Arc::new(Fingerprint {
                trace_hash: scheduler.trace_hash(),
                decisions: scheduler.decisions(),
                now_millis: simvar::switchy::time::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_millis(),
                total,
            }));
            assert_eq!(
                total,
                STARTING_BALANCE * ACCOUNTS as u64,
                "money was created or destroyed"
            );
            Ok(())
        });
    }
}

/// Keeps every event (telemetry other than a [`Fingerprint`] is dropped) and lets a test
/// wait for one.
#[derive(Default)]
pub struct Recorder {
    events: Mutex<Vec<SimEvent>>,
    changed: Condvar,
}

impl SimObserver for Recorder {
    fn event(&self, event: SimEvent) {
        if let SimEvent::Telemetry { payload, .. } = &event
            && !payload.is::<Fingerprint>()
        {
            return;
        }
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
        self.changed.notify_all();
    }
}

impl Recorder {
    /// A recorder registered with the harness.
    pub fn install() -> Arc<Self> {
        let recorder = Arc::new(Self::default());
        simvar::add_observer(recorder.clone());
        recorder
    }

    /// Every event so far.
    pub fn events(&self) -> Vec<SimEvent> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Wait (up to a minute) until `done` holds for the events so far.
    ///
    /// # Panics
    ///
    /// * If it does not within a minute
    pub fn wait_until(&self, what: &str, done: impl Fn(&[SimEvent]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        while !done(&events) {
            let left = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            events = self
                .changed
                .wait_timeout(events, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        drop(events);
    }
}

/// A finished run as the events describe it.
#[derive(Debug, Clone, Copy)]
pub struct Run {
    pub id: RunId,
    pub kind: RunKind,
    pub worker: u64,
    pub seed: u64,
    pub epoch_offset: u64,
    pub success: bool,
    /// Cut short before it finished (by another run's failure or a stop).
    pub cancelled: bool,
    pub fingerprint: Option<Fingerprint>,
}

/// Every finished run, in the order they finished.
pub fn finished_runs(events: &[SimEvent]) -> Vec<Run> {
    events
        .iter()
        .filter_map(|event| match event {
            SimEvent::RunFinished {
                id,
                success,
                cancelled,
                ..
            } => Some((*id, *success, *cancelled)),
            _ => None,
        })
        .map(|(id, success, cancelled)| {
            let (kind, worker, seed, epoch_offset) = events
                .iter()
                .find_map(|event| match event {
                    SimEvent::RunStarted {
                        id: started,
                        kind,
                        worker,
                        seed,
                        epoch_offset,
                        ..
                    } if *started == id => Some((*kind, *worker, *seed, *epoch_offset)),
                    _ => None,
                })
                .expect("a finished run started");
            let fingerprint = events.iter().find_map(|event| match event {
                SimEvent::Telemetry { id: of, payload } if *of == id => {
                    payload.downcast_ref::<Fingerprint>().copied()
                }
                _ => None,
            });
            Run {
                id,
                kind,
                worker,
                seed,
                epoch_offset,
                success,
                cancelled,
                fingerprint,
            }
        })
        .collect()
}

/// Set the harness's environment. Call before anything else in the test.
pub fn set_env(vars: &[(&str, &str)]) {
    for (name, value) in vars.iter().copied().chain([("NO_TUI", "1")]) {
        // SAFETY: every test sets its environment first, before starting any thread.
        unsafe { std::env::set_var(name, value) };
    }
}

/// A fleet whose first run fails once `in_flight` runs have started, while the others are
/// still running: they run far longer than the failing one, and are cut short by it.
#[derive(Debug, Clone)]
pub struct CutShort {
    /// Runs started so far (in-process replays included).
    started: Arc<AtomicU64>,
    in_flight: u64,
}

impl CutShort {
    pub fn new(in_flight: u64) -> Self {
        Self {
            started: Arc::new(AtomicU64::new(0)),
            in_flight,
        }
    }
}

impl SimBootstrap for CutShort {
    fn build_sim(&self, mut config: SimConfig) -> SimConfig {
        // Far longer than the failing run waits for the others to start.
        config.duration = Duration::from_secs(100);
        config
    }

    fn on_start(&self, sim: &mut impl Sim) {
        let first = self.started.fetch_add(1, Ordering::SeqCst) == 0
            // A replay in a fresh process (of a run cut short, before the fix) only runs.
            && std::env::var_os("SIMULATOR_DIGEST_OUT").is_none();
        let started = Arc::clone(&self.started);
        let in_flight = self.in_flight;
        sim.client("worker", async move {
            if first {
                while started.load(Ordering::SeqCst) < in_flight {
                    simvar::switchy::unsync::time::sleep(Duration::from_millis(1)).await;
                }
                return Err(Box::new(std::io::Error::other("the first run failed"))
                    as Box<dyn std::error::Error + Send>);
            }
            loop {
                simvar::switchy::unsync::time::sleep(Duration::from_millis(1)).await;
            }
        });
    }
}

/// `results` and `events` show one failed run and `in_flight - 1` runs cut short by it: no
/// other failure, no determinism failure, and no run cut short counted as a pass.
pub fn assert_cut_short(results: &[SimResult], events: &[SimEvent], in_flight: u64) {
    let failed: Vec<_> = results.iter().filter(|r| r.is_failure()).collect();
    assert_eq!(failed.len(), 1, "{results:#?}");
    assert!(
        failed[0].to_string().contains("the first run failed"),
        "{}",
        failed[0]
    );
    assert!(
        results
            .iter()
            .all(|r| !r.to_string().contains("non-deterministic")),
        "{results:#?}"
    );
    // The runs in flight when it failed, and no more: the fleet ended.
    assert_eq!(results.len() as u64, in_flight, "{results:#?}");
    assert!(results.iter().all(|r| !r.is_success()), "{results:#?}");
    let cancelled = results.iter().filter(|r| r.is_cancelled()).count() as u64;
    assert_eq!(cancelled, in_flight - 1, "{results:#?}");

    // Observers hear the same: one failure, the rest cancelled, no replay (no verify run).
    let runs = finished_runs(events);
    assert_eq!(runs.len() as u64, in_flight, "{runs:#?}");
    assert!(
        runs.iter().all(|run| run.kind == RunKind::Fleet),
        "{runs:#?}"
    );
    assert!(runs.iter().all(|run| !run.success), "{runs:#?}");
    assert_eq!(
        runs.iter().filter(|run| run.cancelled).count() as u64,
        in_flight - 1,
        "{runs:#?}"
    );

    let status = simvar::control().status();
    assert_eq!(status.active, 0, "{status:?}");
    assert_eq!(status.failed, 1, "{status:?}");
    assert_eq!(status.completed, 1, "{status:?}");
    assert_eq!(status.cancelled, in_flight - 1, "{status:?}");
}
