#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![cfg_attr(not(any(feature = "std", test)), no_std)]

//! Fast Fourier transforms of any length, written from scratch in plain Rust.
//!
//! * [`Fft`]: a reusable plan for the forward and inverse complex DFT of one length.
//!   Powers of two use an iterative radix-2 transform with precomputed twiddle factors and
//!   bit-reversal permutation; every other length uses Bluestein's chirp-z algorithm over
//!   a padded power-of-two convolution, so every length runs in `O(n log n)`.
//! * [`RealFft`]: the DFT of a real signal of even length through a complex transform of
//!   half the length, returning the `n/2 + 1` non-negative-frequency bins, and its
//!   inverse.
//! * [`Window`]: Hann, Hamming, Blackman, and rectangular windows with their gains.
//! * [`spectrum`]: magnitudes, powers, amplitudes, decibels, and bin frequencies.
//!
//! The forward transform is `X[k] = Σ x[j]·e^(−2πi·jk/n)`, unscaled; the inverse is scaled
//! by `1/n`, so a round trip returns the input.
//!
//! # Features
//!
//! * `std` (default): uses the standard library's floating-point functions. Without it the
//!   crate is `no_std` (it still needs `alloc`) and takes those functions from `libm`.
//!
//! # Examples
//!
//! The spectrum of a real signal:
//!
//! ```rust
//! use moosicbox_fft::{Complex, RealFft, Window, spectrum};
//!
//! let rate = 48_000.0;
//! let len = 1_000;
//! // A 960 Hz sine: exactly bin 20 of a 1000-point transform at 48 kHz.
//! let mut signal: Vec<f64> = (0..len)
//!     .map(|i| (std::f64::consts::TAU * 960.0 * f64::from(i) / rate).sin())
//!     .collect();
//! Window::Hann.apply(&mut signal);
//!
//! let fft = RealFft::new(signal.len())?;
//! let mut bins = vec![Complex::ZERO; fft.spectrum_len()];
//! fft.forward(&signal, &mut bins)?;
//!
//! let amplitudes = spectrum::amplitudes(&bins, signal.len(), Window::Hann);
//! let frequencies = spectrum::bin_frequencies(signal.len(), rate);
//! assert!((frequencies[20] - 960.0).abs() < 1e-9);
//! assert!((amplitudes[20] - 1.0).abs() < 1e-9);
//! # Ok::<(), moosicbox_fft::FftError>(())
//! ```

extern crate alloc;

mod complex;
mod fft;
mod math;
mod real;
pub mod spectrum;
mod window;

pub use complex::Complex;
pub use fft::Fft;
pub use real::RealFft;
pub use window::Window;

/// Why a transform could not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FftError {
    /// A buffer's length is not the one the plan needs.
    LengthMismatch {
        /// The length the plan needs.
        expected: usize,
        /// The buffer's length.
        actual: usize,
    },
    /// A scratch buffer is shorter than the plan needs.
    ScratchTooShort {
        /// The shortest scratch buffer the plan accepts.
        required: usize,
        /// The scratch buffer's length.
        actual: usize,
    },
    /// A real-input plan was asked for an odd or zero length.
    InvalidRealLength(usize),
}

impl core::fmt::Display for FftError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::LengthMismatch { expected, actual } => {
                write!(f, "expected a buffer of {expected} values, got {actual}")
            }
            Self::ScratchTooShort { required, actual } => {
                write!(
                    f,
                    "expected a scratch buffer of at least {required} values, got {actual}"
                )
            }
            Self::InvalidRealLength(len) => {
                write!(f, "a real FFT needs a positive even length, got {len}")
            }
        }
    }
}

impl core::error::Error for FftError {}
