//! Thread-safe random number generation with pluggable backends, and operating-system entropy.
//!
//! Three separate capabilities, each with its own contract:
//!
//! * **Replayable streams** ([`Rng`], [`simulator`]): a seeded, non-cryptographic generator
//!   ([`Xoshiro256PlusPlus`]) whose output for a seed is frozen, so simulation seeds replay.
//! * **General-purpose randomness** ([`Rng::new`] with the `rand` backend): the same generator,
//!   seeded from the operating system. Fast; **not** for secrets.
//! * **Secrets** ([`os_fill_bytes`]): the operating system's cryptographically secure source,
//!   called directly. It fails rather than fall back to anything weaker.
//!
//! The backends:
//!
//! * **`rand`** - general-purpose generators seeded from operating-system entropy
//! * **`simulator`** - every generator drawn from the simulation run's seed
//!
//! # Examples
//!
//! Basic random number generation:
//!
//! ```rust
//! # #[cfg(feature = "rand")]
//! # {
//! use switchy_random::Rng;
//!
//! let rng = Rng::new();
//! let random_value: u32 = rng.next_u32();
//! let random_range = rng.gen_range(1..=100);
//! # }
//! ```
//!
//! Using a seeded RNG for reproducible results:
//!
//! ```rust
//! # #[cfg(feature = "rand")]
//! # {
//! use switchy_random::Rng;
//!
//! let rng = Rng::from_seed(12345);
//! let value1 = rng.next_u32();
//!
//! let rng2 = Rng::from_seed(12345);
//! let value2 = rng2.next_u32();
//!
//! assert_eq!(value1, value2); // Same seed produces same values
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::sync::{Arc, Mutex};

mod entropy;
pub mod sample;
pub mod seq;
mod xoshiro;

pub use sample::{Bernoulli, Fill, Random, SampleRange, SampleUniform};
pub use xoshiro::Xoshiro256PlusPlus;

/// General-purpose generators seeded from operating-system entropy.
///
/// This module provides the native backend: [`Xoshiro256PlusPlus`] seeded with 32 bytes of
/// operating-system entropy. It's suitable for general-purpose randomness, not for secrets.
#[cfg(feature = "rand")]
pub mod rand;

/// Deterministic simulation backend.
///
/// This module provides a deterministic random number generator suitable for simulations
/// and testing scenarios where reproducible random sequences are required.
#[cfg(feature = "simulator")]
pub mod simulator;

/// `getrandom` 0.3/0.4 drawn from the simulation run's seed (`--cfg getrandom_backend="custom"`
/// builds only).
#[cfg(feature = "getrandom")]
pub mod getrandom;

/// A source of random words: what every sampling helper here draws from.
///
/// Implemented by [`Xoshiro256PlusPlus`], the backend generators and [`RngWrapper`]; the
/// helpers come from [`RngExt`].
pub trait RandomSource {
    /// The next 32 random bits.
    fn next_u32(&mut self) -> u32;

    /// The next 64 random bits.
    fn next_u64(&mut self) -> u64;

    /// Fills `dest` with random bytes.
    fn fill_bytes(&mut self, dest: &mut [u8]);
}

impl<R: RandomSource + ?Sized> RandomSource for &mut R {
    #[inline]
    fn next_u32(&mut self) -> u32 {
        (**self).next_u32()
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        (**self).next_u64()
    }

    #[inline]
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        (**self).fill_bytes(dest);
    }
}

/// Fills `dest` from 64-bit words, little-endian, and a final 32-bit word when at most four
/// bytes remain (the order `rand` 0.8 used, so recorded seeds keep their bytes).
pub fn fill_bytes_via_next<R: RandomSource + ?Sized>(rng: &mut R, dest: &mut [u8]) {
    let (words, rest) = dest.as_chunks_mut::<8>();
    for word in words {
        *word = rng.next_u64().to_le_bytes();
    }
    let n = rest.len();
    if n > 4 {
        rest.copy_from_slice(&rng.next_u64().to_le_bytes()[..n]);
    } else if n > 0 {
        rest.copy_from_slice(&rng.next_u32().to_le_bytes()[..n]);
    }
}

/// Sampling helpers for every [`RandomSource`].
pub trait RngExt: RandomSource {
    /// A value drawn uniformly from all of `T`'s values (floats: `[0, 1)`).
    #[inline]
    fn random<T: Random>(&mut self) -> T {
        T::random(self)
    }

    /// A value drawn uniformly from `range` (`a..b` or `a..=b`).
    ///
    /// # Panics
    ///
    /// * If the range is empty
    #[inline]
    fn gen_range<T, R: SampleRange<T>>(&mut self, range: R) -> T {
        assert!(!range.is_empty(), "cannot sample empty range");
        range.sample_single(self)
    }

    /// `true` with probability `p`.
    ///
    /// # Panics
    ///
    /// * If `p` is not in `[0.0, 1.0]`
    #[inline]
    fn gen_bool(&mut self, p: f64) -> bool {
        Bernoulli::new(p)
            .unwrap_or_else(|| panic!("invalid probability: {p} is not in [0, 1]"))
            .sample(self)
    }

