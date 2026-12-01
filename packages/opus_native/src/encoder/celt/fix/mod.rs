//! Port of the pinned libopus fixed-point CELT encoder (`celt/celt_encoder.c`
//! and the encoder halves of `bands.c`, `quant_bands.c`, `rate.c`, `vq.c`,
//! `cwrs.c`, `pitch.c`, `celt_lpc.c`, `mdct.c`, `mathops.c`; Copyright
//! 2007-2010 Xiph.Org Foundation, CSIRO, Gregory Maxwell; BSD-3-Clause, see
//! bundled COPYING).
//!
//! [`CeltEncoder`] is `OpusCustomEncoder` for the standard 48 kHz mode with
//! `celt_encode_with_ec`, as built with `FIXED_POINT`, `DISABLE_FLOAT_API`
//! (no tonality analysis) and without `CUSTOM_MODES`, `ENABLE_QEXT`,
//! `ENABLE_RES24` or `RESYNTH`. The arithmetic follows the C bit for bit;
//! names keep the C identifiers. Surround masking (`OPUS_SET_ENERGY_MASK`)
//! and LFE coding, used only by multistream surround, are not ported.
//!
//! The port keeps libopus's loop structure, argument lists and short names so
//! it can be checked line by line against the C, hence the style allowances
//! below for the whole module tree.
#![allow(
    dead_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    clippy::explicit_counter_loop,
    clippy::many_single_char_names,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::struct_excessive_bools,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::fn_params_excessive_bools,
    clippy::precedence,
    clippy::approx_constant,
    clippy::int_plus_one,
    clippy::manual_midpoint,
    clippy::useless_let_if_seq,
    clippy::struct_field_names,
    clippy::bool_to_int_with_if,
    clippy::range_plus_one,
    clippy::needless_late_init,
    clippy::missing_const_for_fn
)]

mod analysis;
mod bands;
mod macros;
mod mathops;
mod mdct;
mod pitch;
mod quant_bands;
mod rate;
mod tables;
#[cfg(test)]
pub mod tests;
mod vq;

use analysis::{
    Dynalloc, Vbr, alloc_trim_analysis, comb_filter, compute_vbr, dynalloc_analysis,
    patch_transient_decision, stereo_analysis, tf_analysis, tone_detect, transient_analysis,
};
use bands::{
    QuantAllBands, compute_band_energies, hysteresis_decision, normalise_bands, quant_all_bands,
    spreading_decision,
};
use macros::{
    BITRES, DB_SHIFT, SIG_SHIFT, celt_maxabs16, ec_ilog, extract16, gconst, mult16_16_q14,
    mult16_16_q15, mult16_32_q15, qconst16, qconst32, shl32,
};
use mathops::celt_rcp;
#[cfg(feature = "silk")]
pub use mathops::{celt_exp2, celt_sqrt, frac_div32};
use pitch::{pitch_downsample, pitch_search, remove_doubling};
use quant_bands::{amp2log2, quant_coarse_energy, quant_energy_finalise, quant_fine_energy};
use rate::clt_compute_allocation;
use tables::{
    CACHE_CAPS50, COMBFILTER_MAXPERIOD, COMBFILTER_MINPERIOD, EBANDS, EFF_EBANDS, MAX_LM,
    NB_EBANDS, OVERLAP, PREEMPH0, SHORT_MDCT_SIZE, SPREAD_AGGRESSIVE, SPREAD_ICDF, SPREAD_NONE,
    SPREAD_NORMAL, TAPSET_ICDF, TF_SELECT_TABLE, TRIM_ICDF,
};

use crate::range::RangeEncoder;

/// `OPUS_BITRATE_MAX`.
pub const BITRATE_MAX: i32 = -1;

/// `SILKInfo`, passed to CELT in Hybrid mode.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SilkInfo {
    /// SILK signal type of the frame (2 = voiced).
    pub signal_type: i32,
    /// SILK quantization offset.
    pub offset: i32,
}

/// Errors of [`CeltEncoder::encode_with_ec`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CeltError {
    /// `OPUS_BAD_ARG`.
    BadArg,
    /// `OPUS_INTERNAL_ERROR` (range coder overflow).
    Internal,
}

/// `OpusCustomEncoder` (standard mode).
#[derive(Clone, Debug)]
pub struct CeltEncoder {
    channels: usize,
    stream_channels: usize,
    force_intra: bool,
    disable_pf: bool,
    complexity: i32,
    upsample: usize,
    start: usize,
    end: usize,
    bitrate: i32,
    vbr: bool,
    constrained_vbr: bool,
    loss_rate: i32,
    lsb_depth: i32,
    disable_inv: bool,

    rng: u32,
    spread_decision: i32,
    delayed_intra: i32,
    tonal_average: i32,
    last_coded_bands: usize,
    hf_average: i32,
    tapset_decision: i32,
    prefilter_period: usize,
    prefilter_gain: i32,
    prefilter_tapset: usize,
    consec_transient: i32,
    silk_info: SilkInfo,
    preemph_mem_e: [i32; 2],
    preemph_mem_d: [i32; 2],
    vbr_reservoir: i32,
    vbr_drift: i32,
    vbr_offset: i32,
    vbr_count: i32,
    overlap_max: i32,
    stereo_saving: i32,
    intensity: usize,
    spec_avg: i32,
    in_mem: Vec<i32>,
    prefilter_mem: Vec<i32>,
    old_band_e: Vec<i32>,
    old_log_e: Vec<i32>,
    old_log_e2: Vec<i32>,
    energy_error: Vec<i32>,
}

