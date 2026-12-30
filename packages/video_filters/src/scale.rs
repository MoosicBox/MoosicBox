//! Scaling with separable filters in fixed-point arithmetic.
//!
//! A [`Scaler`] computes its filter taps once for a pair of shapes and applies them to any
//! number of frames: each source row is scaled across, then output rows are weighted sums of
//! those. When shrinking, the kernel widens with the ratio, so nothing aliases.

use std::ops::Range;

use moosicbox_video_pipeline_models::{FrameSpec, Rational};

use crate::{
    error::{FilterError, Result},
    frame::{FrameMut, FrameRef, chroma_size, luma_size, max_sample, same_shape},
    rows::{Threads, for_each_run},
};

/// The fraction bits of a tap: 1.0 is `1 << TAP_BITS`.
pub(crate) const TAP_BITS: u32 = 14;
const TAP_ONE: i32 = 1 << TAP_BITS;
/// The bits a full-scale sample takes between the two passes. Two bits below `i16`'s 15
/// leave room for a kernel's overshoot.
const MIDDLE_BITS: u32 = 13;

/// The filter a [`Scaler`] interpolates with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum ScaleKernel {
    /// Linear interpolation (a triangle): soft, never overshoots.
    Bilinear,
    /// Keys' cubic with `a = -0.6`, the sharpness players and transcoders default to.
    #[default]
    Bicubic,
    /// A three-lobed windowed sinc: sharpest, rings a little at hard edges.
    Lanczos,
}

impl ScaleKernel {
    /// How far from its centre the kernel reaches, in samples.
    const fn radius(self) -> f64 {
        match self {
            Self::Bilinear => 1.0,
            Self::Bicubic => 2.0,
            Self::Lanczos => 3.0,
        }
    }

    fn weight(self, x: f64) -> f64 {
        let x = x.abs();
        if x >= self.radius() {
            return 0.0;
        }
        match self {
            Self::Bilinear => 1.0 - x,
            Self::Bicubic => {
                const A: f64 = -0.6;
                if x < 1.0 {
                    ((A + 2.0).mul_add(x, -(A + 3.0)) * x).mul_add(x, 1.0)
                } else {
                    A.mul_add(x, -5.0 * A)
                        .mul_add(x, 8.0 * A)
                        .mul_add(x, -4.0 * A)
                }
            }
            Self::Lanczos => {
                if x < 1e-9 {
                    return 1.0;
                }
                let t = std::f64::consts::PI * x;
                3.0 * t.sin() * (t / 3.0).sin() / (t * t)
            }
        }
    }
}

/// The filter for one axis: for each output position, the first source position and `len`
/// weights that sum to [`TAP_ONE`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Taps {
    len: usize,
    first: Vec<isize>,
    weights: Vec<i16>,
}

impl Taps {
    /// `out` taps moving `from` samples to `to` (both in luma samples, which gives chroma the
    /// same ratio whatever rounding its size has). `offset` is where a sample sits between
    /// its left edge (0) and right edge (1).
    pub fn new(kernel: ScaleKernel, from: usize, to: usize, out: usize, offset: f64) -> Self {
        Self::part(kernel, (from, to), 0..out, offset, 0)
    }

