//! Signal analysis of `celt_encoder.c`: transient and tone detection,
//! TF resolution, spectral trim, stereo and dynamic allocation analysis,
//! the comb (pre-)filter and the VBR target.

use super::bands::haar1;
use super::macros::{
    BITRES, DB_SHIFT, EPSILON, SIG_SAT, SIG_SHIFT, celt_ilog2, celt_inner_prod, celt_maxabs16,
    celt_maxabs32, extract16, gconst, mac16_32_q15, mult16_16, mult16_16_p15, mult16_16_q14,
    mult16_16_q15, mult16_32_q15, mult32_32_q31, pshr32, qconst16, qconst32, saturate, shl16,
    shl32, sround16,
};
use super::mathops::{celt_exp2_db, celt_log2, celt_sqrt, frac_div32_q29};
use super::tables::{EBANDS, EMEANS, LOGN400, NB_EBANDS, TF_SELECT_TABLE};

fn eb(i: usize) -> i32 {
    i32::from(EBANDS[i])
}

/// Result of `transient_analysis`.
pub(super) struct Transient {
    pub is_transient: bool,
    pub tf_estimate: i32,
    pub tf_chan: usize,
    pub weak_transient: bool,
}

/// `transient_analysis`. `input` holds `c` channels of `len` samples.
#[allow(clippy::too_many_lines)]
pub(super) fn transient_analysis(
    input: &[i32],
    len: usize,
    c: usize,
    allow_weak_transients: bool,
    tone_freq: i32,
    toneishness: i32,
) -> Transient {
    const INV_TABLE: [u8; 128] = [
        255, 255, 156, 110, 86, 70, 59, 51, 45, 40, 37, 33, 31, 28, 26, 25, 23, 22, 21, 20, 19, 18,
        17, 16, 16, 15, 15, 14, 13, 13, 12, 12, 12, 12, 11, 11, 11, 10, 10, 10, 9, 9, 9, 9, 9, 9,
        8, 8, 8, 8, 8, 7, 7, 7, 7, 7, 7, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5,
        5, 5, 5, 5, 5, 5, 5, 5, 5, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
        4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2,
    ];
    let mut tmp = vec![0_i16; len];
    let mut mask_metric = 0_i32;
    let mut tf_chan = 0;
    let in_shift = 0.max(celt_ilog2(1_i32.wrapping_add(celt_maxabs32(&input[..c * len]))) - 14);
    let forward_shift = if allow_weak_transients { 5 } else { 4 };
    let len2 = len / 2;
    for ch in 0..c {
        let mut mem0 = 0_i32;
        let mut mem1 = 0_i32;
        for i in 0..len {
            let x = input[i + ch * len] >> in_shift;
            let y = mem0.wrapping_add(x);
            mem0 = mem1.wrapping_add(y).wrapping_sub(shl32(x, 1));
            mem1 = x.wrapping_sub(y >> 1);
            tmp[i] = sround16(y, 2) as i16;
        }
        tmp[..12].fill(0);
        let shift = 14 - celt_ilog2(1.max(celt_maxabs16(&tmp)));
        if shift != 0 {
            for v in &mut tmp {
                *v = shl16(i32::from(*v), shift) as i16;
            }
        }
        let mut mean = 0_i32;
        mem0 = 0;
        for i in 0..len2 {
            let a = i32::from(tmp[2 * i]);
            let b = i32::from(tmp[2 * i + 1]);
            let x2 = pshr32(mult16_16(a, a).wrapping_add(mult16_16(b, b)), 4);
            mean = mean.wrapping_add(pshr32(x2, 12));
            mem0 = mem0.wrapping_add(pshr32(x2.wrapping_sub(mem0), forward_shift));
            tmp[i] = pshr32(mem0, 12) as i16;
        }
        mem0 = 0;
        let mut max_e = 0_i32;
        for i in (0..len2).rev() {
            mem0 = mem0.wrapping_add(pshr32(shl32(i32::from(tmp[i]), 4).wrapping_sub(mem0), 3));
            tmp[i] = pshr32(mem0, 4) as i16;
            max_e = max_e.max(i32::from(tmp[i]));
        }
        mean = mult16_16(
            celt_sqrt(mean),
            celt_sqrt(mult16_16(max_e, (len2 >> 1) as i32)),
        );
        let norm = shl32(len2 as i32, 6 + 14) / EPSILON.wrapping_add(mean >> 1);
        let mut unmask = 0_i32;
        let mut i = 12;
        while i + 5 < len2 {
            let id = 0.max(127.min(mult16_32_q15(i32::from(tmp[i]) + EPSILON, norm)));
            unmask += i32::from(INV_TABLE[id as usize]);
            i += 4;
        }
        unmask = 64 * unmask * 4 / (6 * (len2 as i32 - 17));
        if unmask > mask_metric {
            tf_chan = ch;
            mask_metric = unmask;
        }
    }
    let mut is_transient = mask_metric > 200;
    if toneishness > qconst32(0.98, 29) && tone_freq < qconst16(0.026, 13) {
        is_transient = false;
    }
    let mut weak_transient = false;
    if allow_weak_transients && is_transient && mask_metric < 600 {
        is_transient = false;
        weak_transient = true;
    }
    let tf_max = extract16(0.max(celt_sqrt(27 * mask_metric) - 42));
    let tf_estimate = extract16(celt_sqrt(0.max(
        shl32(mult16_16(qconst16(0.0069, 14), 163.min(tf_max)), 14) - qconst32(0.139, 28),
    )));
    Transient {
        is_transient,
        tf_estimate,
        tf_chan,
        weak_transient,
    }
}

