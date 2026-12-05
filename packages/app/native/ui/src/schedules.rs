//! Scheduled playback UI: the sleep timer, which stops the current session,
//! and a session's scheduled start.
//!
//! The server keeps and runs the schedules, so they work whichever player a
//! session is on. Times are shown and entered in this device's local time.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_date_utils::chrono::{
    DateTime, Days, Local, NaiveTime, TimeDelta, TimeZone as _, Timelike as _,
};
use moosicbox_session_models::{ApiSession, ScheduleAction, ScheduleTrigger, SessionSchedule};

use crate::{FOOTER_ICON_SIZE, modal, public_img};

/// DOM element ID for the sleep timer modal.
pub const SLEEP_TIMER_ID: &str = "sleep-timer";
/// DOM element ID for the sleep timer modal content.
pub const SLEEP_TIMER_CONTENT_ID: &str = "sleep-timer-content";
/// Route of the current session's sleep timer.
pub const SLEEP_TIMER_URL: &str = "/sleep-timer";
/// Route of a session's scheduled start.
pub const SCHEDULED_START_URL: &str = "/playback-sessions/start";

/// The sleep timer lengths offered, in minutes.
const SLEEP_TIMER_MINUTES: &[u32] = &[15, 30, 45, 60, 90];

/// Renders the button that opens the sleep timer.
#[must_use]
pub fn sleep_timer_button() -> Containers {
    container! {
        button
            width=(FOOTER_ICON_SIZE)
            height=(FOOTER_ICON_SIZE)
            margin-left=10
            hx-get=(SLEEP_TIMER_URL)
            fx-click=fx { element_by_id(SLEEP_TIMER_ID).toggle_visibility() }
        {
            image
                width=(FOOTER_ICON_SIZE)
                height=(FOOTER_ICON_SIZE)
                src=(public_img!("sleep-timer-white.svg"));
        }
    }
}

/// Renders the sleep timer modal, which loads its choices on open.
#[must_use]
pub fn sleep_timer_modal() -> Containers {
    modal(
        SLEEP_TIMER_ID,
        &container! { h1 { "Sleep Timer" } },
        &container! {
            div id=(SLEEP_TIMER_CONTENT_ID) hx-get=(SLEEP_TIMER_URL) hx-trigger="load" {
                "Loading..."
            }
        },
    )
}

/// Renders the sleep timer's choices: how long until the current session
/// stops, or to stop it at the end of the current track, and whether one is
/// set.
#[must_use]
pub fn sleep_timer(timer: Option<&SessionSchedule>) -> Containers {
    let end_of_track = timer.is_some_and(|x| x.trigger == ScheduleTrigger::EndOfTrack);

    container! {
        div id=(SLEEP_TIMER_CONTENT_ID) gap=5 padding-y=10 {
            div padding-bottom=10 { (sleep_timer_label(timer, Local::now())) }
            @for minutes in SLEEP_TIMER_MINUTES {
                (timer_choice(
                    &duration_label(*minutes),
                    false,
                    &format!("{SLEEP_TIMER_URL}?minutes={minutes}"),
                ))
            }
            (timer_choice(
                "End of this track",
                end_of_track,
                &format!("{SLEEP_TIMER_URL}?endOfTrack=true"),
            ))
            @if timer.is_some() {
                button padding=10 border-radius=5 hx-delete=(SLEEP_TIMER_URL) { "Turn off" }
            }
        }
    }
}

/// One of the sleep timer's choices, which posts `url` to choose it.
fn timer_choice(label: &str, selected: bool, url: &str) -> Containers {
    container! {
        button
            padding=10
            border-radius=5
            background=[selected.then_some("#333")]
            hx-post=(url)
        {
            (label)
        }
    }
}

/// Renders a session's schedules for its card in the sessions panel: when
/// its sleep timer stops it, and its scheduled start, or a field to schedule
/// one.
#[must_use]
pub fn session_schedules(session: &ApiSession) -> Containers {
    let now = Local::now();
    let start_url = format!("{SCHEDULED_START_URL}?id={}", session.session_id);
    let timer = session.schedule(ScheduleAction::Stop);
    let start = session
        .schedule(ScheduleAction::Start)
        .and_then(SessionSchedule::at);

    container! {
        div gap=5 {
            @if timer.is_some() {
                div { (sleep_timer_label(timer, now)) }
            }
            div direction=row gap=10 align-items=center {
                @if let Some(at) = start {
                    (format!("Starts at {}", time_label(at, now)))
                    button hx-delete=(start_url) color=#8af { "Cancel" }
                } @else {
                    "Start at"
                    input
                        type=text
                        name="time"
                        placeholder="07:30"
                        width=80
                        hx-post=(start_url)
                        hx-trigger="change";
                }
            }
        }
    }
}

/// Describes the sleep timer.
fn sleep_timer_label(timer: Option<&SessionSchedule>, now: DateTime<Local>) -> String {
    match timer.map(|x| x.trigger) {
        None => "The sleep timer is off".to_string(),
        Some(ScheduleTrigger::EndOfTrack) => "Stops at the end of this track".to_string(),
        Some(ScheduleTrigger::At { at }) => format!("Stops at {}", time_label(at, now)),
    }
}

