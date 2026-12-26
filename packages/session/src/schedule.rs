//! Scheduled playback: sleep timers, which stop a session, and scheduled
//! starts, which start one.
//!
//! Schedules are kept in the library database, so they survive restarts. A
//! session has at most one of each: setting one replaces the last.
//!
//! A schedule runs once, or repeats at a time of day on chosen days of the
//! week. Times of day are read in the time zone the client gave, which is
//! kept with the schedule, so a repeating schedule follows that zone's
//! clock changes. A scheduled start can fade the volume in (see [`Fade`])
//! and set a sleep timer to stop the session again after a while, like an
//! alarm.
//!
//! The server runs them: it asks for the [`take_due_schedules`] whenever the
//! [`next_run_at`] time comes, or when a session's update makes an
//! end-of-track sleep timer due, sends each session the matching update,
//! and records how it went with [`record_run`]. Each session keeps its last
//! [`RUN_HISTORY_LEN`] runs. The clock is [`switchy_time`]'s, so tests can
//! simulate time.

use chrono::{Datelike as _, Days, NaiveTime, TimeDelta, TimeZone as _};
use chrono_tz::Tz;
use moosicbox_json_utils::{
    ToValueType,
    database::{DatabaseFetchError, ToValue as _},
};
use moosicbox_media_models::{ApiMediaItem, Playable as _};
use moosicbox_session_models::schedule::{days_to_string, sorted_days};
use switchy_database::{profiles::LibraryDatabase, query::FilterableQuery as _};
use thiserror::Error;

use crate::models::{
    CreateSessionSchedule, PlaybackTarget, ScheduleAction, ScheduleDay, ScheduleRepeat,
    ScheduleRun, ScheduleRunResult, ScheduleWhen, Session, SessionSchedule, UpdateSession,
};

/// How late a scheduled start may run, in milliseconds. A start missed by
/// more, say while the server was off, is dropped instead of starting music
/// at an unexpected time.
pub const START_GRACE_MILLIS: u64 = 10 * 60 * 1000;

/// The longest fade-in, in seconds.
pub const MAX_FADE_IN_SECONDS: u32 = 30 * 60;

/// How many of its schedules' latest runs a session keeps.
pub const RUN_HISTORY_LEN: usize = 5;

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
    /// The hour or minute is out of range.
    #[error("{hour}:{minute:02} isn't a time of day")]
    InvalidTime {
        /// The hour asked for.
        hour: u8,
        /// The minute asked for.
        minute: u8,
    },
    /// A time of day was given without a time zone to read it in.
    #[error("A time of day needs a time zone")]
    MissingTimeZone,
    /// The time zone isn't an IANA time zone the server knows.
    #[error("Unknown time zone \"{0}\"")]
    UnknownTimeZone(String),
    /// A sleep timer was asked to fade in or stop after a while.
    #[error("Only a scheduled start can fade in or stop after a while")]
    StartOnlyOption,
    /// The fade-in is longer than [`MAX_FADE_IN_SECONDS`].
    #[error("A fade-in can last at most {} minutes", MAX_FADE_IN_SECONDS / 60)]
    FadeInTooLong,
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

/// Reads an IANA time zone name, like `Europe/London`.
///
/// # Errors
///
/// * [`ScheduleError::UnknownTimeZone`] if it isn't one
pub fn parse_time_zone(name: &str) -> Result<Tz, ScheduleError> {
    name.trim()
        .parse()
        .map_err(|_| ScheduleError::UnknownTimeZone(name.to_string()))
}

/// The first time after `after` (milliseconds since the Unix epoch) that the
/// clock in `zone` reads `time` on one of `days`, or on any day if `days` is
/// empty, in milliseconds since the Unix epoch.
///
/// When the clocks go forward past `time`, it comes an hour late; when they
/// go back over it, it comes the first time the clock reads it.
#[must_use]
pub fn next_time_of_day(
    time: NaiveTime,
    days: &[ScheduleDay],
    zone: Tz,
    after: u64,
) -> Option<u64> {
    let after = i64::try_from(after).ok()?;
    let today = zone.timestamp_millis_opt(after).single()?.date_naive();

    (0..=7)
        .filter_map(|offset| today.checked_add_days(Days::new(offset)))
        .filter(|date| {
            days.is_empty()
                || days.contains(&ScheduleDay::from_days_from_monday(
                    date.weekday().num_days_from_monday(),
                ))
        })
        .filter_map(|date| {
            let local = date.and_time(time);
            zone.from_local_datetime(&local).earliest().or_else(|| {
                zone.from_local_datetime(&(local + TimeDelta::hours(1)))
                    .earliest()
            })
        })
        .map(|at| at.timestamp_millis())
        .find(|at| *at > after)
        .and_then(|at| u64::try_from(at).ok())
}

/// When a repeating schedule runs next after `now`, or `None` if it doesn't
/// repeat (or its repeat can't be read).
fn next_repeat(schedule: &SessionSchedule, now: u64) -> Option<u64> {
    let repeat = schedule.repeat.as_ref()?;
    let zone = parse_time_zone(schedule.time_zone.as_deref()?).ok()?;
    let time = NaiveTime::from_hms_opt(repeat.hour.into(), repeat.minute.into(), 0)?;
    next_time_of_day(time, &repeat.days, zone, now)
}

