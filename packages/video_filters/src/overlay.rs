//! Drawing bitmap subtitles (DVD and PGS) onto frames.
//!
//! A subtitle bitmap is a rectangle of palette indices, placed on a canvas the size of the
//! source video. [`SubtitleOverlay`] scales it to the frame it is drawn on, so it can be
//! drawn after scaling: each rung of a ladder gets text sharp at its own size. Pixels are
//! scaled with their opacity multiplied in, so no colour bleeds in from transparent ones.

use std::ops::Range;

use moosicbox_video_pipeline_models::{
    ColorInfo, ColorRange, FrameSpec, MatrixCoefficients, PixelFormat, Timestamp,
};

use crate::{
    convert::LevelMap,
    error::{FilterError, Result},
    frame::{FrameMut, chroma_size, luma_size},
    scale::{ScaleKernel, TAP_BITS, Taps},
};

/// Full opacity: an 8-bit alpha times 255.
const OPAQUE: u32 = 255 * 255;

/// A palette entry: a colour in the video's own matrix, in 8-bit limited range (what PGS
/// palettes hold), and its opacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct OverlayColor {
    /// Luma, 16 to 235.
    pub y: u8,
    /// Blue difference (Cb), 16 to 240.
    pub u: u8,
    /// Red difference (Cr), 16 to 240.
    pub v: u8,
    /// Opacity: 0 is invisible, 255 hides the video.
    pub alpha: u8,
}

impl OverlayColor {
    /// An invisible colour.
    pub const TRANSPARENT: Self = Self {
        y: 16,
        u: 128,
        v: 128,
        alpha: 0,
    };

    /// A full-range RGB colour (how DVD palettes are usually stored) in the YUV matrix of
    /// the video, `matrix`. Unspecified and RGB matrices are taken as BT.601, the DVD one.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped
    pub fn from_rgb([r, g, b]: [u8; 3], alpha: u8, matrix: MatrixCoefficients) -> Self {
        let (red, blue): (f64, f64) = match matrix {
            MatrixCoefficients::Bt709 => (0.2126, 0.0722),
            MatrixCoefficients::Smpte240m => (0.212, 0.087),
            MatrixCoefficients::Bt2020Ncl | MatrixCoefficients::Bt2020Cl => (0.2627, 0.0593),
            MatrixCoefficients::Fcc => (0.30, 0.11),
            MatrixCoefficients::Rgb
            | MatrixCoefficients::Unspecified
            | MatrixCoefficients::Bt470Bg
            | MatrixCoefficients::Smpte170m => (0.299, 0.114),
        };
        let [r, g, b] = [r, g, b].map(|level| f64::from(level) / 255.0);
        let luma = blue.mul_add(b, red.mul_add(r, (1.0 - red - blue) * g));
        let level = |zero: f64, value: f64| (zero + value).round().clamp(0.0, 255.0) as u8;
        Self {
            y: level(16.0, 219.0 * luma),
            u: level(128.0, 224.0 * (b - luma) / (2.0 * (1.0 - blue))),
            v: level(128.0, 224.0 * (r - luma) / (2.0 * (1.0 - red))),
            alpha,
        }
    }
}

/// A rectangle of palette indices on a canvas.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubtitleBitmap {
    /// Canvas columns left of it.
    pub x: u32,
    /// Canvas rows above it.
    pub y: u32,
    /// Its width.
    pub width: u32,
    /// Its height.
    pub height: u32,
    /// A palette index per pixel, row after row. Indices past the palette are invisible.
    pub indices: Vec<u8>,
    /// The colours.
    pub palette: Vec<OverlayColor>,
    /// Whether it is to be shown even when subtitles are off (foreign dialogue, signs).
    pub forced: bool,
}

/// What a subtitle track shows from one moment on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitlePicture {
    /// When it appears.
    pub start: Timestamp,
    /// When it disappears, if it does before the next picture appears.
    pub end: Option<Timestamp>,
    /// The width of the canvas the bitmaps are placed on: the source video's.
    pub canvas_width: u32,
    /// The height of the canvas.
    pub canvas_height: u32,
    /// The bitmaps; none clears the screen.
    pub bitmaps: Vec<SubtitleBitmap>,
}