/// `patch_transient_decision`.
pub(super) fn patch_transient_decision(
    new_e: &[i32],
    old_e: &[i32],
    start: usize,
    end: usize,
    c: usize,
) -> bool {
    let mut spread_old = [0_i32; 26];
    if c == 1 {
        spread_old[start] = old_e[start];
        for i in start + 1..end {
            spread_old[i] = (spread_old[i - 1] - gconst(1.0)).max(old_e[i]);
        }
    } else {
        spread_old[start] = old_e[start].max(old_e[start + NB_EBANDS]);
        for i in start + 1..end {
            spread_old[i] =
                (spread_old[i - 1] - gconst(1.0)).max(old_e[i].max(old_e[i + NB_EBANDS]));
        }
    }
    for i in (start..end - 1).rev() {
        spread_old[i] = spread_old[i].max(spread_old[i + 1] - gconst(1.0));
    }
    let mut mean_diff = 0_i32;
    let lo = 2.max(start);
    for ch in 0..c {
        for i in lo..end - 1 {
            let x1 = extract16(0.max(new_e[i + ch * NB_EBANDS]));
            let x2 = extract16(0.max(spread_old[i]));
            mean_diff = mean_diff.wrapping_add(0.max(x1 - x2));
        }
    }
    mean_diff /= c as i32 * (end as i32 - 1 - lo as i32);
    mean_diff > gconst(1.0)
}

fn l1_metric(tmp: &[i16], n: usize, lm: i32, bias: i32) -> i32 {
    let mut l1 = 0_i32;
    for &v in tmp.iter().take(n) {
        l1 += i32::from(v).abs();
    }
    mac16_32_q15(l1, lm * bias, l1)
}