    /// `true` with probability `numerator / denominator`.
    ///
    /// # Panics
    ///
    /// * If `numerator > denominator` or `denominator == 0`
    #[inline]
    fn gen_ratio(&mut self, numerator: u32, denominator: u32) -> bool {
        Bernoulli::from_ratio(numerator, denominator)
            .unwrap_or_else(|| panic!("invalid probability: {numerator}/{denominator}"))
            .sample(self)
    }

    /// Fills `dest` with random data.
    #[inline]
    fn fill<T: Fill + ?Sized>(&mut self, dest: &mut T) {
        dest.fill_from(self);
    }
}

impl<R: RandomSource + ?Sized> RngExt for R {}

/// A thread-safe random number generator trait.
///
/// The `&self` methods lock the generator for each call, so one generator can be shared
/// between threads.
pub trait GenericRng: Send + Sync + RandomSource {
    /// Returns the next random `u32` value.
    fn next_u32(&self) -> u32;

    /// Returns the next random `i32` value.
    fn next_i32(&self) -> i32;

    /// Returns the next random `u64` value.
    fn next_u64(&self) -> u64;

    /// Fills the destination byte slice with random data.
    fn fill_bytes(&self, dest: &mut [u8]);

    /// Fills the destination byte slice with random data.
    ///
    /// # Errors
    ///
    /// * If the underlying random implementation fails to fill the bytes
    fn try_fill_bytes(&self, dest: &mut [u8]) -> Result<(), Error>;
}

/// A random source failed (only operating-system entropy can).
#[derive(Debug)]
pub struct Error(std::io::Error);

impl Error {
    /// The underlying I/O error.
    #[must_use]
    pub const fn io(&self) -> &std::io::Error {
        &self.0
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "random source failed: {}", self.0)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self(error)
    }
}

impl From<Error> for std::io::Error {
    fn from(error: Error) -> Self {
        error.0
    }
}

/// A seedable generator behind a lock: the backends' common implementation.
#[cfg(any(feature = "rand", feature = "simulator"))]
pub(crate) struct Locked(Mutex<Xoshiro256PlusPlus>);

#[cfg(any(feature = "rand", feature = "simulator"))]
impl Locked {
    pub(crate) const fn new(rng: Xoshiro256PlusPlus) -> Self {
        Self(Mutex::new(rng))
    }

