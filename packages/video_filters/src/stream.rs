//! A whole stream made progressive: deinterlaced, inverse telecined, or as it is.
//!
//! A [`FieldFilter`] takes decoded frames in order and gives progressive ones with their
//! times, choosing per frame and per cycle what to do ([`FieldMode`]).

use moosicbox_video_pipeline_models::{FieldInfo, FieldOrder, FrameSpec, Rational, Timestamp};

use crate::{
    deinterlace::{FieldWindow, Instant, deinterlace},
    error::Result,
    fields::{Field, weave},
    frame::{Frame, FrameMut, FrameRef, same_shape},
    rows::Threads,
    telecine::{CYCLE, CadenceTracker, FieldMatch, difference, match_fields},
};

/// A picture a [`FieldFilter`] can hold on to: cheap to clone, readable as planes.
pub trait Picture: Clone {
    /// The picture's planes.
    fn view(&self) -> FrameRef<'_>;
}

impl Picture for std::sync::Arc<Frame> {
    fn view(&self) -> FrameRef<'_> {
        self.as_frame()
    }
}

/// Makes the pictures a [`FieldFilter`] draws.
pub trait PictureMaker<P> {
    /// A picture of `spec` with the planes `draw` writes.
    ///
    /// # Errors
    ///
    /// * If there is no memory for it, or `draw` fails
    fn make(
        &mut self,
        spec: &FrameSpec,
        draw: &mut dyn FnMut(&mut FrameMut<'_>) -> Result<()>,
    ) -> Result<P>;
}

/// Makes plain [`Frame`]s.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameMaker;

impl PictureMaker<std::sync::Arc<Frame>> for FrameMaker {
    fn make(
        &mut self,
        spec: &FrameSpec,
        draw: &mut dyn FnMut(&mut FrameMut<'_>) -> Result<()>,
    ) -> Result<std::sync::Arc<Frame>> {
        let mut frame = Frame::new(*spec);
        draw(&mut frame.as_frame_mut())?;
        Ok(std::sync::Arc::new(frame))
    }
}

/// A picture, when it is shown, and its fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedPicture<P> {
    /// The picture.
    pub picture: P,
    /// When it is first shown.
    pub pts: Timestamp,
    /// How long it is shown, in ticks of `pts`'s time base.
    pub ticks: i64,
    /// Its field structure, as the decoder found it.
    pub field: FieldInfo,
}

impl<P> TimedPicture<P> {
    /// The same time and fields with another picture.
    const fn progressive<Q>(&self, picture: Q) -> TimedPicture<Q> {
        TimedPicture {
            picture,
            pts: self.pts,
            ticks: self.ticks,
            field: FieldInfo::PROGRESSIVE,
        }
    }

    const fn end(&self) -> i64 {
        self.pts.ticks().saturating_add(self.ticks)
    }
}

/// What a [`FieldFilter`] does with frames that hold two fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum FieldMode {
    /// Judge every cycle of five frames: film comes back at 24 frames a second, interlaced
    /// video is deinterlaced, and progressive video passes. The frame rate changes with the
    /// content; times stay right.
    ///
    /// What a cycle is taken for can depend on the cycles before it. Where segments made in
    /// separate runs must match, run a [`ContentDetector`](crate::ContentDetector) over the
    /// title once and use the mode it suggests.
    #[default]
    Auto,
    /// Deinterlace every frame.
    Deinterlace,
    /// Match fields and drop one frame of every five: 29.97 frames a second become 23.976,
    /// evenly spaced. Frames that stay combed are deinterlaced.
    InverseTelecine,
}

/// How many frames deinterlacing makes of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum DeinterlaceRate {
    /// One: 29.97 or 25 frames a second.
    #[default]
    Frame,
    /// One per field: 59.94 or 50 frames a second, as smooth as the source.
    Field,
}

/// How a [`FieldFilter`] works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldOptions {
    /// What to do with frames that hold two fields.
    pub mode: FieldMode,
    /// How many frames deinterlacing makes of one.
    pub rate: DeinterlaceRate,
    /// Whether frames flagged progressive pass as they are, in every mode. Turn it off for
    /// discs that flag telecined film as progressive.
    pub trust_flags: bool,
    /// The field order, for streams that signal it wrong; `None` takes each frame's own (top
    /// first where a frame has none).
    pub order: Option<FieldOrder>,
    /// The frame rate of the source. With it, cycles start at every fifth frame of the
    /// timeline, so that runs started at different places agree once their first cycle is
    /// over. Without it they are counted from where the run starts.
    pub frame_rate: Option<Rational>,
    /// The threads that work on a frame.
    pub threads: Threads,
}

