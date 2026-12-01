//! libopus SILK prediction coefficients: `fixed/find_pred_coefs_FIX.c`,
//! `fixed/find_LTP_FIX.c`, `fixed/corrMatrix_FIX.c`, `quant_LTP_gains.c`,
//! `VQ_WMat_EC.c`, `fixed/LTP_scale_ctrl_FIX.c`,
//! `fixed/LTP_analysis_filter_FIX.c` and `fixed/residual_energy_FIX.c`.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]

use super::macros::{
    add_pos_sat32, clz32, div32_var_q, fix_const, fix_const_f32, lin2log, log2lin, lshift,
    lshift64, mla, rshift_round, sat16, smlabb, smlawb, smmul, smulbb, smulwb, smulww,
};
use super::sigproc::{inner_prod, lpc_analysis_filter, scale_copy_vector16, sum_sqr_shift};
use super::tables::{
    LTP_GAIN_BITS_Q5_0, LTP_GAIN_BITS_Q5_1, LTP_GAIN_BITS_Q5_2, LTP_GAIN_VQ_0, LTP_GAIN_VQ_0_GAIN,
    LTP_GAIN_VQ_1, LTP_GAIN_VQ_1_GAIN, LTP_GAIN_VQ_2, LTP_GAIN_VQ_2_GAIN, LTPSCALES_TABLE_Q14,
};
use super::{
    ChannelEncoder, CondCoding, EncoderControl, LTP_ORDER, MAX_LPC_ORDER, MAX_NB_SUBFR, TYPE_VOICED,
};

pub(super) const LTP_VQ_Q7: [&[i8]; 3] = [&LTP_GAIN_VQ_0, &LTP_GAIN_VQ_1, &LTP_GAIN_VQ_2];
const LTP_VQ_GAIN_Q7: [&[u8]; 3] = [
    &LTP_GAIN_VQ_0_GAIN,
    &LTP_GAIN_VQ_1_GAIN,
    &LTP_GAIN_VQ_2_GAIN,
];
const LTP_GAIN_BITS_Q5: [&[u8]; 3] = [
    &LTP_GAIN_BITS_Q5_0,
    &LTP_GAIN_BITS_Q5_1,
    &LTP_GAIN_BITS_Q5_2,
];
const LTP_VQ_SIZES: [usize; 3] = [8, 16, 32];

/// `silk_corrVector_FIX`: `x` holds `L + order - 1` samples.
fn corr_vector(x: &[i16], t: &[i16], l: usize, order: usize, xt: &mut [i32], rshifts: i32) {
    for lag in 0..order {
        let ptr1 = &x[order - 1 - lag..];
        xt[lag] = if rshifts > 0 {
            let mut sum = 0_i32;
            for i in 0..l {
                sum = sum.wrapping_add(smulbb(i32::from(ptr1[i]), i32::from(t[i])) >> rshifts);
            }
            sum
        } else {
            inner_prod(ptr1, t, l)
        };
    }
}

/// `silk_corrMatrix_FIX`: returns `(nrg, rshifts)`.
fn corr_matrix(x: &[i16], l: usize, order: usize, xx: &mut [i32]) -> (i32, i32) {
    let (nrg, rshifts) = sum_sqr_shift(&x[..l + order - 1]);
    let mut energy = nrg;
    for &value in &x[..order - 1] {
        energy = energy.wrapping_sub(smulbb(i32::from(value), i32::from(value)) >> rshifts);
    }
    xx[0] = energy;
    let base1 = order - 1;
    let p1 = |i: isize| i32::from(x[(base1 as isize + i) as usize]);
    for j in 1..order {
        let j = j as isize;
        energy = energy.wrapping_sub(smulbb(p1(l as isize - j), p1(l as isize - j)) >> rshifts);
        energy = energy.wrapping_add(smulbb(p1(-j), p1(-j)) >> rshifts);
        xx[j as usize * order + j as usize] = energy;
    }
    let mut base2 = order - 2;
    for lag in 1..order {
        let p2 = |i: isize| i32::from(x[(base2 as isize + i) as usize]);
        if rshifts > 0 {
            energy = 0;
            for i in 0..l as isize {
                energy = energy.wrapping_add(smulbb(p1(i), p2(i)) >> rshifts);
            }
        } else {
            energy = inner_prod(&x[base1..], &x[base2..], l);
        }
        xx[lag * order] = energy;
        xx[lag] = energy;
        for j in 1..order - lag {
            let js = j as isize;
            if rshifts > 0 {
                energy = energy
                    .wrapping_sub(smulbb(p1(l as isize - js), p2(l as isize - js)) >> rshifts);
                energy = energy.wrapping_add(smulbb(p1(-js), p2(-js)) >> rshifts);
            } else {
                energy = energy.wrapping_sub(smulbb(p1(l as isize - js), p2(l as isize - js)));
                energy = smlabb(energy, p1(-js), p2(-js));
            }
            xx[(lag + j) * order + j] = energy;
            xx[j * order + lag + j] = energy;
        }
        // C steps `ptr2` one past the start after the last lag; the value is unused.
        base2 = base2.wrapping_sub(1);
    }
    (nrg, rshifts)
}

