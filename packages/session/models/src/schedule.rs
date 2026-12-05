//! Scheduled playback: a session's sleep timer, which stops it, and its
//! scheduled start, which starts it.
//!
//! A schedule runs once, or repeats at a time of day on chosen days of the
//! week, read in the time zone its client gave. A scheduled start can fade
//! the volume in and stop the session again after a while, like an alarm.
//! Each session keeps a short history of its schedules' runs.

use moosicbox_json_utils::{ParseError, ToValueType, database::ToValue as _};
use serde::{Deserialize, Serialize};
use strum_macros::{AsRefStr, EnumString};

/// What a schedule does to its session when it runs.
#[derive(
    Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, EnumString, AsRefStr,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ScheduleAction {
    /// Start playing the session's queue from its current track.
    Start,
    /// Stop playback: a sleep timer.
    Stop,
}

/// When a schedule runs.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ScheduleTrigger {
    /// At a time, in milliseconds since the Unix epoch.
    At {
        /// The time to run, in milliseconds since the Unix epoch.
        at: u64,
    },
    /// Once the track the session was playing when the schedule was made
    /// stops being its current track: it finished, or was skipped.
    EndOfTrack,
}

/// A day of the week.
#[derive(
    Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, EnumString, AsRefStr,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ScheduleDay {
    /// Monday.
    Monday,
    /// Tuesday.
    Tuesday,
    /// Wednesday.
    Wednesday,
    /// Thursday.
    Thursday,
    /// Friday.
    Friday,
    /// Saturday.
    Saturday,
    /// Sunday.
    Sunday,
}

impl ScheduleDay {
    /// Every day of the week, Monday first.
    pub const ALL: [Self; 7] = [
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
        Self::Sunday,
    ];

    /// Monday to Friday.
    pub const WEEKDAYS: [Self; 5] = [
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
    ];

    /// Saturday and Sunday.
    pub const WEEKEND: [Self; 2] = [Self::Saturday, Self::Sunday];

    /// The day `days` days after Monday, wrapping around the week.
    #[must_use]
    pub const fn from_days_from_monday(days: u32) -> Self {
        Self::ALL[(days % 7) as usize]
    }

    /// The day's short name, like "Mon".
    #[must_use]
    pub const fn short_name(self) -> &'static str {
        match self {
            Self::Monday => "Mon",
            Self::Tuesday => "Tue",
            Self::Wednesday => "Wed",
            Self::Thursday => "Thu",
            Self::Friday => "Fri",
            Self::Saturday => "Sat",
            Self::Sunday => "Sun",
        }
    }
}

/// Puts `days` in week order, Monday first, without repeats.
#[must_use]
pub fn sorted_days(days: &[ScheduleDay]) -> Vec<ScheduleDay> {
    let mut days = days.to_vec();
    days.sort_unstable();
    days.dedup();
    days
}

/// Stores days as a comma-separated list, like `MONDAY,FRIDAY`.
#[must_use]
pub fn days_to_string(days: &[ScheduleDay]) -> String {
    days.iter()
        .map(AsRef::as_ref)
        .collect::<Vec<&str>>()
        .join(",")
}

