//! Motion-adaptive deinterlacing.
//!
//! The filter keeps the rows of one field and rebuilds the rows between them, the way bwdif
//! does: `yadif`'s temporal and spatial checks decide how far a pixel may move from the
//! average of the fields before and after, and a filter over up to three fields (the
//! coefficients of the BBC's PH-2071 "Weston" deinterlacer) gives its value. Where nothing
//! moves the original rows come back exactly; where something does, the rows are
//! interpolated within the field.

use crate::{
    error::Result,
    fields::Field,
    frame::{FrameMut, FrameRef, chroma_size, luma_size, max_sample, same_shape},
    rows::{RowCache, Threads, for_each_run, mirrored},
};

/// Low-frequency weights of the rows 1 and 3 away in the same field, of [`ONE`].
const LOW: [i32; 2] = [4309, 213];
/// High-frequency weights of the rows 0, 2, and 4 away in the neighbouring fields.
const HIGH: [i32; 3] = [5570, 3801, 1016];
/// Weights of the rows 1 and 3 away when only the same field is used.
const SPATIAL: [i32; 2] = [5077, 981];
/// The fraction bits of the weights (1.0 is 8192 for a pair of rows).
const WEIGHT_BITS: u32 = 13;

/// Which of a frame's two instants to rebuild.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Instant {
    /// When the first field was captured: one output frame per input frame uses this.
    First,
    /// When the second field was captured, half a frame later: doubles the frame rate.
    Second,
}

/// A frame to deinterlace and its neighbours in time.
#[derive(Debug, Clone, Copy)]
pub struct FieldWindow<'a> {
    /// The frame before, if there is one that belongs with this.
    pub previous: Option<FrameRef<'a>>,
    /// The frame to deinterlace.
    pub current: FrameRef<'a>,
    /// The frame after, if there is one that belongs with this.
    pub next: Option<FrameRef<'a>>,
}

