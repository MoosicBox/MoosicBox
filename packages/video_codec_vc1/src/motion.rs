//! Interpolation of references at fractions of samples (SMPTE ST 421, 8.3.6.5).

use crate::frame::{PATCH, Reference};

/// The stride of predictions.
pub const PREDICTION: usize = 16;

/// A predicted block of up to 16 by 16 samples.
pub type Prediction = [u8; PREDICTION * PREDICTION];

/// The bicubic filters for quarter, half and three quarters of a sample.
const CUBIC: [[i32; 4]; 4] = [
    [0, 64, 0, 0],
    [-4, 53, 18, -3],
    [-1, 9, 9, -1],
    [-3, 18, 53, -4],
];

/// Predicts a block of `size` at a position in quarter samples.
pub fn predict(
    reference: &Reference<'_>,
    (x, y): (i32, i32),
    size: (usize, usize),
    bilinear: bool,
    rounding: i32,
    target: &mut Prediction,
) {
    let (width, height) = size;
    let mut patch = [0; PATCH * PATCH];
    let (column, line) = (x >> 2, y >> 2);
    let (right, down) = ((x & 3) as usize, (y & 3) as usize);
    if right == 0 && down == 0 {
        let (source, stride) = reference.fetch(column, line, size, &mut patch);
        for (target, source) in rows(target, width, height).zip(source.chunks(stride)) {
            target.copy_from_slice(&source[..width]);
        }
    } else if bilinear {
        let more = (width + 1, height + 1);
        let (source, stride) = reference.fetch(column, line, more, &mut patch);
        blend(source, stride, (right, down), size, rounding, target);
    } else {
        let (before_x, before_y) = (usize::from(right != 0), usize::from(down != 0));
        let more = (width + 3 * before_x, height + 3 * before_y);
        let (column, line) = (column - before_x as i32, line - before_y as i32);
        let (source, stride) = reference.fetch(column, line, more, &mut patch);
        cubic(source, stride, (right, down), size, rounding, target);
    }
}

fn rows(
    target: &mut Prediction,
    width: usize,
    height: usize,
) -> impl Iterator<Item = &mut [u8]> + '_ {
    target
        .as_chunks_mut::<PREDICTION>()
        .0
        .iter_mut()
        .take(height)
        .map(move |row| &mut row[..width])
}

fn blend(
    source: &[u8],
    stride: usize,
    (right, down): (usize, usize),
    (width, height): (usize, usize),
    rounding: i32,
    target: &mut Prediction,
) {
    let (right, down) = (right as u16, down as u16);
    let weights = [
        (4 - right) * (4 - down),
        right * (4 - down),
        (4 - right) * down,
        right * down,
    ];
    let round = 8 - rounding as u16;
    for (row, target) in rows(target, width, height).enumerate() {
        let upper = &source[row * stride..][..=width];
        let lower = &source[(row + 1) * stride..][..=width];
        let upper = upper.iter().zip(&upper[1..]);
        let lower = lower.iter().zip(&lower[1..]);
        for (sample, ((&a, &b), (&c, &d))) in target.iter_mut().zip(upper.zip(lower)) {
            let sum = weights[0] * u16::from(a)
                + weights[1] * u16::from(b)
                + weights[2] * u16::from(c)
                + weights[3] * u16::from(d);
            *sample = ((sum + round) >> 4) as u8;
        }
    }
}

