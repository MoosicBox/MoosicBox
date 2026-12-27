//! Real-time audio visualization for the native application.
//!
//! This module provides real-time waveform visualization for the currently playing track,
//! rendering animated audio waveforms on an HTML canvas. The visualization updates
//! periodically to show playback progress with a moving cursor.
//!
//! The module manages canvas dimensions, update intervals, and caches visualization data
//! for performance.

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock, RwLock},
    time::{Duration, SystemTime},
};

use futures_util::StreamExt as _;
use hyperchad::renderer::{
    Color,
    canvas::{self, CanvasAction, Pos},
};
use moosicbox_media_models::{MediaRef, Playable as _};
use serde::Deserialize;
use switchy::unsync::{
    futures::FutureExt, sync::RwLock as AsyncRwLock, task::JoinHandle, util::CancellationToken,
};

use crate::{RENDERER, STATE};

/// How long to wait before asking again for a visualization that failed,
/// doubling after each failure up to [`MAX_RETRY_DELAY`]. Visualizations
/// update every frame, so without a wait a failure is asked again ~60 times a
/// second, and the server passes each on to a music service that can turn
/// the flood away.
const RETRY_DELAY: Duration = Duration::from_secs(5);
/// The longest wait before asking again for a visualization that failed.
const MAX_RETRY_DELAY: Duration = Duration::from_mins(5);

/// When a visualization that failed may be asked for again.
#[derive(Debug, Clone, Copy)]
struct Retry {
    failures: u32,
    at: switchy::time::Instant,
}

impl Retry {
    /// The retry after one more failure than `previous`.
    fn after(previous: Option<Self>) -> Self {
        let failures = previous.map_or(1, |x| x.failures.saturating_add(1));
        let delay = RETRY_DELAY
            .saturating_mul(2_u32.saturating_pow(failures - 1))
            .min(MAX_RETRY_DELAY);
        let now = switchy::time::Instant::now();

        Self {
            failures,
            at: now.checked_add(delay).unwrap_or(now),
        }
    }

    /// Whether it's too soon to ask again.
    fn waiting(self) -> bool {
        !self.at.remaining().is_zero()
    }
}

static INTERVAL_PERIOD: LazyLock<RwLock<Option<Duration>>> =
    LazyLock::new(|| RwLock::new(Some(Duration::from_millis(16))));
static DIMENSIONS: LazyLock<RwLock<(f32, f32)>> = LazyLock::new(|| RwLock::new((0.0, 0.0)));

/// Returns the current visualization canvas dimensions.
///
/// # Panics
///
/// * If the `DIMENSIONS` lock is poisoned
#[must_use]
pub fn get_dimensions() -> (f32, f32) {
    *DIMENSIONS.read().unwrap()
}

/// Sets the visualization canvas dimensions and forces the next draw to repaint
/// the full waveform.
///
/// # Panics
///
/// * If the `DIMENSIONS` or `PREV_CURSOR_X` lock is poisoned
pub fn set_dimensions(width: f32, height: f32) {
    *DIMENSIONS.write().unwrap() = (width, height);
    reset_canvas();
}

/// Forces the next visualization update to clear and redraw the entire canvas
/// (for example after navigating to a new page with a fresh canvas surface).
///
/// # Panics
///
/// * If the `PREV_CURSOR_X` lock is poisoned
pub fn reset_canvas() {
    *PREV_CURSOR_X.write().unwrap() = None;
}

/// Sets the visualization update interval period.
///
/// # Panics
///
/// * If the `INTERVAL_PERIOD` lock is poisoned
pub fn set_interval_period(period: Duration) {
    *INTERVAL_PERIOD.write().unwrap() = Some(period);
}

/// Disables the visualization update interval.
///
/// # Panics
///
/// * If the `INTERVAL_PERIOD` lock is poisoned
pub fn disable_interval() {
    *INTERVAL_PERIOD.write().unwrap() = None;
}

