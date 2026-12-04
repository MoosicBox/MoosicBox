//! The live spectrum visualizer on the now playing page.
//!
//! While a visualizer canvas is shown, the audio of the current session is
//! measured where it plays ([`source`]) and drawn as bars ([`bars`]). The
//! canvas reports itself when it's shown, resized, and every time it's asked
//! (see [`moosicbox_app_native_ui::spectrum`]); once it stops answering, the
//! measuring stops, so the visualizer costs nothing when it's not on screen.

pub mod bars;
pub mod source;

use std::{
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use hyperchad::renderer::{Color, canvas::CanvasUpdate};
use moosicbox_app_native_ui::spectrum::{
    Dimension, SPECTRUM_BAR_COLOR, SPECTRUM_ID, SPECTRUM_IDLE_COLOR, SPECTRUM_MIN_HEIGHT,
    SPECTRUM_PEAK_COLOR, SPECTRUM_PING_EVENT,
};
use moosicbox_audio_pipeline_models::PipelineId;
use switchy::{
    time::Instant,
    unsync::{futures::FutureExt as _, util::CancellationToken},
};

use crate::RENDERER;
use bars::{Bars, Palette};
use source::Origin;

/// Time between drawn frames.
const FRAME: Duration = Duration::from_millis(40);
/// Time between asking shown visualizers to report themselves, and checking
/// where the audio is measured.
const CHECK: Duration = Duration::from_secs(1);
/// How long a visualizer counts as shown after it last reported itself.
const SHOWN_FOR: Duration = Duration::from_secs(3);
/// How old the latest spectrum may be before the bars fall to silence.
const STALE: Duration = Duration::from_millis(250);
/// The first wait before measuring again after the measuring failed.
const RETRY: Duration = Duration::from_secs(1);
/// The longest wait before measuring again.
const MAX_RETRY: Duration = Duration::from_secs(10);
/// Measuring that ends sooner than this counts as failed.
const FAILED_WITHIN: Duration = Duration::from_secs(5);

/// The shown visualizer, and whether it's being drawn.
#[derive(Debug)]
struct Visualizer {
    /// When it last reported itself, and how wide it is.
    shown: Option<(Instant, f32)>,
    /// How tall it last said it is.
    height: f32,
    /// Whether the next frame draws everything (a canvas was just shown).
    redraw: bool,
    /// Whether the drawing task runs.
    running: bool,
}

impl Default for Visualizer {
    fn default() -> Self {
        Self {
            shown: None,
            height: f32::from(SPECTRUM_MIN_HEIGHT),
            redraw: false,
            running: false,
        }
    }
}

static VISUALIZER: LazyLock<Mutex<Visualizer>> = LazyLock::new(Mutex::default);

fn visualizer() -> std::sync::MutexGuard<'static, Visualizer> {
    VISUALIZER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Records that a visualizer is shown with its `dimension` `pixels` long,
/// starting to measure and draw the spectrum if it wasn't yet.
pub fn shown(dimension: Dimension, pixels: f32) {
    let start = {
        let mut visualizer = visualizer();
        match dimension {
            Dimension::Width => visualizer.shown = Some((Instant::now(), pixels)),
            Dimension::Height => visualizer.height = pixels,
        }
        visualizer.redraw = true;
        visualizer.shown.is_some() && !std::mem::replace(&mut visualizer.running, true)
    };
    if start {
        log::debug!("spectrum: shown, starting");
        switchy::unsync::task::spawn(run());
    }
}

/// The shown visualizer's size, and whether to draw it all; `None` once it
/// hasn't reported itself for [`SHOWN_FOR`].
fn shown_size() -> Option<(f32, f32, bool)> {
    let mut visualizer = visualizer();
    let (at, width) = visualizer.shown?;
    if at.elapsed() > SHOWN_FOR {
        return None;
    }
    let redraw = std::mem::take(&mut visualizer.redraw);
    Some((width, visualizer.height, redraw))
}

/// Stops drawing unless a visualizer reported itself meanwhile, returning
/// whether it stopped.
fn stop_unless_shown() -> bool {
    let mut visualizer = visualizer();
    if visualizer
        .shown
        .is_some_and(|(at, _)| at.elapsed() <= SHOWN_FOR)
    {
        return false;
    }
    visualizer.shown = None;
    visualizer.running = false;
    true
}

/// Which pipeline is measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Measured {
    Here(Option<PipelineId>),
    Server { session_id: u64 },
}

/// Spectra arriving from a measured pipeline.
struct Feed {
    measured: Measured,
    frames: flume::Receiver<Vec<f32>>,
    token: CancellationToken,
    started: Instant,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

/// When measuring may start again after it failed.
#[derive(Debug, Default)]
struct Backoff {
    failures: u32,
    until: Option<Instant>,
}

impl Backoff {
    fn waiting(&self) -> bool {
        self.until.is_some_and(|until| Instant::now() < until)
    }