/// `silk_find_LTP_FIX`: `r` is the residual and `r_off` the first subframe.
fn find_ltp(
    xx_ltp_q17: &mut [i32],
    x_xltp_q17: &mut [i32],
    r: &[i16],
    r_off: usize,
    lag: &[i32],
    subfr_length: usize,
    nb_subfr: usize,
) {
    let mut r_ptr = r_off;
    for k in 0..nb_subfr {
        let lag_ptr = r_ptr - (lag[k] as usize + LTP_ORDER / 2);
        let (mut xx, xx_shifts) = sum_sqr_shift(&r[r_ptr..r_ptr + subfr_length + LTP_ORDER]);
        let xxm = &mut xx_ltp_q17[k * LTP_ORDER * LTP_ORDER..(k + 1) * LTP_ORDER * LTP_ORDER];
        let (mut nrg, big_xx_shifts) = corr_matrix(&r[lag_ptr..], subfr_length, LTP_ORDER, xxm);
        let extra_shifts = xx_shifts - big_xx_shifts;
        let x_x_shifts = match extra_shifts.cmp(&0) {
            std::cmp::Ordering::Greater => {
                for value in xxm.iter_mut() {
                    *value >>= extra_shifts;
                }
                nrg >>= extra_shifts;
                xx_shifts
            }
            std::cmp::Ordering::Less => {
                xx >>= -extra_shifts;
                big_xx_shifts
            }
            std::cmp::Ordering::Equal => xx_shifts,
        };
        let xv = &mut x_xltp_q17[k * LTP_ORDER..(k + 1) * LTP_ORDER];
        corr_vector(
            &r[lag_ptr..],
            &r[r_ptr..],
            subfr_length,
            LTP_ORDER,
            xv,
            x_x_shifts,
        );
        let temp = smlawb(1, nrg, fix_const_f32(0.03, 16)).max(xx);
        for value in xxm.iter_mut() {
            *value = (lshift64(i64::from(*value), 17) / i64::from(temp)) as i32;
        }
        for value in xv.iter_mut() {
            *value = (lshift64(i64::from(*value), 17) / i64::from(temp)) as i32;
        }
        r_ptr += subfr_length;
    }
}

