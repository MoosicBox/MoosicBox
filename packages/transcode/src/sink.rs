//! Where a job's output goes (architecture V11): the host's side.

use bytes::Bytes;
use moosicbox_mp4::SampleEntry;
use moosicbox_transcode_models::{Progress, RenditionId};
use moosicbox_video_pipeline::models::{CodecConfig, FrameSpec, Rational, Timestamp};

use crate::error::SinkError;

/// What a rendition's stream is, for its playlist entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamInfo {
    /// A video rung.
    Video {
        /// The decoder configuration, from which the codec string follows.
        config: CodecConfig,
        /// The frames.
        frame: FrameSpec,
        /// Frames per second.
        frame_rate: Rational,
        /// The most kbit/s the stream should reach.
        peak_kbps: u32,
    },
    /// An audio rendition, at 48 kHz.
    Audio {
        /// The codec's configuration, from which the codec string follows.
        entry: SampleEntry,
        /// The channels.
        channels: u16,
        /// The stream's kbit/s.
        kbps: u32,
    },
}

/// A rendition's header, needed before any of its segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitSegment {
    /// The rendition.
    pub rendition: RenditionId,
    /// The encoder that makes it.
    pub backend: String,
    /// What the stream is.
    pub stream: StreamInfo,
    /// The bytes (`ftyp` and `moov`).
    pub data: Bytes,
}

/// One segment of a rendition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSegment {
    /// The rendition.
    pub rendition: RenditionId,
    /// Which segment of the title it is.
    pub index: u64,
    /// When its first frame or packet is presented.
    pub start: Timestamp,
    /// How long its frames or packets last.
    pub duration: Timestamp,
    /// The bytes (`moof` and `mdat`).
    pub data: Bytes,
}

/// Takes what a job makes: the host's cache, or its files.
///
/// Renditions are made on threads of their own, so calls for different renditions overlap;
/// those for one rendition come in order. A call may block, which holds back its rendition
/// and, once the queues are full, the rungs that share its decoder: that is how a host keeps
/// a job from running too far ahead of its viewer. An error ends the rendition, not the job.
pub trait SegmentSink: Send + Sync + 'static {
    /// Takes a rendition's header, before its first segment.
    ///
    /// Every run of the same plan with the same backends makes the same header.
    ///
    /// # Errors
    ///
    /// * If it cannot be stored; the rendition then fails
    fn init(&self, init: InitSegment) -> Result<(), SinkError>;

    /// Takes a whole segment.
    ///
    /// # Errors
    ///
    /// * If it cannot be stored; the rendition then fails
    fn segment(&self, segment: MediaSegment) -> Result<(), SinkError>;

    /// Learns of a step of the job.
    fn progress(&self, progress: Progress) {
        let _ = progress;
    }
}
