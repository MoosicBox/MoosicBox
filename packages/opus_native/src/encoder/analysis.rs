//! Integer CELT low-overlap MDCT analysis with a mixed-radix FFT.
//! Folding and rotations follow libopus `mdct.c`. Signal values retain twelve
//! fractional bits, coefficients use Q15, and FFT accumulation uses i64.
//! Only the normalized PCM input boundary performs floating-point arithmetic.
use crate::celt::fixed_point::{celt_cos_norm, celt_sqrt, pshr32};

#[derive(Clone)]
pub(super) struct Analysis {
    overlap: Vec<Vec<i32>>,
    preemphasis: Vec<i32>,
    /// Peak magnitude of the previous call's final 120 input samples per
    /// channel, as libopus `overlap_max` (for the CELT silence decision).
    tail_max: u32,
}

/// Half a 16-bit PCM step in the analysis input's 12 fractional bits.
const HALF_LSB: u32 = 1 << 11;

fn mul(value: i32, coefficient: i16) -> i32 {
    ((i64::from(value) * i64::from(coefficient)) >> 15) as i32
}
fn cosine(numerator: i32, denominator: i32) -> i16 {
    celt_cos_norm(
        ((i64::from(numerator) * 131_072 + i64::from(denominator / 2)) / i64::from(denominator))
            as i32,
    )
}

impl Analysis {
    pub(super) fn new(channels: usize) -> Self {
        Self {
            overlap: vec![vec![0; 120]; channels],
            preemphasis: vec![0; channels],
            tail_max: 0,
        }
    }

    /// libopus CELT silence decision: the frame and the previous frame's
    /// overlap tail are digitally silent. Fixed-point libopus tests its 16-bit
    /// input (`sample_max == 0`). Native input is normalized PCM, possibly
    /// interpolated from a lower rate: a frame is silent when every analysis
    /// sample rounds to zero at 16 bits (below half an LSB), which also
    /// ignores interpolation ringing beside an isolated small sample.
    /// Call before transforming the frame.
    pub(super) fn silent(&self, pcm: &[i32]) -> bool {
        self.tail_max < HALF_LSB && pcm.iter().all(|&x| x.unsigned_abs() < HALF_LSB)
    }

    /// Analyze attacks with independent 2.5 ms MDCTs, interleaved by frequency
    /// exactly as `compute_mdcts` in the pinned CELT encoder. The ordinary
    /// transform remains available for hybrid and long-window callers.
    pub(super) fn transform_celt(
        &mut self,
        pcm: &[i32],
        allow_transient: bool,
    ) -> (Vec<Vec<i32>>, bool) {
        let channels = self.overlap.len();
        let frames = pcm.len() / channels;
        let transient = allow_transient && frames > 120 && self.transient_analysis(pcm);
        if !transient {
            return (self.transform(pcm), false);
        }
        self.short_transform(pcm)
    }

    pub(super) fn short_transform(&mut self, pcm: &[i32]) -> (Vec<Vec<i32>>, bool) {
        let channels = self.overlap.len();
        let frames = pcm.len() / channels;
        let blocks = frames / 120;
        let mut spectrum = vec![vec![0; frames]; channels];
        for (block, input) in pcm.chunks_exact(120 * channels).enumerate() {
            let short = self.transform(input);
            for (output, short) in spectrum.iter_mut().zip(short) {
                for (bin, value) in short.into_iter().enumerate() {
                    output[bin * blocks + block] = value;
                }
            }
        }
        (spectrum, true)
    }

