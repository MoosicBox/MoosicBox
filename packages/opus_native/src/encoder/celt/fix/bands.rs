//! Fixed-point band processing, encoder side (`celt/bands.c`).

use super::macros::{
    BITRES, EPSILON, NORM_SCALING, Q15ONE, Q31ONE, celt_ilog2, celt_inner_prod, celt_maxabs32,
    celt_sudiv, celt_zlog2, ec_ilog, extract16, frac_mul16, mac16_16, mult16_16, mult16_16_q15,
    mult16_32_q15, mult32_32_q31, pshr32, qconst16, shl32, vshr32,
};
use super::mathops::{celt_rcp, celt_rsqrt_norm, celt_sqrt};
use super::rate::{bits2pulses, get_pulses, pulses2bits};
use super::tables::{CACHE_BITS50, CACHE_INDEX50, EBANDS, LOGN400, NB_EBANDS, SPREAD_AGGRESSIVE};
use super::vq::{alg_quant, renormalise_vector, stereo_itheta};
use crate::range::RangeEncoder;

const SPREAD_LIGHT: i32 = 1;
const SPREAD_NORMAL: i32 = 2;
const QTHETA_OFFSET: i32 = 4;
const QTHETA_OFFSET_TWOPHASE: i32 = 16;
const MIN_STEREO_ENERGY: i32 = 2;

fn eb(i: usize) -> usize {
    EBANDS[i] as usize
}

/// `hysteresis_decision`.
pub(super) fn hysteresis_decision(
    val: i32,
    thresholds: &[i32],
    hysteresis: &[i32],
    prev: usize,
) -> usize {
    let n = thresholds.len();
    let mut i = 0;
    while i < n {
        if val < thresholds[i] {
            break;
        }
        i += 1;
    }
    if i > prev && val < thresholds[prev] + hysteresis[prev] {
        i = prev;
    }
    if i < prev && val > thresholds[prev - 1] - hysteresis[prev - 1] {
        i = prev;
    }
    i
}

/// `celt_lcg_rand`.
pub(super) const fn celt_lcg_rand(seed: u32) -> u32 {
    seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)
}

/// `bitexact_cos`.
fn bitexact_cos(x: i32) -> i32 {
    let tmp = (4096 + x * x) >> 13;
    let mut x2 = tmp;
    x2 = (32767 - x2) + frac_mul16(x2, -7651 + frac_mul16(x2, 8277 + frac_mul16(-626, x2)));
    1 + extract16(x2)
}

/// `bitexact_log2tan`.
fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    let lc = ec_ilog(icos as u32);
    let ls = ec_ilog(isin as u32);
    let icos = icos << (15 - lc);
    let isin = isin << (15 - ls);
    (ls - lc) * (1 << 11) + frac_mul16(isin, frac_mul16(isin, -2597) + 7932)
        - frac_mul16(icos, frac_mul16(icos, -2597) + 7932)
}

/// `compute_band_energies` (fixed point).
pub(super) fn compute_band_energies(
    x: &[i32],
    band_e: &mut [i32],
    end: usize,
    c: usize,
    lm: usize,
) {
    let n = 120 << lm;
    for ch in 0..c {
        for i in 0..end {
            let lo = ch * n + (eb(i) << lm);
            let hi = ch * n + (eb(i + 1) << lm);
            let maxval = celt_maxabs32(&x[lo..hi]);
            band_e[i + ch * NB_EBANDS] = if maxval > 0 {
                let mut shift = celt_ilog2(maxval) - 14;
                let shift2 = ((i32::from(LOGN400[i]) >> BITRES) + lm as i32 + 1) >> 1;
                let mut sum = 0_i32;
                for &v in &x[lo..hi] {
                    let s = extract16(if shift > 0 {
                        v >> shift
                    } else {
                        shl32(v, -shift)
                    });
                    sum = sum.wrapping_add(mult16_16(s, s) >> (2 * shift2));
                }
                shift += shift2;
                while sum < 1 << 28 {
                    sum <<= 2;
                    shift -= 1;
                }
                EPSILON + vshr32(celt_sqrt(sum), -shift)
            } else {
                EPSILON
            };
        }
    }
}

/// `normalise_bands` (fixed point).
pub(super) fn normalise_bands(
    freq: &[i32],
    x: &mut [i16],
    band_e: &[i32],
    end: usize,
    c: usize,
    m: usize,
) {
    let n = m * 120;
    for ch in 0..c {
        for i in 0..end {
            let e_band = band_e[i + ch * NB_EBANDS];
            let shift = celt_zlog2(e_band) - 14;
            let e = vshr32(e_band, shift - 2);
            let g = extract16(celt_rcp(e));
            for j in m * eb(i)..m * eb(i + 1) {
                let v = mult16_32_q15(g, freq[j + ch * n]);
                x[j + ch * n] = if shift > 0 {
                    pshr32(v, shift)
                } else {
                    shl32(v, -shift)
                } as i16;
            }
        }
    }
}