impl SubtitlePicture {
    /// Checks the sizes.
    ///
    /// # Errors
    ///
    /// * [`FilterError::Unsupported`] if the canvas is empty or larger than 65536 either
    ///   way, a bitmap is not inside it, or a bitmap's indices are not `width * height`
    pub fn check(&self) -> Result<()> {
        const LARGEST: u32 = 1 << 16;
        let sides = [self.canvas_width, self.canvas_height];
        if sides.iter().any(|side| !(1..=LARGEST).contains(side)) {
            return Err(FilterError::Unsupported(format!(
                "a subtitle canvas of {}x{}",
                self.canvas_width, self.canvas_height
            )));
        }
        for bitmap in &self.bitmaps {
            let inside = |start: u32, size: u32, whole: u32| {
                start.checked_add(size).is_some_and(|end| end <= whole)
            };
            if !inside(bitmap.x, bitmap.width, self.canvas_width)
                || !inside(bitmap.y, bitmap.height, self.canvas_height)
            {
                return Err(FilterError::Unsupported(format!(
                    "a {}x{} subtitle at {},{} of a {}x{} canvas",
                    bitmap.width,
                    bitmap.height,
                    bitmap.x,
                    bitmap.y,
                    self.canvas_width,
                    self.canvas_height
                )));
            }
            // Both sides are at most 2^16, but their product may not fit 32 bits.
            let pixels = u64::from(bitmap.width) * u64::from(bitmap.height);
            if bitmap.indices.len() as u64 != pixels {
                return Err(FilterError::Unsupported(format!(
                    "a {}x{} subtitle with {} pixels",
                    bitmap.width,
                    bitmap.height,
                    bitmap.indices.len()
                )));
            }
        }
        Ok(())
    }
}

/// Which subtitles are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum OverlayMode {
    /// Every bitmap.
    #[default]
    All,
    /// Only bitmaps marked [`forced`](SubtitleBitmap::forced).
    ForcedOnly,
}

/// Components with opacity multiplied in, over a rectangle of a plane.
#[derive(Debug, Clone)]
struct Layer<const N: usize> {
    columns: Range<usize>,
    rows: Range<usize>,
    /// Opacity, 0 to [`OPAQUE`].
    alpha: Vec<u32>,
    /// Each component's sample times its 8-bit opacity.
    samples: [Vec<u32>; N],
}

impl<const N: usize> Layer<N> {
    /// Blends row `y` of the plane, one slice per component.
    #[allow(clippy::cast_possible_truncation)] // a weighted mean of two samples
    fn blend(&self, y: usize, rows: [&mut [u16]; N]) {
        let width = self.columns.len();
        let at = (y - self.rows.start) * width;
        let alpha = &self.alpha[at..][..width];
        for (row, samples) in rows.into_iter().zip(&self.samples) {
            let row = &mut row[self.columns.clone()];
            for ((out, &alpha), &sample) in row.iter_mut().zip(alpha).zip(&samples[at..]) {
                // At most 1023 * 255 * 255, twice.
                let sum = sample * 255 + u32::from(*out) * (OPAQUE - alpha);
                *out = ((sum + OPAQUE / 2) / OPAQUE) as u16;
            }
        }
    }
}

/// A bitmap scaled to a frame, ready to blend.
#[derive(Debug, Clone)]
struct Prepared {
    luma: Layer<1>,
    chroma: Layer<2>,
}

/// The output positions a run of canvas positions reaches when `canvas` samples become
/// `size`, widened to whole chroma samples.
fn reach(start: u32, length: u32, canvas: u32, size: usize) -> Range<usize> {
    let canvas = canvas as usize;
    // Interpolation reaches one sample further on either side: of the canvas when growing,
    // of the output when shrinking.
    let first = (start as usize).saturating_sub(1) * size / canvas;
    let last = ((start as usize + length as usize + 1) * size).div_ceil(canvas);
    let first = first.saturating_sub(1) & !1;
    first..(last + 1).next_multiple_of(2).min(size)
}

