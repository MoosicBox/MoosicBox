//! The sleep timer and scheduled starts.
//!
//! The server keeps and runs a session's schedules (`/session/schedules`),
//! so they work whichever player the session is on, and tells every client
//! when they change. These routes set and cancel them.

use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_native_ui::schedules as ui;
use moosicbox_session_models::{
    CreateSessionSchedule, ScheduleAction, ScheduleWhen, SessionSchedule,
};
use serde::Deserialize;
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
            set(&host, session_id, ScheduleAction::Stop, when).await?;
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

/// Form body for scheduling a session's start.
#[derive(Deserialize)]
struct StartRequest {
    /// A local time of day, like `07:30`.
    time: String,
}

/// Handles a session's scheduled start.
///
/// * `POST` schedules session `id` to start the next time the clock reads
///   the form's `time`.
/// * `DELETE` cancels it.
///
/// The server tells every client about the change, which updates the
/// sessions panel.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `id` is missing
/// * [`RouteError::ParseInt`] if `id` isn't a number
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::RouteFailed`] if `time` isn't a time of day, or the server
///   refuses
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
            let StartRequest { time } = req.parse_form()?;
            let at = ui::next_start_time(&time).ok_or_else(|| {
                RouteError::RouteFailed(
                    format!("\"{time}\" isn't a time of day. Enter one like 07:30.").into(),
                )
            })?;
            set(
                &host,
                session_id,
                ScheduleAction::Start,
                ScheduleWhen::At { at },
            )
            .await?;
        }
        Method::Delete => cancel(&host, session_id, ScheduleAction::Start).await?,
        _ => return Err(RouteError::UnsupportedMethod),
    }

    Ok(())
}

/// Sets a session's schedule on the server.
async fn set(
    host: &str,
    session_id: u64,
    action: ScheduleAction,
    when: ScheduleWhen,
) -> Result<SessionSchedule, RouteError> {
    server_json(
        CLIENT
            .post(&format!("{host}/session/schedules"))
            .json(&CreateSessionSchedule {
                session_id,
                action,
                when,
                time_zone: None,
                fade_in_seconds: None,
                stop_after_minutes: None,
            }),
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
