//! libopus SILK stereo prediction (`stereo_LR_to_MS.c`,
//! `stereo_find_predictor.c`, `stereo_quant_pred.c`, `stereo_encode_pred.c`).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use super::LA_SHAPE_MS;
use super::entropy::enc_icdf;
use super::macros::{
    abs, div32_var_q, fix_const, limit, lshift, rshift_round, sat16, smlabb, smlawb, smulbb,
    smulwb, sqrt_approx,
};
use super::sigproc::{inner_prod_aligned_scale, sum_sqr_shift};
use super::tables::{
    STEREO_ONLY_CODE_MID_I_CDF, STEREO_PRED_JOINT_I_CDF, STEREO_PRED_QUANT_Q13, UNIFORM3_I_CDF,
    UNIFORM5_I_CDF,
};

const STEREO_INTERP_LEN_MS: usize = 8;
const STEREO_QUANT_SUB_STEPS: i32 = 5;

/// `stereo_enc_state` (one frame per packet).
#[derive(Clone, Debug, Default)]
pub(super) struct StereoState {
    pred_prev_q13: [i16; 2],
    s_mid: [i16; 2],
    s_side: [i16; 2],
    mid_side_amp_q0: [i32; 4],
    smth_width_q14: i16,
    width_prev_q14: i16,
    silent_side_len: i16,
}

/// `silk_stereo_find_predictor`: returns `(pred_q13, ratio_q14)`.
fn find_predictor(
    x: &[i16],
    y: &[i16],
    mid_res_amp_q0: &mut [i32],
    length: usize,
    smooth_coef_q16: i32,
) -> (i32, i32) {
    let (mut nrgx, scale1) = sum_sqr_shift(&x[..length]);
    let (mut nrgy, scale2) = sum_sqr_shift(&y[..length]);
    let mut scale = scale1.max(scale2);
    scale += scale & 1;
    nrgy >>= scale - scale2;
    nrgx >>= scale - scale1;
    nrgx = nrgx.max(1);
    let corr = inner_prod_aligned_scale(x, y, scale, length);
    let pred_q13 = limit(div32_var_q(corr, nrgx, 13), -(1 << 14), 1 << 14);
    let pred2_q10 = smulwb(pred_q13, pred_q13);
    let smooth_coef_q16 = smooth_coef_q16.max(abs(pred2_q10));
    scale >>= 1;
    mid_res_amp_q0[0] = smlawb(
        mid_res_amp_q0[0],
        lshift(sqrt_approx(nrgx), scale) - mid_res_amp_q0[0],
        smooth_coef_q16,
    );
    nrgy = nrgy.wrapping_sub(lshift(smulwb(corr, pred_q13), 3 + 1));
    nrgy = nrgy.wrapping_add(lshift(smulwb(nrgx, pred2_q10), 6));
    mid_res_amp_q0[1] = smlawb(
        mid_res_amp_q0[1],
        lshift(sqrt_approx(nrgy), scale) - mid_res_amp_q0[1],
        smooth_coef_q16,
    );
    let ratio_q14 = limit(
        div32_var_q(mid_res_amp_q0[1], mid_res_amp_q0[0].max(1), 14),
        0,
        32767,
    );
    (pred_q13, ratio_q14)
}

/// `silk_stereo_quant_pred`.
fn quant_pred(pred_q13: &mut [i32; 2], ix: &mut [[i8; 3]; 2]) {
    let mut quant_pred_q13 = 0;
    for n in 0..2 {
        let mut err_min_q13 = i32::MAX;
        'search: for i in 0..STEREO_PRED_QUANT_Q13.len() - 1 {
            let low_q13 = i32::from(STEREO_PRED_QUANT_Q13[i]);
            let step_q13 = smulwb(
                i32::from(STEREO_PRED_QUANT_Q13[i + 1]) - low_q13,
                fix_const(0.5 / f64::from(STEREO_QUANT_SUB_STEPS), 16),
            );
            for j in 0..STEREO_QUANT_SUB_STEPS {
                let lvl_q13 = smlabb(low_q13, step_q13, 2 * j + 1);
                let err_q13 = abs(pred_q13[n] - lvl_q13);
                if err_q13 < err_min_q13 {
                    err_min_q13 = err_q13;
                    quant_pred_q13 = lvl_q13;
                    ix[n][0] = i as i8;
                    ix[n][1] = j as i8;
                } else {
                    break 'search;
                }
            }
        }
        ix[n][2] = ix[n][0] / 3;
        ix[n][0] -= ix[n][2] * 3;
        pred_q13[n] = quant_pred_q13;
    }
    pred_q13[0] -= pred_q13[1];
}

