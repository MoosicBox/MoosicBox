//! libopus SILK fixed-point arithmetic (`silk/macros.h`, `SigProc_FIX.h`,
//! `Inlines.h`) for the 64-bit (`OPUS_FAST_INT64`) build. C wraps on signed
//! overflow in practice, so additions and multiplications wrap here too.
#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

#[inline]
pub(super) const fn smulwb(a: i32, b: i32) -> i32 {
    ((a as i64 * (b as i16) as i64) >> 16) as i32
}

#[inline]
pub(super) const fn smlawb(a: i32, b: i32, c: i32) -> i32 {
    (a as i64 + ((b as i64 * (c as i16) as i64) >> 16)) as i32
}

#[inline]
pub(super) const fn smlawt(a: i32, b: i32, c: i32) -> i32 {
    (a as i64 + ((b as i64 * (c as i64 >> 16)) >> 16)) as i32
}

#[inline]
pub(super) const fn smulbb(a: i32, b: i32) -> i32 {
    (a as i16 as i32).wrapping_mul(b as i16 as i32)
}

#[inline]
pub(super) const fn smlabb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add((b as i16 as i32).wrapping_mul(c as i16 as i32))
}

#[inline]
pub(super) const fn smull(a: i32, b: i32) -> i64 {
    a as i64 * b as i64
}

#[inline]
pub(super) const fn smulww(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 16) as i32
}

#[inline]
pub(super) const fn smlaww(a: i32, b: i32, c: i32) -> i32 {
    (a as i64 + ((b as i64 * c as i64) >> 16)) as i32
}

#[inline]
pub(super) const fn smmul(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 32) as i32
}

#[inline]
pub(super) const fn mul(a: i32, b: i32) -> i32 {
    a.wrapping_mul(b)
}

#[inline]
pub(super) const fn mla(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(b.wrapping_mul(c))
}

#[inline]
pub(super) const fn add32(a: i32, b: i32) -> i32 {
    a.wrapping_add(b)
}

#[inline]
pub(super) const fn add_pos_sat32(a: i32, b: i32) -> i32 {
    if (a as u32).wrapping_add(b as u32) & 0x8000_0000 != 0 {
        i32::MAX
    } else {
        a.wrapping_add(b)
    }
}

#[inline]
pub(super) const fn sat16(a: i32) -> i32 {
    if a > i16::MAX as i32 {
        i16::MAX as i32
    } else if a < i16::MIN as i32 {
        i16::MIN as i32
    } else {
        a
    }
}

#[inline]
pub(super) const fn lshift(a: i32, shift: i32) -> i32 {
    ((a as u32) << shift) as i32
}

#[inline]
pub(super) const fn lshift64(a: i64, shift: i32) -> i64 {
    ((a as u64) << shift) as i64
}

#[inline]
pub(super) const fn rshift_round(a: i32, shift: i32) -> i32 {
    if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1)) + 1) >> 1
    }
}

#[inline]
pub(super) const fn rshift_round64(a: i64, shift: i32) -> i64 {
    if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1)) + 1) >> 1
    }
}

#[inline]
pub(super) const fn limit(a: i32, limit1: i32, limit2: i32) -> i32 {
    if limit1 > limit2 {
        if a > limit1 {
            limit1
        } else if a < limit2 {
            limit2
        } else {
            a
        }
    } else if a > limit2 {
        limit2
    } else if a < limit1 {
        limit1
    } else {
        a
    }
}

#[inline]
pub(super) const fn lshift_sat32(a: i32, shift: i32) -> i32 {
    lshift(limit(a, i32::MIN >> shift, i32::MAX >> shift), shift)
}

/// `silk_abs` (wraps for `i32::MIN`, like C).
#[inline]
pub(super) const fn abs(a: i32) -> i32 {
    if a > 0 { a } else { a.wrapping_neg() }
}

#[inline]
pub(super) const fn clz32(a: i32) -> i32 {
    (a as u32).leading_zeros() as i32
}

#[inline]
pub(super) const fn clz64(a: i64) -> i32 {
    (a as u64).leading_zeros() as i32
}

#[inline]
pub(super) const fn ror32(a: i32, rot: i32) -> i32 {
    let x = a as u32;
    if rot < 0 {
        x.rotate_left((-rot) as u32) as i32
    } else {
        x.rotate_right(rot as u32) as i32
    }
}

/// `silk_CLZ_FRAC`: leading zeros and the 7 bits after the leading one.
#[inline]
pub(super) const fn clz_frac(a: i32) -> (i32, i32) {
    let lz = clz32(a);
    (lz, ror32(a, 24 - lz) & 0x7f)
}

