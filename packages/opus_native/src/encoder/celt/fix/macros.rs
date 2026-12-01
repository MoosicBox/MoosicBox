//! libopus CELT fixed-point arithmetic (`celt/fixed_generic.h`, `celt/arch.h`)
//! for the 64-bit (`OPUS_FAST_INT64`) build. Arguments the C macros cast to
//! `opus_val16` are truncated the same way here; 32-bit additions wrap like
//! the C does in practice.

pub(super) const Q15ONE: i32 = 32767;
pub(super) const Q31ONE: i32 = 2_147_483_647;
pub(super) const SIG_SHIFT: i32 = 12;
pub(super) const SIG_SAT: i32 = 536_870_911;
pub(super) const NORM_SCALING: i32 = 16384;
pub(super) const DB_SHIFT: i32 = 24;
pub(super) const EPSILON: i32 = 1;
pub(super) const BITRES: i32 = 3;

/// `QCONST16(x, bits)`.
// Keep libopus's separate multiply and add: `mul_add` rounds once and can
// change the constant.
#[allow(clippy::suboptimal_flops)]
pub(super) const fn qconst16(x: f64, bits: i32) -> i32 {
    (0.5 + x * (1_i64 << bits) as f64) as i32 as i16 as i32
}

/// `QCONST32(x, bits)`.
// Keep libopus's separate multiply and add: `mul_add` rounds once and can
// change the constant.
#[allow(clippy::suboptimal_flops)]
pub(super) const fn qconst32(x: f64, bits: i32) -> i32 {
    (0.5 + x * (1_i64 << bits) as f64) as i64 as i32
}

/// `GCONST(x)`: a `celt_glog` constant in Q`DB_SHIFT`.
pub(super) const fn gconst(x: f64) -> i32 {
    qconst32(x, DB_SHIFT)
}

#[inline]
pub(super) const fn extract16(x: i32) -> i32 {
    x as i16 as i32
}

#[inline]
pub(super) const fn shl32(a: i32, shift: i32) -> i32 {
    ((a as u32) << shift) as i32
}

#[inline]
pub(super) const fn shl16(a: i32, shift: i32) -> i32 {
    ((a as u16) << shift) as i16 as i32
}

#[inline]
pub(super) const fn pshr32(a: i32, shift: i32) -> i32 {
    a.wrapping_add((1 << shift) >> 1) >> shift
}

#[inline]
pub(super) const fn vshr32(a: i32, shift: i32) -> i32 {
    if shift > 0 {
        a >> shift
    } else {
        shl32(a, -shift)
    }
}

#[inline]
pub(super) const fn saturate(x: i32, a: i32) -> i32 {
    if x > a {
        a
    } else if x < -a {
        -a
    } else {
        x
    }
}

#[inline]
pub(super) const fn sround16(x: i32, a: i32) -> i32 {
    extract16(saturate(pshr32(x, a), 32767))
}

#[inline]
pub(super) const fn round16(x: i32, a: i32) -> i32 {
    extract16(pshr32(x, a))
}

/// `ADD16`: the sum truncated to `opus_val16`.
#[inline]
pub(super) const fn add16(a: i32, b: i32) -> i32 {
    (a as i16).wrapping_add(b as i16) as i32
}

/// `SUB16`: operands truncated, result left as `int` (not truncated).
#[inline]
pub(super) const fn sub16(a: i32, b: i32) -> i32 {
    a as i16 as i32 - b as i16 as i32
}

#[inline]
pub(super) const fn mult16_16(a: i32, b: i32) -> i32 {
    (a as i16 as i32).wrapping_mul(b as i16 as i32)
}

#[inline]
pub(super) const fn mac16_16(c: i32, a: i32, b: i32) -> i32 {
    c.wrapping_add(mult16_16(a, b))
}

#[inline]
pub(super) const fn mult16_16_q14(a: i32, b: i32) -> i32 {
    mult16_16(a, b) >> 14
}

#[inline]
pub(super) const fn mult16_16_q15(a: i32, b: i32) -> i32 {
    mult16_16(a, b) >> 15
}

#[inline]
pub(super) const fn mult16_16_p15(a: i32, b: i32) -> i32 {
    mult16_16(a, b).wrapping_add(16384) >> 15
}

#[inline]
pub(super) const fn mult16_32_q15(a: i32, b: i32) -> i32 {
    ((a as i16 as i64 * b as i64) >> 15) as i32
}

#[inline]
pub(super) const fn mult16_32_q16(a: i32, b: i32) -> i32 {
    ((a as i16 as i64 * b as i64) >> 16) as i32
}

#[inline]
pub(super) const fn mult32_32_q31(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 31) as i32
}

#[inline]
pub(super) const fn mult32_32_q16(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 16) as i32
}

/// `MAC16_32_Q15` (b must fit in 31 bits).
#[inline]
pub(super) const fn mac16_32_q15(c: i32, a: i32, b: i32) -> i32 {
    c.wrapping_add(mult16_16(a, b >> 15).wrapping_add(mult16_16(a, b & 0x7fff) >> 15))
}

/// `FRAC_MUL16`.
#[inline]
pub(super) const fn frac_mul16(a: i32, b: i32) -> i32 {
    (16384 + (a as i16 as i32) * (b as i16 as i32)) >> 15
}

/// `EC_ILOG`: the number of significant bits (0 for 0).
#[inline]
pub(super) const fn ec_ilog(x: u32) -> i32 {
    32 - x.leading_zeros() as i32
}

/// `celt_ilog2` (undefined for `x <= 0` in C; callers guarantee `x > 0`).
#[inline]
pub(super) const fn celt_ilog2(x: i32) -> i32 {
    ec_ilog(x as u32) - 1
}

#[inline]
pub(super) const fn celt_zlog2(x: i32) -> i32 {
    if x <= 0 { 0 } else { celt_ilog2(x) }
}

/// `celt_sudiv` (truncating signed division by a positive divisor).
#[inline]
pub(super) const fn celt_sudiv(n: i32, d: i32) -> i32 {
    n / d
}

pub(super) fn celt_maxabs16(x: &[i16]) -> i32 {
    let mut maxval = 0_i16;
    let mut minval = 0_i16;
    for &v in x {
        maxval = maxval.max(v);
        minval = minval.min(v);
    }
    i32::from(maxval).max(-i32::from(minval))
}

pub(super) fn celt_maxabs32(x: &[i32]) -> i32 {
    let mut maxval = 0_i32;
    let mut minval = 0_i32;
    for &v in x {
        maxval = maxval.max(v);
        minval = minval.min(v);
    }
    maxval.max(minval.wrapping_neg())
}

/// `celt_inner_prod_c`.
pub(super) fn celt_inner_prod(x: &[i16], y: &[i16], n: usize) -> i32 {
    let mut xy = 0_i32;
    for i in 0..n {
        xy = mac16_16(xy, i32::from(x[i]), i32::from(y[i]));
    }
    xy
}

/// `dual_inner_prod_c`: `(x.y01, x.y02)`.
pub(super) fn dual_inner_prod(x: &[i16], y01: &[i16], y02: &[i16], n: usize) -> (i32, i32) {
    let mut xy01 = 0_i32;
    let mut xy02 = 0_i32;
    for i in 0..n {
        xy01 = mac16_16(xy01, i32::from(x[i]), i32::from(y01[i]));
        xy02 = mac16_16(xy02, i32::from(x[i]), i32::from(y02[i]));
    }
    (xy01, xy02)
}
