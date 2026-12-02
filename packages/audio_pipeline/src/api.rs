//! HTTP endpoints for live pipelines (spec/audio-pipeline Phase 10):
//!
//! * `GET {scope}/sessions`: every live pipeline with its snapshot
//! * `GET {scope}/sessions/{id}`: one pipeline with its snapshot and description
//! * `GET {scope}/sessions/{id}/ws`: a websocket streaming [`MonitorMessage`]s as JSON:
//!   events as they happen, levels and spectrum per `interval_ms` of audio (default 50,
//!   at least 10), `bands` spectrum bands (default 32, at most 128), and a snapshot every
//!   `snapshot_ms` (default 500, at least 100). Lossy: a slow client loses frames, never
//!   slows the pipeline.

#![allow(clippy::future_not_send)]

use std::{future::Future as _, pin::Pin, task::Poll, time::Duration};

use actix_web::{
    HttpRequest, HttpResponse, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::ErrorNotFound,
    get,
    web::{self, Json},
};
use futures_core::Stream as _;
use moosicbox_audio_pipeline_models::{
    LivePipeline, LivePipelineDetail, MonitorMessage, PipelineId,
};
use serde::Deserialize;

use crate::{Monitor, MonitorOptions, PipelineRegistry};

/// Binds the live pipeline endpoints to `scope`.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(sessions_endpoint)
        .service(session_endpoint)
        .service(session_ws_endpoint)
}

/// Every live pipeline with its snapshot, oldest first.
///
/// # Errors
///
/// * Never (the signature is actix's)
#[get("/sessions")]
pub async fn sessions_endpoint() -> Result<Json<Vec<LivePipeline>>> {
    Ok(Json(PipelineRegistry::global().list()))
}

/// One live pipeline with its snapshot and description.
///
/// # Errors
///
/// * If no live pipeline has the id
#[get("/sessions/{id}")]
pub async fn session_endpoint(id: web::Path<u64>) -> Result<Json<LivePipelineDetail>> {
    PipelineRegistry::global()
        .detail(PipelineId(id.into_inner()))
        .map(Json)
        .ok_or_else(|| ErrorNotFound("no live pipeline with that id"))
}

/// The monitor stream's settings.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorQuery {
    /// Audio time per levels and spectrum frame, in milliseconds.
    pub interval_ms: Option<u64>,
    /// Spectrum bands per frame (0 for levels only).
    pub bands: Option<usize>,
    /// Time between snapshots, in milliseconds.
    pub snapshot_ms: Option<u64>,
}

/// Streams the pipeline's events, levels, spectrum, and snapshots over a websocket.
///
/// # Errors
///
/// * If no live pipeline has the id
/// * If the request is not a websocket upgrade
#[get("/sessions/{id}/ws")]
pub async fn session_ws_endpoint(
    req: HttpRequest,
    body: web::Payload,
    id: web::Path<u64>,
    query: web::Query<MonitorQuery>,
) -> Result<HttpResponse> {
    let handle = PipelineRegistry::global()
        .handle(PipelineId(id.into_inner()))
        .ok_or_else(|| ErrorNotFound("no live pipeline with that id"))?;
    let options = MonitorOptions {
        interval: Duration::from_millis(query.interval_ms.unwrap_or(50).max(10)),
        bands: query.bands.unwrap_or(32).min(128),
        at: None,
    };
    let snapshot_every = Duration::from_millis(query.snapshot_ms.unwrap_or(500).max(100));
    let mut monitor = Monitor::new(&handle, options);
    // Only a weak hold from here: a monitor never keeps a pipeline alive.
    let weak = handle.downgrade();
    drop(handle);
    let (response, mut session, mut incoming) = actix_ws::handle(&req, body)?;

    actix_web::rt::spawn(async move {
        let mut tick = Box::pin(switchy_async::time::sleep(snapshot_every));
        loop {
            let step = std::future::poll_fn(|cx| {
                if let Poll::Ready(message) = Pin::new(&mut incoming).poll_next(cx) {
                    return Poll::Ready(Step::Incoming(message));
                }
                if let Poll::Ready(message) = monitor.poll_next(cx) {
                    return Poll::Ready(Step::Outgoing(message));
                }
                if tick.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Step::Tick);
                }
                Poll::Pending
            })
            .await;
            let outgoing = match step {
                Step::Incoming(Some(Ok(actix_ws::Message::Ping(payload)))) => {
                    if session.pong(&payload).await.is_err() {
                        break;
                    }
                    continue;
                }
                Step::Incoming(None | Some(Ok(actix_ws::Message::Close(_)) | Err(_)))
                | Step::Outgoing(None) => break,
                Step::Incoming(Some(Ok(_))) => continue,
                Step::Outgoing(Some(message)) => message,
                Step::Tick => {
                    tick = Box::pin(switchy_async::time::sleep(snapshot_every));
                    crate::PipelineHandle::upgrade(&weak).map_or(MonitorMessage::Closed, |handle| {
                        MonitorMessage::Snapshot(handle.snapshot())
                    })
                }
            };
            let closed = matches!(outgoing, MonitorMessage::Closed);
            let Ok(text) = serde_json::to_string(&outgoing) else {
                continue;
            };
            if session.text(text).await.is_err() || closed {
                break;
            }
        }
        let _ = session.close(None).await;
    });

    Ok(response)
}

enum Step {
    Incoming(Option<std::result::Result<actix_ws::Message, actix_ws::ProtocolError>>),
    Outgoing(Option<MonitorMessage>),
    Tick,
}
