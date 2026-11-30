//! Per-subframe SILK gains (libopus `process_gains_FIX.c`, `gain_quant.c`).
//!
//! libopus sets each 5 ms subframe's quantization gain from that subframe's
//! residual energy and codes the later subframes as deltas from the previous
//! one. A frame whose energy changes inside it (an onset, a decay, or the
//! stereo predictor's interpolation) then keeps a fine step where the signal
//! is small instead of one compromise step for the whole frame.

use crate::silk::SilkDecoder;

const MIN_DELTA: i32 = -4;
const MAX_DELTA: i32 = 36;
const LEVELS: i32 = 64;
/// Lowest relative gain offset planned (about 55 dB below the loudest).
const MIN_OFFSET: i32 = -40;
/// Smallest intra-frame gain step (index units, about 8 dB) that is planned.
const STEP: i32 = 6;
/// Index the offsets are measured from (keeps every probe within 0..64).
const REFERENCE: i32 = 48;

/// Gain-index offsets (at most zero) of each subframe relative to the
/// loudest one, from the subframes' LPC residual energies (libopus derives
/// its gains from the prediction residual), or `None` when the frame is flat
/// to within one index step.
pub(super) fn plan(input: &[i32], lpc: &[i16], subframes: usize) -> Option<Vec<i32>> {
    let length = input.len() / subframes;
    let residual: Vec<i64> = (0..input.len())
        .map(|t| {
            let prediction: i64 = lpc
                .iter()
                .enumerate()
                .take(t)
                .map(|(j, &a)| i64::from(input[t - 1 - j]) * i64::from(a))
                .sum();
            i64::from(input[t]) - (prediction >> 12)
        })
        .collect();
    let energies: Vec<i128> = residual
        .chunks_exact(length)
        .map(|chunk| chunk.iter().map(|&x| i128::from(x).pow(2)).sum::<i128>() + 1)
        .collect();
    let loudest = *energies.iter().max()?;
    let reference = i128::from(SilkDecoder::dequantize_gain(REFERENCE)).pow(2);
    let offsets: Vec<i32> = energies
        .iter()
        .map(|&energy| {
            // Gain tracks amplitude: match the squared gain ratio to the
            // energy ratio with the transmitted gain table (exact integers).
            let target = (energy << 24) / loudest;
            (MIN_OFFSET..=0)
                .min_by_key(|&offset| {
                    let gain = i128::from(SilkDecoder::dequantize_gain(REFERENCE + offset));
                    (((gain * gain) << 24) / reference - target).abs()
                })
                .unwrap_or(0)
        })
        .collect();
    // Only a real energy step inside the frame (an onset, a decay or the
    // stereo predictor's ramp) is worth the delta-coded gains here.
    offsets
        .iter()
        .any(|&offset| offset <= -STEP)
        .then_some(offsets)
}

/// Codes the gains `base + offsets[k]` as libopus does: the first index
/// absolutely (no lower than 16 below `previous`, as the decoder allows), the
/// rest as limited deltas with the double step for large increases. Returns
/// the decoded per-subframe indices and the delta symbols of subframes 1...
pub(super) fn code(base: i32, offsets: &[i32], previous: i32) -> (Vec<i32>, Vec<usize>) {
    let mut decoded = Vec::with_capacity(offsets.len());
    let mut symbols = Vec::with_capacity(offsets.len().saturating_sub(1));
    let mut current = (base + offsets[0]).clamp((previous - 16).max(0), LEVELS - 1);
    decoded.push(current);
    for &offset in &offsets[1..] {
        let desired = (base + offset).clamp(0, LEVELS - 1);
        let threshold = 2 * MAX_DELTA - LEVELS + current;
        let mut delta = desired - current;
        if delta > threshold {
            delta = threshold + ((delta - threshold + 1) >> 1);
        }
        delta = delta.clamp(MIN_DELTA, MAX_DELTA);
        current += if delta > threshold {
            (delta << 1) - threshold
        } else {
            delta
        };
        current = current.clamp(0, LEVELS - 1);
        decoded.push(current);
        symbols.push((delta - MIN_DELTA) as usize);
    }
    (decoded, symbols)
}

/// `silk_lin2log` for wide energies: log2 in Q7 with libopus's fractional
/// approximation.
fn lin2log(x: u128) -> i64 {
    let x = x.max(1);
    let exponent = 127 - i64::from(x.leading_zeros());
    let fraction = if exponent >= 7 {
        (x >> (exponent - 7)) & 0x7f
    } else {
        (x << (7 - exponent)) & 0x7f
    } as i64;
    fraction + (((fraction * (128 - fraction)) * 179) >> 16) + (exponent << 7)
}

/// libopus's sparseness test for unvoiced frames (`noise_shape_analysis_FIX.c`):
/// a residual whose 2 ms energies vary little uses the high quantization
/// offset (`quantOffsetType` 1).
pub(super) fn stationary(input: &[i32], rate_khz: usize, subframes: usize) -> bool {
    const ENERGY_VARIATION_THRESHOLD_Q7: i64 = 77; // 0.6 in Q7
    let length = 2 * rate_khz;
    let segments = 5 * subframes / 2;
    let logs: Vec<i64> = input
        .chunks_exact(length)
        .take(segments)
        .map(|chunk| {
            lin2log(
                chunk
                    .iter()
                    .map(|&x| (i128::from(x) * i128::from(x)) as u128)
                    .sum::<u128>()
                    + length as u128,
            )
        })
        .collect();
    let variation: i64 = logs.windows(2).map(|pair| (pair[1] - pair[0]).abs()).sum();
    variation <= ENERGY_VARIATION_THRESHOLD_Q7 * (segments as i64 - 1)
}
