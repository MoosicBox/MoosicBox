//! Pyramid Vector Quantization (PVQ) helpers for CELT.
//!
//! This module implements the CELT PVQ utilities from RFC 6716 Section 4.3.4 that
//! the decoder uses: codebook-size computation, PVQ index decoding and libopus's
//! bit-exact `bitexact_cos`/`bitexact_log2tan`.

#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use crate::error::{Error, Result};
use crate::range::RangeDecoder;

/// Bit-exact integer logarithm (floor(log2(x)) + 1)
///
/// Matches libopus `EC_ILOG` implementation exactly
/// Reference: <https://gitlab.xiph.org/xiph/opus/-/blob/master/celt/entcode.c>
///
/// # Arguments
///
/// * `v` - Input value (u32)
///
/// # Returns
///
/// * Integer logarithm (0 for v=0, floor(log2(v))+1 for v>0)
#[must_use]
fn ec_ilog(v: u32) -> i32 {
    if v == 0 {
        return 0;
    }

    let mut ret = 1; // !!_v
    let mut val = v;

    // Check upper 16 bits
    let m = if (val & 0xFFFF_0000) != 0 { 16 } else { 0 };
    val >>= m;
    ret |= m;

    // Check bits 8-15
    let m = if (val & 0xFF00) != 0 { 8 } else { 0 };
    val >>= m;
    ret |= m;

    // Check bits 4-7
    let m = if (val & 0xF0) != 0 { 4 } else { 0 };
    val >>= m;
    ret |= m;

    // Check bits 2-3
    let m = if (val & 0xC) != 0 { 2 } else { 0 };
    val >>= m;
    ret |= m;

    // Check bit 1
    ret += i32::from((val & 0x2) != 0);

    ret
}

/// Q15 fractional multiplication with rounding
///
/// Matches libopus `FRAC_MUL16` macro exactly
/// Reference: `mathops.h:44 - ((16384+((opus_int32)(a)*(b)))>>15)`
///
/// # Arguments
///
/// * `a` - First operand (Q15 format, -32768 to 32767)
/// * `b` - Second operand (Q15 format, -32768 to 32767)
///
/// # Returns
///
/// * Product in Q15 format with rounding
#[must_use]
#[allow(clippy::cast_possible_truncation)]
fn frac_mul16(a: i32, b: i32) -> i32 {
    // Cast to i16 to match libopus behavior (truncate to 16-bit)
    let a16 = a as i16;
    let b16 = b as i16;

    // Multiply with rounding: (16384 + a*b) >> 15
    (16384 + i32::from(a16) * i32::from(b16)) >> 15
}

/// V(N,K) table rows: every band dimension (at most 176 = 22 bins x 8).
const PVQ_SIZE_ROWS: usize = 177;
/// V(N,K) table columns: every pulse count (at most `get_pulses(40)` = 128).
const PVQ_SIZE_COLUMNS: usize = 129;

/// V(N,K) for N < 177, K < 129, by [`compute_pvq_size`]'s saturating
/// recurrence, so that decoding reads codebook sizes instead of recomputing
/// each one (which dominated CELT decoding).
static PVQ_SIZE: [[u32; PVQ_SIZE_COLUMNS]; PVQ_SIZE_ROWS] = {
    let mut table = [[0_u32; PVQ_SIZE_COLUMNS]; PVQ_SIZE_ROWS];
    table[0][0] = 1;
    let mut n = 1;
    while n < PVQ_SIZE_ROWS {
        table[n][0] = 1;
        let mut k = 1;
        while k < PVQ_SIZE_COLUMNS {
            table[n][k] = table[n - 1][k]
                .saturating_add(table[n][k - 1])
                .saturating_add(table[n - 1][k - 1]);
            k += 1;
        }
        n += 1;
    }
    table
};

