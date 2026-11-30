//! libopus SILK gain processing and quantization (`fixed/process_gains_FIX.c`,
//! `gain_quant.c`).
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]

use super::macros::{
    fix_const, fix_const_f32, limit, lin2log, log2lin, lshift, lshift_sat32, rshift_round,
    sigm_q15, smlawb, smlaww, smmul, smulbb, smulwb, smulww, sqrt_approx,
};
use super::tables::QUANTIZATION_OFFSETS_Q10;
use super::{ChannelEncoder, CondCoding, EncoderControl, MAX_NB_SUBFR, TYPE_VOICED};

const N_LEVELS_QGAIN: i32 = 64;
const MIN_QGAIN_DB: i32 = 2;
const MAX_QGAIN_DB: i32 = 88;
const MIN_DELTA_GAIN_QUANT: i32 = -4;
const MAX_DELTA_GAIN_QUANT: i32 = 36;
const OFFSET: i32 = (MIN_QGAIN_DB * 128) / 6 + 16 * 128;
const SCALE_Q16: i32 = (65536 * (N_LEVELS_QGAIN - 1)) / (((MAX_QGAIN_DB - MIN_QGAIN_DB) * 128) / 6);
const INV_SCALE_Q16: i32 =
    (65536 * (((MAX_QGAIN_DB - MIN_QGAIN_DB) * 128) / 6)) / (N_LEVELS_QGAIN - 1);

/// `silk_gains_quant`; `silent` lets an independently coded first gain drop
/// as far as the decoder allows (16 steps, libopus: 4), a native deviation
/// for digital silence.
pub(super) fn gains_quant(
    ind: &mut [i8],
    gain_q16: &mut [i32],
    prev_ind: &mut i8,
    conditional: bool,
    nb_subfr: usize,
    silent: bool,
) {
    for k in 0..nb_subfr {
        let mut index = i32::from(smulwb(SCALE_Q16, lin2log(gain_q16[k]) - OFFSET) as i8);
        let mut prev = i32::from(*prev_ind);
        if index < prev {
            index = i32::from((index + 1) as i8);
        }
        index = limit(index, 0, N_LEVELS_QGAIN - 1);
        if k == 0 && !conditional {
            let floor = if silent {
                prev - 16
            } else {
                prev + MIN_DELTA_GAIN_QUANT
            };
            index = limit(index, floor, N_LEVELS_QGAIN - 1);
            prev = index;
        } else {
            index = i32::from((index - prev) as i8);
            let threshold = 2 * MAX_DELTA_GAIN_QUANT - N_LEVELS_QGAIN + prev;
            if index > threshold {
                index = i32::from((threshold + ((index - threshold + 1) >> 1)) as i8);
            }
            index = limit(index, MIN_DELTA_GAIN_QUANT, MAX_DELTA_GAIN_QUANT);
            if index > threshold {
                prev += lshift(index, 1) - threshold;
                prev = prev.min(N_LEVELS_QGAIN - 1);
            } else {
                prev += index;
            }
            index -= MIN_DELTA_GAIN_QUANT;
        }
        ind[k] = index as i8;
        *prev_ind = prev as i8;
        gain_q16[k] = log2lin((smulwb(INV_SCALE_Q16, prev) + OFFSET).min(3967));
    }
}

/// `silk_gains_ID`.
pub(super) fn gains_id(ind: &[i8], nb_subfr: usize) -> i32 {
    let mut id = 0_i32;
    for &value in &ind[..nb_subfr] {
        id = i32::from(value).wrapping_add(lshift(id, 8));
    }
    id
}

impl ChannelEncoder {
    /// `silk_process_gains_FIX`.
    pub(super) fn process_gains(&mut self, ctrl: &mut EncoderControl, cond_coding: CondCoding) {
        let nb_subfr = self.nb_subfr;
        if self.indices.signal_type == TYPE_VOICED {
            let s_q16 = -sigm_q15(rshift_round(
                ctrl.ltp_red_cod_gain_q7 - fix_const(12.0, 7),
                4,
            ));
            for gain in &mut ctrl.gains_q16[..nb_subfr] {
                *gain = smlawb(*gain, *gain, s_q16);
            }
        }
        let inv_max_sqr_val_q16 = log2lin(smulwb(
            fix_const(21.0 + 16.0 / 0.33, 7) - self.snr_db_q7,
            fix_const(0.33, 16),
        )) / self.subfr_length as i32;
        for k in 0..nb_subfr {
            let res_nrg = ctrl.res_nrg[k];
            let mut res_nrg_part = smulww(res_nrg, inv_max_sqr_val_q16);
            if ctrl.res_nrg_q[k] > 0 {
                res_nrg_part = rshift_round(res_nrg_part, ctrl.res_nrg_q[k]);
            } else if res_nrg_part >= (i32::MAX >> -ctrl.res_nrg_q[k]) {
                res_nrg_part = i32::MAX;
            } else {
                res_nrg_part = lshift(res_nrg_part, -ctrl.res_nrg_q[k]);
            }
            let gain = ctrl.gains_q16[k];
            let gain_squared = res_nrg_part.saturating_add(smmul(gain, gain));
            if gain_squared < i32::from(i16::MAX) {
                let gain_squared = smlaww(lshift(res_nrg_part, 16), gain, gain);
                let gain = sqrt_approx(gain_squared).min(i32::MAX >> 8);
                ctrl.gains_q16[k] = lshift_sat32(gain, 8);
            } else {
                let gain = sqrt_approx(gain_squared).min(i32::MAX >> 16);
                ctrl.gains_q16[k] = lshift_sat32(gain, 16);
            }
        }
        ctrl.gains_unq_q16 = ctrl.gains_q16;
        ctrl.last_gain_index_prev = self.shape.last_gain_index;
        gains_quant(
            &mut self.indices.gains_indices,
            &mut ctrl.gains_q16,
            &mut self.shape.last_gain_index,
            cond_coding == CondCoding::Conditionally,
            nb_subfr,
            self.silent,
        );
        if self.indices.signal_type == TYPE_VOICED {
            self.indices.quant_offset_type = i8::from(
                ctrl.ltp_red_cod_gain_q7 + (self.input_tilt_q15 >> 8) <= fix_const(1.0, 7),
            );
        }
        let quant_offset_q10 = i32::from(
            QUANTIZATION_OFFSETS_Q10[(self.indices.signal_type >> 1) as usize * 2
                + self.indices.quant_offset_type as usize],
        );
        ctrl.lambda_q10 = fix_const_f32(1.2, 10)
            + smulbb(
                fix_const_f32(-0.05, 10),
                self.n_states_delayed_decision as i32,
            )
            + smulwb(fix_const_f32(-0.2, 18), self.speech_activity_q8)
            + smulwb(fix_const_f32(-0.1, 12), ctrl.input_quality_q14)
            + smulwb(fix_const_f32(-0.2, 12), ctrl.coding_quality_q14)
            + smulwb(fix_const_f32(0.8, 16), quant_offset_q10);
        let _ = MAX_NB_SUBFR;
    }
}