/// `tf_analysis`; returns `tf_select`.
#[allow(clippy::too_many_arguments)]
pub(super) fn tf_analysis(
    len: usize,
    is_transient: bool,
    tf_res: &mut [i32],
    lambda: i32,
    x: &[i16],
    n0: usize,
    lm: usize,
    tf_estimate: i32,
    tf_chan: usize,
    importance: &[i32],
) -> i32 {
    let lmi = lm as i32;
    let bias = extract16(mult16_16_q14(
        qconst16(0.04, 15),
        (-qconst16(0.25, 14)).max(qconst16(0.5, 14) - tf_estimate),
    ));
    let mut metric = vec![0_i32; len];
    let width = ((eb(len) - eb(len - 1)) << lm) as usize;
    let mut tmp = vec![0_i16; width];
    let mut tmp_1 = vec![0_i16; width];
    let mut path0 = vec![0_i32; len];
    let mut path1 = vec![0_i32; len];
    let it = usize::from(is_transient);
    for i in 0..len {
        let n = ((eb(i + 1) - eb(i)) << lm) as usize;
        let narrow = eb(i + 1) - eb(i) == 1;
        let off = tf_chan * n0 + ((eb(i) as usize) << lm);
        tmp[..n].copy_from_slice(&x[off..off + n]);
        let mut l1 = l1_metric(&tmp, n, if is_transient { lmi } else { 0 }, bias);
        let mut best_l1 = l1;
        let mut best_level = 0;
        if is_transient && !narrow {
            tmp_1[..n].copy_from_slice(&tmp[..n]);
            haar1(&mut tmp_1, n >> lm, 1 << lm);
            l1 = l1_metric(&tmp_1, n, lmi + 1, bias);
            if l1 < best_l1 {
                best_l1 = l1;
                best_level = -1;
            }
        }
        let kmax = lmi + i32::from(!(is_transient || narrow));
        for k in 0..kmax {
            let b = if is_transient { lmi - k - 1 } else { k + 1 };
            haar1(&mut tmp, n >> k, 1 << k);
            l1 = l1_metric(&tmp, n, b, bias);
            if l1 < best_l1 {
                best_l1 = l1;
                best_level = k + 1;
            }
        }
        metric[i] = if is_transient {
            2 * best_level
        } else {
            -2 * best_level
        };
        if narrow && (metric[i] == 0 || metric[i] == -2 * lmi) {
            metric[i] -= 1;
        }
    }
    let table = |sel: usize, flag: usize| i32::from(TF_SELECT_TABLE[lm][4 * it + 2 * sel + flag]);
    let mut selcost = [0_i32; 2];
    for (sel, cost) in selcost.iter_mut().enumerate() {
        let mut cost0 = importance[0] * (metric[0] - 2 * table(sel, 0)).abs();
        let mut cost1 = importance[0] * (metric[0] - 2 * table(sel, 1)).abs()
            + if is_transient { 0 } else { lambda };
        for i in 1..len {
            let curr0 = cost0.min(cost1 + lambda);
            let curr1 = (cost0 + lambda).min(cost1);
            cost0 = curr0 + importance[i] * (metric[i] - 2 * table(sel, 0)).abs();
            cost1 = curr1 + importance[i] * (metric[i] - 2 * table(sel, 1)).abs();
        }
        *cost = cost0.min(cost1);
    }
    let tf_select = usize::from(selcost[1] < selcost[0] && is_transient);
    let mut cost0 = importance[0] * (metric[0] - 2 * table(tf_select, 0)).abs();
    let mut cost1 = importance[0] * (metric[0] - 2 * table(tf_select, 1)).abs()
        + if is_transient { 0 } else { lambda };
    for i in 1..len {
        let from0 = cost0;
        let from1 = cost1 + lambda;
        let curr0 = if from0 < from1 {
            path0[i] = 0;
            from0
        } else {
            path0[i] = 1;
            from1
        };
        let from0 = cost0 + lambda;
        let from1 = cost1;
        let curr1 = if from0 < from1 {
            path1[i] = 0;
            from0
        } else {
            path1[i] = 1;
            from1
        };
        cost0 = curr0 + importance[i] * (metric[i] - 2 * table(tf_select, 0)).abs();
        cost1 = curr1 + importance[i] * (metric[i] - 2 * table(tf_select, 1)).abs();
    }
    tf_res[len - 1] = i32::from(cost0 >= cost1);
    for i in (0..len - 1).rev() {
        tf_res[i] = if tf_res[i + 1] == 1 {
            path1[i + 1]
        } else {
            path0[i + 1]
        };
    }
    tf_select as i32
}

/// `alloc_trim_analysis` (no float analysis, no surround masking).
#[allow(clippy::too_many_arguments)]
pub(super) fn alloc_trim_analysis(
    x: &[i16],
    band_log_e: &[i32],
    end: usize,
    lm: usize,
    c: usize,
    n0: usize,
    stereo_saving: &mut i32,
    tf_estimate: i32,
    intensity: usize,
    equiv_rate: i32,
) -> i32 {
    let mut trim = qconst16(5.0, 8);
    if equiv_rate < 64000 {
        trim = qconst16(4.0, 8);
    } else if equiv_rate < 80000 {
        let frac = (equiv_rate - 64000) >> 10;
        trim = extract16(qconst16(4.0, 8) + qconst16(1.0 / 16.0, 8) * frac);
    }
    if c == 2 {
        let band = |i: usize| {
            let lo = (eb(i) as usize) << lm;
            let n = ((eb(i + 1) - eb(i)) as usize) << lm;
            celt_inner_prod(&x[lo..], &x[n0 + lo..], n)
        };
        let mut sum = 0_i32;
        for i in 0..8 {
            sum = super::macros::add16(sum, extract16(band(i) >> 18));
        }
        sum = extract16(mult16_16_q15(qconst16(1.0 / 8.0, 15), sum));
        sum = qconst16(1.0, 10).min(sum.abs());
        let mut min_xc = sum;
        for i in 8..intensity {
            min_xc = min_xc.min(extract16(band(i) >> 18).abs());
        }
        min_xc = qconst16(1.0, 10).min(min_xc.abs());
        let mut log_xc = celt_log2(qconst32(1.001, 20) - mult16_16(sum, sum));
        let mut log_xc2 =
            (log_xc >> 1).max(celt_log2(qconst32(1.001, 20) - mult16_16(min_xc, min_xc)));
        log_xc = extract16(pshr32(log_xc - qconst16(6.0, 10), 10 - 8));
        log_xc2 = extract16(pshr32(log_xc2 - qconst16(6.0, 10), 10 - 8));
        trim = extract16(trim + (-qconst16(4.0, 8)).max(mult16_16_q15(qconst16(0.75, 15), log_xc)));
        *stereo_saving = extract16((*stereo_saving + qconst16(0.25, 8)).min(-(log_xc2 >> 1)));
    }
    let mut diff = 0_i32;
    for ch in 0..c {
        for i in 0..end - 1 {
            diff = diff.wrapping_add(
                (band_log_e[i + ch * NB_EBANDS] >> 5) * (2 + 2 * i as i32 - end as i32),
            );
        }
    }
    diff /= c as i32 * (end as i32 - 1);
    trim = extract16(
        trim - (-qconst16(2.0, 8)).max(
            qconst16(2.0, 8).min(((diff + qconst32(1.0, DB_SHIFT - 5)) >> (DB_SHIFT - 13)) / 6),
        ),
    );
    trim = extract16(trim - 2 * (tf_estimate >> (14 - 8)));
    let trim_index = pshr32(trim, 8);
    0.max(10.min(trim_index))
}