/// Scales a plane of `width` samples a row; outside it is zero.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // linear weights are >= 0
fn scale_plane(
    source: &[u32],
    width: usize,
    across: (&Taps, usize),
    down: (&Taps, usize),
) -> Vec<u32> {
    let weighted = |taps: &Taps, index: usize, length: usize, value: &dyn Fn(usize) -> u32| {
        let (first, weights) = taps.at(index);
        let sum = weights
            .iter()
            .zip(first..)
            .filter_map(|(&weight, at)| {
                let at = usize::try_from(at).ok().filter(|&at| at < length)?;
                Some(u64::from(value(at)) * u64::from(weight as u16))
            })
            .sum::<u64>();
        ((sum + (1 << (TAP_BITS - 1))) >> TAP_BITS) as u32
    };
    let height = source.len() / width;
    let mut middle = Vec::with_capacity(across.1 * height);
    for row in source.chunks_exact(width) {
        middle.extend((0..across.1).map(|x| weighted(across.0, x, width, &|at| row[at])));
    }
    let mut out = Vec::with_capacity(across.1 * down.1);
    for y in 0..down.1 {
        out.extend(
            (0..across.1).map(|x| weighted(down.0, y, height, &|at| middle[at * across.1 + x])),
        );
    }
    out
}

impl Prepared {
    /// Scales `bitmap` from its canvas to frames of `spec`, or `None` when nothing of it
    /// shows.
    fn new(bitmap: &SubtitleBitmap, canvas: (u32, u32), spec: &FrameSpec) -> Option<Self> {
        // The palette, in the frame's code values and multiplied by its opacity.
        let from = spec
            .with_format(PixelFormat::Yuv444p)
            .with_color(ColorInfo {
                range: ColorRange::Limited,
                ..spec.color
            });
        let (luma_map, chroma_map) = (
            LevelMap::new(&from, spec, false),
            LevelMap::new(&from, spec, true),
        );
        let palette = bitmap
            .palette
            .iter()
            .map(|color| {
                let (mut y, mut uv) = ([color.y.into()], [color.u.into(), color.v.into()]);
                luma_map.apply(&mut y);
                chroma_map.apply(&mut uv);
                let alpha = u32::from(color.alpha);
                [255, y[0], uv[0], uv[1]].map(|level| u32::from(level) * alpha)
            })
            .collect::<Vec<_>>();
        let pixel = |index: u8| palette.get(usize::from(index)).copied().unwrap_or([0; 4]);
        if bitmap.indices.iter().all(|&index| pixel(index)[0] == 0) {
            return None;
        }

        let (width, height) = luma_size(spec);
        let columns = reach(bitmap.x, bitmap.width, canvas.0, width);
        let rows = reach(bitmap.y, bitmap.height, canvas.1, height);
        let taps = |canvas: u32, size, out: &Range<usize>, origin: u32| {
            let sizes = (canvas as usize, size);
            Taps::part(
                ScaleKernel::Bilinear,
                sizes,
                out.clone(),
                0.5,
                origin as usize,
            )
        };
        let across = taps(canvas.0, width, &columns, bitmap.x);
        let down = taps(canvas.1, height, &rows, bitmap.y);
        let [alpha, y, u, v] = std::array::from_fn(|component| {
            let plane = bitmap.indices.iter().map(|&index| pixel(index)[component]);
            scale_plane(
                &plane.collect::<Vec<_>>(),
                bitmap.width as usize,
                (&across, columns.len()),
                (&down, rows.len()),
            )
        });

        let chroma = subsample(spec, (&columns, &rows), [&alpha, &u, &v]);
        Some(Self {
            luma: Layer {
                columns,
                rows,
                alpha,
                samples: [y],
            },
            chroma,
        })
    }