/// `silk_VQ_WMat_EC_c`: returns `(ind, res_nrg_q15, rate_dist_q8, gain_q7)`.
fn vq_wmat_ec(
    xx: &[i32],
    x_x: &[i32],
    cb_q7: &[i8],
    cb_gain_q7: &[u8],
    cl_q5: &[u8],
    subfr_len: usize,
    max_gain_q7: i32,
    l: usize,
) -> (i8, i32, i32, i32) {
    let mut neg = [0_i32; 5];
    for i in 0..5 {
        neg[i] = lshift(x_x[i], 7).wrapping_neg();
    }
    let mut rate_dist_q8 = i32::MAX;
    let mut res_nrg_q15 = i32::MAX;
    let mut ind = 0_i8;
    let mut gain_q7 = 0;
    for k in 0..l {
        let row = &cb_q7[k * LTP_ORDER..];
        let r = |i: usize| i32::from(row[i]);
        let gain_tmp_q7 = i32::from(cb_gain_q7[k]);
        let mut sum1_q15 = fix_const(1.001, 15);
        let penalty = lshift((gain_tmp_q7 - max_gain_q7).max(0), 11);
        let mut sum2 = mla(neg[0], xx[1], r(1));
        sum2 = mla(sum2, xx[2], r(2));
        sum2 = mla(sum2, xx[3], r(3));
        sum2 = mla(sum2, xx[4], r(4));
        sum2 = lshift(sum2, 1);
        sum2 = mla(sum2, xx[0], r(0));
        sum1_q15 = smlawb(sum1_q15, sum2, r(0));
        sum2 = mla(neg[1], xx[7], r(2));
        sum2 = mla(sum2, xx[8], r(3));
        sum2 = mla(sum2, xx[9], r(4));
        sum2 = lshift(sum2, 1);
        sum2 = mla(sum2, xx[6], r(1));
        sum1_q15 = smlawb(sum1_q15, sum2, r(1));
        sum2 = mla(neg[2], xx[13], r(3));
        sum2 = mla(sum2, xx[14], r(4));
        sum2 = lshift(sum2, 1);
        sum2 = mla(sum2, xx[12], r(2));
        sum1_q15 = smlawb(sum1_q15, sum2, r(2));
        sum2 = mla(neg[3], xx[19], r(4));
        sum2 = lshift(sum2, 1);
        sum2 = mla(sum2, xx[18], r(3));
        sum1_q15 = smlawb(sum1_q15, sum2, r(3));
        sum2 = lshift(neg[4], 1);
        sum2 = mla(sum2, xx[24], r(4));
        sum1_q15 = smlawb(sum1_q15, sum2, r(4));
        if sum1_q15 >= 0 {
            let bits_res_q8 = smulbb(
                subfr_len as i32,
                lin2log(sum1_q15.wrapping_add(penalty)) - (15 << 7),
            );
            let bits_tot_q8 = bits_res_q8.wrapping_add(lshift(i32::from(cl_q5[k]), 3 - 1));
            if bits_tot_q8 <= rate_dist_q8 {
                rate_dist_q8 = bits_tot_q8;
                res_nrg_q15 = sum1_q15.wrapping_add(penalty);
                ind = k as i8;
                gain_q7 = gain_tmp_q7;
            }
        }
    }
    (ind, res_nrg_q15, rate_dist_q8, gain_q7)
}

/// `silk_quant_LTP_gains`: returns `(periodicity_index, pred_gain_db_q7)`.
fn quant_ltp_gains(
    b_q14: &mut [i16],
    cbk_index: &mut [i8],
    sum_log_gain_q7: &mut i32,
    xx_q17: &[i32],
    x_x_q17: &[i32],
    subfr_len: usize,
    nb_subfr: usize,
) -> (i8, i32) {
    let mut min_rate_dist_q7 = i32::MAX;
    let mut best_sum_log_gain_q7 = 0;
    let mut periodicity_index = 0_i8;
    let mut res_nrg_q15 = 0_i32;
    let mut temp_idx = [0_i8; MAX_NB_SUBFR];
    for k in 0..3 {
        let gain_safety = fix_const(0.4, 7);
        let mut res_nrg = 0_i32;
        let mut rate_dist_q7 = 0_i32;
        let mut sum_log_gain_tmp_q7 = *sum_log_gain_q7;
        for j in 0..nb_subfr {
            let max_gain_q7 = log2lin(
                (fix_const(f64::from(250.0_f32) / 6.0, 7) - sum_log_gain_tmp_q7)
                    + fix_const(7.0, 7),
            ) - gain_safety;
            let (idx, res_nrg_subfr, rate_dist_subfr, gain_q7) = vq_wmat_ec(
                &xx_q17[j * LTP_ORDER * LTP_ORDER..],
                &x_x_q17[j * LTP_ORDER..],
                LTP_VQ_Q7[k],
                LTP_VQ_GAIN_Q7[k],
                LTP_GAIN_BITS_Q5[k],
                subfr_len,
                max_gain_q7,
                LTP_VQ_SIZES[k],
            );
            temp_idx[j] = idx;
            res_nrg = add_pos_sat32(res_nrg, res_nrg_subfr);
            rate_dist_q7 = add_pos_sat32(rate_dist_q7, rate_dist_subfr);
            sum_log_gain_tmp_q7 =
                (sum_log_gain_tmp_q7 + lin2log(gain_safety + gain_q7) - fix_const(7.0, 7)).max(0);
        }
        if rate_dist_q7 <= min_rate_dist_q7 {
            min_rate_dist_q7 = rate_dist_q7;
            periodicity_index = k as i8;
            cbk_index[..nb_subfr].copy_from_slice(&temp_idx[..nb_subfr]);
            best_sum_log_gain_q7 = sum_log_gain_tmp_q7;
        }
        res_nrg_q15 = res_nrg;
    }
    let cbk = LTP_VQ_Q7[periodicity_index as usize];
    for j in 0..nb_subfr {
        for k in 0..LTP_ORDER {
            b_q14[j * LTP_ORDER + k] =
                lshift(i32::from(cbk[cbk_index[j] as usize * LTP_ORDER + k]), 7) as i16;
        }
    }
    res_nrg_q15 >>= if nb_subfr == 2 { 1 } else { 2 };
    *sum_log_gain_q7 = best_sum_log_gain_q7;
    (
        periodicity_index,
        smulbb(-3, lin2log(res_nrg_q15) - (15 << 7)),
    )
}