/// `stereo_analysis`: whether dual stereo is preferred.
pub(super) fn stereo_analysis(x: &[i16], lm: usize, n0: usize) -> bool {
    let mut sum_lr = EPSILON;
    let mut sum_ms = EPSILON;
    for i in 0..13 {
        for j in (eb(i) as usize) << lm..(eb(i + 1) as usize) << lm {
            let l = i32::from(x[j]);
            let r = i32::from(x[n0 + j]);
            let m = l + r;
            let s = l - r;
            sum_lr = sum_lr.wrapping_add(l.abs() + r.abs());
            sum_ms = sum_ms.wrapping_add(m.abs() + s.abs());
        }
    }
    sum_ms = mult16_32_q15(qconst16(0.707_107, 15), sum_ms);
    let mut thetas = 13;
    if lm <= 1 {
        thetas -= 8;
    }
    mult16_32_q15((eb(13) << (lm + 1)) + thetas, sum_ms) > mult16_32_q15(eb(13) << (lm + 1), sum_lr)
}

fn median_of_5(x: &[i32]) -> i32 {
    let t2 = x[2];
    let (mut t0, mut t1) = if x[0] > x[1] {
        (x[1], x[0])
    } else {
        (x[0], x[1])
    };
    let (mut t3, mut t4) = if x[3] > x[4] {
        (x[4], x[3])
    } else {
        (x[3], x[4])
    };
    if t0 > t3 {
        std::mem::swap(&mut t0, &mut t3);
        std::mem::swap(&mut t1, &mut t4);
    }
    if t2 > t1 {
        if t1 < t3 { t2.min(t3) } else { t4.min(t1) }
    } else if t2 < t3 {
        t1.min(t3)
    } else {
        t2.min(t4)
    }
}

fn median_of_3(x: &[i32]) -> i32 {
    let (t0, t1) = if x[0] > x[1] {
        (x[1], x[0])
    } else {
        (x[0], x[1])
    };
    let t2 = x[2];
    if t1 < t2 {
        t1
    } else if t0 < t2 {
        t2
    } else {
        t0
    }
}

/// Inputs of `dynalloc_analysis`.
pub(super) struct Dynalloc<'a> {
    pub band_log_e: &'a [i32],
    pub band_log_e2: &'a [i32],
    pub old_band_e: &'a [i32],
    pub start: usize,
    pub end: usize,
    pub c: usize,
    pub lsb_depth: i32,
    pub is_transient: bool,
    pub vbr: bool,
    pub constrained_vbr: bool,
    pub lm: usize,
    pub effective_bytes: i32,
    pub tone_freq: i32,
    pub toneishness: i32,
}

