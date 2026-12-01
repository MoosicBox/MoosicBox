//! Port of the pinned libopus fixed-point Opus encoder layer
//! (`src/opus_encoder.c`: `opus_encode_native`, `opus_encode_frame_native`
//! and their helpers; Copyright 2010-2011 Xiph.Org Foundation, Skype Limited;
//! BSD-3-Clause, see bundled COPYING) over the ported CELT core
//! ([`super::celt::fix`]).
//!
//! The build matches the pinned reference: `FIXED_POINT`,
//! `DISABLE_FLOAT_API` (no tonality analysis), no DRED, FEC or DTX, and
//! 16-bit input (`opus_encode`). Applications `AUDIO` and
//! `RESTRICTED_LOWDELAY` are supported. SILK and Hybrid frames code through
//! the ported SILK core ([`super::silk_fix`]), with its internal-rate
//! switching (and the redundant CELT frames and prefill that go with it)
//! and packet-size changes.
#![allow(
    dead_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    clippy::similar_names,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::precedence,
    clippy::missing_const_for_fn,
    clippy::suspicious_operation_groupings,
    clippy::suboptimal_flops,
    clippy::fn_params_excessive_bools,
    clippy::useless_let_if_seq
)]

#[path = "fix_departures.rs"]
mod departures;

use super::celt::fix::{BITRATE_MAX, CeltEncoder, SilkInfo};
use super::packet;
use super::silk_fix::{CoreEncoder, PacketControl, RateControl, SilenceCoding};
use crate::range::RangeEncoder;

pub const MODE_SILK_ONLY: i32 = 1000;
pub const MODE_HYBRID: i32 = 1001;
pub const MODE_CELT_ONLY: i32 = 1002;
pub const BANDWIDTH_NARROWBAND: i32 = 1101;
pub const BANDWIDTH_MEDIUMBAND: i32 = 1102;
pub const BANDWIDTH_WIDEBAND: i32 = 1103;
pub const BANDWIDTH_SUPERWIDEBAND: i32 = 1104;
pub const BANDWIDTH_FULLBAND: i32 = 1105;
pub const OPUS_AUTO: i32 = -1000;
pub const APPLICATION_AUDIO: i32 = 2049;
pub const APPLICATION_RESTRICTED_LOWDELAY: i32 = 2051;
pub const SIGNAL_VOICE: i32 = 3001;
pub const SIGNAL_MUSIC: i32 = 3002;

const Q15ONE: i32 = 32767;

const MONO_VOICE_BANDWIDTH_THRESHOLDS: [i32; 8] = [9000, 700, 9000, 700, 13500, 1000, 14000, 2000];
const MONO_MUSIC_BANDWIDTH_THRESHOLDS: [i32; 8] = [9000, 700, 9000, 700, 11000, 1000, 12000, 2000];
const STEREO_VOICE_BANDWIDTH_THRESHOLDS: [i32; 8] =
    [9000, 700, 9000, 700, 13500, 1000, 14000, 2000];
const STEREO_MUSIC_BANDWIDTH_THRESHOLDS: [i32; 8] =
    [9000, 700, 9000, 700, 11000, 1000, 12000, 2000];
const STEREO_VOICE_THRESHOLD: i32 = 19000;
const STEREO_MUSIC_THRESHOLD: i32 = 17000;
const MODE_THRESHOLDS: [[i32; 2]; 2] = [[64000, 10000], [44000, 10000]];

/// Errors of [`OpusEncoder`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpusError {
    /// `OPUS_BAD_ARG`.
    BadArg,
    /// `OPUS_BUFFER_TOO_SMALL`.
    BufferTooSmall,
    /// `OPUS_INTERNAL_ERROR`.
    Internal,
    /// A path of `opus_encode_native` not ported yet (SILK or Hybrid).
    Unimplemented,
}

/// `StereoWidthState`.
#[derive(Clone, Copy, Debug, Default)]
struct StereoWidthState {
    xx: i32,
    xy: i32,
    yy: i32,
    smoothed_width: i32,
    max_follower: i32,
}

/// `OpusEncoder`.
#[derive(Clone, Debug)]
pub struct OpusEncoder {
    celt: CeltEncoder,
    fs: i32,
    channels: i32,
    stream_channels: i32,
    application: i32,
    use_vbr: bool,
    vbr_constraint: bool,
    user_bitrate_bps: i32,
    bitrate_bps: i32,
    signal_type: i32,
    user_bandwidth: i32,
    max_bandwidth: i32,
    force_channels: i32,
    user_forced_mode: i32,
    lsb_depth: i32,
    complexity: i32,
    packet_loss_perc: i32,
    encoder_buffer: i32,
    delay_compensation: i32,
    delay_buffer: Vec<i16>,
    hp_mem: [i32; 4],
    width_mem: StereoWidthState,
    mode: i32,
    prev_mode: i32,
    prev_channels: i32,
    prev_framesize: i32,
    bandwidth: i32,
    auto_bandwidth: i32,
    first: bool,
    hybrid_stereo_width_q14: i32,
    stereo_width_q14: i32,
    to_mono: bool,
    prev_hb_gain: i32,
    silk_bw_switch: bool,
    nonfinal_frame: bool,
    range_final: u32,
    /// The SILK encoder.
    silk: CoreEncoder,
    /// SILK digital-silence coding of SILK-only and Hybrid frames:
    /// libopus's, or an approved departure.
    silk_silence: SilenceCoding,
    hybrid_silence: SilenceCoding,
    /// Native strict mode: a forced mode is never changed (see
    /// [`OpusEncoder::set_strict_mode`]).
    strict: bool,
    /// `silk_mode.allowBandwidthSwitch`.
    silk_allow_bandwidth_switch: bool,
    /// `silk_mode.inWBmodeWithoutVariableLP`.
    silk_in_wb_without_variable_lp: bool,
    /// `silk_mode.opusCanSwitch`.
    silk_can_switch: bool,
    /// Native SILK stereo departures (see `departures`): the hooks, the
    /// decoder mirror they rank with, and the per-candidate controls.
    departures: departures::Departures,
    /// Whether the last packet's SILK frame busted its budget.
    silk_busted: bool,
}

/// `celt_ilog2` for positive values.
fn ilog2(x: i32) -> i32 {
    31 - x.leading_zeros() as i32
}

fn mult16_16(a: i32, b: i32) -> i32 {
    i32::from(a as i16) * i32::from(b as i16)
}

fn mult16_32_q15(a: i32, b: i32) -> i32 {
    ((i64::from(a as i16) * i64::from(b)) >> 15) as i32
}

fn mult16_16_q15(a: i32, b: i32) -> i32 {
    mult16_16(a, b) >> 15
}

fn pshr32(a: i32, shift: i32) -> i32 {
    a.wrapping_add((1 << shift) >> 1) >> shift
}

/// `gen_toc`.
fn gen_toc(mode: i32, framerate: i32, bandwidth: i32, channels: i32) -> u8 {
    let mut period = 0;
    let mut framerate = framerate;
    while framerate < 400 {
        framerate <<= 1;
        period += 1;
    }
    let mut toc = if mode == MODE_SILK_ONLY {
        ((bandwidth - BANDWIDTH_NARROWBAND) << 5) | ((period - 2) << 3)
    } else if mode == MODE_CELT_ONLY {
        let tmp = (bandwidth - BANDWIDTH_MEDIUMBAND).max(0);
        0x80 | (tmp << 5) | (period << 3)
    } else {
        0x60 | ((bandwidth - BANDWIDTH_SUPERWIDEBAND) << 4) | ((period - 2) << 3)
    };
    toc |= i32::from(channels == 2) << 2;
    toc as u8
}