/// Names a sleep timer length.
fn duration_label(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes} minutes"),
        (1, 0) => "1 hour".to_string(),
        (hours, 0) => format!("{hours} hours"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

/// Shows a time, in milliseconds since the Unix epoch, as a local time of
/// day, naming the day unless it's today.
#[must_use]
pub fn time_label(at: u64, now: DateTime<Local>) -> String {
    let Some(at) = i64::try_from(at)
        .ok()
        .and_then(|x| Local.timestamp_millis_opt(x).single())
    else {
        return "an unknown time".to_string();
    };
    let time = at.format("%H:%M");
    let today = now.date_naive();

    if at.date_naive() == today {
        time.to_string()
    } else if today.checked_add_days(Days::new(1)) == Some(at.date_naive()) {
        format!("{time} tomorrow")
    } else {
        format!("{time} on {}", at.format("%a %-d %b"))
    }
}

/// The next time the local clock reads `input`, a time of day like `07:30`,
/// `7:30` or `7:30 pm`, in milliseconds since the Unix epoch.
#[must_use]
pub fn next_start_time(input: &str) -> Option<u64> {
    next_time_of_day(input, Local::now()).and_then(|x| u64::try_from(x.timestamp_millis()).ok())
}

/// The first moment after `now` that the local clock reads `input`.
fn next_time_of_day(input: &str, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let input = input.trim().to_uppercase();
    let time = ["%H:%M", "%I:%M %p", "%I:%M%p"]
        .iter()
        .find_map(|format| NaiveTime::parse_from_str(&input, format).ok())?;

    let today = now.date_naive();
    [today, today.checked_add_days(Days::new(1))?]
        .into_iter()
        .filter_map(|date| {
            let local = date.and_time(time);
            // When the clocks go forward past the time, it comes an hour late
            Local.from_local_datetime(&local).earliest().or_else(|| {
                Local
                    .from_local_datetime(&(local + TimeDelta::hours(1)))
                    .earliest()
            })
        })
        .find(|at| *at > now)
        .map(|at| at.with_nanosecond(0).unwrap_or(at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(date: (i32, u32, u32), time: (u32, u32)) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(date.0, date.1, date.2, time.0, time.1, 0)
            .earliest()
            .unwrap()
    }

    fn millis(at: DateTime<Local>) -> u64 {
        u64::try_from(at.timestamp_millis()).unwrap()
    }

    #[test]
    fn a_start_time_is_the_next_time_the_clock_reads_it() {
        let now = local((2026, 6, 10), (12, 0));
        assert_eq!(
            next_time_of_day("18:30", now),
            Some(local((2026, 6, 10), (18, 30)))
        );
        assert_eq!(
            next_time_of_day(" 7:30 ", now),
            Some(local((2026, 6, 11), (7, 30)))
        );
        assert_eq!(
            next_time_of_day("7:30 pm", now),
            Some(local((2026, 6, 10), (19, 30)))
        );
        assert_eq!(
            next_time_of_day("12:00", now),
            Some(local((2026, 6, 11), (12, 0)))
        );
    }

    #[test]
    fn a_start_time_must_be_a_time_of_day() {
        let now = local((2026, 6, 10), (12, 0));
        for input in ["", "soon", "25:00", "7", "12:60"] {
            assert_eq!(next_time_of_day(input, now), None, "{input}");
        }
    }

    #[test]
    fn times_name_their_day_unless_it_is_today() {
        let now = local((2026, 6, 10), (12, 0));
        assert_eq!(
            time_label(millis(local((2026, 6, 10), (23, 5))), now),
            "23:05"
        );
        assert_eq!(
            time_label(millis(local((2026, 6, 11), (7, 30))), now),
            "07:30 tomorrow"
        );
        assert_eq!(
            time_label(millis(local((2026, 6, 13), (7, 30))), now),
            "07:30 on Sat 13 Jun"
        );
    }

    #[test]
    fn sleep_timer_lengths_read_naturally() {
        assert_eq!(duration_label(15), "15 minutes");
        assert_eq!(duration_label(60), "1 hour");
        assert_eq!(duration_label(90), "1 h 30 min");
        assert_eq!(duration_label(120), "2 hours");
    }

    #[test]
    fn the_sleep_timer_says_when_it_stops() {
        let now = local((2026, 6, 10), (22, 0));
        let timer = |trigger| SessionSchedule {
            id: 1,
            session_id: 1,
            action: ScheduleAction::Stop,
            trigger,
            repeat: None,
            time_zone: None,
            fade_in_seconds: None,
            stop_after_minutes: None,
        };
        assert_eq!(sleep_timer_label(None, now), "The sleep timer is off");
        assert_eq!(
            sleep_timer_label(Some(&timer(ScheduleTrigger::EndOfTrack)), now),
            "Stops at the end of this track"
        );
        assert_eq!(
            sleep_timer_label(
                Some(&timer(ScheduleTrigger::At {
                    at: millis(local((2026, 6, 10), (22, 45)))
                })),
                now
            ),
            "Stops at 22:45"
        );
    }
}
