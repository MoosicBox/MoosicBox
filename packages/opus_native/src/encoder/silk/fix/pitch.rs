//! libopus SILK pitch analysis (`fixed/pitch_analysis_core_FIX.c`,
//! `resampler_down2.c`, `resampler_down2_3.c`, `resampler_private_AR2.c`).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::too_many_arguments
)]

use super::macros::{
    add32, clz32, div32_var_q, fix_const, fix_const_f32, limit, lin2log, lshift, mul, rshift_round,
    sat16, smlawb, smulbb, smulwb,
};
use super::sigproc::{inner_prod, insertion_sort_decreasing_int16, pitch_xcorr, sum_sqr_shift};
use super::tables::{
    CB_LAGS_STAGE2, CB_LAGS_STAGE2_10_MS, CB_LAGS_STAGE3, CB_LAGS_STAGE3_10_MS, LAG_RANGE_STAGE3,
    LAG_RANGE_STAGE3_10_MS, NB_CBK_SEARCHS_STAGE3, RESAMPLER_2_3_COEFS_LQ,
};

const SUBFR_LENGTH_MS: usize = 5;
const LTP_MEM_LENGTH_MS: usize = 20;
const MAX_NB_SUBFR: usize = 4;
const MIN_LAG_MS: i32 = 2;
const MAX_LAG_MS: i32 = 18;
const D_SRCH_LENGTH: usize = 24;
const NB_STAGE3_LAGS: usize = 5;
const NB_CBKS_STAGE2: usize = 3;
const NB_CBKS_STAGE2_EXT: usize = 11;
const NB_CBKS_STAGE3_MAX: usize = 34;
const NB_CBKS_STAGE3_10MS: usize = 12;
const NB_CBKS_STAGE2_10MS: usize = 3;
const SCRATCH_SIZE: usize = 22;
const SF_LENGTH_4KHZ: usize = SUBFR_LENGTH_MS * 4;
const SF_LENGTH_8KHZ: usize = SUBFR_LENGTH_MS * 8;
const MIN_LAG_4KHZ: i32 = MIN_LAG_MS * 4;
const MIN_LAG_8KHZ: i32 = MIN_LAG_MS * 8;
const MAX_LAG_4KHZ: i32 = MAX_LAG_MS * 4;
const MAX_LAG_8KHZ: i32 = MAX_LAG_MS * 8 - 1;
const CSTRIDE_4KHZ: usize = (MAX_LAG_4KHZ + 1 - MIN_LAG_4KHZ) as usize;
const CSTRIDE_8KHZ: usize = (MAX_LAG_8KHZ + 3 - (MIN_LAG_8KHZ - 2)) as usize;
const D_COMP_MIN: i32 = MIN_LAG_8KHZ - 3;
const D_COMP_MAX: i32 = MAX_LAG_8KHZ + 4;
const D_COMP_STRIDE: usize = (D_COMP_MAX - D_COMP_MIN) as usize;

/// `SILK_PE_MIN_COMPLEX` and `SILK_PE_MAX_COMPLEX`.
pub(super) const PE_MIN_COMPLEX: usize = 0;
pub(super) const PE_MAX_COMPLEX: usize = 2;

/// Pitch analysis result for a voiced frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct PitchResult {
    pub pitch: [i32; MAX_NB_SUBFR],
    pub lag_index: i16,
    pub contour_index: i8,
}

/// `silk_resampler_down2`.
pub(super) fn resampler_down2(s: &mut [i32; 2], out: &mut [i16], input: &[i16]) {
    const DOWN2_0: i32 = 9872;
    const DOWN2_1: i32 = 39809 - 65536;
    for k in 0..input.len() / 2 {
        let in32 = lshift(i32::from(input[2 * k]), 10);
        let y = in32.wrapping_sub(s[0]);
        let x = smlawb(y, y, DOWN2_1);
        let mut out32 = s[0].wrapping_add(x);
        s[0] = in32.wrapping_add(x);
        let in32 = lshift(i32::from(input[2 * k + 1]), 10);
        let y = in32.wrapping_sub(s[1]);
        let x = smulwb(y, DOWN2_0);
        out32 = out32.wrapping_add(s[1]).wrapping_add(x);
        s[1] = in32.wrapping_add(x);
        out[k] = sat16(rshift_round(out32, 11)) as i16;
    }
}