/// `dc_reject` (fixed point, 16-bit `opus_res`).
fn dc_reject(
    input: &[i16],
    cutoff_hz: i32,
    out: &mut [i16],
    hp_mem: &mut [i32; 4],
    len: usize,
    channels: usize,
    fs: i32,
) {
    let shift = ilog2(fs / (cutoff_hz * 4));
    for c in 0..channels {
        for i in 0..len {
            let x = i32::from(input[channels * i + c]).clamp(-((1 << 16) - 1), (1 << 16) - 1) << 14;
            let y = x - hp_mem[2 * c];
            hp_mem[2 * c] += pshr32(x - hp_mem[2 * c], shift);
            out[channels * i + c] = pshr32(y, 14).clamp(-32767, 32767) as i16;
        }
    }
}

/// `stereo_fade`.
fn stereo_fade(
    buf: &mut [i16],
    g1: i32,
    g2: i32,
    overlap48: usize,
    frame_size: usize,
    channels: usize,
    fs: i32,
) {
    let window = &crate::celt::transform_tables::WINDOW120;
    let inc = (48000 / fs) as usize;
    let overlap = overlap48 / inc;
    let g1 = Q15ONE - g1;
    let g2 = Q15ONE - g2;
    for i in 0..frame_size {
        let g = if i < overlap {
            let w = i32::from(window[i * inc]);
            let w = mult16_16_q15(w, w);
            (mult16_16(w, g2) + mult16_16(Q15ONE - w, g1)) >> 15
        } else {
            g2
        };
        let diff = (i32::from(buf[i * channels]) - i32::from(buf[i * channels + 1])) >> 1;
        let diff = mult16_16_q15(g, diff);
        buf[i * channels] = (i32::from(buf[i * channels]) - diff) as i16;
        buf[i * channels + 1] = (i32::from(buf[i * channels + 1]) + diff) as i16;
    }
}

/// `gain_fade`.
fn gain_fade(
    buf: &mut [i16],
    g1: i32,
    g2: i32,
    overlap48: usize,
    frame_size: usize,
    channels: usize,
    fs: i32,
) {
    let window = &crate::celt::transform_tables::WINDOW120;
    let inc = (48000 / fs) as usize;
    let overlap = overlap48 / inc;
    for i in 0..overlap {
        let w = i32::from(window[i * inc]);
        let w = mult16_16_q15(w, w);
        let g = (mult16_16(w, g2) + mult16_16(Q15ONE - w, g1)) >> 15;
        for c in 0..channels {
            buf[i * channels + c] = mult16_16_q15(g, i32::from(buf[i * channels + c])) as i16;
        }
    }
    for c in 0..channels {
        for i in overlap..frame_size {
            buf[i * channels + c] = mult16_16_q15(g2, i32::from(buf[i * channels + c])) as i16;
        }
    }
}

/// `compute_stereo_width` (fixed point).
fn compute_stereo_width(
    pcm: &[i16],
    frame_size: usize,
    fs: i32,
    mem: &mut StereoWidthState,
) -> i32 {
    use super::celt::fix::{celt_sqrt, frac_div32};
    let frame_rate = fs / frame_size as i32;
    let short_alpha = Q15ONE - mult16_16(25, Q15ONE) / 50.max(frame_rate);
    let (mut xx, mut xy, mut yy) = (0_i32, 0_i32, 0_i32);
    let mut i = 0;
    while i + 3 < frame_size {
        let (mut pxx, mut pxy, mut pyy) = (0_i32, 0_i32, 0_i32);
        for k in 0..4 {
            let x = i32::from(pcm[2 * (i + k)]);
            let y = i32::from(pcm[2 * (i + k) + 1]);
            pxx += mult16_16(x, x) >> 2;
            pxy += mult16_16(x, y) >> 2;
            pyy += mult16_16(y, y) >> 2;
        }
        xx += pxx >> 10;
        xy += pxy >> 10;
        yy += pyy >> 10;
        i += 4;
    }
    mem.xx += mult16_32_q15(short_alpha, xx - mem.xx);
    mem.xy += mult16_32_q15(short_alpha, xy - mem.xy);
    mem.yy += mult16_32_q15(short_alpha, yy - mem.yy);
    mem.xx = mem.xx.max(0);
    mem.xy = mem.xy.max(0);
    mem.yy = mem.yy.max(0);
    // QCONST16(8e-4f, 18): computed in int then truncated to opus_val16.
    let threshold = i32::from((0.5 + 8e-4 * f64::from(1 << 18)) as i32 as i16);
    if mem.xx.max(mem.yy) > threshold {
        let sqrt_xx = i32::from(celt_sqrt(mem.xx) as i16);
        let sqrt_yy = i32::from(celt_sqrt(mem.yy) as i16);
        let qrrt_xx = i32::from(celt_sqrt(sqrt_xx) as i16);
        let qrrt_yy = i32::from(celt_sqrt(sqrt_yy) as i16);
        mem.xy = mem.xy.min(sqrt_xx * sqrt_yy);
        let corr = i32::from((frac_div32(mem.xy, 1 + mult16_16(sqrt_xx, sqrt_yy)) >> 16) as i16);
        let ldiff = i32::from(
            (mult16_16(Q15ONE, (qrrt_xx - qrrt_yy).abs()) / (1 + qrrt_xx + qrrt_yy)) as i16,
        );
        let width = i32::from(mult16_16_q15(
            Q15ONE.min(celt_sqrt((1 << 30) - mult16_16(corr, corr))),
            ldiff,
        ) as i16);
        mem.smoothed_width =
            i32::from((mem.smoothed_width + (width - mem.smoothed_width) / frame_rate) as i16);
        let decay = (0.5 + 0.02 * 32768.0) as i32;
        mem.max_follower =
            i32::from((mem.max_follower - decay / frame_rate).max(mem.smoothed_width) as i16);
    }
    i32::from(Q15ONE.min(mult16_16(20, mem.max_follower)) as i16)
}

/// `compute_silk_rate_for_hybrid`.
fn compute_silk_rate_for_hybrid(
    rate: i32,
    bandwidth: i32,
    frame20ms: bool,
    vbr: bool,
    fec: bool,
    channels: i32,
) -> i32 {
    const RATE_TABLE: [[i32; 5]; 7] = [
        [0, 0, 0, 0, 0],
        [12000, 10000, 10000, 11000, 11000],
        [16000, 13500, 13500, 15000, 15000],
        [20000, 16000, 16000, 18000, 18000],
        [24000, 18000, 18000, 21000, 21000],
        [32000, 22000, 22000, 28000, 28000],
        [64000, 38000, 38000, 50000, 50000],
    ];
    let rate = rate / channels;
    let entry = 1 + usize::from(frame20ms) + 2 * usize::from(fec);
    let n = RATE_TABLE.len();
    let mut i = 1;
    while i < n {
        if RATE_TABLE[i][0] > rate {
            break;
        }
        i += 1;
    }
    let mut silk_rate = if i == n {
        RATE_TABLE[i - 1][entry] + (rate - RATE_TABLE[i - 1][0]) / 2
    } else {
        let lo = RATE_TABLE[i - 1][entry];
        let hi = RATE_TABLE[i][entry];
        let x0 = RATE_TABLE[i - 1][0];
        let x1 = RATE_TABLE[i][0];
        (lo * (x1 - rate) + hi * (rate - x0)) / (x1 - x0)
    };
    if !vbr {
        silk_rate += 100;
    }
    if bandwidth == BANDWIDTH_SUPERWIDEBAND {
        silk_rate += 300;
    }
    silk_rate *= channels;
    if channels == 2 && rate >= 12000 {
        silk_rate -= 1000;
    }
    silk_rate
}