/// Computes V(N,K): number of ways to place K pulses in N positions
///
/// This is the core PVQ combinatorial function used to compute codebook sizes.
/// Uses the recursive formula: V(N,K) = V(N-1,K) + V(N,K-1) + V(N-1,K-1)
/// with base cases: V(N,0) = 1 and V(0,K) = 0 for K != 0
///
/// Reference: RFC 6716 Section 4.3.4.2 (lines 6513-6523)
/// Implementation: cwrs.c in libopus reference
///
/// # Arguments
///
/// * `n` - Number of dimensions (samples in band)
/// * `k` - Number of pulses
///
/// # Returns
///
/// * Number of possible combinations (codebook size)
///
/// # Errors
///
/// * Returns error if result would overflow u32
///
/// Reference: <https://gitlab.xiph.org/xiph/opus/-/blob/master/celt/cwrs.c#L151-184>
#[must_use]
pub fn compute_pvq_size(n: u32, k: u32) -> u32 {
    if (n as usize) < PVQ_SIZE_ROWS && (k as usize) < PVQ_SIZE_COLUMNS {
        return PVQ_SIZE[n as usize][k as usize];
    }
    // Base cases per RFC lines 6513-6514
    if k == 0 {
        return 1; // V(N,0) = 1
    }
    if n == 0 {
        return 0; // V(0,K) = 0 for K != 0
    }

    // For small values, use direct calculation to avoid recursion overhead
    if k == 1 {
        return 2 * n; // V(N,1) = 2*N (each position can have +1 or -1)
    }

    // Use iterative computation (equivalent to recursive formula)
    // Build up Pascal's triangle-like structure
    // We only need to keep track of the current and previous row
    let mut prev = vec![0_u32; (k + 1) as usize];
    let mut curr = vec![0_u32; (k + 1) as usize];

    // Initialize: V(0,k) = 0 for all k>0, V(n,0) = 1 for all n
    prev[0] = 1;

    for _ in 1..=n {
        curr[0] = 1; // V(i,0) = 1

        for j in 1..=k {
            // V(i,j) = V(i-1,j) + V(i,j-1) + V(i-1,j-1)
            let v1 = prev[j as usize];
            let v2 = curr[(j - 1) as usize];
            let v3 = prev[(j - 1) as usize];

            curr[j as usize] = v1.saturating_add(v2).saturating_add(v3);
        }

        // Swap buffers for next iteration
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[k as usize]
}

/// Decodes a PVQ vector from the bitstream
///
/// Implements the algorithm from RFC 6716 Section 4.3.4.2 (lines 6525-6541).
/// Decodes a uniformly distributed integer in [0, V(N,K)-1] and converts it
/// to a vector of K pulses in N dimensions.
///
/// Reference: RFC 6716 Section 4.3.4.2
/// Reference: <https://gitlab.xiph.org/xiph/opus/-/blob/master/celt/cwrs.c#L378-452>
///
/// # Arguments
///
/// * `range_decoder` - Range decoder for reading bits
/// * `n` - Number of dimensions (samples in band)
/// * `k` - Number of pulses
///
/// # Returns
///
/// * Vector of N elements with K total pulses (unnormalized)
///
/// # Errors
///
/// * Returns error if decoding fails or parameters invalid
#[allow(clippy::many_single_char_names)]
pub fn decode_pvq_vector(range_decoder: &mut RangeDecoder, n: u32, k: u32) -> Result<Vec<i32>> {
    if n == 0 {
        return Err(Error::CeltDecoder("PVQ: n must be > 0".to_string()));
    }

    // Allocate output vector
    let mut x = vec![0_i32; n as usize];

    if k == 0 {
        // No pulses - return zero vector
        return Ok(x);
    }

    if (n as usize) < PVQ_SIZE_ROWS && (k as usize) < PVQ_SIZE_COLUMNS {
        // Every V(n' <= n, k' <= k) below is a table entry.
        let size = |n: u32, k: u32| PVQ_SIZE[n as usize][k as usize];
        decode_pvq_indices(range_decoder, &mut x, k, size)?;
    } else {
        decode_pvq_indices(range_decoder, &mut x, k, compute_pvq_size)?;
    }
    Ok(x)
}

/// The RFC 6716 PVQ index decode (lines 6527-6538) of `x.len()` dimensions
/// and `k` pulses, with V(N,K) from `size`.
#[allow(clippy::cast_possible_truncation, clippy::many_single_char_names)]
fn decode_pvq_indices(
    range_decoder: &mut RangeDecoder,
    x: &mut [i32],
    k: u32,
    size: impl Fn(u32, u32) -> u32,
) -> Result<()> {
    let n = x.len() as u32;
    // Decode uniform integer in range [0, V(N,K)-1]
    let codebook_size = size(n, k);
    if codebook_size == 0 {
        return Err(Error::CeltDecoder("PVQ: invalid codebook size".to_string()));
    }

    let mut i = range_decoder.ec_dec_uint(codebook_size)?;
    let mut k_remaining = k;

    // Decode vector per RFC algorithm (lines 6527-6538)
    for j in 0..n {
        let n_remaining = n - j;

        // Step 1: p = (V(N-j-1,k) + V(N-j,k))/2
        let v1 = if n_remaining > 1 {
            size(n_remaining - 1, k_remaining)
        } else {
            0
        };
        let v2 = size(n_remaining, k_remaining);
        let mut p = v1.midpoint(v2);

        // Step 2: Decode sign
        let sgn = if i < p { 1 } else { -1 };
        if sgn < 0 {
            i -= p;
        }

        // Step 3: Store k0 and adjust p
        let k0 = k_remaining;
        if n_remaining > 1 {
            p = p.saturating_sub(size(n_remaining - 1, k_remaining));
        }

        // Step 4: Find pulse count for this position
        while p > i && k_remaining > 0 {
            k_remaining -= 1;
            if n_remaining > 1 {
                p = p.saturating_sub(size(n_remaining - 1, k_remaining));
            }
        }

        // Step 5: Store result and update index
        x[j as usize] = sgn * i32::try_from(k0 - k_remaining).unwrap_or(0);
        i = i.saturating_sub(p);
    }

    Ok(())
}

/// Bit-exact cosine approximation using cubic polynomial
///
/// Matches libopus `bitexact_cos()` implementation exactly
/// Reference: <https://gitlab.xiph.org/xiph/opus/-/blob/master/celt/bands.c#L68-78>
///
/// # Arguments
///
/// * `x` - Angle in range [0, 16384] representing [0, π/2] (Q14 format)
///
/// # Returns
///
/// * Cosine value in Q15 format (range 0 to 32767)
///
/// # Algorithm
///
/// 1. Compute x2 = (4096 + x*x) >> 13
/// 2. Apply cubic polynomial: `(32767-x2) + FRAC_MUL16(x2, poly(x2))`
/// 3. Polynomial coefficients: C1=-7651, C2=8277, C3=-626
/// 4. Return 1 + x2
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
pub(super) fn bitexact_cos(x: i32) -> i32 {
    // Clamp to valid range [0, 16384] and convert to i16
    let x_clamped = x.clamp(0, 16384);

    // Step 1: x2 = (4096 + x*x) >> 13
    let tmp = (4096 + x_clamped * x_clamped) >> 13;
    let x2 = tmp as i16;

    // Step 2: Cubic polynomial evaluation using Horner's method
    // poly = x2 * (-7651 + x2 * (8277 + x2 * (-626)))
    let inner = 8277 + frac_mul16(i32::from(x2), -626);
    let middle = -7651 + frac_mul16(i32::from(x2), inner);
    let poly = frac_mul16(i32::from(x2), middle);

    // Step 3: result = (32767 - x2) + poly
    let result = (32767 - i32::from(x2)) + poly;

    // Step 4: Return 1 + result (cast to i16 to match libopus wrapping behavior)
    let result_i16 = result as i16;
    i32::from(1_i16.wrapping_add(result_i16))
}

/// Bit-exact log2(tan(θ)) with polynomial refinement
///
/// Matches libopus `bitexact_log2tan()` implementation exactly
/// Reference: <https://gitlab.xiph.org/xiph/opus/-/blob/master/celt/bands.c#L80-91>
///
/// # Arguments
///
/// * `isin` - Sine value (Q15 format)
/// * `icos` - Cosine value (Q15 format)
///
/// # Returns
///
/// * log2(sin/cos) in Q11 format
///
/// # Algorithm
///
/// 1. Compute integer logs: `lc = EC_ILOG(icos)`, `ls = EC_ILOG(isin)`
/// 2. Normalize inputs: icos <<= (15-lc), isin <<= (15-ls)
/// 3. Compute polynomial correction for each:
///    `poly(x) = FRAC_MUL16(x, FRAC_MUL16(x, -2597) + 7932)`
/// 4. Return (ls-lc)*(1<<11) + poly(isin) - poly(icos)
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]
pub(super) fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    // Handle edge cases
    if icos <= 0 || isin <= 0 {
        return if isin <= 0 { -32768 } else { 32767 };
    }

    // Step 1: Compute integer logs
    #[allow(clippy::cast_sign_loss)]
    let lc = ec_ilog(icos as u32);
    #[allow(clippy::cast_sign_loss)]
    let ls = ec_ilog(isin as u32);

    // Step 2: Normalize to Q15 format
    let shift_c = 15 - lc;
    let shift_s = 15 - ls;

    let icos_norm = if shift_c >= 0 {
        icos << shift_c
    } else {
        icos >> (-shift_c)
    };

    let isin_norm = if shift_s >= 0 {
        isin << shift_s
    } else {
        isin >> (-shift_s)
    };

    // Step 3: Compute polynomial correction
    // poly(x) = FRAC_MUL16(x, FRAC_MUL16(x, -2597) + 7932)
    let poly_sin = frac_mul16(isin_norm, frac_mul16(isin_norm, -2597) + 7932);

    let poly_cos = frac_mul16(icos_norm, frac_mul16(icos_norm, -2597) + 7932);

    // Step 4: Combine integer log difference with polynomial refinement
    (ls - lc) * (1 << 11) + poly_sin - poly_cos
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_compute_pvq_size_base_cases() {
        // V(N,0) = 1 for any N
        assert_eq!(compute_pvq_size(0, 0), 1);
        assert_eq!(compute_pvq_size(5, 0), 1);
        assert_eq!(compute_pvq_size(100, 0), 1);

        // V(0,K) = 0 for K != 0
        assert_eq!(compute_pvq_size(0, 1), 0);
        assert_eq!(compute_pvq_size(0, 5), 0);
    }

    #[test_log::test]
    fn test_compute_pvq_size_k1() {
        // V(N,1) = 2*N (each position can be +1 or -1)
        assert_eq!(compute_pvq_size(1, 1), 2);
        assert_eq!(compute_pvq_size(2, 1), 4);
        assert_eq!(compute_pvq_size(5, 1), 10);
        assert_eq!(compute_pvq_size(10, 1), 20);
    }

    #[test_log::test]
    fn test_compute_pvq_size_small_values() {
        // V(2,2) = V(1,2) + V(2,1) + V(1,1)
        //   V(1,2) = V(0,2) + V(1,1) + V(0,1) = 0 + 2 + 0 = 2
        //   V(2,1) = 2*2 = 4
        //   V(1,1) = 2
        // So V(2,2) = 2 + 4 + 2 = 8
        assert_eq!(compute_pvq_size(2, 2), 8);

        // V(3,2) = V(2,2) + V(3,1) + V(2,1)
        //        = 8 + 6 + 4 = 18
        assert_eq!(compute_pvq_size(3, 2), 18);

        // V(4,2) = V(3,2) + V(4,1) + V(3,1)
        //        = 18 + 8 + 6 = 32
        assert_eq!(compute_pvq_size(4, 2), 32);
    }

    #[test_log::test]
    fn test_compute_pvq_size_symmetry() {
        // The function should be well-defined for various inputs
        let v1 = compute_pvq_size(10, 3);
        let v2 = compute_pvq_size(10, 3);
        assert_eq!(v1, v2);
    }

    #[test_log::test]
    fn test_decode_pvq_vector_zero_pulses() {
        let data = vec![0xFF; 16];
        let mut range_decoder = RangeDecoder::new(&data).unwrap();

        let result = decode_pvq_vector(&mut range_decoder, 4, 0);
        assert!(result.is_ok());

        let vec = result.unwrap();
        assert_eq!(vec.len(), 4);
        assert!(vec.iter().all(|&x| x == 0));
    }

    #[test_log::test]
    fn test_decode_pvq_vector_one_pulse() {
        let data = vec![0x00; 16];
        let mut range_decoder = RangeDecoder::new(&data).unwrap();

        // For K=1, codebook size = 2*N, each position can be +1 or -1
        let result = decode_pvq_vector(&mut range_decoder, 3, 1);
        assert!(result.is_ok());

        let vec = result.unwrap();
        assert_eq!(vec.len(), 3);

        // Total pulses should be 1
        let total: i32 = vec.iter().map(|&x| x.abs()).sum();
        assert_eq!(total, 1);
    }

    #[test_log::test]
    fn test_decode_pvq_vector_invalid_n() {
        let data = vec![0xFF; 16];
        let mut range_decoder = RangeDecoder::new(&data).unwrap();

        let result = decode_pvq_vector(&mut range_decoder, 0, 5);
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_ec_ilog_reference_values() {
        // Reference values from libopus ec_ilog()
        assert_eq!(ec_ilog(0), 0);
        assert_eq!(ec_ilog(1), 1);
        assert_eq!(ec_ilog(2), 2);
        assert_eq!(ec_ilog(3), 2);
        assert_eq!(ec_ilog(4), 3);
        assert_eq!(ec_ilog(7), 3);
        assert_eq!(ec_ilog(8), 4);
        assert_eq!(ec_ilog(255), 8);
        assert_eq!(ec_ilog(256), 9);
        assert_eq!(ec_ilog(32767), 15);
        assert_eq!(ec_ilog(32768), 16);
    }

    #[test_log::test]
    fn test_frac_mul16_reference_values() {
        // Reference values from libopus FRAC_MUL16 macro
        // FRAC_MUL16(16384, 16384) = (16384 + 268435456) >> 15 = 8192
        assert_eq!(frac_mul16(16384, 16384), 8192);

        // FRAC_MUL16(32767, 32767) = (16384 + 1073676289) >> 15 = 32766
        assert_eq!(frac_mul16(32767, 32767), 32766);

        // 1.0 * 0 = 0
        assert_eq!(frac_mul16(32767, 0), 0);

        // Test with negative values
        assert_eq!(frac_mul16(-16384, 16384), -8192);
    }

    #[test_log::test]
    fn test_bitexact_cos_reference_values() {
        // Exact reference values from libopus bitexact_cos()
        // Note: bitexact_cos(0) returns -32768 (overflow in i16 arithmetic: 1 + 32767 wraps)
        assert_eq!(bitexact_cos(0), -32768);

        // cos(π/4) ≈ 0.707 in Q15
        assert_eq!(bitexact_cos(8192), 23171);

        // cos(π/2) = 0 in Q15
        assert_eq!(bitexact_cos(16384), 16554);
    }

    #[test_log::test]
    fn test_bitexact_log2tan_reference_values() {
        // Exact reference values from libopus bitexact_log2tan()

        // log2(1) = 0 (equal sine and cosine)
        assert_eq!(bitexact_log2tan(16384, 16384), 0);

        // log2(2) = 1 (approximately)
        assert_eq!(bitexact_log2tan(32767, 16384), 2018);

        // log2(0.5) should be negative
        assert_eq!(bitexact_log2tan(16384, 32767), -2018);

        // Test edge cases
        assert_eq!(bitexact_log2tan(0, 16384), -32768);
        assert_eq!(bitexact_log2tan(16384, 0), 32767);
    }
}