/// `dynalloc_analysis` (no LFE, surround or float analysis); returns
/// `(maxDepth, tot_boost)`.
#[allow(clippy::too_many_lines)]
pub(super) fn dynalloc_analysis(
    p: &Dynalloc,
    offsets: &mut [i32],
    importance: &mut [i32],
    spread_weight: &mut [i32],
) -> (i32, i32) {
    let Dynalloc {
        band_log_e,
        band_log_e2,
        old_band_e,
        start,
        end,
        c,
        lsb_depth,
        is_transient,
        vbr,
        constrained_vbr,
        lm,
        effective_bytes,
        tone_freq,
        toneishness,
    } = *p;
    let nb = NB_EBANDS;
    let mut tot_boost = 0_i32;
    let mut follower = vec![0_i32; c * nb];
    let mut noise_floor = [0_i32; NB_EBANDS];
    let mut band_log_e3 = [0_i32; NB_EBANDS];
    offsets[..nb].fill(0);
    let mut max_depth = -gconst(31.9);
    for i in 0..end {
        let ii = i as i32;
        noise_floor[i] =
            gconst(0.0625) * i32::from(LOGN400[i]) + gconst(0.5) + shl32(9 - lsb_depth, DB_SHIFT)
                - shl32(i32::from(EMEANS[i]), DB_SHIFT - 4)
                + gconst(0.0062) * (ii + 5) * (ii + 5);
    }
    for ch in 0..c {
        for i in 0..end {
            max_depth = max_depth.max(band_log_e[ch * nb + i] - noise_floor[i]);
        }
    }
    {
        let mut mask = [0_i32; NB_EBANDS];
        let mut sig = [0_i32; NB_EBANDS];
        for i in 0..end {
            mask[i] = band_log_e[i] - noise_floor[i];
        }
        if c == 2 {
            for i in 0..end {
                mask[i] = mask[i].max(band_log_e[nb + i] - noise_floor[i]);
            }
        }
        sig[..end].copy_from_slice(&mask[..end]);
        for i in 1..end {
            mask[i] = mask[i].max(mask[i - 1] - gconst(2.0));
        }
        for i in (0..end - 1).rev() {
            mask[i] = mask[i].max(mask[i + 1] - gconst(3.0));
        }
        for i in 0..end {
            let smr = sig[i] - 0.max(max_depth - gconst(12.0)).max(mask[i]);
            let shift = -pshr32((-gconst(5.0)).max(0.min(smr)), DB_SHIFT);
            spread_weight[i] = 32 >> shift;
        }
    }
    let lmi = lm as i32;
    if effective_bytes >= 30 + 5 * lmi {
        let mut last = 0;
        for ch in 0..c {
            band_log_e3[..end].copy_from_slice(&band_log_e2[ch * nb..ch * nb + end]);
            if lm == 0 {
                for i in 0..8.min(end) {
                    band_log_e3[i] = band_log_e2[ch * nb + i].max(old_band_e[ch * nb + i]);
                }
            }
            let f = &mut follower[ch * nb..(ch + 1) * nb];
            f[0] = band_log_e3[0];
            for i in 1..end {
                if band_log_e3[i] > band_log_e3[i - 1] + gconst(0.5) {
                    last = i;
                }
                f[i] = (f[i - 1] + gconst(1.5)).min(band_log_e3[i]);
            }
            for i in (0..last).rev() {
                f[i] = f[i].min((f[i + 1] + gconst(2.0)).min(band_log_e3[i]));
            }
            let offset = gconst(1.0);
            for i in 2..end.saturating_sub(2) {
                f[i] = f[i].max(median_of_5(&band_log_e3[i - 2..]) - offset);
            }
            let tmp = median_of_3(&band_log_e3[0..]) - offset;
            f[0] = f[0].max(tmp);
            f[1] = f[1].max(tmp);
            let tmp = median_of_3(&band_log_e3[end - 3..]) - offset;
            f[end - 2] = f[end - 2].max(tmp);
            f[end - 1] = f[end - 1].max(tmp);
            for i in 0..end {
                f[i] = f[i].max(noise_floor[i]);
            }
        }
        if c == 2 {
            for i in start..end {
                follower[nb + i] = follower[nb + i].max(follower[i] - gconst(4.0));
                follower[i] = follower[i].max(follower[nb + i] - gconst(4.0));
                follower[i] = (0.max(band_log_e[i] - follower[i])
                    + 0.max(band_log_e[nb + i] - follower[nb + i]))
                    >> 1;
            }
        } else {
            for i in start..end {
                follower[i] = 0.max(band_log_e[i] - follower[i]);
            }
        }
        for i in start..end {
            importance[i] = pshr32(13 * celt_exp2_db(follower[i].min(gconst(4.0))), 16);
        }
        if (!vbr || constrained_vbr) && !is_transient {
            for v in &mut follower[start..end] {
                *v >>= 1;
            }
        }
        for i in start..end {
            if i < 8 {
                follower[i] *= 2;
            }
            if i >= 12 {
                follower[i] >>= 1;
            }
        }
        if toneishness > qconst32(0.98, 29) {
            let freq_bin = pshr32(
                mult16_16(tone_freq, qconst16(120.0 / std::f64::consts::PI, 9)),
                13 + 9,
            );
            for i in start..end {
                let (lo, hi) = (eb(i), eb(i + 1));
                if freq_bin >= lo && freq_bin <= hi {
                    follower[i] += gconst(2.0);
                }
                if freq_bin >= lo - 1 && freq_bin <= hi + 1 {
                    follower[i] += gconst(1.0);
                }
                if freq_bin >= lo - 2 && freq_bin <= hi + 2 {
                    follower[i] += gconst(1.0);
                }
                if freq_bin >= lo - 3 && freq_bin <= hi + 3 {
                    follower[i] += gconst(0.5);
                }
            }
        }
        for i in start..end {
            follower[i] = follower[i].min(gconst(4.0));
            follower[i] >>= 8;
            let width = (c as i32 * (eb(i + 1) - eb(i))) << lm;
            let (boost, boost_bits);
            if width < 6 {
                boost = follower[i] >> (DB_SHIFT - 8);
                boost_bits = boost * width << BITRES;
            } else if width > 48 {
                boost = (follower[i] * 8) >> (DB_SHIFT - 8);
                boost_bits = (boost * width << BITRES) / 8;
            } else {
                boost = (follower[i] * width / 6) >> (DB_SHIFT - 8);
                boost_bits = boost * 6 << BITRES;
            }
            if (!vbr || (constrained_vbr && !is_transient))
                && (tot_boost + boost_bits) >> BITRES >> 3 > 2 * effective_bytes / 3
            {
                let cap = (2 * effective_bytes / 3) << BITRES << 3;
                offsets[i] = cap - tot_boost;
                tot_boost = cap;
                break;
            }
            offsets[i] = boost;
            tot_boost += boost_bits;
        }
    } else {
        for v in &mut importance[start..end] {
            *v = 13;
        }
    }
    (max_depth, tot_boost)
}

