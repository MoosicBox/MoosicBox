//! libopus SILK voice activity detector (`silk/VAD.c`, `ana_filt_bank_1.c`).
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]

use super::macros::{
    add_pos_sat32, lin2log, lshift, rshift_round, sat16, sigm_q15, smlabb, smlawb, smulwb, smulww,
    sqrt_approx,
};

const BANDS: usize = 4;
const NOISE_LEVEL_SMOOTH_COEF_Q16: i32 = 1024;
const NOISE_LEVELS_BIAS: i32 = 50;
const NEGATIVE_OFFSET_Q5: i32 = 128;
const SNR_FACTOR_Q16: i32 = 45000;
const SNR_SMOOTH_COEF_Q18: i32 = 4096;
const TILT_WEIGHTS: [i32; BANDS] = [30000, 6000, -12000, -12000];

/// `silk_VAD_state`.
#[derive(Clone, Debug)]
pub(super) struct VadState {
    ana_state: [i32; 2],
    ana_state1: [i32; 2],
    ana_state2: [i32; 2],
    xnrg_subfr: [i32; BANDS],
    nrg_ratio_smth_q8: [i32; BANDS],
    hp_state: i16,
    nl: [i32; BANDS],
    inv_nl: [i32; BANDS],
    noise_level_bias: [i32; BANDS],
    counter: i32,
}

/// Results of one VAD analysis.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct VadOutput {
    pub speech_activity_q8: i32,
    pub input_tilt_q15: i32,
    pub input_quality_bands_q15: [i32; BANDS],
}

impl Default for VadState {
    /// `silk_VAD_Init`.
    fn default() -> Self {
        let mut state = Self {
            ana_state: [0; 2],
            ana_state1: [0; 2],
            ana_state2: [0; 2],
            xnrg_subfr: [0; BANDS],
            nrg_ratio_smth_q8: [100 * 256; BANDS],
            hp_state: 0,
            nl: [0; BANDS],
            inv_nl: [0; BANDS],
            noise_level_bias: [0; BANDS],
            counter: 15,
        };
        for b in 0..BANDS {
            state.noise_level_bias[b] = (NOISE_LEVELS_BIAS / (b as i32 + 1)).max(1);
            state.nl[b] = 100 * state.noise_level_bias[b];
            state.inv_nl[b] = i32::MAX / state.nl[b];
        }
        state
    }
}

/// `silk_ana_filt_bank_1` on one buffer: `n` samples at `input` split into
/// low/high bands of `n / 2` at `low`/`high` (`low` may equal `input`).
fn ana_filt_bank_1(
    buf: &mut [i16],
    input: usize,
    s: &mut [i32; 2],
    low: usize,
    high: usize,
    n: usize,
) {
    const A_FB1_20: i32 = 5394 << 1;
    const A_FB1_21: i32 = -24290;
    for k in 0..n / 2 {
        let in32 = lshift(i32::from(buf[input + 2 * k]), 10);
        let y = in32.wrapping_sub(s[0]);
        let x = smlawb(y, y, A_FB1_21);
        let out_1 = s[0].wrapping_add(x);
        s[0] = in32.wrapping_add(x);
        let in32 = lshift(i32::from(buf[input + 2 * k + 1]), 10);
        let y = in32.wrapping_sub(s[1]);
        let x = smulwb(y, A_FB1_20);
        let out_2 = s[1].wrapping_add(x);
        s[1] = in32.wrapping_add(x);
        buf[low + k] = sat16(rshift_round(out_2.wrapping_add(out_1), 11)) as i16;
        buf[high + k] = sat16(rshift_round(out_2.wrapping_sub(out_1), 11)) as i16;
    }
}