impl Default for FieldOptions {
    fn default() -> Self {
        Self {
            mode: FieldMode::default(),
            rate: DeinterlaceRate::default(),
            trust_flags: true,
            order: None,
            frame_rate: None,
            threads: Threads::default(),
        }
    }
}

/// A frame and its neighbours.
#[derive(Debug, Clone)]
struct Window<P> {
    previous: Option<P>,
    current: TimedPicture<P>,
    next: Option<P>,
}

/// A field-matched frame waiting for its cycle to fill.
#[derive(Debug, Clone)]
struct Matched<P> {
    picture: P,
    /// Where in the cycle it is.
    place: usize,
    /// Whether matching left visible combing.
    combed: bool,
    /// How much it differs from the matched frame before.
    change: u64,
    window: Window<P>,
}

/// Makes a stream progressive.
///
/// Frames come out in order and cover the same time as those that went in. Up to seven
/// frames are held; [`FieldFilter::finish`] gives them back.
#[derive(Debug, Clone)]
pub struct FieldFilter<P> {
    options: FieldOptions,
    /// The frame before the one to work on next.
    previous: Option<P>,
    /// The frame to work on when its successor is known.
    current: Option<TimedPicture<P>>,
    /// The cycle being collected.
    cycle: Vec<Matched<P>>,
    /// The last matched frame, to compare the next one with.
    last_matched: Option<P>,
    cadence: CadenceTracker,
    /// A film frame shown for three fields, waiting for one shown for two.
    long: Option<TimedPicture<P>>,
}

impl<P: Picture> FieldFilter<P> {
    /// A filter at the start of a stream.
    #[must_use]
    pub const fn new(options: FieldOptions) -> Self {
        Self {
            options,
            previous: None,
            current: None,
            cycle: Vec::new(),
            last_matched: None,
            cadence: CadenceTracker::new(),
            long: None,
        }
    }

    /// The filter's options.
    #[must_use]
    pub const fn options(&self) -> &FieldOptions {
        &self.options
    }

    /// Takes the next frame and gives the frames that are ready.
    ///
    /// A frame that does not continue the one before (another shape or time base, or a gap of
    /// more than half a frame) ends the run: everything held comes out first, and the fields
    /// of the two are never mixed.
    ///
    /// # Errors
    ///
    /// * If `maker` cannot make a picture
    pub fn push(
        &mut self,
        frame: TimedPicture<P>,
        maker: &mut impl PictureMaker<P>,
    ) -> Result<Vec<TimedPicture<P>>> {
        let mut out = vec![];
        if let Some(current) = self.current.take() {
            if continues(&current, &frame) {
                let next = Some(frame.picture.clone());
                self.work(current, next, maker, &mut out)?;
            } else {
                self.current = Some(current);
                out = self.finish(maker)?;
            }
        }
        self.current = Some(frame);
        Ok(out)
    }

    /// Gives the frames still held, at the end of the stream. The filter can then start on
    /// another.
    ///
    /// # Errors
    ///
    /// * If `maker` cannot make a picture
    pub fn finish(&mut self, maker: &mut impl PictureMaker<P>) -> Result<Vec<TimedPicture<P>>> {
        let mut out = vec![];
        if let Some(current) = self.current.take() {
            self.work(current, None, maker, &mut out)?;
        }
        self.end_cycle(maker, &mut out)?;
        out.extend(self.long.take());
        self.reset();
        Ok(out)
    }

    /// Forgets everything held (a seek).
    pub fn reset(&mut self) {
        *self = Self::new(self.options);
    }

    fn first_field(&self, info: FieldInfo) -> Field {
        Field::first(self.options.order.unwrap_or(info.order))
    }