impl CeltEncoder {
    /// `celt_encoder_init` for `channels` (1 or 2) at `sampling_rate`
    /// (8, 12, 16, 24 or 48 kHz).
    ///
    /// # Errors
    /// * [`CeltError::BadArg`] for an unsupported channel count or rate.
    pub fn new(sampling_rate: u32, channels: usize) -> Result<Self, CeltError> {
        let upsample = match sampling_rate {
            48000 => 1,
            24000 => 2,
            16000 => 3,
            12000 => 4,
            8000 => 6,
            _ => return Err(CeltError::BadArg),
        };
        if !(1..=2).contains(&channels) {
            return Err(CeltError::BadArg);
        }
        let mut st = Self {
            channels,
            stream_channels: channels,
            force_intra: false,
            disable_pf: false,
            complexity: 5,
            upsample,
            start: 0,
            end: EFF_EBANDS,
            bitrate: BITRATE_MAX,
            vbr: false,
            constrained_vbr: true,
            loss_rate: 0,
            lsb_depth: 24,
            disable_inv: false,
            rng: 0,
            spread_decision: 0,
            delayed_intra: 0,
            tonal_average: 0,
            last_coded_bands: 0,
            hf_average: 0,
            tapset_decision: 0,
            prefilter_period: 0,
            prefilter_gain: 0,
            prefilter_tapset: 0,
            consec_transient: 0,
            silk_info: SilkInfo::default(),
            preemph_mem_e: [0; 2],
            preemph_mem_d: [0; 2],
            vbr_reservoir: 0,
            vbr_drift: 0,
            vbr_offset: 0,
            vbr_count: 0,
            overlap_max: 0,
            stereo_saving: 0,
            intensity: 0,
            spec_avg: 0,
            in_mem: Vec::new(),
            prefilter_mem: Vec::new(),
            old_band_e: Vec::new(),
            old_log_e: Vec::new(),
            old_log_e2: Vec::new(),
            energy_error: Vec::new(),
        };
        st.reset();
        Ok(st)
    }

    /// `OPUS_RESET_STATE`.
    pub fn reset(&mut self) {
        let cc = self.channels;
        self.rng = 0;
        self.spread_decision = SPREAD_NORMAL;
        self.delayed_intra = 1;
        self.tonal_average = 256;
        self.last_coded_bands = 0;
        self.hf_average = 0;
        self.tapset_decision = 0;
        self.prefilter_period = 0;
        self.prefilter_gain = 0;
        self.prefilter_tapset = 0;
        self.consec_transient = 0;
        self.silk_info = SilkInfo::default();
        self.preemph_mem_e = [0; 2];
        self.preemph_mem_d = [0; 2];
        self.vbr_reservoir = 0;
        self.vbr_drift = 0;
        self.vbr_offset = 0;
        self.vbr_count = 0;
        self.overlap_max = 0;
        self.stereo_saving = 0;
        self.intensity = 0;
        self.spec_avg = 0;
        self.in_mem = vec![0; cc * OVERLAP];
        self.prefilter_mem = vec![0; cc * COMBFILTER_MAXPERIOD];
        self.old_band_e = vec![0; cc * NB_EBANDS];
        self.old_log_e = vec![-gconst(28.0); cc * NB_EBANDS];
        self.old_log_e2 = vec![-gconst(28.0); cc * NB_EBANDS];
        self.energy_error = vec![0; cc * NB_EBANDS];
    }

    /// `OPUS_SET_COMPLEXITY` (0..=10).
    pub const fn set_complexity(&mut self, complexity: i32) {
        self.complexity = complexity;
    }

    /// `CELT_SET_START_BAND`.
    pub const fn set_start_band(&mut self, start: usize) {
        self.start = start;
    }

    /// `CELT_SET_END_BAND`.
    pub const fn set_end_band(&mut self, end: usize) {
        self.end = end;
    }

    /// `CELT_SET_PREDICTION` (0..=2).
    pub const fn set_prediction(&mut self, value: i32) {
        self.disable_pf = value <= 1;
        self.force_intra = value == 0;
    }

    /// `OPUS_SET_PACKET_LOSS_PERC`.
    pub const fn set_packet_loss_perc(&mut self, value: i32) {
        self.loss_rate = value;
    }

    /// `OPUS_SET_VBR_CONSTRAINT`.
    pub const fn set_vbr_constraint(&mut self, value: bool) {
        self.constrained_vbr = value;
    }

    /// `OPUS_SET_VBR`.
    pub const fn set_vbr(&mut self, value: bool) {
        self.vbr = value;
    }

    /// `OPUS_SET_BITRATE` (bits per second, or [`BITRATE_MAX`]).
    pub fn set_bitrate(&mut self, value: i32) {
        self.bitrate = if value == BITRATE_MAX {
            value
        } else {
            value.min(260_000 * self.channels as i32)
        };
    }

    /// `CELT_SET_CHANNELS` (stream channels, 1 or 2).
    pub const fn set_stream_channels(&mut self, value: usize) {
        self.stream_channels = value;
    }

    /// `OPUS_SET_LSB_DEPTH` (8..=24).
    pub const fn set_lsb_depth(&mut self, value: i32) {
        self.lsb_depth = value;
    }

    /// `OPUS_SET_PHASE_INVERSION_DISABLED`.
    pub const fn set_phase_inversion_disabled(&mut self, value: bool) {
        self.disable_inv = value;
    }

    /// `CELT_SET_SILK_INFO`.
    pub const fn set_silk_info(&mut self, info: SilkInfo) {
        self.silk_info = info;
    }

    /// `OPUS_GET_FINAL_RANGE`.
    #[must_use]
    pub const fn final_range(&self) -> u32 {
        self.rng
    }

    /// `celt_encode_with_ec` with `enc == NULL`: encode one frame of
    /// interleaved `opus_res` (16-bit) PCM into a packet of at most
    /// `nb_compressed_bytes` bytes.
    ///
    /// # Errors
    /// * [`CeltError::BadArg`] for an invalid frame size or budget.
    /// * [`CeltError::Internal`] if the range coder overflowed.
    pub fn encode(
        &mut self,
        pcm: &[i16],
        frame_size: usize,
        nb_compressed_bytes: usize,
    ) -> Result<Vec<u8>, CeltError> {
        if nb_compressed_bytes < 2 {
            return Err(CeltError::BadArg);
        }
        let mut enc =
            RangeEncoder::new(nb_compressed_bytes.min(1275)).map_err(|_| CeltError::BadArg)?;
        self.encode_impl(pcm, frame_size, nb_compressed_bytes, &mut enc, false)?;
        enc.finish().map_err(|_| CeltError::Internal)
    }

