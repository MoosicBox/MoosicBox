//! The parts of inverse telecine: matching fields, and finding the repeated frame.
//!
//! Film at 24 frames a second becomes 60 fields a second by showing its frames for three
//! and two fields in turn. In the resulting video two frames of every five mix fields of
//! two film frames, and one film frame comes back twice. [`match_fields`] finds, for each
//! frame, the field that belongs with its first one, and [`CadenceTracker`] finds the frame
//! of each five that repeats. [`FieldFilter`](crate::FieldFilter) puts them together.

use std::ops::Range;

use moosicbox_video_pipeline_models::PixelFormat;

use crate::{
    error::Result,
    fields::Field,
    frame::{FrameRef, luma_size, same_shape},
    rows::{RowCache, Threads, fold_runs, mirrored},
};

/// The video frames that carry four film frames.
pub const CYCLE: usize = 5;

/// How far a sample must stand out from the rows above and below to count as combed, in
/// 8-bit levels.
const COMB_THRESHOLD: i32 = 9;
/// Combing is counted in blocks this wide and high, overlapping by half.
const COMB_BLOCK: usize = 16;
/// A frame with a block of this many combed samples (of 256) looks combed.
const COMBED_SAMPLES: u32 = 80;

/// Differences between frames are summed in blocks this wide and high, overlapping by half.
const DIFFERENCE_BLOCK: usize = 32;
/// A block that changed by less than this looks unchanged: three 8-bit levels per sample,
/// above what compression does to a repeated frame.
const UNCHANGED: u64 = 3 * (DIFFERENCE_BLOCK * DIFFERENCE_BLOCK) as u64;
/// Below this (half a level per sample) even the most changed frame of a cycle is as good as
/// still.
const STILL: u64 = UNCHANGED / 6;

/// How combed a frame made of two fields looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Combing {
    /// How far samples stand out beyond the threshold, over the whole frame.
    pub energy: u64,
    /// The combed samples in the worst 16×16 block.
    pub worst_block: u32,
}

impl Combing {
    /// Whether combing is visible somewhere.
    #[must_use]
    pub const fn is_visible(self) -> bool {
        self.worst_block > COMBED_SAMPLES
    }
}

/// The cells of half a block that cover `size` samples.
const fn cells(size: usize, block: usize) -> usize {
    size.div_ceil(block / 2)
}

/// The largest sum of a 2×2 group of cells (one block), or of what there is on an axis with
/// a single cell.
fn worst_block<T: Copy + Ord + Default + std::iter::Sum>(grid: &[T], columns: usize) -> T {
    let rows = grid.len() / columns;
    let mut worst = T::default();
    for y in 0..rows.saturating_sub(1).max(1) {
        for x in 0..columns.saturating_sub(1).max(1) {
            let block = (y..rows.min(y + 2))
                .flat_map(|y| (x..columns.min(x + 2)).map(move |x| grid[y * columns + x]))
                .sum::<T>();
            worst = worst.max(block);
        }
    }
    worst
}

const fn depth_step(format: PixelFormat) -> i32 {
    1 << (format.bit_depth() - 8)
}

/// Measures the combing of the frame made of field `field` of `kept` and the other field of
/// `other`, in luma.
///
/// # Errors
///
/// * [`FilterError::Mismatch`](crate::FilterError::Mismatch) if the frames differ in size or
///   format
pub fn combing(
    field: Field,
    kept: &FrameRef<'_>,
    other: &FrameRef<'_>,
    threads: Threads,
) -> Result<Combing> {
    const CELL: usize = COMB_BLOCK / 2;
    same_shape(kept.spec(), other.spec())?;
    let (width, height) = luma_size(kept.spec());
    let columns = cells(width, COMB_BLOCK);
    let threshold = COMB_THRESHOLD * depth_step(kept.spec().format);

    let count = |cell_rows: Range<usize>| {
        let mut cache = RowCache::new(width, 5);
        let mut stands_out = vec![0_i32; width];
        let mut energy = 0;
        let mut grid = vec![0_u32; columns * cell_rows.len()];
        for (cell_row, grid) in cell_rows.zip(grid.chunks_exact_mut(columns)) {
            for y in cell_row * CELL..height.min((cell_row + 1) * CELL) {
                let at = |offset| mirrored(y, offset, height);
                for offset in -2..=2 {
                    cache.ensure(at(offset), |y, row| {
                        let frame = if field.has_row(y) { kept } else { other };
                        frame.load_luma(y, row);
                    });
                }
                let [up2, up, here, down, down2] =
                    [-2, -1, 0, 1, 2].map(|offset| &cache.row(at(offset))[..width]);
                for x in 0..width {
                    let sample = |row: &[u16]| i32::from(row[x]);
                    // Beyond both neighbours, on the same side.
                    let (a, b) = (sample(here) - sample(up), sample(here) - sample(down));
                    let beyond = a.min(b).max(-a.max(b));
                    // And not because the picture has an edge there: the same field's rows
                    // two away agree with this one.
                    let same = sample(up2) + 4 * sample(here) + sample(down2);
                    let across = 3 * (sample(up) + sample(down));
                    let excess = (same - across).abs() - 6 * threshold;
                    stands_out[x] = if beyond > threshold { excess.max(0) } else { 0 };
                }
                for (cell, samples) in grid.iter_mut().zip(stands_out.chunks(CELL)) {
                    let mut count = 0;
                    let mut sum = 0;
                    for &excess in samples {
                        count += u32::from(excess > 0);
                        sum += excess.unsigned_abs();
                    }
                    *cell += count;
                    energy += u64::from(sum);
                }
            }
        }
        (energy, grid)
    };
    let (energy, grid) = fold_runs(
        width * CELL,
        cells(height, COMB_BLOCK),
        threads,
        count,
        |mut total, run| {
            total.0 += run.0;
            total.1.extend(run.1);
            total
        },
    );
    Ok(Combing {
        energy,
        worst_block: worst_block(&grid, columns),
    })
}