    fn draw(&self, frame: &mut FrameMut<'_>) {
        let mut luma = vec![0; luma_size(frame.spec()).0];
        for y in self.luma.rows.clone() {
            frame.as_frame().load_luma(y, &mut luma);
            self.luma.blend(y, [&mut luma]);
            frame.store_luma(y, &luma);
        }
        let width = chroma_size(frame.spec()).0;
        let (mut u, mut v) = (vec![0; width], vec![0; width]);
        for y in self.chroma.rows.clone() {
            frame.as_frame().load_chroma(y, &mut u, &mut v);
            self.chroma.blend(y, [&mut u, &mut v]);
            frame.store_chroma(y, &u, &v);
        }
    }
}

/// Filters opacity and chroma at luma resolution down to where the chroma samples of `spec`
/// sit: on the left luma column, between two luma rows.
fn subsample(
    spec: &FrameSpec,
    (columns, rows): (&Range<usize>, &Range<usize>),
    planes: [&[u32]; 3],
) -> Layer<2> {
    let (shift_x, shift_y) = spec.format.chroma_shift();
    let chroma =
        |range: &Range<usize>, shift: u8| range.start >> shift..range.end.div_ceil(1 << shift);
    let (out_columns, out_rows) = (chroma(columns, shift_x), chroma(rows, shift_y));
    let across: &[(isize, u32)] = if shift_x == 0 {
        &[(0, 1)]
    } else {
        &[(-1, 1), (0, 2), (1, 1)]
    };
    let down = 1_usize << shift_y;
    let total = across.iter().map(|(_, weight)| weight).sum::<u32>() << shift_y;
    let width = columns.len();
    let filter = |plane: &[u32]| {
        let mut out = Vec::with_capacity(out_columns.len() * out_rows.len());
        for y in 0..out_rows.len() {
            for x in 0..out_columns.len() {
                let mut sum = 0;
                for row in 0..down {
                    // An odd last row stands in for the one missing below it.
                    let row = (y * down + row).min(rows.len() - 1);
                    for &(offset, weight) in across {
                        // Past the sides there is nothing to see.
                        sum += (x << shift_x)
                            .checked_add_signed(offset)
                            .filter(|&at| at < width)
                            .map_or(0, |at| plane[row * width + at] * weight);
                    }
                }
                out.push((sum + total / 2) / total);
            }
        }
        out
    };
    let [alpha, u, v] = planes.map(filter);
    Layer {
        columns: out_columns,
        rows: out_rows,
        alpha,
        samples: [u, v],
    }
}

/// Draws a subtitle track onto frames.
///
/// Pictures are queued as they are demuxed ([`push`](Self::push)) and drawn on the frames
/// shown while they are up ([`draw`](Self::draw)). A picture is scaled once, for the first
/// frame it is drawn on.
#[derive(Debug, Clone)]
pub struct SubtitleOverlay {
    mode: OverlayMode,
    /// Pictures in order of their start.
    pictures: std::collections::VecDeque<SubtitlePicture>,
    /// The first picture's bitmaps, scaled for frames of a shape.
    prepared: Option<(FrameSpec, Vec<Prepared>)>,
}

impl SubtitleOverlay {
    /// An overlay with nothing to draw yet.
    #[must_use]
    pub const fn new(mode: OverlayMode) -> Self {
        Self {
            mode,
            pictures: std::collections::VecDeque::new(),
            prepared: None,
        }
    }

    /// Which subtitles are drawn.
    #[must_use]
    pub const fn mode(&self) -> OverlayMode {
        self.mode
    }

    /// Queues the next picture of the track. A picture that starts before one already queued
    /// replaces it (the track was sought back).
    ///
    /// # Errors
    ///
    /// * [`FilterError::Unsupported`] if its sizes make no sense (see
    ///   [`SubtitlePicture::check`])
    pub fn push(&mut self, picture: SubtitlePicture) -> Result<()> {
        picture.check()?;
        while self
            .pictures
            .back()
            .is_some_and(|last| last.start >= picture.start)
        {
            self.pictures.pop_back();
            if self.pictures.is_empty() {
                self.prepared = None;
            }
        }
        self.pictures.push_back(picture);
        Ok(())
    }

