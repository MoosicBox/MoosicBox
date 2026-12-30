//! Turns whatever a decoder gives into the same frames in every run (architecture V5).
//!
//! What a field filter makes of a frame depends on those before and after it, and which those
//! are would depend on where a run started. So every segment gets a filter of its own, fed
//! the frames around it: from a fixed time before its start to a fixed time after its end.
//! Its output is then laid on the grid of the output frame rate: one frame for each unit of
//! the segment, repeating or leaving out frames where the source's times are uneven. A
//! segment's frames follow from the title and the plan alone.

use std::{collections::VecDeque, ops::Range};

use moosicbox_transcode_models::{FieldProcessing, SegmentTimeline, UnitGrid};
use moosicbox_video_filters::{FieldFilter, FieldMode, FieldOptions, Threads, TimedPicture};
use moosicbox_video_pipeline::{
    Data, Emitter, ErrorKind, Format, FrameStreamSpec, Negotiated, NodeDescriptor, PortKind,
    Processor, Result, StreamEvent, VideoFrame,
    models::{FieldInfo, FrameSpec, Rational, Timestamp},
    node::frame_stream,
};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use crate::{
    error::node_error,
    picture::{CpuPicture, PooledMaker},
};

/// Whether the segmenter has all the frames it needs, so that reading can stop.
#[derive(Debug, Default)]
pub struct Finished(Mutex<bool>);

impl Finished {
    pub fn set(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
    }

