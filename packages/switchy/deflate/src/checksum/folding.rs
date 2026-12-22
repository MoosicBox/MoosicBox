//! Constants for CRC-32 by carry-less multiplication, after Intel's "Fast CRC Computation for
//! Generic Polynomials Using PCLMULQDQ Instruction" (2009), for the bit-reflected polynomial.
//!
//! A 128-bit accumulator `X` that stands `n` bits before the next data is folded onto it as
//! `X.low * fold(n)[0] ^ X.high * fold(n)[1]`, which leaves the remainder modulo the polynomial
//! unchanged. Data is read little-endian, so the low half holds the higher powers of x.

/// `x^n` modulo the CRC-32 polynomial, bit-reflected and doubled: a reflected product comes out
/// one bit low, which the doubling makes up for.
const fn power(n: u32) -> u64 {
    // x^0 is the top bit of a reflected remainder, and multiplying by x shifts right.
    let mut remainder = 0x8000_0000_u32;
    let mut at = 0;
    while at < n {
        remainder = (remainder >> 1) ^ (0xedb8_8320 & (remainder & 1).wrapping_neg());
        at += 1;
    }
    (remainder as u64) << 1
}

/// The multipliers, for the low and high halves, that fold an accumulator over `bits` bits.
pub(super) const fn fold(bits: u32) -> [u64; 2] {
    [power(bits + 32), power(bits - 32)]
}

/// Folds 96 bits to 64 (the paper's k5).
#[cfg(target_arch = "x86_64")]
pub(super) const FOLD_96_TO_64: u64 = power(64);

/// The Barrett reduction's reflected 33-bit polynomial and quotient `floor(x^64 / P)`.
#[cfg(target_arch = "x86_64")]
pub(super) const BARRETT: [u64; 2] = [0x1_db71_0641, 0x1_f701_1641];

#[cfg(test)]
mod tests {
    #[test]
    fn constants_match_the_published_ones() {
        // The paper's k1..k4 (and k5) for the reflected polynomial.
        assert_eq!(super::fold(512), [0x1_5444_2bd4, 0x1_c6e4_1596]);
        assert_eq!(super::fold(128), [0x1_7519_97d0, 0x0_ccaa_009e]);
        assert_eq!(super::power(64), 0x1_63cd_6124);
    }
}
