//! libopus SILK noise shaping analysis (`fixed/noise_shape_analysis_FIX.c`,
//! `fixed/warped_autocorrelation_FIX.c`).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)]

use super::macros::{
    abs, add_pos_sat32, clz64, div32_var_q, fix_const, fix_const_f32, inverse32_var_q, limit,
    lin2log, log2lin, lshift, lshift_sat32, lshift64, mul, rshift_round, sat16, sigm_q15, smlabb,
    smlawb, smlaww, smulbb, smull, smulwb, smulww, sqrt_approx,
};
use super::sigproc::{apply_sine_window, autocorr, bwexpander_32, k2a_q16, schur64, sum_sqr_shift};
use super::{ChannelEncoder, EncoderControl, MAX_NB_SUBFR, MAX_SHAPE_LPC_ORDER, TYPE_VOICED};

const QC: i32 = 10;
const QS: i32 = 13;

/// `silk_warped_autocorrelation_FIX_c`: returns the scale.
fn warped_autocorrelation(corr: &mut [i32], input: &[i16], warping_q16: i32, order: usize) -> i32 {
    let mut state = [0_i32; MAX_SHAPE_LPC_ORDER + 1];
    let mut corr_qc = [0_i64; MAX_SHAPE_LPC_ORDER + 1];
    for &x in input {
        let mut tmp1 = lshift(i32::from(x), QS);
        let mut i = 0;
        while i < order {
            let tmp2 = smlawb(state[i], state[i + 1].wrapping_sub(tmp1), warping_q16);
            state[i] = tmp1;
            corr_qc[i] += smull(tmp1, state[0]) >> (2 * QS - QC);
            tmp1 = smlawb(state[i + 1], state[i + 2].wrapping_sub(tmp2), warping_q16);
            state[i + 1] = tmp2;
            corr_qc[i + 1] += smull(tmp2, state[0]) >> (2 * QS - QC);
            i += 2;
        }
        state[order] = tmp1;
        corr_qc[order] += smull(tmp1, state[0]) >> (2 * QS - QC);
    }
    let lsh = limit(clz64(corr_qc[0]) - 35, -12 - QC, 30 - QC);
    for i in 0..=order {
        corr[i] = if lsh >= 0 {
            lshift64(corr_qc[i], lsh) as i32
        } else {
            (corr_qc[i] >> -lsh) as i32
        };
    }
    -(QC + lsh)
}

fn warped_gain(coefs_q24: &[i32], lambda_q16: i32, order: usize) -> i32 {
    let lambda_q16 = -lambda_q16;
    let mut gain_q24 = coefs_q24[order - 1];
    for i in (0..order - 1).rev() {
        gain_q24 = smlawb(coefs_q24[i], gain_q24, lambda_q16);
    }
    gain_q24 = smlawb(1 << 24, gain_q24, -lambda_q16);
    inverse32_var_q(gain_q24, 40)
}

