//! The general-purpose generator: xoshiro256++, its 64-bit seeds expanded by PCG32.
//!
//! xoshiro256++ is Blackman and Vigna's 256-bit generator
//! (<https://prng.di.unimi.it/xoshiro256plusplus.c>): fast, with good statistical quality, and
//! **not** cryptographically secure. [`Xoshiro256PlusPlus::seed_from_u64`] expands a 64-bit
//! seed into the 256-bit state with eight outputs of a PCG32 (XSH-RR) generator, as
//! `rand_core` 0.6 did.
//!
//! The output for a given seed is part of this crate's contract: recorded simulation seeds
//! replay because every value drawn here is the same, on every system and pointer width. It is
//! the same sequence `rand` 0.8's `SmallRng` produced on 64-bit targets (`tests/replay.rs`
//! freezes it), so seeds recorded before this crate owned its generator keep their meaning.

use crate::RandomSource;

/// One PCG32 (XSH-RR) step: advances `state` first (away from a low-weight seed), then
/// outputs 32 bits.
#[allow(clippy::cast_possible_truncation)] // the XSH-RR output function keeps 32 bits
const fn pcg32(state: &mut u64) -> u32 {
    const MUL: u64 = 6_364_136_223_846_793_005;
    const INC: u64 = 11_634_580_027_462_260_723;
    *state = state.wrapping_mul(MUL).wrapping_add(INC);
    let state = *state;
    let xorshifted = (((state >> 18) ^ state) >> 27) as u32;
    xorshifted.rotate_right((state >> 59) as u32)
}

/// xoshiro256++: a fast, seedable, non-cryptographic generator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Xoshiro256PlusPlus {
    s: [u64; 4],
}

impl Xoshiro256PlusPlus {
    /// A generator whose state is `seed`'s four little-endian words.
    ///
    /// An all-zero seed (a fixed point of the generator) is replaced by
    /// [`seed_from_u64(0)`](Self::seed_from_u64).
    #[must_use]
    pub fn from_seed(seed: [u8; 32]) -> Self {
        if seed.iter().all(|&b| b == 0) {
            return Self::seed_from_u64(0);
        }
        let (words, _) = seed.as_chunks::<8>();
        Self {
            s: [
                u64::from_le_bytes(words[0]),
                u64::from_le_bytes(words[1]),
                u64::from_le_bytes(words[2]),
                u64::from_le_bytes(words[3]),
            ],
        }
    }

    /// A generator seeded from one 64-bit value, expanded with PCG32.
    #[must_use]
    pub fn seed_from_u64(mut state: u64) -> Self {
        let mut seed = [0; 32];
        for word in seed.as_chunks_mut::<4>().0 {
            *word = pcg32(&mut state).to_le_bytes();
        }
        Self::from_seed(seed)
    }

    /// A generator seeded with 32 bytes of operating-system entropy.
    ///
    /// # Errors
    ///
    /// * The operating system's entropy source failed (see [`crate::os_fill_bytes`]).
    pub fn from_os_entropy() -> std::io::Result<Self> {
        let mut seed = [0; 32];
        crate::entropy::fill(&mut seed)?;
        Ok(Self::from_seed(seed))
    }

    /// The next 64 bits of output.
    #[inline]
    pub const fn next_u64(&mut self) -> u64 {
        let s = &mut self.s;
        let result = s[0].wrapping_add(s[3]).rotate_left(23).wrapping_add(s[0]);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }

    /// The next 32 bits of output: the high half of [`next_u64`](Self::next_u64).
    #[inline]
    #[allow(clippy::cast_possible_truncation)] // the high half, by design
    pub const fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }
}

impl RandomSource for Xoshiro256PlusPlus {
    #[inline]
    fn next_u32(&mut self) -> u32 {
        Self::next_u32(self)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        Self::next_u64(self)
    }

    #[inline]
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        crate::fill_bytes_via_next(self, dest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference implementation's output for state `[1, 2, 3, 4]`.
    #[test]
    fn reference_vector() {
        let mut seed = [0; 32];
        for (i, word) in [1_u64, 2, 3, 4].iter().enumerate() {
            seed[i * 8..i * 8 + 8].copy_from_slice(&word.to_le_bytes());
        }
        let mut rng = Xoshiro256PlusPlus::from_seed(seed);
        let expected: [u64; 10] = [
            41_943_041,
            58_720_359,
            3_588_806_011_781_223,
            3_591_011_842_654_386,
            9_228_616_714_210_784_205,
            9_973_669_472_204_895_162,
            14_011_001_112_246_962_877,
            12_406_186_145_184_390_807,
            15_849_039_046_786_891_736,
            10_450_023_813_501_588_000,
        ];
        for value in expected {
            assert_eq!(rng.next_u64(), value);
        }
    }

    /// The seed expansion's frozen output for seed 0 (`rand_core` 0.6's value-breakage
    /// vector: the first eight bytes, little-endian).
    #[test]
    fn seed_expansion_vector() {
        let mut state = 0;
        let low = u64::from(pcg32(&mut state));
        let high = u64::from(pcg32(&mut state));
        assert_eq!(low | (high << 32), 5_029_875_928_683_246_316);
    }

    #[test]
    fn all_zero_seed_is_replaced() {
        let mut zero = Xoshiro256PlusPlus::from_seed([0; 32]);
        let mut expected = Xoshiro256PlusPlus::seed_from_u64(0);
        assert_eq!(zero.next_u64(), expected.next_u64());
        assert_ne!(zero.next_u64(), 0);
    }

    #[test]
    fn next_u32_is_the_high_half() {
        let mut a = Xoshiro256PlusPlus::seed_from_u64(7);
        let mut b = a.clone();
        assert_eq!(u64::from(a.next_u32()), b.next_u64() >> 32);
    }
}