/// `spreading_decision`.
#[allow(clippy::too_many_arguments)]
pub(super) fn spreading_decision(
    x: &[i16],
    average: &mut i32,
    last_decision: i32,
    hf_average: &mut i32,
    tapset_decision: &mut i32,
    update_hf: bool,
    end: usize,
    c: usize,
    m: usize,
    spread_weight: &[i32],
) -> i32 {
    let n0 = m * 120;
    let mut sum = 0_i32;
    let mut nb_bands = 0_i32;
    let mut hf_sum = 0_i32;
    if m * (eb(end) - eb(end - 1)) <= 8 {
        return 0;
    }
    for ch in 0..c {
        for i in 0..end {
            let n = m * (eb(i + 1) - eb(i));
            if n <= 8 {
                continue;
            }
            let xs = &x[m * eb(i) + ch * n0..];
            let mut tcount = [0_i32; 3];
            for &xj in xs.iter().take(n) {
                let xj = i32::from(xj);
                let x2n = mult16_16(mult16_16_q15(xj, xj), n as i32);
                if x2n < qconst16(0.25, 13) {
                    tcount[0] += 1;
                }
                if x2n < qconst16(0.0625, 13) {
                    tcount[1] += 1;
                }
                if x2n < qconst16(0.015_625, 13) {
                    tcount[2] += 1;
                }
            }
            if i > NB_EBANDS - 4 {
                hf_sum += 32 * (tcount[1] + tcount[0]) / n as i32;
            }
            let tmp = i32::from(2 * tcount[2] >= n as i32)
                + i32::from(2 * tcount[1] >= n as i32)
                + i32::from(2 * tcount[0] >= n as i32);
            sum += tmp * spread_weight[i];
            nb_bands += spread_weight[i];
        }
    }
    if update_hf {
        if hf_sum != 0 {
            hf_sum /= c as i32 * (4 - NB_EBANDS as i32 + end as i32);
        }
        *hf_average = (*hf_average + hf_sum) >> 1;
        hf_sum = *hf_average;
        if *tapset_decision == 2 {
            hf_sum += 4;
        } else if *tapset_decision == 0 {
            hf_sum -= 4;
        }
        *tapset_decision = if hf_sum > 22 {
            2
        } else if hf_sum > 18 {
            1
        } else {
            0
        };
    }
    sum = ((sum as u32) << 8) as i32 / nb_bands;
    sum = (sum + *average) >> 1;
    *average = sum;
    sum = (3 * sum + (((3 - last_decision) << 7) + 64) + 2) >> 2;
    if sum < 80 {
        SPREAD_AGGRESSIVE
    } else if sum < 256 {
        SPREAD_NORMAL
    } else if sum < 384 {
        SPREAD_LIGHT
    } else {
        0
    }
}

const ORDERY_TABLE: [usize; 30] = [
    1, 0, 3, 0, 2, 1, 7, 0, 4, 3, 6, 1, 5, 2, 15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5,
];

fn deinterleave_hadamard(x: &mut [i16], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = vec![0_i16; n];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[ordery[i] * n0 + j] = x[j * stride + i];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[i * n0 + j] = x[j * stride + i];
            }
        }
    }
    x[..n].copy_from_slice(&tmp);
}

fn interleave_hadamard(x: &mut [i16], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = vec![0_i16; n];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[ordery[i] * n0 + j];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[i * n0 + j];
            }
        }
    }
    x[..n].copy_from_slice(&tmp);
}

/// `haar1`.
pub(super) fn haar1(x: &mut [i16], n0: usize, stride: usize) {
    let n0 = n0 >> 1;
    let c = qconst16(0.707_106_78, 15);
    for i in 0..stride {
        for j in 0..n0 {
            let tmp1 = mult16_16(c, i32::from(x[stride * 2 * j + i]));
            let tmp2 = mult16_16(c, i32::from(x[stride * (2 * j + 1) + i]));
            x[stride * 2 * j + i] = extract16(pshr32(tmp1 + tmp2, 15)) as i16;
            x[stride * (2 * j + 1) + i] = extract16(pshr32(tmp1 - tmp2, 15)) as i16;
        }
    }
}

fn compute_qn(n: i32, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    const EXP2_TABLE8: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let mut n2 = 2 * n - 1;
    if stereo && n == 2 {
        n2 -= 1;
    }
    let mut qb = celt_sudiv(b + n2 * offset, n2);
    qb = qb.min(b - pulse_cap - (4 << BITRES));
    qb = qb.min(8 << BITRES);
    if qb < (1 << BITRES >> 1) {
        1
    } else {
        let qn = EXP2_TABLE8[(qb & 0x7) as usize] >> (14 - (qb >> BITRES));
        (qn + 1) >> 1 << 1
    }
}

#[derive(Clone)]
struct BandCtx<'a> {
    resynth: bool,
    i: usize,
    intensity: usize,
    spread: i32,
    tf_change: i32,
    remaining_bits: i32,
    band_e: &'a [i32],
    seed: u32,
    theta_round: i32,
    disable_inv: bool,
    avoid_split_noise: bool,
}

struct SplitCtx {
    inv: bool,
    imid: i32,
    iside: i32,
    delta: i32,
    itheta: i32,
    qalloc: i32,
}

fn tell_frac(ec: &RangeEncoder) -> i32 {
    ec.tell_frac() as i32
}

