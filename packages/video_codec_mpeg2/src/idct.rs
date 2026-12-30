//! The inverse discrete cosine transform.
//!
//! A direct even/odd factorisation in `f32`, eight lanes at a time so the compiler vectorises
//! it. Single precision keeps the error near 1e-4 of a pixel step, far inside IEEE 1180's
//! limits, and the result is the same on every platform: only IEEE additions and
//! multiplications are used, in a fixed order.

/// Coefficients or samples as eight rows of eight lanes.
type Lanes = [[f32; 8]; 8];

// Half the cosines of k·π/16.
const C1: f32 = 0.490_392_64;
const C2: f32 = 0.461_939_77;
const C3: f32 = 0.415_734_8;
const C4: f32 = 0.353_553_39;
const C5: f32 = 0.277_785_12;
const C6: f32 = 0.191_341_72;
const C7: f32 = 0.097_545_16;

/// Transforms every lane of `input`, frequencies down the rows, into samples down the rows.
#[inline]
#[allow(clippy::suboptimal_flops)] // fused operations round differently per platform
fn pass(input: &Lanes) -> Lanes {
    let mut out = [[0.0; 8]; 8];
    #[allow(clippy::needless_range_loop)] // one loop over the lanes is what vectorises
    for lane in 0..8 {
        let [f0, f1, f2, f3, f4, f5, f6, f7] = [
            input[0][lane],
            input[1][lane],
            input[2][lane],
            input[3][lane],
            input[4][lane],
            input[5][lane],
            input[6][lane],
            input[7][lane],
        ];

        let sum = (f0 + f4) * C4;
        let difference = (f0 - f4) * C4;
        let outer = f2 * C2 + f6 * C6;
        let inner = f2 * C6 - f6 * C2;
        let e0 = sum + outer;
        let e1 = difference + inner;
        let e2 = difference - inner;
        let e3 = sum - outer;

        let o0 = (f1 * C1 + f3 * C3) + (f5 * C5 + f7 * C7);
        let o1 = (f1 * C3 - f3 * C7) - (f5 * C1 + f7 * C5);
        let o2 = (f1 * C5 - f3 * C1) + (f5 * C7 + f7 * C3);
        let o3 = (f1 * C7 - f3 * C5) + (f5 * C3 - f7 * C1);

        out[0][lane] = e0 + o0;
        out[1][lane] = e1 + o1;
        out[2][lane] = e2 + o2;
        out[3][lane] = e3 + o3;
        out[4][lane] = e3 - o3;
        out[5][lane] = e2 - o2;
        out[6][lane] = e1 - o1;
        out[7][lane] = e0 - o0;
    }
    out
}

