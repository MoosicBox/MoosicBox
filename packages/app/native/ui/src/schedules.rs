//! Scheduled playback UI: the sleep timer and scheduled starts.
//!
//! The sleep timer stops the current session. A session's scheduled start
//! can repeat, fade in and stop again after a while, like an alarm. Each
//! session shows the latest runs of both.
//!
//! The server keeps and runs the schedules, so they work whichever player a
//! session is on. Times are shown and entered in this device's local time.

#![allow(clippy::module_name_repetitions)]

use std::collections::BTreeMap;

use hyperchad::template::{Containers, container};
use moosicbox_date_utils::chrono::{
    DateTime, Days, Local, NaiveTime, TimeDelta, TimeZone as _, Timelike as _,
};
use moosicbox_session_models::{
    ApiSession, ScheduleAction, ScheduleDay, ScheduleRepeat, ScheduleRun, ScheduleRunResult,
    ScheduleTrigger, SessionSchedule,
};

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

/// The scheduled start form's field for its time of day.
pub const START_TIME_FIELD: &str = "time";
/// The scheduled start form's field for its fade-in, in seconds.
pub const START_FADE_IN_FIELD: &str = "fade_in";
/// The scheduled start form's field for how long to play, in minutes.
pub const START_STOP_AFTER_FIELD: &str = "stop_after";

/// The fade-in lengths offered for a scheduled start, in seconds.
const FADE_IN_SECONDS: &[u32] = &[30, 60, 5 * 60, 15 * 60];
/// How long a scheduled start can play before stopping, in minutes.
const STOP_AFTER_MINUTES: &[u32] = &[15, 30, 60, 120];
/// How many of a session's latest schedule runs its card shows.
const SHOWN_RUNS: usize = 3;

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
/// its sleep timer stops it, its scheduled start or a form to schedule one,
/// and how their latest runs went.
#[must_use]
pub fn session_schedules(session: &ApiSession) -> Containers {
    let now = Local::now();
    let start_url = format!("{SCHEDULED_START_URL}?id={}", session.session_id);
    let timer = session.schedule(ScheduleAction::Stop);

    container! {
        div gap=5 {
            @if timer.is_some() {
                div { (sleep_timer_label(timer, now)) }
            }
            @if let Some(start) = session.schedule(ScheduleAction::Start) {
                (scheduled_start(&start_url, start, now))
            } @else {
                (scheduled_start_form(&start_url))
            }
            @for run in session.schedule_runs.iter().take(SHOWN_RUNS) {
                div color=#888 { (run_label(run, now)) }
            }
        }
    }
}

/// A session's scheduled start: when it starts, how it repeats and what it
/// does, and a button to cancel it.
fn scheduled_start(start_url: &str, start: &SessionSchedule, now: DateTime<Local>) -> Containers {
    let details = start_details(start, local_time_zone().as_deref());

    container! {
        div gap=5 {
            div direction=row gap=10 align-items=center {
                @if let Some(at) = start.at() {
                    (format!("Starts at {}", time_label(at, now)))
                }
                button hx-delete=(start_url) color=#8af { "Cancel" }
            }
            @if let Some(details) = details {
                div color=#aaa { (details) }
            }
        }
    }
}

/// The form that schedules a session's start: a time of day, the days to
/// repeat on, if any, and whether to fade in and stop after a while.
fn scheduled_start_form(start_url: &str) -> Containers {
    container! {
        form hx-post=(start_url) gap=5 {
            div direction=row gap=10 align-items=center {
                "Start at"
                input
                    type=text
                    name=(START_TIME_FIELD)
                    placeholder="07:30"
                    width=80;
                button
                    type=submit
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    "Schedule"
                }
            }
            div direction=row gap=10 align-items=center {
                "Repeat on"
                @for day in ScheduleDay::ALL {
                    (day_checkbox(day))
                }
            }
            div direction=row gap=10 align-items=center {
                (choice_select(
                    START_FADE_IN_FIELD,
                    "No fade-in",
                    &FADE_IN_SECONDS
                        .iter()
                        .map(|x| (*x, format!("Fade in over {}", seconds_label(*x))))
                        .collect::<Vec<_>>(),
                ))
                (choice_select(
                    START_STOP_AFTER_FIELD,
                    "Keep playing",
                    &STOP_AFTER_MINUTES
                        .iter()
                        .map(|x| (*x, format!("Stop after {}", duration_label(*x))))
                        .collect::<Vec<_>>(),
                ))
            }
        }
    }
}

/// A checkbox that repeats a scheduled start on `day`.
fn day_checkbox(day: ScheduleDay) -> Containers {
    container! {
        div direction=row gap=3 align-items=center {
            input type=checkbox name=(day_field(day));
            (day.short_name())
        }
    }
}

/// A dropdown of numbered choices, the first being `none`, which is 0.
fn choice_select(name: &str, none: &str, choices: &[(u32, String)]) -> Containers {
    container! {
        select name=(name) selected="0" {
            option value="0" { (none) }
            @for (value, label) in choices {
                option value=(value) { (label) }
            }
        }
    }
}