    /// `celt_encode_with_ec` with a shared range coder (Hybrid): continues
    /// `enc`, which the caller finishes (`ec_enc_done`). Returns the packet
    /// size in bytes (`nbCompressedBytes`).
    ///
    /// # Errors
    /// * [`CeltError::BadArg`] for an invalid frame size or budget.
    /// * [`CeltError::Internal`] if the range coder overflowed.
    pub fn encode_with_ec(
        &mut self,
        pcm: &[i16],
        frame_size: usize,
        nb_compressed_bytes: usize,
        enc: &mut RangeEncoder,
    ) -> Result<usize, CeltError> {
        if nb_compressed_bytes < 2 {
            return Err(CeltError::BadArg);
        }
        let n = self.encode_impl(pcm, frame_size, nb_compressed_bytes, enc, true)?;
        if enc.has_error() {
            return Err(CeltError::Internal);
        }
        Ok(n)
    }

    fn compute_mdcts(
        &self,
        short_blocks: usize,
        input: &[i32],
        out: &mut [i32],
        c: usize,
        lm: usize,
    ) {
        let cc = self.channels;
        let (b, n, shift) = if short_blocks != 0 {
            (short_blocks, SHORT_MDCT_SIZE, MAX_LM)
        } else {
            (1, SHORT_MDCT_SIZE << lm, MAX_LM - lm)
        };
        for ch in 0..cc {
            for bb in 0..b {
                let in_off = ch * (b * n + OVERLAP) + bb * n;
                mdct::clt_mdct_forward(&input[in_off..], &mut out[bb + ch * n * b..], shift, b);
            }
        }
        if cc == 2 && c == 1 {
            for i in 0..b * n {
                out[i] = (out[i] >> 1).wrapping_add(out[b * n + i] >> 1);
            }
        }
        if self.upsample != 1 {
            for ch in 0..c {
                let bound = b * n / self.upsample;
                for v in &mut out[ch * b * n..ch * b * n + bound] {
                    *v = v.wrapping_mul(self.upsample as i32);
                }
                out[ch * b * n + bound..(ch + 1) * b * n].fill(0);
            }
        }
    }

    /// `celt_preemphasis` for channel `ch` into `inp[..n]`.
    fn preemphasis(&mut self, pcm: &[i16], ch: usize, inp: &mut [i32], n: usize) {
        let cc = self.channels;
        let coef0 = PREEMPH0;
        let mut m = self.preemph_mem_e[ch];
        let nu = n / self.upsample;
        if self.upsample != 1 {
            inp[..n].fill(0);
        }
        for i in 0..nu {
            inp[i * self.upsample] = shl32(i32::from(pcm[cc * i + ch]), SIG_SHIFT);
        }
        for v in inp.iter_mut().take(n) {
            let x = *v;
            *v = x.wrapping_sub(m);
            m = mult16_32_q15(coef0, x);
        }
        self.preemph_mem_e[ch] = m;
    }

