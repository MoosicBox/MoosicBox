//! Live pipelines as the process-wide registry reports them, and what a session monitor
//! streams (spec/audio-pipeline architecture §10.6).

use alloc::{string::String, vec::Vec};

use crate::{
    event::EventRecord,
    graph::PipelineDescription,
    stats::PipelineSnapshot,
    time::{MediaPos, TrackTag},
};

/// A live pipeline's id in the process-wide registry (unique for the process's lifetime).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PipelineId(pub u64);

impl core::fmt::Display for PipelineId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// One live pipeline: what it is for, and everything measurable about it now.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct LivePipeline {
    /// The registry id.
    pub id: PipelineId,
    /// What the pipeline is for (for example `playback: player 3`).
    pub label: String,
    /// Milliseconds since the Unix epoch when it was registered.
    pub started_at_millis: u64,
    /// Its counters and state.
    pub snapshot: PipelineSnapshot,
}

/// One live pipeline in full: its summary and its shape.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct LivePipelineDetail {
    /// The summary.
    #[cfg_attr(feature = "serde", serde(flatten))]
    pub pipeline: LivePipeline,
    /// Nodes (with automatic converters), edges with negotiated formats, segments, queues.
    pub description: PipelineDescription,
}

/// One channel's level over a monitor frame.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct ChannelLevel {
    /// The largest absolute sample (1.0 = full scale).
    pub peak: f32,
    /// The root mean square.
    pub rms: f32,
}

/// Levels and spectrum of the audio leaving a pipeline over a short window.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct MonitorFrame {
    /// The track the window belongs to, if tagged.
    pub track: Option<TrackTag>,
    /// The window's start in the track's media time.
    pub pts: MediaPos,
    /// Per channel levels.
    pub levels: Vec<ChannelLevel>,
    /// Magnitudes (0.0 to 1.0, logarithmic in level) of logarithmically spaced frequency
    /// bands from 20 Hz to the Nyquist frequency, of the channels' mix.
    pub spectrum: Vec<f32>,
}

/// One message of a live pipeline's monitor stream.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(tag = "type", content = "value", rename_all = "SCREAMING_SNAKE_CASE")
)]
pub enum MonitorMessage {
    /// A pipeline event.
    Event(EventRecord),
    /// Levels and spectrum (throttled; frames between are dropped).
    Monitor(MonitorFrame),
    /// A snapshot of the counters (throttled).
    Snapshot(PipelineSnapshot),
    /// The pipeline is gone.
    Closed,
}
