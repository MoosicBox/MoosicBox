//! The native backend: general-purpose generators seeded from operating-system entropy.
//!
//! # Examples
//!
//! ```rust
//! # #[cfg(feature = "rand")]
//! # {
//! use switchy_random::rand::rng;
//!
//! let random_gen = rng();
//! let value = random_gen.next_u32();
//! # }
//! ```

use crate::{Locked, Xoshiro256PlusPlus};

/// Paths kept for code written against the former `rand` 0.8 re-export
/// (`switchy_random::rand::rand::seq::IteratorRandom` and friends).
///
/// They name this crate's own implementations, which draw exactly as `rand` 0.8 did. New code
/// uses [`crate::seq`] and [`crate::RngExt`] directly.
#[allow(clippy::module_inception)] // the former re-export's path, kept for its users
pub mod rand {
    pub use crate::{RandomSource as RngCore, RngExt as Rng};

    /// Random choices from slices and iterators, and shuffling.
    pub mod seq {
        pub use crate::seq::{IteratorRandom, SliceRandom};
    }
}

/// The global random number generator instance.
///
/// This static provides a shared RNG that can be used across the application.
pub static RNG: std::sync::LazyLock<crate::Rng> = std::sync::LazyLock::new(crate::Rng::new);

/// Returns a clone of the global random number generator.
#[must_use]
pub fn rng() -> crate::Rng {
    RNG.clone()
}

/// The native generator: [`Xoshiro256PlusPlus`], seeded from operating-system entropy unless
/// a seed is given. Not for secrets (use [`crate::os_fill_bytes`]).
pub struct RandRng(Locked);

impl RandRng {
    /// Creates a new random number generator from an optional seed.
    ///
    /// If `None` is provided, the RNG is seeded from operating-system entropy.
    ///
    /// # Panics
    ///
    /// * If `seed` is `None` and the operating system's entropy source fails, including in a
    ///   simulation build (`--cfg getrandom_backend="custom"`), where only the `simulator`
    ///   backend may generate unseeded values
    #[must_use]
    pub fn new<T: Into<u64>, S: Into<Option<T>>>(seed: S) -> Self {
        let rng = seed.into().map(Into::into).map_or_else(
            || {
                Xoshiro256PlusPlus::from_os_entropy()
                    .expect("seeding a generator requires operating-system entropy")
            },
            Xoshiro256PlusPlus::seed_from_u64,
        );
        Self(Locked::new(rng))
    }
}