/// Represents the currently playing item (a track or a video's audio) for
/// visualization purposes.
///
/// This struct holds the information needed to render and update the audio waveform
/// visualization, including the item's reference, playback position, and timing
/// information for calculating the cursor position.
#[derive(Debug, Clone)]
pub struct CurrentTrack {
    /// Which item is playing: its kind, id and origin.
    #[allow(unused)]
    media: MediaRef,
    /// Effective playback position in seconds at `time`.
    #[allow(unused)]
    seek: f64,
    /// Last `session.seek` observed from session state, used to distinguish
    /// real seek updates from unrelated refreshes.
    #[allow(unused)]
    session_seek: f64,
    /// Total track duration in seconds.
    #[allow(unused)]
    duration: f64,
    /// Whether playback is currently advancing.
    #[allow(unused)]
    playing: bool,
    /// Timestamp when `seek` was captured, used for calculating elapsed time.
    #[allow(unused)]
    time: SystemTime,
}

impl CurrentTrack {
    fn current_seek(&self, now: SystemTime) -> f64 {
        let elapsed = if self.playing {
            now.duration_since(self.time)
                .unwrap_or_default()
                .as_secs_f64()
        } else {
            0.0
        };
        (self.seek + elapsed).clamp(0.0, self.duration.max(0.0))
    }
}

static PREV_CURSOR_X: LazyLock<RwLock<Option<f32>>> = LazyLock::new(|| RwLock::new(None));
static CURRENT_TRACK: LazyLock<RwLock<Option<CurrentTrack>>> = LazyLock::new(|| RwLock::new(None));
static INTERVAL: LazyLock<RwLock<Option<JoinHandle<()>>>> = LazyLock::new(|| RwLock::new(None));
static CANCEL_INTERVAL: LazyLock<RwLock<CancellationToken>> =
    LazyLock::new(|| RwLock::new(CancellationToken::new()));

fn stroke_color(
    color: Color,
    current_color: &mut Option<Color>,
    canvas_actions: &mut Vec<CanvasAction>,
) {
    if *current_color != Some(color) {
        let len = canvas_actions.len();
        // compress stroke color actions
        for i in 1..=len {
            if canvas_actions[len - i].is_draw_action() {
                break;
            }
            if matches!(canvas_actions[len - i], CanvasAction::StrokeColor { .. }) {
                canvas_actions.remove(len - i);
            }
        }
        *current_color = Some(color);
        canvas_actions.push(canvas::CanvasAction::StrokeColor(color));
    }
}

#[allow(clippy::too_many_arguments)]
async fn visualization_updated(
    cursor_width: f32,
    cursor_height: f32,
    bar_width: f32,
    bar_height: f32,
    gap: f32,
    visualization_width: f32,
    visualization_height: f32,
    duration: f32,
    prev_cursor_x: Option<f32>,
    last_update: SystemTime,
    playing: bool,
    progress_percent: f32,
    visualization: &[u8],
) {
    static BUFFER_WIDTH: f32 = 2.0f32;

    log::trace!("visualization_updated");

    let Some(renderer) = RENDERER.get() else {
        return;
    };

    let mut canvas_actions = if prev_cursor_x.is_some() {
        Vec::with_capacity(1)
    } else {
        Vec::with_capacity(visualization.len())
    };
    let mut current_color = None;

    let cursor_half_width = cursor_width / 2.0;
    let delta = if playing && duration > 0.0 {
        let step_1_second = visualization_width / duration;
        switchy::time::now()
            .duration_since(last_update)
            .unwrap_or_default()
            .as_secs_f32()
            * step_1_second
    } else {
        0.0
    };
    let cursor_x = (visualization_width.mul_add(progress_percent, -cursor_half_width) + delta)
        .clamp(0.0, (visualization_width - cursor_width).max(0.0));
    let bar_y_offset = (visualization_height - bar_height) / 2.0;

    let clear_buffer = cursor_half_width + BUFFER_WIDTH;
    let left_cursor = prev_cursor_x.map(|x| if x < cursor_x { x } else { cursor_x });
    let right_cursor = prev_cursor_x.map_or(cursor_x, |x| if x > cursor_x { x } else { cursor_x });
    let clear_buffer_left = left_cursor.map(|x| x - clear_buffer);
    let clear_buffer_right = right_cursor + clear_buffer;

    if let Some(left) = clear_buffer_left {
        canvas_actions.push(canvas::CanvasAction::ClearRect(
            Pos(left, 0.0),
            Pos(clear_buffer_right, visualization_height),
        ));
    } else {
        canvas_actions.push(canvas::CanvasAction::Clear);
    }

    stroke_color(
        Color::from_hex("222"),
        &mut current_color,
        &mut canvas_actions,
    );

    let mut past = true;

    for (i, point) in visualization.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let x = (i as f32) * (bar_width + gap);

        if let Some(left) = clear_buffer_left {
            if x + bar_width + gap < left {
                continue;
            }
            if x > clear_buffer_right {
                break;
            }
        }

        let height = f32::from(*point);
        let height = (height / 255.0) * bar_height;
        let height = if height < 2.0 { 2.0 } else { height };
        let y = (bar_height - height) / 2.0 + bar_y_offset;

        if past && x >= cursor_x {
            past = false;

            stroke_color(Color::WHITE, &mut current_color, &mut canvas_actions);
        }

        canvas_actions.push(canvas::CanvasAction::FillRect(
            Pos(x, y),
            Pos(x + bar_width, y + height),
        ));
    }

    // draw cursor
    {
        let cursor_y_offset = (visualization_height - cursor_height) / 2.0;
        let x = cursor_x;
        let y = cursor_y_offset;
        let height = cursor_height;
        stroke_color(Color::WHITE, &mut current_color, &mut canvas_actions);
        canvas_actions.push(canvas::CanvasAction::FillRect(
            Pos(x, y),
            Pos(x + cursor_width, y + height),
        ));
    }

    PREV_CURSOR_X.write().unwrap().replace(cursor_x);

    let view = canvas::CanvasUpdate {
        target: "visualization".to_string(),
        canvas_actions,
    };
    let response = renderer.render_canvas(view).await;
    if let Err(e) = response {
        log::error!("Failed to render_canvas: {e:?}");
    }
}

