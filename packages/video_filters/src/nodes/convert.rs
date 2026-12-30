//! Converters for negotiation, and an explicit pixel-format node.

use moosicbox_video_pipeline::{
    ConverterFactory, ConverterRegistry, Data, Emitter, Format, FrameConverter, FramePool,
    FrameStreamSpec, Negotiated, NodeDescriptor, PortKind, Processor, Result, VideoFrame,
    node::frame_stream,
};
use moosicbox_video_pipeline_models::{ColorRange, FrameSpec, PixelFormat};

use super::{derive, frame_of, not_negotiated};
use crate::{
    convert::convert,
    rows::Threads,
    scale::{ScaleKernel, Scaler},
};

/// The converters negotiation needs to give any node the pixel format and size it requires:
/// a [`PixelFormatConverter`] and a bicubic [`ScaleConverter`].
///
/// They treat frames as progressive. Put a [`DeinterlaceNode`](super::DeinterlaceNode) in
/// front of a node that needs interlaced video scaled.
#[must_use]
pub fn converters(threads: Threads) -> ConverterRegistry {
    ConverterRegistry::new()
        .with(PixelFormatConverter { threads })
        .with(ScaleConverter {
            kernel: ScaleKernel::Bicubic,
            threads,
        })
}

/// Makes converters between pixel formats and ranges, at the same size.
#[derive(Debug, Clone, Copy, Default)]
pub struct PixelFormatConverter {
    /// The threads that work on a frame.
    pub threads: Threads,
}

struct Pixels {
    to: FrameSpec,
    threads: Threads,
}

impl FrameConverter for Pixels {
    fn convert(&mut self, frame: &VideoFrame, pool: &FramePool) -> Result<VideoFrame> {
        derive(frame, self.to, pool, |source, out| {
            convert(source, out, self.threads)
        })
    }
}

impl ConverterFactory for PixelFormatConverter {
    fn name(&self) -> &'static str {
        "pixel_format"
    }

    fn supports(&self, from: &FrameSpec, to: &FrameSpec) -> bool {
        // Everything but the format and range stays.
        let mut same = from.with_format(to.format);
        same.color.range = to.color.range;
        same == *to
    }

    fn open(&self, _: &FrameSpec, to: &FrameSpec) -> Result<Box<dyn FrameConverter>> {
        Ok(Box::new(Pixels {
            to: *to,
            threads: self.threads,
        }))
    }
}

/// Makes scalers, which keep the pixel format.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScaleConverter {
    /// The filter to scale with.
    pub kernel: ScaleKernel,
    /// The threads that work on a frame.
    pub threads: Threads,
}

struct Scale {
    scaler: Scaler,
    threads: Threads,
}

impl FrameConverter for Scale {
    fn convert(&mut self, frame: &VideoFrame, pool: &FramePool) -> Result<VideoFrame> {
        derive(frame, *self.scaler.to(), pool, |source, out| {
            self.scaler.scale(source, out, self.threads)
        })
    }
}

impl ConverterFactory for ScaleConverter {
    fn name(&self) -> &'static str {
        "scale"
    }

    fn supports(&self, from: &FrameSpec, to: &FrameSpec) -> bool {
        from.color == to.color && Scaler::check(from, to).is_ok()
    }

    fn open(&self, from: &FrameSpec, to: &FrameSpec) -> Result<Box<dyn FrameConverter>> {
        Ok(Box::new(Scale {
            scaler: Scaler::new(*from, *to, self.kernel)?,
            threads: self.threads,
        }))
    }
}

/// Converts frames to a pixel format, and to a range if asked.
#[derive(Debug, Clone)]
pub struct FormatNode {
    format: PixelFormat,
    range: Option<ColorRange>,
    threads: Threads,
    to: Option<FrameSpec>,
}

impl FormatNode {
    /// Converts to `format`, keeping the range.
    #[must_use]
    pub fn new(format: PixelFormat) -> Self {
        Self {
            format,
            range: None,
            threads: Threads::default(),
            to: None,
        }
    }

    /// Converts to `range` too.
    #[must_use]
    pub const fn with_range(mut self, range: ColorRange) -> Self {
        self.range = Some(range);
        self
    }

    /// Works on a frame with `threads`.
    #[must_use]
    pub const fn with_threads(mut self, threads: Threads) -> Self {
        self.threads = threads;
        self
    }
}

impl Processor for FormatNode {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::processor("pixel_format", PortKind::Frames, PortKind::Frames)
            .with_config("format", &format!("{:?}", self.format))
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        let stream = *frame_stream(input)?;
        let mut frame = stream.frame.with_format(self.format);
        frame.color.range = self.range.unwrap_or(frame.color.range);
        self.to = Some(frame);
        Ok(Negotiated::Output(
            FrameStreamSpec { frame, ..stream }.into(),
        ))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let to = self.to.ok_or_else(not_negotiated)?;
        let frame = frame_of(data)?;
        if *frame.spec() == to {
            return out.emit(frame);
        }
        let converted = derive(&frame, to, out.pool(), |source, out| {
            convert(source, out, self.threads)
        })?;
        out.emit(converted)
    }
}
