//! Cropping as a node.

use moosicbox_video_pipeline::{
    Data, Emitter, Format, FrameStreamSpec, Negotiated, NodeDescriptor, PortKind, Processor,
    Result, node::frame_stream,
};
use moosicbox_video_pipeline_models::FrameSpec;

use super::{derive, frame_of, not_negotiated};
use crate::crop::{CropRect, crop};

/// Cuts a rectangle out of every frame.
#[derive(Debug, Clone)]
pub struct CropNode {
    rect: CropRect,
    to: Option<FrameSpec>,
}

impl CropNode {
    /// Cuts out `rect`. Frames it does not fit fail to negotiate.
    #[must_use]
    pub const fn new(rect: CropRect) -> Self {
        Self { rect, to: None }
    }
}

impl Processor for CropNode {
    fn descriptor(&self) -> NodeDescriptor {
        let CropRect {
            x,
            y,
            width,
            height,
        } = self.rect;
        NodeDescriptor::processor("crop", PortKind::Frames, PortKind::Frames)
            .with_config("rect", &format!("{width}x{height}+{x}+{y}"))
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        let stream = *frame_stream(input)?;
        let frame = self.rect.apply_to(&stream.frame)?;
        self.to = Some(frame);
        Ok(Negotiated::Output(
            FrameStreamSpec { frame, ..stream }.into(),
        ))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let to = self.to.ok_or_else(not_negotiated)?;
        let frame = frame_of(data)?;
        let cropped = derive(&frame, to, out.pool(), |source, out| {
            crop(source, self.rect, out)
        })?;
        out.emit(cropped)
    }
}
