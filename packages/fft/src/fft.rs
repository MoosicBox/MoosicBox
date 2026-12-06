//! Complex FFT plans for any length.

use alloc::{boxed::Box, vec, vec::Vec};
use core::f64::consts::{PI, TAU};

use crate::{Complex, FftError};

/// A reusable plan for complex discrete Fourier transforms of one length.
///
/// Creating a plan does all the trigonometry up front: twiddle factors and the bit-reversal
/// permutation for a power-of-two length, or, for any other length, the chirp and the
/// transformed convolution kernel of Bluestein's algorithm. Transforms then run in place
/// without recomputing any of it, in `O(n log n)` time for every length.
///
/// The forward transform is `X[k] = Σ x[j]·e^(−2πi·jk/n)`. The [inverse](Self::inverse)
/// is scaled by `1/n`, so `inverse(forward(x)) == x` (up to rounding).
///
/// # Examples
///
/// ```rust
/// use moosicbox_fft::{Complex, Fft};
///
/// let fft = Fft::new(5);
/// let mut data = vec![Complex::ONE; 5];
/// fft.forward(&mut data)?;
/// // A constant signal has all its energy in the DC bin.
/// assert!((data[0] - Complex::new(5.0, 0.0)).norm() < 1e-12);
/// assert!(data[1..].iter().all(|bin| bin.norm() < 1e-12));
///
/// fft.inverse(&mut data)?;
/// assert!(data.iter().all(|x| (*x - Complex::ONE).norm() < 1e-12));
/// # Ok::<(), moosicbox_fft::FftError>(())
/// ```
#[derive(Debug, Clone)]
pub struct Fft {
    len: usize,
    algorithm: Algorithm,
}

#[derive(Debug, Clone)]
enum Algorithm {
    Radix2(Radix2),
    Bluestein(Box<Bluestein>),
}

impl Fft {
    /// A plan for transforms of `len` points (any length; 0 is an empty, do-nothing plan).
    ///
    /// # Panics
    ///
    /// * If `len` is so large that the padded power-of-two length Bluestein's algorithm
    ///   needs (at least `2·len − 1`) overflows `usize`
    #[must_use]
    pub fn new(len: usize) -> Self {
        let algorithm = if len.is_power_of_two() || len == 0 {
            Algorithm::Radix2(Radix2::new(len))
        } else {
            Algorithm::Bluestein(Box::new(Bluestein::new(len)))
        };
        Self { len, algorithm }
    }

    /// The number of points this plan transforms.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether this plan transforms zero points.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The scratch buffer length the `*_with_scratch` transforms need: 0 for a power-of-two
    /// length, the padded convolution length for any other.
    #[must_use]
    pub fn scratch_len(&self) -> usize {
        match &self.algorithm {
            Algorithm::Radix2(_) => 0,
            Algorithm::Bluestein(bluestein) => bluestein.inner.len,
        }
    }

    /// The forward transform of `data`, in place.
    ///
    /// Allocates a scratch buffer for lengths that are not a power of two; see
    /// [`forward_with_scratch`](Self::forward_with_scratch) to reuse one instead.
    ///
    /// # Errors
    ///
    /// * [`FftError::LengthMismatch`] if `data.len()` is not this plan's length
    pub fn forward(&self, data: &mut [Complex]) -> Result<(), FftError> {
        let mut scratch = vec![Complex::ZERO; self.scratch_len()];
        self.forward_with_scratch(data, &mut scratch)
    }

    /// The inverse transform of `data`, in place, scaled by `1/n`.
    ///
    /// Allocates a scratch buffer for lengths that are not a power of two; see
    /// [`inverse_with_scratch`](Self::inverse_with_scratch) to reuse one instead.
    ///
    /// # Errors
    ///
    /// * [`FftError::LengthMismatch`] if `data.len()` is not this plan's length
    pub fn inverse(&self, data: &mut [Complex]) -> Result<(), FftError> {
        let mut scratch = vec![Complex::ZERO; self.scratch_len()];
        self.inverse_with_scratch(data, &mut scratch)
    }

    /// The forward transform of `data`, in place, using `scratch` as working memory.
    ///
    /// `scratch` must hold at least [`scratch_len`](Self::scratch_len) values; its contents
    /// on entry are ignored and on return are unspecified.
    ///
    /// # Errors
    ///
    /// * [`FftError::LengthMismatch`] if `data.len()` is not this plan's length
    /// * [`FftError::ScratchTooShort`] if `scratch` is shorter than
    ///   [`scratch_len`](Self::scratch_len)
    pub fn forward_with_scratch(
        &self,
        data: &mut [Complex],
        scratch: &mut [Complex],
    ) -> Result<(), FftError> {
        self.check(data, scratch)?;
        match &self.algorithm {
            Algorithm::Radix2(radix2) => radix2.transform::<false>(data),
            Algorithm::Bluestein(bluestein) => bluestein.forward(data, scratch),
        }
        Ok(())
    }

