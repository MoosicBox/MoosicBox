//! What a filter can refuse.

use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat};
use thiserror::Error;

/// Result of a filter operation.
pub type Result<T> = std::result::Result<T, FilterError>;

/// Why a filter cannot do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FilterError {
    /// A buffer does not hold the planes its [`FrameSpec`] describes.
    #[error("plane {plane} needs {needed} bytes at this stride, got {len}")]
    PlaneTooSmall {
        /// The plane's index.
        plane: usize,
        /// The bytes the plane needs.
        needed: usize,
        /// The bytes it has.
        len: usize,
    },
    /// A plane's stride is shorter than its rows.
    #[error("plane {plane} has rows of {row} bytes but a stride of {stride}")]
    StrideTooShort {
        /// The plane's index.
        plane: usize,
        /// The bytes in a row.
        row: usize,
        /// The stride.
        stride: usize,
    },
    /// The number of planes does not match the pixel format.
    #[error("{format:?} has {} planes, got {got}", format.plane_count())]
    PlaneCount {
        /// The pixel format.
        format: PixelFormat,
        /// How many planes were given.
        got: usize,
    },
    /// Two frames that must have the same shape do not.
    #[error("the frames differ in shape: {expected:?} and {got:?}")]
    Mismatch {
        /// The shape needed.
        expected: Box<FrameSpec>,
        /// The shape given.
        got: Box<FrameSpec>,
    },
    /// The operation is not possible with these parameters, and why.
    #[error("{0}")]
    Unsupported(String),
}

impl FilterError {
    pub(crate) fn mismatch(expected: &FrameSpec, got: &FrameSpec) -> Self {
        Self::Mismatch {
            expected: Box::new(*expected),
            got: Box::new(*got),
        }
    }
}
