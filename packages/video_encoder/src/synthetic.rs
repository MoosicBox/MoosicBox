//! Moving test pictures and a quality measure, for the backends' tests.

use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat, Rational, Timestamp};

use crate::{EncodeError, InputFrame, Plane};

/// Picture `index` of a moving pattern: gradients that drift, with a textured square crossing
/// them. The planes have no padding.
#[must_use]
pub fn picture(spec: &FrameSpec, index: u32) -> Vec<Vec<u8>> {
    let format = spec.format;
    let depth = format.bit_depth();
    let (width, height) = (spec.width.get(), spec.height.get());
    let (across, down) = format.chroma_shift();
    let luma = |x: u32, y: u32| {
        let square = (index * 4) % width;
        if (square..square + width / 4).contains(&x) && (height / 4..height / 2).contains(&y) {
            60 + ((x - square) * 37 + y * 11) % 128
        } else {
            40 + (x + y * 2 + index * 2) / 4 % 160
        }
    };
    let blue = |x: u32, _: u32| 96 + (x + index) / 8 % 64;
    let red = |_: u32, y: u32| 96 + (y + index) / 8 % 64;
    let mut planes = vec![Vec::new(); format.plane_count()];
    let mut put = |plane: usize, sample: u32| {
        let sample = u16::try_from(sample << (depth - 8)).unwrap_or(u16::MAX);
        if format.bytes_per_sample() == 1 {
            planes[plane].push(sample.to_le_bytes()[0]);
        } else {
            let sample = if format == PixelFormat::P010 {
                sample << 6
            } else {
                sample
            };
            planes[plane].extend(sample.to_le_bytes());
        }
    };
    for y in 0..height {
        (0..width).for_each(|x| put(0, luma(x, y)));
    }
    for y in 0..height.div_ceil(1 << down) {
        for x in 0..width.div_ceil(1 << across) {
            put(1, blue(x << across, y << down));
            put(
                if format.is_semi_planar() { 1 } else { 2 },
                red(x << across, y << down),
            );
        }
    }
    planes
}

/// Unpadded `planes` as frame `index` of a stream of `frame_rate`.
///
/// # Errors
///
/// * [`EncodeError::Frame`] if the planes do not fit `spec`
pub fn frame<'a>(
    spec: &FrameSpec,
    planes: &'a [Vec<u8>],
    index: u32,
    frame_rate: Rational,
) -> Result<InputFrame<'a>, EncodeError> {
    let views: Vec<_> = planes
        .iter()
        .enumerate()
        .map(|(plane, data)| Plane {
            data,
            stride: spec.plane_size(plane).map_or(0, |(row, _)| row as usize),
        })
        .collect();
    let base = frame_rate.inverse();
    InputFrame::new(
        *spec,
        &views,
        Timestamp::new(i64::from(index), base),
        Timestamp::new(1, base),
    )
}

/// The peak signal-to-noise ratio of two 8-bit planes in dB; infinite when they are equal.
#[must_use]
pub fn psnr(left: &[u8], right: &[u8]) -> f64 {
    let error: u64 = left
        .iter()
        .zip(right)
        .map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2))
        .sum();
    #[allow(clippy::cast_precision_loss)]
    let mean = error as f64 / left.len().max(1) as f64;
    10.0 * (255.0 * 255.0 / mean).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_fit_their_shape_in_every_format() {
        for format in [
            PixelFormat::Yuv420p,
            PixelFormat::Nv12,
            PixelFormat::Yuv422p10,
            PixelFormat::P010,
        ] {
            let spec = FrameSpec::new(format, 66, 34).unwrap();
            let planes = picture(&spec, 3);
            assert!(frame(&spec, &planes, 3, Rational::ONE).is_ok());
            assert_ne!(planes, picture(&spec, 4));
        }
    }

    #[test]
    fn psnr_follows_the_error() {
        assert!(psnr(&[1, 2], &[1, 2]).is_infinite());
        assert!((psnr(&[0; 4], &[1; 4]) - 48.13).abs() < 0.01);
    }
}