/// `silk_resampler_private_AR2`.
fn resampler_private_ar2(s: &mut [i32], out_q8: &mut [i32], input: &[i16], a_q14: &[i16]) {
    for (out, &x) in out_q8.iter_mut().zip(input) {
        let mut out32 = s[0].wrapping_add(lshift(i32::from(x), 8));
        *out = out32;
        out32 = lshift(out32, 2);
        s[0] = smlawb(s[1], out32, i32::from(a_q14[0]));
        s[1] = smulwb(out32, i32::from(a_q14[1]));
    }
}

/// `silk_resampler_down2_3`.
pub(super) fn resampler_down2_3(s: &mut [i32; 6], out: &mut [i16], mut input: &[i16]) {
    const ORDER_FIR: usize = 4;
    const BATCH: usize = 10 * 48;
    let coefs = &RESAMPLER_2_3_COEFS_LQ;
    let mut buf = vec![0_i32; BATCH + ORDER_FIR];
    buf[..ORDER_FIR].copy_from_slice(&s[..ORDER_FIR]);
    let mut o = 0;
    let mut n_in;
    loop {
        n_in = input.len().min(BATCH);
        resampler_private_ar2(
            &mut s[ORDER_FIR..],
            &mut buf[ORDER_FIR..ORDER_FIR + n_in],
            &input[..n_in],
            coefs,
        );
        let mut p = 0;
        let mut counter = n_in as i32;
        while counter > 2 {
            let mut res_q6 = smulwb(buf[p], i32::from(coefs[2]));
            res_q6 = smlawb(res_q6, buf[p + 1], i32::from(coefs[3]));
            res_q6 = smlawb(res_q6, buf[p + 2], i32::from(coefs[5]));
            res_q6 = smlawb(res_q6, buf[p + 3], i32::from(coefs[4]));
            out[o] = sat16(rshift_round(res_q6, 6)) as i16;
            o += 1;
            let mut res_q6 = smulwb(buf[p + 1], i32::from(coefs[4]));
            res_q6 = smlawb(res_q6, buf[p + 2], i32::from(coefs[5]));
            res_q6 = smlawb(res_q6, buf[p + 3], i32::from(coefs[3]));
            res_q6 = smlawb(res_q6, buf[p + 4], i32::from(coefs[2]));
            out[o] = sat16(rshift_round(res_q6, 6)) as i16;
            o += 1;
            p += 3;
            counter -= 3;
        }
        input = &input[n_in..];
        if input.is_empty() {
            break;
        }
        buf.copy_within(n_in..n_in + ORDER_FIR, 0);
    }
    s[..ORDER_FIR].copy_from_slice(&buf[n_in..n_in + ORDER_FIR]);
}

#[inline]
fn add_sat16(a: i16, b: i16) -> i16 {
    sat16(i32::from(a) + i32::from(b)) as i16
}

type Stage3 = [i32; NB_STAGE3_LAGS];

fn stage3_tables(
    nb_subfr: usize,
    complexity: usize,
) -> (&'static [i8], &'static [i8], usize, usize) {
    if nb_subfr == MAX_NB_SUBFR {
        (
            &LAG_RANGE_STAGE3[complexity * 8..complexity * 8 + 8],
            &CB_LAGS_STAGE3[..],
            NB_CBK_SEARCHS_STAGE3[complexity] as usize,
            NB_CBKS_STAGE3_MAX,
        )
    } else {
        (
            &LAG_RANGE_STAGE3_10_MS[..],
            &CB_LAGS_STAGE3_10_MS[..],
            NB_CBKS_STAGE3_10MS,
            NB_CBKS_STAGE3_10MS,
        )
    }
}

/// `silk_P_Ana_calc_corr_st3`.
fn calc_corr_st3(
    out: &mut [Stage3],
    frame: &[i16],
    start_lag: i32,
    sf_length: usize,
    nb_subfr: usize,
    complexity: usize,
) {
    let (lag_range, lag_cb, nb_cbk_search, cbk_size) = stage3_tables(nb_subfr, complexity);
    let mut scratch = [0_i32; SCRATCH_SIZE];
    let mut xcorr = [0_i32; SCRATCH_SIZE];
    let mut target = sf_length << 2;
    for k in 0..nb_subfr {
        let lag_low = i32::from(lag_range[k * 2]);
        let lag_high = i32::from(lag_range[k * 2 + 1]);
        let basis = (target as i32 - start_lag - lag_high) as usize;
        pitch_xcorr(
            &frame[target..],
            &frame[basis..],
            &mut xcorr,
            sf_length,
            (lag_high - lag_low + 1) as usize,
        );
        let mut lag_counter = 0;
        for j in lag_low..=lag_high {
            scratch[lag_counter] = xcorr[(lag_high - j) as usize];
            lag_counter += 1;
        }
        let delta = lag_low;
        for i in 0..nb_cbk_search {
            let idx = (i32::from(lag_cb[k * cbk_size + i]) - delta) as usize;
            out[k * nb_cbk_search + i].copy_from_slice(&scratch[idx..idx + NB_STAGE3_LAGS]);
        }
        target += sf_length;
    }
}