/// `compute_equiv_rate`.
fn compute_equiv_rate(
    bitrate: i32,
    channels: i32,
    frame_rate: i32,
    vbr: bool,
    mode: i32,
    complexity: i32,
    loss: i32,
) -> i32 {
    let mut equiv = bitrate;
    if frame_rate > 50 {
        equiv -= (40 * channels + 20) * (frame_rate - 50);
    }
    if !vbr {
        equiv -= equiv / 12;
    }
    equiv = equiv * (90 + complexity) / 100;
    if mode == MODE_SILK_ONLY || mode == MODE_HYBRID {
        if complexity < 2 {
            equiv = equiv * 4 / 5;
        }
        equiv -= equiv * loss / (6 * loss + 10);
    } else if mode == MODE_CELT_ONLY {
        if complexity < 5 {
            equiv = equiv * 9 / 10;
        }
    } else {
        equiv -= equiv * loss / (12 * loss + 20);
    }
    equiv
}

/// `compute_redundancy_bytes`.
fn compute_redundancy_bytes(
    max_data_bytes: i32,
    bitrate_bps: i32,
    frame_rate: i32,
    channels: i32,
) -> i32 {
    let base_bits = 40 * channels + 20;
    let mut redundancy_rate = bitrate_bps + base_bits * (200 - frame_rate);
    redundancy_rate = 3 * redundancy_rate / 2;
    let mut redundancy_bytes = redundancy_rate / 1600;
    let available_bits = max_data_bytes * 8 - 2 * base_bits;
    let cap = (available_bits * 240 / (240 + 48000 / frame_rate) + base_bits) / 8;
    redundancy_bytes = redundancy_bytes.min(cap);
    if redundancy_bytes > 4 + 8 * channels {
        redundancy_bytes.min(257)
    } else {
        0
    }
}

impl OpusEncoder {
    /// `opus_encoder_init`.
    ///
    /// # Errors
    /// * [`OpusError::BadArg`] for an unsupported rate, channel count or
    ///   application.
    pub fn new(fs: i32, channels: i32, application: i32) -> Result<Self, OpusError> {
        if !matches!(fs, 48000 | 24000 | 16000 | 12000 | 8000)
            || !(1..=2).contains(&channels)
            || !matches!(
                application,
                APPLICATION_AUDIO | APPLICATION_RESTRICTED_LOWDELAY
            )
        {
            return Err(OpusError::BadArg);
        }
        let mut celt =
            CeltEncoder::new(fs as u32, channels as usize).map_err(|_| OpusError::Internal)?;
        celt.set_complexity(9);
        Ok(Self {
            celt,
            fs,
            channels,
            stream_channels: channels,
            application,
            use_vbr: true,
            vbr_constraint: true,
            user_bitrate_bps: OPUS_AUTO,
            bitrate_bps: 3000 + fs * channels,
            signal_type: OPUS_AUTO,
            user_bandwidth: OPUS_AUTO,
            max_bandwidth: BANDWIDTH_FULLBAND,
            force_channels: OPUS_AUTO,
            user_forced_mode: OPUS_AUTO,
            lsb_depth: 24,
            complexity: 9,
            packet_loss_perc: 0,
            encoder_buffer: fs / 100,
            delay_compensation: fs / 250,
            delay_buffer: vec![0; (fs / 100 * channels) as usize],
            hp_mem: [0; 4],
            width_mem: StereoWidthState::default(),
            mode: MODE_HYBRID,
            prev_mode: 0,
            prev_channels: 0,
            prev_framesize: 0,
            bandwidth: BANDWIDTH_FULLBAND,
            auto_bandwidth: 0,
            first: true,
            hybrid_stereo_width_q14: 1 << 14,
            stereo_width_q14: 0,
            to_mono: false,
            prev_hb_gain: Q15ONE,
            silk_bw_switch: false,
            nonfinal_frame: false,
            range_final: 0,
            silk: Self::new_silk(fs),
            silk_silence: SilenceCoding::Libopus,
            hybrid_silence: SilenceCoding::Libopus,
            strict: false,
            silk_allow_bandwidth_switch: false,
            silk_in_wb_without_variable_lp: false,
            silk_can_switch: false,
            departures: departures::Departures::default(),
            silk_busted: false,
        })
    }

    /// `silk_InitEncoder`.
    fn new_silk(fs: i32) -> CoreEncoder {
        CoreEncoder::init((fs / 1000) as usize)
    }

    /// `OPUS_SET_BITRATE` (bits per second, [`OPUS_AUTO`] or
    /// [`BITRATE_MAX`]).
    pub fn set_bitrate(&mut self, value: i32) {
        self.user_bitrate_bps = if value == OPUS_AUTO || value == BITRATE_MAX {
            value
        } else {
            value.clamp(500, 300_000 * self.channels)
        };
    }

    /// `OPUS_SET_VBR`.
    pub const fn set_vbr(&mut self, value: bool) {
        self.use_vbr = value;
    }

    /// `OPUS_SET_VBR_CONSTRAINT`.
    pub const fn set_vbr_constraint(&mut self, value: bool) {
        self.vbr_constraint = value;
    }

    /// `OPUS_SET_COMPLEXITY` (0..=10).
    pub fn set_complexity(&mut self, value: i32) {
        self.complexity = value;
        self.celt.set_complexity(value);
    }

    /// `OPUS_SET_FORCE_MODE` ([`OPUS_AUTO`] or a `MODE_*`).
    pub const fn set_force_mode(&mut self, value: i32) {
        self.user_forced_mode = value;
    }

    /// Native departure: with a forced mode, never code another one.
    /// libopus codes forced SILK or Hybrid frames under 10 ms as CELT
    /// (rejected here with [`OpusError::BadArg`]), forced Hybrid as SILK
    /// at wideband or below (here coded at superwideband: the packet-rate
    /// wideband cap below 15 kbit/s is skipped too) and forced SILK above
    /// wideband as Hybrid (here capped at wideband), and its TOC-only
    /// packets carry its running mode (here the forced one).
    pub const fn set_strict_mode(&mut self, value: bool) {
        self.strict = value;
    }

    /// Native departure: code digitally silent frames of SILK-only
    /// (`silk`) and Hybrid (`hybrid`) frames as `SilenceCoding` says
    /// (libopus's coding by default).
    pub const fn set_silence_coding(&mut self, silk: SilenceCoding, hybrid: SilenceCoding) {
        self.silk_silence = silk;
        self.hybrid_silence = hybrid;
    }