    fn run_prefilter(
        &mut self,
        input: &mut [i32],
        n: usize,
        prefilter_tapset: usize,
        enabled: bool,
        tf_estimate: i32,
        nb_available_bytes: i32,
        tone_freq: i32,
        toneishness: i32,
    ) -> (bool, usize, i32, i32) {
        let cc = self.channels;
        let overlap = OVERLAP;
        let window = &crate::celt::transform_tables::WINDOW120;
        let stride = n + COMBFILTER_MAXPERIOD;
        let mut pre = vec![0_i32; cc * stride];
        for c in 0..cc {
            pre[c * stride..c * stride + COMBFILTER_MAXPERIOD].copy_from_slice(
                &self.prefilter_mem[c * COMBFILTER_MAXPERIOD..(c + 1) * COMBFILTER_MAXPERIOD],
            );
            let src = c * (n + overlap) + overlap;
            pre[c * stride + COMBFILTER_MAXPERIOD..(c + 1) * stride]
                .copy_from_slice(&input[src..src + n]);
        }
        let mut pitch_index;
        let mut gain1;
        if enabled {
            let mut pitch_buf = vec![0_i16; (COMBFILTER_MAXPERIOD + n) >> 1];
            {
                let chans: Vec<&[i32]> = (0..cc)
                    .map(|c| &pre[c * stride..(c + 1) * stride])
                    .collect();
                pitch_downsample(&chans, &mut pitch_buf, COMBFILTER_MAXPERIOD + n);
            }
            pitch_index = pitch_search(
                &pitch_buf[COMBFILTER_MAXPERIOD >> 1..],
                &pitch_buf,
                n,
                COMBFILTER_MAXPERIOD - 3 * COMBFILTER_MINPERIOD,
            );
            pitch_index = COMBFILTER_MAXPERIOD - pitch_index;
            let mut t0 = pitch_index as i32;
            gain1 = remove_doubling(
                &pitch_buf,
                COMBFILTER_MAXPERIOD as i32,
                COMBFILTER_MINPERIOD as i32,
                n as i32,
                &mut t0,
                self.prefilter_period as i32,
                self.prefilter_gain,
            );
            pitch_index = t0 as usize;
            if pitch_index > COMBFILTER_MAXPERIOD - 2 {
                pitch_index = COMBFILTER_MAXPERIOD - 2;
            }
            gain1 = mult16_16_q15(qconst16(0.7, 15), gain1);
            if toneishness > qconst32(0.99, 29) {
                let mut tone_freq = tone_freq;
                while tone_freq >= qconst16(0.39, 13) {
                    tone_freq /= 2;
                }
                if tone_freq > qconst16(0.006_148, 13) {
                    pitch_index = (51472 / tone_freq).min(COMBFILTER_MAXPERIOD as i32 - 2) as usize;
                } else {
                    pitch_index = COMBFILTER_MINPERIOD;
                }
                gain1 = qconst16(0.75, 15);
            }
            if self.loss_rate > 2 {
                gain1 >>= 1;
            }
            if self.loss_rate > 4 {
                gain1 >>= 1;
            }
            if self.loss_rate > 8 {
                gain1 = 0;
            }
        } else {
            gain1 = 0;
            pitch_index = COMBFILTER_MINPERIOD;
        }
        let mut pf_threshold = qconst16(0.2, 15);
        if (pitch_index as i32 - self.prefilter_period as i32).abs() * 10 > pitch_index as i32 {
            pf_threshold += qconst16(0.2, 15);
            if tf_estimate > qconst16(0.98, 14) {
                gain1 = 0;
            }
        }
        if nb_available_bytes < 25 {
            pf_threshold += qconst16(0.1, 15);
        }
        if nb_available_bytes < 35 {
            pf_threshold += qconst16(0.1, 15);
        }
        if self.prefilter_gain > qconst16(0.4, 15) {
            pf_threshold -= qconst16(0.1, 15);
        }
        if self.prefilter_gain > qconst16(0.55, 15) {
            pf_threshold -= qconst16(0.1, 15);
        }
        pf_threshold = extract16(pf_threshold.max(qconst16(0.2, 15)));
        let mut pf_on;
        let mut qg;
        if gain1 < pf_threshold {
            gain1 = 0;
            pf_on = false;
            qg = 0;
        } else {
            if (gain1 - self.prefilter_gain).abs() < qconst16(0.1, 15) {
                gain1 = self.prefilter_gain;
            }
            qg = ((gain1 + 1536) >> 10) / 3 - 1;
            qg = 0.max(7.min(qg));
            gain1 = extract16(qconst16(0.093_75, 15) * (qg + 1));
            pf_on = true;
        }
        let mut before = [0_i32; 2];
        let mut after = [0_i32; 2];
        let offset = SHORT_MDCT_SIZE - overlap;
        for c in 0..cc {
            self.prefilter_period = self.prefilter_period.max(COMBFILTER_MINPERIOD);
            let base = c * (n + overlap);
            input[base..base + overlap]
                .copy_from_slice(&self.in_mem[c * overlap..(c + 1) * overlap]);
            for i in 0..n {
                before[c] = before[c].wrapping_add((input[base + overlap + i] >> 12).abs());
            }
            if offset != 0 {
                comb_filter(
                    &mut input[base + overlap..base + overlap + offset],
                    &pre[c * stride..],
                    COMBFILTER_MAXPERIOD,
                    self.prefilter_period,
                    self.prefilter_period,
                    offset,
                    -self.prefilter_gain,
                    -self.prefilter_gain,
                    self.prefilter_tapset,
                    self.prefilter_tapset,
                    window,
                    0,
                );
            }
            comb_filter(
                &mut input[base + overlap + offset..base + overlap + n],
                &pre[c * stride..],
                COMBFILTER_MAXPERIOD + offset,
                self.prefilter_period,
                pitch_index,
                n - offset,
                -self.prefilter_gain,
                -gain1,
                self.prefilter_tapset,
                prefilter_tapset,
                window,
                overlap,
            );
            for i in 0..n {
                after[c] = after[c].wrapping_add((input[base + overlap + i] >> 12).abs());
            }
        }
        let mut cancel_pitch = false;
        if cc == 2 {
            let g = mult16_16_q15(qconst16(0.25, 15), gain1);
            let thresh0 = extract16(
                mult16_32_q15(g, before[0])
                    .wrapping_add(mult16_32_q15(qconst16(0.01, 15), before[1])),
            );
            let thresh1 = extract16(
                mult16_32_q15(g, before[1])
                    .wrapping_add(mult16_32_q15(qconst16(0.01, 15), before[0])),
            );
            if after[0] - before[0] > thresh0 || after[1] - before[1] > thresh1 {
                cancel_pitch = true;
            }
            if before[0] - after[0] < thresh0 && before[1] - after[1] < thresh1 {
                cancel_pitch = true;
            }
        } else if after[0] > before[0] {
            cancel_pitch = true;
        }
        if cancel_pitch {
            for c in 0..cc {
                let base = c * (n + overlap);
                input[base + overlap..base + overlap + n]
                    .copy_from_slice(&pre[c * stride + COMBFILTER_MAXPERIOD..(c + 1) * stride]);
                comb_filter(
                    &mut input[base + overlap + offset..base + overlap + offset + overlap],
                    &pre[c * stride..],
                    COMBFILTER_MAXPERIOD + offset,
                    self.prefilter_period,
                    pitch_index,
                    overlap,
                    -self.prefilter_gain,
                    0,
                    self.prefilter_tapset,
                    prefilter_tapset,
                    window,
                    overlap,
                );
            }
            gain1 = 0;
            pf_on = false;
            qg = 0;
        }
        for c in 0..cc {
            let base = c * (n + overlap);
            self.in_mem[c * overlap..(c + 1) * overlap]
                .copy_from_slice(&input[base + n..base + n + overlap]);
            let mem =
                &mut self.prefilter_mem[c * COMBFILTER_MAXPERIOD..(c + 1) * COMBFILTER_MAXPERIOD];
            if n > COMBFILTER_MAXPERIOD {
                mem.copy_from_slice(&pre[c * stride + n..c * stride + n + COMBFILTER_MAXPERIOD]);
            } else {
                mem.copy_within(n.., 0);
                mem[COMBFILTER_MAXPERIOD - n..].copy_from_slice(
                    &pre[c * stride + COMBFILTER_MAXPERIOD..c * stride + COMBFILTER_MAXPERIOD + n],
                );
            }
        }
        (pf_on, pitch_index, gain1, qg)
    }

