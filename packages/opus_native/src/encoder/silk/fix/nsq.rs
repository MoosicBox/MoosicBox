//! libopus SILK delayed-decision noise shaping quantizer (`NSQ_del_dec.c`,
//! `NSQ.h`).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::similar_names
)]

use super::macros::{
    div32_var_q, inverse32_var_q, limit, lshift, rand, rshift_round, sat16, smlabb, smlawb, smlawt,
    smulbb, smulwb, smulww,
};
use super::sigproc::lpc_analysis_filter;
use super::tables::QUANTIZATION_OFFSETS_Q10;
use super::{
    LTP_ORDER, MAX_FRAME_LENGTH, MAX_LPC_ORDER, MAX_NB_SUBFR, MAX_SHAPE_LPC_ORDER,
    MAX_SUB_FRAME_LENGTH, SideInfoIndices, TYPE_VOICED,
};

pub(super) const NSQ_LPC_BUF_LENGTH: usize = MAX_LPC_ORDER;
const DECISION_DELAY: usize = 40;
const HARM_SHAPE_FIR_TAPS: usize = 3;
const QUANT_LEVEL_ADJUST_Q10: i32 = 80;

/// `silk_nsq_state`.
#[derive(Clone, Debug)]
pub(super) struct NsqState {
    pub xq: [i16; 2 * MAX_FRAME_LENGTH],
    pub s_ltp_shp_q14: [i32; 2 * MAX_FRAME_LENGTH],
    pub s_lpc_q14: [i32; MAX_SUB_FRAME_LENGTH + NSQ_LPC_BUF_LENGTH],
    pub s_ar2_q14: [i32; MAX_SHAPE_LPC_ORDER],
    pub s_lf_ar_shp_q14: i32,
    pub s_diff_shp_q14: i32,
    pub lag_prev: i32,
    pub s_ltp_buf_idx: usize,
    pub s_ltp_shp_buf_idx: usize,
    pub prev_gain_q16: i32,
    pub rewhite_flag: bool,
}

impl Default for NsqState {
    fn default() -> Self {
        Self {
            xq: [0; 2 * MAX_FRAME_LENGTH],
            s_ltp_shp_q14: [0; 2 * MAX_FRAME_LENGTH],
            s_lpc_q14: [0; MAX_SUB_FRAME_LENGTH + NSQ_LPC_BUF_LENGTH],
            s_ar2_q14: [0; MAX_SHAPE_LPC_ORDER],
            s_lf_ar_shp_q14: 0,
            s_diff_shp_q14: 0,
            lag_prev: 0,
            s_ltp_buf_idx: 0,
            s_ltp_shp_buf_idx: 0,
            prev_gain_q16: 0,
            rewhite_flag: false,
        }
    }
}

// `NSQ_del_dec_struct` as one word array: the winner copy moves a suffix
// starting at the current sample's word, exactly as libopus's memcpy does.
const DD_SLPC: usize = 0;
const DD_RAND: usize = DD_SLPC + MAX_SUB_FRAME_LENGTH + NSQ_LPC_BUF_LENGTH;
const DD_Q: usize = DD_RAND + DECISION_DELAY;
const DD_XQ: usize = DD_Q + DECISION_DELAY;
const DD_PRED: usize = DD_XQ + DECISION_DELAY;
const DD_SHAPE: usize = DD_PRED + DECISION_DELAY;
const DD_SAR2: usize = DD_SHAPE + DECISION_DELAY;
const DD_LF_AR: usize = DD_SAR2 + MAX_SHAPE_LPC_ORDER;
const DD_DIFF: usize = DD_LF_AR + 1;
const DD_SEED: usize = DD_DIFF + 1;
const DD_SEED_INIT: usize = DD_SEED + 1;
const DD_RD: usize = DD_SEED_INIT + 1;
const DD_WORDS: usize = DD_RD + 1;

type DelDec = [i32; DD_WORDS];

#[derive(Clone, Copy, Default)]
struct SampleState {
    q_q10: i32,
    rd_q10: i32,
    xq_q14: i32,
    lf_ar_q14: i32,
    diff_q14: i32,
    s_ltp_shp_q14: i32,
    lpc_exc_q14: i32,
}