    /// The mode of the last coded frame (`MODE_*`), or the forced mode (or
    /// CELT for Auto) before the first.
    #[must_use]
    pub const fn last_mode(&self) -> i32 {
        if self.prev_mode > 0 {
            self.mode
        } else if self.user_forced_mode == OPUS_AUTO {
            MODE_CELT_ONLY
        } else {
            self.user_forced_mode
        }
    }

    /// Whether strict mode holds a forced SILK or Hybrid mode.
    const fn strict_mode(&self) -> Option<i32> {
        if self.strict
            && (self.user_forced_mode == MODE_SILK_ONLY || self.user_forced_mode == MODE_HYBRID)
        {
            Some(self.user_forced_mode)
        } else {
            None
        }
    }

    /// `OPUS_SET_BANDWIDTH` ([`OPUS_AUTO`] or a `BANDWIDTH_*`).
    pub fn set_bandwidth(&mut self, value: i32) {
        self.user_bandwidth = value;
    }

    /// `OPUS_SET_MAX_BANDWIDTH`.
    pub const fn set_max_bandwidth(&mut self, value: i32) {
        self.max_bandwidth = value;
    }

    /// `OPUS_SET_SIGNAL`.
    pub const fn set_signal(&mut self, value: i32) {
        self.signal_type = value;
    }

    /// `OPUS_SET_FORCE_CHANNELS`.
    pub const fn set_force_channels(&mut self, value: i32) {
        self.force_channels = value;
    }

    /// `OPUS_SET_PACKET_LOSS_PERC`.
    pub fn set_packet_loss_perc(&mut self, value: i32) {
        self.packet_loss_perc = value;
        self.celt.set_packet_loss_perc(value);
    }

    /// `OPUS_GET_FINAL_RANGE`.
    #[must_use]
    pub const fn final_range(&self) -> u32 {
        self.range_final
    }

    /// `OPUS_GET_LOOKAHEAD` in samples at the input rate.
    #[must_use]
    pub const fn lookahead(&self) -> i32 {
        let base = self.fs / 400;
        if self.application == APPLICATION_RESTRICTED_LOWDELAY {
            base
        } else {
            base + self.delay_compensation
        }
    }

    fn user_bitrate_to_bitrate(&self, frame_size: i32, max_data_bytes: i32) -> i32 {
        if self.user_bitrate_bps == OPUS_AUTO {
            60 * self.fs / frame_size + self.fs * self.channels
        } else if self.user_bitrate_bps == BITRATE_MAX {
            max_data_bytes * 8 * self.fs / frame_size
        } else {
            self.user_bitrate_bps
        }
    }

    /// `opus_encode`: encode `frame_size` samples per channel of interleaved
    /// 16-bit PCM into at most `max_data_bytes` bytes.
    ///
    /// # Errors
    /// * See [`OpusError`].
    pub fn encode(
        &mut self,
        pcm: &[i16],
        frame_size: usize,
        max_data_bytes: usize,
    ) -> Result<Vec<u8>, OpusError> {
        let fs = self.fs;
        let fsz = frame_size as i32;
        if fsz < fs / 400
            || !(400 * fsz == fs
                || 200 * fsz == fs
                || 100 * fsz == fs
                || 50 * fsz == fs
                || 25 * fsz == fs
                || 50 * fsz == 3 * fs
                || 50 * fsz == 4 * fs
                || 50 * fsz == 5 * fs
                || 50 * fsz == 6 * fs)
        {
            return Err(OpusError::BadArg);
        }
        if self.departures.active(self.channels) {
            // Packets after a SILK packet may be ranked; the others only
            // keep the ranking's decoder mirror in step.
            if self.user_forced_mode == MODE_SILK_ONLY || self.prev_mode == MODE_SILK_ONLY {
                return self.encode_ranked(pcm, fsz, max_data_bytes as i32);
            }
            let packet = self.encode_native(pcm, fsz, max_data_bytes as i32)?;
            self.follow_mirror(pcm, &packet)?;
            return Ok(packet);
        }
        self.encode_native(pcm, fsz, max_data_bytes as i32)
    }

