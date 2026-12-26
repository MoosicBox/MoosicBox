//! Runs sessions' sleep timers and scheduled starts.
//!
//! The schedules live in each profile's library database (see
//! [`moosicbox_session::schedule`]), so they survive restarts. This loop sleeps
//! until the next one is due, or until the schedules change, then sends each
//! due session its update through the websocket server, which plays or stops
//! it on whichever player it's on and tells every client, and records how
//! each run went. A start that fades in starts silent, and the loop raises
//! its volume a step at a time. Whenever a profile's schedules change, its
//! sessions are broadcast again so clients show the change.

use std::{collections::BTreeMap, sync::LazyLock, time::Duration};

use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_session::{
    models::{ScheduleRunResult, SessionSchedule},
    schedule::{
        Fade, FadeStep, next_run_at, now_millis, record_run, schedule_update, take_due_schedules,
        volume_update,
    },
};
use switchy_async::util::CancellationToken;
use switchy_database::profiles::{LibraryDatabase, PROFILES};

use crate::ws::server::WsServerHandle;
#[cfg(feature = "upnp")]
use crate::{
    CONFIG_DB,
    players::upnp::{SessionVolume, session_volume},
};
#[cfg(feature = "upnp")]
use moosicbox_session::models::Session;

/// The longest the loop sleeps without looking again, so it notices
/// changes to the clock.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// How often a fade-in raises the volume.
const FADE_STEP: Duration = Duration::from_millis(500);

