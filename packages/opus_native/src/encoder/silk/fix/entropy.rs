//! libopus SILK side information and excitation coding (`encode_indices.c`,
//! `encode_pulses.c`, `shell_coder.c`, `code_signs.c`).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use super::lpc::nlsf_unpack;
use super::tables::{
    DELTA_GAIN_I_CDF, GAIN_I_CDF, LSB_I_CDF, LTP_GAIN_I_CDF_0, LTP_GAIN_I_CDF_1, LTP_GAIN_I_CDF_2,
    LTP_PER_INDEX_I_CDF, LTPSCALE_I_CDF, MAX_PULSES_TABLE, NLSF_EXT_I_CDF,
    NLSF_INTERPOLATION_FACTOR_I_CDF, PITCH_DELTA_I_CDF, PITCH_LAG_I_CDF, PULSES_PER_BLOCK_BITS_Q5,
    PULSES_PER_BLOCK_I_CDF, RATE_LEVELS_BITS_Q5, RATE_LEVELS_I_CDF, SHELL_CODE_TABLE_OFFSETS,
    SHELL_CODE_TABLE0, SHELL_CODE_TABLE1, SHELL_CODE_TABLE2, SHELL_CODE_TABLE3, SIGN_I_CDF,
    TYPE_OFFSET_NO_VAD_I_CDF, TYPE_OFFSET_VAD_I_CDF, UNIFORM4_I_CDF, UNIFORM8_I_CDF,
};
use super::{
    ChannelEncoder, CondCoding, MAX_LPC_ORDER, MAX_NB_SUBFR, SideInfoIndices, TYPE_VOICED,
};
use crate::range::RangeEncoder;

const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
const SHELL_CODEC_FRAME_LENGTH: usize = 16;
const SILK_MAX_PULSES: usize = 16;
const N_RATE_LEVELS: usize = 10;

/// `ec_enc_icdf` on an embedded table: like libopus, `icdf` need not end
/// right after the symbol's interval and running out of space is not fatal.
pub(super) fn enc_icdf(enc: &mut RangeEncoder, symbol: usize, icdf: &[u8]) {
    let low = if symbol == 0 {
        0
    } else {
        256 - u32::from(icdf[symbol - 1])
    };
    let high = 256 - u32::from(icdf[symbol]);
    let result = enc.ec_encode_bin(low, high, 8);
    debug_assert!(
        !matches!(
            result,
            Err(crate::range::RangeEncoderError::InvalidArgument)
        ),
        "invalid SILK symbol {symbol}"
    );
}

const LTP_GAIN_I_CDF: [&[u8]; 3] = [&LTP_GAIN_I_CDF_0, &LTP_GAIN_I_CDF_1, &LTP_GAIN_I_CDF_2];

impl ChannelEncoder {
    /// `silk_encode_indices` for `indices`.
    pub(super) fn encode_indices(
        &mut self,
        enc: &mut RangeEncoder,
        indices: &SideInfoIndices,
        encode_lbrr: bool,
        cond_coding: CondCoding,
    ) {
        let type_offset = 2 * i32::from(indices.signal_type) + i32::from(indices.quant_offset_type);
        if encode_lbrr || type_offset >= 2 {
            enc_icdf(enc, (type_offset - 2) as usize, &TYPE_OFFSET_VAD_I_CDF);
        } else {
            enc_icdf(enc, type_offset as usize, &TYPE_OFFSET_NO_VAD_I_CDF);
        }
        if cond_coding == CondCoding::Conditionally {
            enc_icdf(enc, indices.gains_indices[0] as usize, &DELTA_GAIN_I_CDF);
        } else {
            let gain = indices.gains_indices[0] as usize;
            let row = indices.signal_type as usize * 8;
            enc_icdf(enc, gain >> 3, &GAIN_I_CDF[row..row + 8]);
            enc_icdf(enc, gain & 7, &UNIFORM8_I_CDF);
        }
        for &gain in &indices.gains_indices[1..self.nb_subfr] {
            enc_icdf(enc, gain as usize, &DELTA_GAIN_I_CDF);
        }
        let cb = self.nlsf_codebook();
        let cb1 = indices.nlsf_indices[0] as usize;
        let row = (indices.signal_type >> 1) as usize * cb.n_vectors;
        enc_icdf(enc, cb1, &cb.cb1_icdf[row..row + cb.n_vectors]);
        let mut ec_ix = [0_i16; MAX_LPC_ORDER];
        let mut pred_q8 = [0_u8; MAX_LPC_ORDER];
        nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, cb1);
        for i in 0..cb.order {
            let value = i32::from(indices.nlsf_indices[i + 1]);
            let table = &cb.ec_icdf[ec_ix[i] as usize..];
            if value >= NLSF_QUANT_MAX_AMPLITUDE {
                enc_icdf(enc, (2 * NLSF_QUANT_MAX_AMPLITUDE) as usize, table);
                enc_icdf(
                    enc,
                    (value - NLSF_QUANT_MAX_AMPLITUDE) as usize,
                    &NLSF_EXT_I_CDF,
                );
            } else if value <= -NLSF_QUANT_MAX_AMPLITUDE {
                enc_icdf(enc, 0, table);
                enc_icdf(
                    enc,
                    (-value - NLSF_QUANT_MAX_AMPLITUDE) as usize,
                    &NLSF_EXT_I_CDF,
                );
            } else {
                enc_icdf(enc, (value + NLSF_QUANT_MAX_AMPLITUDE) as usize, table);
            }
        }
        if self.nb_subfr == MAX_NB_SUBFR {
            enc_icdf(
                enc,
                indices.nlsf_interp_coef_q2 as usize,
                &NLSF_INTERPOLATION_FACTOR_I_CDF,
            );
        }
        if indices.signal_type == TYPE_VOICED {
            let mut encode_absolute = true;
            if cond_coding == CondCoding::Conditionally && self.ec_prev_signal_type == TYPE_VOICED {
                let mut delta = i32::from(indices.lag_index) - i32::from(self.ec_prev_lag_index);
                if (-8..=11).contains(&delta) {
                    delta += 9;
                    encode_absolute = false;
                } else {
                    delta = 0;
                }
                enc_icdf(enc, delta as usize, &PITCH_DELTA_I_CDF);
            }
            if encode_absolute {
                let half = (self.fs_khz >> 1) as i32;
                let high = i32::from(indices.lag_index) / half;
                let low = i32::from(indices.lag_index) - high * half;
                enc_icdf(enc, high as usize, &PITCH_LAG_I_CDF);
                enc_icdf(enc, low as usize, self.pitch_lag_low_bits_icdf);
            }
            self.ec_prev_lag_index = indices.lag_index;
            enc_icdf(enc, indices.contour_index as usize, self.pitch_contour_icdf);
            enc_icdf(enc, indices.per_index as usize, &LTP_PER_INDEX_I_CDF);
            for &ltp in &indices.ltp_index[..self.nb_subfr] {
                enc_icdf(
                    enc,
                    ltp as usize,
                    LTP_GAIN_I_CDF[indices.per_index as usize],
                );
            }
            if cond_coding == CondCoding::Independently {
                enc_icdf(enc, indices.ltp_scale_index as usize, &LTPSCALE_I_CDF);
            }
        }
        self.ec_prev_signal_type = indices.signal_type;
        enc_icdf(enc, indices.seed as usize, &UNIFORM4_I_CDF);
    }
}