/// `silk_stereo_encode_pred`.
pub(super) fn encode_pred(enc: &mut crate::range::RangeEncoder, ix: [[i8; 3]; 2]) {
    let n = 5 * ix[0][2] + ix[1][2];
    enc_icdf(enc, n as usize, &STEREO_PRED_JOINT_I_CDF);
    for row in &ix {
        enc_icdf(enc, row[0] as usize, &UNIFORM3_I_CDF);
        enc_icdf(enc, row[1] as usize, &UNIFORM5_I_CDF);
    }
}

/// `silk_stereo_encode_mid_only`.
pub(super) fn encode_mid_only(enc: &mut crate::range::RangeEncoder, mid_only: bool) {
    enc_icdf(enc, usize::from(mid_only), &STEREO_ONLY_CODE_MID_I_CDF);
}

/// Output of [`StereoState::lr_to_ms`].
pub(super) struct MidSide {
    pub ix: [[i8; 3]; 2],
    pub mid_only: bool,
    pub rates_bps: [i32; 2],
}

impl StereoState {
    /// The smoothed stereo width (`smth_width_Q14`).
    pub(super) const fn smth_width_q14(&self) -> i16 {
        self.smth_width_q14
    }

    /// Reset for a mono-to-stereo transition (`silk_Encode`).
    pub(super) const fn reset_for_stereo(&mut self) {
        self.pred_prev_q13 = [0; 2];
        self.s_side = [0; 2];
        self.mid_side_amp_q0 = [0, 1, 0, 1];
        self.width_prev_q14 = 0;
        self.smth_width_q14 = 1 << 14;
    }

    /// Mono buffering: the two-sample history in front of the mid signal.
    pub(super) fn buffer_mono(&mut self, input_buf: &mut [i16], frame_length: usize) {
        input_buf[..2].copy_from_slice(&self.s_mid);
        self.s_mid
            .copy_from_slice(&input_buf[frame_length..frame_length + 2]);
    }