/// The frame that has the field belonging with a frame's first field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldMatch {
    /// The frame itself.
    Current,
    /// The frame before: its second field was the same film frame.
    Previous,
    /// The frame after. In a clean 3:2 sequence this happens only when the field order is
    /// signalled the wrong way round.
    Next,
}

/// The best match for a frame's first field, and how it looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Matched {
    /// Where the other field comes from.
    pub source: FieldMatch,
    /// The combing left in the matched frame. If it is visible, the frame is truly
    /// interlaced (or an edit broke the cadence) and wants deinterlacing.
    pub combing: Combing,
}

/// Finds the field that belongs with field `first` of `current`: its own other field, or
/// that of a neighbour. Its own wins unless another is clearly less combed.
///
/// # Errors
///
/// * [`FilterError::Mismatch`](crate::FilterError::Mismatch) if the frames differ in size or
///   format
pub fn match_fields(
    first: Field,
    previous: Option<&FrameRef<'_>>,
    current: &FrameRef<'_>,
    next: Option<&FrameRef<'_>>,
    threads: Threads,
) -> Result<Matched> {
    let mut best = Matched {
        source: FieldMatch::Current,
        combing: combing(first, current, current, threads)?,
    };
    // The field after next is a neighbour only if the order is wrong, so it takes more to
    // believe in it.
    for (frame, source, num, den) in [
        (previous, FieldMatch::Previous, 3, 4),
        (next, FieldMatch::Next, 1, 3),
    ] {
        if best.combing.energy == 0 {
            break;
        }
        if let Some(frame) = frame {
            let combing = combing(first, current, frame, threads)?;
            if combing.energy * den < best.combing.energy * num {
                best = Matched { source, combing };
            }
        }
    }
    Ok(best)
}

/// How much two frames differ, in luma: the largest sum of absolute differences of a 32×32
/// block, in 8-bit levels. Small moving things count as much as large ones.
///
/// # Errors
///
/// * [`FilterError::Mismatch`](crate::FilterError::Mismatch) if the frames differ in size or
///   format
pub fn difference(a: &FrameRef<'_>, b: &FrameRef<'_>, threads: Threads) -> Result<u64> {
    Ok(field_differences(a, b, threads)?.0)
}

/// [`difference`] of the whole frames, of the top fields, and of the bottom fields.
pub(crate) fn field_differences(
    a: &FrameRef<'_>,
    b: &FrameRef<'_>,
    threads: Threads,
) -> Result<(u64, u64, u64)> {
    const CELL: usize = DIFFERENCE_BLOCK / 2;
    same_shape(a.spec(), b.spec())?;
    let (width, height) = luma_size(a.spec());
    let columns = cells(width, DIFFERENCE_BLOCK);
    let step = u64::from(depth_step(a.spec().format).unsigned_abs());

    let sum = |cell_rows: Range<usize>| {
        let (mut row_a, mut row_b) = (vec![0; width], vec![0; width]);
        let mut grids = [0, 1].map(|_| vec![0_u64; columns * cell_rows.len()]);
        for (index, cell_row) in cell_rows.enumerate() {
            for y in cell_row * CELL..height.min((cell_row + 1) * CELL) {
                a.load_luma(y, &mut row_a);
                b.load_luma(y, &mut row_b);
                let grid = &mut grids[y % 2][index * columns..][..columns];
                let runs = row_a.chunks(CELL).zip(row_b.chunks(CELL));
                for (cell, (a, b)) in grid.iter_mut().zip(runs) {
                    let sum = a
                        .iter()
                        .zip(b)
                        .map(|(a, b)| u32::from(a.abs_diff(*b)))
                        .sum::<u32>();
                    *cell += u64::from(sum);
                }
            }
        }
        grids
    };
    let [top, bottom] = fold_runs(
        width * CELL,
        cells(height, DIFFERENCE_BLOCK),
        threads,
        sum,
        |[mut top, mut bottom], [more_top, more_bottom]| {
            top.extend(more_top);
            bottom.extend(more_bottom);
            [top, bottom]
        },
    );
    let both = top.iter().zip(&bottom).map(|(a, b)| a + b);
    let both = both.collect::<Vec<_>>();
    Ok((
        worst_block(&both, columns) / step,
        worst_block(&top, columns) / step,
        worst_block(&bottom, columns) / step,
    ))
}

