//! The synthesis filter banks (clause C.3.6) and the LFE interpolation (clause C.3.7).
//!
//! The cosine modulation is factored into half-size transforms. The order of the rounding and
//! clipping steps matters: lossless streams are bit-exact only with these.

use std::{f64::consts::PI, sync::LazyLock};

use crate::{
    fixed::{clip24, mul, round_shift},
    tables,
};

/// The modulation is computed directly at this size.
const BASE: usize = 8;

/// Filter calls the window spans.
const SLOTS: usize = 16;

/// Which prototype filter a channel is reconstructed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    Perfect32,
    NonPerfect32,
    Wide64,
}

impl Window {
    pub const fn bands(self) -> usize {
        match self {
            Self::Perfect32 | Self::NonPerfect32 => 32,
            Self::Wide64 => 64,
        }
    }

    const fn taps(self) -> &'static [i32] {
        match self {
            Self::Perfect32 => &tables::WINDOW_32_PERFECT,
            Self::NonPerfect32 => &tables::WINDOW_32_NON_PERFECT,
            Self::Wide64 => &tables::WINDOW_64,
        }
    }

    /// Fractional bits of the window multiplication.
    const fn fraction(self) -> u32 {
        match self {
            Self::Perfect32 | Self::NonPerfect32 => 21,
            Self::Wide64 => 20,
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn q23(value: f64) -> i32 {
    (value * f64::from(1 << 23)).round() as i32
}

#[allow(clippy::cast_precision_loss)]
const fn real(value: usize) -> f64 {
    value as f64
}

struct Cosines {
    /// cos((2i + 1)(2k + 1)π / 4N) for the base size.
    odd: [[i32; BASE]; BASE],
    /// cos(i(2k + 1)π / 2N) for the base size.
    even: [[i32; BASE]; BASE],
    /// Factors joining two half-size odd transforms, for sizes 16 and 32.
    join_odd: [Vec<i32>; 2],
    /// Factors joining two half-size even transforms, for sizes 16 and 32.
    join_even: [Vec<i32>; 2],
    /// Factors of the last stage, for 32 and 64 bands.
    last: [Vec<i32>; 2],
}

fn join_odd(size: usize, gain: f64) -> Vec<i32> {
    let angle = |k: usize| real(2 * k + 1) * PI / real(4 * size);
    (0..size)
        .map(|k| {
            if k < size / 2 {
                q23(gain * 0.5 / angle(k).cos())
            } else {
                -q23(gain * 0.5 / angle(size - 1 - k).sin())
            }
        })
        .collect()
}

fn join_even(size: usize) -> Vec<i32> {
    (0..size / 2)
        .map(|k| q23(0.5 / (real(2 * k + 1) * PI / real(2 * size)).cos()))
        .collect()
}

/// Applies the places where the factors of existing decoders differ from the exactly rounded ones,
/// found by measuring impulse responses. Lossless streams are encoded against these.
fn adjust<const N: usize>(mut factors: Vec<i32>, corrections: [(usize, i32); N]) -> Vec<i32> {
    for (index, correction) in corrections {
        factors[index] += correction;
    }
    factors
}

static COSINES: LazyLock<Cosines> = LazyLock::new(|| Cosines {
    odd: std::array::from_fn(|k| {
        std::array::from_fn(|i| q23((real((2 * i + 1) * (2 * k + 1)) * PI / 32.0).cos()))
    }),
    even: std::array::from_fn(|k| {
        std::array::from_fn(|i| q23((real(i * (2 * k + 1)) * PI / 16.0).cos()))
    }),
    join_odd: [
        adjust(join_odd(16, 1.0), [(11, -1), (12, -1), (13, -2), (14, -1)]),
        adjust(
            join_odd(32, 1.0),
            [
                (21, -1),
                (22, 1),
                (23, -1),
                (25, 1),
                (27, -1),
                (28, 1),
                (29, 1),
                (30, -3),
                (31, -3),
            ],
        ),
    ],
    join_even: [
        adjust(join_even(16), [(5, 1)]),
        adjust(join_even(32), [(11, 1), (12, 1), (13, 2), (14, 1)]),
    ],
    last: [
        adjust(join_odd(32, 0.25), [(30, -1), (31, -1)]),
        adjust(
            join_odd(64, std::f64::consts::SQRT_2 / 8.0),
            [(61, 1), (62, 1), (63, 2)],
        ),
    ],
});

#[allow(clippy::cast_possible_truncation)]
fn base(matrix: &[[i32; BASE]; BASE], input: &[i32], output: &mut [i32]) {
    for (out, row) in output.iter_mut().zip(matrix) {
        let sum = row
            .iter()
            .zip(input)
            .map(|(&factor, &value)| i64::from(factor) * i64::from(value))
            .sum();
        *out = round_shift(sum, 23) as i32;
    }
}

fn clip_all(values: &mut [i32]) {
    for value in values {
        *value = clip24(i64::from(*value));
    }
}

/// Sums of neighbours, each pair once.
fn pairs(input: &[i32], output: &mut [i32]) {
    for (out, pair) in output.iter_mut().zip(input.as_chunks::<2>().0) {
        *out = pair[0] + pair[1];
    }
}

/// Sums of neighbours shifted by one: the first value stands alone.
fn shifted_pairs(input: &[i32], output: &mut [i32]) {
    output[0] = input[0];
    for (out, pair) in output[1..].iter_mut().zip(input[1..].as_chunks::<2>().0) {
        *out = pair[0] + pair[1];
    }
}

/// Σ x\[i\] cos((2i + 1)(2k + 1)π / 4N), clipped to 24 bits.
fn odd_transform(cosines: &Cosines, input: &[i32], output: &mut [i32]) {
    let size = input.len();
    if size == BASE {
        base(&cosines.odd, input, output);
    } else {
        let factors = &cosines.join_odd[usize::from(size == 32)];
        join_odd_halves(cosines, factors, input, output);
    }
    clip_all(output);
}

/// The step from two half-size transforms to an odd one; also the last stage of the filter bank.
fn join_odd_halves(cosines: &Cosines, factors: &[i32], input: &[i32], output: &mut [i32]) {
    let half = input.len() / 2;
    let mut folded = [0; 32];
    let mut a = [0; 32];
    let mut b = [0; 32];
    pairs(input, &mut folded[..half]);
    clip_all(&mut folded[..half]);
    odd_transform(cosines, &folded[..half], &mut a[..half]);
    shifted_pairs(input, &mut folded[..half]);
    clip_all(&mut folded[..half]);
    even_transform(cosines, &folded[..half], &mut b[..half]);
    for k in 0..half {
        output[k] = mul(factors[k], a[k] + b[k], 23);
        let mirror = 2 * half - 1 - k;
        output[mirror] = mul(factors[mirror], a[k] - b[k], 23);
    }
}

/// Σ x\[i\] cos(i(2k + 1)π / 2N), clipped to 24 bits.
fn even_transform(cosines: &Cosines, input: &[i32], output: &mut [i32]) {
    let size = input.len();
    if size == BASE {
        base(&cosines.even, input, output);
        clip_all(output);
        return;
    }
    let half = size / 2;
    let factors = &cosines.join_even[usize::from(size == 32)];
    let mut folded = [0; 16];
    let mut even = [0; 16];
    let mut odd = [0; 16];
    for (out, pair) in folded.iter_mut().zip(input.as_chunks::<2>().0) {
        *out = pair[0];
    }
    clip_all(&mut folded[..half]);
    even_transform(cosines, &folded[..half], &mut even[..half]);
    folded[0] = input[1];
    for m in 1..half {
        folded[m] = input[2 * m - 1] + input[2 * m + 1];
    }
    clip_all(&mut folded[..half]);
    even_transform(cosines, &folded[..half], &mut odd[..half]);
    for k in 0..half {
        let odd = mul(factors[k], odd[k], 23);
        output[k] = even[k] + odd;
        output[size - 1 - k] = even[k] - odd;
    }
    clip_all(output);
}

/// The state of one channel's synthesis filter bank.
#[derive(Debug, Clone)]
pub struct Synthesis {
    window: Window,
    /// The last 16 modulated inputs, as a ring of slots.
    history: Vec<i32>,
    slot: usize,
    overlap: Vec<i32>,
}

impl Synthesis {
    pub fn new(window: Window) -> Self {
        Self {
            window,
            history: vec![0; SLOTS * window.bands()],
            slot: 0,
            overlap: vec![0; window.bands()],
        }
    }

    /// Switches the prototype filter. The state survives as long as the band count stays.
    pub fn set_window(&mut self, window: Window) {
        if window.bands() == self.window.bands() {
            self.window = window;
        } else {
            *self = Self::new(window);
        }
    }

    /// Turns one sample of every subband into as many output samples.
    pub fn process(&mut self, input: &[i32], output: &mut [i32]) {
        let bands = self.window.bands();
        debug_assert!(input.len() == bands && output.len() == bands);
        self.slot = (self.slot + SLOTS - 1) % SLOTS;
        modulate(
            input,
            &mut self.history[self.slot * bands..(self.slot + 1) * bands],
        );

        let half = bands / 2;
        let taps = self.window.taps();
        let fraction = self.window.fraction();
        let mut sums = [0_i64; 128];
        let (now, next) = sums[..2 * bands].split_at_mut(bands);
        for (sum, &overlap) in now.iter_mut().zip(&self.overlap) {
            *sum = i64::from(overlap) << fraction;
        }
        for (j, taps) in taps.chunks_exact(2 * bands).enumerate() {
            let slot = (self.slot + 2 * j) % SLOTS;
            let (differences, totals) =
                self.history[slot * bands..(slot + 1) * bands].split_at(half);
            let product = |tap: usize, value: i32| i64::from(taps[tap]) * i64::from(value);
            for i in 0..half {
                let mirror = half - 1 - i;
                now[i] += product(i, differences[i]);
                now[half + i] -= product(half + i, differences[mirror]);
                next[i] -= product(bands + i, totals[i]);
                next[half + i] -= product(bands + half + i, totals[mirror]);
            }
        }
        for (out, &sum) in output.iter_mut().zip(&*now) {
            *out = clip24(round_shift(sum, fraction));
        }
        for (overlap, &sum) in self.overlap.iter_mut().zip(&*next) {
            #[allow(clippy::cast_possible_truncation)]
            let sum = round_shift(sum, fraction) as i32;
            *overlap = sum;
        }
    }
}

/// The cosine modulation: differences of mirrored outputs in the first half, sums in the second.
fn modulate(input: &[i32], output: &mut [i32]) {
    let bands = input.len();
    let half = bands / 2;
    let cosines = &*COSINES;
    let magnitude = input
        .iter()
        .map(|value| i64::from(value.unsigned_abs()))
        .sum::<i64>();
    let shift = if magnitude > 0x40_0000 { 2 } else { 0 };
    let mut scaled = [0; 64];
    for (out, &value) in scaled.iter_mut().zip(input) {
        #[allow(clippy::cast_possible_truncation)]
        let value = round_shift(i64::from(value), shift) as i32;
        *out = value;
    }
    let mut full = [0; 64];
    join_odd_halves(
        cosines,
        &cosines.last[usize::from(bands == 64)],
        &scaled[..bands],
        &mut full[..bands],
    );
    for value in &mut full[..bands] {
        *value = clip24(i64::from(*value) << shift);
    }
    for i in 0..half {
        let (a, b) = (i64::from(full[i]), i64::from(full[bands - 1 - i]));
        output[i] = clip24(a - b);
        output[half + i] = clip24(a + b);
    }
}

/// Decimated LFE samples the interpolation filter looks back on, including the current one.
pub const LFE_HISTORY: usize = 8;

/// Which filter interpolates the LFE channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LfeFilter {
    By64,
    By128,
    /// The filter lossless streams are relative to.
    Lossless64,
}

impl LfeFilter {
    const fn factor(self) -> usize {
        match self {
            Self::By64 | Self::Lossless64 => 64,
            Self::By128 => 128,
        }
    }

    const fn taps(self) -> &'static [i32; 512] {
        match self {
            Self::By64 => &tables::LFE_FIR_64,
            Self::By128 => &tables::LFE_FIR_128,
            Self::Lossless64 => &tables::LFE_FIR_LOSSLESS,
        }
    }

    /// Fractional bits of the taps. Lossless streams need the rounding of 23 bits, which costs
    /// lossy ones two steps.
    const fn fraction(self) -> u32 {
        match self {
            Self::By64 => 30,
            Self::By128 | Self::Lossless64 => 23,
        }
    }
}