fn combine_and_check(out: &mut [i32], input: &[i32], max_pulses: i32, len: usize) -> bool {
    for k in 0..len {
        let sum = input[2 * k] + input[2 * k + 1];
        if sum > max_pulses {
            return true;
        }
        out[k] = sum;
    }
    false
}

fn encode_split(enc: &mut RangeEncoder, child1: i32, p: i32, table: &[u8]) {
    if p > 0 {
        let offset = usize::from(SHELL_CODE_TABLE_OFFSETS[p as usize]);
        enc_icdf(enc, child1 as usize, &table[offset..]);
    }
}

/// `silk_shell_encoder`.
fn shell_encoder(enc: &mut RangeEncoder, p0: &[i32]) {
    let mut p1 = [0_i32; 8];
    let mut p2 = [0_i32; 4];
    let mut p3 = [0_i32; 2];
    for k in 0..8 {
        p1[k] = p0[2 * k] + p0[2 * k + 1];
    }
    for k in 0..4 {
        p2[k] = p1[2 * k] + p1[2 * k + 1];
    }
    for k in 0..2 {
        p3[k] = p2[2 * k] + p2[2 * k + 1];
    }
    let p4 = p3[0] + p3[1];
    encode_split(enc, p3[0], p4, &SHELL_CODE_TABLE3);
    encode_split(enc, p2[0], p3[0], &SHELL_CODE_TABLE2);
    encode_split(enc, p1[0], p2[0], &SHELL_CODE_TABLE1);
    encode_split(enc, p0[0], p1[0], &SHELL_CODE_TABLE0);
    encode_split(enc, p0[2], p1[1], &SHELL_CODE_TABLE0);
    encode_split(enc, p1[2], p2[1], &SHELL_CODE_TABLE1);
    encode_split(enc, p0[4], p1[2], &SHELL_CODE_TABLE0);
    encode_split(enc, p0[6], p1[3], &SHELL_CODE_TABLE0);
    encode_split(enc, p2[2], p3[1], &SHELL_CODE_TABLE2);
    encode_split(enc, p1[4], p2[2], &SHELL_CODE_TABLE1);
    encode_split(enc, p0[8], p1[4], &SHELL_CODE_TABLE0);
    encode_split(enc, p0[10], p1[5], &SHELL_CODE_TABLE0);
    encode_split(enc, p1[6], p2[3], &SHELL_CODE_TABLE1);
    encode_split(enc, p0[12], p1[6], &SHELL_CODE_TABLE0);
    encode_split(enc, p0[14], p1[7], &SHELL_CODE_TABLE0);
}