    /// The taps for the output positions `out` only, with source positions counted from
    /// `origin`.
    #[allow(
        clippy::cast_possible_truncation, // positions are small, weights were clamped
        clippy::cast_precision_loss       // frame sizes are far below 2^52
    )]
    pub fn part(
        kernel: ScaleKernel,
        (from, to): (usize, usize),
        out: Range<usize>,
        offset: f64,
        origin: usize,
    ) -> Self {
        let count = out.len();
        let ratio = from as f64 / to as f64;
        let stretch = ratio.max(1.0);
        let reach = kernel.radius() * stretch;

        let rows = out
            .map(|index| {
                let centre = (index as f64 + offset).mul_add(ratio, -offset) - origin as f64;
                let first = (centre - reach).floor() as isize + 1;
                let last = (centre + reach).ceil() as isize - 1;
                let weights = (first..=last)
                    .map(|at| kernel.weight((at as f64 - centre) / stretch))
                    .collect::<Vec<_>>();
                let sum = weights.iter().sum::<f64>();
                let mut fixed = weights
                    .iter()
                    .map(|weight| (weight / sum * f64::from(TAP_ONE)).round() as i32)
                    .collect::<Vec<_>>();
                // Rounding errors go where they matter least, so flat areas stay exact.
                let error = TAP_ONE - fixed.iter().sum::<i32>();
                if let Some(largest) = fixed.iter_mut().max_by_key(|weight| weight.abs()) {
                    *largest += error;
                }
                let skipped = fixed.iter().take_while(|&&weight| weight == 0).count();
                let kept = fixed.iter().rposition(|&weight| weight != 0).unwrap_or(0) + 1;
                (
                    first.saturating_add_unsigned(skipped),
                    fixed[skipped..kept].to_vec(),
                )
            })
            .collect::<Vec<_>>();

        let longest = rows.iter().map(|(_, taps)| taps.len()).max().unwrap_or(1);
        // Whole groups of four vectorise.
        let len = if longest == 1 {
            1
        } else {
            longest.next_multiple_of(4)
        };
        let mut weights = Vec::with_capacity(len * count);
        for (_, taps) in &rows {
            weights.extend(taps.iter().map(|&weight| weight as i16));
            weights.resize(weights.len() + len - taps.len(), 0);
        }
        Self {
            len,
            first: rows.iter().map(|(first, _)| *first).collect(),
            weights,
        }
    }

    /// The first source position and the weights for an output position.
    pub fn at(&self, index: usize) -> (isize, &[i16]) {
        (
            self.first[index],
            &self.weights[index * self.len..][..self.len],
        )
    }

    /// How many samples before the first and after the last source sample the taps touch.
    fn overhang(&self, source: usize) -> (usize, usize) {
        let before = self.first.iter().min().map_or(0, |first| (-first).max(0));
        let end = self.first.iter().max().map_or(0, |first| (*first).max(0));
        (
            usize::try_from(before).unwrap_or(0),
            (usize::try_from(end).unwrap_or(0) + self.len).saturating_sub(source),
        )
    }
}

/// `sum(samples * weights)` for each output sample, with the number of taps known to the
/// compiler.
#[allow(clippy::cast_possible_truncation)] // MIDDLE_BITS leaves room for overshoot
fn filter_across<const N: usize>(
    taps: &Taps,
    before: usize,
    source: &[i16],
    out: &mut [i16],
    shift: u32,
) {
    let round = 1 << (shift - 1);
    let groups = taps.weights.as_chunks::<N>().0;
    for ((out, &first), weights) in out.iter_mut().zip(&taps.first).zip(groups) {
        let Some(samples) = before
            .checked_add_signed(first)
            .and_then(|at| source.get(at..)?.first_chunk::<N>())
        else {
            continue;
        };
        let mut sum = round;
        for (&sample, &weight) in samples.iter().zip(weights) {
            sum += i32::from(sample) * i32::from(weight);
        }
        *out = (sum >> shift) as i16;
    }
}

/// [`filter_across`] for any number of taps.
#[allow(clippy::cast_possible_truncation)] // MIDDLE_BITS leaves room for overshoot
fn filter_across_any(taps: &Taps, before: usize, source: &[i16], out: &mut [i16], shift: u32) {
    let round = 1 << (shift - 1);
    for (index, out) in out.iter_mut().enumerate() {
        let (first, weights) = taps.at(index);
        let at = before.saturating_add_signed(first);
        let sum = source[at..]
            .iter()
            .zip(weights)
            .map(|(&sample, &weight)| i32::from(sample) * i32::from(weight))
            .sum::<i32>();
        *out = ((sum + round) >> shift) as i16;
    }
}