/// `silk_LTP_analysis_filter_FIX`: `x` holds the signal and `x_off` the first
/// subframe's first pre-sample.
fn ltp_analysis_filter(
    ltp_res: &mut [i16],
    x: &[i16],
    x_off: usize,
    ltp_coef_q14: &[i16],
    pitch_l: &[i32],
    inv_gains_q16: &[i32],
    subfr_length: usize,
    nb_subfr: usize,
    pre_length: usize,
) {
    let mut x_ptr = x_off;
    let mut res_ptr = 0;
    for k in 0..nb_subfr {
        let mut x_lag = x_ptr - pitch_l[k] as usize;
        let b = &ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER];
        for i in 0..subfr_length + pre_length {
            let xl = |offset: isize| i32::from(x[(x_lag as isize + offset) as usize]);
            let mut ltp_est = smulbb(xl(2), i32::from(b[0]));
            ltp_est = smlabb(ltp_est, xl(1), i32::from(b[1]));
            ltp_est = smlabb(ltp_est, xl(0), i32::from(b[2]));
            ltp_est = smlabb(ltp_est, xl(-1), i32::from(b[3]));
            ltp_est = smlabb(ltp_est, xl(-2), i32::from(b[4]));
            ltp_est = rshift_round(ltp_est, 14);
            let value = sat16(i32::from(x[x_ptr + i]) - ltp_est);
            ltp_res[res_ptr + i] = smulwb(inv_gains_q16[k], value) as i16;
            x_lag += 1;
        }
        res_ptr += subfr_length + pre_length;
        x_ptr += subfr_length;
    }
}

/// `silk_residual_energy_FIX`.
fn residual_energy(
    nrgs: &mut [i32; MAX_NB_SUBFR],
    nrgs_q: &mut [i32; MAX_NB_SUBFR],
    x: &[i16],
    a_q12: &[[i16; MAX_LPC_ORDER]; 2],
    gains: &[i32],
    subfr_length: usize,
    nb_subfr: usize,
    lpc_order: usize,
) {
    let offset = lpc_order + subfr_length;
    let half = MAX_NB_SUBFR >> 1;
    let mut lpc_res = vec![0_i16; half * offset];
    let mut x_ptr = 0;
    for i in 0..nb_subfr >> 1 {
        lpc_analysis_filter(
            &mut lpc_res,
            &x[x_ptr..],
            &a_q12[i][..lpc_order],
            half * offset,
            lpc_order,
        );
        let mut res_ptr = lpc_order;
        for j in 0..half {
            let (nrg, rshift) = sum_sqr_shift(&lpc_res[res_ptr..res_ptr + subfr_length]);
            nrgs[i * half + j] = nrg;
            nrgs_q[i * half + j] = -rshift;
            res_ptr += offset;
        }
        x_ptr += half * offset;
    }
    for i in 0..nb_subfr {
        let lz1 = clz32(nrgs[i]) - 1;
        let lz2 = clz32(gains[i]) - 1;
        let mut tmp32 = lshift(gains[i], lz2);
        tmp32 = smmul(tmp32, tmp32);
        nrgs[i] = smmul(tmp32, lshift(nrgs[i], lz1));
        nrgs_q[i] += lz1 + 2 * lz2 - 32 - 32;
    }
}

impl ChannelEncoder {
    /// `silk_LTP_scale_ctrl_FIX`.
    fn ltp_scale_ctrl(&mut self, ctrl: &mut EncoderControl, cond_coding: CondCoding) {
        if cond_coding == CondCoding::Independently {
            let mut round_loss = self.packet_loss_perc * self.n_frames_per_packet as i32;
            if self.lbrr_flag {
                round_loss = 2 + smulbb(round_loss, round_loss) / 100;
            }
            let gain = smulbb(ctrl.ltp_red_cod_gain_q7, round_loss);
            self.indices.ltp_scale_index =
                i8::from(gain > log2lin(128 * 7 + 2900 - self.snr_db_q7))
                    + i8::from(gain > log2lin(128 * 7 + 3900 - self.snr_db_q7));
        } else {
            self.indices.ltp_scale_index = 0;
        }
        ctrl.ltp_scale_q14 = i32::from(LTPSCALES_TABLE_Q14[self.indices.ltp_scale_index as usize]);
    }

