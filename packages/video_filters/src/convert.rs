//! Pixel-format conversion: chroma subsampling, plane layout, bit depth, and range.
//!
//! Chroma is sited as MPEG-2, H.264 and HEVC default to: level with the left luma column
//! and, in 4:2:0, midway between two luma rows. The colour matrix never changes; converting
//! between BT.601 and BT.709 is not something this filter does.
//!
//! 4:2:0 chroma is taken as progressive. Deinterlace first: in an interlaced frame the rows
//! above and below belong to different instants.

use moosicbox_video_pipeline_models::{ColorRange, FrameSpec, MatrixCoefficients, PixelFormat};

use crate::{
    error::{FilterError, Result},
    frame::{FrameMut, FrameRef, chroma_size, luma_size, max_sample},
    rows::{Threads, for_each_run},
};

/// The fraction bits of [`LevelMap::Scale`]'s gain. Outputs stay below 2^11, so products stay
/// below 2^31.
const GAIN_BITS: u32 = 20;

/// How the samples of one component change between two depths and ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LevelMap {
    Same,
    /// More bits, same range: exact.
    Widen(u32),
    /// Fewer bits, same limited range, rounded.
    Narrow {
        shift: u32,
        max: u16,
    },
    /// `(sample - from) * gain + to`, rounded and clamped.
    Scale {
        from: i32,
        gain: i32,
        to: i32,
        max: i32,
    },
}

/// The black (or neutral) level and the extent of a component's code values.
fn levels(format: PixelFormat, range: ColorRange, chroma: bool) -> (i32, i32) {
    let step = 1 << (format.bit_depth() - 8);
    match (range, chroma) {
        (ColorRange::Limited, false) => (16 * step, 219 * step),
        (ColorRange::Limited, true) => (128 * step, 224 * step),
        (ColorRange::Full, false) => (0, i32::from(max_sample(format))),
        (ColorRange::Full, true) => (128 * step, i32::from(max_sample(format))),
    }
}

impl LevelMap {
    pub(crate) fn new(from: &FrameSpec, to: &FrameSpec, chroma: bool) -> Self {
        let (from_depth, to_depth) = (from.format.bit_depth(), to.format.bit_depth());
        if from.color.range == to.color.range {
            if from_depth == to_depth {
                return Self::Same;
            }
            if from.color.range == ColorRange::Limited {
                return if to_depth > from_depth {
                    Self::Widen(u32::from(to_depth - from_depth))
                } else {
                    Self::Narrow {
                        shift: u32::from(from_depth - to_depth),
                        max: max_sample(to.format),
                    }
                };
            }
        }
        let (from_zero, from_extent) = levels(from.format, from.color.range, chroma);
        let (to_zero, to_extent) = levels(to.format, to.color.range, chroma);
        // Rounded to nearest. Below 2^3 * 2^20.
        let gain = ((i64::from(to_extent) << (GAIN_BITS + 1)) / i64::from(from_extent) + 1) / 2;
        Self::Scale {
            from: from_zero,
            gain: i32::try_from(gain).unwrap_or(i32::MAX),
            to: to_zero,
            max: i32::from(max_sample(to.format)),
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0..=max
    pub(crate) fn apply(self, samples: &mut [u16]) {
        match self {
            Self::Same => {}
            Self::Widen(shift) => {
                for sample in samples {
                    *sample <<= shift;
                }
            }
            Self::Narrow { shift, max } => {
                let half = 1 << (shift - 1);
                for sample in samples {
                    *sample = ((*sample + half) >> shift).min(max);
                }
            }
            Self::Scale {
                from,
                gain,
                to,
                max,
            } => {
                let bias = (to << GAIN_BITS) + (1 << (GAIN_BITS - 1));
                for sample in samples {
                    let scaled = ((i32::from(*sample) - from) * gain + bias) >> GAIN_BITS;
                    *sample = scaled.clamp(0, max) as u16;
                }
            }
        }
    }
}

/// How chroma changes along one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resample {
    Same,
    Double,
    Halve,
}

impl Resample {
    const fn new(from: u8, to: u8) -> Self {
        if from == to {
            Self::Same
        } else if from > to {
            Self::Double
        } else {
            Self::Halve
        }
    }
}

/// Doubles a row whose samples sit on every other output column.
fn double_row(source: &[u16], out: &mut [u16]) {
    let last = source.len() - 1;
    for (x, pair) in out.chunks_mut(2).enumerate() {
        let here = source[x.min(last)];
        pair[0] = here;
        if let Some(between) = pair.get_mut(1) {
            *between = (here + source[(x + 1).min(last)] + 1) >> 1;
        }
    }
}

/// Halves a row, keeping samples on the even columns.
fn halve_row(source: &[u16], out: &mut [u16]) {
    let last = source.len() - 1;
    for (x, out) in out.iter_mut().enumerate() {
        let at = (x * 2).min(last);
        let left = source[at.saturating_sub(1)];
        let right = source[(at + 1).min(last)];
        *out = (left + 2 * source[at] + right + 2) >> 2;
    }
}

/// Both chroma components of a row.
struct Pair {
    u: Vec<u16>,
    v: Vec<u16>,
}

impl Pair {
    fn new(width: usize) -> Self {
        Self {
            u: vec![0; width],
            v: vec![0; width],
        }
    }