/// Identifies an item in a session's queue across queue edits: its
/// [`moosicbox_media_models::MediaRef`], such as `TRACK:LOCAL:17`.
fn item_key(item: &ApiMediaItem) -> String {
    item.media_ref().to_string()
}

/// The key of the session's current item, if it has one.
fn current_item_key(session: &Session) -> Option<String> {
    session
        .position
        .and_then(|position| session.playlist.items.get(usize::from(position)))
        .map(item_key)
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
/// A time of day ([`ScheduleWhen::TimeOfDay`]) is read in the request's time
/// zone, which is kept with the schedule.
///
/// # Errors
///
/// * [`ScheduleError::NoSession`] if the session doesn't exist
/// * [`ScheduleError::EndOfTrackStart`] if a start is asked to wait for the
///   end of a track
/// * [`ScheduleError::NoCurrentTrack`] if a sleep timer is asked to wait for
///   the end of the current track and the session has none
/// * [`ScheduleError::InvalidTime`] if a time of day is out of range
/// * [`ScheduleError::MissingTimeZone`] if a time of day comes without a time
///   zone
/// * [`ScheduleError::UnknownTimeZone`] if the time zone isn't an IANA time
///   zone
/// * [`ScheduleError::StartOnlyOption`] if a sleep timer is asked to fade in
///   or stop after a while
/// * [`ScheduleError::FadeInTooLong`] if the fade-in is longer than
///   [`MAX_FADE_IN_SECONDS`]
/// * [`ScheduleError::Db`] if a database error occurs
pub async fn set_schedule(
    db: &LibraryDatabase,
    request: &CreateSessionSchedule,
) -> Result<SessionSchedule, ScheduleError> {
    let fade_in_seconds = request.fade_in_seconds.filter(|x| *x > 0);
    let stop_after_minutes = request.stop_after_minutes.filter(|x| *x > 0);
    if request.action != ScheduleAction::Start
        && (fade_in_seconds.is_some() || stop_after_minutes.is_some())
    {
        return Err(ScheduleError::StartOnlyOption);
    }
    if fade_in_seconds.is_some_and(|x| x > MAX_FADE_IN_SECONDS) {
        return Err(ScheduleError::FadeInTooLong);
    }
    let zone = request
        .time_zone
        .as_deref()
        .map(parse_time_zone)
        .transpose()?;

    let session = crate::db::get_session(db, request.session_id)
        .await?
        .ok_or(ScheduleError::NoSession(request.session_id))?;

    let (run_at, media, repeat) = match &request.when {
        ScheduleWhen::At { at } => (Some(*at), None, None),
        ScheduleWhen::InMinutes { minutes } => (
            Some(now_millis().saturating_add(u64::from(*minutes) * MINUTE_MILLIS)),
            None,
            None,
        ),
        ScheduleWhen::EndOfTrack => {
            if request.action != ScheduleAction::Stop {
                return Err(ScheduleError::EndOfTrackStart);
            }
            let media = current_item_key(&session)
                .ok_or(ScheduleError::NoCurrentTrack(request.session_id))?;
            (None, Some(media), None)
        }
        ScheduleWhen::TimeOfDay { hour, minute, days } => {
            let (hour, minute) = (*hour, *minute);
            let invalid = ScheduleError::InvalidTime { hour, minute };
            let Some(time) = NaiveTime::from_hms_opt(hour.into(), minute.into(), 0) else {
                return Err(invalid);
            };
            let zone = zone.ok_or(ScheduleError::MissingTimeZone)?;
            let days = sorted_days(days);
            let at = next_time_of_day(time, &days, zone, now_millis()).ok_or(invalid)?;
            let repeat = (!days.is_empty()).then_some(ScheduleRepeat { hour, minute, days });
            (Some(at), None, repeat)
        }
    };

    Ok(replace_schedule(
        db,
        &NewSchedule {
            session_id: request.session_id,
            action: request.action,
            run_at,
            media,
            repeat: repeat.as_ref(),
            time_zone: zone.as_ref().map(|x| x.name()),
            fade_in_seconds,
            stop_after_minutes,
        },
    )
    .await?)
}

/// A schedule to save.
struct NewSchedule<'a> {
    session_id: u64,
    action: ScheduleAction,
    run_at: Option<u64>,
    /// The key of the item an end-of-track timer waits for (see [`item_key`]).
    media: Option<String>,
    repeat: Option<&'a ScheduleRepeat>,
    time_zone: Option<&'a str>,
    fade_in_seconds: Option<u32>,
    stop_after_minutes: Option<u32>,
}