    /// Forgets every picture (a seek).
    pub fn clear(&mut self) {
        self.pictures.clear();
        self.prepared = None;
    }

    /// Whether anything shows at `pts`. Pictures that a later one replaced by then are
    /// forgotten, so frames must be drawn in order.
    pub fn is_visible_at(&mut self, pts: Timestamp) -> bool {
        while self.pictures.get(1).is_some_and(|next| next.start <= pts) {
            self.pictures.pop_front();
            self.prepared = None;
        }
        self.pictures.front().is_some_and(|picture| {
            picture.start <= pts
                && picture.end.is_none_or(|end| pts < end)
                && picture.bitmaps.iter().any(|bitmap| self.shows(bitmap))
        })
    }

    fn shows(&self, bitmap: &SubtitleBitmap) -> bool {
        bitmap.forced || self.mode == OverlayMode::All
    }

    /// Draws what shows at `pts` onto `frame`, and says whether that was anything. Frames
    /// must be drawn in order.
    pub fn draw(&mut self, frame: &mut FrameMut<'_>, pts: Timestamp) -> bool {
        if !self.is_visible_at(pts) {
            return false;
        }
        let spec = *frame.spec();
        if self.prepared.as_ref().is_none_or(|(at, _)| *at != spec) {
            let bitmaps = self.pictures.front().map_or_else(Vec::new, |picture| {
                let canvas = (picture.canvas_width, picture.canvas_height);
                let shown = picture.bitmaps.iter().filter(|bitmap| self.shows(bitmap));
                shown
                    .filter_map(|bitmap| Prepared::new(bitmap, canvas, &spec))
                    .collect()
            });
            self.prepared = Some((spec, bitmaps));
        }
        let prepared = self.prepared.as_ref().map_or(&[][..], |(_, all)| all);
        for bitmap in prepared {
            bitmap.draw(frame);
        }
        !prepared.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_video_pipeline_models::Rational;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::frame::Frame;

    const WHITE: OverlayColor = OverlayColor {
        y: 235,
        u: 128,
        v: 128,
        alpha: 255,
    };

    fn at(millis: i64) -> Timestamp {
        Timestamp::new(millis, Rational::MILLISECONDS)
    }

    /// A picture on a 32×16 canvas with a 4×4 square of `color` at 8,4.
    fn square(start: i64, color: OverlayColor, forced: bool) -> SubtitlePicture {
        SubtitlePicture {
            start: at(start),
            end: None,
            canvas_width: 32,
            canvas_height: 16,
            bitmaps: vec![SubtitleBitmap {
                x: 8,
                y: 4,
                width: 4,
                height: 4,
                indices: vec![1; 16],
                palette: vec![OverlayColor::TRANSPARENT, color],
                forced,
            }],
        }
    }

    fn grey(format: PixelFormat, width: u32, height: u32) -> Frame {
        let step = 1 << (format.bit_depth() - 8);
        let spec = FrameSpec::new(format, width, height).unwrap();
        Frame::from_fn(spec, |c, _, _| if c == 0 { 100 } else { 120 } * step)
    }

    fn draw(picture: SubtitlePicture, frame: &Frame) -> Frame {
        let mut overlay = SubtitleOverlay::new(OverlayMode::All);
        let pts = picture.start;
        overlay.push(picture).unwrap();
        let mut out = frame.clone();
        assert!(overlay.draw(&mut out.as_frame_mut(), pts));
        out
    }

    #[test]
    fn a_bitmap_lands_exactly_on_a_frame_of_its_canvas_size() {
        for format in [
            PixelFormat::Yuv420p,
            PixelFormat::Yuv444p,
            PixelFormat::Nv12,
            PixelFormat::P010,
        ] {
            let step = 1 << (format.bit_depth() - 8);
            let color = OverlayColor {
                y: 200,
                u: 90,
                v: 160,
                alpha: 255,
            };
            let out = draw(square(0, color, false), &grey(format, 32, 16));
            let luma = out.component(0);
            for y in 0..16 {
                for x in 0..32 {
                    let inside = (8..12).contains(&x) && (4..8).contains(&y);
                    let expected = if inside { 200 } else { 100 };
                    assert_eq!(luma[y * 32 + x], expected * step, "{format:?} {x},{y}");
                }
            }
            if format == PixelFormat::Yuv444p {
                assert_eq!(out.component(1)[4 * 32 + 8], 90);
                assert_eq!(out.component(2)[4 * 32 + 7], 120);
            } else {
                // Chroma column 5 (luma 10) sees luma 9 to 11, all inside; column 4 (luma 8)
                // sees 7 to 9, three quarters inside.
                let u = out.component(1);
                assert_eq!(u[2 * 16 + 5], 90 * step);
                assert_eq!(
                    u[2 * 16 + 4],
                    (90 * 3 + 120) * step / 4 + u16::from(step == 1)
                );
                assert_eq!(u[2 * 16 + 3], 120 * step);
                assert_eq!(u[4 * 16 + 5], 120 * step);
            }
        }
    }

    #[test]
    fn opacity_mixes_with_the_video() {
        let half = OverlayColor {
            alpha: 128,
            ..WHITE
        };
        let out = draw(square(0, half, false), &grey(PixelFormat::Yuv420p, 32, 16));
        // 100 + (235 - 100) * 128 / 255.
        assert_eq!(out.component(0)[5 * 32 + 9], 168);
        assert_eq!(out.component(0)[0], 100);
    }

    #[test]
    fn full_range_frames_get_full_range_colours() {
        let mut frame = grey(PixelFormat::Yuv420p, 32, 16);
        let spec = frame.spec().with_color(ColorInfo {
            range: ColorRange::Full,
            ..ColorInfo::BT709
        });
        frame = Frame::from_fn(spec, |_, _, _| 100);
        let out = draw(square(0, WHITE, false), &frame);
        assert_eq!(out.component(0)[5 * 32 + 9], 255);
    }

    #[test]
    fn a_bitmap_scales_with_the_frame() {
        // Twice as large, and 3/4 across with the full height: DVD to square pixels.
        for (width, height) in [(64, 32), (24, 16), (16, 8), (33, 17)] {
            let out = draw(
                square(0, WHITE, false),
                &grey(PixelFormat::Yuv420p, width, height),
            );
            let (width, height) = (width as usize, height as usize);
            let luma = out.component(0);
            let covered = luma
                .iter()
                .map(|&level| f64::from(level - 100) / 135.0)
                .sum::<f64>();
            // The square covers 1/32 of the picture whatever its size.
            let share = covered / f64::from(u32::try_from(width * height).unwrap());
            assert!(
                (share - 1.0 / 32.0).abs() < 0.004,
                "{width}x{height}: {share}"
            );
            // And its centre is at 10/32, 6/16 (softened to 3/4 when it is two samples wide).
            assert!(luma[(height * 6 / 16) * width + width * 10 / 32] >= 200);
            assert_eq!(luma[(height * 6 / 16) * width + width * 20 / 32], 100);
        }
    }

    #[test]
    fn bitmaps_at_the_edges_are_not_cut_or_wrapped() {
        for (x, y) in [(0, 0), (28, 12)] {
            let mut picture = square(0, WHITE, false);
            picture.bitmaps[0].x = x;
            picture.bitmaps[0].y = y;
            let out = draw(picture, &grey(PixelFormat::Yuv420p, 32, 16));
            let luma = out.component(0);
            assert_eq!(luma.iter().filter(|&&level| level == 235).count(), 16);
            assert_eq!(luma[y as usize * 32 + x as usize], 235);
        }
    }

    #[test]
    fn only_forced_subtitles_show_when_asked() {
        let mut overlay = SubtitleOverlay::new(OverlayMode::ForcedOnly);
        overlay.push(square(0, WHITE, false)).unwrap();
        overlay.push(square(100, WHITE, true)).unwrap();
        let frame = grey(PixelFormat::Yuv420p, 32, 16);
        let mut out = frame.clone();
        assert!(!overlay.draw(&mut out.as_frame_mut(), at(50)));
        assert_eq!(out, frame);
        assert!(overlay.draw(&mut out.as_frame_mut(), at(150)));
        assert!(out != frame);
    }

    #[test]
    fn pictures_show_from_their_start_to_their_end_or_the_next() {
        let mut overlay = SubtitleOverlay::new(OverlayMode::All);
        let mut first = square(100, WHITE, false);
        first.end = Some(at(200));
        overlay.push(first).unwrap();
        overlay.push(square(300, WHITE, false)).unwrap();
        let clear = SubtitlePicture {
            bitmaps: vec![],
            ..square(400, WHITE, false)
        };
        overlay.push(clear).unwrap();
        let shown = [0, 99, 100, 199, 200, 299, 300, 399, 400, 900];
        assert_eq!(
            shown.map(|millis| overlay.is_visible_at(at(millis))),
            [
                false, false, true, true, false, false, true, true, false, false
            ]
        );
        // Going back replaces what was queued.
        overlay.push(square(50, WHITE, false)).unwrap();
        assert!(overlay.is_visible_at(at(60)));
        overlay.clear();
        assert!(!overlay.is_visible_at(at(60)));
    }

    #[test]
    fn invisible_and_missing_colours_draw_nothing() {
        for color in [None, Some(OverlayColor::TRANSPARENT)] {
            let mut picture = square(0, WHITE, false);
            picture.bitmaps[0].palette = color.into_iter().collect();
            let mut overlay = SubtitleOverlay::new(OverlayMode::All);
            overlay.push(picture).unwrap();
            let mut frame = grey(PixelFormat::Yuv420p, 32, 16);
            assert!(!overlay.draw(&mut frame.as_frame_mut(), at(0)));
        }
    }

    #[test]
    fn pictures_that_make_no_sense_are_refused() {
        let mut overlay = SubtitleOverlay::new(OverlayMode::All);
        let changes: [fn(&mut SubtitlePicture); 6] = [
            |picture| picture.canvas_width = 0,
            |picture| picture.canvas_height = u32::MAX,
            |picture| picture.bitmaps[0].x = 29,
            |picture| picture.bitmaps[0].y = u32::MAX,
            |picture| picture.bitmaps[0].indices.truncate(15),
            |picture| picture.bitmaps[0].width = 3,
        ];
        for change in changes {
            let mut picture = square(0, WHITE, false);
            change(&mut picture);
            assert!(overlay.push(picture).is_err());
        }
        // An empty bitmap is odd, but harmless.
        let mut empty = square(0, WHITE, false);
        empty.bitmaps[0].width = 0;
        empty.bitmaps[0].indices.clear();
        overlay.push(empty).unwrap();
        let mut frame = grey(PixelFormat::Yuv420p, 32, 16);
        assert!(!overlay.draw(&mut frame.as_frame_mut(), at(0)));
    }

    #[test]
    fn rgb_palettes_become_the_matrix_of_the_video() {
        use MatrixCoefficients::{Bt709, Smpte170m};
        let yuv = |rgb, matrix| {
            let color = OverlayColor::from_rgb(rgb, 255, matrix);
            [color.y, color.u, color.v]
        };
        for matrix in [Bt709, Smpte170m] {
            assert_eq!(yuv([255; 3], matrix), [235, 128, 128]);
            assert_eq!(yuv([0; 3], matrix), [16, 128, 128]);
        }
        assert_eq!(yuv([255, 0, 0], Smpte170m), [81, 90, 240]);
        assert_eq!(yuv([255, 0, 0], Bt709), [63, 102, 240]);
        assert_eq!(yuv([0, 0, 255], Smpte170m), [41, 240, 110]);
    }
}