    fn encode_native(
        &mut self,
        pcm: &[i16],
        frame_size: i32,
        out_data_bytes: i32,
    ) -> Result<Vec<u8>, OpusError> {
        let fs = self.fs;
        let mut max_data_bytes = (1276 * 6).min(out_data_bytes);
        self.range_final = 0;
        if frame_size <= 0 || max_data_bytes <= 0 {
            return Err(OpusError::BadArg);
        }
        if max_data_bytes == 1 && fs == frame_size * 10 {
            return Err(OpusError::BufferTooSmall);
        }
        if self.strict_mode().is_some() && frame_size < fs / 100 {
            return Err(OpusError::BadArg);
        }
        let lsb_depth = 16.min(self.lsb_depth);
        let stereo_width = if self.channels == 2 && self.force_channels != 1 {
            compute_stereo_width(pcm, frame_size as usize, fs, &mut self.width_mem)
        } else {
            0
        };
        self.bitrate_bps = self.user_bitrate_to_bitrate(frame_size, max_data_bytes);
        let mut frame_rate = fs / frame_size;
        let mut cbr_bytes = -1;
        if !self.use_vbr {
            let frame_rate12 = 12 * fs / frame_size;
            cbr_bytes =
                ((12 * self.bitrate_bps / 8 + frame_rate12 / 2) / frame_rate12).min(max_data_bytes);
            self.bitrate_bps = cbr_bytes * frame_rate12 * 8 / 12;
            max_data_bytes = 1.max(cbr_bytes);
        }
        if max_data_bytes < 3
            || self.bitrate_bps < 3 * frame_rate * 8
            || (frame_rate < 50 && (max_data_bytes * frame_rate < 300 || self.bitrate_bps < 2400))
        {
            let mut tocmode = self.strict_mode().unwrap_or(self.mode);
            let mut bw = if self.bandwidth == 0 {
                BANDWIDTH_NARROWBAND
            } else {
                self.bandwidth
            };
            let mut packet_code = 0;
            let mut num_multiframes = 0;
            if tocmode == 0 {
                tocmode = MODE_SILK_ONLY;
            }
            if frame_rate > 100 {
                tocmode = MODE_CELT_ONLY;
            }
            if frame_rate == 25 && tocmode != MODE_SILK_ONLY {
                frame_rate = 50;
                packet_code = 1;
            }
            if frame_rate <= 16 {
                if out_data_bytes == 1 || (tocmode == MODE_SILK_ONLY && frame_rate != 10) {
                    tocmode = MODE_SILK_ONLY;
                    packet_code = i32::from(frame_rate <= 12);
                    frame_rate = if frame_rate == 12 { 25 } else { 16 };
                } else {
                    num_multiframes = 50 / frame_rate;
                    frame_rate = 50;
                    packet_code = 3;
                }
            }
            if tocmode == MODE_SILK_ONLY && bw > BANDWIDTH_WIDEBAND {
                bw = BANDWIDTH_WIDEBAND;
            } else if tocmode == MODE_CELT_ONLY && bw == BANDWIDTH_MEDIUMBAND {
                bw = BANDWIDTH_NARROWBAND;
            } else if tocmode == MODE_HYBRID && bw <= BANDWIDTH_SUPERWIDEBAND {
                bw = BANDWIDTH_SUPERWIDEBAND;
            }
            let mut data =
                vec![gen_toc(tocmode, frame_rate, bw, self.stream_channels) | packet_code as u8];
            if packet_code == 3 {
                data.push(num_multiframes as u8);
            }
            let ret = data.len() as i32;
            max_data_bytes = max_data_bytes.max(ret);
            if !self.use_vbr {
                return packet::pad(&data, max_data_bytes as usize)
                    .map_err(|_| OpusError::Internal);
            }
            return Ok(data);
        }
        let max_rate = frame_rate * max_data_bytes * 8;
        let mut equiv_rate = compute_equiv_rate(
            self.bitrate_bps,
            self.channels,
            fs / frame_size,
            self.use_vbr,
            0,
            self.complexity,
            self.packet_loss_perc,
        );
        let voice_est = if self.signal_type == SIGNAL_VOICE {
            127
        } else if self.signal_type == SIGNAL_MUSIC {
            0
        } else {
            48
        };
        if self.force_channels != OPUS_AUTO && self.channels == 2 {
            self.stream_channels = self.force_channels;
        } else if self.channels == 2 {
            let mut stereo_threshold = STEREO_MUSIC_THRESHOLD
                + ((voice_est * voice_est * (STEREO_VOICE_THRESHOLD - STEREO_MUSIC_THRESHOLD))
                    >> 14);
            if self.stream_channels == 2 {
                stereo_threshold -= 1000;
            } else {
                stereo_threshold += 1000;
            }
            self.stream_channels = if equiv_rate > stereo_threshold { 2 } else { 1 };
        } else {
            self.stream_channels = self.channels;
        }
        self.departures.rate_mono = self.channels == 2 && self.stream_channels == 1;
        equiv_rate = compute_equiv_rate(
            self.bitrate_bps,
            self.stream_channels,
            fs / frame_size,
            self.use_vbr,
            0,
            self.complexity,
            self.packet_loss_perc,
        );
        if self.application == APPLICATION_RESTRICTED_LOWDELAY {
            self.mode = MODE_CELT_ONLY;
        } else if self.user_forced_mode == OPUS_AUTO {
            let mode_voice = mult16_32_q15(Q15ONE - stereo_width, MODE_THRESHOLDS[0][0])
                + mult16_32_q15(stereo_width, MODE_THRESHOLDS[1][0]);
            let mode_music = mult16_32_q15(Q15ONE - stereo_width, MODE_THRESHOLDS[1][1])
                + mult16_32_q15(stereo_width, MODE_THRESHOLDS[1][1]);
            let mut threshold =
                mode_music + ((voice_est * voice_est * (mode_voice - mode_music)) >> 14);
            if self.prev_mode == MODE_CELT_ONLY {
                threshold -= 4000;
            } else if self.prev_mode > 0 {
                threshold += 4000;
            }
            self.mode = if equiv_rate >= threshold {
                MODE_CELT_ONLY
            } else {
                MODE_SILK_ONLY
            };
            if max_data_bytes < (if frame_rate > 50 { 9000 } else { 6000 }) * frame_size / (fs * 8)
            {
                self.mode = MODE_CELT_ONLY;
            }
        } else {
            self.mode = self.user_forced_mode;
        }
        if self.mode != MODE_CELT_ONLY && frame_size < fs / 100 {
            self.mode = MODE_CELT_ONLY;
        }
        let mut redundancy = false;
        let mut celt_to_silk = false;
        let mut to_celt = false;
        if self.prev_mode > 0
            && ((self.mode != MODE_CELT_ONLY && self.prev_mode == MODE_CELT_ONLY)
                || (self.mode == MODE_CELT_ONLY && self.prev_mode != MODE_CELT_ONLY))
        {
            redundancy = true;
            celt_to_silk = self.mode != MODE_CELT_ONLY;
            if !celt_to_silk {
                if frame_size >= fs / 100 {
                    self.mode = self.prev_mode;
                    to_celt = true;
                } else {
                    redundancy = false;
                }
            }
        }
        if self.stream_channels == 1
            && self.prev_channels == 2
            && !self.to_mono
            && self.mode != MODE_CELT_ONLY
            && self.prev_mode != MODE_CELT_ONLY
        {
            self.to_mono = true;
            self.stream_channels = 2;
        } else {
            self.to_mono = false;
        }
        equiv_rate = compute_equiv_rate(
            self.bitrate_bps,
            self.stream_channels,
            fs / frame_size,
            self.use_vbr,
            self.mode,
            self.complexity,
            self.packet_loss_perc,
        );
        let prefill = self.mode != MODE_CELT_ONLY && self.prev_mode == MODE_CELT_ONLY;
        if prefill {
            self.silk = Self::new_silk(fs);
        }
        if self.mode == MODE_CELT_ONLY || self.first || self.silk_allow_bandwidth_switch {
            let (voice_t, music_t) = if self.channels == 2 && self.force_channels != 1 {
                (
                    &STEREO_VOICE_BANDWIDTH_THRESHOLDS,
                    &STEREO_MUSIC_BANDWIDTH_THRESHOLDS,
                )
            } else {
                (
                    &MONO_VOICE_BANDWIDTH_THRESHOLDS,
                    &MONO_MUSIC_BANDWIDTH_THRESHOLDS,
                )
            };
            let mut thresholds = [0_i32; 8];
            for i in 0..8 {
                thresholds[i] =
                    music_t[i] + ((voice_est * voice_est * (voice_t[i] - music_t[i])) >> 14);
            }
            let mut bandwidth = BANDWIDTH_FULLBAND;
            loop {
                let idx = (2 * (bandwidth - BANDWIDTH_MEDIUMBAND)) as usize;
                let mut threshold = thresholds[idx];
                let hysteresis = thresholds[idx + 1];
                if !self.first {
                    if self.auto_bandwidth >= bandwidth {
                        threshold -= hysteresis;
                    } else {
                        threshold += hysteresis;
                    }
                }
                if equiv_rate >= threshold {
                    break;
                }
                bandwidth -= 1;
                if bandwidth <= BANDWIDTH_NARROWBAND {
                    break;
                }
            }
            if bandwidth == BANDWIDTH_MEDIUMBAND {
                bandwidth = BANDWIDTH_WIDEBAND;
            }
            self.bandwidth = bandwidth;
            self.auto_bandwidth = bandwidth;
            if !self.first
                && self.mode != MODE_CELT_ONLY
                && !self.silk_in_wb_without_variable_lp
                && self.bandwidth > BANDWIDTH_WIDEBAND
            {
                self.bandwidth = BANDWIDTH_WIDEBAND;
            }
        }
        if self.bandwidth > self.max_bandwidth {
            self.bandwidth = self.max_bandwidth;
        }
        if self.user_bandwidth != OPUS_AUTO {
            self.bandwidth = self.user_bandwidth;
        }
        if self.mode != MODE_CELT_ONLY
            && max_rate < 15000
            && self.strict_mode() != Some(MODE_HYBRID)
        {
            self.bandwidth = self.bandwidth.min(BANDWIDTH_WIDEBAND);
        }
        if fs <= 24000 && self.bandwidth > BANDWIDTH_SUPERWIDEBAND {
            self.bandwidth = BANDWIDTH_SUPERWIDEBAND;
        }
        if fs <= 16000 && self.bandwidth > BANDWIDTH_WIDEBAND {
            self.bandwidth = BANDWIDTH_WIDEBAND;
        }
        if fs <= 12000 && self.bandwidth > BANDWIDTH_MEDIUMBAND {
            self.bandwidth = BANDWIDTH_MEDIUMBAND;
        }
        if fs <= 8000 && self.bandwidth > BANDWIDTH_NARROWBAND {
            self.bandwidth = BANDWIDTH_NARROWBAND;
        }
        self.celt.set_lsb_depth(lsb_depth);
        if self.mode == MODE_CELT_ONLY && self.bandwidth == BANDWIDTH_MEDIUMBAND {
            self.bandwidth = BANDWIDTH_WIDEBAND;
        }
        match self.strict_mode() {
            Some(MODE_SILK_ONLY) if self.mode == MODE_SILK_ONLY => {
                self.bandwidth = self.bandwidth.min(BANDWIDTH_WIDEBAND);
            }
            Some(MODE_HYBRID) if self.mode == MODE_HYBRID => {
                self.bandwidth = self.bandwidth.max(BANDWIDTH_SUPERWIDEBAND);
            }
            _ => {}
        }
        let curr_bandwidth = self.bandwidth;
        if self.mode == MODE_SILK_ONLY && curr_bandwidth > BANDWIDTH_WIDEBAND {
            self.mode = MODE_HYBRID;
        }
        if self.mode == MODE_HYBRID && curr_bandwidth <= BANDWIDTH_WIDEBAND {
            self.mode = MODE_SILK_ONLY;
        }
        // Native departure (see `departures`): a full-width stereo SILK
        // candidate, after libopus's decisions (which keep its own stream
        // channels for the next packet's hysteresis).
        self.departures.decided_channels = self.stream_channels;
        self.departures.coded_to_mono = self.to_mono;
        if self.departures.candidate.force_stereo
            && self.channels == 2
            && self.mode == MODE_SILK_ONLY
        {
            self.stream_channels = 2;
            self.to_mono = false;
        }
        if (frame_size > fs / 50 && self.mode != MODE_SILK_ONLY) || frame_size > 3 * fs / 50 {
            let enc_frame_size = if self.mode == MODE_SILK_ONLY {
                if frame_size == 2 * fs / 25 {
                    fs / 25
                } else if frame_size == 3 * fs / 25 {
                    3 * fs / 50
                } else {
                    fs / 50
                }
            } else {
                fs / 50
            };
            let nb_frames = frame_size / enc_frame_size;
            let max_header_bytes = if nb_frames == 2 {
                3
            } else {
                2 + (nb_frames - 1) * 2
            };
            let repacketize_len = if self.use_vbr || self.user_bitrate_bps == BITRATE_MAX {
                out_data_bytes
            } else {
                cbr_bytes.min(out_data_bytes)
            };
            let max_len_sum = nb_frames + repacketize_len - max_header_bytes;
            let bak_to_mono = self.to_mono;
            if bak_to_mono {
                self.force_channels = 1;
            } else {
                self.prev_channels = self.stream_channels;
            }
            let mut frames = Vec::with_capacity(nb_frames as usize);
            let mut tot_size = 0;
            let ch = self.channels as usize;
            let efs = enc_frame_size as usize;
            for i in 0..nb_frames {
                self.to_mono = false;
                self.nonfinal_frame = i < nb_frames - 1;
                let frame_to_celt = to_celt && i == nb_frames - 1;
                let frame_redundancy = redundancy && (frame_to_celt || (!to_celt && i == 0));
                let mut curr_max = (3 * self.bitrate_bps / (3 * 8 * fs / enc_frame_size))
                    .min(max_len_sum / nb_frames);
                curr_max = (max_len_sum - tot_size).min(curr_max);
                let start = i as usize * ch * efs;
                let frame = self.encode_frame_native(
                    &pcm[start..start + ch * efs],
                    enc_frame_size,
                    curr_max,
                    frame_redundancy,
                    celt_to_silk,
                    prefill,
                    equiv_rate,
                    frame_to_celt,
                    false,
                )?;
                tot_size += frame.len() as i32;
                frames.push(frame);
            }
            self.to_mono = bak_to_mono;
            return packet::repacketize(&frames, repacketize_len as usize, !self.use_vbr)
                .map_err(|_| OpusError::Internal);
        }
        self.encode_frame_native(
            pcm,
            frame_size,
            max_data_bytes,
            redundancy,
            celt_to_silk,
            prefill,
            equiv_rate,
            to_celt,
            true,
        )
    }