    pub(crate) fn with<T>(&self, draw: impl FnOnce(&mut Xoshiro256PlusPlus) -> T) -> T {
        draw(
            &mut self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    #[cfg(feature = "simulator")]
    pub(crate) fn reseed(&self, seed: u64) {
        self.with(|rng| *rng = Xoshiro256PlusPlus::seed_from_u64(seed));
    }
}

/// Implements [`GenericRng`] and [`RandomSource`] for a backend wrapping [`Locked`].
#[cfg(any(feature = "rand", feature = "simulator"))]
macro_rules! impl_locked_backend {
    ($type:ty) => {
        impl $crate::GenericRng for $type {
            fn next_u32(&self) -> u32 {
                self.0.with(|rng| rng.next_u32())
            }

            fn next_i32(&self) -> i32 {
                self.0
                    .with(|rng| $crate::RngExt::gen_range(rng, i32::MIN..=i32::MAX))
            }

            fn next_u64(&self) -> u64 {
                self.0.with(|rng| rng.next_u64())
            }

            fn fill_bytes(&self, dest: &mut [u8]) {
                self.0
                    .with(|rng| $crate::RandomSource::fill_bytes(rng, dest));
            }

            fn try_fill_bytes(&self, dest: &mut [u8]) -> Result<(), $crate::Error> {
                $crate::GenericRng::fill_bytes(self, dest);
                Ok(())
            }
        }

        impl $crate::RandomSource for $type {
            fn next_u32(&mut self) -> u32 {
                <Self as $crate::GenericRng>::next_u32(self)
            }

            fn next_u64(&mut self) -> u64 {
                <Self as $crate::GenericRng>::next_u64(self)
            }

            fn fill_bytes(&mut self, dest: &mut [u8]) {
                <Self as $crate::GenericRng>::fill_bytes(self, dest);
            }
        }
    };
}
#[cfg(any(feature = "rand", feature = "simulator"))]
pub(crate) use impl_locked_backend;

/// A thread-safe wrapper around a `GenericRng` implementation.
///
/// This wrapper provides interior mutability through `Arc<Mutex<R>>`, allowing
/// the RNG to be shared across threads and cloned.
pub struct RngWrapper<R: GenericRng>(Arc<Mutex<R>>);

impl<R: GenericRng> RngWrapper<R> {
    fn lock(&self) -> std::sync::MutexGuard<'_, R> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl<R: GenericRng> Clone for RngWrapper<R> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<R: GenericRng> RandomSource for RngWrapper<R> {
    fn next_u32(&mut self) -> u32 {
        <Self as GenericRng>::next_u32(self)
    }

    fn next_u64(&mut self) -> u64 {
        <Self as GenericRng>::next_u64(self)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        <Self as GenericRng>::fill_bytes(self, dest);
    }
}

impl<R: GenericRng> GenericRng for RngWrapper<R> {
    #[inline]
    fn next_u32(&self) -> u32 {
        self.lock().next_u32()
    }

    #[inline]
    fn next_i32(&self) -> i32 {
        self.lock().next_i32()
    }

    #[inline]
    fn next_u64(&self) -> u64 {
        self.lock().next_u64()
    }

    #[inline]
    fn fill_bytes(&self, dest: &mut [u8]) {
        GenericRng::fill_bytes(&*self.lock(), dest);
    }

    #[inline]
    fn try_fill_bytes(&self, dest: &mut [u8]) -> Result<(), Error> {
        self.lock().try_fill_bytes(dest)
    }
}

#[allow(unused)]
macro_rules! impl_rng {
    ($module:ident, $type:ty $(,)?) => {
        pub use $module::rng;

        /// The primary random number generator type for this crate.
        ///
        /// This is a thread-safe wrapper around the underlying RNG implementation.
        pub type Rng = RngWrapper<$type>;

        impl Default for Rng {
            fn default() -> Self {
                Self::new()
            }
        }

        impl Rng {
            /// Creates a new random number generator with a random seed.
            #[must_use]
            pub fn new() -> Self {
                Self::from_seed(None)
            }

            /// Creates a new random number generator from an optional seed.
            ///
            /// If `None` is provided, a random seed will be used.
            #[must_use]
            pub fn from_seed<S: Into<Option<u64>>>(seed: S) -> Self {
                Self(Arc::new(Mutex::new(<$type>::new(seed))))
            }

            /// Returns the next random `u32` value.
            #[inline]
            #[must_use]
            pub fn next_u32(&self) -> u32 {
                <Self as GenericRng>::next_u32(self)
            }

            /// Returns the next random `i32` value.
            #[inline]
            #[must_use]
            pub fn next_i32(&self) -> i32 {
                <Self as GenericRng>::next_i32(self)
            }

            /// Returns the next random `u64` value.
            #[inline]
            #[must_use]
            pub fn next_u64(&self) -> u64 {
                <Self as GenericRng>::next_u64(self)
            }

            /// Draws with the generator locked once for the whole closure.
            fn draw<T>(&self, draw: impl FnOnce(&mut $type) -> T) -> T {
                draw(&mut *self.lock())
            }
        }

        impl Rng {
            /// Generates a random value of type `T` (floats: `[0, 1)`).
            #[must_use]
            pub fn random<T: Random>(&self) -> T {
                self.draw(|rng| RngExt::random(rng))
            }

            /// Generates a random value within the specified range.
            ///
            /// # Panics
            ///
            /// * If the range is empty
            #[must_use]
            pub fn gen_range<T, R: SampleRange<T>>(&self, range: R) -> T {
                self.draw(|rng| RngExt::gen_range(rng, range))
            }

            /// Generates a random value within the specified range with a non-uniform distribution.
            ///
            /// The distribution is controlled by the `dist` parameter using a floating-point power.
            ///
            /// # Examples
            ///
            /// ```rust
            /// # #[cfg(feature = "rand")]
            /// # {
            /// use switchy_random::Rng;
            ///
            /// let rng = Rng::from_seed(42_u64);
            /// let value: u32 = rng.gen_range_dist(1..=100, 2.0);
            /// assert!(value <= 100);
            /// # }
            /// ```
            ///
            /// # Panics
            ///
            /// * If the range is empty
            #[must_use]
            pub fn gen_range_dist<T, R>(&self, range: R, dist: f64) -> T
            where
                R: SampleRange<T>,
                T: F64Convertible,
            {
                let value = self.gen_range(range);
                let value = non_uniform_distribute_f64(value.into_f64(), dist, self);
                T::from_f64(value)
            }

            /// Generates a random value within the specified range with a non-uniform distribution.
            ///
            /// The distribution is controlled by the `dist` parameter using an integer power.
            ///
            /// # Examples
            ///
            /// ```rust
            /// # #[cfg(feature = "rand")]
            /// # {
            /// use switchy_random::Rng;
            ///
            /// let rng = Rng::from_seed(42_u64);
            /// let value: i32 = rng.gen_range_disti(-100..=100, 2);
            /// assert!(value <= 100);
            /// # }
            /// ```
            ///
            /// # Panics
            ///
            /// * If the range is empty
            #[must_use]
            pub fn gen_range_disti<T, R>(&self, range: R, dist: i32) -> T
            where
                R: SampleRange<T>,
                T: F64Convertible,
            {
                let value = self.gen_range(range);
                let value = non_uniform_distribute_i32(value.into_f64(), dist, self);
                T::from_f64(value)
            }

            /// Fills the destination with random values.
            pub fn fill<T: Fill + ?Sized>(&self, dest: &mut T) {
                self.draw(|rng| RngExt::fill(rng, dest));
            }

            /// Fills the destination with random values.
            ///
            /// # Errors
            ///
            /// * Never for the seeded backends; kept for callers written against fallible
            ///   sources.
            pub fn try_fill<T: Fill + ?Sized>(&self, dest: &mut T) -> Result<(), Error> {
                self.fill(dest);
                Ok(())
            }

            /// Generates a boolean with the given probability of being `true`.
            ///
            /// # Panics
            ///
            /// * If `p` is not in the range `[0.0, 1.0]`
            #[must_use]
            pub fn gen_bool(&self, p: f64) -> bool {
                self.draw(|rng| RngExt::gen_bool(rng, p))
            }

            /// Generates a boolean with probability `numerator / denominator` of being `true`.
            ///
            /// # Panics
            ///
            /// * If `numerator > denominator` or `denominator == 0`
            #[must_use]
            pub fn gen_ratio(&self, numerator: u32, denominator: u32) -> bool {
                self.draw(|rng| RngExt::gen_ratio(rng, numerator, denominator))
            }
        }
    };
}

/// A trait for types that can be converted to and from `f64`.
///
/// This is used internally for non-uniform distribution functions.
pub trait F64Convertible: Sized {
    /// Converts from `f64` to `Self`.
    #[must_use]
    fn from_f64(f: f64) -> Self;

    /// Converts from `Self` to `f64`.
    #[must_use]
    fn into_f64(self) -> f64;
}

macro_rules! impl_f64_convertible {
    ($type:ty $(,)?) => {
        impl F64Convertible for $type {
            #[allow(clippy::cast_possible_truncation)]
            fn from_f64(f: f64) -> Self {
                f as Self
            }

            #[allow(clippy::cast_lossless)]
            fn into_f64(self) -> f64 {
                self as f64
            }
        }
    };
}

macro_rules! impl_f64_round_convertible {
    ($type:ty $(,)?) => {
        impl F64Convertible for $type {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            fn from_f64(f: f64) -> Self {
                f.round() as Self
            }

            #[allow(clippy::cast_precision_loss, clippy::cast_lossless)]
            fn into_f64(self) -> f64 {
                self as f64
            }
        }
    };
}

impl_f64_convertible!(f32);
impl_f64_convertible!(f64);

impl_f64_round_convertible!(u8);
impl_f64_round_convertible!(u16);
impl_f64_round_convertible!(u32);
impl_f64_round_convertible!(u64);
impl_f64_round_convertible!(u128);

impl_f64_round_convertible!(i8);
impl_f64_round_convertible!(i16);
impl_f64_round_convertible!(i32);
impl_f64_round_convertible!(i64);
impl_f64_round_convertible!(i128);

/// Applies a non-uniform distribution to a value using a floating-point power.
///
/// This function scales the input value by a random factor raised to the given power,
/// creating a non-uniform distribution that can favor lower or higher values.
///
/// # Examples
///
/// ```rust
/// # #[cfg(feature = "rand")]
/// # {
/// use switchy_random::{Rng, non_uniform_distribute_f64};
///
/// let rng = Rng::from_seed(42_u64);
/// let distributed = non_uniform_distribute_f64(100.0, 2.0, &rng);
/// assert!(distributed > 0.0);
/// # }
/// ```
#[must_use]
#[cfg(any(feature = "simulator", feature = "rand"))]
pub fn non_uniform_distribute_f64(value: f64, pow: f64, rng: &Rng) -> f64 {
    // `libm`'s `pow`, not `f64::powf`: the platform's math library rounds differently between
    // systems, and a seed must give the same values on every one.
    value * libm::pow(rng.gen_range(0.0001..1.0f64), pow)
}

/// Applies a non-uniform distribution to a value using an integer power.
///
/// This function scales the input value by a random factor raised to the given integer power,
/// creating a non-uniform distribution that can favor lower or higher values.
///
/// # Examples
///
/// ```rust
/// # #[cfg(feature = "rand")]
/// # {
/// use switchy_random::{Rng, non_uniform_distribute_i32};
///
/// let rng = Rng::from_seed(42_u64);
/// let distributed = non_uniform_distribute_i32(100.0, 2, &rng);
/// assert!(distributed > 0.0);
/// # }
/// ```
#[must_use]
#[cfg(any(feature = "simulator", feature = "rand"))]
pub fn non_uniform_distribute_i32(value: f64, pow: i32, rng: &Rng) -> f64 {
    value * rng.gen_range(0.0001..1.0f64).powi(pow)
}

#[cfg(feature = "simulator")]
impl_rng!(simulator, simulator::SimulatorRng);

#[cfg(all(not(feature = "simulator"), feature = "rand"))]
impl_rng!(rand, rand::RandRng);

/// Fill `dest` directly from the operating system's cryptographically secure source, never
/// from a seeded stream.
///
/// This is the capability for secrets (keys, tokens, unpredictable names). It is native even
/// when the `simulator` feature is also enabled: do not use it for values that must replay in
/// simulation. See the `entropy` module documentation for each system's source.
///
/// # Errors
///
/// * Returns `Unsupported` in a simulation build (`--cfg getrandom_backend="custom"`), before
///   touching `dest`.
/// * Returns the operating system's error without falling back to a seeded generator.
///   Discard the buffer on error; it may be partially filled.
pub fn os_fill_bytes(dest: &mut [u8]) -> std::io::Result<()> {
    entropy::fill(dest)
}

#[cfg(any(feature = "rand", feature = "simulator"))]
/// Fills a buffer with cryptographically secure randomness, except in simulation.
///
/// With `rand` enabled and `simulator` disabled, this uses the operating system's
/// random source directly ([`os_fill_bytes`]), never the general-purpose generator.
/// With `simulator` enabled, this consumes the simulation run's generator instead,
/// respecting `SIMULATOR_SEED` and `simulator::reset_rng`.
///
/// # Security
///
/// The `simulator` feature takes precedence even when `rand` is also enabled.
/// **Simulated output is deterministic and not cryptographically secure.** The
/// default features include `simulator`; security-sensitive production consumers
/// must disable default features and enable only `rand`, including throughout
/// their dependency graph. Code that must never take simulated bytes calls
/// [`os_fill_bytes`] instead.
///
/// # Errors
///
/// * Returns the underlying random source error if the buffer cannot be filled.
///   On error, the buffer may be partially modified and must not be used as
///   successfully generated random data. There is no weaker fallback.
///
/// # Panics
///
/// * In simulation, if `SIMULATOR_SEED` cannot be parsed as `u64`.
///
/// # Examples
///
/// ```rust
/// # #[cfg(any(feature = "rand", feature = "simulator"))]
/// # {
/// let mut bytes = [0_u8; 21];
/// switchy_random::secure_fill_bytes(&mut bytes)?;
/// # }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn secure_fill_bytes(dest: &mut [u8]) -> Result<(), Error> {
    #[cfg(feature = "simulator")]
    {
        simulator::rng().try_fill_bytes(dest)
    }
    #[cfg(all(feature = "rand", not(feature = "simulator")))]
    {
        os_fill_bytes(dest).map_err(Error)
    }
}

#[cfg(all(test, any(feature = "simulator", feature = "rand")))]
mod secure_tests {
    #[cfg(getrandom_backend = "custom")]
    #[test]
    fn intercepted_os_entropy_fails_before_writing() {
        let mut bytes = [0xab; 16];
        assert_eq!(
            super::os_fill_bytes(&mut bytes).unwrap_err().kind(),
            std::io::ErrorKind::Unsupported
        );
        #[cfg(not(feature = "simulator"))]
        assert!(super::secure_fill_bytes(&mut bytes).is_err());
        assert_eq!(bytes, [0xab; 16]);
    }