    /// The inverse transform of `data`, in place and scaled by `1/n`, using `scratch` as
    /// working memory.
    ///
    /// `scratch` must hold at least [`scratch_len`](Self::scratch_len) values; its contents
    /// on entry are ignored and on return are unspecified.
    ///
    /// # Errors
    ///
    /// * [`FftError::LengthMismatch`] if `data.len()` is not this plan's length
    /// * [`FftError::ScratchTooShort`] if `scratch` is shorter than
    ///   [`scratch_len`](Self::scratch_len)
    pub fn inverse_with_scratch(
        &self,
        data: &mut [Complex],
        scratch: &mut [Complex],
    ) -> Result<(), FftError> {
        self.check(data, scratch)?;
        match &self.algorithm {
            Algorithm::Radix2(radix2) => radix2.transform::<true>(data),
            Algorithm::Bluestein(bluestein) => {
                // The inverse DFT is the conjugate of the forward DFT of the conjugate.
                conjugate(data);
                bluestein.forward(data, scratch);
                conjugate(data);
            }
        }
        if self.len > 1 {
            #[allow(clippy::cast_precision_loss)]
            let scale = (self.len as f64).recip();
            for x in data.iter_mut() {
                *x *= scale;
            }
        }
        Ok(())
    }

    fn check(&self, data: &[Complex], scratch: &[Complex]) -> Result<(), FftError> {
        if data.len() != self.len {
            return Err(FftError::LengthMismatch {
                expected: self.len,
                actual: data.len(),
            });
        }
        if let Algorithm::Bluestein(bluestein) = &self.algorithm
            && scratch.len() < bluestein.inner.len
        {
            return Err(FftError::ScratchTooShort {
                required: bluestein.inner.len,
                actual: scratch.len(),
            });
        }
        Ok(())
    }
}

fn conjugate(data: &mut [Complex]) {
    for x in data {
        *x = x.conj();
    }
}

/// An iterative, decimation-in-time radix-2 transform of a power-of-two length.
#[derive(Debug, Clone)]
struct Radix2 {
    len: usize,
    /// `e^(−2πi·k/len)` for `k` in `0..len/2`.
    twiddles: Vec<Complex>,
    /// The index pairs `(i, j)`, `i < j`, the bit-reversal permutation swaps.
    swaps: Vec<(usize, usize)>,
}

impl Radix2 {
    fn new(len: usize) -> Self {
        debug_assert!(len == 0 || len.is_power_of_two());
        #[allow(clippy::cast_precision_loss)]
        let twiddles = (0..len / 2)
            .map(|k| Complex::cis(-TAU * k as f64 / len as f64))
            .collect();
        let swaps = if len < 4 {
            Vec::new()
        } else {
            let shift = usize::BITS - len.trailing_zeros();
            (0..len)
                .filter_map(|i| {
                    let j = i.reverse_bits() >> shift;
                    (i < j).then_some((i, j))
                })
                .collect()
        };
        Self {
            len,
            twiddles,
            swaps,
        }
    }

    /// The forward (or, if `INVERSE`, the unscaled inverse) transform of `data`, in place.
    fn transform<const INVERSE: bool>(&self, data: &mut [Complex]) {
        debug_assert_eq!(data.len(), self.len);
        for &(i, j) in &self.swaps {
            data.swap(i, j);
        }
        let mut half = 1;
        while half < self.len {
            let stride = self.len / (2 * half);
            for block in data.chunks_exact_mut(2 * half) {
                let (lo, hi) = block.split_at_mut(half);
                let twiddles = self.twiddles.iter().step_by(stride);
                for ((a, b), &twiddle) in lo.iter_mut().zip(hi.iter_mut()).zip(twiddles) {
                    let t = *b * if INVERSE { twiddle.conj() } else { twiddle };
                    *b = *a - t;
                    *a += t;
                }
            }
            half *= 2;
        }
    }
}