    /// `silk_stereo_LR_to_MS`: `x1`/`x2` are the channels' `inputBuf`s
    /// (left/right from index 2); `x1` becomes mid from index 0 and `x2`
    /// side from index 1. `silent` marks digital-silence input;
    /// `force_stereo` codes both channels at full width (native deviation).
    pub(super) fn lr_to_ms(
        &mut self,
        x1: &mut [i16],
        x2: &mut [i16],
        total_rate_bps: i32,
        prev_speech_act_q8: i32,
        to_mono: bool,
        silent: bool,
        force_stereo: bool,
        fs_khz: usize,
        frame_length: usize,
    ) -> MidSide {
        let mut side = vec![0_i16; frame_length + 2];
        for n in 0..frame_length + 2 {
            let sum = i32::from(x1[n]) + i32::from(x2[n]);
            let diff = i32::from(x1[n]) - i32::from(x2[n]);
            x1[n] = rshift_round(sum, 1) as i16;
            side[n] = sat16(rshift_round(diff, 1)) as i16;
        }
        let mid = x1;
        mid[..2].copy_from_slice(&self.s_mid);
        side[..2].copy_from_slice(&self.s_side);
        self.s_mid
            .copy_from_slice(&mid[frame_length..frame_length + 2]);
        self.s_side
            .copy_from_slice(&side[frame_length..frame_length + 2]);

        let mut lp_mid = vec![0_i16; frame_length];
        let mut hp_mid = vec![0_i16; frame_length];
        let mut lp_side = vec![0_i16; frame_length];
        let mut hp_side = vec![0_i16; frame_length];
        for n in 0..frame_length {
            let sum = rshift_round(
                (i32::from(mid[n]) + i32::from(mid[n + 2]))
                    .wrapping_add(lshift(i32::from(mid[n + 1]), 1)),
                2,
            );
            lp_mid[n] = sum as i16;
            hp_mid[n] = (i32::from(mid[n + 1]) - sum) as i16;
            let sum = rshift_round(
                (i32::from(side[n]) + i32::from(side[n + 2]))
                    .wrapping_add(lshift(i32::from(side[n + 1]), 1)),
                2,
            );
            lp_side[n] = sum as i16;
            hp_side[n] = (i32::from(side[n + 1]) - sum) as i16;
        }

        let is_10ms = frame_length == 10 * fs_khz;
        let mut smooth_coef_q16 = if is_10ms {
            fix_const(0.01 / 2.0, 16)
        } else {
            fix_const(0.01, 16)
        };
        smooth_coef_q16 = smulwb(
            smulbb(prev_speech_act_q8, prev_speech_act_q8),
            smooth_coef_q16,
        );
        let (pred0, lp_ratio_q14) = find_predictor(
            &lp_mid,
            &lp_side,
            &mut self.mid_side_amp_q0[0..2],
            frame_length,
            smooth_coef_q16,
        );
        let (pred1, hp_ratio_q14) = find_predictor(
            &hp_mid,
            &hp_side,
            &mut self.mid_side_amp_q0[2..4],
            frame_length,
            smooth_coef_q16,
        );
        let mut pred_q13 = [pred0, pred1];
        let frac_q16 = smlabb(hp_ratio_q14, lp_ratio_q14, 3).min(1 << 16);

        let mut total_rate_bps = total_rate_bps - if is_10ms { 1200 } else { 600 };
        if total_rate_bps < 1 {
            total_rate_bps = 1;
        }
        let min_mid_rate_bps = smlabb(2000, fs_khz as i32, 600);
        let frac_3_q16 = 3 * frac_q16;
        let mut rates = [0_i32; 2];
        rates[0] = div32_var_q(total_rate_bps, fix_const(13.0, 16) + frac_3_q16, 16 + 3);
        let mut width_q14;
        if rates[0] < min_mid_rate_bps && !force_stereo {
            rates[0] = min_mid_rate_bps;
            rates[1] = total_rate_bps - rates[0];
            width_q14 = div32_var_q(
                lshift(rates[1], 1) - min_mid_rate_bps,
                smulwb((1 << 16) + frac_3_q16, min_mid_rate_bps),
                14 + 2,
            );
            width_q14 = limit(width_q14, 0, 1 << 14);
        } else {
            rates[1] = total_rate_bps - rates[0];
            width_q14 = 1 << 14;
        }
        self.smth_width_q14 = smlawb(
            i32::from(self.smth_width_q14),
            width_q14 - i32::from(self.smth_width_q14),
            smooth_coef_q16,
        ) as i16;

        let mut ix = [[0_i8; 3]; 2];
        let mut mid_only = false;
        let smth = i32::from(self.smth_width_q14);
        if silent {
            // Native deviation: digital silence codes only the mid channel at
            // once (libopus waits out its side hangover, whose decoded side
            // noise doubles the silence floor to two LSBs).
            pred_q13 = [0; 2];
            quant_pred(&mut pred_q13, &mut ix);
            width_q14 = 0;
            rates = [total_rate_bps, 0];
            mid_only = true;
        } else if force_stereo {
            // Native deviation: the full-width candidate the layout ranking
            // weighs against libopus's mono stream.
            quant_pred(&mut pred_q13, &mut ix);
            width_q14 = 1 << 14;
        } else if to_mono {
            width_q14 = 0;
            pred_q13 = [0; 2];
            quant_pred(&mut pred_q13, &mut ix);
        } else if self.width_prev_q14 == 0
            && (8 * total_rate_bps < 13 * min_mid_rate_bps
                || smulwb(frac_q16, smth) < fix_const(0.05, 14))
        {
            pred_q13[0] = smulbb(smth, pred_q13[0]) >> 14;
            pred_q13[1] = smulbb(smth, pred_q13[1]) >> 14;
            quant_pred(&mut pred_q13, &mut ix);
            width_q14 = 0;
            pred_q13 = [0; 2];
            rates = [total_rate_bps, 0];
            mid_only = true;
        } else if self.width_prev_q14 != 0
            && (8 * total_rate_bps < 11 * min_mid_rate_bps
                || smulwb(frac_q16, smth) < fix_const(0.02, 14))
        {
            pred_q13[0] = smulbb(smth, pred_q13[0]) >> 14;
            pred_q13[1] = smulbb(smth, pred_q13[1]) >> 14;
            quant_pred(&mut pred_q13, &mut ix);
            width_q14 = 0;
            pred_q13 = [0; 2];
        } else if smth > fix_const(0.95, 14) {
            quant_pred(&mut pred_q13, &mut ix);
            width_q14 = 1 << 14;
        } else {
            pred_q13[0] = smulbb(smth, pred_q13[0]) >> 14;
            pred_q13[1] = smulbb(smth, pred_q13[1]) >> 14;
            quant_pred(&mut pred_q13, &mut ix);
            width_q14 = smth;
        }

        if mid_only && silent {
            self.silent_side_len = 10000;
        } else if mid_only {
            self.silent_side_len = (i32::from(self.silent_side_len)
                + (frame_length - STEREO_INTERP_LEN_MS * fs_khz) as i32)
                as i16;
            if (i32::from(self.silent_side_len)) < (LA_SHAPE_MS * fs_khz) as i32 {
                mid_only = false;
            } else {
                self.silent_side_len = 10000;
            }
        } else {
            self.silent_side_len = 0;
        }
        if !mid_only && rates[1] < 1 {
            rates[1] = 1;
            rates[0] = (total_rate_bps - rates[1]).max(1);
        }

        let interp_len = STEREO_INTERP_LEN_MS * fs_khz;
        let mut pred0_q13 = -i32::from(self.pred_prev_q13[0]);
        let mut pred1_q13 = -i32::from(self.pred_prev_q13[1]);
        let mut w_q24 = lshift(i32::from(self.width_prev_q14), 10);
        let denom_q16 = (1 << 16) / interp_len as i32;
        let delta0_q13 = -rshift_round(
            smulbb(pred_q13[0] - i32::from(self.pred_prev_q13[0]), denom_q16),
            16,
        );
        let delta1_q13 = -rshift_round(
            smulbb(pred_q13[1] - i32::from(self.pred_prev_q13[1]), denom_q16),
            16,
        );
        let deltaw_q24 = lshift(
            smulwb(width_q14 - i32::from(self.width_prev_q14), denom_q16),
            10,
        );
        for n in 0..frame_length {
            if n < interp_len {
                pred0_q13 += delta0_q13;
                pred1_q13 += delta1_q13;
                w_q24 += deltaw_q24;
            } else if n == interp_len {
                pred0_q13 = -pred_q13[0];
                pred1_q13 = -pred_q13[1];
                w_q24 = lshift(width_q14, 10);
            }
            let mut sum = lshift(
                (i32::from(mid[n]) + i32::from(mid[n + 2]))
                    .wrapping_add(lshift(i32::from(mid[n + 1]), 1)),
                9,
            );
            sum = smlawb(smulwb(w_q24, i32::from(side[n + 1])), sum, pred0_q13);
            sum = smlawb(sum, lshift(i32::from(mid[n + 1]), 11), pred1_q13);
            x2[n + 1] = sat16(rshift_round(sum, 8)) as i16;
        }
        self.pred_prev_q13 = [pred_q13[0] as i16, pred_q13[1] as i16];
        self.width_prev_q14 = width_q14 as i16;
        MidSide {
            ix,
            mid_only,
            rates_bps: rates,
        }
    }
}