/// The rows a rebuilt row is computed from. The letters after a name count rows up (`u`) or
/// down (`d`) from it.
struct Around<'a> {
    /// The kept field of this frame.
    here: [&'a [u16]; 4],
    /// The kept field's rows just above and below, one frame earlier and later.
    earlier: [&'a [u16]; 2],
    later: [&'a [u16]; 2],
    /// The missing field just before and just after: rows 0, -2, +2, -4, +4.
    before: [&'a [u16]; 5],
    after: [&'a [u16]; 5],
}

const HERE: [isize; 4] = [-1, 1, -3, 3];
const BESIDE: [isize; 2] = [-1, 1];
const MISSING: [isize; 5] = [0, -2, 2, -4, 4];

impl Around<'_> {
    /// Rebuilds the row from three fields.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0..=max
    #[allow(clippy::many_single_char_names)] // a pixel's neighbours
    fn adaptive(&self, max: i32, out: &mut [u16]) {
        let width = out.len();
        // Slices of one length let the compiler drop the bounds checks and vectorise.
        let [up, down, up3, down3] = self.here.map(|row| &row[..width]);
        let [earlier_up, earlier_down] = self.earlier.map(|row| &row[..width]);
        let [later_up, later_down] = self.later.map(|row| &row[..width]);
        let [b0, bu2, bd2, bu4, bd4] = self.before.map(|row| &row[..width]);
        let [a0, au2, ad2, au4, ad4] = self.after.map(|row| &row[..width]);
        for x in 0..width {
            let at = |row: &[u16]| i32::from(row[x]);
            let (above, below) = (at(up), at(down));
            let (before, after) = (at(b0), at(a0));
            // What the row would be if nothing moved.
            let still = (before + after) >> 1;

            // How much moved here: between the neighbouring fields, and in this one.
            let change = (before - after).abs();
            let earlier = ((at(earlier_up) - above).abs() + (at(earlier_down) - below).abs()) >> 1;
            let later = ((at(later_up) - above).abs() + (at(later_down) - below).abs()) >> 1;
            let moved = (change >> 1).max(earlier).max(later);

            // Where the neighbouring fields and this one disagree about the vertical shape,
            // allow more.
            let shape_up = ((at(bu2) + at(au2)) >> 1) - above;
            let shape_down = ((at(bd2) + at(ad2)) >> 1) - below;
            let (from_up, from_down) = (still - above, still - below);
            let high = from_down.max(from_up).max(shape_up.min(shape_down));
            let low = from_down.min(from_up).min(shape_up.max(shape_down));
            let allowed = moved.max(low).max(-high);

            let near = above + below;
            let far = at(up3) + at(down3);
            let within = (SPATIAL[0] * near - SPATIAL[1] * far) >> WEIGHT_BITS;
            let detail = HIGH[0] * (before + after)
                - HIGH[1] * (at(bu2) + at(au2) + at(bd2) + at(ad2))
                + HIGH[2] * (at(bu4) + at(au4) + at(bd4) + at(ad4));
            let across = ((detail >> 2) + LOW[0] * near - LOW[1] * far) >> WEIGHT_BITS;
            let value = if (above - below).abs() > change {
                across
            } else {
                within
            };

            // `allowed` is never negative: it is at least `moved`.
            let bounded = value.min(still + allowed).max(still - allowed);
            let value = if moved == 0 { still } else { bounded };
            out[x] = value.clamp(0, max) as u16;
        }
    }

    /// Rebuilds the row from its own field only.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0..=max
    fn spatial(here: [&[u16]; 4], max: i32, out: &mut [u16]) {
        let width = out.len();
        let [up, down, up3, down3] = here.map(|row| &row[..width]);
        for x in 0..width {
            let near = i32::from(up[x]) + i32::from(down[x]);
            let far = i32::from(up3[x]) + i32::from(down3[x]);
            let value = (SPATIAL[0] * near - SPATIAL[1] * far) >> WEIGHT_BITS;
            out[x] = value.clamp(0, max) as u16;
        }
    }
}

/// The row caches of one component of a window.
struct Component<'w, 'a> {
    window: &'w FieldWindow<'a>,
    index: usize,
    rows: usize,
    instant: Instant,
    /// The previous, current, and next frame's rows.
    caches: [RowCache; 3],
    out: Vec<u16>,
    max: i32,
}

impl<'w, 'a> Component<'w, 'a> {
    fn new(
        window: &'w FieldWindow<'a>,
        index: usize,
        (width, rows): (usize, usize),
        instant: Instant,
    ) -> Self {
        Self {
            window,
            index,
            rows,
            instant,
            // A row needs the nine rows around it.
            caches: std::array::from_fn(|_| RowCache::new(width, 9)),
            out: vec![0; width],
            max: i32::from(max_sample(window.current.spec().format)),
        }
    }

    /// Row `y` as it is.
    fn kept(&mut self, y: usize) -> &[u16] {
        self.window
            .current
            .load_component(self.index, y, &mut self.out);
        &self.out
    }

    /// Row `y`, rebuilt.
    fn rebuilt(&mut self, y: usize) -> &[u16] {
        let at = |offset| mirrored(y, offset, self.rows);
        let FieldWindow {
            previous,
            current,
            next,
        } = self.window;
        let component = self.index;
        for offset in HERE {
            self.caches[1].ensure(at(offset), |y, row| {
                current.load_component(component, y, row);
            });
        }
        if previous.is_none() && next.is_none() {
            let here = HERE.map(|offset| self.caches[1].row(at(offset)));
            Around::spatial(here, self.max, &mut self.out);
            return &self.out;
        }

        // At the ends of a stream the frame stands in for its missing neighbour.
        let previous = previous.as_ref().unwrap_or(current);
        let next = next.as_ref().unwrap_or(current);
        // The missing field right before and after the instant.
        let (before, after) = match self.instant {
            Instant::First => (0, 1),
            Instant::Second => (1, 2),
        };
        let frames = [previous, current, next];
        for (cache, offsets) in [
            (0, &BESIDE[..]),
            (2, &BESIDE[..]),
            (before, &MISSING[..]),
            (after, &MISSING[..]),
        ] {
            for &offset in offsets {
                self.caches[cache].ensure(at(offset), |y, row| {
                    frames[cache].load_component(component, y, row);
                });
            }
        }
        let [earlier, here, later] = &self.caches;
        let around = Around {
            here: HERE.map(|offset| here.row(at(offset))),
            earlier: BESIDE.map(|offset| earlier.row(at(offset))),
            later: BESIDE.map(|offset| later.row(at(offset))),
            before: MISSING.map(|offset| self.caches[before].row(at(offset))),
            after: MISSING.map(|offset| self.caches[after].row(at(offset))),
        };
        around.adaptive(self.max, &mut self.out);
        &self.out
    }

    fn row(&mut self, y: usize, kept: Field) -> &[u16] {
        if kept.has_row(y) {
            self.kept(y)
        } else {
            self.rebuilt(y)
        }
    }
}

/// Rebuilds one instant of an interlaced frame as a whole frame.
///
/// `first` is the field the frame shows first. The rows of the field shown at `instant` are
/// copied; the others are rebuilt from the frame and its neighbours, or from the field alone
/// when the window has neither neighbour. The result does not depend on `threads`.
///
/// # Errors
///
/// * [`FilterError::Mismatch`](crate::FilterError::Mismatch) if the frames differ in size or
///   format
pub fn deinterlace(
    window: &FieldWindow<'_>,
    first: Field,
    instant: Instant,
    out: &mut FrameMut<'_>,
    threads: Threads,
) -> Result<()> {
    let spec = *window.current.spec();
    for neighbour in [&window.previous, &window.next].into_iter().flatten() {
        same_shape(&spec, neighbour.spec())?;
    }
    same_shape(&spec, out.spec())?;
    let kept = match instant {
        Instant::First => first,
        Instant::Second => first.other(),
    };
    for_each_run(
        out,
        threads,
        |mut rows| {
            let mut luma = Component::new(window, 0, luma_size(&spec), instant);
            for y in rows.range() {
                rows.store(y, luma.row(y, kept));
            }
        },
        |mut rows| {
            let mut u = Component::new(window, 1, chroma_size(&spec), instant);
            let mut v = Component::new(window, 2, chroma_size(&spec), instant);
            for y in rows.range() {
                rows.store(y, u.row(y, kept), v.row(y, kept));
            }
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{fields::weave, frame::Frame};

    fn spec(format: PixelFormat) -> FrameSpec {
        FrameSpec::new(format, 64, 48).unwrap()
    }

    /// The scene at instant `t` (in fields): a smooth pattern moving sideways.
    fn scene(format: PixelFormat, t: usize) -> Frame {
        let step = 1 << (format.bit_depth() - 8);
        Frame::from_fn(spec(format), |c, x, y| {
            let x = if c == 0 { x } else { x * 2 };
            let phase = (x + 3 * t) % 64;
            let ramp = if phase < 32 { phase } else { 64 - phase };
            u16::try_from((40 + ramp * 4 + y) * step).unwrap()
        })
    }

    /// Frame `n` of the scene shot interlaced, `first` field first.
    fn interlaced(format: PixelFormat, n: usize, first: Field) -> Frame {
        let mut out = Frame::new(spec(format));
        weave(
            first,
            &scene(format, n * 2).as_frame(),
            &scene(format, n * 2 + 1).as_frame(),
            &mut out.as_frame_mut(),
            Threads::ONE,
        )
        .unwrap();
        out
    }

    fn run(
        previous: Option<&Frame>,
        current: &Frame,
        next: Option<&Frame>,
        first: Field,
        instant: Instant,
    ) -> Frame {
        let mut out = Frame::new(*current.spec());
        deinterlace(
            &FieldWindow {
                previous: previous.map(Frame::as_frame),
                current: current.as_frame(),
                next: next.map(Frame::as_frame),
            },
            first,
            instant,
            &mut out.as_frame_mut(),
            Threads::ONE,
        )
        .unwrap();
        out
    }

    fn worst_error(a: &Frame, b: &Frame) -> u16 {
        (0..3)
            .flat_map(|c| a.component(c).into_iter().zip(b.component(c)))
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap()
    }

    #[test]
    fn a_still_picture_comes_back_exactly() {
        for format in [
            PixelFormat::Yuv420p,
            PixelFormat::P010,
            PixelFormat::Yuv422p,
        ] {
            // Hard vertical detail, which interpolating within a field would destroy.
            let still = Frame::from_fn(spec(format), |c, x, y| {
                u16::try_from((c * 31 + x * 67 + y * 113) % 256).unwrap()
            });
            for first in [Field::Top, Field::Bottom] {
                for instant in [Instant::First, Instant::Second] {
                    for (previous, next) in [
                        (Some(&still), Some(&still)),
                        (None, Some(&still)),
                        (Some(&still), None),
                    ] {
                        assert_eq!(run(previous, &still, next, first, instant), still);
                    }
                }
            }
        }
    }

    #[test]
    fn both_instants_of_a_moving_picture_are_rebuilt() {
        for format in [PixelFormat::Yuv420p, PixelFormat::Yuv420p10] {
            for first in [Field::Top, Field::Bottom] {
                let frames = [0, 1, 2].map(|n| interlaced(format, n, first));
                for (instant, t) in [(Instant::First, 2), (Instant::Second, 3)] {
                    let out = run(
                        Some(&frames[0]),
                        &frames[1],
                        Some(&frames[2]),
                        first,
                        instant,
                    );
                    let truth = scene(format, t);
                    let step = 1 << (format.bit_depth() - 8);
                    let error = worst_error(&out, &truth);
                    assert!(
                        error <= 2 * step,
                        "{format:?} {instant:?} {first:?}: {error}"
                    );
                    // The kept field is untouched.
                    let kept = if t == 2 { first } else { first.other() };
                    let (out, truth) = (out.component(0), truth.component(0));
                    for y in (kept.first_row()..48).step_by(2) {
                        assert_eq!(out[y * 64..][..64], truth[y * 64..][..64]);
                    }
                }
            }
        }
    }

    #[test]
    fn a_frame_alone_is_interpolated_within_its_field() {
        let frame = interlaced(PixelFormat::Yuv420p, 1, Field::Top);
        let out = run(None, &frame, None, Field::Top, Instant::First);
        assert!(worst_error(&out, &scene(PixelFormat::Yuv420p, 2)) <= 2);
    }

    #[test]
    fn the_wrong_field_order_is_visibly_worse() {
        let format = PixelFormat::Yuv420p;
        let frames = [0, 1, 2].map(|n| interlaced(format, n, Field::Top));
        let wrong = run(
            Some(&frames[0]),
            &frames[1],
            Some(&frames[2]),
            Field::Bottom,
            Instant::First,
        );
        assert!(worst_error(&wrong, &scene(format, 2)) > 2);
    }

    #[test]
    fn tiny_frames_work() {
        for (width, height) in [(1, 1), (2, 2), (3, 3), (4, 6)] {
            let spec = FrameSpec::new(PixelFormat::Yuv420p, width, height).unwrap();
            let frame = Frame::from_fn(spec, |_, _, _| 99);
            for instant in [Instant::First, Instant::Second] {
                assert_eq!(run(None, &frame, None, Field::Top, instant), frame);
                assert_eq!(
                    run(Some(&frame), &frame, Some(&frame), Field::Top, instant),
                    frame
                );
            }
        }
    }

    #[test]
    fn threads_do_not_change_the_result() {
        let spec = FrameSpec::new(PixelFormat::Nv12, 720, 480).unwrap();
        let frame = |seed: usize| {
            Frame::from_fn(spec, |c, x, y| {
                u16::try_from((c * 7 + (x + seed * 5) * (y + 3) / 11 + seed) % 256).unwrap()
            })
        };
        let [a, b, c] = [0, 1, 2].map(frame);
        let mut out = Frame::new(spec);
        deinterlace(
            &FieldWindow {
                previous: Some(a.as_frame()),
                current: b.as_frame(),
                next: Some(c.as_frame()),
            },
            Field::Top,
            Instant::Second,
            &mut out.as_frame_mut(),
            Threads::new(NonZeroUsize::new(4).unwrap()),
        )
        .unwrap();
        assert!(out == run(Some(&a), &b, Some(&c), Field::Top, Instant::Second));
    }

    #[test]
    fn neighbours_of_another_shape_are_refused() {
        let frame = Frame::new(spec(PixelFormat::Yuv420p));
        let other = Frame::new(spec(PixelFormat::Yuv422p));
        let mut out = frame.clone();
        let window = FieldWindow {
            previous: Some(other.as_frame()),
            current: frame.as_frame(),
            next: None,
        };
        assert!(
            deinterlace(
                &window,
                Field::Top,
                Instant::First,
                &mut out.as_frame_mut(),
                Threads::ONE
            )
            .is_err()
        );
    }
}
