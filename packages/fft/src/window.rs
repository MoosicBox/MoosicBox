//! Window functions for spectral analysis.

use alloc::{vec, vec::Vec};
use core::f64::consts::TAU;

use crate::math;

/// A window function: a taper applied to a block of samples before transforming it, so the
/// block's abrupt ends don't smear energy across the spectrum.
///
/// All four are generalized cosine windows,
/// `w(x) = a₀ − a₁·cos(2πx) + a₂·cos(4πx)` for `x` across the window.
///
/// # Examples
///
/// ```rust
/// use moosicbox_fft::Window;
///
/// let hann = Window::Hann.periodic(4);
/// assert_eq!(hann.len(), 4);
/// assert!((hann[2] - 1.0).abs() < 1e-15);
/// assert!((Window::Hann.coherent_gain() - 0.5).abs() < f64::EPSILON);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Window {
    /// No taper: every sample weighted 1.
    Rectangular,
    /// The Hann (raised cosine) window, `0.5 − 0.5·cos(2πx)`: a good general-purpose
    /// default, with fast-falling side lobes.
    #[default]
    Hann,
    /// The Hamming window, `0.54 − 0.46·cos(2πx)`: a lower first side lobe than Hann's,
    /// falling more slowly.
    Hamming,
    /// The Blackman window, `0.42 − 0.5·cos(2πx) + 0.08·cos(4πx)`: low side lobes at the
    /// cost of a wider main lobe.
    Blackman,
}

impl Window {
    /// Every window, in declaration order.
    pub const ALL: [Self; 4] = [Self::Rectangular, Self::Hann, Self::Hamming, Self::Blackman];

    /// The cosine coefficients `[a₀, a₁, a₂]`.
    const fn coefficients(self) -> [f64; 3] {
        match self {
            Self::Rectangular => [1.0, 0.0, 0.0],
            Self::Hann => [0.5, 0.5, 0.0],
            Self::Hamming => [0.54, 0.46, 0.0],
            Self::Blackman => [0.42, 0.5, 0.08],
        }
    }

    /// The window at `x` in `[0, 1]` (one full period).
    #[must_use]
    pub fn at(self, x: f64) -> f64 {
        let [a0, a1, a2] = self.coefficients();
        let angle = TAU * x;
        math::mul_add(
            a2,
            math::cos(2.0 * angle),
            math::mul_add(a1, -math::cos(angle), a0),
        )
    }

    /// The window's `len` weights for spectral analysis: sample `i` at `x = i/len`, so the
    /// window is one period of a periodic function (the "DFT-even" form). This is the form
    /// whose [`coherent_gain`](Self::coherent_gain) is exact.
    #[must_use]
    pub fn periodic(self, len: usize) -> Vec<f64> {
        #[allow(clippy::cast_precision_loss)]
        (0..len).map(|i| self.at(i as f64 / len as f64)).collect()
    }

    /// The window's `len` weights, symmetric about the center: sample `i` at
    /// `x = i/(len − 1)`, so both ends are included (the form for filter design).
    #[must_use]
    pub fn symmetric(self, len: usize) -> Vec<f64> {
        match len {
            0 => Vec::new(),
            1 => vec![1.0],
            _ =>
            {
                #[allow(clippy::cast_precision_loss)]
                (0..len)
                    .map(|i| self.at(i as f64 / (len - 1) as f64))
                    .collect()
            }
        }
    }

    /// Multiplies `samples` by the [periodic](Self::periodic) window of their length.
    pub fn apply(self, samples: &mut [f64]) {
        let len = samples.len();
        for (i, sample) in samples.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let weight = self.at(i as f64 / len as f64);
            *sample *= weight;
        }
    }

    /// The window's coherent gain: its mean weight, by which it scales a sinusoid's peak in
    /// the spectrum (1.0 for rectangular, 0.5 for Hann, 0.54 for Hamming, 0.42 for
    /// Blackman).
    #[must_use]
    pub const fn coherent_gain(self) -> f64 {
        self.coefficients()[0]
    }

    /// The window's incoherent (power) gain: its mean squared weight, by which it scales
    /// the power of broadband noise.
    #[must_use]
    pub fn power_gain(self) -> f64 {
        let [a0, a1, a2] = self.coefficients();
        math::mul_add(0.5 * a2, a2, math::mul_add(0.5 * a1, a1, a0 * a0))
    }

    /// The window's equivalent noise bandwidth, in bins: 1.0 for rectangular, 1.5 for
    /// Hann.
    #[must_use]
    pub fn noise_bandwidth(self) -> f64 {
        self.power_gain() / (self.coherent_gain() * self.coherent_gain())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::cast_precision_loss)]
    fn mean(values: &[f64]) -> f64 {
        values.iter().sum::<f64>() / values.len() as f64
    }

    #[test]
    fn gains_match_the_periodic_weights() {
        for window in Window::ALL {
            let weights = window.periodic(64);
            assert!(
                (mean(&weights) - window.coherent_gain()).abs() < 1e-14,
                "{window:?}"
            );
            let squares: Vec<f64> = weights.iter().map(|w| w * w).collect();
            assert!(
                (mean(&squares) - window.power_gain()).abs() < 1e-14,
                "{window:?}"
            );
        }
        assert!((Window::Hann.noise_bandwidth() - 1.5).abs() < 1e-15);
        assert!((Window::Rectangular.noise_bandwidth() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn shapes() {
        let hann = Window::Hann.periodic(8);
        assert!(hann[0].abs() < 1e-15);
        assert!((hann[4] - 1.0).abs() < 1e-15);
        assert!((hann[1] - hann[7]).abs() < 1e-15);

        let symmetric = Window::Blackman.symmetric(9);
        assert!(symmetric[0].abs() < 1e-15 && symmetric[8].abs() < 1e-15);
        assert!((symmetric[4] - 1.0).abs() < 1e-15);
        assert!((Window::Hamming.symmetric(5)[0] - 0.08).abs() < 1e-15);
        assert_eq!(Window::Hann.symmetric(0), Vec::<f64>::new());
        assert_eq!(Window::Hann.symmetric(1), vec![1.0]);
        assert_eq!(Window::Rectangular.periodic(3), vec![1.0; 3]);

        let mut samples = vec![2.0; 8];
        Window::Hann.apply(&mut samples);
        for (sample, weight) in samples.iter().zip(&hann) {
            assert!((sample - 2.0 * weight).abs() < 1e-15);
        }
    }
}