    /// Port of the fixed-point libopus `transient_analysis` (`celt_encoder.c`)
    /// on the pre-emphasized frame plus its 120-sample overlap: a
    /// level-relative temporal noise-to-mask ratio with 6.7 dB/ms forward and
    /// 13.9 dB/ms backward masking, transient when the metric exceeds 200.
    /// Weak transients (low-rate hybrid only in libopus) and the very-low-
    /// frequency tone exception are not used by native CELT packets.
    pub(super) fn transient_analysis(&self, pcm: &[i32]) -> bool {
        let channels = self.overlap.len();
        // Planar pre-emphasized input, as libopus `in` (overlap, then frame).
        let input: Vec<Vec<i32>> = (0..channels)
            .map(|channel| {
                let mut memory = self.preemphasis[channel];
                let mut input = self.overlap[channel].clone();
                for frame in pcm.chunks_exact(channels) {
                    input.push(frame[channel] - memory);
                    memory = mul(frame[channel], 27853);
                }
                input
            })
            .collect();
        transient_planar(&input)
    }

    pub(super) fn transform(&mut self, pcm: &[i32]) -> Vec<Vec<i32>> {
        let channels = self.overlap.len();
        self.tail_max = pcm[pcm.len().saturating_sub(120 * channels)..]
            .iter()
            .map(|x| x.unsigned_abs())
            .max()
            .unwrap_or(0);
        let n = pcm.len() / channels;
        let quarter = n / 2;
        let mut result = Vec::with_capacity(channels);
        let window: Vec<i16> = (0..120)
            .map(|i| {
                let s = i64::from(celt_cos_norm(32768 - (2 * i + 1) * 32768 / 240));
                celt_cos_norm(32768 - ((s * s + 16384) >> 15) as i32)
            })
            .collect();
        for channel in 0..channels {
            let mut input = self.overlap[channel].clone();
            for frame in pcm.chunks_exact(channels) {
                let value = frame[channel];
                input.push(value - self.preemphasis[channel]);
                self.preemphasis[channel] = mul(value, 27853);
            }
            self.overlap[channel].copy_from_slice(&input[n..n + 120]);
            let mut folded = vec![0; n];
            for i in 0..quarter {
                let p1 = 60 + 2 * i;
                let p2 = n + 59 - 2 * i;
                if i < 30 {
                    folded[2 * i] =
                        mul(input[p1 + n], window[59 - 2 * i]) + mul(input[p2], window[60 + 2 * i]);
                    folded[2 * i + 1] =
                        mul(input[p1], window[60 + 2 * i]) - mul(input[p2 - n], window[59 - 2 * i]);
                } else if i < quarter - 30 {
                    folded[2 * i] = input[p2];
                    folded[2 * i + 1] = input[p1];
                } else {
                    let j = 2 * (i - (quarter - 30));
                    folded[2 * i] =
                        -mul(input[p1 - n], window[j]) + mul(input[p2], window[119 - j]);
                    folded[2 * i + 1] =
                        mul(input[p1], window[119 - j]) + mul(input[p2 + n], window[j]);
                }
            }
            let mut pre = vec![(0, 0); quarter];
            for i in 0..quarter {
                let t0 = cosine(8 * i as i32 + 1, (16 * n) as i32);
                let t1 = cosine(8 * (quarter + i) as i32 + 1, (16 * n) as i32);
                pre[i] = (
                    (mul(folded[2 * i], t0) - mul(folded[2 * i + 1], t1)) / quarter as i32,
                    (mul(folded[2 * i + 1], t0) + mul(folded[2 * i], t1)) / quarter as i32,
                );
            }
            let transformed = fft(&pre);
            let mut output = vec![0; n];
            for (k, &(re, im)) in transformed.iter().enumerate() {
                let t0 = cosine(8 * k as i32 + 1, (16 * n) as i32);
                let t1 = cosine(8 * (quarter + k) as i32 + 1, (16 * n) as i32);
                output[2 * k] = mul(im, t1) - mul(re, t0);
                output[n - 1 - 2 * k] = mul(re, t1) + mul(im, t0);
            }
            result.push(output);
        }
        result
    }
}