    fn work(
        &mut self,
        current: TimedPicture<P>,
        next: Option<P>,
        maker: &mut impl PictureMaker<P>,
        out: &mut Vec<TimedPicture<P>>,
    ) -> Result<()> {
        let window = Window {
            previous: self.previous.replace(current.picture.clone()),
            current,
            next,
        };
        if self.options.trust_flags && !window.current.field.is_interlaced() {
            self.end_cycle(maker, out)?;
            self.last_matched = None;
            self.cadence.reset();
            self.pass_film(window.current, out);
            return Ok(());
        }
        out.extend(self.long.take());
        if self.options.mode == FieldMode::Deinterlace {
            return self.deinterlace(&window, self.options.rate, maker, out);
        }

        let place = self.place_in_cycle(window.current.pts);
        if self.cycle.last().is_some_and(|last| last.place >= place) {
            // A frame is missing, and with it the end of the cycle.
            self.end_cycle(maker, out)?;
        }
        let matched = self.match_frame(window, place, maker)?;
        self.last_matched = Some(matched.picture.clone());
        self.cycle.push(matched);
        if place == CYCLE - 1 {
            self.end_cycle(maker, out)?;
        }
        Ok(())
    }

    /// Where in its cycle a frame shown at `pts` is.
    fn place_in_cycle(&self, pts: Timestamp) -> usize {
        self.options
            .frame_rate
            .and_then(|rate| pts.rescale(rate.inverse()))
            .and_then(|frame| {
                let cycle = i64::try_from(CYCLE).ok()?;
                usize::try_from(frame.ticks().rem_euclid(cycle)).ok()
            })
            .unwrap_or(self.cycle.len())
    }

    /// Passes a progressive frame. A film frame flagged to last three fields shares its time
    /// evenly with the two-field frame after it, so that film plays without judder.
    fn pass_film(&mut self, mut frame: TimedPicture<P>, out: &mut Vec<TimedPicture<P>>) {
        let periods = frame.field.field_periods();
        if let Some(mut long) = self.long.take() {
            if periods == 2 {
                let both = long.ticks.saturating_add(frame.ticks);
                let start = long.pts;
                long.ticks = both / 2;
                if let Some(middle) = start.checked_add_ticks(long.ticks) {
                    frame.pts = middle;
                    frame.ticks = both - long.ticks;
                }
            }
            out.push(long);
        }
        frame.field = FieldInfo::PROGRESSIVE;
        if periods == 2 {
            out.push(frame);
        } else {
            self.long = Some(frame);
        }
    }

    /// Rebuilds the instants of a frame.
    fn deinterlace(
        &self,
        window: &Window<P>,
        rate: DeinterlaceRate,
        maker: &mut impl PictureMaker<P>,
        out: &mut Vec<TimedPicture<P>>,
    ) -> Result<()> {
        let first = self.first_field(window.current.field);
        let view = FieldWindow {
            previous: window.previous.as_ref().map(P::view),
            current: window.current.picture.view(),
            next: window.next.as_ref().map(P::view),
        };
        let mut make = |instant| {
            maker.make(view.current.spec(), &mut |out| {
                deinterlace(&view, first, instant, out, self.options.threads)
            })
        };
        let mut shown = window.current.progressive(make(Instant::First)?);
        if rate == DeinterlaceRate::Frame {
            out.push(shown);
            return Ok(());
        }
        // A repeated first field is shown again after the second one, which keeps the second
        // instant on screen for the rest of the frame.
        let ticks = shown.ticks / i64::from(window.current.field.field_periods());
        let mut second = window.current.progressive(make(Instant::Second)?);
        if let Some(pts) = second.pts.checked_add_ticks(ticks) {
            second.pts = pts;
            second.ticks -= ticks;
            shown.ticks = ticks;
        }
        out.push(shown);
        out.push(second);
        Ok(())
    }