    #[cfg(all(feature = "simulator", not(getrandom_backend = "custom")))]
    #[test]
    fn os_entropy_leaves_simulator_stream_untouched() {
        super::simulator::reset_rng();
        let mut expected = [0; 32];
        super::secure_fill_bytes(&mut expected).unwrap();
        super::simulator::reset_rng();
        let mut actual = [0; 32];
        super::os_fill_bytes(&mut actual).unwrap();
        super::secure_fill_bytes(&mut actual).unwrap();
        assert_eq!(actual, expected);
    }

    #[cfg(any(feature = "simulator", not(getrandom_backend = "custom")))]
    #[test]
    fn fills_buffers_of_various_sizes() {
        for len in [0, 1, 21, 256, 4096] {
            let mut bytes = vec![0; len];
            super::secure_fill_bytes(&mut bytes).unwrap();
        }
    }

    #[cfg(feature = "simulator")]
    #[test]
    fn uses_resettable_simulator_stream_even_with_rand_enabled() {
        super::simulator::reset_rng();
        let mut expected = [0; 64];
        super::GenericRng::try_fill_bytes(&super::simulator::rng(), &mut expected).unwrap();
        super::simulator::reset_rng();
        let mut actual = [0; 64];
        super::secure_fill_bytes(&mut actual[..21]).unwrap();
        super::secure_fill_bytes(&mut actual[21..]).unwrap();
        // Replay the same call boundaries: the simulator may consume whole words.
        super::simulator::reset_rng();
        let mut replay = [0; 64];
        super::secure_fill_bytes(&mut replay[..21]).unwrap();
        super::secure_fill_bytes(&mut replay[21..]).unwrap();
        assert_eq!(actual, replay);
        super::simulator::reset_rng();
        super::secure_fill_bytes(&mut actual).unwrap();
        assert_eq!(actual, expected);
    }
}

#[cfg(all(test, any(feature = "simulator", feature = "rand")))]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_seeded_rng_reproducibility() {
        let rng1 = Rng::from_seed(12345_u64);
        let rng2 = Rng::from_seed(12345_u64);