    /// `silk_find_pred_coefs_FIX`: `res_pitch`/`x` are the pitch residual and
    /// input buffers with `frame` the offset of the coded frame in both.
    pub(super) fn find_pred_coefs(
        &mut self,
        ctrl: &mut EncoderControl,
        res_pitch: &[i16],
        res_frame: usize,
        x: &[i16],
        frame: usize,
        cond_coding: CondCoding,
    ) {
        let nb_subfr = self.nb_subfr;
        let order = self.predict_lpc_order;
        let subfr_length = self.subfr_length;
        let mut inv_gains_q16 = [0_i32; MAX_NB_SUBFR];
        let mut local_gains = [0_i32; MAX_NB_SUBFR];
        let mut min_gain_q16 = i32::MAX >> 6;
        for &gain in &ctrl.gains_q16[..nb_subfr] {
            min_gain_q16 = min_gain_q16.min(gain);
        }
        for i in 0..nb_subfr {
            inv_gains_q16[i] = div32_var_q(min_gain_q16, ctrl.gains_q16[i], 16 - 2).max(100);
            local_gains[i] = (1 << 16) / inv_gains_q16[i];
        }
        let mut lpc_in_pre = vec![0_i16; nb_subfr * order + self.frame_length];
        if self.indices.signal_type == TYPE_VOICED {
            let mut x_xltp_q17 = [0_i32; MAX_NB_SUBFR * LTP_ORDER];
            let mut xx_ltp_q17 = [0_i32; MAX_NB_SUBFR * LTP_ORDER * LTP_ORDER];
            find_ltp(
                &mut xx_ltp_q17,
                &mut x_xltp_q17,
                res_pitch,
                res_frame,
                &ctrl.pitch_l,
                subfr_length,
                nb_subfr,
            );
            let (per_index, pred_gain) = quant_ltp_gains(
                &mut ctrl.ltp_coef_q14,
                &mut self.indices.ltp_index,
                &mut self.sum_log_gain_q7,
                &xx_ltp_q17,
                &x_xltp_q17,
                subfr_length,
                nb_subfr,
            );
            self.indices.per_index = per_index;
            ctrl.ltp_red_cod_gain_q7 = pred_gain;
            self.ltp_scale_ctrl(ctrl, cond_coding);
            ltp_analysis_filter(
                &mut lpc_in_pre,
                x,
                frame - order,
                &ctrl.ltp_coef_q14,
                &ctrl.pitch_l,
                &inv_gains_q16,
                subfr_length,
                nb_subfr,
                order,
            );
        } else {
            let mut x_ptr = frame - order;
            let mut pre_ptr = 0;
            for &inv_gain in &inv_gains_q16[..nb_subfr] {
                scale_copy_vector16(
                    &mut lpc_in_pre[pre_ptr..pre_ptr + subfr_length + order],
                    &x[x_ptr..x_ptr + subfr_length + order],
                    inv_gain,
                );
                pre_ptr += subfr_length + order;
                x_ptr += subfr_length;
            }
            ctrl.ltp_coef_q14[..nb_subfr * LTP_ORDER].fill(0);
            ctrl.ltp_red_cod_gain_q7 = 0;
            self.sum_log_gain_q7 = 0;
            ctrl.ltp_scale_q14 = 0;
        }

        let min_inv_gain_q30 = if self.first_frame_after_reset {
            fix_const_f32(1.0 / 1e2, 30)
        } else {
            let gain = log2lin(smlawb(
                16 << 7,
                ctrl.ltp_red_cod_gain_q7,
                fix_const(1.0 / 3.0, 16),
            ));
            div32_var_q(
                gain,
                smulww(
                    10000,
                    smlawb(
                        fix_const(0.25, 18),
                        fix_const(0.75, 18),
                        ctrl.coding_quality_q14,
                    ),
                ),
                14,
            )
        };
        let mut nlsf_q15 = [0_i16; MAX_LPC_ORDER];
        self.find_lpc(&mut nlsf_q15, &lpc_in_pre, min_inv_gain_q30);
        self.process_nlsfs(&mut ctrl.pred_coef_q12, &mut nlsf_q15);
        residual_energy(
            &mut ctrl.res_nrg,
            &mut ctrl.res_nrg_q,
            &lpc_in_pre,
            &ctrl.pred_coef_q12,
            &local_gains,
            subfr_length,
            nb_subfr,
            order,
        );
        self.prev_nlsfq_q15 = nlsf_q15;
    }
}
