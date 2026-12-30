//! Scaling as a node.

use std::num::NonZeroU32;

use moosicbox_video_pipeline::{
    Data, Emitter, Format, FrameStreamSpec, Negotiated, NodeDescriptor, PortKind, Processor,
    Result, node::frame_stream,
};

use super::{derive, frame_of, not_negotiated};
use crate::{
    frame::same_shape,
    rows::Threads,
    scale::{ScaleKernel, Scaler, fit_square},
};

/// Scales frames to square pixels within a largest size, never adding lines (see
/// [`fit_square`]): one rung of a ladder.
#[derive(Debug, Clone)]
pub struct ScaleNode {
    max_width: Option<NonZeroU32>,
    max_height: Option<NonZeroU32>,
    kernel: ScaleKernel,
    threads: Threads,
    scaler: Option<Scaler>,
}

impl ScaleNode {
    /// Scales to square pixels, at most `max_width` wide and `max_height` tall.
    #[must_use]
    pub fn new(max_width: Option<NonZeroU32>, max_height: Option<NonZeroU32>) -> Self {
        Self {
            max_width,
            max_height,
            kernel: ScaleKernel::default(),
            threads: Threads::default(),
            scaler: None,
        }
    }

    /// Scales to square pixels, at most `height` tall.
    #[must_use]
    pub fn to_height(height: NonZeroU32) -> Self {
        Self::new(None, Some(height))
    }

    /// Scales with `kernel`.
    #[must_use]
    pub const fn with_kernel(mut self, kernel: ScaleKernel) -> Self {
        self.kernel = kernel;
        self
    }

    /// Works on a frame with `threads`.
    #[must_use]
    pub const fn with_threads(mut self, threads: Threads) -> Self {
        self.threads = threads;
        self
    }
}

impl Processor for ScaleNode {
    fn descriptor(&self) -> NodeDescriptor {
        let size = |size: Option<NonZeroU32>| size.map_or_else(|| "any".into(), |s| s.to_string());
        NodeDescriptor::processor("scale", PortKind::Frames, PortKind::Frames)
            .with_config("max_width", &size(self.max_width))
            .with_config("max_height", &size(self.max_height))
            .with_config("kernel", &format!("{:?}", self.kernel))
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        let stream = *frame_stream(input)?;
        let frame = fit_square(
            &stream.frame,
            self.max_width.map(NonZeroU32::get),
            self.max_height.map(NonZeroU32::get),
        );
        self.scaler = Some(Scaler::new(stream.frame, frame, self.kernel)?);
        Ok(Negotiated::Output(
            FrameStreamSpec { frame, ..stream }.into(),
        ))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let scaler = self.scaler.as_ref().ok_or_else(not_negotiated)?;
        let mut frame = frame_of(data)?;
        let to = *scaler.to();
        if same_shape(frame.spec(), &to).is_ok() {
            // The samples stay; only what is signalled about them may be filled in.
            frame.set_sample_aspect(to.sample_aspect);
            frame.set_color(to.color);
            return out.emit(frame);
        }
        let resized = derive(&frame, to, out.pool(), |source, out| {
            scaler.scale(source, out, self.threads)
        })?;
        out.emit(resized)
    }
}
