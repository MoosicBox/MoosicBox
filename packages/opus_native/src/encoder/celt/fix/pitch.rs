//! Fixed-point pitch analysis (`celt/pitch.c`) and its LPC helpers
//! (`celt/celt_lpc.c`: `_celt_lpc`, `_celt_autocorr`).

use super::macros::{
    Q15ONE, SIG_SHIFT, celt_ilog2, celt_inner_prod, celt_maxabs16, celt_maxabs32, dual_inner_prod,
    ec_ilog, extract16, mac16_16, mult16_16, mult16_16_q15, mult16_32_q15, mult32_32_q16,
    mult32_32_q31, pshr32, qconst16, qconst32, round16, shl32, vshr32,
};
use super::mathops::{celt_rsqrt_norm, frac_div32};

const CELT_LPC_ORDER: usize = 24;

/// `celt_pitch_xcorr_c`; returns `maxcorr`.
pub(super) fn celt_pitch_xcorr(
    x: &[i16],
    y: &[i16],
    xcorr: &mut [i32],
    len: usize,
    max_pitch: usize,
) -> i32 {
    let mut maxcorr = 1_i32;
    let mut i = 0;
    while i + 3 < max_pitch {
        let mut sum = [0_i32; 4];
        for j in 0..len {
            let xj = i32::from(x[j]);
            for (k, s) in sum.iter_mut().enumerate() {
                *s = mac16_16(*s, xj, i32::from(y[i + j + k]));
            }
        }
        xcorr[i..i + 4].copy_from_slice(&sum);
        maxcorr = maxcorr.max(sum[0].max(sum[1]).max(sum[2].max(sum[3])));
        i += 4;
    }
    while i < max_pitch {
        let sum = celt_inner_prod(x, &y[i..], len);
        xcorr[i] = sum;
        maxcorr = maxcorr.max(sum);
        i += 1;
    }
    maxcorr
}

fn find_best_pitch(
    xcorr: &[i32],
    y: &[i16],
    len: usize,
    max_pitch: usize,
    best_pitch: &mut [usize; 2],
    yshift: i32,
    maxcorr: i32,
) {
    let xshift = celt_ilog2(maxcorr) - 14;
    let mut syy = 1_i32;
    let mut best_num = [-1_i32; 2];
    let mut best_den = [0_i32; 2];
    best_pitch[0] = 0;
    best_pitch[1] = 1;
    for j in 0..len {
        syy = syy.wrapping_add(mult16_16(i32::from(y[j]), i32::from(y[j])) >> yshift);
    }
    for i in 0..max_pitch {
        if xcorr[i] > 0 {
            let xcorr16 = extract16(vshr32(xcorr[i], xshift));
            let num = extract16(mult16_16_q15(xcorr16, xcorr16));
            if mult16_32_q15(num, best_den[1]) > mult16_32_q15(best_num[1], syy) {
                if mult16_32_q15(num, best_den[0]) > mult16_32_q15(best_num[0], syy) {
                    best_num[1] = best_num[0];
                    best_den[1] = best_den[0];
                    best_pitch[1] = best_pitch[0];
                    best_num[0] = num;
                    best_den[0] = syy;
                    best_pitch[0] = i;
                } else {
                    best_num[1] = num;
                    best_den[1] = syy;
                    best_pitch[1] = i;
                }
            }
        }
        let a = i32::from(y[i + len]);
        let b = i32::from(y[i]);
        syy = syy.wrapping_add((mult16_16(a, a) >> yshift) - (mult16_16(b, b) >> yshift));
        syy = syy.max(1);
    }
}

fn celt_fir5(x: &mut [i16], num: &[i32; 5], n: usize) {
    let mut mem = [0_i32; 5];
    for xi in x.iter_mut().take(n) {
        let mut sum = shl32(i32::from(*xi), SIG_SHIFT);
        for k in 0..5 {
            sum = mac16_16(sum, num[k], mem[k]);
        }
        mem[4] = mem[3];
        mem[3] = mem[2];
        mem[2] = mem[1];
        mem[1] = mem[0];
        mem[0] = i32::from(*xi);
        *xi = round16(sum, SIG_SHIFT) as i16;
    }
}

