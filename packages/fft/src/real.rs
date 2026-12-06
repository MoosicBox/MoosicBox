//! Real-input FFT plans.

use alloc::{vec, vec::Vec};
use core::f64::consts::TAU;

use crate::{Complex, Fft, FftError};

/// A reusable plan for the DFT of real signals of one even length `n`.
///
/// A real signal's spectrum is conjugate-symmetric (`X[n − k] = conj(X[k])`), so only its
/// `n/2 + 1` non-negative-frequency bins, DC through Nyquist, carry information. The plan
/// computes them with one complex transform of half the length: the signal's even and odd
/// samples are packed as the real and imaginary parts of `n/2` complex points, transformed,
/// and separated again with a final twiddle pass. That makes it about twice as fast as a
/// complex transform of the same signal.
///
/// The bins are exactly those of the complex forward transform ([`Fft::forward`]) of the
/// signal; [`inverse`](Self::inverse) is scaled by `1/n` and recovers the signal.
///
/// # Examples
///
/// ```rust
/// use moosicbox_fft::{Complex, RealFft};
///
/// let fft = RealFft::new(8)?;
/// let signal = [1.0, 0.0, -1.0, 0.0, 1.0, 0.0, -1.0, 0.0]; // a quarter-rate cosine
/// let mut bins = vec![Complex::ZERO; fft.spectrum_len()];
/// fft.forward(&signal, &mut bins)?;
/// assert!((bins[2].re - 4.0).abs() < 1e-12);
///
/// let mut restored = [0.0; 8];
/// fft.inverse(&mut bins, &mut restored)?;
/// assert!(restored.iter().zip(&signal).all(|(a, b)| (a - b).abs() < 1e-12));
/// # Ok::<(), moosicbox_fft::FftError>(())
/// ```
#[derive(Debug, Clone)]
pub struct RealFft {
    len: usize,
    half: Fft,
    /// `e^(−2πi·k/n)` for `k` in `0..=n/4`.
    twiddles: Vec<Complex>,
}

impl RealFft {
    /// A plan for real signals of `len` samples.
    ///
    /// # Errors
    ///
    /// * [`FftError::InvalidRealLength`] if `len` is odd or zero
    pub fn new(len: usize) -> Result<Self, FftError> {
        if len == 0 || !len.is_multiple_of(2) {
            return Err(FftError::InvalidRealLength(len));
        }
        let half = len / 2;
        #[allow(clippy::cast_precision_loss)]
        let twiddles = (0..=half / 2)
            .map(|k| Complex::cis(-TAU * k as f64 / len as f64))
            .collect();
        Ok(Self {
            len,
            half: Fft::new(half),
            twiddles,
        })
    }