crate::impl_locked_backend!(RandRng);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GenericRng;

    #[test_log::test]
    fn test_rand_rng_seeded_reproducibility() {
        let rng1 = RandRng::new(12345_u64);
        let rng2 = RandRng::new(12345_u64);

        let values1: Vec<u32> = (0..10).map(|_| rng1.next_u32()).collect();
        let values2: Vec<u32> = (0..10).map(|_| rng2.next_u32()).collect();

        assert_eq!(
            values1, values2,
            "Same seed should produce same sequence in rand backend"
        );
    }

    #[test_log::test]
    fn test_rand_rng_different_seeds_produce_different_values() {
        let rng1 = RandRng::new(12345_u64);
        let rng2 = RandRng::new(54321_u64);

        let value1 = rng1.next_u32();
        let value2 = rng2.next_u32();

        assert_ne!(
            value1, value2,
            "Different seeds should produce different values"
        );
    }

    // A simulation build refuses operating-system entropy.
    #[cfg(not(getrandom_backend = "custom"))]
    #[test_log::test]
    fn test_rand_rng_with_none_seed_from_entropy() {
        let rng = RandRng::new::<u64, Option<u64>>(None);

        // Should be able to generate values without panicking
        let _value = rng.next_u32();
        let _value = rng.next_u64();
    }

    // A simulation build refuses operating-system entropy (seed the global generator).
    #[cfg(not(getrandom_backend = "custom"))]
    #[test_log::test]
    fn test_global_rng_function() {
        let rng1 = rng();
        let rng2 = rng();

        // Both should work and share state
        let val1 = rng1.next_u32();
        let val2 = rng2.next_u32();

        // They share state, so values should be different (state advanced)
        assert_ne!(val1, val2, "Global RNGs share state");
    }

    #[test_log::test]
    fn test_rand_rng_next_i32_produces_valid_range() {
        let rng = RandRng::new(42_u64);

        // This test simply verifies that next_i32() executes without panicking
        // The range check is redundant since i32 always contains all i32 values
        for _ in 0..100 {
            let _value = rng.next_i32();
            // Any i32 value is valid
        }
    }

    #[test_log::test]
    fn test_rand_rng_fill_bytes() {
        let rng = RandRng::new(42_u64);
        let mut buffer = [0_u8; 32];

        rng.fill_bytes(&mut buffer);

        // Verify that not all bytes are zero (extremely unlikely with proper RNG)
        assert!(
            buffer.iter().any(|&x| x != 0),
            "Fill should produce non-zero bytes"
        );
    }

    #[test_log::test]
    fn test_rand_rng_try_fill_bytes_success() {
        let rng = RandRng::new(42_u64);
        let mut buffer = [0_u8; 32];

        let result = GenericRng::try_fill_bytes(&rng, &mut buffer);
        assert!(result.is_ok(), "try_fill_bytes should succeed");

        // Verify that not all bytes are zero
        assert!(
            buffer.iter().any(|&x| x != 0),
            "Fill should produce non-zero bytes"
        );
    }

    #[test_log::test]
    fn test_rand_rng_core_trait_implementation() {
        let rng = RandRng::new(42_u64);

        // Test RngCore trait methods through GenericRng
        let _u32_val = rng.next_u32();
        let _u64_val = rng.next_u64();

        let mut bytes = [0_u8; 16];
        rng.fill_bytes(&mut bytes);
        assert!(bytes.iter().any(|&x| x != 0));

        let mut bytes2 = [0_u8; 16];
        let result = rng.try_fill_bytes(&mut bytes2);
        assert!(result.is_ok());
        assert!(bytes2.iter().any(|&x| x != 0));
    }

    // A simulation build refuses operating-system entropy (seed the global generator).
    #[cfg(not(getrandom_backend = "custom"))]
    #[test_log::test]
    fn test_global_rng_static_initialization() {
        // Access the global RNG multiple times
        let _rng1 = &*RNG;
        let _rng2 = &*RNG;

        // Should not panic and should be accessible
        let _val = RNG.next_u32();
        // Test passes if no panic occurs
    }

    #[test_log::test]
    fn test_rand_rng_mutable_rng_core_interface() {
        {
            use crate::RandomSource;

            let mut rng = RandRng::new(42_u64);

            // Test the mutable RngCore trait interface (lines 95-111 in rand.rs)
            let val1 = RandomSource::next_u32(&mut rng);
            let val2 = RandomSource::next_u64(&mut rng);
            assert!(val1 > 0 || val2 > 0, "Should produce values");

            let mut buffer = [0_u8; 16];
            RandomSource::fill_bytes(&mut rng, &mut buffer);
            assert!(
                buffer.iter().any(|&x| x != 0),
                "Should fill with non-zero bytes"
            );

            let mut buffer2 = [0_u8; 16];
            RandomSource::fill_bytes(&mut rng, &mut buffer2);
            assert!(
                buffer2.iter().any(|&x| x != 0),
                "Should fill with non-zero bytes"
            );
        }
    }

    #[test_log::test]
    fn test_rand_rng_next_u64_produces_different_values() {
        let rng = RandRng::new(42_u64);

        let val1 = rng.next_u64();
        let val2 = rng.next_u64();
        let val3 = rng.next_u64();

        // At least two of the three values should be different
        assert!(
            val1 != val2 || val2 != val3,
            "next_u64 should produce varying values"
        );
    }
}