/// `_celt_lpc` (fixed point, `OPUS_FAST_INT64`).
fn celt_lpc(lpc_out: &mut [i16], ac: &[i32], p: usize) {
    let mut lpc = [0_i32; CELT_LPC_ORDER];
    let mut error = ac[0];
    if ac[0] != 0 {
        for i in 0..p {
            let mut acc = 0_i64;
            for j in 0..i {
                acc += i64::from(lpc[j]) * i64::from(ac[i - j]);
            }
            let mut rr = (acc >> 31) as i32;
            rr = rr.wrapping_add(ac[i + 1] >> 6);
            let r = frac_div32(shl32(rr, 6), error).wrapping_neg();
            lpc[i] = r >> 6;
            for j in 0..(i + 1) >> 1 {
                let tmp1 = lpc[j];
                let tmp2 = lpc[i - 1 - j];
                lpc[j] = tmp1.wrapping_add(mult32_32_q31(r, tmp2));
                lpc[i - 1 - j] = tmp2.wrapping_add(mult32_32_q31(r, tmp1));
            }
            error = error.wrapping_sub(mult32_32_q31(mult32_32_q31(r, r), error));
            if error <= ac[0] >> 10 {
                break;
            }
        }
    }
    let mut idx = 0;
    let mut iter = 0;
    while iter < 10 {
        let mut maxabs = 0_i32;
        for (i, &v) in lpc.iter().enumerate().take(p) {
            let absval = v.wrapping_abs();
            if absval > maxabs {
                maxabs = absval;
                idx = i;
            }
        }
        maxabs = pshr32(maxabs, 13);
        if maxabs > 32767 {
            maxabs = maxabs.min(163_838);
            let mut chirp_q16 = qconst32(0.999, 16)
                - shl32(maxabs - 32767, 14) / ((maxabs.wrapping_mul(idx as i32 + 1)) >> 2);
            let chirp_minus_one_q16 = chirp_q16 - 65536;
            for v in lpc.iter_mut().take(p - 1) {
                *v = mult32_32_q16(chirp_q16, *v);
                chirp_q16 += pshr32(chirp_q16.wrapping_mul(chirp_minus_one_q16), 16);
            }
            lpc[p - 1] = mult32_32_q16(chirp_q16, lpc[p - 1]);
        } else {
            break;
        }
        iter += 1;
    }
    if iter == 10 {
        lpc_out[..p].fill(0);
        lpc_out[0] = 4096;
    } else {
        for i in 0..p {
            lpc_out[i] = extract16(pshr32(lpc[i], 13)) as i16;
        }
    }
}

/// `_celt_autocorr` without a window; returns the scaling shift.
fn celt_autocorr(x: &[i16], ac: &mut [i32], lag: usize, n: usize) -> i32 {
    let fast_n = n - lag;
    let mut xx: Vec<i16> = x[..n].to_vec();
    let mut ac0 = 1_i32 + ((n as i32) << 7);
    if n & 1 != 0 {
        ac0 = ac0.wrapping_add(mult16_16(i32::from(xx[0]), i32::from(xx[0])) >> 9);
    }
    let mut i = n & 1;
    while i < n {
        ac0 = ac0.wrapping_add(mult16_16(i32::from(xx[i]), i32::from(xx[i])) >> 9);
        ac0 = ac0.wrapping_add(mult16_16(i32::from(xx[i + 1]), i32::from(xx[i + 1])) >> 9);
        i += 2;
    }
    let mut shift = (celt_ilog2(ac0) - 30 + 10) / 2;
    if shift > 0 {
        for v in &mut xx {
            *v = pshr32(i32::from(*v), shift) as i16;
        }
    } else {
        shift = 0;
    }
    celt_pitch_xcorr(&xx, &xx, ac, fast_n, lag + 1);
    for k in 0..=lag {
        let mut d = 0_i32;
        for i in k + fast_n..n {
            d = mac16_16(d, i32::from(xx[i]), i32::from(xx[i - k]));
        }
        ac[k] = ac[k].wrapping_add(d);
    }
    shift *= 2;
    if shift <= 0 {
        ac[0] = ac[0].wrapping_add(shl32(1, -shift));
    }
    if ac[0] < 268_435_456 {
        let shift2 = 29 - ec_ilog(ac[0] as u32);
        for v in ac.iter_mut().take(lag + 1) {
            *v = shl32(*v, shift2);
        }
        shift -= shift2;
    } else if ac[0] >= 536_870_912 {
        let mut shift2 = 1;
        if ac[0] >= 1_073_741_824 {
            shift2 += 1;
        }
        for v in ac.iter_mut().take(lag + 1) {
            *v >>= shift2;
        }
        shift += shift2;
    }
    shift
}