fn intensity_stereo(x: &mut [i16], y: &[i16], band_e: &[i32], i: usize, n: usize) {
    let shift = celt_zlog2(band_e[i].max(band_e[i + NB_EBANDS])) - 13;
    let left = extract16(vshr32(band_e[i], shift));
    let right = extract16(vshr32(band_e[i + NB_EBANDS], shift));
    let norm =
        extract16(EPSILON + celt_sqrt(EPSILON + mult16_16(left, left) + mult16_16(right, right)));
    let a1 = extract16(shl32(left, 14) / norm);
    let a2 = extract16(shl32(right, 14) / norm);
    for j in 0..n {
        let l = i32::from(x[j]);
        let r = i32::from(y[j]);
        x[j] = extract16(mac16_16(mult16_16(a1, l), a2, r) >> 14) as i16;
    }
}

fn stereo_split(x: &mut [i16], y: &mut [i16], n: usize) {
    let c = qconst16(0.707_106_78, 15);
    for j in 0..n {
        let l = mult16_16(c, i32::from(x[j]));
        let r = mult16_16(c, i32::from(y[j]));
        x[j] = extract16((l + r) >> 15) as i16;
        y[j] = extract16((r - l) >> 15) as i16;
    }
}

fn stereo_merge(x: &mut [i16], y: &mut [i16], mid: i32, n: usize) {
    let (mut xp, side) = super::macros::dual_inner_prod(y, x, y, n);
    xp = mult32_32_q31(mid, xp);
    let mm = mult32_32_q31(mid, mid) >> 3;
    let el = mm.wrapping_add(side).wrapping_sub(2 * xp);
    let er = mm.wrapping_add(side).wrapping_add(2 * xp);
    if er < super::macros::qconst32(6e-4, 28) || el < super::macros::qconst32(6e-4, 28) {
        y[..n].copy_from_slice(&x[..n]);
        return;
    }
    let mut kl = celt_ilog2(el) >> 1;
    let mut kr = celt_ilog2(er) >> 1;
    let t = vshr32(el, (kl - 7) << 1);
    let lgain = celt_rsqrt_norm(t);
    let t = vshr32(er, (kr - 7) << 1);
    let rgain = celt_rsqrt_norm(t);
    if kl < 7 {
        kl = 7;
    }
    if kr < 7 {
        kr = 7;
    }
    for j in 0..n {
        let l = extract16(mult32_32_q31(mid, i32::from(x[j])));
        let r = i32::from(y[j]);
        x[j] = extract16(pshr32(mult16_16(lgain, extract16(l - r)), kl + 1)) as i16;
        y[j] = extract16(pshr32(mult16_16(rgain, extract16(l + r)), kr + 1)) as i16;
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_theta(
    ctx: &mut BandCtx,
    ec: &mut RangeEncoder,
    x: &mut [i16],
    y: &mut [i16],
    n: usize,
    b: &mut i32,
    big_b: usize,
    b0: usize,
    lm: i32,
    stereo: bool,
    fill: &mut u32,
) -> SplitCtx {
    let i = ctx.i;
    let ni = n as i32;
    let pulse_cap = i32::from(LOGN400[i]) + lm * (1 << BITRES);
    let offset = (pulse_cap >> 1)
        - if stereo && n == 2 {
            QTHETA_OFFSET_TWOPHASE
        } else {
            QTHETA_OFFSET
        };
    let mut qn = compute_qn(ni, *b, offset, pulse_cap, stereo);
    if stereo && i >= ctx.intensity {
        qn = 1;
    }
    let mut itheta = stereo_itheta(x, y, stereo, n);
    let tell = tell_frac(ec);
    let mut inv = false;
    if qn != 1 {
        if !stereo || ctx.theta_round == 0 {
            itheta = (itheta * qn + 8192) >> 14;
            if !stereo && ctx.avoid_split_noise && itheta > 0 && itheta < qn {
                let unquantized = itheta * 16384 / qn;
                let imid = bitexact_cos(unquantized);
                let iside = bitexact_cos(16384 - unquantized);
                let delta = frac_mul16((ni - 1) << 7, bitexact_log2tan(iside, imid));
                if delta > *b {
                    itheta = qn;
                } else if delta < -*b {
                    itheta = 0;
                }
            }
        } else {
            let bias = if itheta > 8192 {
                32767 / qn
            } else {
                -32767 / qn
            };
            let down = (qn - 1).min(0.max((itheta * qn + bias) >> 14));
            itheta = if ctx.theta_round < 0 { down } else { down + 1 };
        }
        if stereo && n > 2 {
            let p0 = 3;
            let xv = itheta;
            let x0 = qn / 2;
            let ft = p0 * (x0 + 1) + x0;
            let (fl, fh) = if xv <= x0 {
                (p0 * xv, p0 * (xv + 1))
            } else {
                ((xv - 1 - x0) + (x0 + 1) * p0, (xv - x0) + (x0 + 1) * p0)
            };
            let _ = ec.ec_encode(fl as u32, fh as u32, ft as u32);
        } else if b0 > 1 || stereo {
            let _ = ec.ec_enc_uint(itheta as u32, (qn + 1) as u32);
        } else {
            let ft = ((qn >> 1) + 1) * ((qn >> 1) + 1);
            let fs = if itheta <= (qn >> 1) {
                itheta + 1
            } else {
                qn + 1 - itheta
            };
            let fl = if itheta <= (qn >> 1) {
                itheta * (itheta + 1) >> 1
            } else {
                ft - ((qn + 1 - itheta) * (qn + 2 - itheta) >> 1)
            };
            let _ = ec.ec_encode(fl as u32, (fl + fs) as u32, ft as u32);
        }
        itheta = itheta * 16384 / qn;
        if stereo {
            if itheta == 0 {
                intensity_stereo(x, y, ctx.band_e, i, n);
            } else {
                stereo_split(x, y, n);
            }
        }
    } else if stereo {
        inv = itheta > 8192 && !ctx.disable_inv;
        if inv {
            for v in y.iter_mut().take(n) {
                *v = v.wrapping_neg();
            }
        }
        intensity_stereo(x, y, ctx.band_e, i, n);
        if *b > 2 << BITRES && ctx.remaining_bits > 2 << BITRES {
            let _ = ec.ec_enc_bit_logp(inv, 2);
        } else {
            inv = false;
        }
        if ctx.disable_inv {
            inv = false;
        }
        itheta = 0;
    }
    let qalloc = tell_frac(ec) - tell;
    *b -= qalloc;
    let (imid, iside, delta);
    if itheta == 0 {
        imid = 32767;
        iside = 0;
        *fill &= (1 << big_b) - 1;
        delta = -16384;
    } else if itheta == 16384 {
        imid = 0;
        iside = 32767;
        *fill &= ((1 << big_b) - 1) << big_b;
        delta = 16384;
    } else {
        imid = bitexact_cos(itheta);
        iside = bitexact_cos(16384 - itheta);
        delta = frac_mul16((ni - 1) << 7, bitexact_log2tan(iside, imid));
    }
    SplitCtx {
        inv,
        imid,
        iside,
        delta,
        itheta,
        qalloc,
    }
}

fn quant_band_n1(
    ctx: &mut BandCtx,
    ec: &mut RangeEncoder,
    x: &mut [i16],
    mut y: Option<&mut [i16]>,
    lowband_out: Option<&mut [i16]>,
) -> u32 {
    let stereo = y.is_some();
    for c in 0..1 + usize::from(stereo) {
        let v: &mut [i16] = if c == 0 {
            &mut *x
        } else {
            y.as_deref_mut().unwrap()
        };
        let mut sign = false;
        if ctx.remaining_bits >= 1 << BITRES {
            sign = v[0] < 0;
            let _ = ec.ec_enc_bits(u32::from(sign), 1);
            ctx.remaining_bits -= 1 << BITRES;
        }
        if ctx.resynth {
            v[0] = if sign { -NORM_SCALING } else { NORM_SCALING } as i16;
        }
    }
    if let Some(out) = lowband_out {
        out[0] = x[0] >> 4;
    }
    1
}

#[allow(clippy::too_many_arguments)]
fn quant_partition(
    ctx: &mut BandCtx,
    ec: &mut RangeEncoder,
    x: &mut [i16],
    mut n: usize,
    mut b: i32,
    mut big_b: usize,
    lowband: Option<&[i16]>,
    mut lm: i32,
    gain: i32,
    mut fill: u32,
) -> u32 {
    let i = ctx.i;
    let b0 = big_b;
    let cache_start = CACHE_INDEX50[((lm + 1) as usize) * NB_EBANDS + i] as usize;
    let cache = &CACHE_BITS50[cache_start..];
    let mut cm = 0_u32;
    if lm != -1 && b > i32::from(cache[cache[0] as usize]) + 12 && n > 2 {
        n >>= 1;
        let (xs, ys) = x.split_at_mut(n);
        lm -= 1;
        if big_b == 1 {
            fill = (fill & 1) | (fill << 1);
        }
        big_b = (big_b + 1) >> 1;
        let sctx = compute_theta(ctx, ec, xs, ys, n, &mut b, big_b, b0, lm, false, &mut fill);
        let mut delta = sctx.delta;
        let itheta = sctx.itheta;
        let mid = shl32(sctx.imid, 16);
        let side = shl32(sctx.iside, 16);
        if b0 > 1 && (itheta & 0x3fff) != 0 {
            if itheta > 8192 {
                delta -= delta >> (4 - lm);
            } else {
                delta = 0.min(delta + ((n as i32) << BITRES >> (5 - lm)));
            }
        }
        let mut mbits = 0.max(b.min((b - delta) / 2));
        let mut sbits = b - mbits;
        ctx.remaining_bits -= sctx.qalloc;
        let next_lowband2 = lowband.map(|l| &l[n..]);
        let mut rebalance = ctx.remaining_bits;
        if mbits >= sbits {
            cm = quant_partition(
                ctx,
                ec,
                xs,
                n,
                mbits,
                big_b,
                lowband,
                lm,
                mult32_32_q31(gain, mid),
                fill,
            );
            rebalance = mbits - (rebalance - ctx.remaining_bits);
            if rebalance > 3 << BITRES && itheta != 0 {
                sbits += rebalance - (3 << BITRES);
            }
            cm |= quant_partition(
                ctx,
                ec,
                ys,
                n,
                sbits,
                big_b,
                next_lowband2,
                lm,
                mult32_32_q31(gain, side),
                fill >> big_b,
            ) << (b0 >> 1);
        } else {
            cm = quant_partition(
                ctx,
                ec,
                ys,
                n,
                sbits,
                big_b,
                next_lowband2,
                lm,
                mult32_32_q31(gain, side),
                fill >> big_b,
            ) << (b0 >> 1);
            rebalance = sbits - (rebalance - ctx.remaining_bits);
            if rebalance > 3 << BITRES && itheta != 16384 {
                mbits += rebalance - (3 << BITRES);
            }
            cm |= quant_partition(
                ctx,
                ec,
                xs,
                n,
                mbits,
                big_b,
                lowband,
                lm,
                mult32_32_q31(gain, mid),
                fill,
            );
        }
    } else {
        let mut q = bits2pulses(i, lm, b);
        let mut curr_bits = pulses2bits(i, lm, q);
        ctx.remaining_bits -= curr_bits;
        while ctx.remaining_bits < 0 && q > 0 {
            ctx.remaining_bits += curr_bits;
            q -= 1;
            curr_bits = pulses2bits(i, lm, q);
            ctx.remaining_bits -= curr_bits;
        }
        if q != 0 {
            let k = get_pulses(q);
            cm = alg_quant(x, n, k, ctx.spread, big_b, ec, gain, ctx.resynth);
        } else if ctx.resynth {
            let cm_mask = ((1_u64 << big_b) - 1) as u32;
            fill &= cm_mask;
            if fill == 0 {
                x[..n].fill(0);
            } else {
                if let Some(lowband) = lowband {
                    for j in 0..n {
                        ctx.seed = celt_lcg_rand(ctx.seed);
                        let tmp = qconst16(1.0 / 256.0, 10);
                        let tmp = if ctx.seed & 0x8000 != 0 { tmp } else { -tmp };
                        x[j] = (i32::from(lowband[j]) + tmp) as i16;
                    }
                    cm = fill;
                } else {
                    for v in x.iter_mut().take(n) {
                        ctx.seed = celt_lcg_rand(ctx.seed);
                        *v = ((ctx.seed as i32) >> 20) as i16;
                    }
                    cm = cm_mask;
                }
                renormalise_vector(x, n, gain);
            }
        }
    }
    cm
}

#[allow(clippy::too_many_arguments)]
fn quant_band(
    ctx: &mut BandCtx,
    ec: &mut RangeEncoder,
    x: &mut [i16],
    n: usize,
    b: i32,
    mut big_b: usize,
    lowband: Option<Vec<i16>>,
    lm: i32,
    lowband_out: Option<&mut [i16]>,
    gain: i32,
    mut fill: u32,
) -> u32 {
    const BIT_INTERLEAVE_TABLE: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
    const BIT_DEINTERLEAVE_TABLE: [u32; 16] = [
        0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC,
        0xFF,
    ];
    let n0 = n;
    let mut n_b = n;
    let mut b0 = big_b;
    let mut time_divide = 0;
    let mut recombine = 0;
    let long_blocks = b0 == 1;
    let mut tf_change = ctx.tf_change;
    n_b /= big_b;
    if n == 1 {
        return quant_band_n1(ctx, ec, x, None, lowband_out);
    }
    if tf_change > 0 {
        recombine = tf_change;
    }
    let mut lowband = lowband;
    for k in 0..recombine {
        haar1(x, n >> k, 1 << k);
        if let Some(l) = lowband.as_mut() {
            haar1(l, n >> k, 1 << k);
        }
        fill = BIT_INTERLEAVE_TABLE[(fill & 0xF) as usize]
            | BIT_INTERLEAVE_TABLE[(fill >> 4) as usize] << 2;
    }
    big_b >>= recombine;
    n_b <<= recombine;
    while (n_b & 1) == 0 && tf_change < 0 {
        haar1(x, n_b, big_b);
        if let Some(l) = lowband.as_mut() {
            haar1(l, n_b, big_b);
        }
        fill |= fill << big_b;
        big_b <<= 1;
        n_b >>= 1;
        time_divide += 1;
        tf_change += 1;
    }
    b0 = big_b;
    let n_b0 = n_b;
    if b0 > 1 {
        deinterleave_hadamard(x, n_b >> recombine, b0 << recombine, long_blocks);
        if let Some(l) = lowband.as_mut() {
            deinterleave_hadamard(l, n_b >> recombine, b0 << recombine, long_blocks);
        }
    }
    let mut cm = quant_partition(ctx, ec, x, n, b, big_b, lowband.as_deref(), lm, gain, fill);
    if ctx.resynth {
        if b0 > 1 {
            interleave_hadamard(x, n_b >> recombine, b0 << recombine, long_blocks);
        }
        n_b = n_b0;
        big_b = b0;
        for _ in 0..time_divide {
            big_b >>= 1;
            n_b <<= 1;
            cm |= cm >> big_b;
            haar1(x, n_b, big_b);
        }
        for k in 0..recombine {
            cm = BIT_DEINTERLEAVE_TABLE[cm as usize];
            haar1(x, n0 >> k, 1 << k);
        }
        big_b <<= recombine;
        if let Some(out) = lowband_out {
            let nn = extract16(celt_sqrt(shl32(n0 as i32, 22)));
            for j in 0..n0 {
                out[j] = mult16_16_q15(nn, i32::from(x[j])) as i16;
            }
        }
        cm &= (1 << big_b) - 1;
    }
    cm
}

#[allow(clippy::too_many_arguments)]
fn quant_band_stereo(
    ctx: &mut BandCtx,
    ec: &mut RangeEncoder,
    x: &mut [i16],
    y: &mut [i16],
    n: usize,
    mut b: i32,
    big_b: usize,
    lowband: Option<Vec<i16>>,
    lm: i32,
    lowband_out: Option<&mut [i16]>,
    mut fill: u32,
) -> u32 {
    if n == 1 {
        return quant_band_n1(ctx, ec, x, Some(y), lowband_out);
    }
    let orig_fill = fill;
    let i = ctx.i;
    if ctx.band_e[i] < MIN_STEREO_ENERGY || ctx.band_e[NB_EBANDS + i] < MIN_STEREO_ENERGY {
        if ctx.band_e[i] > ctx.band_e[NB_EBANDS + i] {
            y[..n].copy_from_slice(&x[..n]);
        } else {
            x[..n].copy_from_slice(&y[..n]);
        }
    }
    let sctx = compute_theta(ctx, ec, x, y, n, &mut b, big_b, big_b, lm, true, &mut fill);
    let inv = sctx.inv;
    let delta = sctx.delta;
    let itheta = sctx.itheta;
    let qalloc = sctx.qalloc;
    let mid = shl32(sctx.imid, 16);
    let side = shl32(sctx.iside, 16);
    let mut cm;
    if n == 2 {
        let mut mbits = b;
        let mut sbits = 0;
        if itheta != 0 && itheta != 16384 {
            sbits = 1 << BITRES;
        }
        mbits -= sbits;
        let c = itheta > 8192;
        ctx.remaining_bits -= qalloc + sbits;
        let (x2, y2): (&mut [i16], &mut [i16]) = if c { (y, x) } else { (x, y) };
        let mut sign = 0;
        if sbits != 0 {
            sign = i32::from(
                i32::from(x2[0]) * i32::from(y2[1]) - i32::from(x2[1]) * i32::from(y2[0]) < 0,
            );
            let _ = ec.ec_enc_bits(sign as u32, 1);
        }
        let sign = 1 - 2 * sign;
        cm = quant_band(
            ctx,
            ec,
            x2,
            n,
            mbits,
            big_b,
            lowband,
            lm,
            lowband_out,
            Q31ONE,
            orig_fill,
        );
        y2[0] = (-sign * i32::from(x2[1])) as i16;
        y2[1] = (sign * i32::from(x2[0])) as i16;
        let (xx, yy): (&mut [i16], &mut [i16]) = if c { (y2, x2) } else { (x2, y2) };
        if ctx.resynth {
            xx[0] = mult32_32_q31(mid, i32::from(xx[0])) as i16;
            xx[1] = mult32_32_q31(mid, i32::from(xx[1])) as i16;
            yy[0] = mult32_32_q31(side, i32::from(yy[0])) as i16;
            yy[1] = mult32_32_q31(side, i32::from(yy[1])) as i16;
            let tmp = i32::from(xx[0]);
            xx[0] = (tmp - i32::from(yy[0])) as i16;
            yy[0] = super::macros::add16(tmp, i32::from(yy[0])) as i16;
            let tmp = i32::from(xx[1]);
            xx[1] = (tmp - i32::from(yy[1])) as i16;
            yy[1] = super::macros::add16(tmp, i32::from(yy[1])) as i16;
        }
        if ctx.resynth && inv {
            for v in yy.iter_mut().take(n) {
                *v = v.wrapping_neg();
            }
        }
        return cm;
    }
    let mut mbits = 0.max(b.min((b - delta) / 2));
    let mut sbits = b - mbits;
    ctx.remaining_bits -= qalloc;
    let mut rebalance = ctx.remaining_bits;
    if mbits >= sbits {
        cm = quant_band(
            ctx,
            ec,
            x,
            n,
            mbits,
            big_b,
            lowband,
            lm,
            lowband_out,
            Q31ONE,
            fill,
        );
        rebalance = mbits - (rebalance - ctx.remaining_bits);
        if rebalance > 3 << BITRES && itheta != 0 {
            sbits += rebalance - (3 << BITRES);
        }
        cm |= quant_band(
            ctx,
            ec,
            y,
            n,
            sbits,
            big_b,
            None,
            lm,
            None,
            side,
            fill >> big_b,
        );
    } else {
        cm = quant_band(
            ctx,
            ec,
            y,
            n,
            sbits,
            big_b,
            None,
            lm,
            None,
            side,
            fill >> big_b,
        );
        rebalance = sbits - (rebalance - ctx.remaining_bits);
        if rebalance > 3 << BITRES && itheta != 16384 {
            mbits += rebalance - (3 << BITRES);
        }
        cm |= quant_band(
            ctx,
            ec,
            x,
            n,
            mbits,
            big_b,
            lowband,
            lm,
            lowband_out,
            Q31ONE,
            fill,
        );
    }
    if ctx.resynth {
        stereo_merge(x, y, mid, n);
        if inv {
            for v in y.iter_mut().take(n) {
                *v = v.wrapping_neg();
            }
        }
    }
    cm
}

fn special_hybrid_folding(
    norm: &mut [i16],
    norm2_off: usize,
    start: usize,
    m: usize,
    dual_stereo: bool,
) {
    let n1 = m * (eb(start + 1) - eb(start));
    let n2 = m * (eb(start + 2) - eb(start + 1));
    if n2 > n1 {
        norm.copy_within(2 * n1 - n2..n1, n1);
        if dual_stereo {
            norm.copy_within(norm2_off + 2 * n1 - n2..norm2_off + n1, norm2_off + n1);
        }
    }
}

/// Inputs of `quant_all_bands` (encode).
pub(super) struct QuantAllBands<'a> {
    pub start: usize,
    pub end: usize,
    pub band_e: &'a [i32],
    pub pulses: &'a [i32],
    pub short_blocks: bool,
    pub spread: i32,
    pub dual_stereo: bool,
    pub intensity: usize,
    pub tf_res: &'a [i32],
    pub total_bits: i32,
    pub balance: i32,
    pub lm: usize,
    pub coded_bands: usize,
    pub complexity: i32,
    pub disable_inv: bool,
}

/// `quant_all_bands` with `encode = 1`. `x_` holds `C * N` coefficients
/// (`Y_ = X_ + N` when stereo).
#[allow(clippy::too_many_lines)]
pub(super) fn quant_all_bands(
    p: &QuantAllBands,
    x_: &mut [i16],
    stereo: bool,
    collapse_masks: &mut [u8],
    ec: &mut RangeEncoder,
    seed: &mut u32,
) {
    let QuantAllBands {
        start,
        end,
        band_e,
        pulses,
        short_blocks,
        spread,
        mut dual_stereo,
        intensity,
        tf_res,
        total_bits,
        mut balance,
        lm,
        coded_bands,
        complexity,
        disable_inv,
    } = *p;
    let c = if stereo { 2 } else { 1 };
    let theta_rdo = stereo && !dual_stereo && complexity >= 8;
    let resynth = theta_rdo;
    let m = 1 << lm;
    let big_b = if short_blocks { m } else { 1 };
    let norm_offset = m * eb(start);
    let norm_len = m * eb(NB_EBANDS - 1) - norm_offset;
    let mut norm = vec![0_i16; c * norm_len];
    let norm2_off = norm_len;
    let n_total = m * 120;
    let mut lowband_offset = 0;
    let mut update_lowband = true;
    let mut ctx = BandCtx {
        resynth,
        i: 0,
        intensity,
        spread,
        tf_change: 0,
        remaining_bits: 0,
        band_e,
        seed: *seed,
        theta_round: 0,
        disable_inv,
        avoid_split_noise: big_b > 1,
    };
    for i in start..end {
        ctx.i = i;
        let last = i == end - 1;
        let x_off = m * eb(i);
        let n = m * eb(i + 1) - m * eb(i);
        let tell = tell_frac(ec);
        if i != start {
            balance -= tell;
        }
        let remaining_bits = total_bits - tell - 1;
        ctx.remaining_bits = remaining_bits;
        let b = if i < coded_bands {
            let curr_balance = celt_sudiv(balance, 3.min(coded_bands as i32 - i as i32));
            0.max(16383.min((remaining_bits + 1).min(pulses[i] + curr_balance)))
        } else {
            0
        };
        if resynth
            && (m * eb(i) >= n + m * eb(start) || i == start + 1)
            && (update_lowband || lowband_offset == 0)
        {
            lowband_offset = i;
        }
        if i == start + 1 {
            special_hybrid_folding(&mut norm, norm2_off, start, m, dual_stereo);
        }
        let tf_change = tf_res[i];
        ctx.tf_change = tf_change;
        let mut effective_lowband: Option<usize> = None;
        let (mut x_cm, mut y_cm);
        if lowband_offset != 0 && (spread != SPREAD_AGGRESSIVE || big_b > 1 || tf_change < 0) {
            let el = (m * eb(lowband_offset)).saturating_sub(norm_offset + n);
            effective_lowband = Some(el);
            let mut fold_start = lowband_offset;
            loop {
                fold_start -= 1;
                if m * eb(fold_start) <= el + norm_offset {
                    break;
                }
            }
            let mut fold_end = lowband_offset - 1;
            loop {
                fold_end += 1;
                if !(fold_end < i && m * eb(fold_end) < el + norm_offset + n) {
                    break;
                }
            }
            x_cm = 0_u32;
            y_cm = 0_u32;
            let mut fold_i = fold_start;
            loop {
                x_cm |= u32::from(collapse_masks[fold_i * c]);
                y_cm |= u32::from(collapse_masks[fold_i * c + c - 1]);
                fold_i += 1;
                if fold_i >= fold_end {
                    break;
                }
            }
        } else {
            x_cm = (1 << big_b) - 1;
            y_cm = x_cm;
        }
        if dual_stereo && i == intensity {
            dual_stereo = false;
            if resynth {
                for j in 0..m * eb(i) - norm_offset {
                    norm[j] = ((i32::from(norm[j]) + i32::from(norm[norm2_off + j])) >> 1) as i16;
                }
            }
        }
        let out_off = m * eb(i) - norm_offset;
        let lowband_of = |norm: &[i16], base: usize| -> Option<Vec<i16>> {
            effective_lowband.map(|el| norm[base + el..base + el + n].to_vec())
        };
        if dual_stereo {
            let (xs, ys) = x_.split_at_mut(n_total);
            let lb = lowband_of(&norm, 0);
            let (n1, n2) = norm.split_at_mut(norm2_off);
            x_cm = quant_band(
                &mut ctx,
                ec,
                &mut xs[x_off..x_off + n],
                n,
                b / 2,
                big_b,
                lb,
                lm as i32,
                if last {
                    None
                } else {
                    Some(&mut n1[out_off..out_off + n])
                },
                Q31ONE,
                x_cm,
            );
            let lb = effective_lowband.map(|el| n2[el..el + n].to_vec());
            y_cm = quant_band(
                &mut ctx,
                ec,
                &mut ys[x_off..x_off + n],
                n,
                b / 2,
                big_b,
                lb,
                lm as i32,
                if last {
                    None
                } else {
                    Some(&mut n2[out_off..out_off + n])
                },
                Q31ONE,
                y_cm,
            );
        } else {
            if stereo {
                let (xs, ys) = x_.split_at_mut(n_total);
                let xb = &mut xs[x_off..x_off + n];
                let yb = &mut ys[x_off..x_off + n];
                if theta_rdo && i < intensity {
                    let w = compute_channel_weights(band_e[i], band_e[i + NB_EBANDS]);
                    let cm = x_cm | y_cm;
                    let ec_save = ec.clone();
                    let ctx_save = ctx.clone();
                    let x_save = xb.to_vec();
                    let y_save = yb.to_vec();
                    ctx.theta_round = -1;
                    let lb = lowband_of(&norm, 0);
                    x_cm = quant_band_stereo(
                        &mut ctx,
                        ec,
                        xb,
                        yb,
                        n,
                        b,
                        big_b,
                        lb,
                        lm as i32,
                        if last {
                            None
                        } else {
                            Some(&mut norm[out_off..out_off + n])
                        },
                        cm,
                    );
                    let dist0 = mult16_32_q15(w[0], celt_inner_prod(&x_save, xb, n))
                        .wrapping_add(mult16_32_q15(w[1], celt_inner_prod(&y_save, yb, n)));
                    let cm2 = x_cm;
                    let ec_save2 = ec.clone();
                    let ctx_save2 = ctx.clone();
                    let x_save2 = xb.to_vec();
                    let y_save2 = yb.to_vec();
                    let norm_save2 = if last {
                        Vec::new()
                    } else {
                        norm[out_off..out_off + n].to_vec()
                    };
                    *ec = ec_save;
                    ctx = ctx_save;
                    xb.copy_from_slice(&x_save);
                    yb.copy_from_slice(&y_save);
                    if i == start + 1 {
                        special_hybrid_folding(&mut norm, norm2_off, start, m, dual_stereo);
                    }
                    ctx.theta_round = 1;
                    let lb = lowband_of(&norm, 0);
                    x_cm = quant_band_stereo(
                        &mut ctx,
                        ec,
                        xb,
                        yb,
                        n,
                        b,
                        big_b,
                        lb,
                        lm as i32,
                        if last {
                            None
                        } else {
                            Some(&mut norm[out_off..out_off + n])
                        },
                        cm,
                    );
                    let dist1 = mult16_32_q15(w[0], celt_inner_prod(&x_save, xb, n))
                        .wrapping_add(mult16_32_q15(w[1], celt_inner_prod(&y_save, yb, n)));
                    if dist0 >= dist1 {
                        x_cm = cm2;
                        *ec = ec_save2;
                        ctx = ctx_save2;
                        xb.copy_from_slice(&x_save2);
                        yb.copy_from_slice(&y_save2);
                        if !last {
                            norm[out_off..out_off + n].copy_from_slice(&norm_save2);
                        }
                    }
                } else {
                    ctx.theta_round = 0;
                    let lb = lowband_of(&norm, 0);
                    x_cm = quant_band_stereo(
                        &mut ctx,
                        ec,
                        xb,
                        yb,
                        n,
                        b,
                        big_b,
                        lb,
                        lm as i32,
                        if last {
                            None
                        } else {
                            Some(&mut norm[out_off..out_off + n])
                        },
                        x_cm | y_cm,
                    );
                }
            } else {
                let lb = lowband_of(&norm, 0);
                x_cm = quant_band(
                    &mut ctx,
                    ec,
                    &mut x_[x_off..x_off + n],
                    n,
                    b,
                    big_b,
                    lb,
                    lm as i32,
                    if last {
                        None
                    } else {
                        Some(&mut norm[out_off..out_off + n])
                    },
                    Q31ONE,
                    x_cm | y_cm,
                );
            }
            y_cm = x_cm;
        }
        collapse_masks[i * c] = x_cm as u8;
        collapse_masks[i * c + c - 1] = y_cm as u8;
        balance += pulses[i] + tell;
        update_lowband = b > ((n as i32) << BITRES);
        ctx.avoid_split_noise = false;
    }
    *seed = ctx.seed;
}

fn compute_channel_weights(ex: i32, ey: i32) -> [i32; 2] {
    let min_e = ex.min(ey);
    let ex = ex.wrapping_add(min_e / 3);
    let ey = ey.wrapping_add(min_e / 3);
    let shift = celt_ilog2(EPSILON.wrapping_add(ex.max(ey))) - 14;
    [extract16(vshr32(ex, shift)), extract16(vshr32(ey, shift))]
}

#[allow(dead_code)]
const fn unused(_: i32) -> i32 {
    Q15ONE
}