    fn load(&mut self, frame: &FrameRef<'_>, y: usize) {
        frame.load_chroma(y, &mut self.u, &mut self.v);
    }

    /// `(near * self + other + round) / total`, in both components.
    fn blend(&mut self, other: &Self, near: u16, round: u16, shift: u16) {
        for (row, other) in [(&mut self.u, &other.u), (&mut self.v, &other.v)] {
            for (a, b) in row.iter_mut().zip(other) {
                *a = (*a * near + b + round) >> shift;
            }
        }
    }
}

/// Converts `source` into `out`'s pixel format and range.
///
/// Samples are rounded to nearest and the result does not depend on `threads`. A conversion
/// to a deeper format or finer chroma and back returns the original samples when the range
/// stays the same, except that chroma halved horizontally or vertically is filtered.
///
/// # Errors
///
/// * [`FilterError::Mismatch`] if the frames differ in size
/// * [`FilterError::Unsupported`] if both frames name a colour matrix and they differ
pub fn convert(source: &FrameRef<'_>, out: &mut FrameMut<'_>, threads: Threads) -> Result<()> {
    let (from, to) = (*source.spec(), *out.spec());
    if from.width != to.width || from.height != to.height {
        return Err(FilterError::mismatch(&from, &to));
    }
    let (a, b) = (from.color.matrix, to.color.matrix);
    if a != b && a != MatrixCoefficients::Unspecified && b != MatrixCoefficients::Unspecified {
        return Err(FilterError::Unsupported(format!(
            "converting between the colour matrices {a:?} and {b:?}"
        )));
    }
    if from.format == to.format && from.color.range == to.color.range {
        return out.copy_from(source);
    }

    let luma_map = LevelMap::new(&from, &to, false);
    let chroma_map = LevelMap::new(&from, &to, true);
    let (from_x, from_y) = from.format.chroma_shift();
    let (to_x, to_y) = to.format.chroma_shift();
    let across = Resample::new(from_x, to_x);
    let down = Resample::new(from_y, to_y);
    let (source_width, source_height) = chroma_size(&from);
    let (out_width, _) = chroma_size(&to);

    for_each_run(
        out,
        threads,
        |mut rows| {
            let mut row = vec![0; luma_size(&from).0];
            for y in rows.range() {
                source.load_luma(y, &mut row);
                luma_map.apply(&mut row);
                rows.store(y, &row);
            }
        },
        |mut rows| {
            let mut here = Pair::new(source_width);
            let mut other = Pair::new(source_width);
            let mut wide = Pair::new(out_width);
            let last = source_height - 1;
            for y in rows.range() {
                match down {
                    Resample::Same => here.load(source, y),
                    Resample::Double => {
                        // An output row is a quarter of a chroma row off its nearest one.
                        let near = (y / 2).min(last);
                        let far = if y % 2 == 0 {
                            near.saturating_sub(1)
                        } else {
                            (near + 1).min(last)
                        };
                        here.load(source, near);
                        other.load(source, far);
                        here.blend(&other, 3, 2, 2);
                    }
                    Resample::Halve => {
                        here.load(source, (y * 2).min(last));
                        other.load(source, (y * 2 + 1).min(last));
                        here.blend(&other, 1, 1, 1);
                    }
                }
                let row = match across {
                    Resample::Same => &mut here,
                    Resample::Double => {
                        double_row(&here.u, &mut wide.u);
                        double_row(&here.v, &mut wide.v);
                        &mut wide
                    }
                    Resample::Halve => {
                        halve_row(&here.u, &mut wide.u);
                        halve_row(&here.v, &mut wide.v);
                        &mut wide
                    }
                };
                chroma_map.apply(&mut row.u);
                chroma_map.apply(&mut row.v);
                rows.store(y, &row.u, &row.v);
            }
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use moosicbox_video_pipeline_models::ColorInfo;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::frame::Frame;

    const ALL: [PixelFormat; 8] = [
        PixelFormat::Yuv420p,
        PixelFormat::Yuv422p,
        PixelFormat::Yuv444p,
        PixelFormat::Nv12,
        PixelFormat::Yuv420p10,
        PixelFormat::Yuv422p10,
        PixelFormat::Yuv444p10,
        PixelFormat::P010,
    ];

    fn spec(format: PixelFormat, width: u32, height: u32, range: ColorRange) -> FrameSpec {
        FrameSpec::new(format, width, height)
            .unwrap()
            .with_color(ColorInfo {
                range,
                ..ColorInfo::BT709
            })
    }

    fn limited(format: PixelFormat, width: u32, height: u32) -> FrameSpec {
        spec(format, width, height, ColorRange::Limited)
    }

    fn converted(source: &Frame, to: FrameSpec) -> Frame {
        let mut out = Frame::new(to);
        convert(&source.as_frame(), &mut out.as_frame_mut(), Threads::ONE).unwrap();
        out
    }

    fn noise(component: usize, x: usize, y: usize) -> u16 {
        u16::try_from((component * 7919 + x * 31 + y * 1009 + x * y * 13) % 256).unwrap()
    }

    #[test]
    fn planar_and_semi_planar_hold_the_same_samples() {
        let planar = Frame::from_fn(limited(PixelFormat::Yuv420p, 9, 7), noise);
        let semi = converted(&planar, limited(PixelFormat::Nv12, 9, 7));
        for component in 0..3 {
            assert_eq!(semi.component(component), planar.component(component));
        }
        assert_eq!(converted(&semi, *planar.spec()), planar);
    }

    #[test]
    fn eight_bits_survive_ten() {
        let eight = Frame::from_fn(limited(PixelFormat::Yuv422p, 16, 16), noise);
        let ten = converted(&eight, limited(PixelFormat::Yuv422p10, 16, 16));
        assert_eq!(ten.component(0)[1], eight.component(0)[1] * 4);
        assert_eq!(converted(&ten, *eight.spec()), eight);

        let full = Frame::from_fn(spec(PixelFormat::Nv12, 16, 16, ColorRange::Full), noise);
        let ten = converted(&full, spec(PixelFormat::P010, 16, 16, ColorRange::Full));
        assert_eq!(converted(&ten, *full.spec()), full);
    }

    #[test]
    fn narrowing_rounds_and_clamps() {
        let ten = Frame::from_fn(limited(PixelFormat::Yuv444p10, 4, 1), |_, x, _| {
            [401, 402, 1022, 1023][x]
        });
        let eight = converted(&ten, limited(PixelFormat::Yuv444p, 4, 1));
        assert_eq!(eight.component(0), [100, 101, 255, 255]);
    }

    #[test]
    fn ranges_map_black_white_and_grey() {
        let source = Frame::from_fn(limited(PixelFormat::Yuv444p, 5, 1), |component, x, _| {
            if component == 0 {
                [16, 235, 126, 0, 255][x]
            } else {
                [128, 240, 16, 0, 255][x]
            }
        });
        let full = converted(&source, spec(PixelFormat::Yuv444p, 5, 1, ColorRange::Full));
        assert_eq!(full.component(0), [0, 255, 128, 0, 255]);
        assert_eq!(full.component(1)[0], 128);
        assert_eq!(full.component(1)[1], 255);
        assert!(full.component(1)[2] <= 1);
        let back = converted(&full, *source.spec());
        assert_eq!(back.component(0)[..3], [16, 235, 126]);
        assert_eq!(back.component(1)[..3], [128, 240, 16]);
    }

    /// Every sample value of every depth and range change is the exact value rounded to
    /// nearest.
    #[test]
    fn every_level_is_rounded_to_nearest() {
        let formats = [PixelFormat::Yuv444p, PixelFormat::Yuv444p10];
        let ranges = [ColorRange::Limited, ColorRange::Full];
        for (from_format, to_format) in formats.iter().flat_map(|a| formats.map(|b| (*a, b))) {
            for (from_range, to_range) in ranges.iter().flat_map(|a| ranges.map(|b| (*a, b))) {
                for chroma in [false, true] {
                    let map = LevelMap::new(
                        &spec(from_format, 2, 2, from_range),
                        &spec(to_format, 2, 2, to_range),
                        chroma,
                    );
                    let (zero, extent) = levels(from_format, from_range, chroma);
                    let (out_zero, out_extent) = levels(to_format, to_range, chroma);
                    for value in 0..=max_sample(from_format) {
                        let mut sample = [value];
                        map.apply(&mut sample);
                        let got = i32::from(sample[0]);
                        // got - out_zero = (value - zero) * out_extent / extent, within a half.
                        let error = ((got - out_zero) * extent
                            - (i32::from(value) - zero) * out_extent)
                            * 2;
                        let clamped = (got == 0 && error > 0)
                            || (got == i32::from(max_sample(to_format)) && error < 0);
                        assert!(
                            error.abs() <= extent || clamped,
                            "{from_format:?} {from_range:?} to {to_format:?} {to_range:?}: \
                             {value} became {got}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn chroma_is_interpolated_where_it_sits() {
        // 4:2:0 to 4:4:4: rows a quarter off, columns on the even samples.
        let source = Frame::from_fn(limited(PixelFormat::Yuv420p, 4, 4), |c, x, y| {
            if c == 0 {
                50
            } else {
                u16::try_from(40 + x * 40 + y * 80).unwrap()
            }
        });
        let out = converted(&source, limited(PixelFormat::Yuv444p, 4, 4));
        #[rustfmt::skip]
        let expected = [
            40, 60, 80, 80,
            60, 80, 100, 100,
            100, 120, 140, 140,
            120, 140, 160, 160,
        ];
        assert_eq!(out.component(1), expected);
        assert_eq!(out.component(2), expected);
        // And 4:2:2 only changes columns.
        let source = Frame::from_fn(limited(PixelFormat::Yuv422p, 4, 1), |_, x, _| {
            [10, 20, 0, 0][x]
        });
        let out = converted(&source, limited(PixelFormat::Yuv444p, 4, 1));
        assert_eq!(out.component(1), [10, 15, 20, 20]);
    }

    #[test]
    fn chroma_is_filtered_when_halved() {
        let source = Frame::from_fn(limited(PixelFormat::Yuv444p, 4, 2), |_, x, y| {
            [[0, 40, 80, 120], [20, 60, 100, 140]][y][x]
        });
        let out = converted(&source, limited(PixelFormat::Yuv422p, 4, 2));
        assert_eq!(out.component(1), [10, 80, 30, 100]);
        let out = converted(&source, limited(PixelFormat::Yuv420p, 4, 2));
        assert_eq!(out.component(1), [20, 90]);
        assert_eq!(out.component(0), source.component(0));
    }

    #[test]
    fn flat_frames_stay_flat_between_all_formats_and_sizes() {
        for from in ALL {
            for to in ALL {
                for (width, height) in [(1, 1), (2, 2), (5, 3), (16, 9)] {
                    let step = |format: PixelFormat| 1 << (format.bit_depth() - 8);
                    let source = Frame::from_fn(limited(from, width, height), |c, _, _| {
                        [100, 90, 200][c] * step(from)
                    });
                    let out = converted(&source, limited(to, width, height));
                    let expected = Frame::from_fn(limited(to, width, height), |c, _, _| {
                        [100, 90, 200][c] * step(to)
                    });
                    assert!(out == expected, "{from:?} to {to:?} at {width}x{height}");
                }
            }
        }
    }

    #[test]
    fn threads_do_not_change_the_result() {
        let source = Frame::from_fn(limited(PixelFormat::Yuv420p, 640, 482), noise);
        let to = spec(PixelFormat::Yuv422p10, 640, 482, ColorRange::Full);
        let mut out = Frame::new(to);
        let threads = Threads::new(NonZeroUsize::new(4).unwrap());
        convert(&source.as_frame(), &mut out.as_frame_mut(), threads).unwrap();
        assert!(out == converted(&source, to));
    }

    #[test]
    fn sizes_and_matrices_must_agree() {
        let source = Frame::new(limited(PixelFormat::Yuv420p, 4, 4));
        let mut out = Frame::new(limited(PixelFormat::Yuv420p, 4, 2));
        assert!(matches!(
            convert(&source.as_frame(), &mut out.as_frame_mut(), Threads::ONE),
            Err(FilterError::Mismatch { .. })
        ));
        let ntsc = FrameSpec::new(PixelFormat::Yuv420p, 4, 4)
            .unwrap()
            .with_color(ColorInfo::NTSC);
        let mut out = Frame::new(ntsc);
        assert!(matches!(
            convert(&source.as_frame(), &mut out.as_frame_mut(), Threads::ONE),
            Err(FilterError::Unsupported(_))
        ));
    }
}