/// Reads days stored by [`days_to_string`], in week order.
///
/// # Errors
///
/// * If an entry isn't a day of the week
pub fn days_from_string(days: &str) -> Result<Vec<ScheduleDay>, ParseError> {
    let days = days
        .split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(|day| {
            day.parse()
                .map_err(|_| ParseError::ConvertType(format!("day: {day}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(sorted_days(&days))
}

/// How a schedule repeats: at a time of day, on chosen days of the week, in
/// the schedule's time zone.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ScheduleRepeat {
    /// The hour of the day it runs, 0 to 23.
    pub hour: u8,
    /// The minute of the hour it runs, 0 to 59.
    pub minute: u8,
    /// The days it runs on, Monday first. All seven means every day.
    pub days: Vec<ScheduleDay>,
}

impl ScheduleRepeat {
    /// Whether it runs every day.
    #[must_use]
    pub fn is_daily(&self) -> bool {
        ScheduleDay::ALL.iter().all(|x| self.days.contains(x))
    }
}

/// When a new schedule should run.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ScheduleWhen {
    /// At a time, in milliseconds since the Unix epoch.
    At {
        /// The time to run, in milliseconds since the Unix epoch.
        at: u64,
    },
    /// A number of minutes from now, by the server's clock.
    #[serde(rename_all = "camelCase")]
    InMinutes {
        /// How many minutes from now to run.
        minutes: u32,
    },
    /// At the end of the session's current track.
    EndOfTrack,
    /// The next time the clock in the request's time zone reads
    /// `hour`:`minute`. With `days`, it repeats at that time on each of them;
    /// without, it runs once.
    TimeOfDay {
        /// The hour of the day, 0 to 23.
        hour: u8,
        /// The minute of the hour, 0 to 59.
        minute: u8,
        /// The days of the week to repeat on. Empty runs it once.
        #[serde(default)]
        days: Vec<ScheduleDay>,
    },
}

/// A session's scheduled start or stop.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SessionSchedule {
    /// The schedule's ID.
    pub id: u64,
    /// The session it starts or stops.
    pub session_id: u64,
    /// Whether it starts or stops the session.
    pub action: ScheduleAction,
    /// When it runs next.
    pub trigger: ScheduleTrigger,
    /// How it repeats, if it does.
    #[serde(default)]
    pub repeat: Option<ScheduleRepeat>,
    /// The IANA time zone its times are read in, like `Europe/London`, as the
    /// client that made it gave.
    #[serde(default)]
    pub time_zone: Option<String>,
    /// For a start, how many seconds to fade the volume in over.
    #[serde(default)]
    pub fade_in_seconds: Option<u32>,
    /// For a start, how many minutes to play before stopping again.
    #[serde(default)]
    pub stop_after_minutes: Option<u32>,
}

impl SessionSchedule {
    /// Whether the schedule is due to run at `now` (milliseconds since the
    /// Unix epoch). A schedule waiting for the end of a track is never due by
    /// the clock.
    #[must_use]
    pub const fn is_due(&self, now: u64) -> bool {
        match self.trigger {
            ScheduleTrigger::At { at } => at <= now,
            ScheduleTrigger::EndOfTrack => false,
        }
    }

    /// The time the schedule runs, if it runs by the clock.
    #[must_use]
    pub const fn at(&self) -> Option<u64> {
        match self.trigger {
            ScheduleTrigger::At { at } => Some(at),
            ScheduleTrigger::EndOfTrack => None,
        }
    }
}

impl ToValueType<SessionSchedule> for &switchy_database::Row {
    fn to_value_type(self) -> Result<SessionSchedule, ParseError> {
        let action: String = self.to_value("action")?;
        let repeat = match self.to_value::<Option<String>>("repeat_days")? {
            Some(days) => Some(ScheduleRepeat {
                hour: self.to_value("repeat_hour")?,
                minute: self.to_value("repeat_minute")?,
                days: days_from_string(&days)?,
            }),
            None => None,
        };

        Ok(SessionSchedule {
            id: self.to_value("id")?,
            session_id: self.to_value("session_id")?,
            action: action
                .parse()
                .map_err(|_| ParseError::ConvertType(format!("action: {action}")))?,
            trigger: self
                .to_value::<Option<u64>>("run_at")?
                .map_or(ScheduleTrigger::EndOfTrack, |at| ScheduleTrigger::At { at }),
            repeat,
            time_zone: self.to_value("time_zone")?,
            fade_in_seconds: self.to_value("fade_in_seconds")?,
            stop_after_minutes: self.to_value("stop_after_minutes")?,
        })
    }
}

/// How a schedule's run went.
#[derive(
    Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, EnumString, AsRefStr,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ScheduleRunResult {
    /// It started or stopped the session.
    Ran,
    /// It was due while the server was off, too long ago to start the music
    /// now, so it was skipped.
    Missed,
    /// Starting or stopping the session failed.
    Failed,
}

/// One run of a session's schedule, for its history.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ScheduleRun {
    /// The run's ID.
    pub id: u64,
    /// The session the schedule started or stopped.
    pub session_id: u64,
    /// The schedule that ran.
    pub schedule_id: u64,
    /// Whether it started or stopped the session.
    pub action: ScheduleAction,
    /// When it was due, in milliseconds since the Unix epoch.
    pub due_at: u64,
    /// When it ran, in milliseconds since the Unix epoch.
    pub ran_at: u64,
    /// How it went.
    pub result: ScheduleRunResult,
    /// Why it failed, if it did.
    #[serde(default)]
    pub error: Option<String>,
}

impl ToValueType<ScheduleRun> for &switchy_database::Row {
    fn to_value_type(self) -> Result<ScheduleRun, ParseError> {
        let action: String = self.to_value("action")?;
        let result: String = self.to_value("result")?;

        Ok(ScheduleRun {
            id: self.to_value("id")?,
            session_id: self.to_value("session_id")?,
            schedule_id: self.to_value("schedule_id")?,
            action: action
                .parse()
                .map_err(|_| ParseError::ConvertType(format!("action: {action}")))?,
            due_at: self.to_value("due_at")?,
            ran_at: self.to_value("ran_at")?,
            result: result
                .parse()
                .map_err(|_| ParseError::ConvertType(format!("result: {result}")))?,
            error: self.to_value("error")?,
        })
    }
}

/// Request to schedule a session's start or stop. A session has at most one
/// of each, so this replaces any it already has.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateSessionSchedule {
    /// The session to start or stop.
    pub session_id: u64,
    /// Whether to start or stop it.
    pub action: ScheduleAction,
    /// When to do it.
    pub when: ScheduleWhen,
    /// The client's IANA time zone, like `Europe/London`, which a time of day
    /// is read in. A time of day needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// For a start, how many seconds to fade the volume in over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_in_seconds: Option<u32>,
    /// For a start, how many minutes to play before stopping again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_after_minutes: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(trigger: ScheduleTrigger) -> SessionSchedule {
        SessionSchedule {
            id: 1,
            session_id: 1,
            action: ScheduleAction::Stop,
            trigger,
            repeat: None,
            time_zone: None,
            fade_in_seconds: None,
            stop_after_minutes: None,
        }
    }

    #[test]
    fn a_timed_schedule_is_due_from_its_time_on() {
        let schedule = schedule(ScheduleTrigger::At { at: 1_000 });
        assert!(!schedule.is_due(999));
        assert!(schedule.is_due(1_000));
        assert!(schedule.is_due(5_000));
        assert_eq!(schedule.at(), Some(1_000));
    }

    #[test]
    fn an_end_of_track_schedule_is_never_due_by_the_clock() {
        let schedule = schedule(ScheduleTrigger::EndOfTrack);
        assert!(!schedule.is_due(u64::MAX));
        assert_eq!(schedule.at(), None);
    }

    #[test]
    fn requests_serialize_with_tagged_triggers() {
        let request = CreateSessionSchedule {
            session_id: 3,
            action: ScheduleAction::Stop,
            when: ScheduleWhen::InMinutes { minutes: 30 },
            time_zone: None,
            fade_in_seconds: None,
            stop_after_minutes: None,
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "sessionId": 3,
                "action": "STOP",
                "when": { "type": "IN_MINUTES", "minutes": 30 },
            })
        );
        assert_eq!(
            serde_json::from_value::<CreateSessionSchedule>(json).unwrap(),
            request
        );
    }

    #[test]
    fn a_repeating_start_serializes_its_days_and_options() {
        let request = CreateSessionSchedule {
            session_id: 3,
            action: ScheduleAction::Start,
            when: ScheduleWhen::TimeOfDay {
                hour: 7,
                minute: 30,
                days: ScheduleDay::WEEKDAYS.to_vec(),
            },
            time_zone: Some("Europe/London".into()),
            fade_in_seconds: Some(60),
            stop_after_minutes: Some(45),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "sessionId": 3,
                "action": "START",
                "when": {
                    "type": "TIME_OF_DAY",
                    "hour": 7,
                    "minute": 30,
                    "days": ["MONDAY", "TUESDAY", "WEDNESDAY", "THURSDAY", "FRIDAY"],
                },
                "timeZone": "Europe/London",
                "fadeInSeconds": 60,
                "stopAfterMinutes": 45,
            })
        );
        assert_eq!(
            serde_json::from_value::<CreateSessionSchedule>(json).unwrap(),
            request
        );
    }

    #[test]
    fn days_are_stored_in_week_order() {
        let days = [
            ScheduleDay::Sunday,
            ScheduleDay::Monday,
            ScheduleDay::Sunday,
        ];
        assert_eq!(days_to_string(&sorted_days(&days)), "MONDAY,SUNDAY");
        assert_eq!(
            days_from_string("SUNDAY,MONDAY").unwrap(),
            [ScheduleDay::Monday, ScheduleDay::Sunday]
        );
        assert_eq!(days_from_string("").unwrap(), []);
        assert!(days_from_string("MONDAY,SOMEDAY").is_err());
        assert_eq!(ScheduleDay::from_days_from_monday(7), ScheduleDay::Monday);
        assert_eq!(ScheduleDay::from_days_from_monday(6), ScheduleDay::Sunday);
    }

    #[test]
    fn a_repeat_on_all_seven_days_is_daily() {
        let repeat = |days: &[ScheduleDay]| ScheduleRepeat {
            hour: 7,
            minute: 0,
            days: days.to_vec(),
        };
        assert!(repeat(&ScheduleDay::ALL).is_daily());
        assert!(!repeat(&ScheduleDay::WEEKDAYS).is_daily());
    }
}