    /// Notes measuring that ran from `started` ended.
    fn ended(&mut self, started: Instant) {
        if started.elapsed() < FAILED_WITHIN {
            self.failures = self.failures.saturating_add(1);
            let delay = RETRY
                .saturating_mul(2_u32.saturating_pow(self.failures - 1))
                .min(MAX_RETRY);
            self.until = Instant::now().checked_add(delay);
        } else {
            *self = Self::default();
        }
    }
}

/// Measures and draws the spectrum until no visualizer is shown.
async fn run() {
    let palette = Palette {
        bar: Color::from_hex(SPECTRUM_BAR_COLOR),
        peak: Color::from_hex(SPECTRUM_PEAK_COLOR),
        idle: Color::from_hex(SPECTRUM_IDLE_COLOR),
    };
    let mut bars = Bars::new();
    let mut feed: Option<Feed> = None;
    let mut backoff = Backoff::default();
    let mut latest: Option<(Vec<f32>, Instant)> = None;
    let mut frame = switchy::unsync::time::interval(FRAME);
    let mut check = switchy::unsync::time::interval(CHECK);

    loop {
        switchy::unsync::select! {
            _ = frame.tick().fuse() => {
                if let Some(current) = &feed {
                    loop {
                        match current.frames.try_recv() {
                            Ok(spectrum) => latest = Some((spectrum, Instant::now())),
                            Err(flume::TryRecvError::Empty) => break,
                            Err(flume::TryRecvError::Disconnected) => {
                                backoff.ended(current.started);
                                feed = None;
                                break;
                            }
                        }
                    }
                }
                let Some((width, height, redraw)) = shown_size() else {
                    continue;
                };
                if redraw {
                    bars.redraw();
                }
                let spectrum = latest
                    .as_ref()
                    .filter(|(_, at)| at.elapsed() <= STALE)
                    .map_or(&[][..], |(spectrum, _)| spectrum.as_slice());
                if let Some(canvas_actions) = bars.frame(spectrum, width, height, palette) {
                    draw(canvas_actions).await;
                }
            }
            _ = check.tick().fuse() => {
                if stop_unless_shown() {
                    break;
                }
                ping().await;
                measure(&mut feed, &mut backoff).await;
            }
        }
    }

    log::debug!("spectrum: no longer shown, stopping");
}

/// Starts measuring where the current session plays, if that changed.
async fn measure(feed: &mut Option<Feed>, backoff: &mut Backoff) {
    let origin = source::current().await;
    let measured = match &origin {
        Origin::Here(handle) => Some(Measured::Here(handle.live_id())),
        Origin::Server { session_id } => Some(Measured::Server {
            session_id: *session_id,
        }),
        Origin::Nowhere => None,
    };
    if feed.as_ref().map(|x| x.measured) == measured {
        return;
    }
    if feed.take().is_some() {
        // Somewhere else now: measure there right away
        *backoff = Backoff::default();
    }
    let Some(measured) = measured else {
        return;
    };
    if backoff.waiting() {
        return;
    }

    let (sender, frames) = flume::bounded(8);
    let token = CancellationToken::new();
    match origin {
        Origin::Here(handle) => {
            log::debug!("spectrum: measuring this device's pipeline {measured:?}");
            switchy::unsync::task::spawn(source::monitor_here(handle, sender, token.clone()));
        }
        Origin::Server { session_id } => {
            let token = token.clone();
            switchy::unsync::task::spawn(async move {
                if let Err(e) = source::monitor_server(session_id, sender, token).await {
                    log::debug!("spectrum: can't measure the server's playback: {e}");
                }
            });
        }
        Origin::Nowhere => return,
    }
    *feed = Some(Feed {
        measured,
        frames,
        token,
        started: Instant::now(),
    });
}

/// Asks shown visualizers to report themselves.
async fn ping() {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    if let Err(e) = renderer
        .emit_event(SPECTRUM_PING_EVENT.to_string(), None)
        .await
    {
        log::debug!("spectrum: failed to ask for the visualizer: {e:?}");
    }
}

async fn draw(canvas_actions: Vec<hyperchad::renderer::canvas::CanvasAction>) {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let update = CanvasUpdate {
        target: SPECTRUM_ID.to_string(),
        canvas_actions,
    };
    if let Err(e) = renderer.render_canvas(update).await {
        log::debug!("spectrum: failed to draw: {e:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_measuring_waits_longer_each_time() {
        let mut backoff = Backoff::default();
        assert!(!backoff.waiting());

        backoff.ended(Instant::now());
        assert!(backoff.waiting());
        assert_eq!(backoff.failures, 1);
        for _ in 0..10 {
            backoff.ended(Instant::now());
        }
        let wait = backoff.until.unwrap() - Instant::now();
        assert!(wait <= MAX_RETRY && wait > MAX_RETRY / 2);
    }

    #[test]
    fn measuring_that_lasted_starts_again_right_away() {
        let mut backoff = Backoff::default();
        backoff.ended(Instant::now());
        let long_ago = Instant::now()
            .checked_sub(FAILED_WITHIN * 2)
            .unwrap_or_else(Instant::now);
        backoff.ended(long_ago);
        assert!(!backoff.waiting());
        assert_eq!(backoff.failures, 0);
    }
}