/// Fixed-point libopus `transient_analysis` on planar pre-emphasized input
/// (12 fractional bits), returning the transient decision.
fn transient_planar(input: &[Vec<i32>]) -> bool {
    const INV_TABLE: [u8; 128] = [
        255, 255, 156, 110, 86, 70, 59, 51, 45, 40, 37, 33, 31, 28, 26, 25, 23, 22, 21, 20, 19, 18,
        17, 16, 16, 15, 15, 14, 13, 13, 12, 12, 12, 12, 11, 11, 11, 10, 10, 10, 9, 9, 9, 9, 9, 9,
        8, 8, 8, 8, 8, 7, 7, 7, 7, 7, 7, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5,
        5, 5, 5, 5, 5, 5, 5, 5, 5, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
        4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2,
    ];
    let ilog2 = |x: u64| 63 - x.leading_zeros() as i32;
    let len = input[0].len();
    let peak = input
        .iter()
        .flatten()
        .map(|x| u64::from(x.unsigned_abs()))
        .max()
        .unwrap_or(0);
    let in_shift = (ilog2(1 + peak) - 14).max(0);
    let len2 = len / 2;
    let mut mask_metric = 0;
    for channel in input {
        let (mut mem0, mut mem1) = (0_i32, 0_i32);
        let mut tmp = vec![0_i32; len];
        // High-pass filter: (1 - 2*z^-1 + z^-2) / (1 - z^-1 + .5*z^-2).
        for (i, &sample) in channel.iter().enumerate() {
            let x = sample >> in_shift;
            let y = mem0.wrapping_add(x);
            mem0 = mem1.wrapping_add(y).wrapping_sub(x.wrapping_shl(1));
            mem1 = x.wrapping_sub(y >> 1);
            tmp[i] = pshr32(y, 2).clamp(-32767, 32767);
        }
        // The filter memory is not propagated: the first samples are unreliable.
        tmp[..12].fill(0);
        let maximum = tmp
            .iter()
            .map(|x| x.unsigned_abs())
            .max()
            .unwrap_or(0)
            .max(1);
        let shift = 14 - ilog2(u64::from(maximum));
        for value in &mut tmp {
            *value = i32::from((*value << shift) as i16);
        }
        let mut mean = 0_i32;
        let mut mem0 = 0_i32;
        // Forward pass (post-echo threshold), grouping by two.
        for i in 0..len2 {
            let x2 = pshr32(tmp[2 * i] * tmp[2 * i] + tmp[2 * i + 1] * tmp[2 * i + 1], 4);
            mean += pshr32(x2, 12);
            mem0 += pshr32(x2 - mem0, 4);
            tmp[i] = i32::from(pshr32(mem0, 12) as i16);
        }
        // Backward pass (pre-echo threshold).
        let mut mem0 = 0_i32;
        let mut max_energy = 0_i32;
        for i in (0..len2).rev() {
            mem0 += pshr32((tmp[i] << 4) - mem0, 3);
            tmp[i] = i32::from(pshr32(mem0, 4) as i16);
            max_energy = max_energy.max(tmp[i]);
        }
        let frame_energy = i32::from(celt_sqrt(mean) as i16)
            * i32::from(celt_sqrt(i32::from(max_energy as i16) * ((len2 >> 1) as i32)) as i16);
        let norm = ((len2 as i32) << 20) / (1 + (frame_energy >> 1));
        let mut unmask = 0_i32;
        for i in (12..len2 - 5).step_by(4) {
            let id = ((i64::from(tmp[i] + 1) * i64::from(norm)) >> 15).clamp(0, 127);
            unmask += i32::from(INV_TABLE[id as usize]);
        }
        unmask = 64 * unmask * 4 / (6 * (len2 as i32 - 17));
        mask_metric = mask_metric.max(unmask);
    }
    mask_metric > 200
}

