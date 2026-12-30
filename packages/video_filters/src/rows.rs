//! Splitting a frame's rows among threads.
//!
//! Every kernel computes a row from its inputs alone, so how the rows are split never
//! changes the result.

use std::{num::NonZeroUsize, ops::Range};

use moosicbox_video_pipeline_models::PixelFormat;
use switchy_thread::thread;

use crate::frame::{FrameMut, PlaneMut, chroma_size, luma_size, plane_size, store, store_pairs};

/// A thread needs at least this many luma samples to be worth starting.
const MIN_SAMPLES_PER_THREAD: usize = 64 * 1024;

/// How many threads a filter splits a frame's rows among.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Threads(NonZeroUsize);

impl Threads {
    /// The calling thread only.
    pub const ONE: Self = Self(NonZeroUsize::MIN);

    /// At most `count` threads, the calling one included. Small frames use fewer.
    #[must_use]
    pub const fn new(count: NonZeroUsize) -> Self {
        Self(count)
    }

    /// As many threads as the machine runs at once.
    #[must_use]
    pub fn available() -> Self {
        Self(thread::available_parallelism().unwrap_or(NonZeroUsize::MIN))
    }

    /// The most threads used.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0.get()
    }

    /// The threads worth using for a frame of `samples` luma samples and `rows` rows.
    fn for_frame(self, samples: usize, rows: usize) -> usize {
        self.get()
            .min(samples / MIN_SAMPLES_PER_THREAD)
            .min(rows)
            .max(1)
    }
}

impl Default for Threads {
    fn default() -> Self {
        Self::available()
    }
}

/// A run of luma rows to write.
pub struct LumaRows<'a> {
    format: PixelFormat,
    rows: Range<usize>,
    row: usize,
    plane: PlaneMut<'a>,
}

impl LumaRows<'_> {
    /// The rows of the frame this run covers.
    pub fn range(&self) -> Range<usize> {
        self.rows.clone()
    }

    /// The bytes of row `y`.
    pub fn bytes(&mut self, y: usize) -> &mut [u8] {
        &mut self.plane.data[(y - self.rows.start) * self.plane.stride..][..self.row]
    }

    /// Writes row `y`.
    pub fn store(&mut self, y: usize, samples: &[u16]) {
        let format = self.format;
        store(format, samples, self.bytes(y));
    }
}

/// A run of chroma rows to write, both components together.
pub struct ChromaRows<'a> {
    format: PixelFormat,
    rows: Range<usize>,
    row: usize,
    u: PlaneMut<'a>,
    v: PlaneMut<'a>,
}

impl ChromaRows<'_> {
    /// The rows of the chroma planes this run covers.
    pub fn range(&self) -> Range<usize> {
        self.rows.clone()
    }

    /// Writes row `y` of both components.
    pub fn store(&mut self, y: usize, u: &[u16], v: &[u16]) {
        let at = y - self.rows.start;
        let first = &mut self.u.data[at * self.u.stride..][..self.row];
        if self.format.is_semi_planar() {
            store_pairs(self.format, u, v, first);
        } else {
            store(self.format, u, first);
            store(
                self.format,
                v,
                &mut self.v.data[at * self.v.stride..][..self.row],
            );
        }
    }
}

/// Splits `rows` into `parts` runs of nearly the same length.
const fn part(rows: usize, parts: usize, index: usize) -> Range<usize> {
    rows * index / parts..rows * (index + 1) / parts
}

/// Takes the first `rows` rows off `plane`.
fn take_rows<'a>(plane: &mut PlaneMut<'a>, rows: usize) -> PlaneMut<'a> {
    let data = std::mem::take(&mut plane.data);
    // The last row may have no padding after it.
    let at = (rows * plane.stride).min(data.len());
    let (head, tail) = data.split_at_mut(at);
    plane.data = tail;
    PlaneMut {
        data: head,
        stride: plane.stride,
    }
}

