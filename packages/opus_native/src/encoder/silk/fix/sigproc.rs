//! Shared libopus SILK fixed-point signal processing: `sum_sqr_shift.c`,
//! `inner_prod_aligned.c`, `bwexpander*.c`, `LPC_analysis_filter.c`,
//! `LPC_inv_pred_gain.c`, `sort.c`, `fixed/vector_ops_FIX.c`,
//! `fixed/schur*_FIX.c`, `fixed/k2a*_FIX.c`, `fixed/autocorr_FIX.c`
//! (CELT `_celt_autocorr`) and `fixed/apply_sine_window_FIX.c`.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::many_single_char_names
)]

use super::macros::{
    abs, clz32, div32_var_q, fix_const_f32, inverse32_var_q, lshift, mul, rshift_round,
    rshift_round64, sat16, smlabb, smlawb, smlaww, smmul, smulbb, smull, smulwb, smulww,
};

pub(super) const MAX_ORDER_LPC: usize = 24;

/// `silk_sum_sqr_shift`: energy with the right shift that keeps two bits of headroom.
pub(super) fn sum_sqr_shift(x: &[i16]) -> (i32, i32) {
    let len = x.len() as i32;
    let pass = |shift: i32| {
        let mut nrg = 0_i32;
        let mut i = 0;
        while i + 1 < x.len() {
            let mut tmp = smulbb(i32::from(x[i]), i32::from(x[i])) as u32;
            tmp = tmp.wrapping_add(smulbb(i32::from(x[i + 1]), i32::from(x[i + 1])) as u32);
            nrg = (nrg as u32).wrapping_add(tmp >> shift) as i32;
            i += 2;
        }
        if i < x.len() {
            let tmp = smulbb(i32::from(x[i]), i32::from(x[i])) as u32;
            nrg = (nrg as u32).wrapping_add(tmp >> shift) as i32;
        }
        nrg
    };
    let mut shift = 31 - clz32(len);
    let nrg = pass(shift).wrapping_add(len);
    shift = (shift + 3 - clz32(nrg)).max(0);
    (pass(shift), shift)
}

/// `silk_inner_prod_aligned_scale`.
pub(super) fn inner_prod_aligned_scale(a: &[i16], b: &[i16], scale: i32, len: usize) -> i32 {
    let mut sum = 0_i32;
    for i in 0..len {
        sum = sum.wrapping_add(smulbb(i32::from(a[i]), i32::from(b[i])) >> scale);
    }
    sum
}

/// `celt_inner_prod` / `silk_inner_prod_aligned` (fixed point).
pub(super) fn inner_prod(a: &[i16], b: &[i16], len: usize) -> i32 {
    let mut sum = 0_i32;
    for i in 0..len {
        sum = sum.wrapping_add(i32::from(a[i]) * i32::from(b[i]));
    }
    sum
}

/// `silk_inner_prod16`.
pub(super) fn inner_prod16(a: &[i16], b: &[i16], len: usize) -> i64 {
    let mut sum = 0_i64;
    for i in 0..len {
        sum += i64::from(i32::from(a[i]) * i32::from(b[i]));
    }
    sum
}

/// `celt_pitch_xcorr` (fixed point): `xcorr[i] = sum_j x[j] y[i + j]`.
pub(super) fn pitch_xcorr(x: &[i16], y: &[i16], xcorr: &mut [i32], len: usize, max_pitch: usize) {
    for (i, out) in xcorr.iter_mut().enumerate().take(max_pitch) {
        *out = inner_prod(x, &y[i..], len);
    }
}

/// `silk_bwexpander`.
pub(super) fn bwexpander(ar: &mut [i16], mut chirp_q16: i32) {
    let d = ar.len();
    let chirp_minus_one_q16 = chirp_q16 - 65536;
    for value in &mut ar[..d - 1] {
        *value = rshift_round(mul(chirp_q16, i32::from(*value)), 16) as i16;
        chirp_q16 += rshift_round(mul(chirp_q16, chirp_minus_one_q16), 16);
    }
    ar[d - 1] = rshift_round(mul(chirp_q16, i32::from(ar[d - 1])), 16) as i16;
}

