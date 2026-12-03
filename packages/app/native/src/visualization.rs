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
    sync::{LazyLock, RwLock},
    time::{Duration, SystemTime},
};

use hyperchad::renderer::{
    Color,
    canvas::{self, CanvasAction, Pos},
};
use moosicbox_music_models::{ApiSource, id::Id};
use switchy::unsync::{futures::FutureExt, task::JoinHandle, util::CancellationToken};

use crate::STATE;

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

/// Represents the currently playing track for visualization purposes.
///
/// This struct holds the information needed to render and update the audio waveform
/// visualization, including the track's identifier, playback position, and timing
/// information for calculating the cursor position.
#[derive(Debug, Clone)]
pub struct CurrentTrack {
    /// Unique identifier for the track.
    #[allow(unused)]
    id: Id,
    /// The API source the track belongs to (e.g., Library, Tidal, Qobuz).
    #[allow(unused)]
    api_source: ApiSource,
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
    use crate::RENDERER;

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

async fn clear_canvas() {
    use hyperchad::renderer::canvas;

    use crate::RENDERER;

    let Some(renderer) = RENDERER.get() else {
        return;
    };

    let view = canvas::CanvasUpdate {
        target: "visualization".to_string(),
        canvas_actions: vec![canvas::CanvasAction::Clear],
    };
    let response = renderer.render_canvas(view).await;
    if let Err(e) = response {
        log::error!("Failed to render_canvas: {e:?}");
    }
}

#[allow(clippy::too_many_lines)]
async fn update_visualization(
    visualization_width: f32,
    visualization_height: f32,
    track: CurrentTrack,
) {
    use std::{collections::BTreeMap, sync::Arc};

    use switchy::unsync::sync::RwLock;

    static CURSOR_WIDTH: f32 = 2.0;
    static BAR_WIDTH: f32 = 1.0;
    static GAP: f32 = 2.0;

    static CACHE: LazyLock<RwLock<BTreeMap<String, Arc<[u8]>>>> =
        LazyLock::new(|| RwLock::new(BTreeMap::new()));
    static RETRIES: LazyLock<RwLock<BTreeMap<String, Retry>>> =
        LazyLock::new(|| RwLock::new(BTreeMap::new()));

    if visualization_width <= 0.0 || visualization_height <= 0.0 {
        return;
    }

    let track_id = track.id;
    let api_source = track.api_source;
    let seek = track.seek;
    let duration = track.duration;
    let playing = track.playing;
    let last_update = track.time;
    let prev_cursor_x = *PREV_CURSOR_X.read().unwrap();
    let bar_height = (visualization_height - 5.0).max(1.0);
    let cursor_height = visualization_height;

    #[allow(clippy::cast_possible_truncation)]
    let progress_percent = if duration > 0.0 {
        (seek / duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    #[allow(clippy::cast_possible_truncation)]
    let duration = duration as f32;

    log::trace!(
        "update_visualization: track_id={track_id} api_source={api_source} seek={seek} visualization_width={visualization_width} visualization_height={visualization_height}"
    );

    let key = format!("{api_source}|{track_id}|{visualization_width}|{visualization_height}");

    let cached = CACHE.read().await.get(&key).cloned();
    if let Some(data) = cached {
        visualization_updated(
            CURSOR_WIDTH,
            cursor_height,
            BAR_WIDTH,
            bar_height,
            GAP,
            visualization_width,
            visualization_height,
            duration,
            prev_cursor_x,
            last_update,
            playing,
            progress_percent,
            &data,
        )
        .await;
        return;
    }

    // A visualization that just failed waits before it's asked for again
    let retry = RETRIES.read().await.get(&key).copied();
    if retry.is_some_and(Retry::waiting) {
        return;
    }

    clear_canvas().await;

    *PREV_CURSOR_X.write().unwrap() = None;
    let prev_cursor_x = None;

    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let max = (visualization_width / (BAR_WIDTH + GAP)).round() as usize;

    let resp = STATE
        .api_proxy_get(
            format!("files/track/visualization?trackId={track_id}&source={api_source}&max={max}"),
            None,
        )
        .await;
    let buf = resp.map_err(|e| e.to_string()).and_then(|value| {
        serde_json::from_value::<Arc<[u8]>>(value)
            .map_err(|e| format!("Invalid visualization data: {e}"))
    });
    let buf = match buf {
        Ok(buf) => buf,
        Err(e) => {
            let retry = Retry::after(retry);
            log::warn!(
                "Failed to get visualization for {api_source} track {track_id} \
                 ({} failures, trying again in {:?}): {e}",
                retry.failures,
                retry.at.remaining()
            );
            RETRIES.write().await.insert(key, retry);
            return;
        }
    };

    RETRIES.write().await.remove(&key);
    CACHE.write().await.insert(key, buf.clone());

    visualization_updated(
        CURSOR_WIDTH,
        cursor_height,
        BAR_WIDTH,
        bar_height,
        GAP,
        visualization_width,
        visualization_height,
        duration,
        prev_cursor_x,
        last_update,
        playing,
        progress_percent,
        &buf,
    )
    .await;
}

async fn tick_visualization() {
    let Some(current_track) = CURRENT_TRACK.read().unwrap().clone() else {
        moosicbox_assert::die_or_panic!("Current track not set");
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
            && let Some(track) = session.playlist.tracks.get(position as usize)
        {
            let track_id = track.track_id.clone();
            let duration = track.duration;
            let api_source = track.api_source.clone();
            let session_seek = session.seek.unwrap_or_default();
            let playing = session.playing;
            drop(session);

            let now = switchy::time::now();
            let mut track_changed = false;
            {
                let mut current = CURRENT_TRACK.write().unwrap();
                let next = match current.as_ref() {
                    Some(prev) if prev.id == track_id && prev.api_source == api_source => {
                        if (prev.session_seek - session_seek).abs() >= 1e-3 {
                            // Explicit seek update from the session.
                            CurrentTrack {
                                id: track_id,
                                api_source,
                                seek: session_seek,
                                session_seek,
                                duration,
                                playing,
                                time: now,
                            }
                        } else if prev.playing != playing {
                            // Play/pause transition: freeze or resume from the current position.
                            CurrentTrack {
                                id: track_id,
                                api_source,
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
                            id: track_id,
                            api_source,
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
}