/// Saves a schedule, replacing the session's last one of its kind.
async fn replace_schedule(
    db: &LibraryDatabase,
    schedule: &NewSchedule<'_>,
) -> Result<SessionSchedule, DatabaseFetchError> {
    delete_schedule(db, schedule.session_id, schedule.action).await?;

    let row = db
        .insert("session_schedules")
        .value("session_id", schedule.session_id)
        .value("action", schedule.action.as_ref())
        .value("run_at", schedule.run_at)
        .value("media", schedule.media.clone())
        .value("time_zone", schedule.time_zone)
        .value(
            "repeat_days",
            schedule.repeat.map(|x| days_to_string(&x.days)),
        )
        .value("repeat_hour", schedule.repeat.map(|x| u32::from(x.hour)))
        .value(
            "repeat_minute",
            schedule.repeat.map(|x| u32::from(x.minute)),
        )
        .value("fade_in_seconds", schedule.fade_in_seconds)
        .value("stop_after_minutes", schedule.stop_after_minutes)
        .execute(&**db)
        .await?;

    Ok(row.to_value_type()?)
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

/// Cancels all of a session's schedules and forgets their runs, when the
/// session is deleted.
pub(crate) async fn delete_session_schedules(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<(), DatabaseFetchError> {
    db.delete("session_schedules")
        .where_eq("session_id", session_id)
        .execute(&**db)
        .await?;
    db.delete("session_schedule_runs")
        .where_eq("session_id", session_id)
        .execute(&**db)
        .await?;
    Ok(())
}

/// Returns a session's latest schedule runs, the latest first.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_schedule_runs(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<Vec<ScheduleRun>, DatabaseFetchError> {
    let mut runs = db
        .select("session_schedule_runs")
        .where_eq("session_id", session_id)
        .execute(&**db)
        .await?
        .iter()
        .map(ToValueType::to_value_type)
        .collect::<Result<Vec<ScheduleRun>, _>>()?;
    runs.sort_by_key(|x| std::cmp::Reverse((x.ran_at, x.id)));
    Ok(runs)
}

/// Records a run of `schedule`, as [`take_due_schedules`] returned it, and
/// forgets all but the session's last [`RUN_HISTORY_LEN`] runs.
///
/// # Errors
///
/// * If a database error occurs
pub async fn record_run(
    db: &LibraryDatabase,
    schedule: &SessionSchedule,
    result: ScheduleRunResult,
    error: Option<&str>,
) -> Result<ScheduleRun, DatabaseFetchError> {
    let now = now_millis();
    let row = db
        .insert("session_schedule_runs")
        .value("session_id", schedule.session_id)
        .value("schedule_id", schedule.id)
        .value("action", schedule.action.as_ref())
        .value("due_at", schedule.at().unwrap_or(now))
        .value("ran_at", now)
        .value("result", result.as_ref())
        .value("error", error)
        .execute(&**db)
        .await?;

    let old = get_schedule_runs(db, schedule.session_id)
        .await?
        .into_iter()
        .skip(RUN_HISTORY_LEN)
        .map(|x| x.id)
        .collect::<Vec<_>>();
    if !old.is_empty() {
        db.delete("session_schedule_runs")
            .where_in("id", old)
            .execute(&**db)
            .await?;
    }

    Ok(row.to_value_type()?)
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

/// Takes the schedules due to run now, the earliest first, for the caller
/// to run and then [`record_run`].
///
/// A schedule that runs once is removed; a repeating one moves on to its
/// next time. A start that stops after a while sets the session's sleep
/// timer for then.
///
/// Starts more than [`START_GRACE_MILLIS`] late aren't returned: they were
/// missed, and starting the music now would surprise. Their runs are
/// recorded as [`ScheduleRunResult::Missed`].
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

    let mut runnable = Vec::with_capacity(due.len());

    for schedule in due {
        if let Some(next) = next_repeat(&schedule, now) {
            db.update("session_schedules")
                .where_eq("id", schedule.id)
                .value("run_at", next)
                .execute(&**db)
                .await?;
        } else {
            db.delete("session_schedules")
                .where_eq("id", schedule.id)
                .execute(&**db)
                .await?;
        }

        let missed = schedule.action == ScheduleAction::Start
            && schedule
                .at()
                .is_some_and(|at| now.saturating_sub(at) > START_GRACE_MILLIS);
        if missed {
            log::info!(
                "Skipping session {}'s scheduled start: it was missed by more than {} minutes",
                schedule.session_id,
                START_GRACE_MILLIS / MINUTE_MILLIS
            );
            record_run(db, &schedule, ScheduleRunResult::Missed, None).await?;
            continue;
        }

        if schedule.action == ScheduleAction::Start
            && let Some(minutes) = schedule.stop_after_minutes
        {
            set_stop_after(db, &schedule, minutes, now).await?;
        }

        runnable.push(schedule);
    }

    Ok(runnable)
}

/// Sets the sleep timer of a start that stops after `minutes`, replacing
/// the session's one-time sleep timer. A repeating one is kept instead, so
/// the alarm doesn't delete it for good.
async fn set_stop_after(
    db: &LibraryDatabase,
    start: &SessionSchedule,
    minutes: u32,
    now: u64,
) -> Result<(), DatabaseFetchError> {
    let repeating_stop = get_schedules(db, start.session_id)
        .await?
        .into_iter()
        .any(|x| x.action == ScheduleAction::Stop && x.repeat.is_some());
    if repeating_stop {
        log::info!(
            "Not stopping session {} after {minutes} minutes: it keeps its repeating sleep timer",
            start.session_id
        );
        return Ok(());
    }

    replace_schedule(
        db,
        &NewSchedule {
            session_id: start.session_id,
            action: ScheduleAction::Stop,
            run_at: Some(now.saturating_add(u64::from(minutes) * MINUTE_MILLIS)),
            media: None,
            repeat: None,
            time_zone: start.time_zone.as_deref(),
            fade_in_seconds: None,
            stop_after_minutes: None,
        },
    )
    .await?;
    Ok(())
}

/// Whether running `schedule` fades `session`'s volume in: it's a start with
/// a fade-in, and the session isn't already playing, which a fade would
/// interrupt.
fn fades_in(schedule: &SessionSchedule, session: &Session) -> bool {
    schedule.action == ScheduleAction::Start
        && schedule.fade_in_seconds.is_some()
        && !session.playing
}

/// How close a session's volume must stay to the fade's for the fade to go
/// on. Further off, someone changed the volume, and the fade stops.
const FADE_VOLUME_TOLERANCE: f64 = 0.01;

/// A scheduled start's fade-in: the session starts silent, and its volume
/// rises to where it was over the fade's length.
///
/// The volume rises with the square of the time passed, which sounds closer
/// to an even rise in loudness than a straight line.
#[derive(Debug, Clone, PartialEq)]
pub struct Fade {
    /// The session fading in.
    pub session_id: u64,
    /// Where the session plays: the volume is only meant for there.
    pub playback_target: Option<PlaybackTarget>,
    /// The volume it rises to.
    pub target: f64,
    /// When it started, in milliseconds since the Unix epoch.
    pub started_at: u64,
    /// How long it lasts, in milliseconds.
    pub duration_millis: u64,
    /// The volume it last set.
    pub volume: f64,
}

/// What a fade does next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FadeStep {
    /// Set the session's volume to this, and step again later.
    Volume(f64),
    /// The fade is over: set the session's volume to this, if given.
    Done(Option<f64>),
}