/// `silk_bwexpander_32`.
pub(super) fn bwexpander_32(ar: &mut [i32], mut chirp_q16: i32) {
    let d = ar.len();
    let chirp_minus_one_q16 = chirp_q16 - 65536;
    for value in &mut ar[..d - 1] {
        *value = smulww(chirp_q16, *value);
        chirp_q16 += rshift_round(mul(chirp_q16, chirp_minus_one_q16), 16);
    }
    ar[d - 1] = smulww(chirp_q16, ar[d - 1]);
}

/// `silk_LPC_analysis_filter`: `out[..d]` is zeroed.
pub(super) fn lpc_analysis_filter(out: &mut [i16], input: &[i16], b: &[i16], len: usize, d: usize) {
    for ix in d..len {
        let mut out32_q12 = 0_i32;
        for (j, &coefficient) in b.iter().enumerate().take(d) {
            out32_q12 = smlabb(
                out32_q12,
                i32::from(input[ix - 1 - j]),
                i32::from(coefficient),
            );
        }
        out32_q12 = lshift(i32::from(input[ix]), 12).wrapping_sub(out32_q12);
        out[ix] = sat16(rshift_round(out32_q12, 12)) as i16;
    }
    out[..d].fill(0);
}

const QA: i32 = 24;
// Keep libopus's separate multiply and add: `mul_add` rounds once and can
// change the constant.
#[allow(clippy::suboptimal_flops)]
const A_LIMIT: i32 = (0.99975_f64 * (1_i64 << QA) as f64 + 0.5) as i32;

#[inline]
const fn mul32_frac_q(a: i32, b: i32, q: i32) -> i32 {
    rshift_round64(smull(a, b), q) as i32
}

fn lpc_inverse_pred_gain_qa(a_qa: &mut [i32], order: usize) -> i32 {
    let min_inv_gain = fix_const_f32(1.0 / 1e4, 30);
    let mut inv_gain_q30 = 1 << 30;
    for k in (1..order).rev() {
        if a_qa[k] > A_LIMIT || a_qa[k] < -A_LIMIT {
            return 0;
        }
        let rc_q31 = -lshift(a_qa[k], 31 - QA);
        let rc_mult1_q30 = (1 << 30) - smmul(rc_q31, rc_q31);
        inv_gain_q30 = lshift(smmul(inv_gain_q30, rc_mult1_q30), 2);
        if inv_gain_q30 < min_inv_gain {
            return 0;
        }
        let mult2q = 32 - clz32(abs(rc_mult1_q30));
        let rc_mult2 = inverse32_var_q(rc_mult1_q30, mult2q + 30);
        for n in 0..(k + 1) >> 1 {
            let tmp1 = a_qa[n];
            let tmp2 = a_qa[k - n - 1];
            let value = rshift_round64(
                smull(
                    tmp1.saturating_sub(mul32_frac_q(tmp2, rc_q31, 31)),
                    rc_mult2,
                ),
                mult2q,
            );
            if value > i64::from(i32::MAX) || value < i64::from(i32::MIN) {
                return 0;
            }
            a_qa[n] = value as i32;
            let value = rshift_round64(
                smull(
                    tmp2.saturating_sub(mul32_frac_q(tmp1, rc_q31, 31)),
                    rc_mult2,
                ),
                mult2q,
            );
            if value > i64::from(i32::MAX) || value < i64::from(i32::MIN) {
                return 0;
            }
            a_qa[k - n - 1] = value as i32;
        }
    }
    if a_qa[0] > A_LIMIT || a_qa[0] < -A_LIMIT {
        return 0;
    }
    let rc_q31 = -lshift(a_qa[0], 31 - QA);
    let rc_mult1_q30 = (1 << 30) - smmul(rc_q31, rc_q31);
    inv_gain_q30 = lshift(smmul(inv_gain_q30, rc_mult1_q30), 2);
    if inv_gain_q30 < min_inv_gain {
        return 0;
    }
    inv_gain_q30
}