        let values1: Vec<u32> = (0..10).map(|_| rng1.next_u32()).collect();
        let values2: Vec<u32> = (0..10).map(|_| rng2.next_u32()).collect();

        assert_eq!(values1, values2, "Same seed should produce same sequence");
    }

    #[test_log::test]
    fn test_seeded_rng_different_seeds_produce_different_values() {
        let rng1 = Rng::from_seed(12345_u64);
        let rng2 = Rng::from_seed(54321_u64);

        let value1 = rng1.next_u32();
        let value2 = rng2.next_u32();

        assert_ne!(
            value1, value2,
            "Different seeds should produce different values"
        );
    }

    #[test_log::test]
    fn test_gen_range_produces_values_in_range() {
        let rng = Rng::from_seed(42_u64);

        for _ in 0..100 {
            let value = rng.gen_range(1..=100);
            assert!(
                (1..=100).contains(&value),
                "Generated value {value} should be in range [1, 100]"
            );
        }
    }

    #[test_log::test]
    #[should_panic(expected = "cannot sample empty range")]
    fn test_gen_range_panics_on_empty_range() {
        let rng = Rng::from_seed(42_u64);
        let _value = rng.gen_range(1..1);
    }

    #[test_log::test]
    fn test_gen_range_dist_produces_scaled_values() {
        let rng = Rng::from_seed(42_u64);

        // gen_range_dist applies non-uniform distribution that can scale values down
        // So values may be outside the original range
        for _ in 0..100 {
            let value = rng.gen_range_dist(1..=100, 2.0);
            // Values should be >= 0 (scaled down from range)
            assert!(value >= 0, "Generated value {value} should be non-negative");
        }
    }

    #[test_log::test]
    #[should_panic(expected = "cannot sample empty range")]
    fn test_gen_range_dist_panics_on_empty_range() {
        let rng = Rng::from_seed(42_u64);
        let _value = rng.gen_range_dist(1..1, 2.0);
    }

    #[test_log::test]
    fn test_gen_range_disti_produces_scaled_values() {
        let rng = Rng::from_seed(42_u64);

        // gen_range_disti applies non-uniform distribution that can scale values down
        // So values may be outside the original range
        for _ in 0..100 {
            let value = rng.gen_range_disti(1..=100, 2);
            // Values should be >= 0 (scaled down from range)
            assert!(value >= 0, "Generated value {value} should be non-negative");
        }
    }

    #[test_log::test]
    #[should_panic(expected = "cannot sample empty range")]
    fn test_gen_range_disti_panics_on_empty_range() {
        let rng = Rng::from_seed(42_u64);
        let _value = rng.gen_range_disti(1..1, 2);
    }

    #[test_log::test]
    fn test_non_uniform_distribute_f64_scales_value() {
        let rng = Rng::from_seed(42_u64);
        let original_value = 100.0;

        let distributed = non_uniform_distribute_f64(original_value, 1.0, &rng);
        assert!(
            distributed <= original_value,
            "Distributed value should be <= original with pow >= 1"
        );
        assert!(distributed > 0.0, "Distributed value should be positive");
    }

    #[test_log::test]
    fn test_non_uniform_distribute_f64_with_different_powers() {
        let rng = Rng::from_seed(42_u64);
        let value = 100.0;

        let dist_pow1 = non_uniform_distribute_f64(value, 1.0, &rng);
        let dist_pow2 = non_uniform_distribute_f64(value, 2.0, &rng);

        // Both should be valid and within bounds
        assert!(dist_pow1 > 0.0 && dist_pow1 <= value);
        assert!(dist_pow2 > 0.0 && dist_pow2 <= value);
    }

    #[test_log::test]
    fn test_non_uniform_distribute_i32_scales_value() {
        let rng = Rng::from_seed(42_u64);
        let original_value = 100.0;

        let distributed = non_uniform_distribute_i32(original_value, 1, &rng);
        assert!(
            distributed <= original_value,
            "Distributed value should be <= original with pow >= 1"
        );
        assert!(distributed > 0.0, "Distributed value should be positive");
    }

    #[test_log::test]
    fn test_gen_bool_with_zero_probability() {
        let rng = Rng::from_seed(42_u64);

        let results: Vec<bool> = (0..100).map(|_| rng.gen_bool(0.0)).collect();
        assert!(
            results.iter().all(|&x| !x),
            "gen_bool(0.0) should always return false"
        );
    }

    #[test_log::test]
    fn test_gen_bool_with_one_probability() {
        let rng = Rng::from_seed(42_u64);

        let results: Vec<bool> = (0..100).map(|_| rng.gen_bool(1.0)).collect();
        assert!(
            results.iter().all(|&x| x),
            "gen_bool(1.0) should always return true"
        );
    }

    #[test_log::test]
    fn test_gen_bool_with_half_probability() {
        let rng = Rng::from_seed(42_u64);

        let results: Vec<bool> = (0..1000).map(|_| rng.gen_bool(0.5)).collect();
        let true_count = results.iter().filter(|&&x| x).count();

        // With 1000 samples and 0.5 probability, we expect roughly 500 trues
        // Allow for statistical variance (between 400 and 600)
        assert!(
            (400..=600).contains(&true_count),
            "gen_bool(0.5) should produce roughly 50% true values, got {true_count}/1000"
        );
    }

    #[test_log::test]
    #[should_panic(expected = "invalid probability")]
    fn test_gen_bool_panics_on_invalid_probability() {
        let rng = Rng::from_seed(42_u64);
        let _result = rng.gen_bool(1.5); // Invalid probability > 1.0
    }

    #[test_log::test]
    fn test_gen_ratio_zero_numerator() {
        let rng = Rng::from_seed(42_u64);

        let results: Vec<bool> = (0..100).map(|_| rng.gen_ratio(0, 10)).collect();
        assert!(
            results.iter().all(|&x| !x),
            "gen_ratio(0, 10) should always return false"
        );
    }

    #[test_log::test]
    fn test_gen_ratio_equal_numerator_denominator() {
        let rng = Rng::from_seed(42_u64);

        let results: Vec<bool> = (0..100).map(|_| rng.gen_ratio(10, 10)).collect();
        assert!(
            results.iter().all(|&x| x),
            "gen_ratio(10, 10) should always return true"
        );
    }

    #[test_log::test]
    #[should_panic(expected = "invalid probability")]
    fn test_gen_ratio_panics_on_numerator_greater_than_denominator() {
        let rng = Rng::from_seed(42_u64);
        let _result = rng.gen_ratio(11, 10);
    }

    #[test_log::test]
    #[should_panic(expected = "invalid probability")]
    fn test_gen_ratio_panics_on_zero_denominator() {
        let rng = Rng::from_seed(42_u64);
        let _result = rng.gen_ratio(1, 0);
    }

    #[test_log::test]
    fn test_fill_bytes() {
        let rng = Rng::from_seed(42_u64);
        let mut buffer = [0_u8; 32];

        rng.fill_bytes(&mut buffer);

        // Verify that not all bytes are zero (extremely unlikely with proper RNG)
        assert!(
            buffer.iter().any(|&x| x != 0),
            "Fill should produce non-zero bytes"
        );
    }

    #[test_log::test]
    fn test_try_fill_bytes_success() {
        let rng = Rng::from_seed(42_u64);
        let mut buffer = [0_u8; 32];

        let result = rng.try_fill_bytes(&mut buffer);
        assert!(result.is_ok(), "try_fill_bytes should succeed");

        // Verify that not all bytes are zero
        assert!(
            buffer.iter().any(|&x| x != 0),
            "Fill should produce non-zero bytes"
        );
    }

    #[test_log::test]
    fn test_fill_array() {
        let rng = Rng::from_seed(42_u64);
        let mut array = [0_u32; 10];

        rng.fill(&mut array[..]);

        // Verify that not all elements are zero
        assert!(
            array.iter().any(|&x| x != 0),
            "Fill should produce non-zero values"
        );
    }

    #[test_log::test]
    fn test_try_fill_array_success() {
        let rng = Rng::from_seed(42_u64);
        let mut array = [0_u32; 10];

        let result = rng.try_fill(&mut array[..]);
        assert!(result.is_ok(), "try_fill should succeed");

        // Verify that not all elements are zero
        assert!(
            array.iter().any(|&x| x != 0),
            "Fill should produce non-zero values"
        );
    }

    #[test_log::test]
    fn test_random_generates_different_types() {
        let rng = Rng::from_seed(42_u64);

        let _u8_val: u8 = rng.random();
        let _u16_val: u16 = rng.random();
        let _u32_val: u32 = rng.random();
        let _u64_val: u64 = rng.random();
        let _i8_val: i8 = rng.random();
        let _i16_val: i16 = rng.random();
        let _i32_val: i32 = rng.random();
        let _i64_val: i64 = rng.random();
        let _f32_val: f32 = rng.random();
        let _f64_val: f64 = rng.random();

        // Test passes if no panics occur
    }

    #[test_log::test]
    fn test_rng_clone_shares_state() {
        let rng1 = Rng::from_seed(42_u64);
        let rng2 = rng1.clone();

        // Both should advance the same internal state
        let val1 = rng1.next_u32();
        let val2 = rng2.next_u32();

        // They should not be equal because they share state and val1 advanced it
        assert_ne!(val1, val2, "Cloned RNGs share the same state");
    }

    #[test_log::test]
    #[allow(clippy::float_cmp)]
    fn test_f64_convertible_roundtrip_f64() {
        let original = 42.5_f64;
        let converted = original.into_f64();
        let back = f64::from_f64(converted);
        assert_eq!(original, back, "f64 conversion should be lossless");
    }

    #[test_log::test]
    #[allow(clippy::float_cmp)]
    fn test_f64_convertible_roundtrip_f32() {
        let original = 42.5_f32;
        let converted = original.into_f64();
        let back = f32::from_f64(converted);
        assert_eq!(original, back, "f32 conversion should be lossless");
    }

    #[test_log::test]
    fn test_f64_convertible_integer_rounding() {
        let value = 42.7_f64;
        let as_u32 = u32::from_f64(value);
        assert_eq!(as_u32, 43, "Should round 42.7 to 43");

        let value = 42.3_f64;
        let as_u32 = u32::from_f64(value);
        assert_eq!(as_u32, 42, "Should round 42.3 to 42");
    }

    #[test_log::test]
    fn test_next_i32_range() {
        let rng = Rng::from_seed(42_u64);

        // This test simply verifies that next_i32() executes without panicking
        // The range check is redundant since i32 always contains all i32 values
        for _ in 0..100 {
            let _value = rng.next_i32();
            // Any i32 value is valid
        }
    }

    #[test_log::test]
    fn test_f64_convertible_negative_integer_rounding() {
        // Negative values round away from zero - verify correct rounding behavior
        let value = -42.7_f64;
        let as_i32 = i32::from_f64(value);
        assert_eq!(as_i32, -43, "Should round -42.7 to -43");

        let value = -42.3_f64;
        let as_i32 = i32::from_f64(value);
        assert_eq!(as_i32, -42, "Should round -42.3 to -42");

        // f64::round() rounds half away from zero
        let value = -42.5_f64;
        let as_i32 = i32::from_f64(value);
        assert_eq!(
            as_i32, -43,
            "Should round -42.5 to -43 (round half away from zero)"
        );
    }

    #[test_log::test]
    fn test_f64_convertible_boundary_values() {
        // Test rounding at half values
        let value = 0.5_f64;
        let as_u32 = u32::from_f64(value);
        assert_eq!(as_u32, 1, "Should round 0.5 to 1");

        let value = 1.5_f64;
        let as_u32 = u32::from_f64(value);
        assert_eq!(as_u32, 2, "Should round 1.5 to 2");

        // Zero case
        let value = 0.0_f64;
        let as_u32 = u32::from_f64(value);
        assert_eq!(as_u32, 0, "Should handle zero");

        let signed_zero = i32::from_f64(value);
        assert_eq!(signed_zero, 0, "Should handle zero for signed");
    }

    #[test_log::test]
    fn test_non_uniform_distribute_f64_with_zero_power() {
        let rng = Rng::from_seed(42_u64);
        let original_value = 100.0;

        // With pow=0, x^0 = 1, so result should equal original value * 1 = original
        // Actually, the random factor^0 = 1, but the random factor is in range (0.0001..1.0)
        // so random_factor.powf(0.0) = 1.0, meaning result = value * 1.0 = value
        let distributed = non_uniform_distribute_f64(original_value, 0.0, &rng);
        assert!(
            (distributed - original_value).abs() < f64::EPSILON,
            "With pow=0, distributed value should equal original (got {distributed}, expected {original_value})"
        );
    }

    #[test_log::test]
    fn test_non_uniform_distribute_i32_with_zero_power() {
        let rng = Rng::from_seed(42_u64);
        let original_value = 100.0;

        // With pow=0, x^0 = 1, so result should equal original value
        let distributed = non_uniform_distribute_i32(original_value, 0, &rng);
        assert!(
            (distributed - original_value).abs() < f64::EPSILON,
            "With pow=0, distributed value should equal original (got {distributed}, expected {original_value})"
        );
    }

    #[test_log::test]
    fn test_non_uniform_distribute_f64_with_negative_power() {
        let rng = Rng::from_seed(42_u64);
        let original_value = 100.0;

        // With negative power, random_factor^(-1) > 1 when random_factor < 1
        // This means the result can be larger than the original value
        let distributed = non_uniform_distribute_f64(original_value, -1.0, &rng);
        assert!(
            distributed > 0.0,
            "Distributed value should be positive (got {distributed})"
        );
        // With negative power and random factor in (0.0001..1), the multiplier will be > 1
        assert!(
            distributed >= original_value,
            "With negative power, distributed value ({distributed}) should be >= original ({original_value})"
        );
    }

    #[test_log::test]
    fn test_non_uniform_distribute_i32_with_negative_power() {
        let rng = Rng::from_seed(42_u64);
        let original_value = 100.0;

        // With negative power, random_factor^(-1) > 1 when random_factor < 1
        let distributed = non_uniform_distribute_i32(original_value, -1, &rng);
        assert!(
            distributed > 0.0,
            "Distributed value should be positive (got {distributed})"
        );
        assert!(
            distributed >= original_value,
            "With negative power, distributed value ({distributed}) should be >= original ({original_value})"
        );
    }

    #[test_log::test]
    fn test_rng_wrapper_random_source_interface() {
        let mut rng = Rng::from_seed(42_u64);

        // The `&mut self` interface delegates to `GenericRng` through the shared lock.
        let val1 = RandomSource::next_u32(&mut rng);
        let val2 = RandomSource::next_u64(&mut rng);
        assert!(val1 > 0 || val2 > 0, "Should produce values");

        let mut buffer = [0_u8; 16];
        RandomSource::fill_bytes(&mut rng, &mut buffer);
        assert!(
            buffer.iter().any(|&x| x != 0),
            "Should fill with non-zero bytes"
        );
    }

    #[test_log::test]
    fn test_gen_range_with_various_numeric_types() {
        let rng = Rng::from_seed(42_u64);

        // Test different numeric types with gen_range
        let _u8_val: u8 = rng.gen_range(0..=255);
        let _i8_val: i8 = rng.gen_range(-128..=127);
        let _u16_val: u16 = rng.gen_range(0..=1000);
        let _i16_val: i16 = rng.gen_range(-1000..=1000);
        let _u64_val: u64 = rng.gen_range(0..=1000);
        let _i64_val: i64 = rng.gen_range(-1000..=1000);
        let _f32_val: f32 = rng.gen_range(0.0..1.0_f32);
        let _f64_val: f64 = rng.gen_range(0.0..1.0_f64);

        // Test passes if no panics occur
    }

    #[test_log::test]
    fn test_gen_range_dist_with_various_numeric_types() {
        let rng = Rng::from_seed(42_u64);

        // Test different numeric types with gen_range_dist
        let _u32_val: u32 = rng.gen_range_dist(0..=100, 1.0);
        let _i32_val: i32 = rng.gen_range_dist(0..=100, 1.0);
        let _f32_val: f32 = rng.gen_range_dist(0.0..1.0_f32, 1.0);
        let _f64_val: f64 = rng.gen_range_dist(0.0..1.0_f64, 1.0);

        // Test passes if no panics occur
    }

    #[test_log::test]
    fn test_gen_range_disti_with_various_numeric_types() {
        let rng = Rng::from_seed(42_u64);

        // Test different numeric types with gen_range_disti
        let _u32_val: u32 = rng.gen_range_disti(0..=100, 1);
        let _i32_val: i32 = rng.gen_range_disti(0..=100, 1);
        let _f32_val: f32 = rng.gen_range_disti(0.0..1.0_f32, 1);
        let _f64_val: f64 = rng.gen_range_disti(0.0..1.0_f64, 1);

        // Test passes if no panics occur
    }
}