/// Whether a difference is small enough to be a repeat with compression noise.
pub(crate) const fn is_unchanged(difference: u64) -> bool {
    difference <= UNCHANGED
}

/// Finds the repeated frame in each cycle of [`CYCLE`] matched frames.
///
/// It remembers where the last cycle had it: the cadence keeps its phase until an edit
/// breaks it, which carries still and dark scenes where the repeat cannot be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CadenceTracker {
    phase: Option<usize>,
}

impl CadenceTracker {
    /// A tracker that has seen no cadence.
    #[must_use]
    pub const fn new() -> Self {
        Self { phase: None }
    }

    /// The place in the cycle of the last repeated frame, while the cadence holds.
    #[must_use]
    pub const fn phase(&self) -> Option<usize> {
        self.phase
    }

    /// Forgets the cadence (after a seek, or when interlaced video begins).
    pub const fn reset(&mut self) {
        self.phase = None;
    }

    /// The frame that repeats the one before it, or `None` when the cycle has no repeat.
    /// `changes[n]` is the [`difference`] of frame `n` from the frame before (`u64::MAX`
    /// when there is none).
    pub fn repeated(&mut self, changes: &[u64; CYCLE]) -> Option<usize> {
        let mut order = std::array::from_fn::<_, CYCLE, _>(|index| index);
        order.sort_by_key(|&index| changes[index]);
        let (least, second) = (changes[order[0]], changes[order[1]]);
        if least.saturating_mul(3) <= second && second > STILL && is_unchanged(least) {
            self.phase = Some(order[0]);
        } else if self
            .phase
            .is_some_and(|phase| !is_unchanged(changes[phase]))
        {
            self.phase = None;
        }
        self.phase
    }