/// `silk_LPC_inverse_pred_gain_c`: inverse prediction gain (Q30), 0 if unstable.
pub(super) fn lpc_inverse_pred_gain(a_q12: &[i16]) -> i32 {
    let order = a_q12.len();
    let mut atmp = [0_i32; MAX_ORDER_LPC];
    let mut dc_resp = 0_i32;
    for k in 0..order {
        dc_resp += i32::from(a_q12[k]);
        atmp[k] = lshift(i32::from(a_q12[k]), QA - 12);
    }
    if dc_resp >= 4096 {
        return 0;
    }
    lpc_inverse_pred_gain_qa(&mut atmp, order)
}

/// `silk_insertion_sort_increasing`: the `k` smallest of `a`, sorted, with indices.
pub(super) fn insertion_sort_increasing(a: &mut [i32], idx: &mut [usize], k: usize) {
    let l = a.len();
    for (i, slot) in idx.iter_mut().enumerate().take(k) {
        *slot = i;
    }
    for i in 1..k {
        let value = a[i];
        let mut j = i as isize - 1;
        while j >= 0 && value < a[j as usize] {
            a[j as usize + 1] = a[j as usize];
            idx[j as usize + 1] = idx[j as usize];
            j -= 1;
        }
        a[(j + 1) as usize] = value;
        idx[(j + 1) as usize] = i;
    }
    for i in k..l {
        let value = a[i];
        if value < a[k - 1] {
            let mut j = k as isize - 2;
            while j >= 0 && value < a[j as usize] {
                a[j as usize + 1] = a[j as usize];
                idx[j as usize + 1] = idx[j as usize];
                j -= 1;
            }
            a[(j + 1) as usize] = value;
            idx[(j + 1) as usize] = i;
        }
    }
}

/// `silk_insertion_sort_decreasing_int16`.
pub(super) fn insertion_sort_decreasing_int16(a: &mut [i16], idx: &mut [usize], k: usize) {
    let l = a.len();
    for (i, slot) in idx.iter_mut().enumerate().take(k) {
        *slot = i;
    }
    for i in 1..k {
        let value = a[i];
        let mut j = i as isize - 1;
        while j >= 0 && value > a[j as usize] {
            a[j as usize + 1] = a[j as usize];
            idx[j as usize + 1] = idx[j as usize];
            j -= 1;
        }
        a[(j + 1) as usize] = value;
        idx[(j + 1) as usize] = i;
    }
    for i in k..l {
        let value = a[i];
        if value > a[k - 1] {
            let mut j = k as isize - 2;
            while j >= 0 && value > a[j as usize] {
                a[j as usize + 1] = a[j as usize];
                idx[j as usize + 1] = idx[j as usize];
                j -= 1;
            }
            a[(j + 1) as usize] = value;
            idx[(j + 1) as usize] = i;
        }
    }
}

/// `silk_insertion_sort_increasing_all_values_int16`.
pub(super) fn insertion_sort_increasing_all_values_int16(a: &mut [i16]) {
    for i in 1..a.len() {
        let value = a[i];
        let mut j = i as isize - 1;
        while j >= 0 && value < a[j as usize] {
            a[j as usize + 1] = a[j as usize];
            j -= 1;
        }
        a[(j + 1) as usize] = value;
    }
}

/// `silk_scale_copy_vector16`.
pub(super) fn scale_copy_vector16(out: &mut [i16], input: &[i16], gain_q16: i32) {
    for (o, &x) in out.iter_mut().zip(input) {
        *o = smulwb(gain_q16, i32::from(x)) as i16;
    }
}