fn normalize_tone_input(x: &mut [i16]) {
    let mut ac0 = x.len() as i32;
    for &v in x.iter() {
        ac0 = ac0.wrapping_add(mult16_16(i32::from(v), i32::from(v)) >> 10);
    }
    let shift = 5 - (28 - celt_ilog2(ac0)) / 2;
    if shift > 0 {
        for v in x.iter_mut() {
            *v = pshr32(i32::from(*v), shift) as i16;
        }
    }
}

fn acos_approx(x: i32) -> i32 {
    let flip = x < 0;
    let x = x.wrapping_abs();
    let x14 = extract16(x >> 15);
    let mut tmp = ((762 * x14) >> 14) - 3308;
    tmp = ((tmp * x14) >> 14) + 25726;
    tmp = (tmp * celt_sqrt(0.max((1 << 30) - (x << 1)))) >> 16;
    if flip {
        tmp = 25736 - tmp;
    }
    tmp
}

/// `tone_lpc`: returns `true` on failure.
fn tone_lpc(x: &[i16], len: usize, delay: usize, lpc: &mut [i32; 2]) -> bool {
    let m = |a: i16, b: i16| mult16_16(i32::from(a), i32::from(b));
    let (mut r00, mut r01, mut r02) = (0_i32, 0_i32, 0_i32);
    for i in 0..len - 2 * delay {
        r00 = r00.wrapping_add(m(x[i], x[i]));
        r01 = r01.wrapping_add(m(x[i], x[i + delay]));
        r02 = r02.wrapping_add(m(x[i], x[i + 2 * delay]));
    }
    let mut edges = 0_i32;
    for i in 0..delay {
        edges = edges
            .wrapping_add(m(x[len + i - 2 * delay], x[len + i - 2 * delay]))
            .wrapping_sub(m(x[i], x[i]));
    }
    let r11 = r00.wrapping_add(edges);
    edges = 0;
    for i in 0..delay {
        edges = edges
            .wrapping_add(m(x[len + i - delay], x[len + i - delay]))
            .wrapping_sub(m(x[i + delay], x[i + delay]));
    }
    let r22 = r11.wrapping_add(edges);
    edges = 0;
    for i in 0..delay {
        edges = edges
            .wrapping_add(m(x[len + i - 2 * delay], x[len + i - delay]))
            .wrapping_sub(m(x[i], x[i + delay]));
    }
    let r12 = r01.wrapping_add(edges);
    let big_r00 = r00.wrapping_add(r22);
    let big_r01 = r01.wrapping_add(r12);
    let big_r11 = r11.wrapping_mul(2);
    let big_r02 = r02.wrapping_mul(2);
    let big_r12 = r12.wrapping_add(r01);
    let (r00, r01, r11, r02, r12) = (big_r00, big_r01, big_r11, big_r02, big_r12);
    let den = mult32_32_q31(r00, r11).wrapping_sub(mult32_32_q31(r01, r01));
    if den <= mult32_32_q31(r00, r11) >> 10 {
        return true;
    }
    let num1 = mult32_32_q31(r02, r11).wrapping_sub(mult32_32_q31(r01, r12));
    lpc[1] = if num1 >= den {
        qconst32(1.0, 29)
    } else if num1 <= -den {
        -qconst32(1.0, 29)
    } else {
        frac_div32_q29(num1, den)
    };
    let num0 = mult32_32_q31(r00, r12).wrapping_sub(mult32_32_q31(r02, r01));
    lpc[0] = if (num0 >> 1) >= den {
        qconst32(1.999_999, 29)
    } else if (num0 >> 1) <= -den {
        -qconst32(1.999_999, 29)
    } else {
        frac_div32_q29(num0, den)
    };
    false
}