/// Interpolates LFE samples. `samples` starts with [`LFE_HISTORY`] samples of the previous
/// frame.
pub fn interpolate_lfe(samples: &[i32], filter: LfeFilter, output: &mut [i32]) {
    let (factor, taps) = (filter.factor(), filter.taps());
    for (n, block) in output.chunks_exact_mut(factor).enumerate() {
        let newest = LFE_HISTORY + n;
        for (k, out) in block.iter_mut().enumerate() {
            let sum = taps[k..]
                .iter()
                .step_by(factor)
                .enumerate()
                .map(|(j, &tap)| i64::from(tap) * i64::from(samples[newest - j]))
                .sum();
            *out = clip24(round_shift(sum, filter.fraction()));
        }
    }
}

/// Doubles the sampling rate of an interpolated LFE channel for the 96 kHz extension
/// (table 6-11, scaled to unity gain). `previous` carries the last input across frames.
pub fn double_lfe(input: &[i32], previous: &mut i32, output: &mut [i32]) {
    const OUTER: i64 = 2_097_471;
    const INNER: i64 = 6_291_137;
    for (pair, &current) in output.as_chunks_mut::<2>().0.iter_mut().zip(input) {
        let (a, b) = (i64::from(current), i64::from(*previous));
        pair[0] = clip24(round_shift(a * OUTER + b * INNER, 23));
        pair[1] = clip24(round_shift(a * INNER + b * OUTER, 23));
        *previous = current;
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    /// The modulation as clause C.3.6 writes it down.
    fn reference(input: &[i32]) -> Vec<f64> {
        let bands = input.len();
        let half = bands / 2;
        let x = |i: usize| f64::from(input[i]);
        let gain = if bands == 32 {
            0.25
        } else {
            std::f64::consts::SQRT_2 / 8.0
        };
        let mut full = vec![0.0; bands];
        for k in 0..half {
            let angle = real(2 * k + 1) * PI / real(4 * bands);
            let a: f64 = (0..half)
                .map(|i| {
                    (x(2 * i) + x(2 * i + 1))
                        * (real((2 * i + 1) * (2 * k + 1)) * PI / real(2 * bands)).cos()
                })
                .sum();
            let b: f64 = (0..half)
                .map(|i| {
                    let pair = x(2 * i) + if i == 0 { 0.0 } else { x(2 * i - 1) };
                    pair * (real(i * (2 * k + 1)) * PI / real(bands)).cos()
                })
                .sum();
            full[k] = gain * 0.5 / angle.cos() * (a + b);
            full[bands - 1 - k] = -gain * 0.5 / angle.sin() * (a - b);
        }
        (0..half)
            .map(|i| full[i] - full[bands - 1 - i])
            .chain((0..half).map(|i| full[i] + full[bands - 1 - i]))
            .collect()
    }

    #[test]
    fn modulation_matches_the_direct_formula() {
        for bands in [32, 64] {
            let input = (0..bands)
                .map(|i| ((i * 7919 + 13) % 4001 - 2000) * 40)
                .collect::<Vec<i32>>();
            let mut output = vec![0; input.len()];
            modulate(&input, &mut output);
            for (&got, want) in output.iter().zip(reference(&input)) {
                // Rounding between the stages, which some of them amplify.
                assert!((f64::from(got) - want).abs() < 4.0, "{got} {want}");
            }
        }
    }

    #[test]
    fn a_constant_in_the_lowest_band_has_the_same_level_in_every_bank() {
        let level = |window: Window| {
            let mut bank = Synthesis::new(window);
            let mut input = vec![0; window.bands()];
            input[0] = 100_000;
            let mut output = vec![0; window.bands()];
            let mut peak = 0;
            for n in 0..64 {
                bank.process(&input, &mut output);
                if n > 32 {
                    peak = output
                        .iter()
                        .fold(peak, |peak, value| peak.max(value.abs()));
                }
            }
            peak
        };
        let narrow = level(Window::Perfect32);
        assert!((90_000..200_000).contains(&narrow), "{narrow}");
        for other in [Window::NonPerfect32, Window::Wide64] {
            let other = level(other);
            // The prototype filters themselves differ by 0.3 %.
            assert!((other - narrow).abs() < narrow / 250, "{other} {narrow}");
        }
    }

    #[test]
    fn lfe_interpolation_keeps_the_level() {
        /// The gain of the filters themselves varies by this between output samples: 66 of the
        /// 500,000 for the first, 140 for the second and 179 for the last.
        const RIPPLE: i32 = 180;

        for filter in [LfeFilter::By64, LfeFilter::By128, LfeFilter::Lossless64] {
            let factor = filter.factor();
            let samples = [500_000; LFE_HISTORY + 4];
            let mut output = vec![0; 4 * factor];
            interpolate_lfe(&samples, filter, &mut output);
            assert!(output.iter().all(|value| (value - 500_000).abs() < RIPPLE));
            let mut doubled = vec![0; 8 * factor];
            let mut previous = 500_000;
            double_lfe(&output, &mut previous, &mut doubled);
            assert!(doubled.iter().all(|value| (value - 500_000).abs() < RIPPLE));
        }
    }

    #[test]
    fn full_scale_input_stays_within_24_bits() {
        let mut bank = Synthesis::new(Window::NonPerfect32);
        let mut output = [0; 32];
        for _ in 0..40 {
            bank.process(&[8_388_607; 32], &mut output);
            assert!(
                output
                    .iter()
                    .all(|value| (-8_388_608..=8_388_607).contains(value))
            );
        }
        assert_eq!(output.len(), 32);
    }
}
