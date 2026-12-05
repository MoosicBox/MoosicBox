//! The sleep timer and scheduled starts.
//!
//! The server keeps and runs a session's schedules (`/session/schedules`),
//! so they work whichever player the session is on, and tells every client
//! when they change. These routes set and cancel them. Times of day are
//! sent with this device's time zone, which the server reads them in.

use std::collections::BTreeMap;

use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_native_ui::schedules as ui;
use moosicbox_session_models::{
    CreateSessionSchedule, ScheduleAction, ScheduleWhen, SessionSchedule,
};
use switchy::http::models::Method;

use crate::{
    STATE,
    routes::{CLIENT, RouteError, server_host, server_json, server_ok},
};

/// Handles the current session's sleep timer.
///
/// * `GET` shows its choices.
/// * `POST` sets it to stop the session in `minutes`, or at the end of the
///   current track with `endOfTrack=true`.
/// * `DELETE` turns it off.
///
/// Each answers with the choices.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if neither `minutes` nor `endOfTrack`
///   is given when setting it
/// * [`RouteError::ParseInt`] if `minutes` isn't a number
/// * [`RouteError::RouteFailed`] if there's no current session, or the server
///   refuses, such as when there's no current track to wait for
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn sleep_timer_route(req: RouteRequest) -> Result<Content, RouteError> {
    let host = server_host().await?;
    let session_id = *STATE.current_session_id.read().await;

    match (&req.method, session_id) {
        (Method::Get, _) => {}
        (Method::Post | Method::Delete, None) => {
            return Err(RouteError::RouteFailed(
                "There's no playback session to set a sleep timer for".into(),
            ));
        }
        (Method::Post, Some(session_id)) => {
            let when = if req.query.get("endOfTrack").is_some_and(|x| x == "true") {
                ScheduleWhen::EndOfTrack
            } else {
                let minutes = req
                    .query
                    .get("minutes")
                    .ok_or(RouteError::MissingQueryParam("minutes"))?
                    .parse::<u32>()?;
                ScheduleWhen::InMinutes { minutes }
            };
            set(&host, &new_schedule(session_id, ScheduleAction::Stop, when)).await?;
        }
        (Method::Delete, Some(session_id)) => {
            cancel(&host, session_id, ScheduleAction::Stop).await?;
        }
        _ => return Err(RouteError::UnsupportedMethod),
    }

    let timer = match session_id {
        Some(session_id) => fetch(&host, session_id)
            .await?
            .into_iter()
            .find(|x| x.action == ScheduleAction::Stop),
        None => None,
    };

    Ok(Content::builder()
        .with_fragments(ui::sleep_timer(timer.as_ref()))
        .build())
}

/// Handles a session's scheduled start.
///
/// * `POST` schedules session `id` to start the next time the clock reads
///   the form's `time`, a time of day like `07:30`. With days of the week
///   ticked, it repeats on each of them. `fade_in` (seconds) and
///   `stop_after` (minutes) make it fade in and stop again after a while;
///   0 or missing turns them off.
/// * `DELETE` cancels it.
///
/// The server tells every client about the change, which updates the
/// sessions panel.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `id` is missing
/// * [`RouteError::ParseInt`] if `id`, `fade_in` or `stop_after` isn't a
///   number
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::RouteFailed`] if `time` isn't a time of day, if it should
///   repeat and this device's time zone is unknown, or the server refuses
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn scheduled_start_route(req: RouteRequest) -> Result<(), RouteError> {
    let session_id = req
        .query
        .get("id")
        .ok_or(RouteError::MissingQueryParam("id"))?
        .parse::<u64>()?;
    let host = server_host().await?;

    match req.method {
        Method::Post => {
            let form: BTreeMap<String, String> = req.parse_form()?;
            let request = start_request(session_id, &form)?;
            set(&host, &request).await?;
        }
        Method::Delete => cancel(&host, session_id, ScheduleAction::Start).await?,
        _ => return Err(RouteError::UnsupportedMethod),
    }

    Ok(())
}

/// The scheduled start that the sessions panel's form asks for.
///
/// The time of day goes to the server with this device's time zone. If the
/// zone is unknown, a start that runs once is sent as the moment this
/// device's clock next reads the time, while one that repeats can't be made.
fn start_request(
    session_id: u64,
    form: &BTreeMap<String, String>,
) -> Result<CreateSessionSchedule, RouteError> {
    let input = form
        .get(ui::START_TIME_FIELD)
        .map(String::as_str)
        .unwrap_or_default();
    let (hour, minute) = ui::parse_time_of_day(input).ok_or_else(|| {
        RouteError::RouteFailed(
            format!("\"{input}\" isn't a time of day. Enter one like 07:30.").into(),
        )
    })?;
    let days = ui::chosen_days(form);
    let number = |field| -> Result<Option<u32>, RouteError> {
        Ok(match form.get(field).map(|x| x.trim()) {
            None | Some("") => None,
            Some(value) => Some(value.parse::<u32>()?).filter(|x| *x > 0),
        })
    };

    let time_zone = ui::local_time_zone();
    let when = match &time_zone {
        Some(_) => ScheduleWhen::TimeOfDay { hour, minute, days },
        None if days.is_empty() => ScheduleWhen::At {
            at: ui::next_start_time(input).ok_or_else(|| {
                RouteError::RouteFailed(format!("\"{input}\" isn't a time of day.").into())
            })?,
        },
        None => {
            return Err(RouteError::RouteFailed(
                "This device's time zone is unknown, so the start can't repeat".into(),
            ));
        }
    };

    Ok(CreateSessionSchedule {
        time_zone,
        fade_in_seconds: number(ui::START_FADE_IN_FIELD)?,
        stop_after_minutes: number(ui::START_STOP_AFTER_FIELD)?,
        ..new_schedule(session_id, ScheduleAction::Start, when)
    })
}

/// A request for a plain schedule: no time zone, fade-in or stop.
const fn new_schedule(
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

/// Sets a session's schedule on the server.
async fn set(host: &str, request: &CreateSessionSchedule) -> Result<SessionSchedule, RouteError> {
    server_json(
        CLIENT
            .post(&format!("{host}/session/schedules"))
            .json(request),
    )
    .await
}

/// Cancels a session's schedule on the server.
async fn cancel(host: &str, session_id: u64, action: ScheduleAction) -> Result<(), RouteError> {
    server_ok(
        CLIENT
            .delete(&format!("{host}/session/schedules"))
            .query_param("sessionId", &session_id.to_string())
            .query_param("action", action.as_ref()),
    )
    .await?;
    Ok(())
}

/// Fetches a session's schedules from the server.
async fn fetch(host: &str, session_id: u64) -> Result<Vec<SessionSchedule>, RouteError> {
    server_json(
        CLIENT
            .get(&format!("{host}/session/schedules"))
            .query_param("sessionId", &session_id.to_string()),
    )
    .await
}