    #[allow(clippy::cognitive_complexity)]
    fn encode_impl(
        &mut self,
        pcm: &[i16],
        frame_size: usize,
        nb_compressed_bytes: usize,
        enc: &mut RangeEncoder,
        external_ec: bool,
    ) -> Result<usize, CeltError> {
        let cc = self.channels;
        let c = self.stream_channels;
        let overlap = OVERLAP;
        let start = self.start;
        let end = self.end;
        let hybrid = start != 0;
        let mut tf_estimate = 0_i32;
        let frame_size = frame_size * self.upsample;
        let Some(lm) = (0..=MAX_LM).find(|&lm| SHORT_MDCT_SIZE << lm == frame_size) else {
            return Err(CeltError::BadArg);
        };
        let m = 1 << lm;
        let n = m * SHORT_MDCT_SIZE;
        let lmi = lm as i32;
        let ci = c as i32;

        let (tell0_frac, mut tell, nb_filled_bytes) = if external_ec {
            let tell = enc.tell() as i32;
            (enc.tell_frac() as i32, tell, (tell + 4) >> 3)
        } else {
            (1, 1, 0)
        };
        let mut nb_compressed_bytes = nb_compressed_bytes.min(1275) as i32;
        let vbr_rate;
        let mut effective_bytes;
        if self.vbr && self.bitrate != BITRATE_MAX {
            let den = 48000 >> BITRES;
            vbr_rate = (self.bitrate * frame_size as i32 + (den >> 1)) / den;
            effective_bytes = vbr_rate >> (3 + BITRES);
        } else {
            vbr_rate = 0;
            let mut tmp = self.bitrate.wrapping_mul(frame_size as i32);
            if tell > 1 {
                tmp += tell * 48000;
            }
            if self.bitrate != BITRATE_MAX {
                nb_compressed_bytes =
                    2.max(nb_compressed_bytes.min((tmp + 4 * 48000) / (8 * 48000)));
                enc.shrink(nb_compressed_bytes as usize);
            }
            effective_bytes = nb_compressed_bytes - nb_filled_bytes;
        }
        let mut nb_available_bytes = nb_compressed_bytes - nb_filled_bytes;
        let mut equiv_rate =
            ((nb_compressed_bytes * 8 * 50) << (3 - lmi)) - (40 * ci + 20) * ((400 >> lmi) - 50);
        if self.bitrate != BITRATE_MAX {
            equiv_rate = equiv_rate.min(self.bitrate - (40 * ci + 20) * ((400 >> lmi) - 50));
        }
        if vbr_rate > 0 && self.constrained_vbr {
            let vbr_bound = vbr_rate;
            let max_allowed = (if tell == 1 { 2 } else { 0 })
                .max((vbr_rate + vbr_bound - self.vbr_reservoir) >> (BITRES + 3))
                .min(nb_available_bytes);
            if max_allowed < nb_available_bytes {
                nb_compressed_bytes = nb_filled_bytes + max_allowed;
                nb_available_bytes = max_allowed;
                enc.shrink(nb_compressed_bytes as usize);
            }
        }
        let mut total_bits = nb_compressed_bytes * 8;
        let eff_end = end.min(EFF_EBANDS);

        let mut input = vec![0_i32; cc * (n + overlap)];
        let up = self.upsample;
        let mut sample_max = self
            .overlap_max
            .max(celt_maxabs16(&pcm[..c * (n - overlap) / up]));
        self.overlap_max =
            celt_maxabs16(&pcm[c * (n - overlap) / up..c * (n - overlap) / up + c * overlap / up]);
        sample_max = sample_max.max(self.overlap_max);
        let mut silence = sample_max == 0;
        if tell == 1 {
            let _ = enc.ec_enc_bit_logp(silence, 15);
        } else {
            silence = false;
        }
        if silence {
            if vbr_rate > 0 {
                nb_compressed_bytes = nb_compressed_bytes.min(nb_filled_bytes + 2);
                effective_bytes = nb_compressed_bytes;
                total_bits = nb_compressed_bytes * 8;
                nb_available_bytes = 2;
                enc.shrink(nb_compressed_bytes as usize);
            }
            tell = nb_compressed_bytes * 8;
            let current = enc.tell() as i32;
            enc.skip_bits((tell - current) as u64);
        }
        for ch in 0..cc {
            let base = ch * (n + overlap);
            let mut tmp = vec![0_i32; n];
            self.preemphasis(pcm, ch, &mut tmp, n);
            input[base + overlap..base + overlap + n].copy_from_slice(&tmp);
            let pm = (1 + ch) * COMBFILTER_MAXPERIOD - overlap;
            input[base..base + overlap].copy_from_slice(&self.prefilter_mem[pm..pm + overlap]);
        }

        let (tone_freq, toneishness) = tone_detect(&input, cc, n + overlap, 48000);
        let mut is_transient = false;
        let mut short_blocks = 0;
        let mut tf_chan = 0;
        let mut weak_transient = false;
        if self.complexity >= 1 {
            let allow_weak_transients =
                hybrid && effective_bytes < 15 && self.silk_info.signal_type != 2;
            let t = transient_analysis(
                &input,
                n + overlap,
                cc,
                allow_weak_transients,
                tone_freq,
                toneishness,
            );
            is_transient = t.is_transient;
            tf_estimate = t.tf_estimate;
            tf_chan = t.tf_chan;
            weak_transient = t.weak_transient;
        }
        let pitch_index;
        let gain1;
        let prefilter_tapset;
        let pf_on;
        {
            let enabled = nb_available_bytes > 12 * ci
                && !hybrid
                && !silence
                && tell + 16 <= total_bits
                && !self.disable_pf
                && self.complexity >= 5;
            prefilter_tapset = self.tapset_decision as usize;
            let (on, pi, g, qg) = self.run_prefilter(
                &mut input,
                n,
                prefilter_tapset,
                enabled,
                tf_estimate,
                nb_available_bytes,
                tone_freq,
                toneishness,
            );
            pf_on = on;
            pitch_index = pi;
            gain1 = g;
            // `pitch_change` only feeds the float-analysis tonality boost of
            // `compute_vbr`, which `DISABLE_FLOAT_API` compiles out.
            if pf_on {
                let _ = enc.ec_enc_bit_logp(true, 1);
                let pi = pitch_index as u32 + 1;
                let octave = ec_ilog(pi) - 5;
                let _ = enc.ec_enc_uint(octave as u32, 6);
                let _ = enc.ec_enc_bits(pi - (16 << octave), (4 + octave) as u32);
                let _ = enc.ec_enc_bits(qg as u32, 3);
                let _ = enc.ec_enc_icdf(prefilter_tapset, &TAPSET_ICDF, 2);
            } else if !hybrid && tell + 16 <= total_bits {
                let _ = enc.ec_enc_bit_logp(false, 1);
            }
        }
        let mut transient_got_disabled = false;
        if lm > 0 && enc.tell() as i32 + 3 <= total_bits {
            if is_transient {
                short_blocks = m;
            }
        } else {
            is_transient = false;
            transient_got_disabled = true;
        }

        let mut freq = vec![0_i32; cc * n];
        let mut band_e = vec![0_i32; NB_EBANDS * cc];
        let mut band_log_e = vec![0_i32; NB_EBANDS * cc];
        let second_mdct = short_blocks != 0 && self.complexity >= 8;
        let mut band_log_e2 = vec![0_i32; c * NB_EBANDS];
        if second_mdct {
            self.compute_mdcts(0, &input, &mut freq, c, lm);
            compute_band_energies(&freq, &mut band_e, eff_end, c, lm);
            amp2log2(eff_end, end, &band_e, &mut band_log_e2, c);
            for ch in 0..c {
                for i in 0..end {
                    band_log_e2[NB_EBANDS * ch + i] += shl32(lmi, DB_SHIFT) >> 1;
                }
            }
        }
        self.compute_mdcts(short_blocks, &input, &mut freq, c, lm);
        if cc == 2 && c == 1 {
            tf_chan = 0;
        }
        compute_band_energies(&freq, &mut band_e, eff_end, c, lm);
        amp2log2(eff_end, end, &band_e, &mut band_log_e, c);

        let temporal_vbr;
        {
            let mut follow = -qconst32(10.0, DB_SHIFT - 5);
            let mut frame_avg = 0_i32;
            let offset = if short_blocks != 0 {
                shl32(lmi, DB_SHIFT - 5) >> 1
            } else {
                0
            };
            for i in start..end {
                follow = (follow - qconst32(1.0, DB_SHIFT - 5)).max((band_log_e[i] >> 5) - offset);
                if c == 2 {
                    follow = follow.max((band_log_e[i + NB_EBANDS] >> 5) - offset);
                }
                frame_avg = frame_avg.wrapping_add(follow);
            }
            frame_avg /= (end - start) as i32;
            let tv = shl32(frame_avg, 5).wrapping_sub(self.spec_avg);
            temporal_vbr = gconst(3.0).min((-gconst(1.5)).max(tv));
            self.spec_avg = self
                .spec_avg
                .wrapping_add(mult16_32_q15(qconst16(0.02, 15), temporal_vbr));
        }
        if !second_mdct {
            band_log_e2.copy_from_slice(&band_log_e[..c * NB_EBANDS]);
        }
        if lm > 0
            && enc.tell() as i32 + 3 <= total_bits
            && !is_transient
            && self.complexity >= 5
            && !hybrid
            && patch_transient_decision(&band_log_e, &self.old_band_e, start, end, c)
        {
            is_transient = true;
            short_blocks = m;
            self.compute_mdcts(short_blocks, &input, &mut freq, c, lm);
            compute_band_energies(&freq, &mut band_e, eff_end, c, lm);
            amp2log2(eff_end, end, &band_e, &mut band_log_e, c);
            for ch in 0..c {
                for i in 0..end {
                    band_log_e2[NB_EBANDS * ch + i] += shl32(lmi, DB_SHIFT) >> 1;
                }
            }
            tf_estimate = qconst16(0.2, 14);
        }
        if lm > 0 && enc.tell() as i32 + 3 <= total_bits {
            let _ = enc.ec_enc_bit_logp(is_transient, 3);
        }

        let mut x = vec![0_i16; c * n];
        normalise_bands(&freq, &mut x, &band_e, eff_end, c, m);
        let enable_tf_analysis = effective_bytes >= 15 * ci
            && !hybrid
            && self.complexity >= 2
            && toneishness < qconst32(0.98, 29);

        let mut offsets = [0_i32; NB_EBANDS];
        let mut importance = [0_i32; NB_EBANDS];
        let mut spread_weight = [0_i32; NB_EBANDS];
        let (max_depth, tot_boost) = dynalloc_analysis(
            &Dynalloc {
                band_log_e: &band_log_e,
                band_log_e2: &band_log_e2,
                old_band_e: &self.old_band_e,
                start,
                end,
                c,
                lsb_depth: self.lsb_depth,
                is_transient,
                vbr: self.vbr,
                constrained_vbr: self.constrained_vbr,
                lm,
                effective_bytes,
                tone_freq,
                toneishness,
            },
            &mut offsets,
            &mut importance,
            &mut spread_weight,
        );

        let mut tf_res = [0_i32; NB_EBANDS];
        let tf_select;
        if enable_tf_analysis {
            let lambda = 80.max(20480 / effective_bytes + 2);
            tf_select = tf_analysis(
                eff_end,
                is_transient,
                &mut tf_res,
                lambda,
                &x,
                n,
                lm,
                tf_estimate,
                tf_chan,
                &importance,
            );
            for i in eff_end..end {
                tf_res[i] = tf_res[eff_end - 1];
            }
        } else if hybrid && weak_transient {
            tf_res[..end].fill(1);
            tf_select = 0;
        } else if hybrid && effective_bytes < 15 && self.silk_info.signal_type != 2 {
            tf_res[..end].fill(0);
            tf_select = i32::from(is_transient);
        } else {
            tf_res[..end].fill(i32::from(is_transient));
            tf_select = 0;
        }

        let mut error = vec![0_i32; c * NB_EBANDS];
        for ch in 0..c {
            for i in start..end {
                let idx = i + ch * NB_EBANDS;
                if (band_log_e[idx].wrapping_sub(self.old_band_e[idx])).abs() < gconst(2.0) {
                    band_log_e[idx] = band_log_e[idx]
                        .wrapping_sub(mult16_32_q15(qconst16(0.25, 15), self.energy_error[idx]));
                }
            }
        }
        quant_coarse_energy(
            start,
            end,
            eff_end,
            &band_log_e,
            &mut self.old_band_e,
            total_bits as u32,
            &mut error,
            enc,
            c,
            lm,
            nb_available_bytes,
            self.force_intra,
            &mut self.delayed_intra,
            self.complexity >= 4,
            self.loss_rate,
            false,
        );
        tf_encode(start, end, is_transient, &mut tf_res, lm, tf_select, enc);

        if enc.tell() as i32 + 4 <= total_bits {
            if hybrid {
                self.spread_decision = if self.complexity == 0 {
                    SPREAD_NONE
                } else if is_transient {
                    SPREAD_NORMAL
                } else {
                    SPREAD_AGGRESSIVE
                };
            } else if short_blocks != 0 || self.complexity < 3 || nb_available_bytes < 10 * ci {
                self.spread_decision = if self.complexity == 0 {
                    SPREAD_NONE
                } else {
                    SPREAD_NORMAL
                };
            } else {
                self.spread_decision = spreading_decision(
                    &x,
                    &mut self.tonal_average,
                    self.spread_decision,
                    &mut self.hf_average,
                    &mut self.tapset_decision,
                    pf_on && short_blocks == 0,
                    eff_end,
                    c,
                    m,
                    &spread_weight,
                );
            }
            let _ = enc.ec_enc_icdf(self.spread_decision as usize, &SPREAD_ICDF, 5);
        } else {
            self.spread_decision = SPREAD_NORMAL;
        }

        let mut cap = [0_i32; NB_EBANDS];
        for (i, cp) in cap.iter_mut().enumerate() {
            let w = i32::from(EBANDS[i + 1] - EBANDS[i]) << lm;
            *cp = (i32::from(CACHE_CAPS50[NB_EBANDS * (2 * lm + c - 1) + i]) + 64) * ci * w >> 2;
        }
        let mut dynalloc_logp = 6;
        total_bits <<= BITRES;
        let mut total_boost = 0_i32;
        tell = enc.tell_frac() as i32;
        for i in start..end {
            let width = (ci * i32::from(EBANDS[i + 1] - EBANDS[i])) << lm;
            let quanta = (width << BITRES).min((6 << BITRES).max(width));
            let mut dynalloc_loop_logp = dynalloc_logp;
            let mut boost = 0;
            let mut j = 0;
            while tell + (dynalloc_loop_logp << BITRES) < total_bits - total_boost && boost < cap[i]
            {
                let flag = j < offsets[i];
                let _ = enc.ec_enc_bit_logp(flag, dynalloc_loop_logp as u32);
                tell = enc.tell_frac() as i32;
                if !flag {
                    break;
                }
                boost += quanta;
                total_boost += quanta;
                dynalloc_loop_logp = 1;
                j += 1;
            }
            if j != 0 {
                dynalloc_logp = 2.max(dynalloc_logp - 1);
            }
            offsets[i] = boost;
        }

        let mut dual_stereo = false;
        if c == 2 {
            const INTENSITY_THRESHOLDS: [i32; 21] = [
                1, 2, 3, 4, 5, 6, 7, 8, 16, 24, 36, 44, 50, 56, 62, 67, 72, 79, 88, 106, 134,
            ];
            const INTENSITY_HISTERESIS: [i32; 21] = [
                1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 3, 3, 4, 5, 6, 8, 8,
            ];
            if lm != 0 {
                dual_stereo = stereo_analysis(&x, lm, n);
            }
            self.intensity = hysteresis_decision(
                extract16(equiv_rate / 1000),
                &INTENSITY_THRESHOLDS,
                &INTENSITY_HISTERESIS,
                self.intensity,
            );
            self.intensity = end.min(start.max(self.intensity));
        }

        let mut alloc_trim = 5;
        if tell + (6 << BITRES) <= total_bits - total_boost {
            if start > 0 {
                self.stereo_saving = 0;
                alloc_trim = 5;
            } else {
                alloc_trim = alloc_trim_analysis(
                    &x,
                    &band_log_e,
                    end,
                    lm,
                    c,
                    n,
                    &mut self.stereo_saving,
                    tf_estimate,
                    self.intensity,
                    equiv_rate,
                );
            }
            let _ = enc.ec_enc_icdf(alloc_trim as usize, &TRIM_ICDF, 7);
            tell = enc.tell_frac() as i32;
        }

        if vbr_rate > 0 {
            let lm_diff = MAX_LM as i32 - lmi;
            nb_compressed_bytes = nb_compressed_bytes.min(1275 >> (3 - lmi));
            let mut base_target = if hybrid {
                0.max(vbr_rate - ((9 * ci + 4) << BITRES))
            } else {
                vbr_rate - ((40 * ci + 20) << BITRES)
            };
            if self.constrained_vbr {
                base_target += self.vbr_offset >> lm_diff;
            }
            let mut target = if hybrid {
                let mut target = base_target;
                if self.silk_info.offset < 100 {
                    target += 12 << BITRES >> (3 - lmi);
                }
                if self.silk_info.offset > 100 {
                    target -= 18 << BITRES >> (3 - lmi);
                }
                target += mult16_16_q14(tf_estimate - qconst16(0.25, 14), 50 << BITRES);
                if tf_estimate > qconst16(0.7, 14) {
                    target = target.max(50 << BITRES);
                }
                target
            } else {
                compute_vbr(&Vbr {
                    base_target,
                    lm,
                    bitrate: equiv_rate,
                    last_coded_bands: self.last_coded_bands,
                    c,
                    intensity: self.intensity,
                    constrained_vbr: self.constrained_vbr,
                    stereo_saving: self.stereo_saving,
                    tot_boost,
                    tf_estimate,
                    max_depth,
                    temporal_vbr,
                })
            };
            target += tell;
            let mut min_allowed =
                ((tell + total_boost + (1 << (BITRES + 3)) - 1) >> (BITRES + 3)) + 2;
            if hybrid {
                min_allowed = min_allowed.max(
                    (tell0_frac + (37 << BITRES) + total_boost + (1 << (BITRES + 3)) - 1)
                        >> (BITRES + 3),
                );
            }
            nb_available_bytes = (target + (1 << (BITRES + 2))) >> (BITRES + 3);
            nb_available_bytes = min_allowed.max(nb_available_bytes);
            nb_available_bytes = nb_compressed_bytes.min(nb_available_bytes);
            let mut delta = target - vbr_rate;
            target = nb_available_bytes << (BITRES + 3);
            if silence {
                nb_available_bytes = 2;
                target = 2 * 8 << BITRES;
                delta = 0;
            }
            let alpha;
            if self.vbr_count < 970 {
                self.vbr_count += 1;
                alpha = extract16(celt_rcp(shl32(self.vbr_count + 20, 16)));
            } else {
                alpha = qconst16(0.001, 15);
            }
            if self.constrained_vbr {
                self.vbr_reservoir += target - vbr_rate;
            }
            if self.constrained_vbr {
                self.vbr_drift += mult16_32_q15(
                    alpha,
                    (delta * (1 << lm_diff)) - self.vbr_offset - self.vbr_drift,
                );
                self.vbr_offset = -self.vbr_drift;
            }
            if self.constrained_vbr && self.vbr_reservoir < 0 {
                let adjust = (-self.vbr_reservoir) / (8 << BITRES);
                nb_available_bytes += if silence { 0 } else { adjust };
                self.vbr_reservoir = 0;
            }
            nb_compressed_bytes = nb_compressed_bytes.min(nb_available_bytes);
            enc.shrink(nb_compressed_bytes as usize);
        }

        let mut bits = ((nb_compressed_bytes * 8) << BITRES) - enc.tell_frac() as i32 - 1;
        let anti_collapse_rsv = if is_transient && lm >= 2 && bits >= (lmi + 2) << BITRES {
            1 << BITRES
        } else {
            0
        };
        bits -= anti_collapse_rsv;
        let signal_bandwidth = end - 1;
        let mut intensity = self.intensity;
        let alloc = clt_compute_allocation(
            start,
            end,
            &offsets,
            &cap,
            alloc_trim,
            &mut intensity,
            &mut dual_stereo,
            bits,
            ci,
            lmi,
            enc,
            self.last_coded_bands,
            signal_bandwidth,
        );
        self.intensity = intensity;
        let coded_bands = alloc.coded_bands;
        if self.last_coded_bands != 0 {
            self.last_coded_bands = (self.last_coded_bands + 1)
                .min(self.last_coded_bands.saturating_sub(1).max(coded_bands));
        } else {
            self.last_coded_bands = coded_bands;
        }
        quant_fine_energy(
            start,
            end,
            &mut self.old_band_e,
            &mut error,
            &alloc.ebits,
            enc,
            c,
        );

        let mut collapse_masks = vec![0_u8; c * NB_EBANDS];
        let mut rng = self.rng;
        quant_all_bands(
            &QuantAllBands {
                start,
                end,
                band_e: &band_e,
                pulses: &alloc.pulses,
                short_blocks: short_blocks != 0,
                spread: self.spread_decision,
                dual_stereo,
                intensity: self.intensity,
                tf_res: &tf_res,
                total_bits: nb_compressed_bytes * (8 << BITRES) - anti_collapse_rsv,
                balance: alloc.balance,
                lm,
                coded_bands,
                complexity: self.complexity,
                disable_inv: self.disable_inv,
            },
            &mut x,
            c == 2,
            &mut collapse_masks,
            enc,
            &mut rng,
        );
        self.rng = rng;
        if anti_collapse_rsv > 0 {
            let anti_collapse_on = self.consec_transient < 2;
            let _ = enc.ec_enc_bits(u32::from(anti_collapse_on), 1);
        }
        let bits_left = nb_compressed_bytes * 8 - enc.tell() as i32;
        quant_energy_finalise(
            start,
            end,
            &mut self.old_band_e,
            &mut error,
            &alloc.ebits,
            &alloc.fine_priority,
            bits_left,
            enc,
            c,
        );
        self.energy_error.fill(0);
        for ch in 0..c {
            for i in start..end {
                let idx = i + ch * NB_EBANDS;
                self.energy_error[idx] = (-gconst(0.5)).max(gconst(0.5).min(error[idx]));
            }
        }
        if silence {
            for v in &mut self.old_band_e[..c * NB_EBANDS] {
                *v = -gconst(28.0);
            }
        }
        self.prefilter_period = pitch_index;
        self.prefilter_gain = gain1;
        self.prefilter_tapset = prefilter_tapset;
        if cc == 2 && c == 1 {
            self.old_band_e.copy_within(0..NB_EBANDS, NB_EBANDS);
        }
        if is_transient {
            for i in 0..cc * NB_EBANDS {
                self.old_log_e[i] = self.old_log_e[i].min(self.old_band_e[i]);
            }
        } else {
            self.old_log_e2.copy_from_slice(&self.old_log_e);
            self.old_log_e.copy_from_slice(&self.old_band_e);
        }
        for ch in 0..cc {
            for i in (0..start).chain(end..NB_EBANDS) {
                let idx = ch * NB_EBANDS + i;
                self.old_band_e[idx] = 0;
                self.old_log_e[idx] = -gconst(28.0);
                self.old_log_e2[idx] = -gconst(28.0);
            }
        }
        if is_transient || transient_got_disabled {
            self.consec_transient += 1;
        } else {
            self.consec_transient = 0;
        }
        self.rng = enc.range();
        Ok(nb_compressed_bytes as usize)
    }
}

