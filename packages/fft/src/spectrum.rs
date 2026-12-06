//! Turning transform bins into magnitudes, powers, levels, and frequencies.

use alloc::vec::Vec;

use crate::{Complex, Window, math};

/// Each bin's magnitude `|X[k]|`.
#[must_use]
pub fn magnitudes(bins: &[Complex]) -> Vec<f64> {
    bins.iter().map(|bin| bin.norm()).collect()
}

/// Each bin's power `|X[k]|²`.
#[must_use]
pub fn powers(bins: &[Complex]) -> Vec<f64> {
    bins.iter().map(|bin| bin.norm_sqr()).collect()
}

/// The single-sided amplitude spectrum of a windowed real signal's bins.
///
/// `bins` are the first bins of a `len`-point transform of a real signal windowed by
/// `window`; each bin's magnitude is scaled so a sinusoid of amplitude `A` centered on a
/// bin reads `A` there. Interior bins are scaled by `2 / (len · coherent gain)`, counting their mirrored
/// negative-frequency twin; DC, and Nyquist when `len` is even, by `1 / (len · coherent
/// gain)`. `bins` is typically a [`RealFft`](crate::RealFft) output.
///
/// # Examples
///
/// ```rust
/// use moosicbox_fft::{Complex, RealFft, Window, spectrum};
///
/// let len = 64;
/// let mut signal: Vec<f64> = (0..len)
///     .map(|i| 0.25 * (std::f64::consts::TAU * 8.0 * f64::from(i) / f64::from(len)).sin())
///     .collect();
/// Window::Hann.apply(&mut signal);
/// let fft = RealFft::new(signal.len())?;
/// let mut bins = vec![Complex::ZERO; fft.spectrum_len()];
/// fft.forward(&signal, &mut bins)?;
/// let amplitudes = spectrum::amplitudes(&bins, signal.len(), Window::Hann);
/// assert!((amplitudes[8] - 0.25).abs() < 1e-12);
/// # Ok::<(), moosicbox_fft::FftError>(())
/// ```
#[must_use]
pub fn amplitudes(bins: &[Complex], len: usize, window: Window) -> Vec<f64> {
    #[allow(clippy::cast_precision_loss)]
    let single = (len as f64 * window.coherent_gain()).recip();
    bins.iter()
        .enumerate()
        .map(|(k, bin)| {
            let edge = k == 0 || (len.is_multiple_of(2) && k == len / 2);
            bin.norm() * if edge { single } else { 2.0 * single }
        })
        .collect()
}

/// `amplitude` relative to `reference` in decibels: `20·log10(amplitude / reference)`
/// (negative infinity for an amplitude of 0).
#[must_use]
pub fn amplitude_to_db(amplitude: f64, reference: f64) -> f64 {
    20.0 * math::log10(amplitude / reference)
}

/// `power` relative to `reference` in decibels: `10·log10(power / reference)` (negative
/// infinity for a power of 0).
#[must_use]
pub fn power_to_db(power: f64, reference: f64) -> f64 {
    10.0 * math::log10(power / reference)
}

/// Each bin's magnitude relative to `reference` in decibels, no lower than `floor_db`.
#[must_use]
pub fn magnitudes_db(bins: &[Complex], reference: f64, floor_db: f64) -> Vec<f64> {
    bins.iter()
        .map(|bin| amplitude_to_db(bin.norm(), reference).max(floor_db))
        .collect()
}

/// The frequency of bin `bin` of a `len`-point transform of a signal sampled at
/// `sample_rate`: `bin · sample_rate / len` (in the sample rate's unit, typically Hz).
///
/// Bins above `len / 2` alias the negative frequencies `(bin − len) · sample_rate / len`.
#[must_use]
pub fn bin_frequency(bin: usize, len: usize, sample_rate: f64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let frequency = bin as f64 * sample_rate / len as f64;
    frequency
}

/// The frequencies of the `len / 2 + 1` non-negative-frequency bins of a `len`-point
/// transform (as a [`RealFft`](crate::RealFft) returns them), DC through Nyquist.
#[must_use]
pub fn bin_frequencies(len: usize, sample_rate: f64) -> Vec<f64> {
    (0..=len / 2)
        .map(|bin| bin_frequency(bin, len, sample_rate))
        .collect()
}

/// The (fractional) bin of a `len`-point transform at which `frequency` falls:
/// `frequency · len / sample_rate`.
#[must_use]
pub fn frequency_bin(frequency: f64, len: usize, sample_rate: f64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let bin = frequency * len as f64 / sample_rate;
    bin
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnitudes_powers_and_levels() {
        let bins = [Complex::new(3.0, 4.0), Complex::ZERO];
        assert_eq!(magnitudes(&bins), vec![5.0, 0.0]);
        assert_eq!(powers(&bins), vec![25.0, 0.0]);
        assert!((amplitude_to_db(0.1, 1.0) + 20.0).abs() < 1e-12);
        assert!((power_to_db(0.01, 1.0) + 20.0).abs() < 1e-12);
        assert_eq!(amplitude_to_db(0.0, 1.0), f64::NEG_INFINITY);
        let levels = magnitudes_db(&bins, 50.0, -90.0);
        assert!((levels[0] + 20.0).abs() < 1e-12);
        assert!((levels[1] + 90.0).abs() < f64::EPSILON);
    }

    #[test]
    fn amplitudes_scale_edges_and_interior() {
        let bins = [Complex::new(8.0, 0.0); 5];
        assert_eq!(
            amplitudes(&bins, 8, Window::Rectangular),
            vec![1.0, 2.0, 2.0, 2.0, 1.0]
        );
        assert_eq!(
            amplitudes(&bins[..4], 7, Window::Hann),
            vec![
                2.0 / 7.0 * 8.0,
                4.0 / 7.0 * 8.0,
                4.0 / 7.0 * 8.0,
                4.0 / 7.0 * 8.0
            ]
        );
    }

    #[test]
    fn frequencies() {
        assert!((bin_frequency(1, 1024, 48_000.0) - 46.875).abs() < f64::EPSILON);
        assert_eq!(bin_frequencies(4, 8.0), vec![0.0, 2.0, 4.0]);
        assert!((frequency_bin(1_000.0, 4096, 48_000.0) - 85.333_333_333_333_33).abs() < 1e-9);
    }
}