/// Bluestein's chirp-z algorithm: a length-`n` DFT as a circular convolution of
/// power-of-two length `m ≥ 2n − 1`, computed with [`Radix2`] transforms.
///
/// With the chirp `w[k] = e^(−πi·k²/n)`, `jk = (k² + j² − (k − j)²) / 2` turns the DFT into
/// `X[k] = w[k] · Σ (x[j]·w[j]) · conj(w[k − j])`.
#[derive(Debug, Clone)]
struct Bluestein {
    /// `w[k]` for `k` in `0..n`.
    chirp: Vec<Complex>,
    /// The forward transform of the convolution kernel `conj(w[±k])`, pre-scaled by `1/m`
    /// so the inner inverse transform can stay unscaled.
    kernel: Vec<Complex>,
    inner: Radix2,
}

impl Bluestein {
    fn new(len: usize) -> Self {
        let padded = len
            .checked_mul(2)
            .and_then(|double| (double - 1).checked_next_power_of_two())
            .expect("FFT length too large for Bluestein's algorithm");
        // k² is taken modulo 2n first: the chirp's period, and exact in integers, so the
        // angle stays accurate for large k.
        let period = 2 * len as u128;
        #[allow(clippy::cast_precision_loss)]
        let chirp: Vec<Complex> = (0..len)
            .map(|k| {
                let k = k as u128;
                Complex::cis(-PI * (k * k % period) as f64 / len as f64)
            })
            .collect();
        let inner = Radix2::new(padded);
        let mut kernel = vec![Complex::ZERO; padded];
        kernel[0] = chirp[0].conj();
        for (k, w) in chirp.iter().enumerate().skip(1) {
            kernel[k] = w.conj();
            kernel[padded - k] = w.conj();
        }
        inner.transform::<false>(&mut kernel);
        #[allow(clippy::cast_precision_loss)]
        let scale = (padded as f64).recip();
        for x in &mut kernel {
            *x *= scale;
        }
        Self {
            chirp,
            kernel,
            inner,
        }
    }

    fn forward(&self, data: &mut [Complex], scratch: &mut [Complex]) {
        let scratch = &mut scratch[..self.inner.len];
        let (head, tail) = scratch.split_at_mut(data.len());
        for ((s, x), w) in head.iter_mut().zip(data.iter()).zip(&self.chirp) {
            *s = *x * *w;
        }
        tail.fill(Complex::ZERO);
        self.inner.transform::<false>(scratch);
        for (s, k) in scratch.iter_mut().zip(&self.kernel) {
            *s *= *k;
        }
        self.inner.transform::<true>(scratch);
        for ((x, s), w) in data.iter_mut().zip(scratch.iter()).zip(&self.chirp) {
            *x = *s * *w;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_pick_their_algorithm() {
        for len in [0, 1, 2, 4, 1024] {
            assert_eq!(Fft::new(len).scratch_len(), 0, "{len}");
        }
        assert_eq!(Fft::new(3).scratch_len(), 8);
        assert_eq!(Fft::new(5).scratch_len(), 16);
        assert_eq!(Fft::new(1000).scratch_len(), 2048);
    }

    #[test]
    fn wrong_lengths_are_errors() {
        let fft = Fft::new(8);
        let mut data = vec![Complex::ZERO; 7];
        assert_eq!(
            fft.forward(&mut data),
            Err(FftError::LengthMismatch {
                expected: 8,
                actual: 7
            })
        );
        assert!(fft.inverse(&mut data).is_err());

        let fft = Fft::new(6);
        let mut data = vec![Complex::ZERO; 6];
        let mut scratch = vec![Complex::ZERO; 15];
        assert_eq!(
            fft.forward_with_scratch(&mut data, &mut scratch),
            Err(FftError::ScratchTooShort {
                required: 16,
                actual: 15
            })
        );
        let mut scratch = vec![Complex::ZERO; 20];
        assert_eq!(fft.forward_with_scratch(&mut data, &mut scratch), Ok(()));
        assert_eq!(fft.inverse_with_scratch(&mut data, &mut scratch), Ok(()));
    }

    #[test]
    fn empty_and_single_point_plans() {
        let empty = Fft::new(0);
        assert!(empty.is_empty());
        assert_eq!(empty.forward(&mut []), Ok(()));
        assert_eq!(empty.inverse(&mut []), Ok(()));

        let one = Fft::new(1);
        let mut data = [Complex::new(2.0, -3.0)];
        one.forward(&mut data).unwrap();
        assert_eq!(data, [Complex::new(2.0, -3.0)]);
        one.inverse(&mut data).unwrap();
        assert_eq!(data, [Complex::new(2.0, -3.0)]);
    }
}
