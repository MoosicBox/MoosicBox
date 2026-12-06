//! Point-in-time measurements of a running pipeline.

use alloc::{collections::BTreeMap, string::String};

use crate::{
    graph::{CostUnit, NodeDescriptor, NodeId, QueueId},
    time::{Epoch, MediaPos, TrackTag},
};

/// Counters for one node, cumulative since the pipeline started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct NodeStats {
    /// Data items received.
    pub items_in: u64,
    /// Data items emitted.
    pub items_out: u64,
    /// Audio frames received (PCM input).
    pub frames_in: u64,
    /// Audio frames emitted (PCM output).
    pub frames_out: u64,
    /// Bytes received (bytes or packets input).
    pub bytes_in: u64,
    /// Bytes emitted (bytes or packets output).
    pub bytes_out: u64,
    /// Time spent inside the node, in nanoseconds.
    pub busy_nanos: u64,
    /// The longest single call into the node, in nanoseconds.
    pub max_call_nanos: u64,
    /// Errors the node recovered from (for example skipped corrupt packets).
    pub recovered_errors: u64,
    /// The most recent error message, recovered or fatal.
    pub last_error: Option<String>,
}

/// Counters and levels for one queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct QueueStats {
    /// What `capacity`, `len`, and `high_watermark` count.
    pub unit: CostUnit,
    /// Capacity.
    pub capacity: u64,
    /// Current fill.
    pub len: u64,
    /// Highest fill seen.
    pub high_watermark: u64,
    /// Items pushed.
    pub pushes: u64,
    /// Items popped.
    pub pops: u64,
    /// Times the producer waited because the queue was full.
    pub producer_waits: u64,
    /// Times the consumer waited because the queue was empty.
    pub consumer_waits: u64,
    /// Items discarded by an epoch flush (seek).
    pub flushed_items: u64,
    /// Items dropped by a lossy policy (`DropOldest` taps and branches).
    pub dropped_items: u64,
}

impl QueueStats {
    /// Empty statistics for a queue of `capacity` `unit`s.
    #[must_use]
    pub const fn new(unit: CostUnit, capacity: u64) -> Self {
        Self {
            unit,
            capacity,
            len: 0,
            high_watermark: 0,
            pushes: 0,
            pops: 0,
            producer_waits: 0,
            consumer_waits: 0,
            flushed_items: 0,
            dropped_items: 0,
        }
    }
}

/// What a clocked sink (an audio device or its simulation) has actually played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct SinkClockStats {
    /// The epoch of the audio being played.
    pub epoch: Epoch,
    /// The track being played, once playback started.
    pub track: Option<TrackTag>,
    /// The source position just played, once playback started.
    pub played: Option<MediaPos>,
    /// Times the device found no audio ready.
    pub underruns: u64,
    /// Frames between the sink's write position and what is audible.
    pub latency_frames: u64,
    /// The device played everything up to the end of the stream.
    pub ended: bool,
}

/// A pipeline's lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum PipelineState {
    /// Built, not started.
    Ready,
    /// Moving data.
    Running,
    /// Paused at the sink; upstream holds its buffers.
    Paused,
    /// Reached the end of stream. A lingering pipeline (a playback session) can be sought
    /// again, which returns it to `Running`.
    Finished,
    /// Stopped on request.
    Cancelled,
    /// Ended with an error.
    Failed,
}

impl PipelineState {
    /// Whether the pipeline has ended and will move no more data unless a lingering
    /// pipeline is sought again (only `Finished` can restart).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Finished | Self::Cancelled | Self::Failed)
    }
}

/// One node's identity and counters.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct NodeSnapshot {
    /// What the node is.
    pub descriptor: NodeDescriptor,
    /// Its counters.
    pub stats: NodeStats,
    /// Whether it is currently bypassed.
    pub bypassed: bool,
}

/// Everything measurable about a pipeline at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct PipelineSnapshot {
    /// Lifecycle state.
    pub state: PipelineState,
    /// The current epoch.
    pub epoch: Epoch,
    /// Nodes by id.
    pub nodes: BTreeMap<NodeId, NodeSnapshot>,
    /// Queues by id.
    pub queues: BTreeMap<QueueId, QueueStats>,
    /// The clocked sink's playback clock, if the pipeline has one.
    pub clock: Option<SinkClockStats>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_states() {
        assert!(PipelineState::Finished.is_terminal());
        assert!(PipelineState::Cancelled.is_terminal());
        assert!(PipelineState::Failed.is_terminal());
        assert!(!PipelineState::Running.is_terminal());
        assert!(!PipelineState::Paused.is_terminal());
        assert!(!PipelineState::Ready.is_terminal());
    }
}