/// `tone_detect`: returns `(tone_freq, toneishness)`. `input` holds `cc`
/// channels of `n` samples.
pub(super) fn tone_detect(input: &[i32], cc: usize, n: usize, fs: i32) -> (i32, i32) {
    let mut x: Vec<i16> = if cc == 2 {
        (0..n)
            .map(|i| pshr32(input[i].wrapping_add(input[i + n]), SIG_SHIFT + 3) as i16)
            .collect()
    } else {
        (0..n)
            .map(|i| pshr32(input[i], SIG_SHIFT + 2) as i16)
            .collect()
    };
    normalize_tone_input(&mut x);
    let mut lpc = [0_i32; 2];
    let mut delay = 1;
    let mut fail = tone_lpc(&x, n, delay, &mut lpc);
    while delay as i32 <= fs / 3000 && (fail || (lpc[0] > qconst32(1.0, 29) && lpc[1] < 0)) {
        delay *= 2;
        fail = tone_lpc(&x, n, delay, &mut lpc);
    }
    if !fail
        && mult32_32_q31(lpc[0], lpc[0])
            .wrapping_add(mult32_32_q31(qconst32(3.999_999, 29), lpc[1]))
            < 0
    {
        (extract16(acos_approx(lpc[0] >> 1) / delay as i32), -lpc[1])
    } else {
        (-1, 0)
    }
}

/// `comb_filter` (generic C version, non-QEXT). `y[..n]` is written from
/// `x[x0..x0 + n]`, which must have `T + 2` samples of history.
#[allow(clippy::too_many_arguments)]
pub(super) fn comb_filter(
    y: &mut [i32],
    x: &[i32],
    x0: usize,
    t0: usize,
    t1: usize,
    n: usize,
    g0: i32,
    g1: i32,
    tapset0: usize,
    tapset1: usize,
    window: &[i16],
    mut overlap: usize,
) {
    const GAINS: [[i32; 3]; 3] = [
        [
            qconst16(0.306_640_625_0, 15),
            qconst16(0.217_041_015_6, 15),
            qconst16(0.129_638_671_9, 15),
        ],
        [
            qconst16(0.463_867_187_5, 15),
            qconst16(0.268_066_406_2, 15),
            0,
        ],
        [
            qconst16(0.799_804_687_5, 15),
            qconst16(0.100_097_656_2, 15),
            0,
        ],
    ];
    if g0 == 0 && g1 == 0 {
        y[..n].copy_from_slice(&x[x0..x0 + n]);
        return;
    }
    let t0 = t0.max(15);
    let t1 = t1.max(15);
    let g00 = mult16_16_p15(g0, GAINS[tapset0][0]);
    let g01 = mult16_16_p15(g0, GAINS[tapset0][1]);
    let g02 = mult16_16_p15(g0, GAINS[tapset0][2]);
    let g10 = mult16_16_p15(g1, GAINS[tapset1][0]);
    let g11 = mult16_16_p15(g1, GAINS[tapset1][1]);
    let g12 = mult16_16_p15(g1, GAINS[tapset1][2]);
    let xa = |k: isize| x[(x0 as isize + k) as usize];
    let t1i = t1 as isize;
    let t0i = t0 as isize;
    let mut x1 = xa(-t1i + 1);
    let mut x2 = xa(-t1i);
    let mut x3 = xa(-t1i - 1);
    let mut x4 = xa(-t1i - 2);
    if g0 == g1 && t0 == t1 && tapset0 == tapset1 {
        overlap = 0;
    }
    let mut i = 0;
    while i < overlap {
        let ii = i as isize;
        let x0v = xa(ii - t1i + 2);
        let w = i32::from(window[i]);
        let f = mult16_16_q15(w, w);
        let one_f = 32767 - f;
        let mut v = xa(ii)
            .wrapping_add(mult16_32_q15(mult16_16_q15(one_f, g00), xa(ii - t0i)))
            .wrapping_add(mult16_32_q15(
                mult16_16_q15(one_f, g01),
                xa(ii - t0i + 1).wrapping_add(xa(ii - t0i - 1)),
            ))
            .wrapping_add(mult16_32_q15(
                mult16_16_q15(one_f, g02),
                xa(ii - t0i + 2).wrapping_add(xa(ii - t0i - 2)),
            ))
            .wrapping_add(mult16_32_q15(mult16_16_q15(f, g10), x2))
            .wrapping_add(mult16_32_q15(mult16_16_q15(f, g11), x1.wrapping_add(x3)))
            .wrapping_add(mult16_32_q15(mult16_16_q15(f, g12), x0v.wrapping_add(x4)));
        v = v.wrapping_sub(3);
        y[i] = saturate(v, SIG_SAT);
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0v;
        i += 1;
    }
    if g1 == 0 {
        y[overlap..n].copy_from_slice(&x[x0 + overlap..x0 + n]);
        return;
    }
    // comb_filter_const_c
    let mut x4 = xa(i as isize - t1i - 2);
    let mut x3 = xa(i as isize - t1i - 1);
    let mut x2 = xa(i as isize - t1i);
    let mut x1 = xa(i as isize - t1i + 1);
    while i < n {
        let ii = i as isize;
        let x0v = xa(ii - t1i + 2);
        let mut v = xa(ii)
            .wrapping_add(mult16_32_q15(g10, x2))
            .wrapping_add(mult16_32_q15(g11, x1.wrapping_add(x3)))
            .wrapping_add(mult16_32_q15(g12, x0v.wrapping_add(x4)));
        v = v.wrapping_sub(1);
        y[i] = saturate(v, SIG_SAT);
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0v;
        i += 1;
    }
}