    /// The number of real samples this plan transforms.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Always `false`: a real plan transforms at least two samples.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        false
    }

    /// The number of bins in a spectrum: `n/2 + 1`, DC through Nyquist.
    #[must_use]
    pub const fn spectrum_len(&self) -> usize {
        self.len / 2 + 1
    }

    /// The scratch buffer length the `*_with_scratch` transforms need (0 when `n/2` is a
    /// power of two).
    #[must_use]
    pub fn scratch_len(&self) -> usize {
        self.half.scratch_len()
    }

    /// The non-negative-frequency bins of `input`'s spectrum, written to `output`.
    ///
    /// Allocates a scratch buffer unless `n/2` is a power of two; see
    /// [`forward_with_scratch`](Self::forward_with_scratch) to reuse one instead.
    ///
    /// # Errors
    ///
    /// * [`FftError::LengthMismatch`] if `input` does not hold [`len`](Self::len) samples
    ///   or `output` does not hold [`spectrum_len`](Self::spectrum_len) bins
    pub fn forward(&self, input: &[f64], output: &mut [Complex]) -> Result<(), FftError> {
        let mut scratch = vec![Complex::ZERO; self.scratch_len()];
        self.forward_with_scratch(input, output, &mut scratch)
    }

    /// The signal whose non-negative-frequency bins are `input`, written to `output` and
    /// scaled by `1/n`.
    ///
    /// The imaginary parts of the DC and Nyquist bins are ignored (a real signal's are
    /// zero). `input` is used as working memory: its contents on return are unspecified.
    ///
    /// Allocates a scratch buffer unless `n/2` is a power of two; see
    /// [`inverse_with_scratch`](Self::inverse_with_scratch) to reuse one instead.
    ///
    /// # Errors
    ///
    /// * [`FftError::LengthMismatch`] if `input` does not hold
    ///   [`spectrum_len`](Self::spectrum_len) bins or `output` does not hold
    ///   [`len`](Self::len) samples
    pub fn inverse(&self, input: &mut [Complex], output: &mut [f64]) -> Result<(), FftError> {
        let mut scratch = vec![Complex::ZERO; self.scratch_len()];
        self.inverse_with_scratch(input, output, &mut scratch)
    }

    /// [`forward`](Self::forward), using `scratch` as working memory.
    ///
    /// # Errors
    ///
    /// * [`FftError::LengthMismatch`] if `input` does not hold [`len`](Self::len) samples
    ///   or `output` does not hold [`spectrum_len`](Self::spectrum_len) bins
    /// * [`FftError::ScratchTooShort`] if `scratch` is shorter than
    ///   [`scratch_len`](Self::scratch_len)
    pub fn forward_with_scratch(
        &self,
        input: &[f64],
        output: &mut [Complex],
        scratch: &mut [Complex],
    ) -> Result<(), FftError> {
        check_len(self.len, input.len())?;
        check_len(self.spectrum_len(), output.len())?;
        let half = self.len / 2;

        let packed = &mut output[..half];
        for (z, &[even, odd]) in packed.iter_mut().zip(input.as_chunks::<2>().0) {
            *z = Complex::new(even, odd);
        }
        self.half.forward_with_scratch(packed, scratch)?;

        // With E and O the spectra of the even and odd samples, Z[k] = E[k] + i·O[k] and
        // X[k] = E[k] + w^k·O[k]. Bins k and n/2 − k are separated together, as
        // E[k] = (Z[k] + conj(Z[n/2 − k])) / 2 and O[k] = (Z[k] − conj(Z[n/2 − k])) / 2i,
        // and X[n/2 − k] = conj(E[k] − w^k·O[k]).
        let z0 = output[0];
        output[0] = Complex::new(z0.re + z0.im, 0.0);
        output[half] = Complex::new(z0.re - z0.im, 0.0);
        for k in 1..=half / 2 {
            let (a, b) = (output[k], output[half - k].conj());
            let even = (a + b).scale(0.5);
            let odd = (a - b).mul_i().scale(-0.5);
            let t = self.twiddles[k] * odd;
            output[k] = even + t;
            output[half - k] = (even - t).conj();
        }
        Ok(())
    }

    /// [`inverse`](Self::inverse), using `scratch` as working memory.
    ///
    /// # Errors
    ///
    /// * [`FftError::LengthMismatch`] if `input` does not hold
    ///   [`spectrum_len`](Self::spectrum_len) bins or `output` does not hold
    ///   [`len`](Self::len) samples
    /// * [`FftError::ScratchTooShort`] if `scratch` is shorter than
    ///   [`scratch_len`](Self::scratch_len)
    pub fn inverse_with_scratch(
        &self,
        input: &mut [Complex],
        output: &mut [f64],
        scratch: &mut [Complex],
    ) -> Result<(), FftError> {
        check_len(self.spectrum_len(), input.len())?;
        check_len(self.len, output.len())?;
        let half = self.len / 2;

        // The forward pass undone: E[k] = (X[k] + conj(X[n/2 − k])) / 2,
        // O[k] = (X[k] − conj(X[n/2 − k])) / 2 · conj(w^k), and Z[k] = E[k] + i·O[k];
        // bin n/2 − k's halves are the conjugates of bin k's.
        let (dc, nyquist) = (input[0].re, input[half].re);
        input[0] = Complex::new(f64::midpoint(dc, nyquist), 0.5 * (dc - nyquist));
        for k in 1..=half / 2 {
            let (a, b) = (input[k], input[half - k].conj());
            let even = (a + b).scale(0.5);
            let odd = (a - b).scale(0.5) * self.twiddles[k].conj();
            input[k] = even + odd.mul_i();
            input[half - k] = even.conj() + odd.conj().mul_i();
        }

        let packed = &mut input[..half];
        self.half.inverse_with_scratch(packed, scratch)?;
        for (pair, z) in output.as_chunks_mut::<2>().0.iter_mut().zip(packed.iter()) {
            *pair = [z.re, z.im];
        }
        Ok(())
    }
}

const fn check_len(expected: usize, actual: usize) -> Result<(), FftError> {
    if expected == actual {
        Ok(())
    } else {
        Err(FftError::LengthMismatch { expected, actual })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_and_zero_lengths_are_errors() {
        assert_eq!(RealFft::new(0).unwrap_err(), FftError::InvalidRealLength(0));
        assert_eq!(RealFft::new(7).unwrap_err(), FftError::InvalidRealLength(7));
        assert_eq!(RealFft::new(2).unwrap().spectrum_len(), 2);
    }

    #[test]
    fn wrong_buffer_lengths_are_errors() {
        let fft = RealFft::new(8).unwrap();
        let mut bins = vec![Complex::ZERO; 5];
        assert_eq!(
            fft.forward(&[0.0; 7], &mut bins),
            Err(FftError::LengthMismatch {
                expected: 8,
                actual: 7
            })
        );
        assert_eq!(
            fft.forward(&[0.0; 8], &mut bins[..4]),
            Err(FftError::LengthMismatch {
                expected: 5,
                actual: 4
            })
        );
        assert!(fft.inverse(&mut bins, &mut [0.0; 9]).is_err());
        assert!(fft.inverse(&mut bins[..3], &mut [0.0; 8]).is_err());
    }
}