/// `silk_schur64`: reflection coefficients (Q16); returns residual energy.
pub(super) fn schur64(rc_q16: &mut [i32], c: &[i32], order: usize) -> i32 {
    if c[0] <= 0 {
        rc_q16[..order].fill(0);
        return 0;
    }
    let mut cc = [[0_i32; 2]; MAX_ORDER_LPC + 1];
    for k in 0..=order {
        cc[k] = [c[k], c[k]];
    }
    let mut k = 0;
    while k < order {
        if abs(cc[k + 1][0]) >= cc[0][1] {
            rc_q16[k] = if cc[k + 1][0] > 0 {
                -fix_const_f32(0.99, 16)
            } else {
                fix_const_f32(0.99, 16)
            };
            k += 1;
            break;
        }
        let rc_tmp_q31 = div32_var_q(-cc[k + 1][0], cc[0][1], 31);
        rc_q16[k] = rshift_round(rc_tmp_q31, 15);
        for n in 0..order - k {
            let ctmp1 = cc[n + k + 1][0];
            let ctmp2 = cc[n][1];
            cc[n + k + 1][0] = ctmp1.wrapping_add(smmul(lshift(ctmp2, 1), rc_tmp_q31));
            cc[n][1] = ctmp2.wrapping_add(smmul(lshift(ctmp1, 1), rc_tmp_q31));
        }
        k += 1;
    }
    for value in &mut rc_q16[k..order] {
        *value = 0;
    }
    cc[0][1].max(1)
}

/// `silk_schur`: reflection coefficients (Q15); returns residual energy.
pub(super) fn schur(rc_q15: &mut [i16], c: &[i32], order: usize) -> i32 {
    let mut cc = [[0_i32; 2]; MAX_ORDER_LPC + 1];
    let lz = clz32(c[0]);
    for k in 0..=order {
        let value = match lz.cmp(&2) {
            std::cmp::Ordering::Less => c[k] >> 1,
            std::cmp::Ordering::Greater => lshift(c[k], lz - 2),
            std::cmp::Ordering::Equal => c[k],
        };
        cc[k] = [value, value];
    }
    let mut k = 0;
    while k < order {
        if abs(cc[k + 1][0]) >= cc[0][1] {
            rc_q15[k] = if cc[k + 1][0] > 0 {
                -fix_const_f32(0.99, 15) as i16
            } else {
                fix_const_f32(0.99, 15) as i16
            };
            k += 1;
            break;
        }
        let rc_tmp_q15 = sat16(-(cc[k + 1][0] / (cc[0][1] >> 15).max(1)));
        rc_q15[k] = rc_tmp_q15 as i16;
        for n in 0..order - k {
            let ctmp1 = cc[n + k + 1][0];
            let ctmp2 = cc[n][1];
            cc[n + k + 1][0] = smlawb(ctmp1, lshift(ctmp2, 1), rc_tmp_q15);
            cc[n][1] = smlawb(ctmp2, lshift(ctmp1, 1), rc_tmp_q15);
        }
        k += 1;
    }
    for value in &mut rc_q15[k..order] {
        *value = 0;
    }
    cc[0][1].max(1)
}

/// `silk_k2a`: reflection (Q15) to prediction coefficients (Q24).
pub(super) fn k2a(a_q24: &mut [i32], rc_q15: &[i16], order: usize) {
    for k in 0..order {
        let rc = i32::from(rc_q15[k]);
        for n in 0..(k + 1) >> 1 {
            let tmp1 = a_q24[n];
            let tmp2 = a_q24[k - n - 1];
            a_q24[n] = smlawb(tmp1, lshift(tmp2, 1), rc);
            a_q24[k - n - 1] = smlawb(tmp2, lshift(tmp1, 1), rc);
        }
        a_q24[k] = -lshift(rc, 9);
    }
}

/// `silk_k2a_Q16`: reflection (Q16) to prediction coefficients (Q24).
pub(super) fn k2a_q16(a_q24: &mut [i32], rc_q16: &[i32], order: usize) {
    for k in 0..order {
        let rc = rc_q16[k];
        for n in 0..(k + 1) >> 1 {
            let tmp1 = a_q24[n];
            let tmp2 = a_q24[k - n - 1];
            a_q24[n] = smlaww(tmp1, tmp2, rc);
            a_q24[k - n - 1] = smlaww(tmp2, tmp1, rc);
        }
        a_q24[k] = -lshift(rc, 8);
    }
}

