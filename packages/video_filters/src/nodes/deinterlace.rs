//! Deinterlacing and inverse telecine as a node.

use moosicbox_video_pipeline::{
    Data, Emitter, Format, FramePool, FrameStreamSpec, Negotiated, NodeDescriptor, PortKind,
    Processor, Result, StreamEvent, VideoFrame, node::frame_stream,
};
use moosicbox_video_pipeline_models::{FrameSpec, Rational, Timestamp};

use super::{frame_of, view, view_mut};
use crate::{
    error::FilterError,
    frame::{FrameMut, FrameRef},
    stream::{
        DeinterlaceRate, FieldFilter, FieldMode, FieldOptions, Picture, PictureMaker, TimedPicture,
    },
};

/// A frame known to be in main memory. Clones share the samples.
#[derive(Debug, Clone)]
struct CpuFrame(VideoFrame);

impl Picture for CpuFrame {
    fn view(&self) -> FrameRef<'_> {
        view(&self.0).expect("a pooled frame has the planes its shape describes")
    }
}

struct PoolMaker<'a>(&'a FramePool);

impl PictureMaker<CpuFrame> for PoolMaker<'_> {
    fn make(
        &mut self,
        spec: &FrameSpec,
        draw: &mut dyn FnMut(&mut FrameMut<'_>) -> crate::Result<()>,
    ) -> crate::Result<CpuFrame> {
        let mut frame = self
            .0
            .frame(*spec, Timestamp::zero(Rational::ONE))
            .map_err(|error| FilterError::Unsupported(error.message))?;
        draw(&mut view_mut(&mut frame)?)?;
        Ok(CpuFrame(frame))
    }
}

/// Makes a stream progressive, as its [`FieldOptions`] say.
///
/// Without a [`FieldOptions::frame_rate`] the stream's own is used, if it has one. Frames
/// that do not say how long they last take it from the frame rate, or else from the frame
/// after them. Every frame it emits has a duration.
#[derive(Debug)]
pub struct DeinterlaceNode {
    options: FieldOptions,
    filter: FieldFilter<CpuFrame>,
    /// The frame rate of the input, if constant.
    rate: Option<Rational>,
    /// A frame that lasts until the next one, which is not known yet.
    waiting: Option<VideoFrame>,
    /// How long the last frame lasted, in ticks.
    last_ticks: i64,
}

impl DeinterlaceNode {
    /// A node working as `options` say.
    #[must_use]
    pub const fn new(options: FieldOptions) -> Self {
        Self {
            options,
            filter: FieldFilter::new(options),
            rate: None,
            waiting: None,
            last_ticks: 1,
        }
    }

    /// The frame rate of the output, when it is constant.
    fn output_rate(&self) -> Option<Rational> {
        let rate = self.rate?;
        // Frames flagged progressive pass one for one, whatever becomes of the others.
        let mixed = self.options.trust_flags;
        match (self.options.mode, self.options.rate) {
            (FieldMode::Deinterlace, DeinterlaceRate::Frame) => Some(rate),
            (FieldMode::Deinterlace, DeinterlaceRate::Field) if !mixed => {
                rate.checked_mul(Rational::new(2, 1)?)
            }
            (FieldMode::InverseTelecine, _) if !mixed => rate.checked_mul(Rational::new(4, 5)?),
            _ => None,
        }
    }

    /// How long `frame` says it lasts, or how long frames of its rate do.
    fn ticks_of(&self, frame: &VideoFrame) -> Option<i64> {
        let base = frame.pts().base();
        if let Some(duration) = frame.duration() {
            return duration.rescale(base).map(Timestamp::ticks);
        }
        // In fields, of which a frame with a repeated one has three.
        let fields = i64::from(frame.field().field_periods());
        let field = self.rate?.inverse().checked_mul(Rational::new(1, 2)?)?;
        let ticks = Timestamp::new(fields, field).rescale(base)?.ticks();
        Some(ticks)
    }

    fn push(&mut self, frame: &VideoFrame, ticks: i64, out: &mut Emitter<'_>) -> Result<()> {
        self.last_ticks = ticks;
        let pool = out.pool().clone();
        let timed = TimedPicture {
            pts: frame.pts(),
            ticks,
            field: frame.field(),
            picture: CpuFrame(frame.to_cpu(&pool)?),
        };
        let ready = self.filter.push(timed, &mut PoolMaker(&pool))?;
        emit(ready, out)
    }
}

fn emit(frames: Vec<TimedPicture<CpuFrame>>, out: &mut Emitter<'_>) -> Result<()> {
    for timed in frames {
        let CpuFrame(mut frame) = timed.picture;
        frame.set_pts(timed.pts);
        frame.set_duration(Some(Timestamp::new(timed.ticks, timed.pts.base())));
        frame.set_field(timed.field);
        out.emit(frame)?;
    }
    Ok(())
}

impl Processor for DeinterlaceNode {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::processor("deinterlace", PortKind::Frames, PortKind::Frames)
            .with_config("mode", &format!("{:?}", self.options.mode))
            .with_config("rate", &format!("{:?}", self.options.rate))
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        let stream = *frame_stream(input)?;
        self.rate = self.options.frame_rate.or(stream.frame_rate);
        self.filter = FieldFilter::new(FieldOptions {
            frame_rate: self.rate,
            ..self.options
        });
        Ok(Negotiated::Output(
            FrameStreamSpec {
                frame_rate: self.output_rate(),
                ..stream
            }
            .into(),
        ))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let frame = frame_of(data)?;
        if let Some(waiting) = self.waiting.take() {
            let lasted = frame.pts().checked_sub(waiting.pts());
            let ticks = lasted.map_or(self.last_ticks, |lasted| lasted.ticks().max(0));
            self.push(&waiting, ticks, out)?;
        }
        if let Some(ticks) = self.ticks_of(&frame) {
            self.push(&frame, ticks, out)
        } else {
            self.waiting = Some(frame);
            Ok(())
        }
    }

    fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        if let Some(waiting) = self.waiting.take() {
            self.push(&waiting, self.last_ticks, out)?;
        }
        let pool = out.pool().clone();
        let rest = self.filter.finish(&mut PoolMaker(&pool))?;
        emit(rest, out)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::Discontinuity { .. }) {
            self.waiting = None;
            self.filter.reset();
        }
        out.emit_event(event.clone())
    }
}
