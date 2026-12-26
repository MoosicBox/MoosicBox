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
    models::{ScheduleRunResult, Session, SessionSchedule},
    schedule::{
        Fade, FadeStep, next_run_at, now_millis, record_run, schedule_update, take_due_schedules,
        volume_update,
    },
};
use switchy_async::util::CancellationToken;
use switchy_database::profiles::{LibraryDatabase, PROFILES};

use crate::{CONFIG_DB, ws::server::WsServerHandle};

/// The longest the loop sleeps without looking again, so it notices
/// changes to the clock.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// How often a fade-in raises the volume.
const FADE_STEP: Duration = Duration::from_millis(500);

/// The fade-ins under way, each with the outputs its session played on when it began, by
/// profile and session.
type Fades = BTreeMap<(String, u64), (Fade, Option<Vec<String>>)>;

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
    let mut outputs = None;
    if schedule.fade_in_seconds.is_some() {
        outputs = session_outputs(&session, profile).await;
        let volume = output_volume(outputs.as_deref()).await;
        rise_to_output_volume(&mut schedule, &mut session, volume);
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
            fades.insert(key, (fade, outputs));
        }
        // A new start or stop ends a fade still under way
        None => {
            fades.remove(&key);
        }
    }

    Ok(())
}

/// The ids of the outputs `session` plays on. Returns `None` if they can't be told.
async fn session_outputs(session: &Session, profile: &str) -> Option<Vec<String>> {
    let config_db = { CONFIG_DB.read().unwrap().clone() }?;
    let update = volume_update(session, profile, 0.0);
    moosicbox_session::update_session_audio_output_ids(&update, &config_db)
        .await
        .inspect_err(|e| log::error!("Failed to get session {}'s outputs: {e:?}", session.id))
        .ok()
}

/// How loud what a session plays on is by itself.
#[derive(Debug, Clone, Copy, PartialEq)]
enum OutputVolume {
    /// It's as loud as the session.
    Session,
    /// It has a volume of its own that can't be read from here.
    Unknown,
    /// It has a volume of its own, from 0.0 to 1.0.
    Own(f64),
}

/// Reads how loud `outputs` are. A `UPnP` renderer has a volume of its own, also when it's a
/// player of an app that this server can't ask.
// Only a server with `upnp` has renderers to ask
#[cfg_attr(not(feature = "upnp"), allow(clippy::unused_async))]
async fn output_volume(outputs: Option<&[String]>) -> OutputVolume {
    let Some(outputs) = outputs else {
        return OutputVolume::Unknown;
    };
    if !outputs.iter().any(|id| id.starts_with("upnp:")) {
        return OutputVolume::Session;
    }
    #[cfg(feature = "upnp")]
    let volume = crate::players::upnp::renderer_volume(outputs).await;
    #[cfg(not(feature = "upnp"))]
    let volume = None;
    volume.map_or(OutputVolume::Unknown, OutputVolume::Own)
}

/// Has the fade-in of `schedule` rise to the volume that what `session` plays on is at, rather
/// than to the last one the session had, which nobody may have chosen. Where that isn't
/// known, or silent, it starts without a fade, at whatever volume that has.
const fn rise_to_output_volume(
    schedule: &mut SessionSchedule,
    session: &mut Session,
    volume: OutputVolume,
) {
    match volume {
        OutputVolume::Session => {}
        OutputVolume::Own(volume) if volume > 0.0 => session.volume = Some(volume),
        OutputVolume::Own(_) | OutputVolume::Unknown => schedule.fade_in_seconds = None,
    }
}

/// Raises the volume of each session fading in, and forgets the fades that
/// are over.
async fn step_fades(handle: &WsServerHandle, fades: &mut Fades) {
    let mut done = vec![];

    for ((profile, session_id), (fade, outputs)) in fades.iter_mut() {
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

        if session_outputs(&session, profile).await != *outputs {
            // Its audio zone has other players now, and the volume isn't meant for those
            done.push((profile.clone(), *session_id));
            continue;
        }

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

#[cfg(test)]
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
            rise_to_output_volume(&mut schedule, &mut session, volume);
            let fade = Fade::for_start(&schedule, &session, 0);
            let update = schedule_update(&schedule, &session, "master");
            // It only starts silent if it rises again
            assert_eq!(update.volume.is_some(), fade.is_some());
            assert_eq!(update.playing, Some(true));
            fade.map(|fade| fade.target)
        };
        assert_eq!(target(OutputVolume::Own(0.3)), Some(0.3));
        assert_eq!(target(OutputVolume::Own(0.0)), None);
        assert_eq!(target(OutputVolume::Unknown), None);
        assert_eq!(target(OutputVolume::Session), Some(1.0));
    }

    /// Without the `upnp` feature the players are those of the apps, which the server in an app
    /// can't ask.
    #[cfg(not(feature = "upnp"))]
    #[switchy_async::test]
    async fn a_renderers_volume_is_unknown_to_a_server_without_upnp() {
        let volume = async |ids: &[&str]| {
            let outputs = ids.iter().map(ToString::to_string).collect::<Vec<_>>();
            output_volume(Some(&outputs)).await
        };
        assert_eq!(volume(&["upnp:uuid:1"]).await, OutputVolume::Unknown);
        assert_eq!(
            volume(&["cpal:Speakers", "upnp:uuid:1"]).await,
            OutputVolume::Unknown
        );
        assert_eq!(volume(&["cpal:Speakers"]).await, OutputVolume::Session);
        assert_eq!(output_volume(None).await, OutputVolume::Unknown);
    }
}