/// The inverse DCT of `coefficients`, rounded to the nearest integer (halves up) and saturated
/// to -256..=255 as 7.5 of the standard says.
///
/// `coefficients` are transposed: the row is the horizontal frequency. The result's rows are
/// lines of the picture.
#[inline]
pub fn inverse_dct(coefficients: &Lanes) -> [[i16; 8]; 8] {
    let columns = pass(coefficients);
    let mut transposed = [[0.0; 8]; 8];
    for (i, row) in transposed.iter_mut().enumerate() {
        for (value, column) in row.iter_mut().zip(&columns) {
            *value = column[i];
        }
    }
    let samples = pass(&transposed);

    let mut out = [[0; 8]; 8];
    for (to, from) in out.iter_mut().zip(&samples) {
        for (to, from) in to.iter_mut().zip(from) {
            // 1536.5 + x lies in [1024, 2048), where a float's mantissa counts 1/8192 steps:
            // its top ten bits are floor(x + 0.5) + 512. Snapping to those steps also makes
            // exact halves round up although the transform is a hair off.
            let biased = from.clamp(-256.0, 255.0) + 1536.5;
            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // 10 bits
            {
                *to = ((biased.to_bits() >> 13) & 0x3ff) as i16 - 512;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::f64::consts::PI;

    /// The pseudo-random generator IEEE 1180 prescribes.
    struct Random(i32);

    impl Random {
        #[allow(clippy::cast_possible_truncation)]
        fn next(&mut self, low: i32, high: i32) -> i32 {
            self.0 = self.0.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let i = self.0 & 0x7fff_fffe;
            let x = f64::from(i) / f64::from(0x7fff_ffff) * f64::from(low + high + 1);
            x as i32 - low
        }
    }

    fn basis(frequency: usize, at: usize) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let angle = ((2 * at + 1) * frequency) as f64 * PI / 16.0;
        let scale = if frequency == 0 {
            0.125_f64.sqrt()
        } else {
            0.5
        };
        scale * angle.cos()
    }

    /// A separable double-precision transform with `basis(frequency, sample)`.
    #[allow(clippy::needless_range_loop)] // matrix products
    fn reference(input: &[[f64; 8]; 8], forward: bool) -> [[f64; 8]; 8] {
        let weight = |to: usize, from: usize| {
            if forward {
                basis(to, from)
            } else {
                basis(from, to)
            }
        };
        let mut rows = [[0.0; 8]; 8];
        let mut out = [[0.0; 8]; 8];
        for y in 0..8 {
            for x in 0..8 {
                rows[y][x] = (0..8).map(|k| input[y][k] * weight(x, k)).sum();
            }
        }
        for y in 0..8 {
            for x in 0..8 {
                out[y][x] = (0..8).map(|k| rows[k][x] * weight(y, k)).sum();
            }
        }
        out
    }

    #[allow(clippy::cast_possible_truncation)]
    fn transform(coefficients: &[[f64; 8]; 8]) -> [[i16; 8]; 8] {
        let mut transposed = [[0.0; 8]; 8];
        for y in 0..8 {
            for x in 0..8 {
                transposed[x][y] = coefficients[y][x] as f32;
            }
        }
        inverse_dct(&transposed)
    }

    /// The accuracy procedure of IEEE 1180-1990 (also ISO/IEC 23002-1) for one input range.
    fn ieee_1180(low: i32, high: i32, sign: i32) {
        const BLOCKS: u32 = 10_000;
        let mut random = Random(1);
        let mut error_sum = [[0_i32; 8]; 8];
        let mut square_sum = [[0_i32; 8]; 8];
        for _ in 0..BLOCKS {
            let mut samples = [[0.0; 8]; 8];
            for value in samples.iter_mut().flatten() {
                *value = f64::from(random.next(low, high) * sign);
            }
            let mut coefficients = reference(&samples, true);
            for value in coefficients.iter_mut().flatten() {
                *value = (*value + 0.5).floor().clamp(-2048.0, 2047.0);
            }
            let exact = reference(&coefficients, false);
            let ours = transform(&coefficients);
            for y in 0..8 {
                for x in 0..8 {
                    #[allow(clippy::cast_possible_truncation)]
                    let want = (exact[y][x] + 0.5).floor().clamp(-256.0, 255.0) as i32;
                    let error = i32::from(ours[y][x]) - want;
                    assert!(error.abs() <= 1, "peak error {error} at {x},{y}");
                    error_sum[y][x] += error;
                    square_sum[y][x] += error * error;
                }
            }
        }
        let blocks = f64::from(BLOCKS);
        for (&error, &square) in error_sum.iter().flatten().zip(square_sum.iter().flatten()) {
            assert!(
                f64::from(square) / blocks <= 0.06,
                "pixel mean square error"
            );
            assert!(f64::from(error.abs()) / blocks <= 0.015, "pixel mean error");
        }
        let squares: i32 = square_sum.iter().flatten().sum();
        let errors: i32 = error_sum.iter().flatten().sum();
        assert!(f64::from(squares) / (64.0 * blocks) <= 0.02);
        assert!(f64::from(errors.abs()) / (64.0 * blocks) <= 0.0015);
        // Beyond the standard: single precision leaves no more than a stray wrong rounding.
        assert!(squares <= 64, "{squares} wrong samples of 640000");
    }

    #[test]
    fn ieee_1180_accuracy() {
        for (low, high) in [(256, 255), (5, 5), (300, 300)] {
            ieee_1180(low, high, 1);
            ieee_1180(low, high, -1);
        }
    }

    #[test]
    fn zeros_stay_zero() {
        assert_eq!(inverse_dct(&[[0.0; 8]; 8]), [[0; 8]; 8]);
    }

    #[test]
    fn dc_alone_is_flat_and_rounds_halves_up() {
        for dc in -2048_i16..=2047 {
            let mut coefficients = [[0.0; 8]; 8];
            coefficients[0][0] = f32::from(dc);
            let want = ((dc + 4) >> 3).clamp(-256, 255);
            assert_eq!(inverse_dct(&coefficients), [[want; 8]; 8], "dc {dc}");
        }
    }

    #[test]
    fn extreme_input_saturates() {
        let out = inverse_dct(&[[2047.0; 8]; 8]);
        assert_eq!(out[0][0], 255);
        assert!(
            out.iter()
                .flatten()
                .all(|value| (-256..=255).contains(value))
        );
        assert_eq!(inverse_dct(&[[-2048.0; 8]; 8])[0][0], -256);
    }
}