fn limit_warped_coefs(coefs_q24: &mut [i32], mut lambda_q16: i32, limit_q24: i32, order: usize) {
    let mut ind = 0;
    lambda_q16 = -lambda_q16;
    for i in (1..order).rev() {
        coefs_q24[i - 1] = smlawb(coefs_q24[i - 1], coefs_q24[i], lambda_q16);
    }
    lambda_q16 = -lambda_q16;
    let mut nom_q16 = smlawb(1 << 16, -lambda_q16, lambda_q16);
    let mut den_q24 = smlawb(1 << 24, coefs_q24[0], lambda_q16);
    let mut gain_q16 = div32_var_q(nom_q16, den_q24, 24);
    for value in &mut coefs_q24[..order] {
        *value = smulww(gain_q16, *value);
    }
    let limit_q20 = limit_q24 >> 4;
    for iter in 0..10 {
        let mut maxabs_q24 = -1;
        for (i, &value) in coefs_q24.iter().enumerate().take(order) {
            let tmp = abs(value);
            if tmp > maxabs_q24 {
                maxabs_q24 = tmp;
                ind = i;
            }
        }
        let maxabs_q20 = maxabs_q24 >> 4;
        if maxabs_q20 <= limit_q20 {
            return;
        }
        for i in 1..order {
            coefs_q24[i - 1] = smlawb(coefs_q24[i - 1], coefs_q24[i], lambda_q16);
        }
        gain_q16 = inverse32_var_q(gain_q16, 32);
        for value in &mut coefs_q24[..order] {
            *value = smulww(gain_q16, *value);
        }
        let chirp_q16 = fix_const(0.99, 16)
            - div32_var_q(
                smulwb(
                    maxabs_q20 - limit_q20,
                    smlabb(fix_const(0.8, 10), fix_const(0.1, 10), iter),
                ),
                mul(maxabs_q20, ind as i32 + 1),
                22,
            );
        bwexpander_32(&mut coefs_q24[..order], chirp_q16);
        lambda_q16 = -lambda_q16;
        for i in (1..order).rev() {
            coefs_q24[i - 1] = smlawb(coefs_q24[i - 1], coefs_q24[i], lambda_q16);
        }
        lambda_q16 = -lambda_q16;
        nom_q16 = smlawb(1 << 16, -lambda_q16, lambda_q16);
        den_q24 = smlawb(1 << 24, coefs_q24[0], lambda_q16);
        gain_q16 = div32_var_q(nom_q16, den_q24, 24);
        for value in &mut coefs_q24[..order] {
            *value = smulww(gain_q16, *value);
        }
    }
}