/// Scales the rows of one component, keeping the scaled source rows that the next output row
/// needs again.
struct RowScaler<'a> {
    across: &'a Taps,
    down: &'a Taps,
    source_rows: usize,
    depth: u32,
    max: i32,
    /// A source row, then the same with its edges repeated on both sides.
    loaded: Vec<u16>,
    padded: Vec<i16>,
    before: usize,
    /// Scaled source rows, row `y` in slot `y % len`.
    middle: Vec<(usize, Vec<i16>)>,
    sums: Vec<i32>,
    out: Vec<u16>,
}

impl<'a> RowScaler<'a> {
    fn new(
        (across, down): (&'a Taps, &'a Taps),
        (width, rows): (usize, usize),
        out_width: usize,
        spec: &FrameSpec,
    ) -> Self {
        let (before, after) = across.overhang(width);
        Self {
            across,
            down,
            source_rows: rows,
            depth: u32::from(spec.format.bit_depth()),
            max: i32::from(max_sample(spec.format)),
            loaded: vec![0; width],
            padded: vec![0; before + width + after],
            before,
            middle: vec![(usize::MAX, vec![0; out_width]); down.len],
            sums: vec![0; out_width],
            out: vec![0; out_width],
        }
    }

    /// Makes sure source row `y` is scaled, and returns its slot.
    #[allow(clippy::cast_possible_wrap)] // samples have at most 10 bits
    fn middle_row(&mut self, y: usize, load: &impl Fn(usize, &mut [u16])) -> usize {
        let slot = y % self.middle.len();
        if self.middle[slot].0 == y {
            return slot;
        }
        load(y, &mut self.loaded);
        let width = self.loaded.len();
        for (padded, &sample) in self.padded[self.before..].iter_mut().zip(&self.loaded) {
            *padded = sample as i16;
        }
        let (first, last) = (
            self.padded[self.before],
            self.padded[self.before + width - 1],
        );
        self.padded[..self.before].fill(first);
        self.padded[self.before + width..].fill(last);

        let shift = TAP_BITS + self.depth - MIDDLE_BITS;
        let (tag, out) = &mut self.middle[slot];
        *tag = y;
        let (taps, before, source) = (self.across, self.before, &self.padded[..]);
        match taps.len {
            1 => filter_across::<1>(taps, before, source, out, shift),
            4 => filter_across::<4>(taps, before, source, out, shift),
            8 => filter_across::<8>(taps, before, source, out, shift),
            12 => filter_across::<12>(taps, before, source, out, shift),
            16 => filter_across::<16>(taps, before, source, out, shift),
            _ => filter_across_any(taps, before, source, out, shift),
        }
        slot
    }

    /// Output row `y`, reading source rows with `load`.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0..=max
    fn row(&mut self, y: usize, load: &impl Fn(usize, &mut [u16])) -> &[u16] {
        let shift = TAP_BITS + MIDDLE_BITS - self.depth;
        let (first, weights) = self.down.at(y);
        self.sums.fill(1 << (shift - 1));
        for (tap, &weight) in weights.iter().enumerate() {
            if weight == 0 {
                continue;
            }
            let row = tap.saturating_add_signed(first).min(self.source_rows - 1);
            let slot = self.middle_row(row, load);
            for (sum, &sample) in self.sums.iter_mut().zip(&self.middle[slot].1) {
                *sum += i32::from(sample) * i32::from(weight);
            }
        }
        for (out, &sum) in self.out.iter_mut().zip(&self.sums) {
            *out = (sum >> shift).clamp(0, self.max) as u16;
        }
        &self.out
    }
}

