//! The `MoosicBox` video filters: what happens to frames between a decoder and an encoder.
//!
//! The kernels work on plain planar buffers ([`FrameRef`], [`FrameMut`]) described by a
//! [`FrameSpec`](models::FrameSpec). They are safe code whose loops the compiler vectorises,
//! split rows among scoped threads ([`Threads`]), and give the same result however many
//! threads there are.
//!
//! * [`convert`](fn@convert) - pixel formats: 4:2:0, 4:2:2, 4:4:4, `NV12`, `P010`, 8 and 10 bits,
//!   limited and full range
//! * [`Scaler`], [`fit_square`] - scaling to square pixels without upscaling
//! * [`deinterlace`](fn@deinterlace) - motion-adaptive deinterlacing at the frame or field rate
//! * [`FieldFilter`] - a whole stream made progressive, with inverse telecine
//! * [`ContentDetector`] - progressive, interlaced, or telecined?
//! * [`SubtitleOverlay`] - bitmap subtitles, drawn at the size of the frame
//! * [`crop`](fn@crop) - cutting a rectangle out
//!
//! [`nodes`] wraps them as nodes of the video pipeline, and [`nodes::converters`] are what
//! its negotiation inserts where frames need another format or size.
//!
//! See `spec/video-pipeline/architecture.md`.
//!
//! # Example
//!
//! ```rust
//! use moosicbox_video_filters::{
//!     Frame, ScaleKernel, Scaler, Threads, fit_square,
//!     models::{FrameSpec, PixelFormat, Rational},
//! };
//!
//! # fn main() -> Result<(), moosicbox_video_filters::FilterError> {
//! // A 16:9 DVD frame, for the 360-line rung of a ladder.
//! let dvd = FrameSpec::new(PixelFormat::Yuv420p, 720, 480)
//!     .unwrap()
//!     .with_sample_aspect(Rational::new(32, 27).unwrap());
//! let rung = fit_square(&dvd, None, Some(360));
//! assert_eq!((rung.width.get(), rung.height.get()), (640, 360));
//!
//! let source = Frame::new(dvd);
//! let mut scaled = Frame::new(rung);
//! Scaler::new(dvd, rung, ScaleKernel::Bicubic)?.scale(
//!     &source.as_frame(),
//!     &mut scaled.as_frame_mut(),
//!     Threads::available(),
//! )?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
// Tests compare whole frames, whose samples nobody wants printed.
#![cfg_attr(test, allow(clippy::manual_assert_eq))]

pub mod convert;
pub mod crop;
pub mod deinterlace;
pub mod detect;
pub mod error;
pub mod fields;
pub mod frame;
pub mod nodes;
pub mod overlay;
mod rows;
pub mod scale;
pub mod stream;
pub mod telecine;
#[cfg(test)]
mod test_util;

pub use moosicbox_video_pipeline_models as models;

pub use convert::convert;
pub use crop::{CropRect, crop};
pub use deinterlace::{FieldWindow, Instant, deinterlace};
pub use detect::{
    ContentDetector, ContentKind, DetectorCounts, DetectorOptions, FrameKind, Observation,
};
pub use error::{FilterError, Result};
pub use fields::{Field, weave};
pub use frame::{Frame, FrameMut, FrameRef, PlaneMut, PlaneRef};
pub use overlay::{OverlayColor, OverlayMode, SubtitleBitmap, SubtitleOverlay, SubtitlePicture};
pub use rows::Threads;
pub use scale::{ScaleKernel, Scaler, fit_square};
pub use stream::{
    DeinterlaceRate, FieldFilter, FieldMode, FieldOptions, FrameMaker, Picture, PictureMaker,
    TimedPicture,
};
pub use telecine::{
    CYCLE, CadenceTracker, Combing, FieldMatch, Matched, combing, difference, match_fields,
};
