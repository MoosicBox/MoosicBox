//! Scheduled playback: a session's sleep timer, which stops it, and its
//! scheduled start, which starts it.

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

/// When a new schedule should run.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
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
    /// When it runs.
    pub trigger: ScheduleTrigger,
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

        Ok(SessionSchedule {
            id: self.to_value("id")?,
            session_id: self.to_value("session_id")?,
            action: action
                .parse()
                .map_err(|_| ParseError::ConvertType(format!("action: {action}")))?,
            trigger: self
                .to_value::<Option<u64>>("run_at")?
                .map_or(ScheduleTrigger::EndOfTrack, |at| ScheduleTrigger::At { at }),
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
}