/// The scheduled start form's field for repeating on `day`.
#[must_use]
pub fn day_field(day: ScheduleDay) -> String {
    day.as_ref().to_lowercase()
}

/// The days a submitted scheduled start form repeats on, Monday first.
#[must_use]
pub fn chosen_days(form: &BTreeMap<String, String>) -> Vec<ScheduleDay> {
    ScheduleDay::ALL
        .into_iter()
        .filter(|day| form.get(&day_field(*day)).is_some_and(|x| x != "off"))
        .collect()
}

/// Describes how a scheduled start repeats and what it does, if it does
/// more than start once. A repeat's time of day is read in the start's time
/// zone, which is named when it isn't `local_zone`, this device's.
fn start_details(start: &SessionSchedule, local_zone: Option<&str>) -> Option<String> {
    let other_zone = start
        .time_zone
        .as_deref()
        .filter(|zone| local_zone.is_some_and(|local| local != *zone));
    let parts = [
        start
            .repeat
            .as_ref()
            .map(|repeat| repeat_label(repeat, other_zone)),
        start
            .fade_in_seconds
            .map(|x| format!("fades in over {}", seconds_label(x))),
        start
            .stop_after_minutes
            .map(|x| format!("stops after {}", duration_label(x))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    let sentence = list_label(&parts)?;
    let mut chars = sentence.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
}

/// Describes when a schedule repeats, like "repeats on weekdays at 07:30",
/// naming its time zone if given, like "at 07:30 Europe/London time".
fn repeat_label(repeat: &ScheduleRepeat, zone: Option<&str>) -> String {
    let time = format!(
        "{:02}:{:02}{}",
        repeat.hour,
        repeat.minute,
        zone.map(|zone| format!(" {zone} time")).unwrap_or_default()
    );
    if repeat.is_daily() {
        format!("repeats every day at {time}")
    } else if repeat.days == ScheduleDay::WEEKDAYS {
        format!("repeats on weekdays at {time}")
    } else if repeat.days == ScheduleDay::WEEKEND {
        format!("repeats at weekends at {time}")
    } else {
        let days = repeat
            .days
            .iter()
            .map(|x| x.short_name().to_string())
            .collect::<Vec<_>>();
        format!(
            "repeats on {} at {time}",
            list_label(&days).unwrap_or_default()
        )
    }
}

/// This device's IANA time zone, like `Europe/London`, if it can tell.
#[must_use]
pub fn local_time_zone() -> Option<String> {
    iana_time_zone::get_timezone()
        .inspect_err(|e| log::warn!("Can't tell this device's time zone: {e}"))
        .ok()
}

/// Joins phrases into a list, like "a, b and c".
fn list_label(parts: &[String]) -> Option<String> {
    match parts {
        [] => None,
        [one] => Some(one.clone()),
        [rest @ .., last] => Some(format!("{} and {last}", rest.join(", "))),
    }
}

/// Describes a run of a session's schedule.
fn run_label(run: &ScheduleRun, now: DateTime<Local>) -> String {
    let start = run.action == ScheduleAction::Start;
    match run.result {
        ScheduleRunResult::Ran => format!(
            "{} at {}",
            if start { "Started" } else { "Stopped" },
            time_label(run.ran_at, now)
        ),
        ScheduleRunResult::Missed => format!(
            "Missed the start at {}: the server was off",
            time_label(run.due_at, now)
        ),
        ScheduleRunResult::Failed => format!(
            "Couldn't {} at {}{}",
            if start { "start" } else { "stop" },
            time_label(run.ran_at, now),
            run.error
                .as_deref()
                .map(|x| format!(": {x}"))
                .unwrap_or_default()
        ),
    }
}

/// Names a fade-in length.
fn seconds_label(seconds: u32) -> String {
    match seconds {
        0..60 => format!("{seconds} seconds"),
        seconds => duration_label(seconds / 60),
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

/// Names a length of time in minutes.
fn duration_label(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, 1) => "1 minute".to_string(),
        (0, minutes) => format!("{minutes} minutes"),
        (1, 0) => "1 hour".to_string(),
        (hours, 0) => format!("{hours} hours"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

/// Shows a time, in milliseconds since the Unix epoch, as a local time of
/// day, naming the day unless it's today: "tomorrow", "yesterday" or the
/// date.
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
    } else if today.checked_sub_days(Days::new(1)) == Some(at.date_naive()) {
        format!("{time} yesterday")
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

/// Reads a time of day like `07:30`, `7:30` or `7:30 pm` as its hour and
/// minute.
#[must_use]
pub fn parse_time_of_day(input: &str) -> Option<(u8, u8)> {
    let time = parse_naive_time(input)?;
    Some((
        u8::try_from(time.hour()).ok()?,
        u8::try_from(time.minute()).ok()?,
    ))
}

/// Reads a time of day like `07:30`, `7:30` or `7:30 pm`.
fn parse_naive_time(input: &str) -> Option<NaiveTime> {
    let input = input.trim().to_uppercase();
    ["%H:%M", "%I:%M %p", "%I:%M%p"]
        .iter()
        .find_map(|format| NaiveTime::parse_from_str(&input, format).ok())
}

/// The first moment after `now` that the local clock reads `input`.
fn next_time_of_day(input: &str, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let time = parse_naive_time(input)?;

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

    fn start(
        repeat: Option<ScheduleRepeat>,
        fade: Option<u32>,
        stop: Option<u32>,
    ) -> SessionSchedule {
        SessionSchedule {
            id: 1,
            session_id: 1,
            action: ScheduleAction::Start,
            trigger: ScheduleTrigger::At { at: 0 },
            repeat,
            time_zone: Some("Europe/London".into()),
            fade_in_seconds: fade,
            stop_after_minutes: stop,
        }
    }

    fn repeat(days: &[ScheduleDay]) -> ScheduleRepeat {
        ScheduleRepeat {
            hour: 7,
            minute: 5,
            days: days.to_vec(),
        }
    }

    #[test]
    fn a_scheduled_start_says_how_it_repeats_and_what_it_does() {
        let details = |schedule: SessionSchedule| start_details(&schedule, Some("Europe/London"));
        assert_eq!(details(start(None, None, None)), None);
        assert_eq!(
            details(start(Some(repeat(&ScheduleDay::ALL)), None, None)).as_deref(),
            Some("Repeats every day at 07:05")
        );
        assert_eq!(
            details(start(Some(repeat(&ScheduleDay::WEEKDAYS)), Some(60), None)).as_deref(),
            Some("Repeats on weekdays at 07:05 and fades in over 1 minute")
        );
        assert_eq!(
            details(start(
                Some(repeat(&[
                    ScheduleDay::Monday,
                    ScheduleDay::Wednesday,
                    ScheduleDay::Friday
                ])),
                Some(30),
                Some(90),
            ))
            .as_deref(),
            Some(
                "Repeats on Mon, Wed and Fri at 07:05, fades in over 30 seconds and stops after 1 h 30 min"
            )
        );
        assert_eq!(
            details(start(None, None, Some(60))).as_deref(),
            Some("Stops after 1 hour")
        );
        assert_eq!(
            details(start(Some(repeat(&ScheduleDay::WEEKEND)), Some(300), None)).as_deref(),
            Some("Repeats at weekends at 07:05 and fades in over 5 minutes")
        );
    }

    #[test]
    fn a_scheduled_start_names_its_time_zone_when_it_isnt_this_devices() {
        let schedule = start(Some(repeat(&ScheduleDay::ALL)), None, None);
        assert_eq!(
            start_details(&schedule, Some("America/New_York")).as_deref(),
            Some("Repeats every day at 07:05 Europe/London time")
        );
        // Without this device's zone to compare with, it isn't named
        assert_eq!(
            start_details(&schedule, None).as_deref(),
            Some("Repeats every day at 07:05")
        );
    }

    #[test]
    fn runs_say_when_and_how_they_went() {
        let now = local((2026, 6, 10), (12, 0));
        let run = |action, result, error: Option<&str>| ScheduleRun {
            id: 1,
            session_id: 1,
            schedule_id: 1,
            action,
            due_at: millis(local((2026, 6, 10), (7, 30))),
            ran_at: millis(local((2026, 6, 10), (7, 31))),
            result,
            error: error.map(str::to_string),
        };
        assert_eq!(
            run_label(
                &run(ScheduleAction::Start, ScheduleRunResult::Ran, None),
                now
            ),
            "Started at 07:31"
        );
        assert_eq!(
            run_label(
                &run(ScheduleAction::Start, ScheduleRunResult::Missed, None),
                now
            ),
            "Missed the start at 07:30: the server was off"
        );
        assert_eq!(
            run_label(
                &run(
                    ScheduleAction::Stop,
                    ScheduleRunResult::Failed,
                    Some("No player")
                ),
                now
            ),
            "Couldn't stop at 07:31: No player"
        );
        assert_eq!(
            time_label(millis(local((2026, 6, 9), (23, 0))), now),
            "23:00 yesterday"
        );
    }

    #[test]
    fn the_start_form_names_the_chosen_days() {
        let form = [
            ("time", "07:30"),
            ("monday", "on"),
            ("friday", "on"),
            ("sunday", "off"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect::<BTreeMap<_, _>>();
        assert_eq!(
            chosen_days(&form),
            [ScheduleDay::Monday, ScheduleDay::Friday]
        );
        assert_eq!(chosen_days(&BTreeMap::new()), []);
        assert_eq!(parse_time_of_day("7:05 pm"), Some((19, 5)));
        assert_eq!(parse_time_of_day("25:00"), None);
    }
}