/// `pitch_downsample`: `x` holds `C` channel slices of `len` samples.
pub(super) fn pitch_downsample(x: &[&[i32]], x_lp: &mut [i16], len: usize) {
    let c = x.len();
    let mut maxabs = celt_maxabs32(&x[0][..len]);
    if c == 2 {
        maxabs = maxabs.max(celt_maxabs32(&x[1][..len]));
    }
    if maxabs < 1 {
        maxabs = 1;
    }
    let mut shift = celt_ilog2(maxabs) - 10;
    if shift < 0 {
        shift = 0;
    }
    if c == 2 {
        shift += 1;
    }
    let half = len >> 1;
    let x0 = x[0];
    for i in 1..half {
        x_lp[i] = ((x0[2 * i - 1] >> (shift + 2))
            .wrapping_add(x0[2 * i + 1] >> (shift + 2))
            .wrapping_add(x0[2 * i] >> (shift + 1))) as i16;
    }
    x_lp[0] = ((x0[1] >> (shift + 2)).wrapping_add(x0[0] >> (shift + 1))) as i16;
    if c == 2 {
        let x1 = x[1];
        for i in 1..half {
            x_lp[i] = i32::from(x_lp[i]).wrapping_add(
                (x1[2 * i - 1] >> (shift + 2))
                    .wrapping_add(x1[2 * i + 1] >> (shift + 2))
                    .wrapping_add(x1[2 * i] >> (shift + 1)),
            ) as i16;
        }
        x_lp[0] = i32::from(x_lp[0])
            .wrapping_add((x1[1] >> (shift + 2)).wrapping_add(x1[0] >> (shift + 1)))
            as i16;
    }
    let mut ac = [0_i32; 5];
    celt_autocorr(&x_lp[..half], &mut ac, 4, half);
    ac[0] = ac[0].wrapping_add(ac[0] >> 13);
    for i in 1..=4_i32 {
        let k = i as usize;
        ac[k] = ac[k].wrapping_sub(mult16_32_q15(2 * i * i, ac[k]));
    }
    let mut lpc = [0_i16; 4];
    celt_lpc(&mut lpc, &ac, 4);
    let mut tmp = Q15ONE;
    for v in &mut lpc {
        tmp = mult16_16_q15(qconst16(0.9, 15), tmp);
        *v = mult16_16_q15(i32::from(*v), tmp) as i16;
    }
    let c1 = qconst16(0.8, 15);
    let l = lpc.map(i32::from);
    let lpc2 = [
        extract16(l[0] + qconst16(0.8, SIG_SHIFT)),
        extract16(l[1] + mult16_16_q15(c1, l[0])),
        extract16(l[2] + mult16_16_q15(c1, l[1])),
        extract16(l[3] + mult16_16_q15(c1, l[2])),
        extract16(mult16_16_q15(c1, l[3])),
    ];
    celt_fir5(x_lp, &lpc2, half);
}

