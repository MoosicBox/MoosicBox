//! Where the spectrum comes from.
//!
//! It's measured on the audio pipeline playing the current session: in this
//! process when it plays on this device, or over the server's live pipeline
//! websocket when the server plays it.

use std::time::Duration;

use futures_util::StreamExt as _;
use moosicbox_audio_pipeline::{Monitor, MonitorOptions, PipelineHandle};
use moosicbox_audio_pipeline_models::{LivePipeline, MonitorMessage, PipelineId};
use moosicbox_session_models::ApiPlaybackTarget;
use switchy::unsync::{futures::FutureExt as _, util::CancellationToken};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest as _};

use crate::STATE;

/// Spectrum bands measured per frame; the bars merge or spread them.
pub const BANDS: usize = super::bars::MAX_BARS;
/// Audio time per measured frame.
pub const INTERVAL: Duration = Duration::from_millis(50);

/// Where the current session's audio can be measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin<L> {
    /// On this device, by the pipeline `L`.
    Here(L),
    /// On the server, by the pipeline playing the session.
    Server {
        /// The session the server plays.
        session_id: u64,
    },
    /// Nowhere: nothing is playing, or what plays it decodes the audio itself
    /// (like a `UPnP` renderer).
    Nowhere,
}

/// Where session `session_id`'s audio can be measured, given whether this
/// device plays it (`here`: `Some`, with the pipeline playing it, if any).
#[must_use]
pub fn origin<L>(session_id: Option<u64>, here: Option<Option<L>>) -> Origin<L> {
    match (session_id, here) {
        (None, _) | (Some(_), Some(None)) => Origin::Nowhere,
        (Some(_), Some(Some(pipeline))) => Origin::Here(pipeline),
        (Some(session_id), None) => Origin::Server { session_id },
    }
}

/// The newest of `pipelines` playing session `session_id` (an old one can
/// linger a moment after a new one replaces it).
#[must_use]
pub fn server_pipeline(session_id: u64, pipelines: &[LivePipeline]) -> Option<PipelineId> {
    let label = moosicbox_player::local::session_pipeline_label(session_id);
    pipelines
        .iter()
        .rev()
        .find(|x| x.label == label && !x.snapshot.state.is_terminal())
        .map(|x| x.id)
}

/// Where the current session's audio can be measured: this device's
/// pipeline playing it, when one of this device's players plays it, else the
/// server's.
pub async fn current() -> Origin<PipelineHandle> {
    let Some(session) = STATE.get_current_session().await else {
        return Origin::Nowhere;
    };
    let chosen = STATE.current_playback_target.read().await.clone();
    let target = session.playback_target.clone().or(chosen);
    let here = if let Some(target) = target {
        let target: ApiPlaybackTarget = target.into();
        STATE
            .active_players
            .read()
            .await
            .iter()
            .find(|x| x.session_id == session.session_id && x.playback_target == target)
            .map(|x| x.player.player.pipeline())
    } else {
        None
    };
    origin(Some(session.session_id), here)
}

/// The URL of the server's monitor stream for `pipeline`, measuring
/// [`BANDS`] bands every [`INTERVAL`], authenticated like the app's other
/// requests to the server.
#[must_use]
pub fn monitor_url(
    api_url: &str,
    pipeline: PipelineId,
    profile: &str,
    client_id: Option<&str>,
    signature: Option<&str>,
) -> String {
    let scheme = api_url
        .strip_prefix("https")
        .map(|rest| format!("wss{rest}"))
        .or_else(|| api_url.strip_prefix("http").map(|rest| format!("ws{rest}")))
        .unwrap_or_else(|| api_url.to_string());
    let mut url = format!(
        "{}/audio-pipeline/sessions/{pipeline}/ws?intervalMs={}&bands={BANDS}&snapshotMs=60000&moosicboxProfile={}",
        scheme.trim_end_matches('/'),
        INTERVAL.as_millis(),
        encode(profile),
    );
    if let Some(client_id) = client_id.filter(|x| !x.is_empty()) {
        url.push_str("&clientId=");
        url.push_str(&encode(client_id));
        if let Some(signature) = signature.filter(|x| !x.is_empty()) {
            url.push_str("&signature=");
            url.push_str(&encode(signature));
        }
    }
    url
}