    /// The frame to drop when one must be dropped: the repeated one, or else the one that
    /// changes least.
    pub fn least_missed(&mut self, changes: &[u64; CYCLE]) -> usize {
        self.repeated(changes).unwrap_or_else(|| {
            let least = (0..CYCLE).min_by_key(|&index| changes[index]);
            least.unwrap_or(CYCLE - 1)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use moosicbox_video_pipeline_models::FrameSpec;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{
        frame::Frame,
        test_util::{film, telecined},
    };

    #[test]
    fn combing_is_seen_only_between_different_instants() {
        for format in [PixelFormat::Yuv420p, PixelFormat::P010] {
            let (a, b) = (film(format, 0), film(format, 1));
            let score = |a: &Frame, b: &Frame| {
                combing(Field::Top, &a.as_frame(), &b.as_frame(), Threads::ONE).unwrap()
            };
            assert_eq!(score(&a, &a), Combing::default());
            assert!(score(&a, &b).is_visible());
            assert!(score(&b, &a).energy > 0);
        }
    }

    #[test]
    fn one_combed_block_is_enough_and_a_thin_line_is_not() {
        let spec = FrameSpec::new(PixelFormat::Yuv420p, 128, 96).unwrap();
        let flat = Frame::from_fn(spec, |_, _, _| 60);
        let with = |lit: &dyn Fn(usize, usize) -> bool| {
            Frame::from_fn(spec, |c, x, y| if c == 0 && lit(x, y) { 200 } else { 60 })
        };
        let score = |other: &Frame| {
            combing(
                Field::Top,
                &flat.as_frame(),
                &other.as_frame(),
                Threads::ONE,
            )
            .unwrap()
        };
        let square = with(&|x, y| (40..56).contains(&x) && (24..40).contains(&y));
        assert!(score(&square).is_visible());
        let line = with(&|_, y| y == 33);
        assert!(!score(&line).is_visible());
    }

    #[test]
    fn fields_are_matched_through_a_pulldown_cycle() {
        for first in [Field::Top, Field::Bottom] {
            let frames = (0..7)
                .map(|n| telecined(PixelFormat::Yuv420p, n, first))
                .collect::<Vec<_>>();
            // A A | B B | B C | C D | D D: the third and fourth frames start with a field
            // whose partner was in the frame before.
            for n in 1..6 {
                let matched = match_fields(
                    first,
                    Some(&frames[n - 1].as_frame()),
                    &frames[n].as_frame(),
                    Some(&frames[n + 1].as_frame()),
                    Threads::ONE,
                )
                .unwrap();
                let expected = match n % CYCLE {
                    2 | 3 => FieldMatch::Previous,
                    _ => FieldMatch::Current,
                };
                assert_eq!(matched.source, expected, "frame {n}, {first:?} first");
                assert_eq!(matched.combing.energy, 0);
            }
        }
    }

    #[test]
    fn a_wrong_field_order_matches_the_frame_after() {
        let frames = (1..4)
            .map(|n| telecined(PixelFormat::Yuv420p, n, Field::Top))
            .collect::<Vec<_>>();
        let matched = match_fields(
            Field::Bottom,
            Some(&frames[0].as_frame()),
            &frames[1].as_frame(),
            Some(&frames[2].as_frame()),
            Threads::ONE,
        )
        .unwrap();
        assert_eq!(matched.source, FieldMatch::Next);
        assert_eq!(matched.combing.energy, 0);
    }

    #[test]
    fn differences_find_the_worst_block_in_eight_bit_levels() {
        for format in [PixelFormat::Yuv420p, PixelFormat::Yuv420p10] {
            let step = 1 << (format.bit_depth() - 8);
            let spec = FrameSpec::new(format, 128, 96).unwrap();
            let a = Frame::from_fn(spec, |_, _, _| 50 * step);
            let b = Frame::from_fn(spec, |_, x, y| {
                let lit = (40..50).contains(&x) && (40..50).contains(&y);
                (if lit { 60 } else { 50 }) * step
            });
            let (both, top, bottom) =
                field_differences(&a.as_frame(), &b.as_frame(), Threads::ONE).unwrap();
            assert_eq!((both, top, bottom), (1000, 500, 500));
            assert_eq!(
                difference(&a.as_frame(), &a.as_frame(), Threads::ONE),
                Ok(0)
            );
        }
    }

    #[test]
    fn threads_do_not_change_the_measurements() {
        let spec = FrameSpec::new(PixelFormat::Yuv420p, 720, 486).unwrap();
        let noise = |seed: usize| {
            Frame::from_fn(spec, |_, x, y| {
                u16::try_from((x * 31 + y * 17 + x * y / 5 + seed * 101) % 256).unwrap()
            })
        };
        let (a, b) = (noise(0), noise(1));
        let (a, b) = (a.as_frame(), b.as_frame());
        let many = Threads::new(NonZeroUsize::new(4).unwrap());
        assert_eq!(
            combing(Field::Top, &a, &b, many),
            combing(Field::Top, &a, &b, Threads::ONE)
        );
        assert_eq!(
            field_differences(&a, &b, many),
            field_differences(&a, &b, Threads::ONE)
        );
    }

    #[test]
    fn the_cadence_keeps_its_phase_through_still_scenes_and_ends_at_real_change() {
        let mut cadence = CadenceTracker::default();
        assert_eq!(cadence.repeated(&[9000, 8000, 9000, 40, 9000]), Some(3));
        assert_eq!(cadence.repeated(&[0; CYCLE]), Some(3));
        assert_eq!(cadence.repeated(&[900, 800, 850, 870, 900]), Some(3));
        // An edit moves the phase.
        assert_eq!(cadence.repeated(&[60, 8000, 9000, 9000, 9000]), Some(0));
        // Thirty different frames a second.
        assert_eq!(cadence.repeated(&[9000, 8000, 9000, 8800, 9000]), None);
        assert_eq!(cadence.repeated(&[0; CYCLE]), None);
        assert_eq!(cadence.least_missed(&[9000, 8000, 9000, 7000, 9000]), 3);
        assert_eq!(cadence.least_missed(&[u64::MAX; CYCLE]), 0);
    }

    #[test]
    fn frames_of_different_shapes_are_refused() {
        let a = Frame::new(FrameSpec::new(PixelFormat::Yuv420p, 32, 32).unwrap());
        let b = Frame::new(FrameSpec::new(PixelFormat::Yuv420p, 32, 30).unwrap());
        let (a, b) = (a.as_frame(), b.as_frame());
        assert!(combing(Field::Top, &a, &b, Threads::ONE).is_err());
        assert!(difference(&a, &b, Threads::ONE).is_err());
        assert!(match_fields(Field::Top, Some(&b), &a, None, Threads::ONE).is_ok());
    }
}