    /// `opus_encode_frame_native`. With `pad` unset, CBR packets are
    /// returned unpadded (the repacketizer drops the padding anyway).
    fn encode_frame_native(
        &mut self,
        pcm: &[i16],
        frame_size: i32,
        orig_max_data_bytes: i32,
        redundancy: bool,
        celt_to_silk: bool,
        prefill: bool,
        equiv_rate: i32,
        to_celt: bool,
        pad: bool,
    ) -> Result<Vec<u8>, OpusError> {
        let fs = self.fs;
        let ch = self.channels as usize;
        let fsz = frame_size as usize;
        let max_data_bytes = orig_max_data_bytes.min(1276);
        self.range_final = 0;
        let mut curr_bandwidth = self.bandwidth;
        let delay_compensation = if self.application == APPLICATION_RESTRICTED_LOWDELAY {
            0
        } else {
            self.delay_compensation
        };
        let total_buffer = delay_compensation as usize;
        let frame_rate = fs / frame_size;
        let mut redundancy = redundancy;
        let mut celt_to_silk = celt_to_silk;
        // 0: none, 1: after silk_InitEncoder, 2: keeping the rate control.
        let mut prefill = i32::from(prefill);
        if self.silk_bw_switch {
            // The first frame at a new SILK bandwidth.
            redundancy = true;
            celt_to_silk = true;
            self.silk_bw_switch = false;
            prefill = 2;
        }
        if self.mode == MODE_CELT_ONLY {
            redundancy = false;
        }
        let mut redundancy_bytes = 0;
        if redundancy {
            redundancy_bytes = compute_redundancy_bytes(
                max_data_bytes,
                self.bitrate_bps,
                frame_rate,
                self.stream_channels,
            );
            if redundancy_bytes == 0 {
                redundancy = false;
            }
        }
        let bytes_target =
            (max_data_bytes - redundancy_bytes).min(self.bitrate_bps * frame_size / (fs * 8)) - 1;
        let mut enc =
            RangeEncoder::new((max_data_bytes - 1) as usize).map_err(|_| OpusError::Internal)?;
        let mut pcm_buf = vec![0_i16; (total_buffer + fsz) * ch];
        let eb = self.encoder_buffer as usize;
        pcm_buf[..total_buffer * ch]
            .copy_from_slice(&self.delay_buffer[(eb - total_buffer) * ch..eb * ch]);
        dc_reject(
            pcm,
            3,
            &mut pcm_buf[total_buffer * ch..],
            &mut self.hp_mem,
            fsz,
            ch,
            fs,
        );

        let mut hb_gain = Q15ONE;
        let mut silk_status = None;
        let mut silk_bit_rate = 0;
        if self.mode != MODE_CELT_ONLY {
            let total_bit_rate = 8 * bytes_target * frame_rate;
            if self.mode == MODE_HYBRID {
                silk_bit_rate = compute_silk_rate_for_hybrid(
                    total_bit_rate,
                    curr_bandwidth,
                    fs == 50 * frame_size,
                    self.use_vbr,
                    false,
                    self.stream_channels,
                );
                let celt_rate = total_bit_rate - silk_bit_rate;
                hb_gain = Q15ONE - (super::celt::fix::celt_exp2(-celt_rate) >> 1);
            } else {
                silk_bit_rate = total_bit_rate;
            }
            let mut desired_khz = match curr_bandwidth {
                BANDWIDTH_NARROWBAND => 8,
                BANDWIDTH_MEDIUMBAND => 12,
                _ => 16,
            };
            let min_khz = if self.mode == MODE_HYBRID { 16 } else { 8 };
            let mut max_khz = 16;
            if self.mode == MODE_SILK_ONLY {
                let mut effective_max_rate = frame_rate * max_data_bytes * 8;
                if frame_rate > 50 {
                    effective_max_rate = effective_max_rate * 2 / 3;
                }
                if effective_max_rate < 8000 {
                    max_khz = 12;
                    desired_khz = desired_khz.min(12);
                }
                if effective_max_rate < 7000 {
                    max_khz = 8;
                    desired_khz = desired_khz.min(8);
                }
            }
            let mut use_cbr = !self.use_vbr;
            let mut max_bits = (max_data_bytes - 1) * 8;
            if redundancy && redundancy_bytes >= 2 {
                max_bits -= redundancy_bytes * 8 + 1;
                if self.mode == MODE_HYBRID {
                    max_bits -= 20;
                }
            }
            if use_cbr {
                if self.mode == MODE_HYBRID {
                    let other_bits =
                        i32::from(0.max(max_bits - silk_bit_rate * frame_size / fs) as i16);
                    max_bits = 0.max(max_bits - other_bits * 3 / 4);
                    use_cbr = false;
                }
            } else if self.mode == MODE_HYBRID {
                let max_bit_rate = compute_silk_rate_for_hybrid(
                    max_bits * fs / frame_size,
                    curr_bandwidth,
                    fs == 50 * frame_size,
                    self.use_vbr,
                    false,
                    self.stream_channels,
                );
                max_bits = max_bit_rate * frame_size / fs;
            }
            let api_khz = (fs / 1000) as usize;
            let mut control = PacketControl {
                channels_api: ch,
                channels_internal: self.stream_channels as usize,
                bit_rate: silk_bit_rate,
                max_bits,
                use_cbr,
                to_mono: self.to_mono,
                opus_vad_active: true,
                force_stereo: self.departures.candidate.force_stereo,
                unshaped: self.departures.candidate.unshaped,
                cheap_nlsf: self.departures.candidate.cheap_nlsf,
                mid_only: self.departures.candidate.mid_only,
            };
            let narrow = self.departures.narrowband_active && self.mode == MODE_SILK_ONLY;
            let mut rate = RateControl {
                api_khz,
                max_internal_khz: if narrow { 8 } else { max_khz },
                min_internal_khz: if narrow { 8 } else { min_khz },
                desired_internal_khz: if narrow { 8 } else { desired_khz },
                payload_ms: (1000 * frame_size / fs) as usize,
                complexity: self.complexity as usize,
                opus_can_switch: self.silk_can_switch,
                switch_ready: false,
            };
            self.silk.set_silence_coding(if self.mode == MODE_HYBRID {
                self.hybrid_silence
            } else {
                self.silk_silence
            });
            if prefill != 0 {
                let n4 = (fs / 400) as usize;
                let prefill_offset = ch * (eb - delay_compensation as usize - n4);
                gain_fade(
                    &mut self.delay_buffer[prefill_offset..],
                    0,
                    Q15ONE,
                    120,
                    n4,
                    ch,
                    fs,
                );
                self.delay_buffer[..prefill_offset].fill(0);
                self.silk.prefill_controlled(
                    &self.delay_buffer,
                    &mut control,
                    &mut rate,
                    prefill == 2,
                );
                // Prevent a second switch in the real encode call.
                self.silk_can_switch = false;
                rate.opus_can_switch = false;
            }
            self.silk.encode_controlled(
                &pcm_buf[total_buffer * ch..],
                &mut enc,
                &mut control,
                &mut rate,
            );
            let status = self.silk.status(self.to_mono);
            self.silk_allow_bandwidth_switch = status.allow_bandwidth_switch;
            self.silk_in_wb_without_variable_lp = status.in_wb_without_variable_lp;
            if self.mode == MODE_SILK_ONLY {
                curr_bandwidth = match status.internal_khz {
                    8 => BANDWIDTH_NARROWBAND,
                    12 => BANDWIDTH_MEDIUMBAND,
                    _ => BANDWIDTH_WIDEBAND,
                };
            }
            self.silk_can_switch = rate.switch_ready && !self.nonfinal_frame;
            if self.silk_can_switch {
                redundancy_bytes = compute_redundancy_bytes(
                    max_data_bytes,
                    self.bitrate_bps,
                    frame_rate,
                    self.stream_channels,
                );
                redundancy = redundancy_bytes != 0;
                celt_to_silk = false;
                self.silk_bw_switch = true;
            }
            silk_status = Some(status);
        }

        let endband = match curr_bandwidth {
            BANDWIDTH_NARROWBAND => 13,
            BANDWIDTH_MEDIUMBAND | BANDWIDTH_WIDEBAND => 17,
            BANDWIDTH_SUPERWIDEBAND => 19,
            _ => 21,
        };
        self.celt.set_end_band(endband);
        self.celt.set_stream_channels(self.stream_channels as usize);
        self.celt.set_bitrate(BITRATE_MAX);
        if self.mode != MODE_SILK_ONLY {
            self.celt.set_prediction(2);
        }
        let n4 = (fs / 400) as usize;
        let tmp_prefill: Option<Vec<i16>> =
            if self.mode != MODE_SILK_ONLY && self.mode != self.prev_mode && self.prev_mode > 0 {
                let s = (eb - total_buffer - n4) * ch;
                Some(self.delay_buffer[s..s + n4 * ch].to_vec())
            } else {
                None
            };
        if eb > fsz + total_buffer {
            self.delay_buffer.copy_within(fsz * ch..eb * ch, 0);
            let s = (eb - fsz - total_buffer) * ch;
            self.delay_buffer[s..eb * ch].copy_from_slice(&pcm_buf[..(fsz + total_buffer) * ch]);
        } else {
            let s = (fsz + total_buffer - eb) * ch;
            self.delay_buffer[..eb * ch].copy_from_slice(&pcm_buf[s..s + eb * ch]);
        }
        if self.prev_hb_gain < Q15ONE || hb_gain < Q15ONE {
            gain_fade(&mut pcm_buf, self.prev_hb_gain, hb_gain, 120, fsz, ch, fs);
        }
        self.prev_hb_gain = hb_gain;
        if let Some(status) = silk_status {
            self.stereo_width_q14 = status.stereo_width_q14;
        }
        if self.mode != MODE_HYBRID || self.stream_channels == 1 {
            self.stereo_width_q14 = if equiv_rate > 32000 {
                16384
            } else if equiv_rate < 16000 {
                0
            } else {
                16384 - 2048 * (32000 - equiv_rate) / (equiv_rate - 14000)
            };
        }
        if self.channels == 2
            && (self.hybrid_stereo_width_q14 < (1 << 14) || self.stereo_width_q14 < (1 << 14))
        {
            let g1 = i32::from(self.hybrid_stereo_width_q14 as i16);
            let g2 = i32::from(self.stereo_width_q14 as i16);
            let g1 = if g1 == 16384 {
                Q15ONE
            } else {
                i32::from((g1 << 1) as i16)
            };
            let g2 = if g2 == 16384 {
                Q15ONE
            } else {
                i32::from((g2 << 1) as i16)
            };
            stereo_fade(&mut pcm_buf, g1, g2, 120, fsz, ch, fs);
            self.hybrid_stereo_width_q14 = self.stereo_width_q14;
        }
        let hybrid = self.mode == MODE_HYBRID;
        if self.mode != MODE_CELT_ONLY
            && enc.tell() as i32 + 17 + 20 * i32::from(hybrid) <= 8 * (max_data_bytes - 1)
        {
            if hybrid {
                let _ = enc.ec_enc_bit_logp(redundancy, 12);
            }
            if redundancy {
                let _ = enc.ec_enc_bit_logp(celt_to_silk, 1);
                let max_redundancy = if hybrid {
                    (max_data_bytes - 1) - ((enc.tell() as i32 + 8 + 3 + 7) >> 3)
                } else {
                    (max_data_bytes - 1) - ((enc.tell() as i32 + 7) >> 3)
                };
                redundancy_bytes = max_redundancy.min(redundancy_bytes);
                redundancy_bytes = 257.min(2.max(redundancy_bytes));
                if hybrid {
                    let _ = enc.ec_enc_uint((redundancy_bytes - 2) as u32, 256);
                }
            }
        } else {
            redundancy = false;
        }
        if !redundancy {
            self.silk_bw_switch = false;
            redundancy_bytes = 0;
            celt_to_silk = false;
        }
        let start_band = if self.mode == MODE_CELT_ONLY { 0 } else { 17 };
        let mut nb_compr_bytes;
        if self.mode == MODE_SILK_ONLY {
            nb_compr_bytes = (enc.tell() as i32 + 7) >> 3;
        } else {
            nb_compr_bytes = (max_data_bytes - 1) - redundancy_bytes;
            enc.shrink(nb_compr_bytes as usize);
        }
        if hybrid && let Some(status) = silk_status {
            self.celt.set_silk_info(SilkInfo {
                signal_type: status.signal_type,
                offset: status.offset,
            });
        }
        let mut redundant_rng = 0;
        let mut redundant: Option<Vec<u8>> = None;
        if redundancy && celt_to_silk {
            self.celt.set_start_band(0);
            self.celt.set_vbr(false);
            self.celt.set_bitrate(BITRATE_MAX);
            let n2 = (fs / 200) as usize;
            let frame = self
                .celt
                .encode(&pcm_buf, n2, redundancy_bytes as usize)
                .map_err(|_| OpusError::Internal)?;
            redundant_rng = self.celt.final_range();
            self.celt.reset();
            redundant = Some(frame);
        }
        self.celt.set_start_band(start_band);
        let mut ret = 0;
        if self.mode != MODE_SILK_ONLY {
            self.celt.set_vbr(self.use_vbr);
            if hybrid {
                if self.use_vbr {
                    self.celt.set_bitrate(self.bitrate_bps - silk_bit_rate);
                    self.celt.set_vbr_constraint(false);
                }
            } else if self.use_vbr {
                self.celt.set_vbr(true);
                self.celt.set_vbr_constraint(self.vbr_constraint);
                self.celt.set_bitrate(self.bitrate_bps);
            }
            if let Some(prefill_pcm) = tmp_prefill {
                self.celt.reset();
                let _ = self.celt.encode(&prefill_pcm, n4, 2);
                self.celt.set_prediction(0);
            }
            if enc.tell() as i32 <= 8 * nb_compr_bytes {
                ret = self
                    .celt
                    .encode_with_ec(&pcm_buf, fsz, nb_compr_bytes as usize, &mut enc)
                    .map_err(|_| OpusError::Internal)? as i32;
                if redundancy && celt_to_silk && hybrid && nb_compr_bytes != ret {
                    nb_compr_bytes = ret + redundancy_bytes;
                }
            }
        }
        if redundancy && !celt_to_silk {
            let n2 = (fs / 200) as usize;
            self.celt.reset();
            self.celt.set_start_band(0);
            self.celt.set_prediction(0);
            self.celt.set_vbr(false);
            self.celt.set_bitrate(BITRATE_MAX);
            if hybrid {
                nb_compr_bytes = ret;
            }
            let s4 = ch * (fsz - n2 - n4);
            let _ = self.celt.encode(&pcm_buf[s4..s4 + ch * n4], n4, 2);
            let s2 = ch * (fsz - n2);
            let frame = self
                .celt
                .encode(&pcm_buf[s2..s2 + ch * n2], n2, redundancy_bytes as usize)
                .map_err(|_| OpusError::Internal)?;
            redundant_rng = self.celt.final_range();
            redundant = Some(frame);
        }
        let toc = gen_toc(self.mode, frame_rate, curr_bandwidth, self.stream_channels);
        let range = enc.range();
        let tell = enc.tell() as i32;
        // A busted SILK frame overflows the range coder; it is replaced by
        // a PLC frame below.
        let busted = tell > (max_data_bytes - 1) * 8;
        self.silk_busted |= busted;
        let payload = if busted {
            enc.finish_unchecked()
        } else {
            enc.finish().map_err(|_| OpusError::Internal)?
        };
        self.range_final = range ^ redundant_rng;
        self.prev_mode = if to_celt { MODE_CELT_ONLY } else { self.mode };
        self.prev_channels = self.stream_channels;
        self.prev_framesize = frame_size;
        self.first = false;
        let mut data = vec![toc];
        let mut ret = if self.mode == MODE_SILK_ONLY {
            nb_compr_bytes
        } else {
            ret
        };
        if busted {
            if max_data_bytes < 2 {
                return Err(OpusError::BufferTooSmall);
            }
            // libopus keeps counting the redundancy bytes, which then come
            // from its range coder's (full) buffer after the zero byte.
            data.push(0);
            self.range_final = 0;
            redundant = None;
            let r = redundancy_bytes as usize;
            let tail = payload.get(1..(1 + r).min(payload.len())).unwrap_or(&[]);
            data.extend_from_slice(tail);
            data.resize(2 + r, 0);
        } else {
            let main = &payload[..(nb_compr_bytes.min(payload.len() as i32)) as usize];
            let mut main = main.to_vec();
            if self.mode == MODE_SILK_ONLY && !redundancy {
                while ret > 2 && main[ret as usize - 1] == 0 {
                    ret -= 1;
                }
            }
            main.truncate(if self.mode == MODE_SILK_ONLY {
                ret as usize
            } else {
                main.len()
            });
            data.extend_from_slice(&main);
        }
        if let Some(frame) = redundant {
            // Redundancy sits right after the coded bytes.
            data.truncate(1 + ret as usize);
            data.extend_from_slice(&frame);
            data.resize(1 + ret as usize + redundancy_bytes as usize, 0);
        }
        if pad && !self.use_vbr {
            return packet::pad(&data, orig_max_data_bytes as usize)
                .map_err(|_| OpusError::Internal);
        }
        Ok(data)
    }
}