/// `tf_encode`.
fn tf_encode(
    start: usize,
    end: usize,
    is_transient: bool,
    tf_res: &mut [i32],
    lm: usize,
    tf_select: i32,
    enc: &mut RangeEncoder,
) {
    let mut budget = enc.storage() as u32 * 8;
    let mut tell = enc.tell() as u32;
    let mut logp: u32 = if is_transient { 2 } else { 4 };
    let tf_select_rsv = lm > 0 && tell + logp + 1 <= budget;
    budget -= u32::from(tf_select_rsv);
    let mut curr = 0;
    let mut tf_changed = 0;
    for i in start..end {
        if tell + logp <= budget {
            let _ = enc.ec_enc_bit_logp((tf_res[i] ^ curr) != 0, logp);
            tell = enc.tell() as u32;
            curr = tf_res[i];
            tf_changed |= curr;
        } else {
            tf_res[i] = curr;
        }
        logp = if is_transient { 4 } else { 5 };
    }
    let it = 4 * usize::from(is_transient);
    let mut tf_select = tf_select;
    if tf_select_rsv
        && TF_SELECT_TABLE[lm][it + tf_changed as usize]
            != TF_SELECT_TABLE[lm][it + 2 + tf_changed as usize]
    {
        let _ = enc.ec_enc_bit_logp(tf_select != 0, 1);
    } else {
        tf_select = 0;
    }
    for v in tf_res.iter_mut().take(end).skip(start) {
        *v = i32::from(TF_SELECT_TABLE[lm][it + 2 * tf_select as usize + *v as usize]);
    }
}
