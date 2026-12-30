//! From coefficients to samples: the inverse transforms, the window, and the overlap of
//! clause 6.9.

use moosicbox_fft::{Complex, Fft};

/// Samples in a block, and coefficients of its transform.
pub const BLOCK: usize = 256;

/// The second half of a channel's last windowed block.
pub type Overlap = [f64; BLOCK];

/// An inverse transform of `2 * points * 2` samples through a complex one of `points`.
#[derive(Debug)]
struct Stage {
    fft: Fft,
    /// `-e^(2πi (8k + 1) / 32 points)`
    twiddles: Vec<Complex>,
}

impl Stage {
    #[allow(clippy::cast_precision_loss)]
    fn new(points: usize) -> Self {
        let twiddle = |k| {
            let angle = std::f64::consts::TAU * (8 * k + 1) as f64 / (32 * points) as f64;
            Complex::cis(angle).scale(-1.0)
        };
        Self {
            fft: Fft::new(points),
            twiddles: (0..points).map(twiddle).collect(),
        }
    }

    /// Transforms every `step`th coefficient from `first`, into `output`.
    #[allow(clippy::cast_precision_loss)]
    fn run(&self, coefficients: &[f64; BLOCK], first: usize, step: usize, output: &mut [Complex]) {
        let points = output.len();
        let x = |k: usize| coefficients[first + step * k];
        for (k, (value, twiddle)) in output.iter_mut().zip(&self.twiddles).enumerate() {
            *value = Complex::new(x(2 * points - 2 * k - 1), x(2 * k)) * *twiddle;
        }
        // `output` is as long as the plan, and a power of two needs no scratch memory.
        let transformed = self.fft.inverse_with_scratch(output, &mut []);
        debug_assert!(transformed.is_ok());
        for (value, twiddle) in output.iter_mut().zip(&self.twiddles) {
            // The standard's transform is not divided by its length.
            *value = value.scale(points as f64) * *twiddle;
        }
    }
}

/// Turns blocks of coefficients into samples.
#[derive(Debug)]
pub struct Transform {
    window: [f64; BLOCK],
    long: Stage,
    short: Stage,
}

impl Transform {
    pub fn new() -> Self {
        Self {
            window: window(),
            long: Stage::new(BLOCK / 2),
            short: Stage::new(BLOCK / 4),
        }
    }

    /// Transforms a block and adds the last one's `overlap`, which becomes this one's.
    ///
    /// A `split` block is two transforms of half the length, with their coefficients
    /// interleaved.
    #[allow(clippy::cast_possible_truncation)] // to the output's precision
    #[allow(clippy::suboptimal_flops)] // `mul_add` is a function call without FMA
    pub fn inverse(
        &self,
        coefficients: &[f64; BLOCK],
        split: bool,
        overlap: &mut Overlap,
        output: &mut [f32; BLOCK],
    ) {
        const HALF: usize = BLOCK / 2;
        const QUARTER: usize = BLOCK / 4;

        let mut y = [Complex::ZERO; HALF];
        if split {
            let (first, second) = y.split_at_mut(QUARTER);
            self.short.run(coefficients, 0, 2, first);
            self.short.run(coefficients, 1, 2, second);
        } else {
            self.long.run(coefficients, 0, 1, &mut y);
        }
        // Where the four quarters of the block are in `y`, ascending from `up` and descending
        // from `down`.
        let quarters = if split {
            let first = (0, QUARTER - 1);
            let second = (QUARTER, HALF - 1);
            [first, first, second, second]
        } else {
            let middle = (QUARTER, QUARTER - 1);
            let ends = (0, HALF - 1);
            [middle, ends, middle, ends]
        };
        let mut x = [0.0; 2 * BLOCK];
        for n in 0..QUARTER {
            let at = |quarter: usize| {
                let (up, down) = quarters[quarter];
                (y[up + n], y[down - n])
            };
            let (up, down) = at(0);
            x[2 * n] = -up.im;
            x[2 * n + 1] = down.re;
            let (up, down) = at(1);
            x[HALF + 2 * n] = -up.re;
            x[HALF + 2 * n + 1] = down.im;
            let (up, down) = at(2);
            x[BLOCK + 2 * n] = -up.re;
            x[BLOCK + 2 * n + 1] = down.im;
            let (up, down) = at(3);
            x[BLOCK + HALF + 2 * n] = up.im;
            x[BLOCK + HALF + 2 * n + 1] = -down.re;
        }
        let (first, second) = x.split_at(BLOCK);
        let samples = first.iter().zip(&self.window).zip(&*overlap);
        for (output, ((x, window), overlap)) in output.iter_mut().zip(samples) {
            *output = (2.0 * (x * window + overlap)) as f32;
        }
        let samples = second.iter().zip(self.window.iter().rev());
        for (overlap, (x, window)) in overlap.iter_mut().zip(samples) {
            *overlap = x * window;
        }
    }
}