fn encode(value: &str) -> String {
    moosicbox_app_native_ui::albums::encode_query_value(value)
}

/// Sends the spectrum of each frame `handle`'s pipeline plays to `frames`,
/// until the pipeline is gone, `frames` is dropped, or `token` is cancelled.
pub async fn monitor_here(
    handle: PipelineHandle,
    frames: flume::Sender<Vec<f32>>,
    token: CancellationToken,
) {
    let mut monitor = Monitor::new(
        &handle,
        MonitorOptions {
            interval: INTERVAL,
            bands: BANDS,
            at: None,
        },
    );
    // A monitor never keeps the pipeline alive
    drop(handle);

    loop {
        let message = switchy::unsync::select! {
            message = monitor.next().fuse() => message,
            () = token.cancelled().fuse() => break,
        };
        if !forward(message, &frames) {
            break;
        }
    }
}

/// Why the server's monitor stream ended.
#[derive(Debug, thiserror::Error)]
pub enum ServerMonitorError {
    /// The server isn't connected.
    #[error("not connected to a server")]
    NotConnected,
    /// The server has no pipeline playing the session.
    #[error("the server isn't playing the session")]
    NotPlaying,
    /// Asking the server failed.
    #[error(transparent)]
    AppState(#[from] moosicbox_app_state::AppStateError),
    /// The server's answer wasn't understood.
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    /// The websocket failed.
    #[error(transparent)]
    Websocket(#[from] tungstenite::Error),
}

/// Sends the spectrum of each frame the server's pipeline playing
/// `session_id` plays to `frames`, until that pipeline is gone, the stream
/// drops, `frames` is dropped, or `token` is cancelled.
///
/// # Errors
///
/// * If the server isn't connected or doesn't play the session
/// * If the server can't be asked, or the websocket fails
pub async fn monitor_server(
    session_id: u64,
    frames: flume::Sender<Vec<f32>>,
    token: CancellationToken,
) -> Result<(), ServerMonitorError> {
    let pipelines = STATE
        .api_proxy_get("audio-pipeline/sessions".to_string(), None)
        .await?;
    let pipelines: Vec<LivePipeline> = serde_json::from_value(pipelines)?;
    let pipeline = server_pipeline(session_id, &pipelines).ok_or(ServerMonitorError::NotPlaying)?;

    let api_url = STATE
        .api_url
        .read()
        .await
        .clone()
        .ok_or(ServerMonitorError::NotConnected)?;
    let url = monitor_url(
        &api_url,
        pipeline,
        &crate::profile().await,
        STATE.client_id.read().await.as_deref(),
        STATE.signature_token.read().await.as_deref(),
    );
    let mut request = url.into_client_request()?;
    if let Some(token) = STATE.api_token.read().await.as_ref()
        && let Ok(value) = format!("bearer {token}").parse()
    {
        request.headers_mut().insert("Authorization", value);
    }

    log::debug!("spectrum: monitoring the server's pipeline {pipeline}");
    let extra_roots = switchy::http::reqwest::extra_ca_certificates();
    let mut stream = switchy::unsync::select! {
        connected = moosicbox_app_ws::open(request, extra_roots).fuse() => connected?,
        () = token.cancelled().fuse() => return Ok(()),
    };

    loop {
        let message = switchy::unsync::select! {
            message = stream.next().fuse() => message,
            () = token.cancelled().fuse() => break,
        };
        let message = match message {
            Some(Ok(tungstenite::Message::Text(text))) => {
                match serde_json::from_str::<MonitorMessage>(&text) {
                    Ok(message) => Some(message),
                    Err(e) => {
                        log::debug!("spectrum: unexpected monitor message: {e}");
                        continue;
                    }
                }
            }
            Some(Ok(tungstenite::Message::Close(_))) | None => None,
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(e.into()),
        };
        if !forward(message, &frames) {
            break;
        }
    }
    let _ = stream.close(None).await;
    Ok(())
}

/// Passes on a monitor `message`'s spectrum, returning whether to go on. A
/// spectrum the visualizer has no room for yet is dropped: it's behind, and
/// waiting would only make it later.
fn forward(message: Option<MonitorMessage>, frames: &flume::Sender<Vec<f32>>) -> bool {
    match message {
        Some(MonitorMessage::Monitor(frame)) => !matches!(
            frames.try_send(frame.spectrum),
            Err(flume::TrySendError::Disconnected(_))
        ),
        Some(MonitorMessage::Event(_) | MonitorMessage::Snapshot(_)) => true,
        Some(MonitorMessage::Closed) | None => false,
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, num::NonZeroU32};

    use moosicbox_audio_pipeline_models::{
        Epoch, MediaPos, MonitorFrame, PipelineSnapshot, PipelineState,
    };

    use super::*;

    fn pipeline(id: u64, label: &str, state: PipelineState) -> LivePipeline {
        LivePipeline {
            id: PipelineId(id),
            label: label.to_string(),
            started_at_millis: 0,
            snapshot: PipelineSnapshot {
                state,
                epoch: Epoch::default(),
                nodes: BTreeMap::new(),
                queues: BTreeMap::new(),
                clock: None,
            },
        }
    }

    #[test]
    fn nothing_playing_is_measured_nowhere() {
        assert_eq!(origin::<u8>(None, None), Origin::Nowhere);
        assert_eq!(origin(None, Some(Some(1))), Origin::Nowhere);
    }

    #[test]
    fn playing_on_this_device_is_measured_here() {
        assert_eq!(origin(Some(3), Some(Some(7))), Origin::Here(7));
    }

    #[test]
    fn a_player_here_without_a_pipeline_is_measured_nowhere() {
        // Like a UPnP renderer, which decodes the audio itself
        assert_eq!(origin::<u8>(Some(3), Some(None)), Origin::Nowhere);
    }

    #[test]
    fn playing_elsewhere_is_measured_on_the_server() {
        assert_eq!(
            origin::<u8>(Some(3), None),
            Origin::Server { session_id: 3 }
        );
    }

    #[test]
    fn the_server_pipeline_is_the_newest_live_one_playing_the_session() {
        let label = |id| moosicbox_player::local::session_pipeline_label(id);
        let pipelines = [
            pipeline(1, &label(3), PipelineState::Running),
            pipeline(2, "playback: player 99", PipelineState::Running),
            pipeline(4, &label(3), PipelineState::Paused),
            pipeline(5, &label(3), PipelineState::Failed),
            pipeline(6, &label(8), PipelineState::Running),
        ];
        assert_eq!(server_pipeline(3, &pipelines), Some(PipelineId(4)));
        assert_eq!(server_pipeline(8, &pipelines), Some(PipelineId(6)));
        assert_eq!(server_pipeline(9, &pipelines), None);
    }

    #[test]
    fn the_monitor_url_authenticates_like_other_requests() {
        assert_eq!(
            monitor_url(
                "https://host:8443/",
                PipelineId(4),
                "my profile",
                Some("client"),
                Some("sig")
            ),
            format!(
                "wss://host:8443/audio-pipeline/sessions/4/ws?intervalMs=50&bands={BANDS}\
                 &snapshotMs=60000&moosicboxProfile=my%20profile&clientId=client&signature=sig"
            )
        );
        assert_eq!(
            monitor_url(
                "http://localhost:8001",
                PipelineId(1),
                "master",
                None,
                Some("sig")
            ),
            format!(
                "ws://localhost:8001/audio-pipeline/sessions/1/ws?intervalMs=50&bands={BANDS}\
                 &snapshotMs=60000&moosicboxProfile=master"
            )
        );
    }

    #[test]
    fn frames_pass_on_their_spectrum_until_the_pipeline_closes() {
        let (tx, rx) = flume::unbounded();
        let frame = MonitorMessage::Monitor(MonitorFrame {
            track: None,
            pts: MediaPos::zero(NonZeroU32::MIN),
            levels: vec![],
            spectrum: vec![0.5, 0.25],
        });
        assert!(forward(Some(frame.clone()), &tx));
        assert_eq!(rx.try_recv().unwrap(), vec![0.5, 0.25]);

        // A visualizer that's behind misses frames, and the monitor goes on
        let (full, behind) = flume::bounded(1);
        assert!(forward(Some(frame.clone()), &full));
        assert!(forward(Some(frame.clone()), &full));
        assert_eq!(behind.len(), 1);
        drop(behind);
        assert!(!forward(Some(frame), &full), "until the visualizer is gone");

        assert!(!forward(Some(MonitorMessage::Closed), &tx));
        assert!(!forward(None, &tx));
    }
}