/// `silk_encode_pulses`: `pulses` must have room for a final partial
/// 16-sample block (zeroed here, as libopus does).
pub(super) fn encode_pulses(
    enc: &mut RangeEncoder,
    signal_type: i8,
    quant_offset_type: i8,
    pulses: &mut [i8],
    frame_length: usize,
) {
    let mut iter = frame_length / SHELL_CODEC_FRAME_LENGTH;
    if iter * SHELL_CODEC_FRAME_LENGTH < frame_length {
        iter += 1;
        pulses[frame_length..frame_length + SHELL_CODEC_FRAME_LENGTH].fill(0);
    }
    let mut abs_pulses: Vec<i32> = pulses[..iter * SHELL_CODEC_FRAME_LENGTH]
        .iter()
        .map(|&p| i32::from(p).abs())
        .collect();
    let mut sum_pulses = vec![0_i32; iter];
    let mut n_rshifts = vec![0_i32; iter];
    let mut comb = [0_i32; 8];
    for i in 0..iter {
        let block =
            &mut abs_pulses[i * SHELL_CODEC_FRAME_LENGTH..(i + 1) * SHELL_CODEC_FRAME_LENGTH];
        loop {
            let mut scale_down =
                combine_and_check(&mut comb, block, i32::from(MAX_PULSES_TABLE[0]), 8);
            let input = comb;
            scale_down |= combine_and_check(&mut comb, &input, i32::from(MAX_PULSES_TABLE[1]), 4);
            let input = comb;
            scale_down |= combine_and_check(&mut comb, &input, i32::from(MAX_PULSES_TABLE[2]), 2);
            let input = comb;
            scale_down |= combine_and_check(
                &mut sum_pulses[i..],
                &input,
                i32::from(MAX_PULSES_TABLE[3]),
                1,
            );
            if scale_down {
                n_rshifts[i] += 1;
                for value in block.iter_mut() {
                    *value >>= 1;
                }
            } else {
                break;
            }
        }
    }

    let st = (signal_type >> 1) as usize;
    let mut min_sum_bits_q5 = i32::MAX;
    let mut rate_level_index = 0;
    for k in 0..N_RATE_LEVELS - 1 {
        let n_bits = &PULSES_PER_BLOCK_BITS_Q5[k * 18..(k + 1) * 18];
        let mut sum_bits_q5 = i32::from(RATE_LEVELS_BITS_Q5[st * 9 + k]);
        for i in 0..iter {
            sum_bits_q5 += if n_rshifts[i] > 0 {
                i32::from(n_bits[SILK_MAX_PULSES + 1])
            } else {
                i32::from(n_bits[sum_pulses[i] as usize])
            };
        }
        if sum_bits_q5 < min_sum_bits_q5 {
            min_sum_bits_q5 = sum_bits_q5;
            rate_level_index = k;
        }
    }
    enc_icdf(
        enc,
        rate_level_index,
        &RATE_LEVELS_I_CDF[st * 9..(st + 1) * 9],
    );
    let cdf = &PULSES_PER_BLOCK_I_CDF[rate_level_index * 18..(rate_level_index + 1) * 18];
    let last = &PULSES_PER_BLOCK_I_CDF[(N_RATE_LEVELS - 1) * 18..N_RATE_LEVELS * 18];
    for i in 0..iter {
        if n_rshifts[i] == 0 {
            enc_icdf(enc, sum_pulses[i] as usize, cdf);
        } else {
            enc_icdf(enc, SILK_MAX_PULSES + 1, cdf);
            for _ in 0..n_rshifts[i] - 1 {
                enc_icdf(enc, SILK_MAX_PULSES + 1, last);
            }
            enc_icdf(enc, sum_pulses[i] as usize, last);
        }
    }
    for i in 0..iter {
        if sum_pulses[i] > 0 {
            shell_encoder(enc, &abs_pulses[i * SHELL_CODEC_FRAME_LENGTH..]);
        }
    }
    for i in 0..iter {
        if n_rshifts[i] > 0 {
            let n_ls = n_rshifts[i] - 1;
            for &pulse in &pulses[i * SHELL_CODEC_FRAME_LENGTH..(i + 1) * SHELL_CODEC_FRAME_LENGTH]
            {
                let abs_q = i32::from(pulse.unsigned_abs() as i8);
                for j in (1..=n_ls).rev() {
                    enc_icdf(enc, ((abs_q >> j) & 1) as usize, &LSB_I_CDF);
                }
                enc_icdf(enc, (abs_q & 1) as usize, &LSB_I_CDF);
            }
        }
    }

    // silk_encode_signs.
    let offset = 7 * (i32::from(quant_offset_type) + (i32::from(signal_type) << 1)) as usize;
    let icdf_row = &SIGN_I_CDF[offset..offset + 7];
    let blocks = (frame_length + SHELL_CODEC_FRAME_LENGTH / 2) >> 4;
    for i in 0..blocks {
        let p = sum_pulses[i];
        if p > 0 {
            let icdf = [icdf_row[(p & 0x1f).min(6) as usize], 0];
            for &q in &pulses[i * SHELL_CODEC_FRAME_LENGTH..(i + 1) * SHELL_CODEC_FRAME_LENGTH] {
                if q != 0 {
                    enc_icdf(enc, usize::from(q > 0), &icdf);
                }
            }
        }
    }
}