/// The fade-ins under way, by profile and session.
type Fades = BTreeMap<(String, u64), Fade>;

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
    let mut fades = Fades::new();

    loop {
        // Changes made before this look are seen by it; any made during it
        // stay queued and wake the loop again
        while WAKE.1.try_recv().is_ok() {}

        let mut next = None;
        for profile in PROFILES.names() {
            let Some(db) = PROFILES.get(&profile) else {
                continue;
            };
            match run_due(&handle, &profile, &db, &mut seen, &mut fades).await {
                Ok(at) => next = next.into_iter().chain(at).min(),
                Err(e) => log::error!("Failed to run profile '{profile}'s schedules: {e:?}"),
            }
        }
        step_fades(&handle, &mut fades).await;

        let mut wait = next.map_or(MAX_WAIT, |at| {
            Duration::from_millis(at.saturating_sub(now_millis())).min(MAX_WAIT)
        });
        if !fades.is_empty() {
            wait = wait.min(FADE_STEP);
        }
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
    fades: &mut Fades,
) -> Result<Option<u64>, DatabaseFetchError> {
    for schedule in take_due_schedules(db).await? {
        // The schedule is already taken, so one session failing mustn't stop
        // the others from running
        let result = run_schedule(handle, profile, db, &schedule, fades).await;
        let (outcome, error) = match &result {
            Ok(()) => (ScheduleRunResult::Ran, None),
            Err(e) => (ScheduleRunResult::Failed, Some(e.as_str())),
        };
        if let Err(e) = record_run(db, &schedule, outcome, error).await {
            log::error!(
                "Failed to record session {}'s schedule run: {e:?}",
                schedule.session_id
            );
        }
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

/// Runs one of a profile's due schedules, starting its fade-in if it has
/// one. Returns why it failed, if it did.
async fn run_schedule(
    handle: &WsServerHandle,
    profile: &str,
    db: &LibraryDatabase,
    schedule: &SessionSchedule,
    fades: &mut Fades,
) -> Result<(), String> {
    let mut session = moosicbox_session::get_session(db, schedule.session_id)
        .await
        .map_err(|e| {
            log::error!(
                "Failed to get session {} to run its schedule: {e:?}",
                schedule.session_id
            );
            "Couldn't load the session".to_string()
        })?
        .ok_or_else(|| "The session no longer exists".to_string())?;

    log::info!(
        "Running session {}'s scheduled {}",
        session.id,
        schedule.action.as_ref().to_lowercase()
    );
    let mut schedule = schedule.clone();
    #[cfg(feature = "upnp")]
    if schedule.fade_in_seconds.is_some() {
        let volume = renderer_volume(&session, profile).await;
        rise_to_renderer_volume(&mut schedule, &mut session, volume);
    }
    let schedule = &schedule;
    let fade = Fade::for_start(schedule, &session, now_millis());
    if let Err(e) = handle
        .update_session(schedule_update(schedule, &session, profile))
        .await
    {
        // The start may have got as far as silencing the session, so put its
        // volume back rather than leave it silent for the next play
        if let Some(fade) = fade
            && let Err(e) = handle
                .update_session(volume_update(&session, profile, fade.target))
                .await
        {
            log::error!("Failed to restore session {}'s volume: {e}", session.id);
        }
        return Err(e);
    }

    let key = (profile.to_string(), session.id);
    match fade {
        Some(fade) => {
            fades.insert(key, fade);
        }
        // A new start or stop ends a fade still under way
        None => {
            fades.remove(&key);
        }
    }

    Ok(())
}

/// Reads how loud the `UPnP` renderer is that `session` plays on, if it's on one.
#[cfg(feature = "upnp")]
async fn renderer_volume(session: &Session, profile: &str) -> SessionVolume {
    let config_db = { CONFIG_DB.read().unwrap().clone() };
    let Some(config_db) = config_db else {
        return SessionVolume::NotUpnp;
    };
    let update = volume_update(session, profile, 0.0);
    match moosicbox_session::update_session_audio_output_ids(&update, &config_db).await {
        Ok(ids) => session_volume(&ids).await,
        Err(e) => {
            log::error!("Failed to get session {}'s outputs: {e:?}", session.id);
            SessionVolume::Unknown
        }
    }
}

/// Has the fade-in of `schedule` rise to the volume the renderer of `session` is at, rather
/// than to the last one the session had, which nobody may have chosen. Where that isn't
/// known, or silent, it starts without a fade, at whatever volume the renderer has.
#[cfg(feature = "upnp")]
fn rise_to_renderer_volume(
    schedule: &mut SessionSchedule,
    session: &mut Session,
    volume: SessionVolume,
) {
    match volume {
        SessionVolume::NotUpnp => {}
        SessionVolume::Known(volume) if volume > 0.0 => session.volume = Some(volume),
        SessionVolume::Known(_) | SessionVolume::Unknown => schedule.fade_in_seconds = None,
    }
}

/// Raises the volume of each session fading in, and forgets the fades that
/// are over.
async fn step_fades(handle: &WsServerHandle, fades: &mut Fades) {
    let mut done = vec![];

    for ((profile, session_id), fade) in fades.iter_mut() {
        let session = match PROFILES.get(profile) {
            Some(db) => moosicbox_session::get_session(&db, *session_id).await,
            None => Ok(None),
        };
        let session = match session {
            Ok(Some(session)) => session,
            Ok(None) => {
                done.push((profile.clone(), *session_id));
                continue;
            }
            Err(e) => {
                log::error!("Failed to get session {session_id} to fade it in: {e:?}");
                done.push((profile.clone(), *session_id));
                continue;
            }
        };

        let volume = match fade.step(&session, now_millis()) {
            FadeStep::Volume(volume) => Some(volume),
            FadeStep::Done(volume) => {
                done.push((profile.clone(), *session_id));
                volume
            }
        };
        if let Some(volume) = volume
            && let Err(e) = handle
                .update_session(volume_update(&session, profile, volume))
                .await
        {
            log::error!("Failed to fade session {session_id} in: {e}");
            done.push((profile.clone(), *session_id));
        }
    }

    for key in done {
        fades.remove(&key);
    }
}

#[cfg(all(test, feature = "upnp"))]
mod tests {
    use moosicbox_session::models::{ScheduleAction, ScheduleTrigger};

    use super::*;

    #[test]
    fn a_fade_in_on_a_renderer_never_rises_above_its_volume() {
        let target = |volume| {
            let mut schedule = SessionSchedule {
                action: ScheduleAction::Start,
                fade_in_seconds: Some(60),
                id: 1,
                session_id: 1,
                trigger: ScheduleTrigger::At { at: 0 },
                repeat: None,
                time_zone: None,
                stop_after_minutes: None,
            };
            // The volume every new session has
            let mut session = Session {
                volume: Some(1.0),
                ..Session::default()
            };
            rise_to_renderer_volume(&mut schedule, &mut session, volume);
            let fade = Fade::for_start(&schedule, &session, 0);
            let update = schedule_update(&schedule, &session, "master");
            // It only starts silent if it rises again
            assert_eq!(update.volume.is_some(), fade.is_some());
            assert_eq!(update.playing, Some(true));
            fade.map(|fade| fade.target)
        };
        assert_eq!(target(SessionVolume::Known(0.3)), Some(0.3));
        assert_eq!(target(SessionVolume::Known(0.0)), None);
        assert_eq!(target(SessionVolume::Unknown), None);
        assert_eq!(target(SessionVolume::NotUpnp), Some(1.0));
    }
}