/// The largest shape with square pixels and even sizes that shows a frame of `from` without
/// making it taller, at most `max_width`×`max_height`.
///
/// The height never grows. The width does when the samples are wider than square: a 720×480
/// frame of a 16:9 DVD becomes 854×480, which keeps every line it has. Colour the source
/// leaves unsignalled is resolved for the *source's* height, because what players assume for
/// the smaller frame may differ.
#[must_use]
pub fn fit_square(from: &FrameSpec, max_width: Option<u32>, max_height: Option<u32>) -> FrameSpec {
    // The display size at the source's height, as a fraction: wide / den by height.
    let height = u128::from(from.height.get());
    let wide = u128::from(from.width.get()) * u128::from(from.sample_aspect.num());
    let den = u128::from(from.sample_aspect.den());

    let even_down = |value: u128| (value / 2 * 2).max(2);
    // width(h) = h * wide / (den * height), to the nearest even number.
    let width_at = |out_height: u128| {
        let over = den * height;
        ((out_height * wide + over) / (2 * over) * 2).max(2)
    };

    let mut out_height = even_down(height.min(max_height.map_or(height, u128::from)));
    let mut out_width = width_at(out_height);
    if let Some(max_width) = max_width.map(|width| even_down(u128::from(width)))
        && out_width > max_width
    {
        out_width = max_width;
        // The nearest even height for that width, still no taller than allowed.
        let exact = max_width * den * height;
        out_height = ((exact + wide) / (2 * wide) * 2).clamp(2, out_height);
    }

    let size = |value: u128| {
        u32::try_from(value)
            .ok()
            .and_then(std::num::NonZeroU32::new)
            .unwrap_or(std::num::NonZeroU32::MAX)
    };
    FrameSpec {
        format: from.format,
        width: size(out_width),
        height: size(out_height),
        sample_aspect: Rational::ONE,
        color: from.color.resolved_for_height(from.height.get()),
    }
}

/// Scales frames of one shape to another with precomputed taps.
#[derive(Debug, Clone)]
pub struct Scaler {
    from: FrameSpec,
    to: FrameSpec,
    luma: (Taps, Taps),
    chroma: (Taps, Taps),
}

impl Scaler {
    /// A scaler from frames of `from` to frames of `to`. Any size works, larger ones
    /// included; [`fit_square`] picks one that does not upscale.
    ///
    /// # Errors
    ///
    /// * [`FilterError::Unsupported`] if the pixel formats or ranges differ (convert first or
    ///   after), or a dimension shrinks or grows more than 256 times
    pub fn new(from: FrameSpec, to: FrameSpec, kernel: ScaleKernel) -> Result<Self> {
        Self::check(&from, &to)?;
        let (width, height) = luma_size(&from);
        let (to_width, to_height) = luma_size(&to);
        let (chroma_width, chroma_height) = chroma_size(&to);
        // Subsampled chroma sits on the left luma column, and midway between two luma rows.
        let chroma_offset = if from.format.chroma_shift().0 > 0 {
            0.25
        } else {
            0.5
        };
        Ok(Self {
            from,
            to,
            luma: (
                Taps::new(kernel, width, to_width, to_width, 0.5),
                Taps::new(kernel, height, to_height, to_height, 0.5),
            ),
            chroma: (
                Taps::new(kernel, width, to_width, chroma_width, chroma_offset),
                Taps::new(kernel, height, to_height, chroma_height, 0.5),
            ),
        })
    }

    /// Checks that a scaler from frames of `from` to frames of `to` can be made.
    ///
    /// # Errors
    ///
    /// * [`FilterError::Unsupported`] as [`Scaler::new`] says
    pub fn check(from: &FrameSpec, to: &FrameSpec) -> Result<()> {
        if from.format != to.format || from.color.range != to.color.range {
            return Err(FilterError::Unsupported(format!(
                "scaling does not convert {:?} {:?} to {:?} {:?}",
                from.format, from.color.range, to.format, to.color.range
            )));
        }
        let (width, height) = luma_size(from);
        let (to_width, to_height) = luma_size(to);
        for (from, to) in [(width, to_width), (height, to_height)] {
            // Past this, taps would round to nothing.
            if from.div_ceil(to) > 256 || to.div_ceil(from) > 256 || from.max(to) > 1 << 16 {
                return Err(FilterError::Unsupported(format!(
                    "scaling {from} samples to {to}"
                )));
            }
        }
        Ok(())
    }