const CURSOR_WIDTH: f32 = 2.0;
const BAR_WIDTH: f32 = 1.0;
const GAP: f32 = 2.0;

/// A track's visualization as far as it has loaded.
#[derive(Debug, Clone, Default)]
struct Visualization {
    /// The points loaded so far, from the start of the track.
    points: Arc<[u8]>,
    /// Whether every point is in.
    complete: bool,
    /// Whether a request for it is under way.
    loading: bool,
    /// When the last request failed, when to ask again.
    retry: Option<Retry>,
}

impl Visualization {
    /// Whether to ask the server for this visualization now.
    fn wants_request(&self) -> bool {
        !self.complete && !self.loading && !self.retry.is_some_and(Retry::waiting)
    }
}

/// Visualizations by track and canvas size (see [`visualization_key`]).
static VISUALIZATIONS: LazyLock<AsyncRwLock<BTreeMap<String, Visualization>>> =
    LazyLock::new(|| AsyncRwLock::new(BTreeMap::new()));

/// One line of the server's streamed visualization: every point so far, and whether
/// they're all of them.
#[derive(Debug, Deserialize)]
struct VisualizationUpdate {
    points: Vec<u8>,
    done: bool,
}

/// Why loading a visualization stopped short.
#[derive(Debug)]
enum LoadError {
    /// Nothing arrived, as from a server without the streaming endpoint.
    NothingLoaded(String),
    /// Some points arrived before the response broke off.
    Interrupted(String),
}

/// The key of `track`'s visualization on a canvas of this size.
fn visualization_key(track: &CurrentTrack, width: f32, height: f32) -> String {
    format!("{}|{width}|{height}", track.media)
}

/// Removes and returns the first whole line of `buf` (with its newline), if it holds one.
fn next_line(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let end = buf.iter().position(|byte| *byte == b'\n')?;
    Some(buf.drain(..=end).collect())
}

