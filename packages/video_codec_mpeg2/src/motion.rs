//! Forming predictions from reference pictures (7.6.4): half-sample interpolation and the
//! averaging of two predictions.

/// A plane of a reference picture, or one field of it.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    /// The samples from the first line on.
    pub samples: &'a [u8],
    /// The distance between lines; twice the plane's for a field.
    pub stride: usize,
    pub width: usize,
    /// Lines, of the field for a field.
    pub height: usize,
}

/// The largest block with the extra column and row interpolation reads.
const MAX_EDGE: usize = 17;

/// Predicts the `width`×`height` block (`width` 8 or 16) at the start of `to` from the block of
/// `source` at `x`, `y` in half samples. With `average`, the result is averaged with what `to`
/// already holds, as the second of two predictions.
///
/// Vectors of valid streams stay inside the picture. Others read its edge samples, repeated.
#[allow(clippy::too_many_arguments)] // a kernel's plain geometry
pub fn predict(
    to: &mut [u8],
    to_stride: usize,
    source: Source<'_>,
    x: i32,
    y: i32,
    width: usize,
    height: usize,
    average: bool,
) {
    let half = ((x & 1) != 0, (y & 1) != 0);
    let (left, top) = (x >> 1, y >> 1);
    let columns = width + usize::from(half.0);
    let rows = height + usize::from(half.1);

    let mut edge = [0; MAX_EDGE * MAX_EDGE];
    let inside = usize::try_from(left).ok().zip(usize::try_from(top).ok());
    let (from, from_stride) = match inside {
        Some((left, top)) if left + columns <= source.width && top + rows <= source.height => (
            source
                .samples
                .get(top * source.stride + left..)
                .unwrap_or(&[]),
            source.stride,
        ),
        _ => {
            repeat_edges(&mut edge, source, left, top, columns, rows);
            (edge.as_slice(), MAX_EDGE)
        }
    };

    match (width, average) {
        (16, false) => block::<16, false>(to, to_stride, from, from_stride, height, half),
        (16, true) => block::<16, true>(to, to_stride, from, from_stride, height, half),
        (_, false) => block::<8, false>(to, to_stride, from, from_stride, height, half),
        (_, true) => block::<8, true>(to, to_stride, from, from_stride, height, half),
    }
}

#[cold]
fn repeat_edges(
    edge: &mut [u8; MAX_EDGE * MAX_EDGE],
    source: Source<'_>,
    left: i32,
    top: i32,
    columns: usize,
    rows: usize,
) {
    let clamp = |start: i32, offset: usize, size: usize| {
        i32::try_from(offset)
            .ok()
            .and_then(|offset| usize::try_from(start.saturating_add(offset)).ok())
            .unwrap_or(0)
            .min(size.saturating_sub(1))
    };
    for (row, line) in edge
        .as_chunks_mut::<MAX_EDGE>()
        .0
        .iter_mut()
        .take(rows)
        .enumerate()
    {
        let start = clamp(top, row, source.height) * source.stride;
        for (column, value) in line.iter_mut().take(columns).enumerate() {
            let at = start + clamp(left, column, source.width);
            *value = source.samples.get(at).copied().unwrap_or(0);
        }
    }
}

#[inline]
fn block<const W: usize, const AVERAGE: bool>(
    to: &mut [u8],
    to_stride: usize,
    from: &[u8],
    from_stride: usize,
    height: usize,
    half: (bool, bool),
) {
    let to = to.chunks_mut(to_stride).take(height);
    let below = from.get(from_stride..).unwrap_or(&[]).chunks(from_stride);
    let from = from.chunks(from_stride);
    match half {
        (false, false) => {
            for (to, from) in to.zip(from) {
                line::<W, AVERAGE, 1>(to, [from], |[a]| u16::from(a));
            }
        }
        (true, false) => {
            for (to, from) in to.zip(from) {
                let right = from.get(1..).unwrap_or(&[]);
                line::<W, AVERAGE, 2>(to, [from, right], |[a, b]| mean(a, b));
            }
        }
        (false, true) => {
            for ((to, from), below) in to.zip(from).zip(below) {
                line::<W, AVERAGE, 2>(to, [from, below], |[a, b]| mean(a, b));
            }
        }
        (true, true) => {
            for ((to, from), below) in to.zip(from).zip(below) {
                let right = from.get(1..).unwrap_or(&[]);
                let below_right = below.get(1..).unwrap_or(&[]);
                line::<W, AVERAGE, 4>(to, [from, right, below, below_right], |[a, b, c, d]| {
                    (u16::from(a) + u16::from(b) + u16::from(c) + u16::from(d) + 2) >> 2
                });
            }
        }
    }
}