/// The rising half of the window (table 6.33): Kaiser-Bessel-derived, with alpha 5.
#[allow(clippy::cast_precision_loss)]
fn window() -> [f64; BLOCK] {
    let kaiser = |n: usize| {
        let x = (2.0 * n as f64 / BLOCK as f64) - 1.0;
        bessel(std::f64::consts::PI * 5.0 * x.mul_add(-x, 1.0).max(0.0).sqrt())
    };
    let total: f64 = (0..=BLOCK).map(kaiser).sum();
    let mut sum = 0.0;
    std::array::from_fn(|n| {
        sum += kaiser(n);
        (sum / total).sqrt()
    })
}

/// The modified Bessel function of the first kind and order 0.
fn bessel(x: f64) -> f64 {
    let quarter = x * x / 4.0;
    let (mut sum, mut term) = (1.0, 1.0);
    // Enough terms for the largest argument there is, 5π.
    for k in 1..50 {
        term *= quarter / f64::from(k * k);
        sum += term;
    }
    sum
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{PI, TAU};

    use super::*;

    #[allow(clippy::approx_constant)] // one is near a quarter of pi
    const TABLE: [f64; 256] = [
        0.00014, 0.00024, 0.00037, 0.00051, 0.00067, 0.00086, 0.00107, 0.00130, 0.00157, 0.00187,
        0.00220, 0.00256, 0.00297, 0.00341, 0.00390, 0.00443, 0.00501, 0.00564, 0.00632, 0.00706,
        0.00785, 0.00871, 0.00962, 0.01061, 0.01166, 0.01279, 0.01399, 0.01526, 0.01662, 0.01806,
        0.01959, 0.02121, 0.02292, 0.02472, 0.02662, 0.02863, 0.03073, 0.03294, 0.03527, 0.03770,
        0.04025, 0.04292, 0.04571, 0.04862, 0.05165, 0.05481, 0.05810, 0.06153, 0.06508, 0.06878,
        0.07261, 0.07658, 0.08069, 0.08495, 0.08935, 0.09389, 0.09859, 0.10343, 0.10842, 0.11356,
        0.11885, 0.12429, 0.12988, 0.13563, 0.14152, 0.14757, 0.15376, 0.16011, 0.16661, 0.17325,
        0.18005, 0.18699, 0.19407, 0.20130, 0.20867, 0.21618, 0.22382, 0.23161, 0.23952, 0.24757,
        0.25574, 0.26404, 0.27246, 0.28100, 0.28965, 0.29841, 0.30729, 0.31626, 0.32533, 0.33450,
        0.34376, 0.35311, 0.36253, 0.37204, 0.38161, 0.39126, 0.40096, 0.41072, 0.42054, 0.43040,
        0.44030, 0.45023, 0.46020, 0.47019, 0.48020, 0.49022, 0.50025, 0.51028, 0.52031, 0.53033,
        0.54033, 0.55031, 0.56026, 0.57019, 0.58007, 0.58991, 0.59970, 0.60944, 0.61912, 0.62873,
        0.63827, 0.64774, 0.65713, 0.66643, 0.67564, 0.68476, 0.69377, 0.70269, 0.71150, 0.72019,
        0.72877, 0.73723, 0.74557, 0.75378, 0.76186, 0.76981, 0.77762, 0.78530, 0.79283, 0.80022,
        0.80747, 0.81457, 0.82151, 0.82831, 0.83496, 0.84145, 0.84779, 0.85398, 0.86001, 0.86588,
        0.87160, 0.87716, 0.88257, 0.88782, 0.89291, 0.89785, 0.90264, 0.90728, 0.91176, 0.91610,
        0.92028, 0.92432, 0.92822, 0.93197, 0.93558, 0.93906, 0.94240, 0.94560, 0.94867, 0.95162,
        0.95444, 0.95713, 0.95971, 0.96217, 0.96451, 0.96674, 0.96887, 0.97089, 0.97281, 0.97463,
        0.97635, 0.97799, 0.97953, 0.98099, 0.98236, 0.98366, 0.98488, 0.98602, 0.98710, 0.98811,
        0.98905, 0.98994, 0.99076, 0.99153, 0.99225, 0.99291, 0.99353, 0.99411, 0.99464, 0.99513,
        0.99558, 0.99600, 0.99639, 0.99674, 0.99706, 0.99736, 0.99763, 0.99788, 0.99811, 0.99831,
        0.99850, 0.99867, 0.99882, 0.99895, 0.99908, 0.99919, 0.99929, 0.99938, 0.99946, 0.99953,
        0.99959, 0.99965, 0.99969, 0.99974, 0.99978, 0.99981, 0.99984, 0.99986, 0.99988, 0.99990,
        0.99992, 0.99993, 0.99994, 0.99995, 0.99996, 0.99997, 0.99998, 0.99998, 0.99998, 0.99999,
        0.99999, 0.99999, 0.99999, 1.00000, 1.00000, 1.00000, 1.00000, 1.00000, 1.00000, 1.00000,
        1.00000, 1.00000, 1.00000, 1.00000, 1.00000, 1.00000,
    ];

    /// The transform an encoder does (ATSC A/52, 8.2.3.2), from its definition: of `block`,
    /// windowed, into one spectrum or two interleaved ones.
    #[allow(clippy::cast_precision_loss)]
    fn forward(block: &[f64], split: bool) -> [f64; BLOCK] {
        let window = window();
        let windowed: Vec<f64> = block
            .iter()
            .zip(window.iter().chain(window.iter().rev()))
            .map(|(x, w)| x * w)
            .collect();
        let transform = |x: &[f64], k: usize, alpha: f64| {
            let size = x.len() as f64;
            let k = (2 * k + 1) as f64;
            let sum: f64 = x
                .iter()
                .enumerate()
                .map(|(n, x)| {
                    let phase = PI / 4.0 * k * (1.0 + alpha);
                    x * (TAU / (4.0 * size))
                        .mul_add((2 * n + 1) as f64 * k, phase)
                        .cos()
                })
                .sum();
            -2.0 / size * sum
        };
        std::array::from_fn(|k| {
            if split {
                let (first, second) = windowed.split_at(BLOCK);
                if k % 2 == 0 {
                    transform(first, k / 2, -1.0)
                } else {
                    transform(second, k / 2, 1.0)
                }
            } else {
                transform(&windowed, k, 0.0)
            }
        })
    }

    #[test]
    fn the_window_is_the_standards() {
        for (n, (computed, table)) in window().iter().zip(TABLE).enumerate() {
            assert!(
                (computed - table).abs() < 0.6e-5,
                "{n}: {computed}, {table}"
            );
        }
    }

    #[test]
    fn forward_and_back_is_the_same_signal() {
        let mut state = 1_u32;
        let signal: Vec<f64> = (0..BLOCK * 9)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                f64::from(state >> 8) / f64::from(1 << 23) - 1.0
            })
            .collect();
        let transform = Transform::new();
        let mut overlap = [0.0; BLOCK];
        let mut output = [0.0; BLOCK];
        // Long and short blocks after each other in every order.
        let split = [false, false, true, true, false, true, false, false];
        for (index, split) in split.into_iter().enumerate() {
            let block = &signal[index * BLOCK..(index + 2) * BLOCK];
            transform.inverse(&forward(block, split), split, &mut overlap, &mut output);
            if index == 0 {
                continue;
            }
            for (n, (output, input)) in output.iter().zip(block).enumerate() {
                let error = (f64::from(*output) - input).abs();
                assert!(error < 1e-6, "block {index}, sample {n}: off by {error}");
            }
        }
    }
}