/// Draws the visualization for `track`, its points loaded so far, and the cursor.
async fn draw(
    visualization_width: f32,
    visualization_height: f32,
    track: &CurrentTrack,
    points: &[u8],
) {
    let prev_cursor_x = *PREV_CURSOR_X.read().unwrap();
    let bar_height = (visualization_height - 5.0).max(1.0);

    #[allow(clippy::cast_possible_truncation)]
    let progress_percent = if track.duration > 0.0 {
        (track.seek / track.duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    #[allow(clippy::cast_possible_truncation)]
    let duration = track.duration as f32;

    visualization_updated(
        CURSOR_WIDTH,
        visualization_height,
        BAR_WIDTH,
        bar_height,
        GAP,
        visualization_width,
        visualization_height,
        duration,
        prev_cursor_x,
        track.time,
        track.playing,
        progress_percent,
        points,
    )
    .await;
}

/// Repaints the whole visualization after its points under `key` changed, when it's
/// the one showing.
async fn redraw(key: &str) {
    let Some(track) = CURRENT_TRACK.read().unwrap().clone() else {
        return;
    };
    let (visualization_width, visualization_height) = get_dimensions();
    if visualization_key(&track, visualization_width, visualization_height) != key {
        return;
    }
    let Some(points) = VISUALIZATIONS
        .read()
        .await
        .get(key)
        .map(|x| Arc::clone(&x.points))
    else {
        return;
    };

    reset_canvas();
    draw(visualization_width, visualization_height, &track, &points).await;
}

/// Stores the points loaded so far under `key` and shows them.
async fn show_points(key: &str, points: Arc<[u8]>, complete: bool) {
    if let Some(visualization) = VISUALIZATIONS.write().await.get_mut(key) {
        visualization.points = points;
        visualization.complete = complete;
    }
    redraw(key).await;
}

/// Loads a visualization from the server's streaming endpoint, showing its points as
/// they arrive, so the start of the waveform shows while the server is still decoding
/// the rest of the track.
async fn stream_visualization(key: &str, query: &str, duration: f64) -> Result<(), LoadError> {
    let response = STATE
        .api_proxy_get_response(
            format!("files/media/visualization/stream?{query}&duration={duration}"),
            None,
        )
        .await
        .map_err(|e| LoadError::NothingLoaded(e.to_string()))?;

    let mut body = response.bytes_stream();
    let mut buf = vec![];
    let mut loaded = false;
    let fail = |loaded: bool, error: String| {
        if loaded {
            LoadError::Interrupted(error)
        } else {
            LoadError::NothingLoaded(error)
        }
    };

    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| fail(loaded, e.to_string()))?;
        buf.extend_from_slice(&chunk);

        while let Some(line) = next_line(&mut buf) {
            if line.trim_ascii().is_empty() {
                continue;
            }
            let update = serde_json::from_slice::<VisualizationUpdate>(&line)
                .map_err(|e| fail(loaded, format!("Invalid visualization data: {e}")))?;
            loaded = true;
            show_points(key, update.points.into(), update.done).await;
            if update.done {
                return Ok(());
            }
        }
    }

    Err(fail(loaded, "The visualization ended early".to_string()))
}

/// Loads a whole visualization at once from the server's original endpoint.
async fn fetch_visualization(key: &str, query: &str) -> Result<(), String> {
    let value = STATE
        .api_proxy_get(format!("files/media/visualization?{query}"), None)
        .await
        .map_err(|e| e.to_string())?;
    let points = serde_json::from_value::<Arc<[u8]>>(value)
        .map_err(|e| format!("Invalid visualization data: {e}"))?;
    show_points(key, points, true).await;
    Ok(())
}

/// Loads the visualization under `key`, streamed when the server can, and records when
/// to ask again if it fails.
async fn load_visualization(key: String, query: String, duration: f64) {
    let result = match stream_visualization(&key, &query, duration).await {
        Ok(()) => Ok(()),
        Err(LoadError::NothingLoaded(e)) => {
            log::debug!("Couldn't stream the visualization ({e}), asking for it whole");
            fetch_visualization(&key, &query).await
        }
        Err(LoadError::Interrupted(e)) => Err(e),
    };

    let mut visualizations = VISUALIZATIONS.write().await;
    let Some(visualization) = visualizations.get_mut(&key) else {
        return;
    };
    visualization.loading = false;
    match result {
        Ok(()) => visualization.retry = None,
        Err(e) => {
            let retry = Retry::after(visualization.retry);
            log::warn!(
                "Failed to get visualization {key} ({} failures, trying again in {:?}): {e}",
                retry.failures,
                retry.at.remaining()
            );
            visualization.retry = Some(retry);
        }
    }
    drop(visualizations);
}

