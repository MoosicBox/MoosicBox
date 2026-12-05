//! Scheduled playback: sleep timers, which stop a session, and scheduled
//! starts, which start one.
//!
//! Schedules are kept in the library database, so they survive restarts. A
//! session has at most one of each: setting one replaces the last.
//!
//! The server runs them: it asks for the [`take_due_schedules`] whenever the
//! [`next_run_at`] time comes, or when a session's update makes an
//! end-of-track sleep timer due, and sends each session the matching
//! update. The clock is [`switchy_time`]'s, so tests can simulate time.

use moosicbox_json_utils::{
    ToValueType,
    database::{DatabaseFetchError, ToValue as _},
};
use moosicbox_music_models::api::ApiTrack;
use switchy_database::{profiles::LibraryDatabase, query::FilterableQuery as _};
use thiserror::Error;

use crate::models::{
    CreateSessionSchedule, ScheduleAction, ScheduleWhen, Session, SessionSchedule, UpdateSession,
};

/// How late a scheduled start may run, in milliseconds. A start missed by
/// more, say while the server was off, is dropped instead of starting music
/// at an unexpected time.
pub const START_GRACE_MILLIS: u64 = 10 * 60 * 1000;

const MINUTE_MILLIS: u64 = 60 * 1000;

/// Errors from scheduling a session's start or stop.
#[derive(Debug, Error)]
pub enum ScheduleError {
    /// The session doesn't exist.
    #[error("No session {0}")]
    NoSession(u64),
    /// Only a sleep timer can wait for the end of a track.
    #[error("Only a sleep timer can wait for the end of a track")]
    EndOfTrackStart,
    /// The session has no current track to wait for the end of.
    #[error("Session {0} has no current track")]
    NoCurrentTrack(u64),
    /// Database error.
    #[error(transparent)]
    Db(#[from] DatabaseFetchError),
}

/// The current time, in milliseconds since the Unix epoch, by
/// [`switchy_time`]'s clock.
#[must_use]
pub fn now_millis() -> u64 {
    switchy_time::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |x| u64::try_from(x.as_millis()).unwrap_or(u64::MAX))
}

/// Identifies a track in a session's queue across queue edits.
fn track_key(track: &ApiTrack) -> String {
    format!("{}:{}", track.api_source, track.track_id)
}

/// The key of the session's current track, if it has one.
fn current_track_key(session: &Session) -> Option<String> {
    session
        .position
        .and_then(|position| session.playlist.tracks.get(usize::from(position)))
        .map(track_key)
}

/// Returns a session's schedules, the earliest first.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_schedules(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<Vec<SessionSchedule>, DatabaseFetchError> {
    by_time(
        &db.select("session_schedules")
            .where_eq("session_id", session_id)
            .execute(&**db)
            .await?,
    )
}

/// Returns every session's schedules, the earliest first.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_all_schedules(
    db: &LibraryDatabase,
) -> Result<Vec<SessionSchedule>, DatabaseFetchError> {
    by_time(&db.select("session_schedules").execute(&**db).await?)
}

/// Reads schedules from their rows, timed schedules first, by time, then
/// those waiting for a track to end.
fn by_time(rows: &[switchy_database::Row]) -> Result<Vec<SessionSchedule>, DatabaseFetchError> {
    let mut schedules = rows
        .iter()
        .map(ToValueType::to_value_type)
        .collect::<Result<Vec<SessionSchedule>, _>>()?;
    schedules.sort_by_key(|x| (x.at().unwrap_or(u64::MAX), x.id));
    Ok(schedules)
}

/// Schedules a session's start or stop, replacing the one it had.
///
/// # Errors
///
/// * [`ScheduleError::NoSession`] if the session doesn't exist
/// * [`ScheduleError::EndOfTrackStart`] if a start is asked to wait for the
///   end of a track
/// * [`ScheduleError::NoCurrentTrack`] if a sleep timer is asked to wait for
///   the end of the current track and the session has none
/// * [`ScheduleError::Db`] if a database error occurs
pub async fn set_schedule(
    db: &LibraryDatabase,
    request: &CreateSessionSchedule,
) -> Result<SessionSchedule, ScheduleError> {
    let session = crate::db::get_session(db, request.session_id)
        .await?
        .ok_or(ScheduleError::NoSession(request.session_id))?;

    let (run_at, track) = match request.when {
        ScheduleWhen::At { at } => (Some(at), None),
        ScheduleWhen::InMinutes { minutes } => (
            Some(now_millis().saturating_add(u64::from(minutes) * MINUTE_MILLIS)),
            None,
        ),
        ScheduleWhen::EndOfTrack => {
            if request.action != ScheduleAction::Stop {
                return Err(ScheduleError::EndOfTrackStart);
            }
            let track = current_track_key(&session)
                .ok_or(ScheduleError::NoCurrentTrack(request.session_id))?;
            (None, Some(track))
        }
    };

    delete_schedule(db, request.session_id, request.action).await?;

    let row = db
        .insert("session_schedules")
        .value("session_id", request.session_id)
        .value("action", request.action.as_ref())
        .value("run_at", run_at)
        .value("track", track)
        .execute(&**db)
        .await
        .map_err(DatabaseFetchError::from)?;

    Ok(row.to_value_type().map_err(DatabaseFetchError::from)?)
}