/// `pitch_search`.
pub(super) fn pitch_search(x_lp: &[i16], y: &[i16], len: usize, max_pitch: usize) -> usize {
    let lag = len + max_pitch;
    let mut x_lp4: Vec<i16> = (0..len >> 2).map(|j| x_lp[2 * j]).collect();
    let mut y_lp4: Vec<i16> = (0..lag >> 2).map(|j| y[2 * j]).collect();
    let mut xcorr = vec![0_i32; max_pitch >> 1];
    let xmax = celt_maxabs16(&x_lp4);
    let ymax = celt_maxabs16(&y_lp4);
    let mut shift = celt_ilog2(1.max(xmax.max(ymax))) - 11;
    if shift > 0 {
        for v in &mut x_lp4 {
            *v >>= shift;
        }
        for v in &mut y_lp4 {
            *v >>= shift;
        }
        shift *= 2;
    } else {
        shift = 0;
    }
    let maxcorr = celt_pitch_xcorr(&x_lp4, &y_lp4, &mut xcorr, len >> 2, max_pitch >> 2);
    let mut best_pitch = [0_usize; 2];
    find_best_pitch(
        &xcorr,
        &y_lp4,
        len >> 2,
        max_pitch >> 2,
        &mut best_pitch,
        0,
        maxcorr,
    );
    let mut maxcorr = 1_i32;
    for i in 0..max_pitch >> 1 {
        xcorr[i] = 0;
        if (i as i32 - 2 * best_pitch[0] as i32).abs() > 2
            && (i as i32 - 2 * best_pitch[1] as i32).abs() > 2
        {
            continue;
        }
        let mut sum = 0_i32;
        for j in 0..len >> 1 {
            sum = sum.wrapping_add(mult16_16(i32::from(x_lp[j]), i32::from(y[i + j])) >> shift);
        }
        xcorr[i] = (-1).max(sum);
        maxcorr = maxcorr.max(sum);
    }
    find_best_pitch(
        &xcorr,
        y,
        len >> 1,
        max_pitch >> 1,
        &mut best_pitch,
        shift + 1,
        maxcorr,
    );
    let offset: i32 = if best_pitch[0] > 0 && best_pitch[0] < (max_pitch >> 1) - 1 {
        let a = xcorr[best_pitch[0] - 1];
        let b = xcorr[best_pitch[0]];
        let c = xcorr[best_pitch[0] + 1];
        if c.wrapping_sub(a) > mult16_32_q15(qconst16(0.7, 15), b.wrapping_sub(a)) {
            1
        } else if a.wrapping_sub(c) > mult16_32_q15(qconst16(0.7, 15), b.wrapping_sub(c)) {
            -1
        } else {
            0
        }
    } else {
        0
    };
    (2 * best_pitch[0] as i32 - offset) as usize
}

fn compute_pitch_gain(xy: i32, xx: i32, yy: i32) -> i32 {
    if xy == 0 || xx == 0 || yy == 0 {
        return 0;
    }
    let sx = celt_ilog2(xx) - 14;
    let sy = celt_ilog2(yy) - 14;
    let mut shift = sx + sy;
    let mut x2y2 = mult16_16(vshr32(xx, sx), vshr32(yy, sy)) >> 14;
    if shift & 1 != 0 {
        if x2y2 < 32768 {
            x2y2 <<= 1;
            shift -= 1;
        } else {
            x2y2 >>= 1;
            shift += 1;
        }
    }
    let den = celt_rsqrt_norm(x2y2);
    let mut g = mult16_32_q15(den, xy);
    g = vshr32(g, (shift >> 1) - 1);
    extract16((-Q15ONE).max(g.min(Q15ONE)))
}

const SECOND_CHECK: [i32; 16] = [0, 0, 3, 2, 3, 2, 5, 2, 3, 2, 3, 2, 5, 2, 3, 2];