/// Static parameters of one quantization call.
pub(super) struct NsqConfig {
    pub ltp_mem_length: usize,
    pub frame_length: usize,
    pub subfr_length: usize,
    pub nb_subfr: usize,
    pub shaping_lpc_order: usize,
    pub predict_lpc_order: usize,
    pub warping_q16: i32,
    pub n_states: usize,
}

/// Per-frame quantizer inputs (`silk_encoder_control_FIX` fields).
pub(super) struct NsqInputs<'a> {
    pub pred_coef_q12: &'a [[i16; MAX_LPC_ORDER]; 2],
    pub ltp_coef_q14: &'a [i16],
    pub ar_q13: &'a [i16],
    pub harm_shape_gain_q14: &'a [i32; MAX_NB_SUBFR],
    pub tilt_q14: &'a [i32; MAX_NB_SUBFR],
    pub lf_shp_q14: &'a [i32; MAX_NB_SUBFR],
    pub gains_q16: &'a [i32; MAX_NB_SUBFR],
    pub pitch_l: &'a [i32; MAX_NB_SUBFR],
    pub lambda_q10: i32,
    pub ltp_scale_q14: i32,
}

#[inline]
fn short_prediction(buf: &[i32], pos: usize, coef: &[i16], order: usize) -> i32 {
    let mut out = (order >> 1) as i32;
    for j in 0..order {
        out = smlawb(out, buf[pos - j], i32::from(coef[j]));
    }
    out
}