    /// Finds the frame's other field and puts them together.
    fn match_frame(
        &self,
        window: Window<P>,
        place: usize,
        maker: &mut impl PictureMaker<P>,
    ) -> Result<Matched<P>> {
        let threads = self.options.threads;
        let first = self.first_field(window.current.field);
        let current = window.current.picture.view();
        let previous = window.previous.as_ref().map(P::view);
        let next = window.next.as_ref().map(P::view);
        let found = match_fields(first, previous.as_ref(), &current, next.as_ref(), threads)?;
        let other = match found.source {
            FieldMatch::Current => None,
            FieldMatch::Previous => previous.as_ref(),
            FieldMatch::Next => next.as_ref(),
        };
        let picture = match other {
            None => window.current.picture.clone(),
            Some(other) => maker.make(current.spec(), &mut |out| {
                weave(first, &current, other, out, threads)
            })?,
        };
        let change = match &self.last_matched {
            Some(last) => difference(&last.view(), &picture.view(), threads)?,
            None => u64::MAX,
        };
        Ok(Matched {
            picture,
            place,
            combed: found.combing.is_visible(),
            change,
            window,
        })
    }

    /// Decides what the frames collected are, and gives them out.
    fn end_cycle(
        &mut self,
        maker: &mut impl PictureMaker<P>,
        out: &mut Vec<TimedPicture<P>>,
    ) -> Result<()> {
        let cycle = std::mem::take(&mut self.cycle);
        if cycle.is_empty() {
            return Ok(());
        }
        // An edit combs one frame of film; two are interlaced video.
        let combed = cycle.iter().filter(|frame| frame.combed).count();
        let interlaced = self.options.mode == FieldMode::Auto && combed >= 2;
        if interlaced {
            self.cadence.reset();
            for frame in &cycle {
                self.deinterlace(&frame.window, self.options.rate, maker, out)?;
            }
            return Ok(());
        }

        let mut changes = [u64::MAX; CYCLE];
        for frame in &cycle {
            changes[frame.place] = frame.change;
        }
        // A cycle cut short has a repeat only if it can be seen.
        let forced = self.options.mode == FieldMode::InverseTelecine && cycle.len() == CYCLE;
        let dropped = if forced {
            Some(self.cadence.least_missed(&changes))
        } else {
            self.cadence.repeated(&changes)
        }
        .filter(|&place| cycle.len() > 1 && cycle.iter().any(|frame| frame.place == place));

        let from = out.len();
        let start = cycle[0].window.current.pts;
        let end = cycle[cycle.len() - 1].window.current.end();
        for frame in cycle {
            if Some(frame.place) == dropped {
                continue;
            }
            if frame.combed {
                self.deinterlace(&frame.window, DeinterlaceRate::Frame, maker, out)?;
            } else {
                out.push(frame.window.current.progressive(frame.picture));
            }
        }
        if dropped.is_some() {
            spread(&mut out[from..], start, end);
        }
        Ok(())
    }
}

/// Whether `next` is the frame right after `current` in the same stream.
fn continues<P: Picture>(current: &TimedPicture<P>, next: &TimedPicture<P>) -> bool {
    let (base, next_base) = (current.pts.base(), next.pts.base());
    if (base.num(), base.den()) != (next_base.num(), next_base.den())
        || same_shape(current.picture.view().spec(), next.picture.view().spec()).is_err()
    {
        return false;
    }
    let gap = next.pts.ticks().abs_diff(current.end());
    gap <= current.ticks.unsigned_abs() / 2
}