async fn update_visualization(
    visualization_width: f32,
    visualization_height: f32,
    track: CurrentTrack,
) {
    if visualization_width <= 0.0 || visualization_height <= 0.0 {
        return;
    }

    log::trace!(
        "update_visualization: media={} seek={} visualization_width={visualization_width} visualization_height={visualization_height}",
        track.media,
        track.seek,
    );

    let key = visualization_key(&track, visualization_width, visualization_height);

    // Ask for the visualization when it isn't loaded or loading (a failure waits
    // before it's asked for again), and meanwhile draw what's loaded so far.
    let (points, request) = {
        let mut visualizations = VISUALIZATIONS.write().await;
        let visualization = visualizations.entry(key.clone()).or_default();
        let request = visualization.wants_request();
        if request {
            visualization.loading = true;
        }
        let points = Arc::clone(&visualization.points);
        drop(visualizations);
        (points, request)
    };

    if request {
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let max = (visualization_width / (BAR_WIDTH + GAP)).round() as usize;
        let query = visualization_query(&track.media, max);
        switchy::unsync::task::spawn(load_visualization(key, query, track.duration));
    }

    draw(visualization_width, visualization_height, &track, &points).await;
}

/// The query that asks the server for `media`'s visualization, at most `max`
/// points.
fn visualization_query(media: &MediaRef, max: usize) -> String {
    format!(
        "type={}&id={}&source={}&max={max}",
        media.kind,
        moosicbox_app_native_ui::albums::encode_query_value(&media.id.to_string()),
        media.api_source(),
    )
}

async fn tick_visualization() {
    let Some(current_track) = CURRENT_TRACK.read().unwrap().clone() else {
        // Nothing plays since the tick began
        return;
    };
    let (visualization_width, visualization_height) = get_dimensions();

    update_visualization(visualization_width, visualization_height, current_track).await;
}

/// Checks and updates the visualization based on the current playback state.
///
/// # Panics
///
/// * If the `CURRENT_TRACK` lock is poisoned
pub async fn check_visualization_update() {
    let session = STATE.get_current_session_ref().await;
    if let Some(session) = session {
        if let Some(position) = session.position
            && let Some(item) = session.playlist.items.get(usize::from(position))
        {
            let media = item.media_ref();
            let duration = item.duration();
            let session_seek = session.seek.unwrap_or_default();
            let playing = session.playing;
            drop(session);

            let now = switchy::time::now();
            let mut track_changed = false;
            {
                let mut current = CURRENT_TRACK.write().unwrap();
                let next = match current.as_ref() {
                    Some(prev) if prev.media == media => {
                        if (prev.session_seek - session_seek).abs() >= 1e-3 {
                            // Explicit seek update from the session.
                            CurrentTrack {
                                media,
                                seek: session_seek,
                                session_seek,
                                duration,
                                playing,
                                time: now,
                            }
                        } else if prev.playing != playing {
                            // Play/pause transition: freeze or resume from the current position.
                            CurrentTrack {
                                media,
                                seek: prev.current_seek(now),
                                session_seek,
                                duration,
                                playing,
                                time: now,
                            }
                        } else {
                            // Same track, same session seek, same playing state: keep the
                            // running anchor so unrelated refreshes never snap back to 0.
                            CurrentTrack {
                                duration,
                                ..prev.clone()
                            }
                        }
                    }
                    _ => {
                        track_changed = true;
                        CurrentTrack {
                            media,
                            seek: session_seek,
                            session_seek,
                            duration,
                            playing,
                            time: now,
                        }
                    }
                };
                *current = Some(next);
            }
            if track_changed {
                reset_canvas();
            }

            if let Some(interval_period) = { *INTERVAL_PERIOD.read().unwrap() } {
                let mut interval = INTERVAL.write().unwrap();
                let mut cancel_interval = CANCEL_INTERVAL.write().unwrap();
                if playing && !interval.is_some() {
                    cancel_interval.cancel();
                    let token = CancellationToken::new();
                    *cancel_interval = token.clone();
                    drop(cancel_interval);
                    interval.replace(switchy::unsync::task::spawn(async move {
                        let mut interval = switchy::unsync::time::interval(interval_period);

                        while !token.is_cancelled() {
                            switchy::unsync::select! {
                                _ = interval.tick() => {}
                                () = token.cancelled().fuse() => {
                                    break;
                                }
                            };
                            tick_visualization().await;
                        }
                    }));
                } else {
                    if !playing && interval.is_some() {
                        interval.take();
                        cancel_interval.cancel();
                    }
                    drop(cancel_interval);
                }

                drop(interval);
            }

            tick_visualization().await;
        }
    } else {
        drop(session);
        clear().await;
    }
}