impl Fade {
    /// The fade-in that running `schedule` starts on `session`, as it was
    /// before running it, if it fades in. A session at no volume rises to
    /// full volume, so the alarm is heard.
    #[must_use]
    pub fn for_start(schedule: &SessionSchedule, session: &Session, now: u64) -> Option<Self> {
        if !fades_in(schedule, session) {
            return None;
        }
        Some(Self {
            session_id: session.id,
            playback_target: session.playback_target.clone(),
            target: session.volume.filter(|x| *x > 0.0).unwrap_or(1.0),
            started_at: now,
            duration_millis: u64::from(schedule.fade_in_seconds?) * 1000,
            volume: 0.0,
        })
    }

    /// The fade's volume at `now`.
    #[must_use]
    pub fn volume_at(&self, now: u64) -> f64 {
        let elapsed = now.saturating_sub(self.started_at);
        if elapsed >= self.duration_millis {
            return self.target;
        }
        #[allow(clippy::cast_precision_loss)]
        let progress = elapsed as f64 / self.duration_millis as f64;
        self.target * progress * progress
    }

    /// The fade's next step at `now`, given its session as it is now.
    ///
    /// * If the session plays somewhere else, it ends without a volume, as its target may be
    ///   far too loud there.
    /// * Once its time is up, it ends at its target volume.
    /// * If the session stopped playing, it ends at its target volume, so
    ///   playing again isn't silent.
    /// * If the session's volume changed from what the fade last set,
    ///   someone turned it up or down, so it ends where they left it.
    pub fn step(&mut self, session: &Session, now: u64) -> FadeStep {
        if session.playback_target != self.playback_target {
            return FadeStep::Done(None);
        }
        if session
            .volume
            .is_some_and(|x| (x - self.volume).abs() > FADE_VOLUME_TOLERANCE)
        {
            return FadeStep::Done(None);
        }
        if !session.playing || now.saturating_sub(self.started_at) >= self.duration_millis {
            return FadeStep::Done(Some(self.target));
        }
        self.volume = self.volume_at(now);
        FadeStep::Volume(self.volume)
    }
}

/// The update that sets a fading session's volume.
#[must_use]
pub fn volume_update(session: &Session, profile: &str, volume: f64) -> UpdateSession {
    UpdateSession {
        volume: Some(volume),
        ..empty_update(session, profile)
    }
}

/// The update that carries out `schedule` on `session`. A start that fades
/// in starts silent.
#[must_use]
pub fn schedule_update(
    schedule: &SessionSchedule,
    session: &Session,
    profile: &str,
) -> UpdateSession {
    UpdateSession {
        playing: Some(schedule.action == ScheduleAction::Start),
        volume: fades_in(schedule, session).then_some(0.0),
        ..empty_update(session, profile)
    }
}

