//! Runs sessions' sleep timers and scheduled starts.
//!
//! The schedules live in each profile's library database (see
//! [`moosicbox_session::schedule`]), so they survive restarts. This loop sleeps
//! until the next one is due, or until the schedules change, then sends each
//! due session its update through the websocket server, which plays or stops
//! it on whichever player it's on and tells every client. Whenever a
//! profile's schedules change, its sessions are broadcast again so clients
//! show the change.

use std::{collections::BTreeMap, sync::LazyLock, time::Duration};

use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_session::{
    models::SessionSchedule,
    schedule::{next_run_at, now_millis, schedule_update, take_due_schedules},
};
use switchy_async::util::CancellationToken;
use switchy_database::profiles::{LibraryDatabase, PROFILES};

use crate::ws::server::WsServerHandle;

/// The longest the loop sleeps without looking again, so it notices
/// changes to the clock.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// Wakes the loop when a session's schedules change.
static WAKE: LazyLock<(flume::Sender<()>, flume::Receiver<()>)> = LazyLock::new(flume::unbounded);

/// Wakes the schedule loop whenever a session's schedules change.
pub async fn init() {
    moosicbox_session::events::on_schedules_updated_event(|| async {
        let _ = WAKE.0.send(());
        Ok(())
    })
    .await;
}

/// Runs due schedules until `token` is cancelled.
pub async fn run(handle: WsServerHandle, token: CancellationToken) {
    let mut seen: BTreeMap<String, Vec<SessionSchedule>> = BTreeMap::new();

    loop {
        // Changes made before this look are seen by it; any made during it
        // stay queued and wake the loop again
        while WAKE.1.try_recv().is_ok() {}

        let mut next = None;
        for profile in PROFILES.names() {
            let Some(db) = PROFILES.get(&profile) else {
                continue;
            };
            match run_due(&handle, &profile, &db, &mut seen).await {
                Ok(at) => next = next.into_iter().chain(at).min(),
                Err(e) => log::error!("Failed to run profile '{profile}'s schedules: {e:?}"),
            }
        }

        let wait = next.map_or(MAX_WAIT, |at| {
            Duration::from_millis(at.saturating_sub(now_millis())).min(MAX_WAIT)
        });
        log::trace!("Next schedule check in {}ms", wait.as_millis());

        switchy_async::select! {
            () = token.cancelled() => {
                log::debug!("Schedules stopped");
                return;
            }
            () = switchy_async::time::sleep(wait) => {}
            _ = WAKE.1.recv_async() => {}
        }
    }
}

/// Runs a profile's due schedules, broadcasts its sessions if its schedules
/// changed since the last look, and returns when its next one is due.
async fn run_due(
    handle: &WsServerHandle,
    profile: &str,
    db: &LibraryDatabase,
    seen: &mut BTreeMap<String, Vec<SessionSchedule>>,
) -> Result<Option<u64>, DatabaseFetchError> {
    for schedule in take_due_schedules(db).await? {
        // The schedule is already taken, so one session failing to load
        // mustn't stop the others from running
        let session = match moosicbox_session::get_session(db, schedule.session_id).await {
            Ok(Some(session)) => session,
            Ok(None) => continue,
            Err(e) => {
                log::error!(
                    "Failed to get session {} to run its schedule: {e:?}",
                    schedule.session_id
                );
                continue;
            }
        };
        log::info!(
            "Running session {}'s scheduled {}",
            session.id,
            schedule.action.as_ref().to_lowercase()
        );
        handle
            .update_session(schedule_update(&schedule, &session, profile))
            .await;
    }

    let schedules = moosicbox_session::schedule::get_all_schedules(db).await?;
    if seen.get(profile) != Some(&schedules) {
        let changed = seen.contains_key(profile);
        seen.insert(profile.to_string(), schedules);
        if changed
            && let Err(e) = moosicbox_ws::broadcast_sessions(
                db,
                handle,
                &moosicbox_ws::WebsocketContext::default(),
                true,
            )
            .await
        {
            log::error!("Failed to broadcast profile '{profile}'s sessions: {e:?}");
        }
    }

    next_run_at(db).await
}