#[inline]
fn mean(a: u8, b: u8) -> u16 {
    (u16::from(a) + u16::from(b) + 1) >> 1
}

/// Writes the first `W` samples of `to`, each `interpolate`d from the samples at the same place
/// in every line of `from`.
#[inline]
#[allow(clippy::cast_possible_truncation)] // means of bytes are bytes
fn line<const W: usize, const AVERAGE: bool, const N: usize>(
    to: &mut [u8],
    from: [&[u8]; N],
    interpolate: impl Fn([u8; N]) -> u16,
) {
    let mut taps = [const { &[0; W] }; N];
    for (tap, line) in taps.iter_mut().zip(from) {
        let Some(line) = line.first_chunk::<W>() else {
            return;
        };
        *tap = line;
    }
    let Some(to) = to.first_chunk_mut::<W>() else {
        return;
    };
    for (i, to) in to.iter_mut().enumerate() {
        let value = interpolate(core::array::from_fn(|n| taps[n][i])) as u8;
        *to = if AVERAGE {
            mean(*to, value) as u8
        } else {
            value
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const WIDTH: usize = 40;
    const HEIGHT: usize = 36;

    fn plane() -> Vec<u8> {
        (0..WIDTH * HEIGHT)
            .map(|i| u8::try_from(i * i * 7 % 251).unwrap())
            .collect()
    }

    /// The prediction straight from the standard's formulas, one sample at a time.
    fn expected(samples: &[u8], x: i32, y: i32) -> u8 {
        let at = |x: i32, y: i32| {
            let x = usize::try_from(x.clamp(0, 39)).unwrap();
            let y = usize::try_from(y.clamp(0, 35)).unwrap();
            u32::from(samples[y * WIDTH + x])
        };
        let (left, top) = (x >> 1, y >> 1);
        let (right, below) = (left + (x & 1), top + (y & 1));
        let sum = at(left, top) + at(right, top) + at(left, below) + at(right, below);
        u8::try_from((sum + 2) >> 2).unwrap()
    }

    #[test]
    fn half_samples_and_edges_follow_the_standard() {
        let samples = plane();
        let source = Source {
            samples: &samples,
            stride: WIDTH,
            width: WIDTH,
            height: HEIGHT,
        };
        for (width, height) in [(16, 16), (16, 8), (8, 8), (8, 4), (8, 16)] {
            for (x, y) in [
                (0, 0),
                (5, 6),
                (6, 5),
                (9, 11),
                (-9, 3),
                (3, -70),
                (77, 69),
                (47, 39),
                (48, 40),
                (4_000, -4_000),
            ] {
                let mut to = vec![100; 20 * height];
                predict(&mut to, 20, source, x, y, width, height, false);
                let mut averaged = vec![100; 20 * height];
                predict(&mut averaged, 20, source, x, y, width, height, true);
                for (row, column) in (0..height).flat_map(|r| (0..20).map(move |c| (r, c))) {
                    let i = row * 20 + column;
                    if column < width {
                        let x = x + 2 * i32::try_from(column).unwrap();
                        let y = y + 2 * i32::try_from(row).unwrap();
                        let want = expected(&samples, x, y);
                        assert_eq!(to[i], want, "{width}x{height} at {x},{y}");
                        assert_eq!(u16::from(averaged[i]), mean(100, want));
                    } else {
                        assert_eq!((to[i], averaged[i]), (100, 100), "outside the block");
                    }
                }
            }
        }
    }

    #[test]
    fn a_field_is_every_other_line() {
        let samples = plane();
        let bottom = Source {
            samples: &samples[WIDTH..],
            stride: WIDTH * 2,
            width: WIDTH,
            height: HEIGHT / 2,
        };
        let mut to = [0; 64];
        predict(&mut to, 8, bottom, 4, 6, 8, 8, false);
        for row in 0..8 {
            let start = (2 * (3 + row) + 1) * WIDTH + 2;
            assert_eq!(to[row * 8..][..8], samples[start..start + 8]);
        }
    }
}
