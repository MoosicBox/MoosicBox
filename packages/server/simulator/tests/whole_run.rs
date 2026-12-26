//! Whole simulations of the server, several seeds each. Every run is replayed, and must do the
//! same again.

use std::{
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use moosicbox_server_simulator::{
    client::{self, fault_injector::bounce_server, health_checker::health_check},
    handle_actions,
    host::moosicbox_server::{self, HOST, PORT},
};
use moosicbox_session::{
    models::{
        CreateSession, CreateSessionPlaylist, CreateSessionSchedule, ScheduleAction, ScheduleWhen,
    },
    schedule::{get_schedule_runs, now_millis},
};
use simvar::{
    Sim, SimBootstrap, SimConfig, SimResult,
    switchy::{random::rng, time::simulator::step_multiplier},
};
use switchy_async::time::sleep;
use switchy_database::{profiles::PROFILES, simulator::SimulationDatabase};

const RUNS: usize = 8;
const BOUNCES: usize = 5;

/// The simulator itself, as it is run by hand, for long enough that it checks the server's
/// health twice.
#[test]
fn the_simulator_succeeds() {
    let output = Command::new(env!("CARGO_BIN_EXE_moosicbox_server_simulator"))
        .env("ENABLE_ASSERT", "1")
        .env("NO_TUI", "1")
        .env("RUST_LOG", "moosicbox_server=info")
        .env("SIMULATOR_DURATION", "130s")
        .env("SIMULATOR_RUNS", "2")
        .env("SIMULATOR_SEED", "1")
        .env("SIMULATOR_VERIFY_DETERMINISM", "process")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert_eq!(stdout.matches("successful=true").count(), 2, "{stdout}");
    let checks = stdout.matches("Healthy").count() + stderr.matches("Healthy").count();
    assert_eq!(checks, 4, "{stdout}\n{stderr}");
}

struct Bouncing {
    completed: Arc<AtomicUsize>,
}

impl SimBootstrap for Bouncing {
    fn build_sim(&self, mut config: SimConfig) -> SimConfig {
        *config.duration(Duration::from_secs(20))
    }

    fn on_start(&self, sim: &mut impl Sim) {
        moosicbox_server::start(sim);
        client::health_checker::start(sim);

        let completed = self.completed.clone();
        sim.client("Bouncer", async move {
            let addr = format!("{HOST}:{PORT}");
            for _ in 0..BOUNCES {
                health_check(&addr).await?;
                bounce_server(rng().gen_bool(0.5)).await;
                // The host restarts between two steps
                sleep(Duration::from_millis(2 * step_multiplier())).await;
            }
            health_check(&addr).await?;
            assert_schedules_run().await;
            completed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    }

    fn on_step(&self, sim: &mut impl Sim) {
        handle_actions(sim);
    }
}

/// Checks that the server runs a session's schedule that is due, which it does in a task that lives
/// as long as the server.
#[allow(clippy::default_trait_access)]
async fn assert_schedules_run() {
    const PROFILE: &str = "whole_run";

    let db = SimulationDatabase::new().unwrap();
    moosicbox_schema::migrate_library(&db).await.unwrap();
    let db = PROFILES.add_fetch(PROFILE, Arc::new(Box::new(db)));
    let session = moosicbox_session::create_session(
        &db,
        &CreateSession {
            name: "test".to_string(),
            audio_zone_id: None,
            playlist: CreateSessionPlaylist::default(),
            media_quality: Default::default(),
        },
    )
    .await
    .unwrap();
    moosicbox_session::set_session_schedule(
        &db,
        &CreateSessionSchedule {
            session_id: session.id,
            action: ScheduleAction::Stop,
            when: ScheduleWhen::At { at: now_millis() },
            time_zone: None,
            fade_in_seconds: None,
            stop_after_minutes: None,
        },
    )
    .await
    .unwrap();

    let mut steps = 0;
    while get_schedule_runs(&db, session.id).await.unwrap().is_empty() {
        assert!(steps < 1000, "the server never ran the schedule");
        steps += 1;
        sleep(Duration::from_millis(step_multiplier())).await;
    }
    PROFILES.remove(PROFILE);
}

#[test]
fn the_server_works_again_after_every_bounce() {
    for (name, value) in [
        ("ENABLE_ASSERT", "1"),
        ("NO_TUI", "1"),
        ("SIMULATOR_MAX_PARALLEL", "1"),
        ("SIMULATOR_RUNS", "8"),
        ("SIMULATOR_SEED", "1"),
        ("SIMULATOR_VERIFY_DETERMINISM", "1"),
    ] {
        // SAFETY: the only other test reads and writes nothing of this process's environment
        // but to pass it on, and sets these itself
        unsafe { std::env::set_var(name, value) };
    }

    let completed = Arc::new(AtomicUsize::new(0));
    let results = simvar::run_simulation(Bouncing {
        completed: completed.clone(),
    })
    .unwrap();

    assert_eq!(results.len(), RUNS);
    for result in &results {
        assert!(matches!(result, SimResult::Success { .. }), "{result}");
    }
    // Each run and its replay
    assert_eq!(completed.load(Ordering::SeqCst), 2 * RUNS);
}