pub(super) const fn sqrt_approx(x: i32) -> i32 {
    if x <= 0 {
        return 0;
    }
    let (lz, frac) = clz_frac(x);
    let mut y = if lz & 1 != 0 { 32768 } else { 46214 };
    y >>= lz >> 1;
    smlawb(y, y, smulbb(213, frac))
}

pub(super) const fn div32_var_q(a32: i32, b32: i32, q_res: i32) -> i32 {
    let a_headrm = clz32(abs(a32)) - 1;
    let mut a32_nrm = lshift(a32, a_headrm);
    let b_headrm = clz32(abs(b32)) - 1;
    let b32_nrm = lshift(b32, b_headrm);
    let b32_inv = (i32::MAX >> 2) / (b32_nrm >> 16);
    let mut result = smulwb(a32_nrm, b32_inv);
    a32_nrm = a32_nrm.wrapping_sub(lshift(smmul(b32_nrm, result), 3));
    result = smlawb(result, a32_nrm, b32_inv);
    let lshift_amount = 29 + a_headrm - b_headrm - q_res;
    if lshift_amount < 0 {
        lshift_sat32(result, -lshift_amount)
    } else if lshift_amount < 32 {
        result >> lshift_amount
    } else {
        0
    }
}

pub(super) const fn inverse32_var_q(b32: i32, q_res: i32) -> i32 {
    let b_headrm = clz32(abs(b32)) - 1;
    let b32_nrm = lshift(b32, b_headrm);
    let b32_inv = (i32::MAX >> 2) / (b32_nrm >> 16);
    let mut result = lshift(b32_inv, 16);
    let err_q32 = lshift((1 << 29) - smulwb(b32_nrm, b32_inv), 3);
    result = smlaww(result, err_q32, b32_inv);
    let lshift_amount = 61 - b_headrm - q_res;
    if lshift_amount <= 0 {
        lshift_sat32(result, -lshift_amount)
    } else if lshift_amount < 32 {
        result >> lshift_amount
    } else {
        0
    }
}

/// `silk_lin2log`: approximation of `128 * log2(x)`.
pub(super) const fn lin2log(x: i32) -> i32 {
    let (lz, frac) = clz_frac(x);
    smlawb(frac, mul(frac, 128 - frac), 179) + lshift(31 - lz, 7)
}

/// `silk_log2lin`: approximation of `2^(x / 128)`.
pub(super) const fn log2lin(x: i32) -> i32 {
    if x < 0 {
        return 0;
    }
    if x >= 3967 {
        return i32::MAX;
    }
    let mut out: i32 = 1 << (x >> 7);
    let frac = x & 0x7f;
    if x < 2048 {
        out = out.wrapping_add(mul(out, smlawb(frac, smulbb(frac, 128 - frac), -174)) >> 7);
    } else {
        out = mla(out, out >> 7, smlawb(frac, smulbb(frac, 128 - frac), -174));
    }
    out
}

const SIGM_SLOPE_Q10: [i32; 6] = [237, 153, 73, 30, 12, 7];
const SIGM_POS_Q15: [i32; 6] = [16384, 23955, 28861, 31213, 32178, 32548];
const SIGM_NEG_Q15: [i32; 6] = [16384, 8812, 3906, 1554, 589, 219];

/// `silk_sigm_Q15`: approximate sigmoid of a Q5 input.
pub(super) const fn sigm_q15(in_q5: i32) -> i32 {
    if in_q5 < 0 {
        let x = -in_q5;
        if x >= 6 * 32 {
            0
        } else {
            let ind = (x >> 5) as usize;
            SIGM_NEG_Q15[ind] - smulbb(SIGM_SLOPE_Q10[ind], x & 0x1f)
        }
    } else if in_q5 >= 6 * 32 {
        32767
    } else {
        let ind = (in_q5 >> 5) as usize;
        SIGM_POS_Q15[ind] + smulbb(SIGM_SLOPE_Q10[ind], in_q5 & 0x1f)
    }
}

/// `SILK_FIX_CONST` for a double constant.
// Keep libopus's separate multiply and add: `mul_add` rounds once and can
// change the constant.
#[allow(clippy::suboptimal_flops)]
pub(super) const fn fix_const(value: f64, q: i32) -> i32 {
    (value * (1_i64 << q) as f64 + 0.5) as i32
}

/// `SILK_FIX_CONST` for a single-precision constant (C evaluates the
/// product in `float` when the constant is a `float` literal).
pub(super) const fn fix_const_f32(value: f32, q: i32) -> i32 {
    ((value * (1_i64 << q) as f32) as f64 + 0.5) as i32
}

/// `silk_RAND`.
#[inline]
pub(super) const fn rand(seed: i32) -> i32 {
    907_633_515_i32.wrapping_add(seed.wrapping_mul(196_314_165))
}
