//! Stereo mid/side prediction (libopus `stereo_LR_to_MS.c`,
//! `stereo_find_predictor.c`, `stereo_quant_pred.c`, `stereo_encode_pred.c`)
//! and the matching decoder reconstruction (`stereo_MS_to_LR.c`).
//!
//! The decoder rebuilds the side signal as the coded side residual plus
//! weighted low-pass and full-band mid. Coding only that residual moves
//! correlated side energy into the mid channel, as libopus does.

use crate::silk::constants::STEREO_WEIGHT_TABLE_Q13;

/// Samples over which the decoder interpolates from the previous predictors.
const INTERPOLATION_MS: usize = 8;
const SUB_STEPS: i32 = 5;

/// Stereo predictor state shared by the encoder and the decoder model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StereoState {
    /// Last two input mid samples, then last two input side samples.
    pub(super) input: [i32; 4],
    /// Decoder predictors (Q13) before and after the last committed frame.
    pub(super) predictors: [[i32; 2]; 2],
    /// Decoded mid sample preceding the last committed frame.
    pub(super) mid_tail: i32,
}

/// One frame's quantized predictors and search weights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StereoWeights {
    /// Quantization indices `ix[n][0..3]` as `silk_stereo_quant_pred` emits.
    pub(super) indices: [[usize; 3]; 2],
    /// Decoder predictors in Q13: low-pass minus full-band, then full-band.
    pub(super) predictors: [i32; 2],
    /// Mid and side-residual squared-error weights for the quantizer search.
    pub(super) weights: [i128; 2],
}

/// Indices of the exactly zero predictor pair.
pub(super) const ZERO_INDICES: [[usize; 3]; 2] = [[1, 2, 2], [1, 2, 2]];

const fn smulwb(a: i32, b: i32) -> i32 {
    ((a as i64 * (b as i16) as i64) >> 16) as i32
}

fn least_squares(basis: &[i32], target: &[i32]) -> i32 {
    let energy: i128 = basis.iter().map(|&x| i128::from(x) * i128::from(x)).sum();
    let correlation: i128 = basis
        .iter()
        .zip(target)
        .map(|(&x, &y)| i128::from(x) * i128::from(y))
        .sum();
    if energy == 0 {
        return 0;
    }
    let rounded = (correlation * 8192 * 2 + energy).div_euclid(2 * energy);
    rounded.clamp(-(1 << 14), 1 << 14) as i32
}

/// `silk_stereo_quant_pred`: brute-force quantization of both predictors.
fn quantize(predictors: [i32; 2]) -> ([[usize; 3]; 2], [i32; 2]) {
    let mut indices = [[0_usize; 3]; 2];
    let mut quantized = [0_i32; 2];
    for n in 0..2 {
        let mut minimum = i32::MAX;
        'search: for i in 0..STEREO_WEIGHT_TABLE_Q13.len() - 1 {
            let low = i32::from(STEREO_WEIGHT_TABLE_Q13[i]);
            let step = smulwb(i32::from(STEREO_WEIGHT_TABLE_Q13[i + 1]) - low, 6554);
            for j in 0..SUB_STEPS {
                let level = low + step * (2 * j + 1);
                let error = (predictors[n] - level).abs();
                if error < minimum {
                    minimum = error;
                    quantized[n] = level;
                    indices[n] = [i, j as usize, 0];
                } else {
                    break 'search;
                }
            }
        }
        indices[n][2] = indices[n][0] / 3;
        indices[n][0] -= indices[n][2] * 3;
    }
    (indices, [quantized[0] - quantized[1], quantized[1]])
}

/// Predictor applied to frame sample `t` (decoder `silk_stereo_MS_to_LR`).
fn interpolated(previous: [i32; 2], current: [i32; 2], rate_khz: usize, t: usize) -> [i32; 2] {
    let length = INTERPOLATION_MS * rate_khz;
    // The decoder emits sample t at loop step t + 1; step n uses n + 1 deltas.
    if t + 1 >= length {
        return current;
    }
    let denominator = ((1_i32 << 16) / length as i32) as i16;
    [0, 1].map(|k| {
        let delta = ((current[k] - previous[k]) * i32::from(denominator) + (1 << 15)) >> 16;
        previous[k] + delta * (t as i32 + 2)
    })
}