    pub fn is_set(&self) -> bool {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The frames a job makes.
#[derive(Debug, Clone, Copy)]
pub struct FramePlan {
    pub timeline: SegmentTimeline,
    pub fields: FieldProcessing,
    /// The source's frames per second.
    pub source_rate: Rational,
    /// The output's frames per second.
    pub output_rate: Rational,
    /// What the title's frames are like. Its aspect ratio and colour go for all of them: the
    /// container may know better than the decoder, and scaling goes by both.
    pub source: FrameSpec,
}

impl FramePlan {
    pub const fn grid(&self) -> UnitGrid {
        UnitGrid::frames(self.output_rate)
    }

    /// How many source frames a segment's filter sees before the segment, and after it.
    const fn margins(&self) -> (i64, i64) {
        match self.fields {
            // The frame after the end settles which frame is nearest to the last unit.
            FieldProcessing::Progressive => (0, 1),
            // A frame is rebuilt from its neighbours.
            FieldProcessing::Deinterlace => (2, 3),
            // Cycles of five frames are judged by those before them, and matched frames wait
            // for the end of theirs.
            FieldProcessing::InverseTelecine => (15, 8),
        }
    }

    fn shifted(&self, at: Timestamp, frames: i64) -> Option<Timestamp> {
        let period = self.source_rate.inverse();
        // In source frames, rounded once: the same instant in every run.
        at.rescale(period)?.checked_add_ticks(frames)
    }

    /// From when on `segment` needs frames. The last frame at or before it is the first one
    /// needed.
    pub fn window_start(&self, segment: u64) -> Option<Timestamp> {
        self.shifted(self.timeline.start(segment)?, -self.margins().0)
    }

    /// Until when `segment` needs frames.
    fn window_end(&self, segment: u64) -> Option<Timestamp> {
        self.shifted(self.timeline.end(segment)?, self.margins().1)
    }

    fn filter(&self, threads: Threads) -> Option<FieldFilter<CpuPicture>> {
        let mode = match self.fields {
            FieldProcessing::Progressive => return None,
            FieldProcessing::Deinterlace => FieldMode::Deinterlace,
            FieldProcessing::InverseTelecine => FieldMode::InverseTelecine,
        };
        Some(FieldFilter::new(FieldOptions {
            mode,
            frame_rate: Some(self.source_rate),
            threads,
            ..FieldOptions::default()
        }))
    }
}

/// Called before each segment, with its number; whether anybody wants it.
pub type OnSegment = Box<dyn FnMut(u64) -> bool + Send>;

/// The segment being made.
struct Active {
    filter: Option<FieldFilter<CpuPicture>>,
    /// The units still to fill.
    units: Range<u64>,
    /// The latest picture whose unit has come, which the next units show unless a later one
    /// takes them.
    shown: Option<CpuPicture>,
    /// How many of the held frames the filter has.
    fed: usize,
    window_end: Timestamp,
}

/// Decoded frames in, each segment's frames out: one per unit of the output's grid, and
/// timed in them.
pub struct Segmenter {
    plan: FramePlan,
    grid: UnitGrid,
    /// The segment being made, or to make next.
    segment: u64,
    until: u64,
    active: Option<Active>,
    /// The latest frame, whose length the next one tells.
    latest: Option<VideoFrame>,
    /// The frames this segment and the next need, in order.
    held: VecDeque<TimedPicture<CpuPicture>>,
    on_segment: OnSegment,
    finished: Arc<Finished>,
    threads: Threads,
}

impl Segmenter {
    /// Makes the segments `segments`, telling `on_segment` before each and setting `finished`
    /// after the last.
    pub fn new(
        plan: FramePlan,
        segments: Range<u64>,
        on_segment: OnSegment,
        finished: Arc<Finished>,
    ) -> Self {
        Self {
            grid: plan.grid(),
            plan,
            segment: segments.start,
            until: segments.end,
            active: None,
            latest: None,
            held: VecDeque::new(),
            on_segment,
            finished,
            threads: Threads::available(),
        }
    }

    const fn output(&self, frame: &VideoFrame) -> Format {
        Format::Frames(FrameStreamSpec {
            frame: *frame.spec(),
            frame_rate: Some(self.plan.output_rate),
            time_base: self.grid.unit_seconds(),
        })
    }

    /// Holds the latest frame, now that it is known how long it lasts.
    fn hold(&mut self, next: Option<Timestamp>, out: &Emitter<'_>) -> Result<()> {
        let Some(frame) = self.latest.take() else {
            return Ok(());
        };
        let pts = frame.pts();
        let nominal = Timestamp::new(1, self.plan.source_rate.inverse())
            .rescale(pts.base())
            .map_or(1, |period| period.ticks().max(1));
        // A frame shown much longer than one lasts is followed by a gap, not by its neighbour.
        let ticks = next
            .and_then(|next| next.checked_sub(pts))
            .map(Timestamp::ticks)
            .filter(|ticks| *ticks <= nominal.saturating_mul(2))
            .unwrap_or(nominal);
        self.held.push_back(TimedPicture {
            picture: CpuPicture::new(&frame, out.pool())?,
            pts,
            ticks,
            field: frame.field(),
        });
        Ok(())
    }

    /// Makes what can be made of the frames held; all that is left of the job when there are
    /// no more (`ended`).
    fn advance(&mut self, ended: bool, out: &mut Emitter<'_>) -> Result<()> {
        while !self.finished.is_set() {
            let mut active = match self.active.take() {
                Some(active) => active,
                None => match self.begin(ended)? {
                    Some(active) => active,
                    None => return Ok(()),
                },
            };
            let mut whole = ended;
            while let Some(frame) = self.held.get(active.fed) {
                let last = frame.pts >= active.window_end;
                let frame = frame.clone();
                active.fed += 1;
                let pictures = match &mut active.filter {
                    Some(filter) => filter.push(frame, &mut PooledMaker(out.pool()))?,
                    None => vec![frame],
                };
                self.show(&mut active, pictures, out)?;
                if last {
                    whole = true;
                    break;
                }
            }
            if !whole {
                self.active = Some(active);
                return Ok(());
            }
            if let Some(filter) = &mut active.filter {
                let rest = filter.finish(&mut PooledMaker(out.pool()))?;
                self.show(&mut active, rest, out)?;
            }
            self.fill(&mut active, u64::MAX, out)?;
            self.segment += 1;
        }
        Ok(())
    }

    /// Starts the next segment once the frame it starts from is known; `None` until then, and
    /// after the last segment.
    fn begin(&mut self, ended: bool) -> Result<Option<Active>> {
        if self.segment >= self.until {
            self.finished.set();
            return Ok(None);
        }
        let too_long = || node_error(ErrorKind::Internal, "a segment's times do not fit");
        let from = self.plan.window_start(self.segment).ok_or_else(too_long)?;
        while self.held.get(1).is_some_and(|second| second.pts <= from) {
            self.held.pop_front();
        }
        let settled = self.held.back().is_some_and(|last| last.pts > from);
        if !settled && !ended {
            return Ok(None);
        }
        if self.held.is_empty() {
            return Err(node_error(ErrorKind::Decode, "the video has no frames"));
        }
        if !(self.on_segment)(self.segment) {
            self.finished.set();
            return Ok(None);
        }
        Ok(Some(Active {
            filter: self.plan.filter(self.threads),
            units: self
                .plan
                .timeline
                .units(self.segment, self.grid)
                .ok_or_else(too_long)?,
            shown: None,
            fed: 0,
            window_end: self.plan.window_end(self.segment).ok_or_else(too_long)?,
        }))
    }

    /// Takes the pictures ready, giving out the units before each one's.
    fn show(
        &self,
        active: &mut Active,
        pictures: Vec<TimedPicture<CpuPicture>>,
        out: &mut Emitter<'_>,
    ) -> Result<()> {
        for picture in pictures {
            let unit = self
                .grid
                .nearest(picture.pts)
                .ok_or_else(|| node_error(ErrorKind::Decode, "a frame's time does not fit"))?;
            if active.shown.is_some() {
                self.fill(active, u64::try_from(unit).unwrap_or(0), out)?;
            }
            active.shown = Some(picture.picture);
        }
        Ok(())
    }

    /// Gives out the segment's units before `before` with the picture shown.
    fn fill(&self, active: &mut Active, before: u64, out: &mut Emitter<'_>) -> Result<()> {
        let Some(picture) = &active.shown else {
            return Ok(());
        };
        while active.units.start < active.units.end.min(before) {
            let unit = active.units.start;
            active.units.start += 1;
            let mut frame = picture.clone().into_frame();
            let start = self
                .grid
                .start(unit)
                .ok_or_else(|| node_error(ErrorKind::Internal, "a unit's time does not fit"))?;
            frame.set_pts(start);
            frame.set_duration(Some(Timestamp::new(1, start.base())));
            frame.set_field(FieldInfo::PROGRESSIVE);
            frame.set_sample_aspect(self.plan.source.sample_aspect);
            frame.set_color(self.plan.source.color);
            // Does nothing unless the shape has changed.
            out.emit_event(StreamEvent::Format(self.output(&frame)))?;
            out.emit(frame)?;
        }
        Ok(())
    }
}

impl Processor for Segmenter {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::processor("segmenter", PortKind::Frames, PortKind::Frames)
            .with_config("fields", &format!("{:?}", self.plan.fields))
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        Ok(Negotiated::Output(Format::Frames(FrameStreamSpec {
            frame_rate: Some(self.plan.output_rate),
            time_base: self.grid.unit_seconds(),
            ..*frame_stream(input)?
        })))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Frame(frame) = data else {
            return Err(node_error(
                ErrorKind::Internal,
                "a segmenter takes decoded frames",
            ));
        };
        if self.finished.is_set() {
            return Ok(());
        }
        let pts = frame.pts();
        if self.latest.as_ref().is_some_and(|last| pts <= last.pts()) {
            // Time does not go back; a decoder that says so was given broken data.
            return Ok(());
        }
        self.hold(Some(pts), out)?;
        self.latest = Some(frame);
        self.advance(false, out)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::EndOfStream) && !self.finished.is_set() {
            self.hold(None, out)?;
            self.advance(true, out)?;
        }
        out.emit_event(event.clone())
    }
}
