//! The process-wide registry of live pipelines, and a monitor streaming one pipeline's
//! events, levels, and spectrum (architecture §10.6).
//!
//! A pipeline built with [`PipelineBuilder::with_label`] is listed here for as long as it
//! is alive. The registry holds weak references only: listing a pipeline never keeps it
//! running.
//!
//! [`PipelineBuilder::with_label`]: crate::PipelineBuilder::with_label

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use moosicbox_audio_pipeline_models::{
    ChannelLevel, LivePipeline, LivePipelineDetail, MediaPos, MonitorFrame, MonitorMessage,
    NodeKind, PipelineId, PortKind, TrackTag,
};
use switchy_thread::sync::Weak;

use crate::{
    EventStream, PipelineHandle,
    nodes::analyze::spectrum,
    pipeline::HandleInner,
    tap::{Tap, TapItem, TapOptions, TapPoint, TapPolicy},
};

struct Entry {
    label: String,
    started_at_millis: u64,
    handle: Weak<HandleInner>,
}

/// Live pipelines by id. One process-wide instance: [`PipelineRegistry::global`].
#[derive(Default)]
pub struct PipelineRegistry {
    next: AtomicU64,
    entries: Mutex<BTreeMap<PipelineId, Entry>>,
}

impl std::fmt::Debug for PipelineRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PipelineRegistry").finish_non_exhaustive()
    }
}

static GLOBAL: LazyLock<PipelineRegistry> = LazyLock::new(PipelineRegistry::default);

impl PipelineRegistry {
    /// The process-wide registry.
    #[must_use]
    pub fn global() -> &'static Self {
        &GLOBAL
    }

    /// Lists `handle` under `label` until the pipeline is gone, returning its id (a
    /// pipeline already listed keeps its id).
    pub fn register(&self, handle: &PipelineHandle, label: impl Into<String>) -> PipelineId {
        if let Some(id) = handle.live_id() {
            return id;
        }
        let id = PipelineId(self.next.fetch_add(1, Ordering::Relaxed) + 1);
        handle.set_live_id(id);
        let started_at_millis = switchy_time::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            });
        let mut entries = self.lock();
        entries.retain(|_, entry| entry.handle.strong_count() > 0);
        entries.insert(
            id,
            Entry {
                label: label.into(),
                started_at_millis,
                handle: handle.downgrade(),
            },
        );
        id
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<PipelineId, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The live pipelines, oldest first, with their handles (taken out of the lock, so a
    /// handle dropped here stops its pipeline without holding the registry).
    fn live(&self) -> Vec<(PipelineId, String, u64, PipelineHandle)> {
        let mut entries = self.lock();
        entries.retain(|_, entry| entry.handle.strong_count() > 0);
        entries
            .iter()
            .filter_map(|(id, entry)| {
                PipelineHandle::upgrade(&entry.handle)
                    .map(|handle| (*id, entry.label.clone(), entry.started_at_millis, handle))
            })
            .collect()
    }

    /// Every live pipeline with its snapshot, oldest first.
    #[must_use]
    pub fn list(&self) -> Vec<LivePipeline> {
        self.live()
            .into_iter()
            .map(|(id, label, started_at_millis, handle)| LivePipeline {
                id,
                label,
                started_at_millis,
                snapshot: handle.snapshot(),
            })
            .collect()
    }

    /// The pipeline `id` with its snapshot and description, if it is alive.
    #[must_use]
    pub fn detail(&self, id: PipelineId) -> Option<LivePipelineDetail> {
        let (id, label, started_at_millis, handle) =
            self.live().into_iter().find(|(live, ..)| *live == id)?;
        Some(LivePipelineDetail {
            pipeline: LivePipeline {
                id,
                label,
                started_at_millis,
                snapshot: handle.snapshot(),
            },
            description: handle.describe(),
        })
    }

    /// A handle to the pipeline `id`, if it is alive. Holding it keeps the pipeline alive.
    #[must_use]
    pub fn handle(&self, id: PipelineId) -> Option<PipelineHandle> {
        let entries = self.lock();
        entries
            .get(&id)
            .and_then(|entry| PipelineHandle::upgrade(&entry.handle))
    }
}

/// How a [`Monitor`] measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorOptions {
    /// Audio time per [`MonitorFrame`]; frames are measured over this window.
    pub interval: Duration,
    /// Spectrum bands per frame (0 for levels only).
    pub bands: usize,
    /// Where to measure; by default the audio entering the (primary) sink, or the last
    /// PCM edge when the pipeline ends in an encoder.
    pub at: Option<TapPoint>,
}

impl Default for MonitorOptions {
    fn default() -> Self {
        Self {
            interval: Duration::from_millis(50),
            bands: 32,
            at: None,
        }
    }
}

/// Streams one pipeline's events and its audio's levels and spectrum ([`MonitorMessage`]).
///
/// It never slows the pipeline: a monitor that falls behind loses audio windows (its tap
/// drops the oldest blocks) and sees `Lagged` events.
pub struct Monitor {
    events: EventStream,
    tap: Option<Tap>,
    options: MonitorOptions,
    window: Window,
    pending: VecDeque<MonitorMessage>,
    closed: bool,
}