impl VadState {
    /// `silk_VAD_GetSA_Q8_c` for one frame of `frame_length` samples at `fs_khz`.
    pub(super) fn analyze(&mut self, input: &[i16], fs_khz: usize) -> VadOutput {
        let frame_length = input.len();
        let dec1 = frame_length >> 1;
        let dec2 = frame_length >> 2;
        let dec = frame_length >> 3;
        let offsets = [0, dec + dec2, dec + dec2 + dec, dec + dec2 + dec + dec2];
        // The input occupies a scratch prefix so the first split can run in place.
        let mut x = vec![0_i16; offsets[3] + dec1 + frame_length];
        let scratch = offsets[3] + dec1;
        x[scratch..].copy_from_slice(input);
        ana_filt_bank_1(
            &mut x,
            scratch,
            &mut self.ana_state,
            0,
            offsets[3],
            frame_length,
        );
        ana_filt_bank_1(&mut x, 0, &mut self.ana_state1, 0, offsets[2], dec1);
        ana_filt_bank_1(&mut x, 0, &mut self.ana_state2, 0, offsets[1], dec2);

        // High-pass the lowest band.
        x[dec - 1] >>= 1;
        let hp_state_tmp = x[dec - 1];
        for i in (1..dec).rev() {
            x[i - 1] >>= 1;
            x[i] = x[i].wrapping_sub(x[i - 1]);
        }
        x[0] = x[0].wrapping_sub(self.hp_state);
        self.hp_state = hp_state_tmp;

        let mut xnrg = [0_i32; BANDS];
        for b in 0..BANDS {
            let band_length = frame_length >> (BANDS - b).min(BANDS - 1);
            let sub_length = band_length >> 2;
            let mut sub_offset = 0;
            xnrg[b] = self.xnrg_subfr[b];
            let mut sum_squared = 0;
            for s in 0..4 {
                sum_squared = 0;
                for i in 0..sub_length {
                    let value = i32::from(x[offsets[b] + i + sub_offset]) >> 3;
                    sum_squared = smlabb(sum_squared, value, value);
                }
                xnrg[b] = if s < 3 {
                    add_pos_sat32(xnrg[b], sum_squared)
                } else {
                    add_pos_sat32(xnrg[b], sum_squared >> 1)
                };
                sub_offset += sub_length;
            }
            self.xnrg_subfr[b] = sum_squared;
        }
        self.noise_levels(&xnrg);

        let mut sum_squared = 0_i32;
        let mut input_tilt = 0_i32;
        let mut nrg_to_noise_q8 = [0_i32; BANDS];
        for b in 0..BANDS {
            let speech_nrg = xnrg[b] - self.nl[b];
            if speech_nrg > 0 {
                nrg_to_noise_q8[b] = if xnrg[b] as u32 & 0xFF80_0000 == 0 {
                    lshift(xnrg[b], 8) / (self.nl[b] + 1)
                } else {
                    xnrg[b] / ((self.nl[b] >> 8) + 1)
                };
                let mut snr_q7 = lin2log(nrg_to_noise_q8[b]) - 8 * 128;
                sum_squared = smlabb(sum_squared, snr_q7, snr_q7);
                if speech_nrg < (1 << 20) {
                    snr_q7 = smulwb(lshift(sqrt_approx(speech_nrg), 6), snr_q7);
                }
                input_tilt = smlawb(input_tilt, TILT_WEIGHTS[b], snr_q7);
            } else {
                nrg_to_noise_q8[b] = 256;
            }
        }
        sum_squared /= BANDS as i32;
        let p_snr_db_q7 = i32::from((3 * sqrt_approx(sum_squared)) as i16);
        let mut sa_q15 = sigm_q15(smulwb(SNR_FACTOR_Q16, p_snr_db_q7) - NEGATIVE_OFFSET_Q5);
        let input_tilt_q15 = lshift(sigm_q15(input_tilt) - 16384, 1);

        let mut speech_nrg = 0_i32;
        for b in 0..BANDS {
            speech_nrg += (b as i32 + 1) * ((xnrg[b] - self.nl[b]) >> 4);
        }
        if frame_length == 20 * fs_khz {
            speech_nrg >>= 1;
        }
        if speech_nrg <= 0 {
            sa_q15 >>= 1;
        } else if speech_nrg < 16384 {
            speech_nrg = sqrt_approx(lshift(speech_nrg, 16));
            sa_q15 = smulwb(32768 + speech_nrg, sa_q15);
        }
        let speech_activity_q8 = (sa_q15 >> 7).min(255);

        let mut smooth_coef_q16 = smulwb(SNR_SMOOTH_COEF_Q18, smulwb(sa_q15, sa_q15));
        if frame_length == 10 * fs_khz {
            smooth_coef_q16 >>= 1;
        }
        let mut input_quality_bands_q15 = [0; BANDS];
        for b in 0..BANDS {
            self.nrg_ratio_smth_q8[b] = smlawb(
                self.nrg_ratio_smth_q8[b],
                nrg_to_noise_q8[b] - self.nrg_ratio_smth_q8[b],
                smooth_coef_q16,
            );
            let snr_q7 = 3 * (lin2log(self.nrg_ratio_smth_q8[b]) - 8 * 128);
            input_quality_bands_q15[b] = sigm_q15((snr_q7 - 16 * 128) >> 4);
        }
        VadOutput {
            speech_activity_q8,
            input_tilt_q15,
            input_quality_bands_q15,
        }
    }

    /// `silk_VAD_GetNoiseLevels`.
    fn noise_levels(&mut self, px: &[i32; BANDS]) {
        let min_coef = if self.counter < 1000 {
            let coef = i32::from(i16::MAX) / ((self.counter >> 4) + 1);
            self.counter += 1;
            coef
        } else {
            0
        };
        for k in 0..BANDS {
            let nl = self.nl[k];
            let nrg = add_pos_sat32(px[k], self.noise_level_bias[k]);
            let inv_nrg = i32::MAX / nrg;
            let coef = if nrg > lshift(nl, 3) {
                NOISE_LEVEL_SMOOTH_COEF_Q16 >> 3
            } else if nrg < nl {
                NOISE_LEVEL_SMOOTH_COEF_Q16
            } else {
                smulwb(smulww(inv_nrg, nl), NOISE_LEVEL_SMOOTH_COEF_Q16 << 1)
            }
            .max(min_coef);
            self.inv_nl[k] = smlawb(self.inv_nl[k], inv_nrg - self.inv_nl[k], coef);
            self.nl[k] = (i32::MAX / self.inv_nl[k]).min(0x00FF_FFFF);
        }
    }
}