/// `silk_P_Ana_calc_energy_st3`.
fn calc_energy_st3(
    out: &mut [Stage3],
    frame: &[i16],
    start_lag: i32,
    sf_length: usize,
    nb_subfr: usize,
    complexity: usize,
) {
    let (lag_range, lag_cb, nb_cbk_search, cbk_size) = stage3_tables(nb_subfr, complexity);
    let mut scratch = [0_i32; SCRATCH_SIZE];
    let mut target = sf_length << 2;
    for k in 0..nb_subfr {
        let mut lag_counter = 0;
        let basis = (target as i32 - (start_lag + i32::from(lag_range[k * 2]))) as usize;
        let b = |offset: isize| i32::from(frame[(basis as isize + offset) as usize]);
        let mut energy = inner_prod(&frame[basis..], &frame[basis..], sf_length);
        scratch[lag_counter] = energy;
        lag_counter += 1;
        let lag_diff = i32::from(lag_range[k * 2 + 1]) - i32::from(lag_range[k * 2]) + 1;
        for i in 1..lag_diff as isize {
            energy =
                energy.wrapping_sub(smulbb(b(sf_length as isize - i), b(sf_length as isize - i)));
            energy = energy.saturating_add(smulbb(b(-i), b(-i)));
            scratch[lag_counter] = energy;
            lag_counter += 1;
        }
        let delta = i32::from(lag_range[k * 2]);
        for i in 0..nb_cbk_search {
            let idx = (i32::from(lag_cb[k * cbk_size + i]) - delta) as usize;
            out[k * nb_cbk_search + i].copy_from_slice(&scratch[idx..idx + NB_STAGE3_LAGS]);
        }
        target += sf_length;
    }
}