/// An update to `session` that changes nothing.
fn empty_update(session: &Session, profile: &str) -> UpdateSession {
    UpdateSession {
        session_id: session.id,
        profile: profile.to_string(),
        playback_target: session.playback_target.clone().unwrap_or_default(),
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
        media_quality: None,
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
    let waited_for: Option<String> = waiting.to_value("media")?;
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
    let current = current_item_key(&session);

    if update.play == Some(true) {
        if let Some(current) = current {
            db.update("session_schedules")
                .where_eq("id", id)
                .value("media", current)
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

    use moosicbox_media_models::MediaQualityRequest;
    use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};
    use moosicbox_video_models::api::ApiVideo;
    use pretty_assertions::assert_eq;
    use switchy_database::Database;

    use super::*;
    use crate::models::{
        CreateSession, CreateSessionPlaylist, ScheduleTrigger, UpdateSessionPlaylist,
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

    fn track(id: u64) -> ApiMediaItem {
        ApiTrack {
            track_id: id.into(),
            api_source: ApiSource::library(),
            ..Default::default()
        }
        .into()
    }

    fn video(id: &str) -> ApiMediaItem {
        ApiVideo {
            video_id: Id::String(id.into()),
            api_source: ApiSource::register("YouTube", "YouTube"),
            ..Default::default()
        }
        .into()
    }

    /// A session playing the first of `count` tracks.
    async fn session(db: &LibraryDatabase, count: u64) -> u64 {
        session_of(db, (1..=count).map(track).collect()).await
    }

    /// A session playing the first of `items`.
    async fn session_of(db: &LibraryDatabase, items: Vec<ApiMediaItem>) -> u64 {
        let session = crate::create_session(
            db,
            &CreateSession {
                name: "Test".into(),
                audio_zone_id: None,
                playlist: CreateSessionPlaylist::default(),
                media_quality: MediaQualityRequest::default(),
            },
        )
        .await
        .unwrap();
        crate::update_session(
            db,
            &UpdateSession {
                playlist: Some(UpdateSessionPlaylist {
                    session_playlist_id: session.playlist.id,
                    items,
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
            media_quality: None,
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
            time_zone: None,
            fade_in_seconds: None,
            stop_after_minutes: None,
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
        let mut items = session.playlist.items.clone();
        items.swap(1, 2);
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
                    items,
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
    async fn an_end_of_track_sleep_timer_waits_for_a_video_by_its_ref() {
        set_now(START);
        let db = library().await;
        // A track and a video with the same id are different items
        let session_id = session_of(&db, vec![video("7"), track(7), video("8")]).await;

        set_schedule(
            &db,
            &request(session_id, ScheduleAction::Stop, ScheduleWhen::EndOfTrack),
        )
        .await
        .unwrap();
        let waiting: Option<String> = db
            .select("session_schedules")
            .where_eq("session_id", session_id)
            .execute_first(&*db)
            .await
            .unwrap()
            .unwrap()
            .to_value("media")
            .unwrap();
        assert_eq!(waiting.as_deref(), Some("VIDEO:API:YouTube:7"));

        // Moving the video in the queue doesn't end it
        let session = crate::get_session(&db, session_id).await.unwrap().unwrap();
        let mut items = session.playlist.items.clone();
        items.swap(0, 2);
        crate::update_session(
            &db,
            &UpdateSession {
                playlist: Some(UpdateSessionPlaylist {
                    session_playlist_id: session.playlist.id,
                    items,
                }),
                position: Some(2),
                ..update(session_id)
            },
        )
        .await
        .unwrap();
        assert_eq!(next_run_at(&db).await.unwrap(), None);

        // The track with the video's id starting does
        crate::update_session(
            &db,
            &UpdateSession {
                position: Some(1),
                ..update(session_id)
            },
        )
        .await
        .unwrap();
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
                media_quality: MediaQualityRequest::default(),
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

    /// Milliseconds since the Unix epoch of a time in a time zone.
    fn zoned(zone: &str, date: (i32, u32, u32), time: (u32, u32)) -> u64 {
        let zone = parse_time_zone(zone).unwrap();
        let at = zone
            .with_ymd_and_hms(date.0, date.1, date.2, time.0, time.1, 0)
            .earliest()
            .unwrap();
        u64::try_from(at.timestamp_millis()).unwrap()
    }

    fn utc(date: (i32, u32, u32), time: (u32, u32)) -> u64 {
        zoned("UTC", date, time)
    }

    fn time(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
    }

    fn alarm(
        session_id: u64,
        hour: u8,
        minute: u8,
        days: &[ScheduleDay],
        zone: &str,
    ) -> CreateSessionSchedule {
        CreateSessionSchedule {
            time_zone: Some(zone.into()),
            ..request(
                session_id,
                ScheduleAction::Start,
                ScheduleWhen::TimeOfDay {
                    hour,
                    minute,
                    days: days.to_vec(),
                },
            )
        }
    }

    #[test]
    fn a_time_of_day_is_read_in_its_time_zone() {
        let london = parse_time_zone("Europe/London").unwrap();
        let new_york = parse_time_zone("America/New_York").unwrap();
        // Friday 12 June 2026, 12:00 UTC: 13:00 in London, 08:00 in New York
        let now = utc((2026, 6, 12), (12, 0));

        assert_eq!(
            next_time_of_day(time(7, 30), &[], london, now),
            Some(utc((2026, 6, 13), (6, 30)))
        );
        assert_eq!(
            next_time_of_day(time(9, 0), &[], new_york, now),
            Some(utc((2026, 6, 12), (13, 0)))
        );
        // The next weekday is Monday
        assert_eq!(
            next_time_of_day(time(7, 30), &ScheduleDay::WEEKDAYS, london, now),
            Some(utc((2026, 6, 15), (6, 30)))
        );
        // Friday's time has passed, so it's a week away
        assert_eq!(
            next_time_of_day(time(7, 30), &[ScheduleDay::Friday], new_york, now),
            Some(utc((2026, 6, 19), (11, 30)))
        );
    }

    #[test]
    fn a_time_of_day_follows_the_clock_changes() {
        let london = parse_time_zone("Europe/London").unwrap();

        // The clocks go forward from 01:00 to 02:00 on 28 March 2027, so
        // 01:30 comes an hour late, at 02:30 summer time
        let before = utc((2027, 3, 27), (12, 0));
        assert_eq!(
            next_time_of_day(time(1, 30), &[], london, before),
            Some(utc((2027, 3, 28), (1, 30)))
        );
        // 07:30 is an hour earlier in UTC after the change
        let day_before = next_time_of_day(time(7, 30), &[], london, before).unwrap();
        assert_eq!(day_before, utc((2027, 3, 28), (6, 30)));

        // The clocks go back from 02:00 to 01:00 on 25 October 2026: 01:30
        // comes the first time the clock reads it, and only once
        let before = utc((2026, 10, 24), (12, 0));
        let first = next_time_of_day(time(1, 30), &[], london, before).unwrap();
        assert_eq!(first, utc((2026, 10, 25), (0, 30)));
        assert_eq!(
            next_time_of_day(time(1, 30), &[], london, first),
            Some(utc((2026, 10, 26), (1, 30)))
        );
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn a_repeating_start_runs_on_its_days_in_its_time_zone() {
        // Friday 12 June 2026, 12:00 UTC
        set_now(utc((2026, 6, 12), (12, 0)));
        let db = library().await;
        let session_id = session(&db, 3).await;

        let schedule = set_schedule(
            &db,
            &alarm(
                session_id,
                7,
                30,
                &[ScheduleDay::Wednesday, ScheduleDay::Monday],
                "America/New_York",
            ),
        )
        .await
        .unwrap();
        let monday = utc((2026, 6, 15), (11, 30));
        assert_eq!(schedule.trigger, ScheduleTrigger::At { at: monday });
        assert_eq!(schedule.time_zone.as_deref(), Some("America/New_York"));
        assert_eq!(
            schedule.repeat,
            Some(ScheduleRepeat {
                hour: 7,
                minute: 30,
                days: vec![ScheduleDay::Monday, ScheduleDay::Wednesday],
            })
        );

        set_now(monday - 1);
        assert_eq!(take_due_schedules(&db).await.unwrap(), []);

        // It runs on Monday, and moves on to Wednesday
        set_now(monday);
        let due = take_due_schedules(&db).await.unwrap();
        assert_eq!(due, std::slice::from_ref(&schedule));
        record_run(&db, &due[0], ScheduleRunResult::Ran, None)
            .await
            .unwrap();
        let wednesday = utc((2026, 6, 17), (11, 30));
        assert_eq!(next_run_at(&db).await.unwrap(), Some(wednesday));
        assert_eq!(take_due_schedules(&db).await.unwrap(), []);

        // Then the next Monday
        set_now(wednesday + 1_000);
        assert_eq!(take_due_schedules(&db).await.unwrap().len(), 1);
        assert_eq!(
            next_run_at(&db).await.unwrap(),
            Some(utc((2026, 6, 22), (11, 30)))
        );

        let session = crate::get_session(&db, session_id).await.unwrap().unwrap();
        assert_eq!(session.schedules.len(), 1);
        assert_eq!(
            session
                .schedule_runs
                .iter()
                .map(|x| (x.result, x.due_at, x.ran_at))
                .collect::<Vec<_>>(),
            [(ScheduleRunResult::Ran, monday, monday)]
        );
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn a_one_time_time_of_day_runs_once() {
        set_now(utc((2026, 6, 12), (12, 0)));
        let db = library().await;
        let session_id = session(&db, 3).await;

        let schedule = set_schedule(&db, &alarm(session_id, 18, 0, &[], "Europe/London"))
            .await
            .unwrap();
        let at = utc((2026, 6, 12), (17, 0));
        assert_eq!(schedule.trigger, ScheduleTrigger::At { at });
        assert_eq!(schedule.repeat, None);

        set_now(at);
        assert_eq!(take_due_schedules(&db).await.unwrap(), [schedule]);
        assert_eq!(get_all_schedules(&db).await.unwrap(), []);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn a_missed_repeating_start_is_recorded_and_waits_for_its_next_day() {
        set_now(utc((2026, 6, 12), (12, 0)));
        let db = library().await;
        let session_id = session(&db, 3).await;

        let schedule = set_schedule(&db, &alarm(session_id, 7, 0, &ScheduleDay::ALL, "UTC"))
            .await
            .unwrap();
        // The server was off from before 07:00 until 08:00
        set_now(utc((2026, 6, 13), (8, 0)));
        assert_eq!(take_due_schedules(&db).await.unwrap(), []);
        assert_eq!(
            next_run_at(&db).await.unwrap(),
            Some(utc((2026, 6, 14), (7, 0)))
        );

        let runs = get_schedule_runs(&db, session_id).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].schedule_id, schedule.id);
        assert_eq!(runs[0].result, ScheduleRunResult::Missed);
        assert_eq!(runs[0].due_at, utc((2026, 6, 13), (7, 0)));
        assert_eq!(runs[0].ran_at, utc((2026, 6, 13), (8, 0)));
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn an_alarm_sets_a_sleep_timer_when_it_starts() {
        set_now(utc((2026, 6, 12), (12, 0)));
        let db = library().await;
        let session_id = session(&db, 3).await;

        // An old sleep timer is replaced by the alarm's
        set_schedule(
            &db,
            &request(
                session_id,
                ScheduleAction::Stop,
                ScheduleWhen::InMinutes { minutes: 600 },
            ),
        )
        .await
        .unwrap();
        set_schedule(
            &db,
            &CreateSessionSchedule {
                stop_after_minutes: Some(45),
                fade_in_seconds: Some(60),
                ..alarm(session_id, 13, 0, &ScheduleDay::ALL, "UTC")
            },
        )
        .await
        .unwrap();

        let at = utc((2026, 6, 12), (13, 0));
        set_now(at + 2_000);
        let due = take_due_schedules(&db).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].action, ScheduleAction::Start);
        assert_eq!(due[0].fade_in_seconds, Some(60));

        let stop = get_schedules(&db, session_id)
            .await
            .unwrap()
            .into_iter()
            .find(|x| x.action == ScheduleAction::Stop)
            .unwrap();
        assert_eq!(
            stop.trigger,
            ScheduleTrigger::At {
                at: at + 2_000 + 45 * MINUTE_MILLIS
            }
        );
        assert_eq!(stop.repeat, None);
        assert_eq!(stop.stop_after_minutes, None);
        assert_eq!(stop.time_zone.as_deref(), Some("UTC"));
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn an_alarm_keeps_a_repeating_sleep_timer() {
        set_now(utc((2026, 6, 12), (12, 0)));
        let db = library().await;
        let session_id = session(&db, 3).await;

        let bedtime = set_schedule(
            &db,
            &CreateSessionSchedule {
                action: ScheduleAction::Stop,
                ..alarm(session_id, 23, 0, &ScheduleDay::ALL, "UTC")
            },
        )
        .await
        .unwrap();
        set_schedule(
            &db,
            &CreateSessionSchedule {
                stop_after_minutes: Some(45),
                ..alarm(session_id, 13, 0, &ScheduleDay::ALL, "UTC")
            },
        )
        .await
        .unwrap();

        set_now(utc((2026, 6, 12), (13, 0)));
        assert_eq!(take_due_schedules(&db).await.unwrap().len(), 1);

        let stop = get_schedules(&db, session_id)
            .await
            .unwrap()
            .into_iter()
            .find(|x| x.action == ScheduleAction::Stop)
            .unwrap();
        assert_eq!(stop, bedtime);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn schedules_are_checked_before_they_are_saved() {
        set_now(utc((2026, 6, 12), (12, 0)));
        let db = library().await;
        let session_id = session(&db, 3).await;

        let sleep_timer_fading = CreateSessionSchedule {
            fade_in_seconds: Some(30),
            ..request(
                session_id,
                ScheduleAction::Stop,
                ScheduleWhen::InMinutes { minutes: 30 },
            )
        };
        let long_fade = CreateSessionSchedule {
            fade_in_seconds: Some(MAX_FADE_IN_SECONDS + 1),
            ..alarm(session_id, 7, 0, &[], "UTC")
        };
        let no_zone = CreateSessionSchedule {
            time_zone: None,
            ..alarm(session_id, 7, 0, &[], "UTC")
        };

        assert!(matches!(
            set_schedule(&db, &sleep_timer_fading).await,
            Err(ScheduleError::StartOnlyOption)
        ));
        assert!(matches!(
            set_schedule(&db, &long_fade).await,
            Err(ScheduleError::FadeInTooLong)
        ));
        assert!(matches!(
            set_schedule(&db, &no_zone).await,
            Err(ScheduleError::MissingTimeZone)
        ));
        assert!(matches!(
            set_schedule(&db, &alarm(session_id, 7, 0, &[], "Mars/Olympus_Mons")).await,
            Err(ScheduleError::UnknownTimeZone(_))
        ));
        assert!(matches!(
            set_schedule(&db, &alarm(session_id, 24, 0, &[], "UTC")).await,
            Err(ScheduleError::InvalidTime {
                hour: 24,
                minute: 0
            })
        ));
        assert_eq!(get_all_schedules(&db).await.unwrap(), []);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn a_session_keeps_only_its_latest_runs() {
        set_now(utc((2026, 6, 12), (12, 0)));
        let db = library().await;
        let session_id = session(&db, 3).await;

        for minutes in 1..=7 {
            set_schedule(
                &db,
                &request(
                    session_id,
                    ScheduleAction::Stop,
                    ScheduleWhen::InMinutes { minutes: 1 },
                ),
            )
            .await
            .unwrap();
            advance(MINUTE_MILLIS);
            let due = take_due_schedules(&db).await.unwrap();
            let result = if minutes == 7 {
                ScheduleRunResult::Failed
            } else {
                ScheduleRunResult::Ran
            };
            let error = (minutes == 7).then_some("No player");
            record_run(&db, &due[0], result, error).await.unwrap();
        }

        let runs = get_schedule_runs(&db, session_id).await.unwrap();
        assert_eq!(runs.len(), RUN_HISTORY_LEN);
        assert_eq!(runs[0].result, ScheduleRunResult::Failed);
        assert_eq!(runs[0].error.as_deref(), Some("No player"));
        assert!(runs.windows(2).all(|x| x[0].ran_at > x[1].ran_at));

        crate::delete_session(&db, session_id).await.unwrap();
        assert_eq!(get_schedule_runs(&db, session_id).await.unwrap(), []);
    }

    fn fading(seconds: u32) -> SessionSchedule {
        SessionSchedule {
            id: 1,
            session_id: 1,
            action: ScheduleAction::Start,
            trigger: ScheduleTrigger::At { at: START },
            repeat: None,
            time_zone: None,
            fade_in_seconds: Some(seconds),
            stop_after_minutes: None,
        }
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn a_fade_in_starts_silent_and_rises_to_the_session_volume() {
        set_now(START);
        let db = library().await;
        let session_id = session(&db, 3).await;
        crate::update_session(
            &db,
            &UpdateSession {
                playing: Some(false),
                volume: Some(0.8),
                ..update(session_id)
            },
        )
        .await
        .unwrap();
        let session = crate::get_session(&db, session_id).await.unwrap().unwrap();

        let schedule = fading(10);
        let start = schedule_update(&schedule, &session, "master");
        assert_eq!(start.playing, Some(true));
        assert_eq!(start.volume, Some(0.0));
        crate::update_session(&db, &start).await.unwrap();

        let mut fade = Fade::for_start(&schedule, &session, now_millis()).unwrap();
        assert!((fade.target - 0.8).abs() < f64::EPSILON);

        // Halfway, the volume is a quarter of the way up
        advance(5_000);
        let FadeStep::Volume(volume) = fade.step(
            &crate::get_session(&db, session_id).await.unwrap().unwrap(),
            now_millis(),
        ) else {
            panic!("The fade should go on");
        };
        assert!((volume - 0.2).abs() < 1e-9, "{volume}");
        crate::update_session(&db, &volume_update(&session, "master", volume))
            .await
            .unwrap();

        // At the end it's at the session's volume
        advance(5_000);
        assert_eq!(
            fade.step(
                &crate::get_session(&db, session_id).await.unwrap().unwrap(),
                now_millis(),
            ),
            FadeStep::Done(Some(0.8))
        );
    }

    #[test]
    fn a_fade_in_gives_way() {
        let session = |playing, volume| Session {
            id: 1,
            playing,
            volume: Some(volume),
            ..Session::default()
        };
        let schedule = fading(10);

        // A session already playing isn't faded
        assert_eq!(Fade::for_start(&schedule, &session(true, 0.5), START), None);
        assert_eq!(
            schedule_update(&schedule, &session(true, 0.5), "master").volume,
            None
        );
        // A session at no volume rises to full volume
        let mut fade = Fade::for_start(&schedule, &session(false, 0.0), START).unwrap();
        assert!((fade.target - 1.0).abs() < f64::EPSILON);

        // Someone turning it up stops the fade where they left it
        assert_eq!(
            fade.clone().step(&session(true, 0.6), START + 1_000),
            FadeStep::Done(None)
        );
        // Pausing ends it at its target, so playing again isn't silent
        assert_eq!(
            fade.clone().step(&session(false, 0.0), START + 1_000),
            FadeStep::Done(Some(1.0))
        );
        // Somewhere else, its target isn't meant, whether it plays there or not
        for playing in [true, false] {
            let moved = Session {
                playback_target: Some(PlaybackTarget::AudioZone { audio_zone_id: 2 }),
                ..session(playing, 0.0)
            };
            assert_eq!(
                fade.clone().step(&moved, START + 20_000),
                FadeStep::Done(None)
            );
        }
        assert!(matches!(
            fade.step(&session(true, 0.0), START + 1_000),
            FadeStep::Volume(_)
        ));
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn schedules_from_before_repeats_still_load() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library_sqlite_until(
            &*db,
            Some("2026-12-05-120000_create_session_schedules"),
        )
        .await
        .unwrap();
        db.insert("session_schedules")
            .value("session_id", 1_u64)
            .value("action", "STOP")
            .value("run_at", START)
            .execute(&*db)
            .await
            .unwrap();

        moosicbox_schema::migrate_library_sqlite_until(&*db, None)
            .await
            .unwrap();
        let db: Arc<Box<dyn Database>> = Arc::new(db);
        let db = LibraryDatabase::from(db);

        let schedules = get_all_schedules(&db).await.unwrap();
        assert_eq!(schedules.len(), 1);
        assert_eq!(schedules[0].trigger, ScheduleTrigger::At { at: START });
        assert_eq!(schedules[0].repeat, None);
        assert_eq!(schedules[0].time_zone, None);
        assert_eq!(get_schedule_runs(&db, 1).await.unwrap(), []);
    }
}