/// Cancels a session's start or stop, if it has one.
///
/// # Errors
///
/// * If a database error occurs
pub async fn delete_schedule(
    db: &LibraryDatabase,
    session_id: u64,
    action: ScheduleAction,
) -> Result<(), DatabaseFetchError> {
    db.delete("session_schedules")
        .where_eq("session_id", session_id)
        .where_eq("action", action.as_ref())
        .execute(&**db)
        .await?;
    Ok(())
}

/// Cancels all of a session's schedules, when the session is deleted.
pub(crate) async fn delete_session_schedules(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<(), DatabaseFetchError> {
    db.delete("session_schedules")
        .where_eq("session_id", session_id)
        .execute(&**db)
        .await?;
    Ok(())
}

/// The time the next timed schedule runs, in milliseconds since the Unix
/// epoch, if there is one.
///
/// # Errors
///
/// * If a database error occurs
pub async fn next_run_at(db: &LibraryDatabase) -> Result<Option<u64>, DatabaseFetchError> {
    Ok(get_all_schedules(db)
        .await?
        .iter()
        .filter_map(SessionSchedule::at)
        .min())
}

/// Removes and returns the schedules due to run now, the earliest first.
///
/// Starts more than [`START_GRACE_MILLIS`] late are removed but not returned:
/// they were missed, and starting the music now would surprise.
///
/// # Errors
///
/// * If a database error occurs
pub async fn take_due_schedules(
    db: &LibraryDatabase,
) -> Result<Vec<SessionSchedule>, DatabaseFetchError> {
    let now = now_millis();
    let due = get_all_schedules(db)
        .await?
        .into_iter()
        .filter(|x| x.is_due(now))
        .collect::<Vec<_>>();

    if due.is_empty() {
        return Ok(due);
    }

    db.delete("session_schedules")
        .where_in("id", due.iter().map(|x| x.id).collect::<Vec<_>>())
        .execute(&**db)
        .await?;

    Ok(due
        .into_iter()
        .filter(|schedule| {
            let missed = schedule.action == ScheduleAction::Start
                && schedule
                    .at()
                    .is_some_and(|at| now.saturating_sub(at) > START_GRACE_MILLIS);
            if missed {
                log::info!(
                    "Dropping session {}'s scheduled start: it was missed by more than {} minutes",
                    schedule.session_id,
                    START_GRACE_MILLIS / MINUTE_MILLIS
                );
            }
            !missed
        })
        .collect())
}

/// The update that carries out `schedule` on `session`.
#[must_use]
pub fn schedule_update(
    schedule: &SessionSchedule,
    session: &Session,
    profile: &str,
) -> UpdateSession {
    UpdateSession {
        session_id: session.id,
        profile: profile.to_string(),
        playback_target: session.playback_target.clone().unwrap_or_default(),
        play: None,
        stop: None,
        name: None,
        active: None,
        playing: Some(schedule.action == ScheduleAction::Start),
        position: None,
        seek: None,
        volume: None,
        playlist: None,
        quality: None,
        repeat: None,
        shuffle: None,
        buffering: None,
    }
}

/// Follows a session's update for its end-of-track sleep timer, which the
/// update has just been saved over. Returns whether the timer changed: it
/// became due, or it was dropped.
///
/// * Starting playback (`play`) keeps the timer waiting, now for the end of
///   the track that starts.
/// * Playback stopping or pausing drops the timer: there's nothing left for
///   it to stop. This also covers the last track of the queue ending, which
///   stops playback without changing the current track; otherwise the stale
///   timer would stop whatever is played next, maybe days later.
/// * Otherwise, once the current track changes, the track the timer waited
///   for has ended, so the timer is due now.
pub(crate) async fn on_session_updated(
    db: &LibraryDatabase,
    update: &UpdateSession,
) -> Result<bool, DatabaseFetchError> {
    let stopped =
        update.play != Some(true) && (update.playing == Some(false) || update.stop == Some(true));
    if !stopped && update.play.is_none() && update.position.is_none() && update.playlist.is_none() {
        return Ok(false);
    }

    let waiting = db
        .select("session_schedules")
        .where_eq("session_id", update.session_id)
        .where_eq("action", ScheduleAction::Stop.as_ref())
        .execute_first(&**db)
        .await?;
    let Some(waiting) = &waiting else {
        return Ok(false);
    };
    let id: u64 = waiting.to_value("id")?;
    let waited_for: Option<String> = waiting.to_value("track")?;
    if waiting.to_value::<Option<u64>>("run_at")?.is_some() {
        // A timed sleep timer, or one already due
        return Ok(false);
    }
    if stopped {
        log::debug!(
            "Session {} stopped: dropping its end-of-track sleep timer",
            update.session_id
        );
        db.delete("session_schedules")
            .where_eq("id", id)
            .execute(&**db)
            .await?;
        return Ok(true);
    }
    let Some(session) = crate::db::get_session(db, update.session_id).await? else {
        return Ok(false);
    };
    let current = current_track_key(&session);

    if update.play == Some(true) {
        if let Some(current) = current {
            db.update("session_schedules")
                .where_eq("id", id)
                .value("track", current)
                .execute(&**db)
                .await?;
        }
        return Ok(false);
    }

    if current.is_some() && current == waited_for {
        return Ok(false);
    }

    log::debug!(
        "Session {}'s track ended: its sleep timer is due",
        update.session_id
    );
    db.update("session_schedules")
        .where_eq("id", id)
        .value("run_at", now_millis())
        .execute(&**db)
        .await?;

    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use moosicbox_music_models::{ApiSource, api::ApiTrack};
    use pretty_assertions::assert_eq;
    use switchy_database::Database;

    use super::*;
    use crate::models::{
        CreateSession, CreateSessionPlaylist, PlaybackTarget, ScheduleTrigger,
        UpdateSessionPlaylist,
    };

    const START: u64 = 1_800_000_000_000;

    /// Sets the simulated clock to `millis` since the Unix epoch.
    fn set_now(millis: u64) {
        switchy_time::simulator::reset_step();
        switchy_time::simulator::set_step_multiplier(1);
        switchy_time::simulator::set_epoch_offset(millis);
    }

    /// Moves the simulated clock forward `millis`.
    fn advance(millis: u64) {
        let step = switchy_time::simulator::current_step();
        let _ = switchy_time::simulator::set_step(step + millis);
    }

    async fn library() -> LibraryDatabase {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library_sqlite_until(&*db, None)
            .await
            .unwrap();
        // Deleting a session also forgets its players, kept with the config
        moosicbox_schema::migrate_config_sqlite(&*db).await.unwrap();
        let db: Arc<Box<dyn Database>> = Arc::new(db);
        LibraryDatabase::from(db)
    }

    fn track(id: u64) -> ApiTrack {
        ApiTrack {
            track_id: id.into(),
            api_source: ApiSource::library(),
            ..Default::default()
        }
    }

    /// A session playing the first of `count` tracks.
    async fn session(db: &LibraryDatabase, count: u64) -> u64 {
        let session = crate::create_session(
            db,
            &CreateSession {
                name: "Test".into(),
                audio_zone_id: None,
                playlist: CreateSessionPlaylist::default(),
            },
        )
        .await
        .unwrap();
        crate::update_session(
            db,
            &UpdateSession {
                playlist: Some(UpdateSessionPlaylist {
                    session_playlist_id: session.playlist.id,
                    tracks: (1..=count).map(track).collect(),
                }),
                position: Some(0),
                playing: Some(true),
                ..update(session.id)
            },
        )
        .await
        .unwrap();
        session.id
    }

    fn update(session_id: u64) -> UpdateSession {
        UpdateSession {
            session_id,
            profile: "master".into(),
            playback_target: PlaybackTarget::default(),
            play: None,
            stop: None,
            name: None,
            active: None,
            playing: None,
            position: None,
            seek: None,
            volume: None,
            playlist: None,
            quality: None,
            repeat: None,
            shuffle: None,
            buffering: None,
        }
    }

    fn request(
        session_id: u64,
        action: ScheduleAction,
        when: ScheduleWhen,
    ) -> CreateSessionSchedule {
        CreateSessionSchedule {
            session_id,
            action,
            when,
        }
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn a_sleep_timer_is_due_after_its_minutes() {
        set_now(START);
        let db = library().await;
        let session_id = session(&db, 3).await;

        let schedule = set_schedule(
            &db,
            &request(
                session_id,
                ScheduleAction::Stop,
                ScheduleWhen::InMinutes { minutes: 30 },
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            schedule.trigger,
            ScheduleTrigger::At {
                at: START + 30 * MINUTE_MILLIS
            }
        );
        assert_eq!(
            next_run_at(&db).await.unwrap(),
            Some(START + 30 * MINUTE_MILLIS)
        );

        advance(30 * MINUTE_MILLIS - 1);
        assert_eq!(take_due_schedules(&db).await.unwrap(), []);

        advance(1);
        assert_eq!(take_due_schedules(&db).await.unwrap(), [schedule]);
        // It runs once
        assert_eq!(take_due_schedules(&db).await.unwrap(), []);
        assert_eq!(next_run_at(&db).await.unwrap(), None);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn setting_a_schedule_replaces_the_last_of_its_kind() {
        set_now(START);
        let db = library().await;
        let session_id = session(&db, 3).await;

        set_schedule(
            &db,
            &request(
                session_id,
                ScheduleAction::Stop,
                ScheduleWhen::InMinutes { minutes: 30 },
            ),
        )
        .await
        .unwrap();
        let stop = set_schedule(
            &db,
            &request(
                session_id,
                ScheduleAction::Stop,
                ScheduleWhen::InMinutes { minutes: 15 },
            ),
        )
        .await
        .unwrap();
        let start = set_schedule(
            &db,
            &request(
                session_id,
                ScheduleAction::Start,
                ScheduleWhen::At {
                    at: START + 60 * MINUTE_MILLIS,
                },
            ),
        )
        .await
        .unwrap();

        assert_eq!(
            get_schedules(&db, session_id).await.unwrap(),
            [stop, start.clone()]
        );
        let session = crate::get_session(&db, session_id).await.unwrap().unwrap();
        assert_eq!(session.schedules.len(), 2);

        delete_schedule(&db, session_id, ScheduleAction::Stop)
            .await
            .unwrap();
        assert_eq!(get_schedules(&db, session_id).await.unwrap(), [start]);

        crate::delete_session(&db, session_id).await.unwrap();
        assert_eq!(get_all_schedules(&db).await.unwrap(), []);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn a_scheduled_start_survives_a_restart_but_not_a_long_miss() {
        set_now(START);
        let db = library().await;
        let first = session(&db, 3).await;
        let second = session(&db, 3).await;

        let soon = set_schedule(
            &db,
            &request(
                first,
                ScheduleAction::Start,
                ScheduleWhen::At {
                    at: START + MINUTE_MILLIS,
                },
            ),
        )
        .await
        .unwrap();
        set_schedule(
            &db,
            &request(
                second,
                ScheduleAction::Start,
                ScheduleWhen::At {
                    at: START - START_GRACE_MILLIS - 1,
                },
            ),
        )
        .await
        .unwrap();

        // The one long past is dropped; the other waits for its time
        assert_eq!(take_due_schedules(&db).await.unwrap(), []);
        assert_eq!(
            get_all_schedules(&db).await.unwrap(),
            std::slice::from_ref(&soon)
        );

        // Running a little late is fine
        advance(MINUTE_MILLIS + START_GRACE_MILLIS);
        assert_eq!(take_due_schedules(&db).await.unwrap(), [soon]);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn an_end_of_track_sleep_timer_is_due_once_the_track_changes() {
        set_now(START);
        let db = library().await;
        let session_id = session(&db, 3).await;

        set_schedule(
            &db,
            &request(session_id, ScheduleAction::Stop, ScheduleWhen::EndOfTrack),
        )
        .await
        .unwrap();
        assert_eq!(next_run_at(&db).await.unwrap(), None);

        // Seeking, resuming and editing the queue around the track don't end it
        let session = crate::get_session(&db, session_id).await.unwrap().unwrap();
        let mut tracks = session.playlist.tracks.clone();
        tracks.swap(1, 2);
        for edit in [
            UpdateSession {
                seek: Some(30.0),
                ..update(session_id)
            },
            UpdateSession {
                playing: Some(true),
                ..update(session_id)
            },
            UpdateSession {
                playlist: Some(UpdateSessionPlaylist {
                    session_playlist_id: session.playlist.id,
                    tracks,
                }),
                position: Some(0),
                ..update(session_id)
            },
        ] {
            crate::update_session(&db, &edit).await.unwrap();
            assert_eq!(next_run_at(&db).await.unwrap(), None);
            assert_eq!(get_schedules(&db, session_id).await.unwrap().len(), 1);
        }
        assert_eq!(take_due_schedules(&db).await.unwrap(), []);

        // The next track starts
        advance(1_000);
        let next = UpdateSession {
            position: Some(1),
            ..update(session_id)
        };
        crate::update_session(&db, &next).await.unwrap();
        assert_eq!(next_run_at(&db).await.unwrap(), Some(START + 1_000));

        let due = take_due_schedules(&db).await.unwrap();
        assert_eq!(due.len(), 1);
        let session = crate::get_session(&db, session_id).await.unwrap().unwrap();
        let stop = schedule_update(&due[0], &session, "master");
        assert_eq!(stop.playing, Some(false));
        assert_eq!(stop.session_id, session_id);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn stopping_drops_an_end_of_track_sleep_timer_but_not_a_timed_one() {
        set_now(START);
        let db = library().await;
        let session_id = session(&db, 3).await;

        set_schedule(
            &db,
            &request(session_id, ScheduleAction::Stop, ScheduleWhen::EndOfTrack),
        )
        .await
        .unwrap();

        // The last track ending stops playback without changing the current
        // track, the same as pausing: the timer has nothing left to stop, and
        // mustn't stop whatever plays next
        let stopped = UpdateSession {
            playing: Some(false),
            ..update(session_id)
        };
        crate::update_session(&db, &stopped).await.unwrap();
        assert_eq!(get_schedules(&db, session_id).await.unwrap(), []);

        let play = UpdateSession {
            play: Some(true),
            playing: Some(true),
            position: Some(0),
            ..update(session_id)
        };
        crate::update_session(&db, &play).await.unwrap();
        let next = UpdateSession {
            position: Some(1),
            ..update(session_id)
        };
        crate::update_session(&db, &next).await.unwrap();
        assert_eq!(take_due_schedules(&db).await.unwrap(), []);

        // A timed sleep timer keeps waiting through a pause
        let timed = set_schedule(
            &db,
            &request(
                session_id,
                ScheduleAction::Stop,
                ScheduleWhen::InMinutes { minutes: 15 },
            ),
        )
        .await
        .unwrap();
        crate::update_session(&db, &stopped).await.unwrap();
        assert_eq!(get_schedules(&db, session_id).await.unwrap(), [timed]);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn playing_something_new_waits_for_the_end_of_that_track() {
        set_now(START);
        let db = library().await;
        let session_id = session(&db, 3).await;

        set_schedule(
            &db,
            &request(session_id, ScheduleAction::Stop, ScheduleWhen::EndOfTrack),
        )
        .await
        .unwrap();

        let play = UpdateSession {
            play: Some(true),
            position: Some(2),
            ..update(session_id)
        };
        crate::update_session(&db, &play).await.unwrap();
        assert_eq!(next_run_at(&db).await.unwrap(), None);

        // Track 3 is now the one it waits for: going back to track 1 ends it
        let back = UpdateSession {
            position: Some(0),
            ..update(session_id)
        };
        crate::update_session(&db, &back).await.unwrap();
        assert_eq!(next_run_at(&db).await.unwrap(), Some(START));
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn only_a_playing_sleep_timer_can_wait_for_a_track() {
        set_now(START);
        let db = library().await;
        let session_id = session(&db, 3).await;

        assert!(matches!(
            set_schedule(
                &db,
                &request(session_id, ScheduleAction::Start, ScheduleWhen::EndOfTrack),
            )
            .await,
            Err(ScheduleError::EndOfTrackStart)
        ));
        assert!(matches!(
            set_schedule(
                &db,
                &request(404, ScheduleAction::Stop, ScheduleWhen::EndOfTrack),
            )
            .await,
            Err(ScheduleError::NoSession(404))
        ));

        let empty = crate::create_session(
            &db,
            &CreateSession {
                name: "Empty".into(),
                audio_zone_id: None,
                playlist: CreateSessionPlaylist::default(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            set_schedule(
                &db,
                &request(empty.id, ScheduleAction::Stop, ScheduleWhen::EndOfTrack),
            )
            .await,
            Err(ScheduleError::NoCurrentTrack(_))
        ));
    }
}