impl std::fmt::Debug for Monitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Monitor")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Window {
    start: Option<(TrackTag, MediaPos)>,
    frames: usize,
    peaks: Vec<f32>,
    squares: Vec<f64>,
    /// The latest mono samples, for the spectrum.
    mono: VecDeque<f32>,
}

const SPECTRUM_SAMPLES: usize = 4096;

impl Monitor {
    /// Monitors the pipeline behind `handle` from now on (events since its start are not
    /// replayed). Without a PCM edge to measure, only events are streamed.
    #[must_use]
    pub fn new(handle: &PipelineHandle, options: MonitorOptions) -> Self {
        let at = options.at.or_else(|| measured_edge(handle));
        let tap = at.and_then(|at| {
            handle
                .tap(
                    at,
                    TapOptions {
                        capacity: 64,
                        policy: TapPolicy::DropOldest,
                    },
                )
                .ok()
        });
        Self {
            events: handle.events(),
            tap,
            options,
            window: Window::default(),
            pending: VecDeque::new(),
            closed: false,
        }
    }

    /// Whether audio is being measured (the pipeline has a PCM edge).
    #[must_use]
    pub const fn measures_audio(&self) -> bool {
        self.tap.is_some()
    }

    /// The next message: events as they happen, a [`MonitorFrame`] per window of audio,
    /// and [`MonitorMessage::Closed`] once the pipeline is gone (then `None`).
    pub fn poll_next(&mut self, cx: &Context<'_>) -> Poll<Option<MonitorMessage>> {
        loop {
            if let Some(message) = self.pending.pop_front() {
                return Poll::Ready(Some(message));
            }
            if self.closed {
                return Poll::Ready(None);
            }
            if let Poll::Ready(record) = self.events.poll_next(cx) {
                if let Some(record) = record {
                    return Poll::Ready(Some(MonitorMessage::Event(record)));
                }
                self.closed = true;
                self.tap = None;
                return Poll::Ready(Some(MonitorMessage::Closed));
            }
            let Some(tap) = &mut self.tap else {
                return Poll::Pending;
            };
            match tap.poll_next(cx) {
                Poll::Ready(Some(TapItem::Pcm(block))) => self.measure(&block),
                Poll::Ready(Some(_)) => {}
                Poll::Ready(None) => self.tap = None,
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    /// The next message; see [`Self::poll_next`].
    pub async fn next(&mut self) -> Option<MonitorMessage> {
        std::future::poll_fn(|cx| self.poll_next(cx)).await
    }

    fn measure(&mut self, block: &crate::AudioBlock) {
        if block.is_empty() {
            return;
        }
        let rate = block.spec().sample_rate;
        let window = &mut self.window;
        if window
            .start
            .is_some_and(|(track, _)| track != block.track())
        {
            // A new track starts a new window.
            *window = Window::default();
        }
        if window.start.is_none() {
            window.start = Some((block.track(), block.pts()));
        }
        let channels = block.channels();
        window.peaks.resize(channels, 0.0);
        window.squares.resize(channels, 0.0);
        for (channel, plane) in block.planes().enumerate() {
            for sample in plane {
                window.peaks[channel] = window.peaks[channel].max(sample.abs());
                window.squares[channel] =
                    f64::from(*sample).mul_add(f64::from(*sample), window.squares[channel]);
            }
        }
        if self.options.bands > 0 {
            #[allow(clippy::cast_precision_loss)]
            let scale = 1.0 / channels.max(1) as f32;
            for frame in 0..block.frames() {
                let sum: f32 = block.planes().map(|plane| plane[frame]).sum();
                window.mono.push_back(sum * scale);
            }
            while window.mono.len() > SPECTRUM_SAMPLES {
                window.mono.pop_front();
            }
        }
        window.frames += block.frames();
        let needed =
            usize::try_from(u128::from(rate) * self.options.interval.as_micros() / 1_000_000)
                .unwrap_or(usize::MAX)
                .max(1);
        if window.frames >= needed
            && let Some((track, pts)) = window.start.take()
        {
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            let levels = window
                .peaks
                .iter()
                .zip(&window.squares)
                .map(|(peak, squares)| ChannelLevel {
                    peak: *peak,
                    rms: (squares / window.frames as f64).sqrt() as f32,
                })
                .collect();
            let mono: Vec<f32> = window.mono.iter().copied().collect();
            let spectrum = if self.options.bands > 0 {
                spectrum(&mono, rate, self.options.bands)
            } else {
                vec![]
            };
            self.pending
                .push_back(MonitorMessage::Monitor(MonitorFrame {
                    track: Some(track),
                    pts,
                    levels,
                    spectrum,
                }));
            window.frames = 0;
            window.peaks.iter_mut().for_each(|peak| *peak = 0.0);
            window.squares.iter_mut().for_each(|square| *square = 0.0);
        }
    }
}

/// The audio a monitor measures by default: the PCM edge entering the first sink, else the
/// last PCM edge.
fn measured_edge(handle: &PipelineHandle) -> Option<TapPoint> {
    let description = handle.describe();
    let mut pcm = description
        .edges
        .iter()
        .filter(|edge| edge.kind == PortKind::Pcm);
    pcm.clone()
        .find(|edge| {
            description
                .nodes
                .get(&edge.to)
                .is_some_and(|node| node.kind == NodeKind::Sink)
        })
        .or_else(|| pcm.next_back())
        .map(|edge| TapPoint::Edge(edge.id))
}
