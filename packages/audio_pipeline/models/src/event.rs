//! Observable pipeline events.

use alloc::string::String;

use crate::{
    graph::{EdgeId, Format, NodeDescriptor, NodeId},
    stats::PipelineState,
    time::{Epoch, MediaPos, TrackTag},
};

/// Something that happened in a pipeline, in the order it happened.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")
)]
pub enum PipelineEvent {
    /// The lifecycle state changed.
    StateChanged {
        /// Before.
        from: PipelineState,
        /// After.
        to: PipelineState,
    },
    /// An edge's format was negotiated for the first time.
    FormatNegotiated {
        /// The edge.
        edge: EdgeId,
        /// Its format.
        format: Format,
    },
    /// An edge's format changed mid-stream (for example a gapless rate change).
    FormatChanged {
        /// The edge.
        edge: EdgeId,
        /// Its new format.
        format: Format,
    },
    /// A seek completed: data from `epoch` on starts at `to`.
    Seeked {
        /// The new epoch.
        epoch: Epoch,
        /// Where the source landed.
        to: MediaPos,
    },
    /// A clocked sink started playing a track.
    TrackStarted {
        /// The track.
        track: TrackTag,
    },
    /// A clocked sink played the last frame of a track.
    TrackEnded {
        /// The track.
        track: TrackTag,
    },
    /// A track of a queue can't be played, or not on: playback goes on with the next one,
    /// unless it `stops`. Tracks are decoded ahead, so what was decoded of it (and of the
    /// ones before it) may still be to be heard.
    TrackFailed {
        /// The track.
        track: TrackTag,
        /// Whether some of it is heard (its [`TrackEnded`](Self::TrackEnded) follows,
        /// unless that is too short to be noticed).
        heard: bool,
        /// Whether that is because its server can't be reached, not because of the track.
        unreachable: bool,
        /// Whether the stream ends with it: its server can't be reached, or too many
        /// tracks in a row have failed.
        stops: bool,
        /// What happened.
        message: String,
    },
    /// A clocked sink's playback position, emitted periodically.
    Progress {
        /// The track.
        track: TrackTag,
        /// The source position just played.
        position: MediaPos,
    },
    /// A clocked sink ran out of audio.
    Underrun {
        /// The sink.
        node: NodeId,
        /// Its total underruns so far.
        total: u64,
    },
    /// A node recovered from an error (for example skipped a corrupt packet).
    RecoveredError {
        /// The node.
        node: NodeId,
        /// What happened.
        message: String,
    },
    /// The pipeline failed.
    Failed {
        /// The node that failed, if known.
        node: Option<NodeId>,
        /// What happened.
        message: String,
    },
    /// A node was inserted into the running pipeline.
    NodeInserted {
        /// The new node.
        node: NodeId,
        /// What it is.
        descriptor: NodeDescriptor,
    },
    /// A node was removed from the running pipeline.
    NodeRemoved {
        /// The removed node.
        node: NodeId,
    },
    /// A node was bypassed or un-bypassed.
    NodeBypassed {
        /// The node.
        node: NodeId,
        /// Whether it is now bypassed.
        bypassed: bool,
    },
    /// A branch failed and was detached; the rest of the pipeline continues.
    BranchDetached {
        /// The branch's sink.
        sink: NodeId,
        /// What happened.
        message: String,
    },
    /// The last data reached the sink.
    EndOfStream,
    /// This subscriber fell behind and missed events.
    Lagged {
        /// How many events it missed.
        missed: u64,
    },
}

/// A [`PipelineEvent`] with its position in the pipeline's event sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct EventRecord {
    /// Monotonic sequence number within the pipeline (gaps mean a subscriber lagged).
    pub seq: u64,
    /// Microseconds since the pipeline was built, on the pipeline's clock.
    pub at_micros: u64,
    /// The event.
    pub event: PipelineEvent,
}
