//! The filters as nodes of the video pipeline, and the converters its negotiation inserts.
//!
//! Give a chain [`converters`] and nodes that require other frames get them:
//!
//! ```rust
//! use std::num::NonZeroU32;
//!
//! use moosicbox_video_filters::{
//!     Threads,
//!     models::{FrameSpec, PixelFormat, Rational},
//!     nodes::{ScaleNode, converters},
//! };
//! use moosicbox_video_pipeline::{
//!     Chain, FrameStreamSpec, PortKind,
//!     nodes::{CaptureSink, MemorySource},
//! };
//!
//! # fn main() -> Result<(), moosicbox_video_pipeline::PipelineError> {
//! let frames = FrameStreamSpec {
//!     frame: FrameSpec::new(PixelFormat::Yuv420p, 1920, 1080).unwrap(),
//!     frame_rate: Some(Rational::per_second(25).inverse()),
//!     time_base: Rational::MPEG_CLOCK,
//! };
//! let mut chain = Chain::new(MemorySource::black_frames(frames, 1)?)
//!     .with_converters(converters(Threads::available()).into());
//! chain.push(ScaleNode::to_height(NonZeroU32::new(720).unwrap()));
//! let (sink, captured) = CaptureSink::new(PortKind::Frames);
//! chain.into_segment(sink)?.run_to_end()?;
//! assert_eq!(captured.data().len(), 1);
//! # Ok(())
//! # }
//! ```

use moosicbox_video_pipeline::{
    Data, ErrorKind, FramePool, FrameStorage, PipelineError, Result as PipelineResult, VideoFrame,
    models::Timestamp,
};
use moosicbox_video_pipeline_models::{FrameSpec, Rational};

use crate::{
    error::{FilterError, Result},
    frame::{FrameMut, FrameRef, PlaneMut, PlaneRef},
};

mod convert;
mod crop;
mod deinterlace;
mod scale;
mod subtitles;

pub use convert::{FormatNode, PixelFormatConverter, ScaleConverter, converters};
pub use crop::CropNode;
pub use deinterlace::DeinterlaceNode;
pub use scale::ScaleNode;
pub use subtitles::{SubtitleFeed, SubtitleNode};

impl From<FilterError> for PipelineError {
    fn from(error: FilterError) -> Self {
        let kind = match error {
            FilterError::Unsupported(_) => ErrorKind::Unsupported,
            _ => ErrorKind::Filter,
        };
        Self::from_source(kind, error)
    }
}

/// The planes of a frame in main memory, to read.
///
/// # Errors
///
/// * [`FilterError::PlaneCount`] if the frame is in device memory (see
///   [`VideoFrame::to_cpu`])
pub fn view(frame: &VideoFrame) -> Result<FrameRef<'_>> {
    let planes = (0..frame.spec().format.plane_count())
        .map_while(|index| frame.plane(index))
        .map(|plane| PlaneRef {
            data: plane.data,
            stride: plane.stride,
        })
        .collect::<Vec<_>>();
    FrameRef::new(*frame.spec(), &planes)
}

/// The planes of a frame in main memory, to write. Samples shared with other clones are
/// copied first.
///
/// # Errors
///
/// * [`FilterError::PlaneCount`] if the frame is in device memory (see
///   [`VideoFrame::to_cpu`])
pub fn view_mut(frame: &mut VideoFrame) -> Result<FrameMut<'_>> {
    let spec = *frame.spec();
    let planes = frame.planes_mut().into_iter().flatten();
    FrameMut::new(
        spec,
        planes.map(|plane| PlaneMut {
            data: plane.data,
            stride: plane.stride,
        }),
    )
}

/// A new frame of `spec` that `draw` fills from `source`, shown when `source` is.
fn derive(
    source: &VideoFrame,
    spec: FrameSpec,
    pool: &FramePool,
    draw: impl FnOnce(&FrameRef<'_>, &mut FrameMut<'_>) -> Result<()>,
) -> PipelineResult<VideoFrame> {
    let mut out = pool.frame(spec, Timestamp::zero(Rational::ONE))?;
    // Only a frame in device memory needs a copy of its own to be read.
    let downloaded;
    let source = match source.storage() {
        FrameStorage::Cpu(_) => source,
        FrameStorage::Device(_) => {
            downloaded = source.to_cpu(pool)?;
            &downloaded
        }
    };
    draw(&view(source)?, &mut view_mut(&mut out)?)?;
    out.copy_timing_from(source);
    Ok(out)
}

/// The frame a node of frames was given.
fn frame_of(data: Data) -> PipelineResult<VideoFrame> {
    match data {
        Data::Frame(frame) => Ok(frame),
        Data::Packet(_) => Err(PipelineError::new(
            ErrorKind::Internal,
            "a video filter takes decoded frames",
        )),
    }
}

/// The error of a node given frames before their format.
fn not_negotiated() -> PipelineError {
    PipelineError::new(
        ErrorKind::Internal,
        "a video filter takes frames of a negotiated format",
    )
}