/// `silk_pitch_analysis_core`: `Some` when voiced. `ltp_corr_q15` is the
/// normalized correlation, updated in place (input: previous frame's value).
pub(super) fn pitch_analysis_core(
    frame_unscaled: &[i16],
    ltp_corr_q15: &mut i32,
    prev_lag: i32,
    search_thres1_q16: i32,
    search_thres2_q13: i32,
    fs_khz: i32,
    complexity: usize,
    nb_subfr: usize,
) -> Option<PitchResult> {
    let unvoiced = |ltp_corr_q15: &mut i32| {
        *ltp_corr_q15 = 0;
        None
    };
    let fs = fs_khz as usize;
    let frame_length = (LTP_MEM_LENGTH_MS + nb_subfr * SUBFR_LENGTH_MS) * fs;
    let frame_length_4khz = (LTP_MEM_LENGTH_MS + nb_subfr * SUBFR_LENGTH_MS) * 4;
    let frame_length_8khz = (LTP_MEM_LENGTH_MS + nb_subfr * SUBFR_LENGTH_MS) * 8;
    let sf_length = SUBFR_LENGTH_MS * fs;
    let min_lag = MIN_LAG_MS * fs_khz;
    let max_lag = MAX_LAG_MS * fs_khz - 1;

    let (energy, mut shift) = sum_sqr_shift(&frame_unscaled[..frame_length]);
    shift += 3 - clz32(energy);
    let scaled: Vec<i16>;
    let frame: &[i16] = if shift > 0 {
        shift = (shift + 1) >> 1;
        scaled = frame_unscaled[..frame_length]
            .iter()
            .map(|&x| x >> shift)
            .collect();
        &scaled
    } else {
        &frame_unscaled[..frame_length]
    };

    let mut frame_8khz_buf = vec![0_i16; frame_length_8khz];
    let frame_8khz: &[i16] = match fs_khz {
        16 => {
            resampler_down2(&mut [0; 2], &mut frame_8khz_buf, frame);
            &frame_8khz_buf
        }
        12 => {
            resampler_down2_3(&mut [0; 6], &mut frame_8khz_buf, frame);
            &frame_8khz_buf
        }
        _ => frame,
    };
    let mut frame_4khz = vec![0_i16; frame_length_4khz];
    resampler_down2(
        &mut [0; 2],
        &mut frame_4khz,
        &frame_8khz[..frame_length_8khz],
    );
    for i in (1..frame_length_4khz).rev() {
        frame_4khz[i] = add_sat16(frame_4khz[i], frame_4khz[i - 1]);
    }

    // First stage, 4 kHz.
    let mut c = vec![0_i16; nb_subfr * CSTRIDE_8KHZ];
    let mut xcorr32 = vec![0_i32; (MAX_LAG_4KHZ - MIN_LAG_4KHZ + 1) as usize];
    let mut target = SF_LENGTH_4KHZ << 2;
    for k in 0..nb_subfr >> 1 {
        let mut basis = target - MIN_LAG_4KHZ as usize;
        pitch_xcorr(
            &frame_4khz[target..],
            &frame_4khz[target - MAX_LAG_4KHZ as usize..],
            &mut xcorr32,
            SF_LENGTH_8KHZ,
            (MAX_LAG_4KHZ - MIN_LAG_4KHZ + 1) as usize,
        );
        let cross_corr = xcorr32[(MAX_LAG_4KHZ - MIN_LAG_4KHZ) as usize];
        let mut normalizer =
            inner_prod(&frame_4khz[target..], &frame_4khz[target..], SF_LENGTH_8KHZ);
        normalizer = add32(
            normalizer,
            inner_prod(&frame_4khz[basis..], &frame_4khz[basis..], SF_LENGTH_8KHZ),
        );
        normalizer = add32(normalizer, smulbb(SF_LENGTH_8KHZ as i32, 4000));
        c[k * CSTRIDE_4KHZ] = div32_var_q(cross_corr, normalizer, 13 + 1) as i16;
        for d in MIN_LAG_4KHZ + 1..=MAX_LAG_4KHZ {
            basis -= 1;
            let cross_corr = xcorr32[(MAX_LAG_4KHZ - d) as usize];
            let b0 = i32::from(frame_4khz[basis]);
            let bl = i32::from(frame_4khz[basis + SF_LENGTH_8KHZ]);
            normalizer = add32(normalizer, smulbb(b0, b0) - smulbb(bl, bl));
            c[k * CSTRIDE_4KHZ + (d - MIN_LAG_4KHZ) as usize] =
                div32_var_q(cross_corr, normalizer, 13 + 1) as i16;
        }
        target += SF_LENGTH_8KHZ;
    }
    for i in (MIN_LAG_4KHZ..=MAX_LAG_4KHZ).rev() {
        let index = (i - MIN_LAG_4KHZ) as usize;
        let mut sum = if nb_subfr == MAX_NB_SUBFR {
            i32::from(c[index]) + i32::from(c[CSTRIDE_4KHZ + index])
        } else {
            lshift(i32::from(c[index]), 1)
        };
        sum = smlawb(sum, sum, lshift(-i, 4));
        c[index] = sum as i16;
    }

    let mut length_d_srch = 4 + ((complexity as i32) << 1);
    let mut d_srch = [0_i32; D_SRCH_LENGTH];
    let mut sort_idx = [0_usize; D_SRCH_LENGTH];
    insertion_sort_decreasing_int16(
        &mut c[..CSTRIDE_4KHZ],
        &mut sort_idx,
        length_d_srch as usize,
    );
    for i in 0..length_d_srch as usize {
        d_srch[i] = sort_idx[i] as i32;
    }
    let c_max = i32::from(c[0]);
    if c_max < fix_const(0.2, 14) {
        return unvoiced(ltp_corr_q15);
    }
    let threshold = smulwb(search_thres1_q16, c_max);
    for i in 0..length_d_srch as usize {
        if i32::from(c[i]) > threshold {
            d_srch[i] = lshift(d_srch[i] + MIN_LAG_4KHZ, 1);
        } else {
            length_d_srch = i as i32;
            break;
        }
    }

    let mut d_comp = [0_i16; D_COMP_STRIDE];
    for &d in &d_srch[..length_d_srch as usize] {
        d_comp[(d - D_COMP_MIN) as usize] = 1;
    }
    let dc = |i: i32| (i - D_COMP_MIN) as usize;
    for i in (MIN_LAG_8KHZ..D_COMP_MAX).rev() {
        d_comp[dc(i)] = d_comp[dc(i)]
            .wrapping_add(d_comp[dc(i - 1)])
            .wrapping_add(d_comp[dc(i - 2)]);
    }
    length_d_srch = 0;
    for i in MIN_LAG_8KHZ..=MAX_LAG_8KHZ {
        if d_comp[dc(i + 1)] > 0 {
            d_srch[length_d_srch as usize] = i;
            length_d_srch += 1;
        }
    }
    for i in (MIN_LAG_8KHZ..D_COMP_MAX).rev() {
        d_comp[dc(i)] = d_comp[dc(i)]
            .wrapping_add(d_comp[dc(i - 1)])
            .wrapping_add(d_comp[dc(i - 2)])
            .wrapping_add(d_comp[dc(i - 3)]);
    }
    let mut length_d_comp = 0;
    for i in MIN_LAG_8KHZ..D_COMP_MAX {
        if d_comp[dc(i)] > 0 {
            d_comp[length_d_comp] = (i - 2) as i16;
            length_d_comp += 1;
        }
    }

    // Second stage, 8 kHz.
    c.fill(0);
    let mut target = LTP_MEM_LENGTH_MS * 8;
    for k in 0..nb_subfr {
        let energy_target = add32(
            inner_prod(&frame_8khz[target..], &frame_8khz[target..], SF_LENGTH_8KHZ),
            1,
        );
        for &d in &d_comp[..length_d_comp] {
            let basis = target - d as usize;
            let cross_corr =
                inner_prod(&frame_8khz[target..], &frame_8khz[basis..], SF_LENGTH_8KHZ);
            let index = k * CSTRIDE_8KHZ + (i32::from(d) - (MIN_LAG_8KHZ - 2)) as usize;
            c[index] = if cross_corr > 0 {
                let energy_basis =
                    inner_prod(&frame_8khz[basis..], &frame_8khz[basis..], SF_LENGTH_8KHZ);
                div32_var_q(cross_corr, add32(energy_target, energy_basis), 13 + 1) as i16
            } else {
                0
            };
        }
        target += SF_LENGTH_8KHZ;
    }

    let mut cc_max = i32::MIN;
    let mut cc_max_b = i32::MIN;
    let mut cb_imax = 0_usize;
    let mut lag = -1_i32;
    let mut prev_lag = prev_lag;
    let prev_lag_log2_q7 = if prev_lag > 0 {
        if fs_khz == 12 {
            prev_lag = lshift(prev_lag, 1) / 3;
        } else if fs_khz == 16 {
            prev_lag >>= 1;
        }
        lin2log(prev_lag)
    } else {
        0
    };
    let (cbk_size, lag_cb, nb_cbk_search): (usize, &[i8], usize) = if nb_subfr == MAX_NB_SUBFR {
        (
            NB_CBKS_STAGE2_EXT,
            &CB_LAGS_STAGE2,
            if fs_khz == 8 && complexity > PE_MIN_COMPLEX {
                NB_CBKS_STAGE2_EXT
            } else {
                NB_CBKS_STAGE2
            },
        )
    } else {
        (
            NB_CBKS_STAGE2_10MS,
            &CB_LAGS_STAGE2_10_MS,
            NB_CBKS_STAGE2_10MS,
        )
    };
    let shortlag_bias = nb_subfr as i32 * fix_const_f32(0.2, 13);
    let prevlag_bias = nb_subfr as i32 * fix_const_f32(0.2, 13);
    let mut cc = [0_i32; NB_CBKS_STAGE2_EXT];
    for &d in &d_srch[..length_d_srch as usize] {
        for (j, value) in cc.iter_mut().enumerate().take(nb_cbk_search) {
            *value = 0;
            for i in 0..nb_subfr {
                let d_subfr = d + i32::from(lag_cb[i * cbk_size + j]);
                *value += i32::from(c[i * CSTRIDE_8KHZ + (d_subfr - (MIN_LAG_8KHZ - 2)) as usize]);
            }
        }
        let mut cc_max_new = i32::MIN;
        let mut cb_imax_new = 0;
        for (i, &value) in cc.iter().enumerate().take(nb_cbk_search) {
            if value > cc_max_new {
                cc_max_new = value;
                cb_imax_new = i;
            }
        }
        let lag_log2_q7 = lin2log(d);
        let mut cc_max_new_b = cc_max_new - (smulbb(shortlag_bias, lag_log2_q7) >> 7);
        if prev_lag > 0 {
            let mut delta = lag_log2_q7 - prev_lag_log2_q7;
            delta = smulbb(delta, delta) >> 7;
            let mut bias = smulbb(prevlag_bias, *ltp_corr_q15) >> 15;
            bias = mul(bias, delta) / (delta + fix_const(0.5, 7));
            cc_max_new_b -= bias;
        }
        if cc_max_new_b > cc_max_b
            && cc_max_new > smulbb(nb_subfr as i32, search_thres2_q13)
            && i32::from(CB_LAGS_STAGE2[cb_imax_new]) <= MIN_LAG_8KHZ
        {
            cc_max_b = cc_max_new_b;
            cc_max = cc_max_new;
            lag = d;
            cb_imax = cb_imax_new;
        }
    }
    if lag == -1 {
        return unvoiced(ltp_corr_q15);
    }
    *ltp_corr_q15 = lshift(cc_max / nb_subfr as i32, 2);

    let mut pitch = [0_i32; MAX_NB_SUBFR];
    if fs_khz > 8 {
        lag = if fs_khz == 12 {
            smulbb(lag, 3) >> 1
        } else {
            lshift(lag, 1)
        };
        lag = limit(lag, min_lag, max_lag);
        let start_lag = (lag - 2).max(min_lag);
        let end_lag = (lag + 2).min(max_lag);
        let mut lag_new = lag;
        cb_imax = 0;
        cc_max = i32::MIN;
        let (_, lag_cb3, nb_cbk_search3, cbk_size3) = stage3_tables(nb_subfr, complexity);
        let mut energies = vec![[0_i32; NB_STAGE3_LAGS]; nb_subfr * nb_cbk_search3];
        let mut cross_corrs = vec![[0_i32; NB_STAGE3_LAGS]; nb_subfr * nb_cbk_search3];
        calc_corr_st3(
            &mut cross_corrs,
            frame,
            start_lag,
            sf_length,
            nb_subfr,
            complexity,
        );
        calc_energy_st3(
            &mut energies,
            frame,
            start_lag,
            sf_length,
            nb_subfr,
            complexity,
        );
        let contour_bias_q15 = fix_const_f32(0.05, 15) / lag;
        let target = LTP_MEM_LENGTH_MS * fs;
        let energy_target = add32(
            inner_prod(&frame[target..], &frame[target..], nb_subfr * sf_length),
            1,
        );
        for (lag_counter, d) in (start_lag..=end_lag).enumerate() {
            for j in 0..nb_cbk_search3 {
                let mut cross_corr = 0_i32;
                let mut energy = energy_target;
                for k in 0..nb_subfr {
                    cross_corr =
                        add32(cross_corr, cross_corrs[k * nb_cbk_search3 + j][lag_counter]);
                    energy = add32(energy, energies[k * nb_cbk_search3 + j][lag_counter]);
                }
                let cc_max_new = if cross_corr > 0 {
                    let value = div32_var_q(cross_corr, energy, 13 + 1);
                    let diff = i32::from(i16::MAX) - mul(contour_bias_q15, j as i32);
                    smulwb(value, diff)
                } else {
                    0
                };
                if cc_max_new > cc_max && d + i32::from(CB_LAGS_STAGE3[j]) <= max_lag {
                    cc_max = cc_max_new;
                    lag_new = d;
                    cb_imax = j;
                }
            }
        }
        for (k, value) in pitch.iter_mut().enumerate().take(nb_subfr) {
            *value = limit(
                lag_new + i32::from(lag_cb3[k * cbk_size3 + cb_imax]),
                min_lag,
                MAX_LAG_MS * fs_khz,
            );
        }
        Some(PitchResult {
            pitch,
            lag_index: (lag_new - min_lag) as i16,
            contour_index: cb_imax as i8,
        })
    } else {
        for (k, value) in pitch.iter_mut().enumerate().take(nb_subfr) {
            *value = limit(
                lag + i32::from(lag_cb[k * cbk_size + cb_imax]),
                MIN_LAG_8KHZ,
                MAX_LAG_MS * 8,
            );
        }
        Some(PitchResult {
            pitch,
            lag_index: (lag - MIN_LAG_8KHZ) as i16,
            contour_index: cb_imax as i8,
        })
    }
}
