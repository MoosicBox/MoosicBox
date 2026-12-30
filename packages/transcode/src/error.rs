//! Why a title cannot be opened or a job cannot run.

use moosicbox_transcode_models::{InvalidPlan, InvalidTimeline};
use moosicbox_video_pipeline::{ErrorKind, PipelineError};

/// Result of an operation of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What a host's [`SegmentSink`](crate::SegmentSink) fails with.
pub type SinkError = Box<dyn std::error::Error + Send + Sync>;

/// Why a title cannot be opened or a job cannot run.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    /// The input could not be opened.
    #[error("the input could not be opened: {0}")]
    Input(String),
    /// The input is not a readable container.
    #[error("the container could not be read: {0}")]
    Container(String),
    /// The plan contradicts itself.
    #[error("invalid plan: {0}")]
    Plan(#[from] InvalidPlan),
    /// The title cannot be cut into segments.
    #[error("no segments: {0}")]
    Timeline(#[from] InvalidTimeline),
    /// The plan has video rungs and the title no video this build can name.
    #[error("the title has no video")]
    NoVideo,
    /// Neither the container nor the video say how many frames a second has.
    #[error("the video's frame rate is unknown")]
    NoFrameRate,
    /// The title has no audio track of this number.
    #[error("the title has no audio track {0}")]
    NoAudioTrack(u64),
    /// The title has no subtitle track of this number whose bitmaps can be drawn.
    #[error("the title has no bitmap subtitle track {0}")]
    NoSubtitleTrack(u64),
    /// The job starts after it ends, or past the title's last segment.
    #[error("segments {from} to {until} are not in a title of {count}")]
    NoSuchSegments {
        /// The first segment asked for.
        from: u64,
        /// The segment to stop before.
        until: u64,
        /// How many segments the title has.
        count: u64,
    },
    /// The job makes no video, or its last segment has started: a rung cannot join it.
    #[error("the job has no segment left to join")]
    Over,
    /// The host did not take a segment or header of an audio rendition.
    #[error("the segment was not taken: {0}")]
    Sink(String),
    /// Decoding, mixing, or encoding audio failed.
    #[error("audio: {0}")]
    Audio(#[from] moosicbox_audio_pipeline::PipelineError),
    /// Decoding, filtering, or encoding video failed.
    #[error("video: {0}")]
    Video(#[from] PipelineError),
}

impl Error {
    /// Whether it is no failure: the job was cancelled.
    pub(crate) fn is_cancelled(&self) -> bool {
        match self {
            Self::Audio(error) => error.is_cancelled(),
            Self::Video(error) => error.is_cancelled(),
            _ => false,
        }
    }
}

/// An error of this crate's own nodes.
pub fn node_error(kind: ErrorKind, message: impl std::fmt::Display) -> PipelineError {
    PipelineError::new(kind, message.to_string())
}