// CELT transform lengths have only factors 2, 3 and 5. Decimation in time
// reduces the direct transform to O(N log N), with deterministic Q15 twiddles.
fn fft(input: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let n = input.len();
    if n == 1 {
        return input.to_vec();
    }
    let radix = [2, 3, 5]
        .into_iter()
        .find(|factor| n.is_multiple_of(*factor))
        .unwrap_or(n);
    let stride = n / radix;
    let lanes: Vec<_> = (0..radix)
        .map(|lane| {
            let lane: Vec<_> = (0..stride).map(|i| input[radix * i + lane]).collect();
            fft(&lane)
        })
        .collect();
    (0..n)
        .map(|frequency| {
            let (mut real, mut imaginary) = (0_i64, 0_i64);
            for (lane, values) in lanes.iter().enumerate() {
                let (r, i) = values[frequency % stride];
                let phase = ((frequency * lane) % n) as i32;
                let cos = cosine(phase, n as i32);
                // Compute sine directly in Q17 phase, including N not divisible by 4.
                let sin = celt_cos_norm(32768 - ((i64::from(phase) * 131_072) / n as i64) as i32);
                real += i64::from(mul(r, cos) + mul(i, sin));
                imaginary += i64::from(mul(i, cos) - mul(r, sin));
            }
            (real as i32, imaginary as i32)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Analysis, cosine, fft, mul};
    use crate::celt::fixed_point::celt_cos_norm;

    #[test]
    fn frame_boundary_attack_uses_previous_quiet_packet() {
        for channels in [1, 2] {
            let mut analysis = Analysis::new(channels);
            let quiet = vec![0; 960 * channels];
            assert!(!analysis.transform_celt(&quiet, true).1);
            let mut attack = quiet.clone();
            for frame in 0..60 {
                attack[frame * channels + channels - 1] =
                    if frame % 2 == 0 { 1 << 26 } else { -(1 << 26) };
            }
            assert!(analysis.transform_celt(&attack, true).1);
        }
    }

    #[test]
    fn detector_history_advances_when_short_blocks_are_disabled() {
        let mut analysis = Analysis::new(2);
        assert!(analysis.overlap.iter().flatten().all(|&sample| sample == 0));
        assert_eq!(analysis.preemphasis, [0, 0]);
        let quiet = vec![0; 1920];
        assert!(!analysis.transform_celt(&quiet, false).1);
        let mut attack = quiet;
        for frame in 0..60 {
            attack[2 * frame + 1] = if frame % 2 == 0 { 1 << 26 } else { -(1 << 26) };
        }
        let mut independent = analysis.clone();
        let (_, transient) = analysis.transform_celt(&attack, true);
        assert!(transient);
        for block in attack.as_chunks::<240>().0 {
            independent.transform(block);
        }
        assert_eq!(analysis.overlap, independent.overlap);
        assert_eq!(analysis.preemphasis, independent.preemphasis);
        assert_eq!(analysis.tail_max, independent.tail_max);
    }

    #[test]
    fn steady_signal_and_silence_do_not_trigger_boundary_attacks() {
        let mut analysis = Analysis::new(2);
        let steady: Vec<_> = (0..960)
            .flat_map(|frame| {
                let value = if frame % 2 == 0 { 1 << 26 } else { -(1 << 26) };
                [value, -value]
            })
            .collect();
        // As libopus, the first frame after silence is an onset; once the
        // overlap holds the same steady signal, its frames are not transient.
        analysis.transform_celt(&steady, true);
        assert!(!analysis.transform_celt(&steady, true).1);
        assert!(!analysis.transform_celt(&steady, true).1);
        let mut quiet = Analysis::new(2);
        assert!(!quiet.transform_celt(&vec![0; 1920], true).1);
        assert!(!quiet.transform_celt(&vec![0; 1920], true).1);
    }

    #[test]
    fn transient_short_mdcts_preserve_frequency_order_and_history() {
        for channels in [1, 2] {
            for blocks in [2, 4, 8] {
                let mut pcm = vec![0; 120 * blocks * channels];
                for frame in 90..120 * blocks {
                    for channel in 0..channels {
                        pcm[frame * channels + channel] =
                            ((frame * 7919 + channel * 1237) % 10000) as i32 * 4096;
                    }
                }
                let mut analysis = Analysis::new(channels);
                let mut independent = analysis.clone();
                let (actual, transient) = analysis.transform_celt(&pcm, true);
                assert!(transient);
                for (block, input) in pcm.chunks_exact(120 * channels).enumerate() {
                    let expected = independent.transform(input);
                    for channel in 0..channels {
                        for bin in 0..120 {
                            assert_eq!(
                                actual[channel][bin * blocks + block],
                                expected[channel][bin]
                            );
                        }
                    }
                }
                let tail = vec![0; 120 * channels];
                assert_eq!(analysis.transform(&tail), independent.transform(&tail));
            }
        }
    }

    #[test]
    fn attack_detector_detects_one_sided_attack() {
        // libopus restarts its high-pass filter each frame, so (as in the
        // pinned C encoder) even a constant input is not a reliable "steady"
        // control; a one-sided attack on a DC background must be detected.
        let mut analysis = Analysis::new(2);
        analysis.transform(&vec![1 << 26; 960 * 2]);
        let mut pcm = vec![1 << 26; 960 * 2];
        for frame in 240..300 {
            pcm[2 * frame + 1] = if frame % 2 == 0 { 1 << 26 } else { -(1 << 26) };
        }
        assert!(analysis.transient_analysis(&pcm));
    }

    #[test]
    fn attack_detector_is_level_relative() {
        // As libopus: an onset one LSB high after silence is as transient as
        // a full-scale one; a steady tone at either level is not.
        for amplitude in [1 << 12, 1 << 26] {
            let analysis = Analysis::new(1);
            let mut onset = vec![0; 960];
            for (i, value) in onset.iter_mut().enumerate().skip(700) {
                *value = if i % 2 == 0 { amplitude } else { -amplitude };
            }
            assert!(analysis.transient_analysis(&onset), "{amplitude}");
            let steady: Vec<_> = (0..960)
                .map(|i| if i % 8 < 4 { amplitude } else { -amplitude })
                .collect();
            let mut primed = Analysis::new(1);
            primed.transform(&steady);
            assert!(!primed.transient_analysis(&steady), "{amplitude}");
        }
    }

    #[test]
    fn silence_includes_the_previous_overlap_tail() {
        let mut analysis = Analysis::new(2);
        assert!(analysis.silent(&vec![0; 960]));
        let mut tail = vec![0; 960];
        // Below half an LSB rounds to zero at 16 bits: still silent.
        tail[959] = 2047;
        assert!(analysis.silent(&tail));
        tail[959] = 1 << 12;
        assert!(!analysis.silent(&tail));
        analysis.transform(&tail);
        assert!(!analysis.silent(&vec![0; 960]));
        analysis.transform(&vec![0; 960]);
        assert!(analysis.silent(&vec![0; 960]));
    }

    #[test]
    fn mixed_radix_matches_independent_direct_dft() {
        for n in [60, 120, 240, 480] {
            let input: Vec<_> = (0..n)
                .map(|i| {
                    (
                        ((i * 7919 + 17) % 10000) as i32 - 5000,
                        ((i * 3571 + 13) % 12000) as i32 - 6000,
                    )
                })
                .collect();
            let actual = fft(&input);
            for (k, &(actual_r, actual_i)) in actual.iter().enumerate() {
                let (mut real, mut imaginary) = (0_i64, 0_i64);
                for (j, &(r, i)) in input.iter().enumerate() {
                    let phase = ((k * j) % n) as i32;
                    let cos = cosine(phase, n as i32);
                    let sin =
                        celt_cos_norm(32768 - ((i64::from(phase) * 131_072) / n as i64) as i32);
                    real += i64::from(mul(r, cos) + mul(i, sin));
                    imaginary += i64::from(mul(i, cos) - mul(r, sin));
                }
                // Each Q15 butterfly truncates by at most a few signal LSBs;
                // this bound scales with length, not with signal magnitude.
                assert!((i64::from(actual_r) - real).abs() < 2 * n as i64);
                assert!((i64::from(actual_i) - imaginary).abs() < 2 * n as i64);
            }
        }
    }
}