/// `remove_doubling`. `x` is the full downsampled buffer (the C pointer
/// before `x += maxperiod`).
pub(super) fn remove_doubling(
    x: &[i16],
    maxperiod: i32,
    minperiod: i32,
    n: i32,
    t0_: &mut i32,
    prev_period: i32,
    prev_gain: i32,
) -> i32 {
    let minperiod0 = minperiod;
    let maxperiod = maxperiod / 2;
    let minperiod = minperiod / 2;
    *t0_ /= 2;
    let prev_period = prev_period / 2;
    let n = n / 2;
    let base = maxperiod as usize;
    let at = |k: i32| -> &[i16] { &x[(base as i32 + k) as usize..] };
    if *t0_ >= maxperiod {
        *t0_ = maxperiod - 1;
    }
    let t0 = *t0_;
    let mut t = t0;
    let nn = n as usize;
    let mut yy_lookup = vec![0_i32; maxperiod as usize + 1];
    let (xx, mut xy) = dual_inner_prod(at(0), at(0), at(-t0), nn);
    yy_lookup[0] = xx;
    let mut yy = xx;
    for i in 1..=maxperiod {
        let a = i32::from(x[(base as i32 - i) as usize]);
        let b = i32::from(x[(base as i32 + n - i) as usize]);
        yy = yy
            .wrapping_add(mult16_16(a, a))
            .wrapping_sub(mult16_16(b, b));
        yy_lookup[i as usize] = 0.max(yy);
    }
    yy = yy_lookup[t0 as usize];
    let mut best_xy = xy;
    let mut best_yy = yy;
    let g0 = compute_pitch_gain(xy, xx, yy);
    let mut g = g0;
    for k in 2..=15_i32 {
        let t1 = (2 * t0 + k) / (2 * k);
        if t1 < minperiod {
            break;
        }
        let t1b = if k == 2 {
            if t1 + t0 > maxperiod { t0 } else { t0 + t1 }
        } else {
            (2 * SECOND_CHECK[k as usize] * t0 + k) / (2 * k)
        };
        let (a, b) = dual_inner_prod(at(0), at(-t1), at(-t1b), nn);
        xy = a.wrapping_add(b) >> 1;
        yy = yy_lookup[t1 as usize].wrapping_add(yy_lookup[t1b as usize]) >> 1;
        let g1 = compute_pitch_gain(xy, xx, yy);
        let cont = if (t1 - prev_period).abs() <= 1 {
            prev_gain
        } else if (t1 - prev_period).abs() <= 2 && 5 * k * k < t0 {
            prev_gain >> 1
        } else {
            0
        };
        let mut thresh = qconst16(0.3, 15).max(mult16_16_q15(qconst16(0.7, 15), g0) - cont);
        if t1 < 3 * minperiod {
            thresh = qconst16(0.4, 15).max(mult16_16_q15(qconst16(0.85, 15), g0) - cont);
        } else if t1 < 2 * minperiod {
            thresh = qconst16(0.5, 15).max(mult16_16_q15(qconst16(0.9, 15), g0) - cont);
        }
        if g1 > thresh {
            best_xy = xy;
            best_yy = yy;
            t = t1;
            g = g1;
        }
    }
    best_xy = 0.max(best_xy);
    let mut pg = if best_yy <= best_xy {
        Q15ONE
    } else {
        extract16(frac_div32(best_xy, best_yy.wrapping_add(1)) >> 16)
    };
    let mut xcorr = [0_i32; 3];
    for (k, v) in xcorr.iter_mut().enumerate() {
        *v = celt_inner_prod(at(0), at(-(t + k as i32 - 1)), nn);
    }
    let offset = if xcorr[2].wrapping_sub(xcorr[0])
        > mult16_32_q15(qconst16(0.7, 15), xcorr[1].wrapping_sub(xcorr[0]))
    {
        1
    } else if xcorr[0].wrapping_sub(xcorr[2])
        > mult16_32_q15(qconst16(0.7, 15), xcorr[1].wrapping_sub(xcorr[2]))
    {
        -1
    } else {
        0
    };
    if pg > g {
        pg = g;
    }
    *t0_ = 2 * t + offset;
    if *t0_ < minperiod0 {
        *t0_ = minperiod0;
    }
    pg
}