impl NsqState {
    /// `silk_NSQ_del_dec_c`.
    pub(super) fn quantize_del_dec(
        &mut self,
        cfg: &NsqConfig,
        indices: &mut SideInfoIndices,
        x16: &[i16],
        pulses: &mut [i8],
        inputs: &NsqInputs<'_>,
    ) {
        let n_states = cfg.n_states;
        let mut lag = self.lag_prev;
        let mut del_dec = vec![[0_i32; DD_WORDS]; n_states];
        for (k, dd) in del_dec.iter_mut().enumerate() {
            dd[DD_SEED] = (k as i32 + i32::from(indices.seed)) & 3;
            dd[DD_SEED_INIT] = dd[DD_SEED];
            dd[DD_RD] = 0;
            dd[DD_LF_AR] = self.s_lf_ar_shp_q14;
            dd[DD_DIFF] = self.s_diff_shp_q14;
            dd[DD_SHAPE] = self.s_ltp_shp_q14[cfg.ltp_mem_length - 1];
            dd[DD_SLPC..DD_SLPC + NSQ_LPC_BUF_LENGTH]
                .copy_from_slice(&self.s_lpc_q14[..NSQ_LPC_BUF_LENGTH]);
            dd[DD_SAR2..DD_SAR2 + MAX_SHAPE_LPC_ORDER].copy_from_slice(&self.s_ar2_q14);
        }
        let offset_q10 = i32::from(
            QUANTIZATION_OFFSETS_Q10
                [(indices.signal_type >> 1) as usize * 2 + indices.quant_offset_type as usize],
        );
        let mut smpl_buf_idx = 0_usize;
        let mut decision_delay = DECISION_DELAY.min(cfg.subfr_length) as i32;
        if indices.signal_type == TYPE_VOICED {
            for &pitch in &inputs.pitch_l[..cfg.nb_subfr] {
                decision_delay = decision_delay.min(pitch - LTP_ORDER as i32 / 2 - 1);
            }
        } else if lag > 0 {
            decision_delay = decision_delay.min(lag - LTP_ORDER as i32 / 2 - 1);
        }
        let decision_delay = decision_delay as usize;
        let lsf_interpolation = indices.nlsf_interp_coef_q2 != 4;

        let buf_len = cfg.ltp_mem_length + cfg.frame_length;
        let mut s_ltp_q15 = vec![0_i32; buf_len];
        let mut s_ltp = vec![0_i16; buf_len];
        let mut x_sc_q10 = vec![0_i32; cfg.subfr_length];
        let mut delayed_gain_q10 = [0_i32; DECISION_DELAY];
        let xq_base = cfg.ltp_mem_length;
        self.s_ltp_shp_buf_idx = cfg.ltp_mem_length;
        self.s_ltp_buf_idx = cfg.ltp_mem_length;
        let mut subfr = 0;
        for k in 0..cfg.nb_subfr {
            let a_q12 = &inputs.pred_coef_q12[(k >> 1) | usize::from(!lsf_interpolation)];
            let b_q14 = &inputs.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER];
            let ar_shp_q13 = &inputs.ar_q13[k * MAX_SHAPE_LPC_ORDER..(k + 1) * MAX_SHAPE_LPC_ORDER];
            let mut harm_packed = inputs.harm_shape_gain_q14[k] >> 2;
            harm_packed |= lshift(inputs.harm_shape_gain_q14[k] >> 1, 16);
            self.rewhite_flag = false;
            let p0 = k * cfg.subfr_length;
            if indices.signal_type == TYPE_VOICED {
                lag = inputs.pitch_l[k];
                if k & (3 - (usize::from(lsf_interpolation) << 1)) == 0 {
                    if k == 2 {
                        let mut rd_min = del_dec[0][DD_RD];
                        let mut winner = 0;
                        for (i, dd) in del_dec.iter().enumerate().skip(1) {
                            if dd[DD_RD] < rd_min {
                                rd_min = dd[DD_RD];
                                winner = i;
                            }
                        }
                        for (i, dd) in del_dec.iter_mut().enumerate() {
                            if i != winner {
                                dd[DD_RD] = dd[DD_RD].wrapping_add(i32::MAX >> 4);
                            }
                        }
                        let dd = &del_dec[winner];
                        let mut last = smpl_buf_idx + decision_delay;
                        for i in 0..decision_delay {
                            last = (last + DECISION_DELAY - 1) % DECISION_DELAY;
                            pulses[p0 + i - decision_delay] =
                                rshift_round(dd[DD_Q + last], 10) as i8;
                            self.xq[xq_base + p0 + i - decision_delay] = sat16(rshift_round(
                                smulww(dd[DD_XQ + last], inputs.gains_q16[1]),
                                14,
                            ))
                                as i16;
                            self.s_ltp_shp_q14[self.s_ltp_shp_buf_idx - decision_delay + i] =
                                dd[DD_SHAPE + last];
                        }
                        subfr = 0;
                    }
                    let start_idx =
                        cfg.ltp_mem_length - lag as usize - cfg.predict_lpc_order - LTP_ORDER / 2;
                    lpc_analysis_filter(
                        &mut s_ltp[start_idx..],
                        &self.xq[start_idx + k * cfg.subfr_length..],
                        &a_q12[..cfg.predict_lpc_order],
                        cfg.ltp_mem_length - start_idx,
                        cfg.predict_lpc_order,
                    );
                    self.s_ltp_buf_idx = cfg.ltp_mem_length;
                    self.rewhite_flag = true;
                }
            }
            self.scale_states(
                cfg,
                &mut del_dec,
                &x16[p0..p0 + cfg.subfr_length],
                &mut x_sc_q10,
                &s_ltp,
                &mut s_ltp_q15,
                k,
                inputs,
                indices.signal_type,
                decision_delay,
            );
            self.quantizer_del_dec(
                cfg,
                &mut del_dec,
                indices.signal_type,
                &x_sc_q10,
                pulses,
                p0,
                xq_base + p0,
                &mut s_ltp_q15,
                &mut delayed_gain_q10,
                a_q12,
                b_q14,
                ar_shp_q13,
                lag,
                harm_packed,
                inputs.tilt_q14[k],
                inputs.lf_shp_q14[k],
                inputs.gains_q16[k],
                inputs.lambda_q10,
                offset_q10,
                subfr,
                &mut smpl_buf_idx,
                decision_delay,
            );
            subfr += 1;
        }