impl ChannelEncoder {
    /// `silk_noise_shape_analysis_FIX`. `x` is the encoder input buffer and
    /// `frame` the offset of the frame being coded within it.
    pub(super) fn noise_shape_analysis(
        &mut self,
        ctrl: &mut EncoderControl,
        pitch_res: &[i16],
        x: &[i16],
        frame: usize,
    ) {
        let fs_khz = self.fs_khz as i32;
        let mut x_ptr = frame - self.la_shape;
        let mut snr_adj_db_q7 = self.snr_db_q7;
        ctrl.input_quality_q14 =
            (self.input_quality_bands_q15[0] + self.input_quality_bands_q15[1]) >> 2;
        ctrl.coding_quality_q14 =
            sigm_q15(rshift_round(snr_adj_db_q7 - fix_const(20.0, 7), 4)) >> 1;

        if !self.use_cbr {
            let mut b_q8 = (1 << 8) - self.speech_activity_q8;
            b_q8 = smulwb(lshift(b_q8, 8), b_q8);
            snr_adj_db_q7 = smlawb(
                snr_adj_db_q7,
                smulbb(fix_const_f32(-2.0, 7) >> (4 + 1), b_q8),
                smulwb((1 << 14) + ctrl.input_quality_q14, ctrl.coding_quality_q14),
            );
        }
        if self.indices.signal_type == TYPE_VOICED {
            snr_adj_db_q7 = smlawb(snr_adj_db_q7, fix_const_f32(2.0, 8), self.ltp_corr_q15);
        } else {
            snr_adj_db_q7 = smlawb(
                snr_adj_db_q7,
                smlawb(fix_const(6.0, 9), -fix_const(0.4, 18), self.snr_db_q7),
                (1 << 14) - ctrl.input_quality_q14,
            );
        }

        if self.indices.signal_type == TYPE_VOICED {
            self.indices.quant_offset_type = 0;
        } else {
            let n_samples = self.fs_khz << 1;
            let mut energy_variation_q7 = 0;
            let mut log_energy_prev_q7 = 0;
            let n_segs = (smulbb(5, self.nb_subfr as i32) / 2) as usize;
            for k in 0..n_segs {
                let (mut nrg, scale) =
                    sum_sqr_shift(&pitch_res[k * n_samples..(k + 1) * n_samples]);
                nrg += n_samples as i32 >> scale;
                let log_energy_q7 = lin2log(nrg);
                if k > 0 {
                    energy_variation_q7 += abs(log_energy_q7 - log_energy_prev_q7);
                }
                log_energy_prev_q7 = log_energy_q7;
            }
            self.indices.quant_offset_type =
                i8::from(energy_variation_q7 <= fix_const_f32(0.6, 7) * (n_segs as i32 - 1));
        }

        let strength_q16 = smulwb(ctrl.pred_gain_q16, fix_const_f32(1e-3, 16));
        let bw_exp_q16 = div32_var_q(
            fix_const_f32(0.94, 16),
            smlaww(1 << 16, strength_q16, strength_q16),
            16,
        );
        let warping_q16 = if self.warping_q16 > 0 {
            smlawb(
                self.warping_q16,
                ctrl.coding_quality_q14,
                fix_const(0.01, 18),
            )
        } else {
            0
        };

        let order = self.shaping_lpc_order;
        let mut x_windowed = vec![0_i16; self.shape_win_length];
        let mut auto_corr = [0_i32; MAX_SHAPE_LPC_ORDER + 1];
        let mut refl_coef_q16 = [0_i32; MAX_SHAPE_LPC_ORDER];
        let mut ar_q24 = [0_i32; MAX_SHAPE_LPC_ORDER];
        for k in 0..self.nb_subfr {
            let flat_part = self.fs_khz * 3;
            let slope_part = (self.shape_win_length - flat_part) >> 1;
            apply_sine_window(&mut x_windowed, &x[x_ptr..], 1, slope_part);
            let mut shift = slope_part;
            x_windowed[shift..shift + flat_part]
                .copy_from_slice(&x[x_ptr + shift..x_ptr + shift + flat_part]);
            shift += flat_part;
            apply_sine_window(&mut x_windowed[shift..], &x[x_ptr + shift..], 2, slope_part);
            x_ptr += self.subfr_length;

            let scale = if self.warping_q16 > 0 {
                warped_autocorrelation(&mut auto_corr, &x_windowed, warping_q16, order)
            } else {
                autocorr(&mut auto_corr, &x_windowed, order + 1)
            };
            auto_corr[0] = auto_corr[0]
                .wrapping_add(smulwb(auto_corr[0] >> 4, fix_const_f32(3e-5, 20)).max(1));
            let mut nrg = schur64(&mut refl_coef_q16, &auto_corr, order);
            k2a_q16(&mut ar_q24, &refl_coef_q16, order);

            let mut q_nrg = -scale;
            if q_nrg & 1 != 0 {
                q_nrg -= 1;
                nrg >>= 1;
            }
            let tmp32 = sqrt_approx(nrg);
            q_nrg >>= 1;
            ctrl.gains_q16[k] = lshift_sat32(tmp32, 16 - q_nrg);

            if self.warping_q16 > 0 {
                let gain_mult_q16 = warped_gain(&ar_q24, warping_q16, order);
                if ctrl.gains_q16[k] < fix_const(0.25, 16) {
                    ctrl.gains_q16[k] = smulww(ctrl.gains_q16[k], gain_mult_q16);
                } else {
                    ctrl.gains_q16[k] = smulww(rshift_round(ctrl.gains_q16[k], 1), gain_mult_q16);
                    ctrl.gains_q16[k] = if ctrl.gains_q16[k] >= (i32::MAX >> 1) {
                        i32::MAX
                    } else {
                        lshift(ctrl.gains_q16[k], 1)
                    };
                }
            }
            bwexpander_32(&mut ar_q24[..order], bw_exp_q16);
            if self.warping_q16 > 0 {
                limit_warped_coefs(&mut ar_q24, warping_q16, fix_const(3.999, 24), order);
                for i in 0..order {
                    ctrl.ar_q13[k * MAX_SHAPE_LPC_ORDER + i] =
                        sat16(rshift_round(ar_q24[i], 11)) as i16;
                }
            } else {
                super::lpc::lpc_fit(
                    &mut ctrl.ar_q13[k * MAX_SHAPE_LPC_ORDER..k * MAX_SHAPE_LPC_ORDER + order],
                    &mut ar_q24[..order],
                    13,
                    24,
                );
            }
        }

        let gain_mult_q16 = log2lin(-smlawb(
            -fix_const(16.0, 7),
            snr_adj_db_q7,
            fix_const(0.16, 16),
        ));
        let gain_add_q16 = log2lin(smlawb(
            fix_const(16.0, 7),
            fix_const(2.0, 7),
            fix_const(0.16, 16),
        ));
        for k in 0..self.nb_subfr {
            ctrl.gains_q16[k] = smulww(ctrl.gains_q16[k], gain_mult_q16);
            ctrl.gains_q16[k] = add_pos_sat32(ctrl.gains_q16[k], gain_add_q16);
        }

        let mut strength_q16 = mul(
            fix_const_f32(4.0, 4),
            smlawb(
                fix_const(1.0, 12),
                fix_const_f32(0.5, 13),
                self.input_quality_bands_q15[0] - fix_const(1.0, 15),
            ),
        );
        strength_q16 = mul(strength_q16, self.speech_activity_q8) >> 8;
        let tilt_q16 = if self.indices.signal_type == TYPE_VOICED {
            let fs_khz_inv = fix_const(0.2, 14) / fs_khz;
            for k in 0..self.nb_subfr {
                let b_q14 = fs_khz_inv + fix_const(3.0, 14) / ctrl.pitch_l[k];
                ctrl.lf_shp_q14[k] = lshift((1 << 14) - b_q14 - smulwb(strength_q16, b_q14), 16);
                ctrl.lf_shp_q14[k] |= i32::from((b_q14 - (1 << 14)) as u16);
            }
            -fix_const_f32(0.25, 16)
                - smulwb(
                    (1 << 16) - fix_const_f32(0.25, 16),
                    smulwb(fix_const_f32(0.35, 24), self.speech_activity_q8),
                )
        } else {
            let b_q14 = 21299 / fs_khz;
            ctrl.lf_shp_q14[0] = lshift(
                (1 << 14) - b_q14 - smulwb(strength_q16, smulwb(fix_const(0.6, 16), b_q14)),
                16,
            );
            ctrl.lf_shp_q14[0] |= i32::from((b_q14 - (1 << 14)) as u16);
            for k in 1..self.nb_subfr {
                ctrl.lf_shp_q14[k] = ctrl.lf_shp_q14[0];
            }
            -fix_const_f32(0.25, 16)
        };

        let harm_shape_gain_q16 = if self.indices.signal_type == TYPE_VOICED {
            let gain = smlawb(
                fix_const_f32(0.3, 16),
                (1 << 16)
                    - smulwb(
                        (1 << 18) - lshift(ctrl.coding_quality_q14, 4),
                        ctrl.input_quality_q14,
                    ),
                fix_const_f32(0.2, 16),
            );
            smulwb(lshift(gain, 1), sqrt_approx(lshift(self.ltp_corr_q15, 15)))
        } else {
            0
        };
        let smooth = fix_const_f32(0.4, 16);
        for k in 0..MAX_NB_SUBFR {
            self.shape.harm_shape_gain_smth_q16 = smlawb(
                self.shape.harm_shape_gain_smth_q16,
                harm_shape_gain_q16 - self.shape.harm_shape_gain_smth_q16,
                smooth,
            );
            self.shape.tilt_smth_q16 = smlawb(
                self.shape.tilt_smth_q16,
                tilt_q16 - self.shape.tilt_smth_q16,
                smooth,
            );
            ctrl.harm_shape_gain_q14[k] = rshift_round(self.shape.harm_shape_gain_smth_q16, 2);
            ctrl.tilt_q14[k] = rshift_round(self.shape.tilt_smth_q16, 2);
        }
    }
}