/// The source starts one sample before the block in each direction that is filtered.
fn cubic(
    source: &[u8],
    stride: usize,
    (right, down): (usize, usize),
    (width, height): (usize, usize),
    rounding: i32,
    target: &mut Prediction,
) {
    let clamp = |value: i32| value.clamp(0, 255) as u8;
    let shift = |fraction: usize| if fraction == 2 { 4 } else { 6 };
    if down == 0 {
        let [a, b, c, d] = CUBIC[right];
        let (shift, round) = (shift(right), (1 << (shift(right) - 1)) - rounding);
        for (row, target) in rows(target, width, height).enumerate() {
            let source = &source[row * stride..][..width + 3];
            for (sample, s) in target.iter_mut().zip(source.windows(4)) {
                let sum = a * i32::from(s[0])
                    + b * i32::from(s[1])
                    + c * i32::from(s[2])
                    + d * i32::from(s[3]);
                *sample = clamp((sum + round) >> shift);
            }
        }
        return;
    }
    let [a, b, c, d] = CUBIC[down];
    // The first pass, vertical, over the width that the second needs.
    let wide = if right == 0 { width } else { width + 3 };
    let line = |row: usize| &source[row * stride..][..wide];
    let vertical = |row: usize, shift: i32, round: i32| {
        let near = line(row).iter().zip(line(row + 1));
        let far = line(row + 2).iter().zip(line(row + 3));
        near.zip(far).map(move |((&s0, &s1), (&s2, &s3))| {
            let sum = a * i32::from(s0) + b * i32::from(s1) + c * i32::from(s2) + d * i32::from(s3);
            (sum + round) >> shift
        })
    };
    if right == 0 {
        let (shift, round) = (shift(down), (1 << (shift(down) - 1)) - 1 + rounding);
        for (row, target) in rows(target, width, height).enumerate() {
            for (sample, value) in target.iter_mut().zip(vertical(row, shift, round)) {
                *sample = clamp(value);
            }
        }
        return;
    }
    let gain = |fraction: usize| if fraction == 2 { 1 } else { 5 };
    let shift = i32::midpoint(gain(right), gain(down));
    let round = (1 << (shift - 1)) - 1 + rounding;
    let [a, b, c, d] = CUBIC[right];
    let mut between = [0_i32; PATCH];
    for (row, target) in rows(target, width, height).enumerate() {
        for (value, new) in between.iter_mut().zip(vertical(row, shift, round)) {
            *value = new;
        }
        for (sample, s) in target.iter_mut().zip(between[..wide].windows(4)) {
            let sum = a * s[0] + b * s[1] + c * s[2] + d * s[3];
            *sample = clamp((sum + 64 - rounding) >> 7);
        }
    }
}

/// Averages a second prediction into the first.
pub fn average(target: &mut Prediction, other: &Prediction) {
    for (sample, &other) in target.iter_mut().zip(other) {
        *sample = u8::midpoint(*sample, other) + ((*sample ^ other) & 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Lines, Plane};

    fn at(plane: &Plane, position: (i32, i32), bilinear: bool, rounding: i32) -> u8 {
        let reference = Reference {
            plane,
            lines: Lines::All,
            interlaced: false,
            luts: [None; 2],
        };
        let mut target = [0; 256];
        predict(
            &reference,
            position,
            (8, 8),
            bilinear,
            rounding,
            &mut target,
        );
        target[0]
    }

    /// Lines of 10, 20, 40 and 80 from the second on, and zeros around them.
    fn lines(vertical: bool) -> Plane {
        let mut plane = Plane {
            data: vec![0; 32 * 32],
            stride: 32,
            width: 32,
            height: 32,
        };
        for (index, value) in [10, 20, 40, 80].into_iter().enumerate() {
            for other in 0..32 {
                let (x, y) = if vertical {
                    (other, index + 1)
                } else {
                    (index + 1, other)
                };
                plane.data[y * 32 + x] = value;
            }
        }
        plane
    }

    #[test]
    fn whole_samples_are_copied() {
        assert_eq!(at(&lines(false), (12, 0), false, 0), 40);
        assert_eq!(at(&lines(true), (0, 12), true, 1), 40);
    }

    #[test]
    fn cubic_filters_by_the_formulas() {
        // Half: (-10 + 180 + 360 - 80 + 8 - r) >> 4, quarter: (-40 + 1060 + 720 - 240 + 32 - r) >> 6.
        assert_eq!(at(&lines(false), (10, 0), false, 0), 28);
        assert_eq!(at(&lines(false), (9, 0), false, 0), 23);
        // 450 + 8 - r is on no border; 458 >> 4 is 28 for either rounding.
        assert_eq!(at(&lines(true), (0, 10), false, 1), 28);
        assert_eq!(at(&lines(true), (0, 9), false, 0), 23);
    }

    #[test]
    fn flat_areas_stay_flat_in_two_dimensions() {
        let plane = Plane {
            data: vec![200; 32 * 32],
            stride: 32,
            width: 32,
            height: 32,
        };
        for x in 0..4 {
            for y in 0..4 {
                for rounding in 0..2 {
                    for bilinear in [false, true] {
                        assert_eq!(at(&plane, (40 + x, 40 + y), bilinear, rounding), 200);
                    }
                }
            }
        }
    }

    #[test]
    fn bilinear_and_average_round_as_told() {
        // (20 + 40) / 2, and a quarter: (3 * 20 + 40) / 4.
        assert_eq!(at(&lines(false), (10, 0), true, 0), 30);
        assert_eq!(at(&lines(false), (9, 0), true, 0), 25);
        let mut target = [1; 256];
        average(&mut target, &[2; 256]);
        assert_eq!(target, [2; 256]);
        average(&mut target, &[255; 256]);
        assert_eq!(target, [129; 256]);
    }
}