/// Takes the visualization away, as there's no session.
async fn clear() {
    if CURRENT_TRACK.write().unwrap().take().is_none() {
        return;
    }
    INTERVAL.write().unwrap().take();
    CANCEL_INTERVAL.read().unwrap().cancel();
    reset_canvas();

    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let update = canvas::CanvasUpdate {
        target: "visualization".to_string(),
        canvas_actions: vec![CanvasAction::Clear],
    };
    if let Err(e) = renderer.render_canvas(update).await {
        log::error!("Failed to clear the visualization: {e:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wait before the next try, for a retry made just now.
    fn delay(retry: Retry) -> Duration {
        retry.at.remaining()
    }

    #[test]
    fn failed_visualizations_wait_longer_after_each_failure() {
        let first = Retry::after(None);
        assert_eq!(first.failures, 1);
        assert!(first.waiting());
        assert!(delay(first) <= RETRY_DELAY && delay(first) > RETRY_DELAY / 2);

        let second = Retry::after(Some(first));
        assert_eq!(second.failures, 2);
        assert!(delay(second) > RETRY_DELAY);

        let mut retry = second;
        for _ in 0..40 {
            retry = Retry::after(Some(retry));
        }
        assert!(delay(retry) <= MAX_RETRY_DELAY);
        assert!(delay(retry) > MAX_RETRY_DELAY / 2);
    }

    #[test]
    fn streamed_lines_are_read_whole_across_chunks() {
        let mut buf = br#"{"points":[1,2],"done":false}
{"points":[1,"#
            .to_vec();
        let first = next_line(&mut buf).unwrap();
        let update = serde_json::from_slice::<VisualizationUpdate>(&first).unwrap();
        assert_eq!(update.points, vec![1, 2]);
        assert!(!update.done);

        // The second line isn't whole until the next chunk arrives.
        assert!(next_line(&mut buf).is_none());
        buf.extend_from_slice(b"2,3],\"progress\":1.0,\"done\":true}\n");
        let second = next_line(&mut buf).unwrap();
        let update = serde_json::from_slice::<VisualizationUpdate>(&second).unwrap();
        assert_eq!(update.points, vec![1, 2, 3]);
        assert!(update.done);
        assert_eq!(buf, Vec::<u8>::new());
    }

    #[test]
    fn a_visualization_is_asked_for_until_it_is_complete() {
        let mut visualization = Visualization::default();
        assert!(visualization.wants_request());

        visualization.loading = true;
        assert!(!visualization.wants_request(), "already asked for");

        // A partly loaded visualization that broke off waits, then is asked for again.
        visualization.loading = false;
        visualization.points = Arc::from([1, 2, 3].as_slice());
        visualization.retry = Some(Retry::after(None));
        assert!(!visualization.wants_request(), "too soon after failing");
        visualization.retry = None;
        assert!(visualization.wants_request());

        visualization.complete = true;
        assert!(!visualization.wants_request(), "every point is in");
    }

    #[test]
    fn the_visualization_is_asked_for_by_the_items_kind() {
        let source = moosicbox_music_models::ApiSource::library();

        assert_eq!(
            visualization_query(&MediaRef::track(17, &source), 300),
            "type=TRACK&id=17&source=Library&max=300"
        );
        assert_eq!(
            visualization_query(
                &MediaRef::video(
                    moosicbox_music_models::id::Id::String("a b".into()),
                    &source
                ),
                12
            ),
            "type=VIDEO&id=a%20b&source=Library&max=12"
        );
    }
}