        let mut rd_min = del_dec[0][DD_RD];
        let mut winner = 0;
        for (k, dd) in del_dec.iter().enumerate().skip(1) {
            if dd[DD_RD] < rd_min {
                rd_min = dd[DD_RD];
                winner = k;
            }
        }
        let dd = &del_dec[winner];
        indices.seed = dd[DD_SEED_INIT] as i8;
        let mut last = smpl_buf_idx + decision_delay;
        let gain_q10 = inputs.gains_q16[cfg.nb_subfr - 1] >> 6;
        let end = cfg.nb_subfr * cfg.subfr_length;
        for i in 0..decision_delay {
            last = (last + DECISION_DELAY - 1) % DECISION_DELAY;
            pulses[end + i - decision_delay] = rshift_round(dd[DD_Q + last], 10) as i8;
            self.xq[xq_base + end + i - decision_delay] =
                sat16(rshift_round(smulww(dd[DD_XQ + last], gain_q10), 8)) as i16;
            self.s_ltp_shp_q14[self.s_ltp_shp_buf_idx - decision_delay + i] = dd[DD_SHAPE + last];
        }
        self.s_lpc_q14[..NSQ_LPC_BUF_LENGTH].copy_from_slice(
            &dd[DD_SLPC + cfg.subfr_length..DD_SLPC + cfg.subfr_length + NSQ_LPC_BUF_LENGTH],
        );
        self.s_ar2_q14
            .copy_from_slice(&dd[DD_SAR2..DD_SAR2 + MAX_SHAPE_LPC_ORDER]);
        self.s_lf_ar_shp_q14 = dd[DD_LF_AR];
        self.s_diff_shp_q14 = dd[DD_DIFF];
        self.lag_prev = inputs.pitch_l[cfg.nb_subfr - 1];
        self.xq
            .copy_within(cfg.frame_length..cfg.frame_length + cfg.ltp_mem_length, 0);
        self.s_ltp_shp_q14
            .copy_within(cfg.frame_length..cfg.frame_length + cfg.ltp_mem_length, 0);
    }

    /// `silk_noise_shape_quantizer_del_dec`.
    fn quantizer_del_dec(
        &mut self,
        cfg: &NsqConfig,
        del_dec: &mut [DelDec],
        signal_type: i8,
        x_q10: &[i32],
        pulses: &mut [i8],
        pulses_off: usize,
        xq_off: usize,
        s_ltp_q15: &mut [i32],
        delayed_gain_q10: &mut [i32; DECISION_DELAY],
        a_q12: &[i16],
        b_q14: &[i16],
        ar_shp_q13: &[i16],
        lag: i32,
        harm_packed: i32,
        tilt_q14: i32,
        lf_shp_q14: i32,
        gain_q16: i32,
        lambda_q10: i32,
        offset_q10: i32,
        subfr: usize,
        smpl_buf_idx: &mut usize,
        decision_delay: usize,
    ) {
        let n_states = cfg.n_states;
        let shaping_order = cfg.shaping_lpc_order;
        let warping_q16 = cfg.warping_q16;
        let mut sample_state = vec![[SampleState::default(); 2]; n_states];
        let mut shp_lag =
            (self.s_ltp_shp_buf_idx as i32 - lag + HARM_SHAPE_FIR_TAPS as i32 / 2) as isize;
        let mut pred_lag = (self.s_ltp_buf_idx as i32 - lag + LTP_ORDER as i32 / 2) as isize;
        let gain_q10 = gain_q16 >> 6;
        for i in 0..cfg.subfr_length {
            let ltp_pred_q14 = if signal_type == TYPE_VOICED {
                let p = |o: isize| s_ltp_q15[(pred_lag + o) as usize];
                let mut value = 2;
                value = smlawb(value, p(0), i32::from(b_q14[0]));
                value = smlawb(value, p(-1), i32::from(b_q14[1]));
                value = smlawb(value, p(-2), i32::from(b_q14[2]));
                value = smlawb(value, p(-3), i32::from(b_q14[3]));
                value = smlawb(value, p(-4), i32::from(b_q14[4]));
                pred_lag += 1;
                lshift(value, 1)
            } else {
                0
            };
            let n_ltp_q14 = if lag > 0 {
                let s = |o: isize| self.s_ltp_shp_q14[(shp_lag + o) as usize];
                let mut value = smulwb(s(0).saturating_add(s(-2)), harm_packed);
                value = smlawt(value, s(-1), harm_packed);
                shp_lag += 1;
                ltp_pred_q14.wrapping_sub(lshift(value, 2))
            } else {
                0
            };

            for (dd, ss) in del_dec.iter_mut().zip(sample_state.iter_mut()) {
                dd[DD_SEED] = rand(dd[DD_SEED]);
                let lpc_pred_q14 = lshift(
                    short_prediction(
                        dd,
                        DD_SLPC + NSQ_LPC_BUF_LENGTH - 1 + i,
                        a_q12,
                        cfg.predict_lpc_order,
                    ),
                    4,
                );
                let mut tmp2 = smlawb(dd[DD_DIFF], dd[DD_SAR2], warping_q16);
                let mut tmp1 = smlawb(dd[DD_SAR2], dd[DD_SAR2 + 1].wrapping_sub(tmp2), warping_q16);
                dd[DD_SAR2] = tmp2;
                let mut n_ar_q14 = (shaping_order >> 1) as i32;
                n_ar_q14 = smlawb(n_ar_q14, tmp2, i32::from(ar_shp_q13[0]));
                let mut j = 2;
                while j < shaping_order {
                    tmp2 = smlawb(
                        dd[DD_SAR2 + j - 1],
                        dd[DD_SAR2 + j].wrapping_sub(tmp1),
                        warping_q16,
                    );
                    dd[DD_SAR2 + j - 1] = tmp1;
                    n_ar_q14 = smlawb(n_ar_q14, tmp1, i32::from(ar_shp_q13[j - 1]));
                    tmp1 = smlawb(
                        dd[DD_SAR2 + j],
                        dd[DD_SAR2 + j + 1].wrapping_sub(tmp2),
                        warping_q16,
                    );
                    dd[DD_SAR2 + j] = tmp2;
                    n_ar_q14 = smlawb(n_ar_q14, tmp2, i32::from(ar_shp_q13[j]));
                    j += 2;
                }
                dd[DD_SAR2 + shaping_order - 1] = tmp1;
                n_ar_q14 = smlawb(n_ar_q14, tmp1, i32::from(ar_shp_q13[shaping_order - 1]));
                n_ar_q14 = lshift(n_ar_q14, 1);
                n_ar_q14 = smlawb(n_ar_q14, dd[DD_LF_AR], tilt_q14);
                n_ar_q14 = lshift(n_ar_q14, 2);

                let mut n_lf_q14 = smulwb(dd[DD_SHAPE + *smpl_buf_idx], lf_shp_q14);
                n_lf_q14 = smlawt(n_lf_q14, dd[DD_LF_AR], lf_shp_q14);
                n_lf_q14 = lshift(n_lf_q14, 2);

                let tmp1 = n_ar_q14.saturating_add(n_lf_q14);
                let tmp2 = n_ltp_q14.wrapping_add(lpc_pred_q14);
                let tmp1 = rshift_round(tmp2.saturating_sub(tmp1), 4);
                let mut r_q10 = x_q10[i].wrapping_sub(tmp1);
                if dd[DD_SEED] < 0 {
                    r_q10 = r_q10.wrapping_neg();
                }
                r_q10 = limit(r_q10, -(31 << 10), 30 << 10);

                let mut q1_q10 = r_q10 - offset_q10;
                let q1_q0 = if lambda_q10 > 2048 {
                    let rdo_offset = lambda_q10 / 2 - 512;
                    if q1_q10 > rdo_offset {
                        (q1_q10 - rdo_offset) >> 10
                    } else if q1_q10 < -rdo_offset {
                        (q1_q10 + rdo_offset) >> 10
                    } else if q1_q10 < 0 {
                        -1
                    } else {
                        0
                    }
                } else {
                    q1_q10 >> 10
                };
                let (q2_q10, mut rd1_q10, mut rd2_q10);
                if q1_q0 > 0 {
                    q1_q10 = lshift(q1_q0, 10) - QUANT_LEVEL_ADJUST_Q10 + offset_q10;
                    q2_q10 = q1_q10 + 1024;
                    rd1_q10 = smulbb(q1_q10, lambda_q10);
                    rd2_q10 = smulbb(q2_q10, lambda_q10);
                } else if q1_q0 == 0 {
                    q1_q10 = offset_q10;
                    q2_q10 = q1_q10 + 1024 - QUANT_LEVEL_ADJUST_Q10;
                    rd1_q10 = smulbb(q1_q10, lambda_q10);
                    rd2_q10 = smulbb(q2_q10, lambda_q10);
                } else if q1_q0 == -1 {
                    q2_q10 = offset_q10;
                    q1_q10 = q2_q10 - (1024 - QUANT_LEVEL_ADJUST_Q10);
                    rd1_q10 = smulbb(-q1_q10, lambda_q10);
                    rd2_q10 = smulbb(q2_q10, lambda_q10);
                } else {
                    q1_q10 = lshift(q1_q0, 10) + QUANT_LEVEL_ADJUST_Q10 + offset_q10;
                    q2_q10 = q1_q10 + 1024;
                    rd1_q10 = smulbb(-q1_q10, lambda_q10);
                    rd2_q10 = smulbb(-q2_q10, lambda_q10);
                }
                let rr_q10 = r_q10 - q1_q10;
                rd1_q10 = smlabb(rd1_q10, rr_q10, rr_q10) >> 10;
                let rr_q10 = r_q10 - q2_q10;
                rd2_q10 = smlabb(rd2_q10, rr_q10, rr_q10) >> 10;

                let rd = dd[DD_RD];
                if rd1_q10 < rd2_q10 {
                    ss[0].rd_q10 = rd.wrapping_add(rd1_q10);
                    ss[1].rd_q10 = rd.wrapping_add(rd2_q10);
                    ss[0].q_q10 = q1_q10;
                    ss[1].q_q10 = q2_q10;
                } else {
                    ss[0].rd_q10 = rd.wrapping_add(rd2_q10);
                    ss[1].rd_q10 = rd.wrapping_add(rd1_q10);
                    ss[0].q_q10 = q2_q10;
                    ss[1].q_q10 = q1_q10;
                }
                for state in ss.iter_mut() {
                    let mut exc_q14 = lshift(state.q_q10, 4);
                    if dd[DD_SEED] < 0 {
                        exc_q14 = exc_q14.wrapping_neg();
                    }
                    let lpc_exc_q14 = exc_q14.wrapping_add(ltp_pred_q14);
                    let xq_q14 = lpc_exc_q14.wrapping_add(lpc_pred_q14);
                    state.diff_q14 = xq_q14.wrapping_sub(lshift(x_q10[i], 4));
                    let s_lf_ar_shp_q14 = state.diff_q14.wrapping_sub(n_ar_q14);
                    state.s_ltp_shp_q14 = s_lf_ar_shp_q14.saturating_sub(n_lf_q14);
                    state.lf_ar_q14 = s_lf_ar_shp_q14;
                    state.lpc_exc_q14 = lpc_exc_q14;
                    state.xq_q14 = xq_q14;
                }
            }

            *smpl_buf_idx = (*smpl_buf_idx + DECISION_DELAY - 1) % DECISION_DELAY;
            let last = (*smpl_buf_idx + decision_delay) % DECISION_DELAY;
            let mut rd_min = sample_state[0][0].rd_q10;
            let mut winner = 0;
            for (k, ss) in sample_state.iter().enumerate().skip(1) {
                if ss[0].rd_q10 < rd_min {
                    rd_min = ss[0].rd_q10;
                    winner = k;
                }
            }
            let winner_rand_state = del_dec[winner][DD_RAND + last];
            for (dd, ss) in del_dec.iter().zip(sample_state.iter_mut()) {
                if dd[DD_RAND + last] != winner_rand_state {
                    ss[0].rd_q10 = ss[0].rd_q10.wrapping_add(i32::MAX >> 4);
                    ss[1].rd_q10 = ss[1].rd_q10.wrapping_add(i32::MAX >> 4);
                }
            }
            let mut rd_max = sample_state[0][0].rd_q10;
            let mut rd_min = sample_state[0][1].rd_q10;
            let mut rd_max_ind = 0;
            let mut rd_min_ind = 0;
            for (k, ss) in sample_state.iter().enumerate().skip(1) {
                if ss[0].rd_q10 > rd_max {
                    rd_max = ss[0].rd_q10;
                    rd_max_ind = k;
                }
                if ss[1].rd_q10 < rd_min {
                    rd_min = ss[1].rd_q10;
                    rd_min_ind = k;
                }
            }
            if rd_min < rd_max {
                let source = del_dec[rd_min_ind];
                del_dec[rd_max_ind][i..].copy_from_slice(&source[i..]);
                sample_state[rd_max_ind][0] = sample_state[rd_min_ind][1];
            }

            let dd = &del_dec[winner];
            if subfr > 0 || i >= decision_delay {
                pulses[pulses_off + i - decision_delay] = rshift_round(dd[DD_Q + last], 10) as i8;
                self.xq[xq_off + i - decision_delay] = sat16(rshift_round(
                    smulww(dd[DD_XQ + last], delayed_gain_q10[last]),
                    8,
                )) as i16;
                self.s_ltp_shp_q14[self.s_ltp_shp_buf_idx - decision_delay] = dd[DD_SHAPE + last];
                s_ltp_q15[self.s_ltp_buf_idx - decision_delay] = dd[DD_PRED + last];
            }
            self.s_ltp_shp_buf_idx += 1;
            self.s_ltp_buf_idx += 1;

            for (dd, ss) in del_dec.iter_mut().zip(sample_state.iter()) {
                let ss = &ss[0];
                dd[DD_LF_AR] = ss.lf_ar_q14;
                dd[DD_DIFF] = ss.diff_q14;
                dd[DD_SLPC + NSQ_LPC_BUF_LENGTH + i] = ss.xq_q14;
                dd[DD_XQ + *smpl_buf_idx] = ss.xq_q14;
                dd[DD_Q + *smpl_buf_idx] = ss.q_q10;
                dd[DD_PRED + *smpl_buf_idx] = lshift(ss.lpc_exc_q14, 1);
                dd[DD_SHAPE + *smpl_buf_idx] = ss.s_ltp_shp_q14;
                dd[DD_SEED] = dd[DD_SEED].wrapping_add(rshift_round(ss.q_q10, 10));
                dd[DD_RAND + *smpl_buf_idx] = dd[DD_SEED];
                dd[DD_RD] = ss.rd_q10;
            }
            delayed_gain_q10[*smpl_buf_idx] = gain_q10;
        }
        let length = cfg.subfr_length;
        for dd in del_dec.iter_mut() {
            dd.copy_within(
                DD_SLPC + length..DD_SLPC + length + NSQ_LPC_BUF_LENGTH,
                DD_SLPC,
            );
        }
    }

    /// `silk_nsq_del_dec_scale_states`.
    fn scale_states(
        &mut self,
        cfg: &NsqConfig,
        del_dec: &mut [DelDec],
        x16: &[i16],
        x_sc_q10: &mut [i32],
        s_ltp: &[i16],
        s_ltp_q15: &mut [i32],
        subfr: usize,
        inputs: &NsqInputs<'_>,
        signal_type: i8,
        decision_delay: usize,
    ) {
        let lag = inputs.pitch_l[subfr] as usize;
        let gain = inputs.gains_q16[subfr];
        let mut inv_gain_q31 = inverse32_var_q(gain.max(1), 47);
        let inv_gain_q26 = rshift_round(inv_gain_q31, 5);
        for (out, &x) in x_sc_q10.iter_mut().zip(x16) {
            *out = smulww(i32::from(x), inv_gain_q26);
        }
        if self.rewhite_flag {
            if subfr == 0 {
                inv_gain_q31 = lshift(smulwb(inv_gain_q31, inputs.ltp_scale_q14), 2);
            }
            for i in self.s_ltp_buf_idx - lag - LTP_ORDER / 2..self.s_ltp_buf_idx {
                s_ltp_q15[i] = smulwb(inv_gain_q31, i32::from(s_ltp[i]));
            }
        }
        if gain != self.prev_gain_q16 {
            let gain_adj_q16 = div32_var_q(self.prev_gain_q16, gain, 16);
            for i in self.s_ltp_shp_buf_idx - cfg.ltp_mem_length..self.s_ltp_shp_buf_idx {
                self.s_ltp_shp_q14[i] = smulww(gain_adj_q16, self.s_ltp_shp_q14[i]);
            }
            if signal_type == TYPE_VOICED && !self.rewhite_flag {
                for i in
                    self.s_ltp_buf_idx - lag - LTP_ORDER / 2..self.s_ltp_buf_idx - decision_delay
                {
                    s_ltp_q15[i] = smulww(gain_adj_q16, s_ltp_q15[i]);
                }
            }
            for dd in del_dec.iter_mut() {
                dd[DD_LF_AR] = smulww(gain_adj_q16, dd[DD_LF_AR]);
                dd[DD_DIFF] = smulww(gain_adj_q16, dd[DD_DIFF]);
                for value in &mut dd[DD_SLPC..DD_SLPC + NSQ_LPC_BUF_LENGTH] {
                    *value = smulww(gain_adj_q16, *value);
                }
                for value in &mut dd[DD_SAR2..DD_SAR2 + MAX_SHAPE_LPC_ORDER] {
                    *value = smulww(gain_adj_q16, *value);
                }
                for i in 0..DECISION_DELAY {
                    dd[DD_PRED + i] = smulww(gain_adj_q16, dd[DD_PRED + i]);
                    dd[DD_SHAPE + i] = smulww(gain_adj_q16, dd[DD_SHAPE + i]);
                }
            }
            self.prev_gain_q16 = gain;
        }
    }
}