fn predicted_side(side: i32, mid: [i32; 3], predictors: [i32; 2], sign: i32) -> i32 {
    let low = (mid[0] + mid[2] + (mid[1] << 1)) << 9;
    let sum = (side << 8)
        + smulwb(low, sign * predictors[0])
        + smulwb(mid[1] << 11, sign * predictors[1]);
    (((sum >> 7) + 1) >> 1).clamp(i32::from(i16::MIN), i32::from(i16::MAX))
}

impl StereoState {
    /// Finds and quantizes this frame's predictors from input mid and side, or
    /// `None` when they quantize to zero (then the side signal is coded as is).
    pub(super) fn analyze(
        &self,
        mid: &[i32],
        side: &[i32],
        energies: [i128; 2],
    ) -> Option<StereoWeights> {
        let length = mid.len();
        let extended = |history: &[i32], signal: &[i32]| {
            let mut buffer = history.to_vec();
            buffer.extend_from_slice(signal);
            buffer
        };
        let mid_buffer = extended(&self.input[..2], mid);
        let side_buffer = extended(&self.input[2..], side);
        let split = |buffer: &[i32]| -> (Vec<i32>, Vec<i32>) {
            (0..length)
                .map(|n| {
                    let sum = buffer[n] + buffer[n + 2] + 2 * buffer[n + 1];
                    let low = (sum + 2) >> 2;
                    (low, buffer[n + 1] - low)
                })
                .unzip()
        };
        let (low_mid, high_mid) = split(&mid_buffer);
        let (low_side, high_side) = split(&side_buffer);
        let raw = [
            least_squares(&low_mid, &low_side),
            least_squares(&high_mid, &high_side),
        ];
        let (indices, predictors) = quantize(raw);
        if indices == ZERO_INDICES {
            return None;
        }
        // Left error ~ (1 + p) mid error + residual error, right error
        // ~ (1 - p) mid error - residual error. Weight each by the inverse of
        // its channel energy (scaled by both energies) so the search ranks
        // the per-channel relative reconstruction error.
        let p = i128::from(least_squares(mid, side));
        let [left, right] = energies.map(|energy| energy.max(1));
        let weights = [
            (8192 + p).pow(2) * right + (8192 - p).pow(2) * left,
            8192_i128.pow(2) * (left + right),
        ];
        Some(StereoWeights {
            indices,
            predictors,
            weights,
        })
    }

    /// Open-loop side residual the decoder adds the predicted mid to.
    pub(super) fn residual(
        &self,
        mid: &[i32],
        side: &[i32],
        weights: &StereoWeights,
        rate_khz: usize,
    ) -> Vec<i32> {
        let length = mid.len();
        (0..length)
            .map(|t| {
                let previous = if t == 0 { self.input[1] } else { mid[t - 1] };
                let next = mid[(t + 1).min(length - 1)];
                let predictors = interpolated(self.predictors[1], weights.predictors, rate_khz, t);
                predicted_side(side[t], [previous, mid[t], next], predictors, -1)
            })
            .collect()
    }

    /// Decoded side of the last committed frame from decoded mid and residual.
    pub(super) fn reconstruct_side(
        &self,
        mid: &[i16],
        residual: &[i16],
        rate_khz: usize,
    ) -> Vec<i32> {
        let length = mid.len();
        if self.predictors == [[0; 2]; 2] {
            return residual.iter().map(|&x| i32::from(x)).collect();
        }
        (0..length)
            .map(|t| {
                let previous = if t == 0 {
                    self.mid_tail
                } else {
                    i32::from(mid[t - 1])
                };
                let next = i32::from(mid[(t + 1).min(length - 1)]);
                let predictors = interpolated(self.predictors[0], self.predictors[1], rate_khz, t);
                predicted_side(
                    i32::from(residual[t]),
                    [previous, i32::from(mid[t]), next],
                    predictors,
                    1,
                )
            })
            .collect()
    }

    /// Records the input tail for the next frame's predictor analysis.
    pub(super) const fn push_input(&mut self, mid: &[i32], side: &[i32]) {
        let length = mid.len();
        self.input = [
            mid[length - 2],
            mid[length - 1],
            side[length - 2],
            side[length - 1],
        ];
    }
}

/// `silk_stereo_encode_pred` symbols: joint stage, then per-predictor stages.
pub(super) const fn symbols(indices: &[[usize; 3]; 2]) -> [usize; 5] {
    [
        5 * indices[0][2] + indices[1][2],
        indices[0][0],
        indices[0][1],
        indices[1][0],
        indices[1][1],
    ]
}