/// Inputs of `compute_vbr` (no float analysis, no surround masking).
pub(super) struct Vbr {
    pub base_target: i32,
    pub lm: usize,
    pub bitrate: i32,
    pub last_coded_bands: usize,
    pub c: usize,
    pub intensity: usize,
    pub constrained_vbr: bool,
    pub stereo_saving: i32,
    pub tot_boost: i32,
    pub tf_estimate: i32,
    pub max_depth: i32,
    pub temporal_vbr: i32,
}

/// `compute_vbr`.
pub(super) fn compute_vbr(p: &Vbr) -> i32 {
    let lm = p.lm;
    let coded_bands = if p.last_coded_bands != 0 {
        p.last_coded_bands
    } else {
        NB_EBANDS
    };
    let mut coded_bins = eb(coded_bands) << lm;
    if p.c == 2 {
        coded_bins += eb(p.intensity.min(coded_bands)) << lm;
    }
    let mut target = p.base_target;
    if p.c == 2 {
        let coded_stereo_bands = p.intensity.min(coded_bands);
        let coded_stereo_dof = (eb(coded_stereo_bands) << lm) - coded_stereo_bands as i32;
        let max_frac = extract16(
            mult16_16(qconst16(0.8, 15), coded_stereo_dof) / i32::from(coded_bins as i16),
        );
        let stereo_saving = p.stereo_saving.min(qconst16(1.0, 8));
        target -= mult16_32_q15(max_frac, target)
            .min(mult16_16(stereo_saving - qconst16(0.1, 8), coded_stereo_dof << BITRES) >> 8);
    }
    target += p.tot_boost - (19 << lm);
    let tf_calibration = qconst16(0.044, 14);
    target += shl32(mult16_32_q15(p.tf_estimate - tf_calibration, target), 1);
    {
        let bins = eb(NB_EBANDS - 2) << lm;
        let mut floor_depth =
            mult16_32_q15((p.c as i32 * bins) << BITRES, p.max_depth) >> (DB_SHIFT - 15);
        floor_depth = floor_depth.max(target >> 2);
        target = target.min(floor_depth);
    }
    if p.constrained_vbr {
        target = p.base_target + mult16_32_q15(qconst16(0.67, 15), target - p.base_target);
    }
    if p.tf_estimate < qconst16(0.2, 14) {
        let amount = extract16(mult16_16_q15(
            qconst16(0.000_003_1, 30),
            0.max(32000.min(96000 - p.bitrate)),
        ));
        let tvbr_factor = extract16(mult16_16(p.temporal_vbr >> (DB_SHIFT - 10), amount) >> 10);
        target += mult16_32_q15(tvbr_factor, target);
    }
    target.min(2 * p.base_target)
}