    /// The shape of the frames it takes.
    #[must_use]
    pub const fn from(&self) -> &FrameSpec {
        &self.from
    }

    /// The shape of the frames it makes.
    #[must_use]
    pub const fn to(&self) -> &FrameSpec {
        &self.to
    }

    /// Scales `source` into `out`. The result does not depend on `threads`.
    ///
    /// # Errors
    ///
    /// * [`FilterError::Mismatch`] if either frame is not of the shape the scaler was made
    ///   for
    pub fn scale(
        &self,
        source: &FrameRef<'_>,
        out: &mut FrameMut<'_>,
        threads: Threads,
    ) -> Result<()> {
        same_shape(&self.from, source.spec())?;
        same_shape(&self.to, out.spec())?;
        for_each_run(
            out,
            threads,
            |mut rows| {
                let mut scaler = RowScaler::new(
                    (&self.luma.0, &self.luma.1),
                    luma_size(&self.from),
                    luma_size(&self.to).0,
                    &self.from,
                );
                let load = |y: usize, row: &mut [u16]| source.load_luma(y, row);
                for y in rows.range() {
                    rows.store(y, scaler.row(y, &load));
                }
            },
            |mut rows| {
                let new = || {
                    RowScaler::new(
                        (&self.chroma.0, &self.chroma.1),
                        chroma_size(&self.from),
                        chroma_size(&self.to).0,
                        &self.from,
                    )
                };
                let (mut u, mut v) = (new(), new());
                let load_u = |y: usize, row: &mut [u16]| source.load_component(1, y, row);
                let load_v = |y: usize, row: &mut [u16]| source.load_component(2, y, row);
                for y in rows.range() {
                    rows.store(y, u.row(y, &load_u), v.row(y, &load_v));
                }
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use moosicbox_video_pipeline_models::{ColorInfo, PixelFormat};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::frame::Frame;

    const KERNELS: [ScaleKernel; 3] = [
        ScaleKernel::Bilinear,
        ScaleKernel::Bicubic,
        ScaleKernel::Lanczos,
    ];

    fn spec(format: PixelFormat, width: u32, height: u32) -> FrameSpec {
        FrameSpec::new(format, width, height).unwrap()
    }

    fn scaled(source: &Frame, to: FrameSpec, kernel: ScaleKernel) -> Frame {
        let mut out = Frame::new(to);
        Scaler::new(*source.spec(), to, kernel)
            .unwrap()
            .scale(&source.as_frame(), &mut out.as_frame_mut(), Threads::ONE)
            .unwrap();
        out
    }

    fn size(spec: &FrameSpec) -> (u32, u32) {
        (spec.width.get(), spec.height.get())
    }

    #[test]
    fn taps_sum_to_one() {
        for kernel in KERNELS {
            for (from, to) in [(1920, 854), (480, 360), (720, 854), (1080, 2), (3, 700)] {
                let taps = Taps::new(kernel, from, to, to, 0.5);
                for index in 0..to {
                    let sum = taps.at(index).1.iter().map(|&w| i32::from(w)).sum::<i32>();
                    assert_eq!(sum, TAP_ONE, "{kernel:?} {from} to {to}, {index}");
                }
            }
        }
    }

    #[test]
    fn halving_uses_symmetric_taps_and_the_expected_reach() {
        let taps = Taps::new(ScaleKernel::Bilinear, 16, 8, 8, 0.5);
        // Centre between samples 1 and 2 of 0..4: 1/8, 3/8, 3/8, 1/8.
        assert_eq!(taps.at(1), (1, &[2048, 6144, 6144, 2048][..]));
        for kernel in KERNELS {
            let taps = Taps::new(kernel, 64, 32, 32, 0.5);
            let weights = taps.at(10).1.iter().copied().filter(|w| *w != 0);
            let weights = weights.collect::<Vec<_>>();
            let mut mirrored = weights.clone();
            mirrored.reverse();
            assert_eq!(weights, mirrored, "{kernel:?}");
        }
    }

    #[test]
    fn the_same_size_is_an_exact_copy() {
        for format in [
            PixelFormat::Yuv420p,
            PixelFormat::P010,
            PixelFormat::Yuv444p,
        ] {
            let source = Frame::from_fn(spec(format, 31, 17), |c, x, y| {
                u16::try_from((c * 77 + x * 53 + y * 91) % 256).unwrap()
            });
            for kernel in KERNELS {
                assert_eq!(scaled(&source, *source.spec(), kernel), source);
            }
        }
    }

    #[test]
    fn flat_frames_stay_flat_at_every_ratio() {
        for format in [PixelFormat::Nv12, PixelFormat::Yuv422p10] {
            for (width, height) in [(100, 80), (854, 480), (6, 2), (300, 7)] {
                for kernel in KERNELS {
                    let level = |c: usize, _: usize, _: usize| [255, 1, 128][c];
                    let source = Frame::from_fn(spec(format, 320, 240), level);
                    let to = spec(format, width, height);
                    assert!(
                        scaled(&source, to, kernel) == Frame::from_fn(to, level),
                        "{format:?} {width}x{height} {kernel:?}"
                    );
                }
            }
        }
    }

    /// A ramp is reproduced by every kernel, which shows positions are right: luma centred,
    /// chroma on the left column.
    #[test]
    fn ramps_keep_their_positions() {
        let source = Frame::from_fn(spec(PixelFormat::Yuv420p10, 400, 400), |c, x, y| {
            // The value is twice the luma position the sample sits at, plus an offset.
            let x = if c == 0 { x * 2 } else { x * 4 };
            let y = if c == 0 { y * 2 } else { y * 4 + 1 };
            u16::try_from(if c == 2 { y } else { x } + 100).unwrap()
        });
        for kernel in KERNELS {
            let out = scaled(&source, spec(PixelFormat::Yuv420p10, 200, 160), kernel);
            let (luma, u, v) = (out.component(0), out.component(1), out.component(2));
            for x in 20..180 {
                // Output sample x is centred at 2x + 0.5 of the source.
                assert_eq!(usize::from(luma[80 * 200 + x]), x * 4 + 101, "{kernel:?}");
            }
            for x in 10..90 {
                // Chroma x sits on output luma column 2x, at source column 4x + 0.5.
                let error = i32::from(u[40 * 100 + x]) - i32::try_from(x * 8 + 101).unwrap();
                assert!(error.abs() <= 1, "{kernel:?} {error}");
            }
            for y in 10..70 {
                // Chroma row y sits at output row 2y + 0.5, source row (2y + 1) * 2.5 - 0.5.
                let expected = f64::from(u32::try_from((2 * y + 1) * 5 + 99).unwrap());
                let error = f64::from(v[y * 100 + 50]) - expected;
                assert!(error.abs() <= 1.0, "{kernel:?} {error}");
            }
        }
    }

    #[test]
    fn detail_finer_than_the_output_does_not_alias() {
        let source = Frame::from_fn(spec(PixelFormat::Yuv420p, 400, 400), |c, x, y| {
            if c == 0 && (x + y) % 2 == 0 { 235 } else { 16 }
        });
        for kernel in KERNELS {
            let out = scaled(&source, spec(PixelFormat::Yuv420p, 130, 130), kernel);
            let luma = out.component(0);
            for y in 5..125 {
                for x in 5..125 {
                    let error = i32::from(luma[y * 130 + x]) - 125;
                    assert!(error.abs() <= 6, "{kernel:?}: {error} at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn overshoot_is_clamped() {
        let source = Frame::from_fn(spec(PixelFormat::Yuv444p10, 64, 64), |_, x, y| {
            if (x / 8 + y / 8) % 2 == 0 { 1023 } else { 0 }
        });
        let out = scaled(
            &source,
            spec(PixelFormat::Yuv444p10, 150, 150),
            ScaleKernel::Lanczos,
        );
        let luma = out.component(0);
        assert!(luma.contains(&1023) && luma.contains(&0));
        // In the middle of a square the level holds (no wrap-around at the overshoot).
        assert!(luma[9 * 150 + 9] > 950);
    }

    #[test]
    fn threads_do_not_change_the_result() {
        let source = Frame::from_fn(spec(PixelFormat::Nv12, 1280, 720), |c, x, y| {
            u16::try_from((c * 50 + x * y / 7 + x) % 256).unwrap()
        });
        let to = spec(PixelFormat::Nv12, 854, 480);
        let scaler = Scaler::new(*source.spec(), to, ScaleKernel::Lanczos).unwrap();
        let mut out = Frame::new(to);
        let threads = Threads::new(NonZeroUsize::new(4).unwrap());
        scaler
            .scale(&source.as_frame(), &mut out.as_frame_mut(), threads)
            .unwrap();
        assert!(out == scaled(&source, to, ScaleKernel::Lanczos));
    }

    #[test]
    fn fitting_squares_pixels_and_never_upscales() {
        let dvd = |sar: (u32, u32), height| {
            spec(PixelFormat::Yuv420p, 720, height)
                .with_sample_aspect(Rational::new(sar.0, sar.1).unwrap())
        };
        let hd = spec(PixelFormat::Yuv420p, 1920, 1080);
        for (from, max_width, max_height, expected) in [
            (dvd((32, 27), 480), None, None, (854, 480)),
            (dvd((8, 9), 480), None, Some(1080), (640, 480)),
            (dvd((32, 27), 480), None, Some(360), (640, 360)),
            (dvd((64, 45), 576), None, Some(720), (1024, 576)),
            (dvd((10, 11), 480), None, None, (654, 480)),
            (hd, None, None, (1920, 1080)),
            (hd, None, Some(720), (1280, 720)),
            (hd, None, Some(480), (854, 480)),
            (hd, Some(1280), Some(1080), (1280, 720)),
            (hd, Some(1279), None, (1278, 718)),
            (hd, None, Some(481), (854, 480)),
            (spec(PixelFormat::Yuv420p, 101, 51), None, None, (100, 50)),
            (spec(PixelFormat::Yuv420p, 1, 1), None, None, (2, 2)),
            (hd, Some(0), Some(0), (2, 2)),
        ] {
            let fitted = fit_square(&from, max_width, max_height);
            assert_eq!(size(&fitted), expected, "{from:?}");
            assert_eq!(fitted.sample_aspect, Rational::ONE);
        }
    }

    #[test]
    fn fitting_keeps_the_colours_of_the_source() {
        let hd = spec(PixelFormat::Yuv420p, 1920, 1080);
        assert_eq!(fit_square(&hd, None, Some(480)).color, ColorInfo::BT709);
        let ntsc = spec(PixelFormat::Yuv420p, 720, 480);
        assert_eq!(fit_square(&ntsc, None, None).color, ColorInfo::NTSC);
    }

    #[test]
    fn scaling_refuses_what_it_cannot_do() {
        let from = spec(PixelFormat::Yuv420p, 640, 480);
        for to in [
            spec(PixelFormat::Nv12, 320, 240),
            spec(PixelFormat::Yuv420p, 2, 240),
        ] {
            assert!(matches!(
                Scaler::new(from, to, ScaleKernel::Bicubic),
                Err(FilterError::Unsupported(_))
            ));
        }
        let to = spec(PixelFormat::Yuv420p, 320, 240);
        let scaler = Scaler::new(from, to, ScaleKernel::Bicubic).unwrap();
        let wrong = Frame::new(to);
        let mut out = Frame::new(to);
        assert!(matches!(
            scaler.scale(&wrong.as_frame(), &mut out.as_frame_mut(), Threads::ONE),
            Err(FilterError::Mismatch { .. })
        ));
    }
}