const fn ec_ilog(x: i32) -> i32 {
    32 - clz32(x)
}

/// `silk_autocorr` (CELT `_celt_autocorr`, no window): returns the scale.
#[allow(clippy::manual_midpoint)] // `celt_ilog2(ac0) - 30 + 10` halved, as in CELT.
pub(super) fn autocorr(results: &mut [i32], input: &[i16], correlation_count: usize) -> i32 {
    let n = input.len();
    let lag = correlation_count.min(n) - 1;
    let fast_n = n - lag;
    let mut ac0 = 1 + ((n as i32) << 7);
    if n & 1 != 0 {
        ac0 += (i32::from(input[0]) * i32::from(input[0])) >> 9;
    }
    let mut i = n & 1;
    while i < n {
        ac0 += (i32::from(input[i]) * i32::from(input[i])) >> 9;
        ac0 += (i32::from(input[i + 1]) * i32::from(input[i + 1])) >> 9;
        i += 2;
    }
    let mut shift = (ec_ilog(ac0) - 1 - 30 + 10) / 2;
    let scaled: Vec<i16>;
    let x: &[i16] = if shift > 0 {
        scaled = input
            .iter()
            .map(|&v| ((i32::from(v) + (1 << (shift - 1))) >> shift) as i16)
            .collect();
        &scaled
    } else {
        shift = 0;
        input
    };
    pitch_xcorr(x, x, results, fast_n, lag + 1);
    for k in 0..=lag {
        let mut d = 0_i32;
        for i in k + fast_n..n {
            d = d.wrapping_add(i32::from(x[i]) * i32::from(x[i - k]));
        }
        results[k] = results[k].wrapping_add(d);
    }
    shift *= 2;
    if shift <= 0 {
        results[0] = results[0].wrapping_add(1 << -shift);
    }
    if results[0] < 268_435_456 {
        let shift2 = 29 - ec_ilog(results[0]);
        for value in &mut results[..=lag] {
            *value = lshift(*value, shift2);
        }
        shift -= shift2;
    } else if results[0] >= 536_870_912 {
        let shift2 = if results[0] >= 1_073_741_824 { 2 } else { 1 };
        for value in &mut results[..=lag] {
            *value >>= shift2;
        }
        shift += shift2;
    }
    shift
}

const FREQ_TABLE_Q16: [i32; 27] = [
    12111, 9804, 8235, 7100, 6239, 5565, 5022, 4575, 4202, 3885, 3612, 3375, 3167, 2984, 2820,
    2674, 2542, 2422, 2313, 2214, 2123, 2038, 1961, 1889, 1822, 1760, 1702,
];

/// `silk_apply_sine_window`: type 1 rises, type 2 falls.
pub(super) fn apply_sine_window(px_win: &mut [i16], px: &[i16], win_type: i32, length: usize) {
    let f_q16 = FREQ_TABLE_Q16[(length >> 2) - 4];
    let c_q16 = smulwb(f_q16, -f_q16);
    let (mut s0, mut s1) = if win_type == 1 {
        (0, f_q16 + (length as i32 >> 3))
    } else {
        (1 << 16, (1 << 16) + (c_q16 >> 1) + (length as i32 >> 4))
    };
    let mut k = 0;
    while k < length {
        px_win[k] = smulwb((s0 + s1) >> 1, i32::from(px[k])) as i16;
        px_win[k + 1] = smulwb(s1, i32::from(px[k + 1])) as i16;
        s0 = smulwb(s1, c_q16) + lshift(s1, 1) - s0 + 1;
        s0 = s0.min(1 << 16);
        px_win[k + 2] = smulwb((s0 + s1) >> 1, i32::from(px[k + 2])) as i16;
        px_win[k + 3] = smulwb(s0, i32::from(px[k + 3])) as i16;
        s1 = smulwb(s0, c_q16) + lshift(s0, 1) - s1;
        s1 = s1.min(1 << 16);
        k += 4;
    }
}