/// Calls `luma` and `chroma` for runs of rows that together cover `out`, on up to `threads`
/// threads.
pub fn for_each_run(
    out: &mut FrameMut<'_>,
    threads: Threads,
    luma: impl Fn(LumaRows<'_>) + Sync,
    chroma: impl Fn(ChromaRows<'_>) + Sync,
) {
    let (spec, [mut y, mut u, mut v]) = out.planes();
    let (width, luma_rows) = luma_size(&spec);
    let (_, chroma_rows) = chroma_size(&spec);
    let parts = threads.for_frame(width * luma_rows, luma_rows);
    let format = spec.format;

    let mut runs = (0..parts).map(|index| {
        let rows = part(luma_rows, parts, index);
        let luma_run = LumaRows {
            format,
            row: plane_size(&spec, 0).0,
            plane: take_rows(&mut y, rows.len()),
            rows,
        };
        let rows = part(chroma_rows, parts, index);
        let chroma_run = ChromaRows {
            format,
            row: plane_size(&spec, 1).0,
            u: take_rows(&mut u, rows.len()),
            v: take_rows(&mut v, rows.len()),
            rows,
        };
        (luma_run, chroma_run)
    });
    let run = |(luma_run, chroma_run)| {
        luma(luma_run);
        chroma(chroma_run);
    };
    let run = &run;

    let Some(first) = runs.next() else {
        return;
    };
    if parts == 1 {
        return run(first);
    }
    thread::scope(|scope| {
        for work in runs {
            scope.spawn(move || run(work));
        }
        run(first);
    });
}

/// Adds up `count(rows)` over runs of rows that together cover `0..rows`, on up to `threads`
/// threads. `width` is the samples in a row.
pub fn fold_runs<T: Send>(
    width: usize,
    rows: usize,
    threads: Threads,
    count: impl Fn(Range<usize>) -> T + Sync,
    merge: impl Fn(T, T) -> T,
) -> T {
    let parts = threads.for_frame(width * rows, rows);
    if parts == 1 {
        return count(0..rows);
    }
    let count = &count;
    thread::scope(|scope| {
        let others = (1..parts)
            .map(|index| scope.spawn(move || count(part(rows, parts, index))))
            .collect::<Vec<_>>();
        let mut total = count(part(rows, parts, 0));
        for other in others {
            match other.join() {
                Ok(value) => total = merge(total, value),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        total
    })
}

/// Recently read rows, for kernels whose window slides down a frame.
pub struct RowCache {
    rows: Vec<(usize, Vec<u16>)>,
}

impl RowCache {
    /// Room for rows of `width` samples. Any `span` consecutive rows are held at once.
    pub fn new(width: usize, span: usize) -> Self {
        Self {
            rows: vec![(usize::MAX, vec![0; width]); span],
        }
    }

    /// Reads row `y` with `load` unless it is held already.
    pub fn ensure(&mut self, y: usize, load: impl FnOnce(usize, &mut [u16])) {
        let slot = y % self.rows.len();
        let (held, row) = &mut self.rows[slot];
        if *held != y {
            load(y, row);
            *held = y;
        }
    }

    /// Row `y`, which [`RowCache::ensure`] read before.
    pub fn row(&self, y: usize) -> &[u16] {
        &self.rows[y % self.rows.len()].1
    }
}

/// The row `offset` rows from `y` in a frame of `rows`, mirrored at the top and bottom edges
/// so that it stays in the same field.
#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)] // rows are far below 2^31
pub const fn mirrored(y: usize, offset: isize, rows: usize) -> usize {
    if rows < 2 {
        return 0;
    }
    let period = 2 * (rows as isize - 1);
    let at = (y as isize + offset).rem_euclid(period);
    (if at >= rows as isize { period - at } else { at }) as usize
}

#[cfg(test)]
mod tests {
    use moosicbox_video_pipeline_models::FrameSpec;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::frame::Frame;

    #[test]
    fn small_frames_stay_on_the_calling_thread() {
        let threads = Threads::new(NonZeroUsize::new(8).unwrap());
        assert_eq!(threads.for_frame(720 * 480, 480), 5);
        assert_eq!(threads.for_frame(64 * 64, 64), 1);
        assert_eq!(threads.for_frame(1920 * 1080, 1080), 8);
        assert_eq!(Threads::ONE.for_frame(1920 * 1080, 1080), 1);
    }

    #[test]
    fn runs_cover_every_row_once() {
        for format in [PixelFormat::Yuv420p, PixelFormat::P010] {
            let spec = FrameSpec::new(format, 640, 481).unwrap();
            let mut frame = Frame::new(spec);
            for_each_run(
                &mut frame.as_frame_mut(),
                Threads::new(NonZeroUsize::new(3).unwrap()),
                |mut rows| {
                    for y in rows.range() {
                        rows.store(y, &vec![u16::try_from(y % 251 + 1).unwrap(); 640]);
                    }
                },
                |mut rows| {
                    for y in rows.range() {
                        let value = u16::try_from(y % 251 + 1).unwrap();
                        rows.store(y, &[value; 320], &[value + 1; 320]);
                    }
                },
            );
            let expected = Frame::from_fn(spec, |component, _, y| {
                u16::try_from(y % 251 + 1 + usize::from(component == 2)).unwrap()
            });
            assert!(frame == expected, "{format:?}");
        }
    }

    #[test]
    fn mirrored_rows_stay_in_their_field() {
        assert_eq!(mirrored(0, -1, 10), 1);
        assert_eq!(mirrored(0, -4, 10), 4);
        assert_eq!(mirrored(9, 3, 10), 6);
        assert_eq!(mirrored(5, 2, 10), 7);
        for rows in [2, 3, 5, 480] {
            for y in 0..rows {
                for offset in -4_isize..=4 {
                    let at = mirrored(y, offset, rows);
                    assert!(at < rows);
                    assert_eq!((at + y) % 2, offset.unsigned_abs() % 2);
                }
            }
        }
        assert_eq!(mirrored(0, 3, 1), 0);
    }

    #[test]
    fn folding_covers_every_row_once() {
        let threads = Threads::new(NonZeroUsize::new(4).unwrap());
        let sum = fold_runs(1920, 1080, threads, Iterator::sum::<usize>, |a, b| a + b);
        assert_eq!(sum, 1079 * 1080 / 2);
    }
}