/// Shares the time from `start` to `end` evenly among `frames`.
fn spread<P>(frames: &mut [TimedPicture<P>], start: Timestamp, end: i64) {
    let count = i128::try_from(frames.len()).unwrap_or(1).max(1);
    let total = i128::from(end) - i128::from(start.ticks());
    // Each time is computed from the start, so rounding never adds up.
    let at = |index: usize| {
        let index = i128::try_from(index).unwrap_or(0);
        let ticks = (total * index * 2 + count).div_euclid(count * 2);
        i64::try_from(i128::from(start.ticks()) + ticks).unwrap_or(end)
    };
    for (index, frame) in frames.iter_mut().enumerate() {
        frame.pts = Timestamp::new(at(index), start.base());
        frame.ticks = at(index + 1) - at(index);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use moosicbox_video_pipeline_models::{PixelFormat, Rational};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::test_util::{film, interlaced, telecined};

    type Shown = TimedPicture<Arc<Frame>>;

    const FORMAT: PixelFormat = PixelFormat::Yuv420p;
    const TOP_FIRST: FieldInfo = FieldInfo {
        order: FieldOrder::TopFirst,
        repeat_first_field: false,
    };
    /// One frame of 30000/1001 a second, in ticks of 1/90000 s.
    const TICKS: i64 = 3003;

    fn at(frame: Frame, pts: i64, ticks: i64, field: FieldInfo) -> Shown {
        TimedPicture {
            picture: Arc::new(frame),
            pts: Timestamp::new(pts, Rational::MPEG_CLOCK),
            ticks,
            field,
        }
    }

    /// `count` frames of 29.97 video.
    fn video(count: usize, field: FieldInfo, frame: impl Fn(usize) -> Frame) -> Vec<Shown> {
        (0..count)
            .map(|n| {
                let pts = i64::try_from(n).unwrap() * TICKS;
                at(frame(n), pts, TICKS, field)
            })
            .collect()
    }

    fn run(options: FieldOptions, frames: Vec<Shown>) -> Vec<Shown> {
        let mut filter = FieldFilter::new(options);
        let mut out = vec![];
        for frame in frames {
            out.extend(filter.push(frame, &mut FrameMaker).unwrap());
        }
        out.extend(filter.finish(&mut FrameMaker).unwrap());
        out
    }

    fn mode(mode: FieldMode) -> FieldOptions {
        FieldOptions {
            mode,
            ..FieldOptions::default()
        }
    }

    /// Checks that the frames follow each other without gaps, and gives their start times.
    fn starts(frames: &[Shown]) -> Vec<i64> {
        for pair in frames.windows(2) {
            assert_eq!(pair[0].end(), pair[1].pts.ticks());
        }
        frames.iter().map(|frame| frame.pts.ticks()).collect()
    }

    /// Checks that `frames` are film frames from `first` on, each exactly once.
    fn assert_film(frames: &[Shown], first: usize) {
        for (n, frame) in frames.iter().enumerate() {
            assert!(*frame.picture == film(FORMAT, first + n), "frame {n}");
            assert_eq!(frame.field, FieldInfo::PROGRESSIVE);
        }
    }

    #[test]
    fn telecined_film_comes_back_at_24_frames_a_second() {
        for (first, order) in [
            (Field::Top, FieldOrder::TopFirst),
            (Field::Bottom, FieldOrder::BottomFirst),
        ] {
            for filter in [FieldMode::Auto, FieldMode::InverseTelecine] {
                let field = FieldInfo {
                    order,
                    repeat_first_field: false,
                };
                let frames = video(25, field, |n| telecined(FORMAT, n, first));
                let out = run(mode(filter), frames);
                assert_eq!(out.len(), 20);
                assert_film(&out, 0);
                // 1001/24000 s is 3753.75 ticks: exact at every cycle, never drifting.
                let expected = (0..20)
                    .map(|n| (n * 15015_i64 + 2).div_euclid(4))
                    .collect::<Vec<_>>();
                assert_eq!(starts(&out), expected);
                assert_eq!(out[19].end(), 25 * TICKS);
            }
        }
    }

    #[test]
    fn a_cycle_may_start_anywhere_in_the_pulldown() {
        for offset in 1..5 {
            let frames = video(20, TOP_FIRST, |n| telecined(FORMAT, n + offset, Field::Top));
            let out = run(mode(FieldMode::InverseTelecine), frames);
            assert_eq!(out.len(), 16, "offset {offset}");
            assert_eq!(starts(&out)[4], 5 * TICKS);
            // Past the first cycle, whose first frame may lack the field it starts with,
            // every film frame is there once.
            let film_at = |frame: &Shown| {
                (0..32)
                    .find(|&n| *frame.picture == film(FORMAT, n))
                    .unwrap()
            };
            let first = film_at(&out[4]);
            assert_film(&out[4..], first);
        }
    }

    #[test]
    fn runs_agree_wherever_they_start_when_the_frame_rate_is_known() {
        let options = FieldOptions {
            frame_rate: Rational::new(30_000, 1_001),
            ..mode(FieldMode::InverseTelecine)
        };
        // Matroska's milliseconds, which no whole number of makes a frame.
        let millis = |n: i64| (n * 1001 + 15) / 30;
        let frames = (0..40)
            .map(|n| {
                let start = millis(n);
                let mut frame = at(
                    telecined(FORMAT, usize::try_from(n).unwrap(), Field::Top),
                    0,
                    millis(n + 1) - start,
                    TOP_FIRST,
                );
                frame.pts = Timestamp::new(start, Rational::MILLISECONDS);
                frame
            })
            .collect::<Vec<_>>();
        let whole = run(options, frames.clone());
        assert_eq!(whole.len(), 32);
        assert_film(&whole, 0);
        for start in 1..12 {
            let part = run(options, frames[start..].to_vec());
            // From the second cycle on.
            let boundary = Timestamp::new(
                millis(i64::try_from(start.next_multiple_of(CYCLE)).unwrap()),
                Rational::MILLISECONDS,
            );
            let after = |frames: &[Shown]| {
                let kept = frames.iter().filter(|frame| frame.pts >= boundary);
                kept.cloned().collect::<Vec<_>>()
            };
            assert!(after(&part) == after(&whole), "from frame {start}");
        }
    }

    #[test]
    fn soft_telecine_plays_evenly() {
        // 3, 2, 3, 2 fields a frame, on the 90 kHz clock.
        let mut pts = 0;
        let frames = (0..8)
            .map(|n| {
                let long = n % 2 == 0;
                let ticks = if long { 4505 } else { 3003 };
                let field = FieldInfo {
                    order: FieldOrder::Progressive,
                    repeat_first_field: long,
                };
                let frame = at(film(FORMAT, n), pts, ticks, field);
                pts += ticks;
                frame
            })
            .collect();
        let out = run(mode(FieldMode::Auto), frames);
        assert_film(&out, 0);
        assert_eq!(
            starts(&out),
            [0, 3754, 7508, 11262, 15016, 18770, 22524, 26278]
        );
        assert_eq!(out[7].end(), pts);
    }

    #[test]
    fn interlaced_video_is_deinterlaced_at_either_rate() {
        let frames = || video(10, TOP_FIRST, |n| interlaced(FORMAT, n, Field::Top));
        for filter in [FieldMode::Auto, FieldMode::Deinterlace] {
            let out = run(mode(filter), frames());
            assert_eq!(
                starts(&out),
                (0..10).map(|n| n * TICKS).collect::<Vec<_>>(),
                "{filter:?}"
            );

            let options = FieldOptions {
                rate: DeinterlaceRate::Field,
                ..mode(filter)
            };
            let doubled = run(options, frames());
            assert_eq!(doubled.len(), 20);
            assert_eq!(starts(&doubled)[..4], [0, 1501, 3003, 4504]);
            assert_eq!(doubled[19].end(), 10 * TICKS);
            for (n, frame) in doubled.iter().enumerate() {
                // Each has the field of its own instant.
                let truth = film(FORMAT, n).component(0);
                let luma = frame.picture.component(0);
                for y in (n % 2..96).step_by(2) {
                    assert_eq!(luma[y * 128..][..128], truth[y * 128..][..128]);
                }
                if n % 2 == 0 {
                    assert!(frame.picture == out[n / 2].picture);
                }
            }
        }
    }

    #[test]
    fn progressive_video_passes() {
        // Flagged as such, in every mode; and flagged interlaced, when judged.
        for filter in [
            FieldMode::Auto,
            FieldMode::Deinterlace,
            FieldMode::InverseTelecine,
        ] {
            let out = run(
                mode(filter),
                video(12, FieldInfo::PROGRESSIVE, |n| film(FORMAT, n)),
            );
            assert_eq!(out.len(), 12);
            assert_film(&out, 0);
        }
        let out = run(
            mode(FieldMode::Auto),
            video(12, TOP_FIRST, |n| film(FORMAT, n)),
        );
        assert_eq!(starts(&out), (0..12).map(|n| n * TICKS).collect::<Vec<_>>());
        assert_film(&out, 0);
    }

    #[test]
    fn a_still_scene_keeps_the_cadence() {
        // Two cycles of film, a held frame for three, and film again.
        let held = |n: usize| match n {
            0..10 => telecined(FORMAT, n, Field::Top),
            10..25 => film(FORMAT, 8),
            _ => telecined(FORMAT, n - 15, Field::Top),
        };
        let out = run(mode(FieldMode::Auto), video(35, TOP_FIRST, held));
        assert_eq!(out.len(), 28);
        assert!(
            starts(&out)
                .windows(2)
                .all(|pair| pair[1] - pair[0] <= 3754)
        );
    }

    #[test]
    fn untrusted_flags_are_judged() {
        let options = FieldOptions {
            trust_flags: false,
            ..mode(FieldMode::Auto)
        };
        let frames = video(10, FieldInfo::PROGRESSIVE, |n| {
            telecined(FORMAT, n, Field::Top)
        });
        let out = run(options, frames);
        assert_eq!(out.len(), 8);
        assert_film(&out, 0);
    }

    #[test]
    fn a_wrong_order_can_be_put_right() {
        let options = FieldOptions {
            order: Some(FieldOrder::BottomFirst),
            ..mode(FieldMode::Deinterlace)
        };
        let frames = || video(6, TOP_FIRST, |n| interlaced(FORMAT, n, Field::Bottom));
        let bottom_first = FieldInfo {
            order: FieldOrder::BottomFirst,
            repeat_first_field: false,
        };
        let signalled = video(6, bottom_first, |n| interlaced(FORMAT, n, Field::Bottom));
        let right = run(mode(FieldMode::Deinterlace), signalled);
        assert!(run(options, frames()) == right);
        assert!(run(mode(FieldMode::Deinterlace), frames()) != right);
    }

    #[test]
    fn gaps_and_new_shapes_end_the_run() {
        // The frames after a gap do not see those before it.
        let make = |n| interlaced(FORMAT, n, Field::Top);
        let later = |frames: Vec<Shown>| {
            let moved = frames.into_iter().map(|mut frame| {
                frame.pts = frame.pts.checked_add_ticks(900_000).unwrap();
                frame
            });
            moved.collect::<Vec<_>>()
        };
        let options = mode(FieldMode::Deinterlace);
        let first = video(3, TOP_FIRST, make);
        let second = later(video(4, TOP_FIRST, |n| make(n + 9)));
        let mut both = first.clone();
        both.extend(second.clone());
        let mut expected = run(options, first.clone());
        expected.extend(run(options, second));
        assert!(run(options, both) == expected);

        let small = Frame::new(FrameSpec::new(FORMAT, 32, 32).unwrap());
        let mut mixed = first.clone();
        mixed.push(at(small.clone(), 3 * TICKS, TICKS, TOP_FIRST));
        let out = run(options, mixed);
        assert_eq!(out.len(), 4);
        assert_eq!(*out[3].picture, small);
        assert!(out[..3] == run(options, first)[..]);
    }

    #[test]
    fn a_seek_forgets_what_is_held() {
        let mut filter = FieldFilter::new(mode(FieldMode::Auto));
        for frame in video(4, TOP_FIRST, |n| telecined(FORMAT, n, Field::Top)) {
            assert_eq!(filter.push(frame, &mut FrameMaker).unwrap().len(), 0);
        }
        filter.reset();
        assert_eq!(filter.finish(&mut FrameMaker).unwrap().len(), 0);
    }

    #[test]
    fn a_short_stream_comes_out_whole() {
        for count in 0..5 {
            for filter in [
                FieldMode::Auto,
                FieldMode::Deinterlace,
                FieldMode::InverseTelecine,
            ] {
                let frames = video(count, TOP_FIRST, |n| film(FORMAT, n));
                let out = run(mode(filter), frames);
                assert_eq!(out.len(), count);
                let end = out.last().map_or(0, TimedPicture::end);
                assert_eq!(end, i64::try_from(count).unwrap() * TICKS);
            }
        }
    }

    #[test]
    fn a_failing_maker_fails_the_filter() {
        struct Fails;
        impl PictureMaker<Arc<Frame>> for Fails {
            fn make(
                &mut self,
                _: &FrameSpec,
                _: &mut dyn FnMut(&mut FrameMut<'_>) -> Result<()>,
            ) -> Result<Arc<Frame>> {
                Err(crate::FilterError::Unsupported("no memory".to_owned()))
            }
        }
        let mut filter = FieldFilter::new(mode(FieldMode::Deinterlace));
        let frames = video(2, TOP_FIRST, |n| interlaced(FORMAT, n, Field::Top));
        let results = frames
            .into_iter()
            .map(|frame| filter.push(frame, &mut Fails));
        assert!(results.last().unwrap().is_err());
    }
}
