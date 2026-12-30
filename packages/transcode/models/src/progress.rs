//! What a running job reports.

use alloc::string::String;

use crate::RenditionId;

/// One step of a running job, in the order it happened per rendition.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(
        rename_all = "SCREAMING_SNAKE_CASE",
        rename_all_fields = "SCREAMING_SNAKE_CASE"
    )
)]
pub enum Progress {
    /// The rendition takes part from segment `segment` on, made by `backend`.
    RenditionStarted {
        /// The rendition.
        rendition: RenditionId,
        /// The first segment it will deliver.
        segment: u64,
        /// The encoder's name.
        backend: String,
    },
    /// The sink has a whole segment.
    SegmentFinished {
        /// The rendition.
        rendition: RenditionId,
        /// The segment.
        segment: u64,
        /// Its size in bytes.
        bytes: u64,
    },
    /// The rendition ended: it reached the job's last segment, or was dropped.
    RenditionFinished {
        /// The rendition.
        rendition: RenditionId,
        /// How many segments it delivered.
        segments: u64,
    },
    /// The rendition failed; the job's others go on.
    RenditionFailed {
        /// The rendition.
        rendition: RenditionId,
        /// What went wrong.
        message: String,
    },
}

impl Progress {
    /// The rendition the step is about.
    #[must_use]
    pub const fn rendition(&self) -> &RenditionId {
        match self {
            Self::RenditionStarted { rendition, .. }
            | Self::SegmentFinished { rendition, .. }
            | Self::RenditionFinished { rendition, .. }
            | Self::RenditionFailed { rendition, .. } => rendition,
        }
    }
}
