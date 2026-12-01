//! Port of the pinned libopus fixed-point SILK encoder core
//! (`silk/fixed/*_FIX.c` and the shared `silk/*.c` encoder sources; Copyright
//! 2006-2011 Skype Limited, BSD-3-Clause; see bundled COPYING).
//!
//! [`ChannelEncoder`] is `silk_encoder_state_FIX` with `silk_encode_frame_FIX`
//! (analysis, rate control, delayed-decision quantization and entropy
//! coding); [`CoreEncoder`] is the `silk_Encode` packet layer around it.
//! The arithmetic follows the C bit for bit; names keep the C identifiers.
//!
//! The port keeps libopus's loop structure, argument lists and short names so
//! it can be checked line by line against the C, hence the style allowances
//! below for the whole module tree.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::explicit_counter_loop,
    clippy::many_single_char_names,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::struct_excessive_bools,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]

mod entropy;
mod gain;
mod lpc;
mod ltp;
mod macros;
mod nsq;
mod pitch;
pub mod resampler;
mod shape;
mod sigproc;
mod stereo;
mod tables;
mod vad;

use crate::range::RangeEncoder;
use macros::{fix_const, fix_const_f32, lshift_sat32, sat16, smlabb, smlawb, smulbb, smulwb};
use nsq::{NsqConfig, NsqInputs, NsqState};
use tables::{
    PITCH_CONTOUR_10_MS_I_CDF, PITCH_CONTOUR_10_MS_NB_I_CDF, PITCH_CONTOUR_I_CDF,
    PITCH_CONTOUR_NB_I_CDF, UNIFORM4_I_CDF, UNIFORM6_I_CDF, UNIFORM8_I_CDF,
};

const MAX_NB_SUBFR: usize = 4;
const MAX_LPC_ORDER: usize = 16;
const MAX_SHAPE_LPC_ORDER: usize = 24;
const LTP_ORDER: usize = 5;
const MAX_FS_KHZ: usize = 16;
const SUB_FRAME_LENGTH_MS: usize = 5;
const MAX_SUB_FRAME_LENGTH: usize = SUB_FRAME_LENGTH_MS * MAX_FS_KHZ;
const MAX_FRAME_LENGTH: usize = SUB_FRAME_LENGTH_MS * MAX_NB_SUBFR * MAX_FS_KHZ;
const LTP_MEM_LENGTH_MS: usize = 20;
const LA_PITCH_MS: usize = 2;
const LA_SHAPE_MS: usize = 5;
const LA_SHAPE_MAX: usize = LA_SHAPE_MS * MAX_FS_KHZ;
const FIND_PITCH_LPC_WIN_MS: usize = 20 + (LA_PITCH_MS << 1);
const FIND_PITCH_LPC_WIN_MS_2_SF: usize = 10 + (LA_PITCH_MS << 1);
const TYPE_NO_VOICE_ACTIVITY: i8 = 0;
const TYPE_UNVOICED: i8 = 1;
const TYPE_VOICED: i8 = 2;
const NB_SPEECH_FRAMES_BEFORE_DTX: i32 = 10;
const MAX_CONSECUTIVE_DTX: i32 = 20;
const BITRESERVOIR_DECAY_TIME_MS: i32 = 500;

/// libopus `condCoding`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CondCoding {
    Independently,
    /// Independent after skipped side frames; used by multi-frame packets.
    #[allow(dead_code)]
    IndependentlyNoLtpScaling,
    Conditionally,
}

/// `SideInfoIndices`.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SideInfoIndices {
    pub gains_indices: [i8; MAX_NB_SUBFR],
    pub ltp_index: [i8; MAX_NB_SUBFR],
    pub nlsf_indices: [i8; MAX_LPC_ORDER + 1],
    pub lag_index: i16,
    pub contour_index: i8,
    pub signal_type: i8,
    pub quant_offset_type: i8,
    pub nlsf_interp_coef_q2: i8,
    pub per_index: i8,
    pub ltp_scale_index: i8,
    pub seed: i8,
}

/// `silk_shape_state_FIX`.
#[derive(Clone, Copy, Debug, Default)]
struct ShapeState {
    last_gain_index: i8,
    harm_shape_gain_smth_q16: i32,
    tilt_smth_q16: i32,
}

/// `silk_encoder_control_FIX`.
#[derive(Clone, Debug)]
struct EncoderControl {
    gains_q16: [i32; MAX_NB_SUBFR],
    pred_coef_q12: [[i16; MAX_LPC_ORDER]; 2],
    ltp_coef_q14: [i16; LTP_ORDER * MAX_NB_SUBFR],
    ltp_scale_q14: i32,
    pitch_l: [i32; MAX_NB_SUBFR],
    ar_q13: [i16; MAX_NB_SUBFR * MAX_SHAPE_LPC_ORDER],
    lf_shp_q14: [i32; MAX_NB_SUBFR],
    tilt_q14: [i32; MAX_NB_SUBFR],
    harm_shape_gain_q14: [i32; MAX_NB_SUBFR],
    lambda_q10: i32,
    input_quality_q14: i32,
    coding_quality_q14: i32,
    pred_gain_q16: i32,
    ltp_red_cod_gain_q7: i32,
    res_nrg: [i32; MAX_NB_SUBFR],
    res_nrg_q: [i32; MAX_NB_SUBFR],
    gains_unq_q16: [i32; MAX_NB_SUBFR],
    last_gain_index_prev: i8,
}

impl Default for EncoderControl {
    fn default() -> Self {
        Self {
            gains_q16: [0; MAX_NB_SUBFR],
            pred_coef_q12: [[0; MAX_LPC_ORDER]; 2],
            ltp_coef_q14: [0; LTP_ORDER * MAX_NB_SUBFR],
            ltp_scale_q14: 0,
            pitch_l: [0; MAX_NB_SUBFR],
            ar_q13: [0; MAX_NB_SUBFR * MAX_SHAPE_LPC_ORDER],
            lf_shp_q14: [0; MAX_NB_SUBFR],
            tilt_q14: [0; MAX_NB_SUBFR],
            harm_shape_gain_q14: [0; MAX_NB_SUBFR],
            lambda_q10: 0,
            input_quality_q14: 0,
            coding_quality_q14: 0,
            pred_gain_q16: 0,
            ltp_red_cod_gain_q7: 0,
            res_nrg: [0; MAX_NB_SUBFR],
            res_nrg_q: [0; MAX_NB_SUBFR],
            gains_unq_q16: [0; MAX_NB_SUBFR],
            last_gain_index_prev: 0,
        }
    }
}

/// `silk_encoder_state_FIX` for one coded channel at a fixed internal rate.
#[derive(Clone, Debug)]
pub(super) struct ChannelEncoder {
    fs_khz: usize,
    nb_subfr: usize,
    frame_length: usize,
    subfr_length: usize,
    ltp_mem_length: usize,
    la_pitch: usize,
    la_shape: usize,
    shape_win_length: usize,
    pitch_lpc_win_length: usize,
    predict_lpc_order: usize,
    shaping_lpc_order: usize,
    pitch_estimation_complexity: usize,
    pitch_estimation_lpc_order: usize,
    pitch_estimation_threshold_q16: i32,
    n_states_delayed_decision: usize,
    use_interpolated_nlsfs: bool,
    nlsf_msvq_survivors: usize,
    warping_q16: i32,
    n_frames_per_packet: usize,
    packet_loss_perc: i32,
    use_cbr: bool,
    lbrr_flag: bool,
    pitch_lag_low_bits_icdf: &'static [u8],
    pitch_contour_icdf: &'static [u8],

    vad: vad::VadState,
    nsq: NsqState,
    shape: ShapeState,
    x_buf: Vec<i16>,
    ltp_corr_q15: i32,
    prev_nlsfq_q15: [i16; MAX_LPC_ORDER],
    speech_activity_q8: i32,
    input_tilt_q15: i32,
    input_quality_bands_q15: [i32; 4],
    snr_db_q7: i32,
    target_rate_bps: i32,
    prev_lag: i32,
    prev_signal_type: i8,
    sum_log_gain_q7: i32,
    first_frame_after_reset: bool,
    frame_counter: i32,
    ec_prev_signal_type: i8,
    ec_prev_lag_index: i16,
    no_speech_counter: i32,
    in_dtx: bool,
    /// Native deviation: the frame being coded is digital silence (this and
    /// the previous input frame are all zero), whose gain may fall at once so
    /// silence decodes within one LSB.
    silent: bool,
    /// Native departure (10 ms low-rate stereo, see `SilkEncoder::encode_core`):
    /// the noise shaping filters are disabled, which gives white quantization
    /// noise and the most waveform SNR.
    unshaped: bool,
    /// Native departure (same regime): the NLSF quantizer weighs rate twice
    /// as much, leaving more of a tiny frame budget for the excitation.
    cheap_nlsf: bool,
    indices: SideInfoIndices,
    pulses: Vec<i8>,
}

impl ChannelEncoder {
    /// `silk_init_encoder` followed by `silk_control_encoder` for a fixed
    /// internal rate (`fs_khz` 8, 12 or 16), 10 or 20 ms frames and complexity.
    pub(super) fn new(fs_khz: usize, packet_size_ms: usize, complexity: usize) -> Self {
        let mut state = Self {
            fs_khz: 0,
            nb_subfr: 0,
            frame_length: 0,
            subfr_length: 0,
            ltp_mem_length: 0,
            la_pitch: 0,
            la_shape: 0,
            shape_win_length: 0,
            pitch_lpc_win_length: 0,
            predict_lpc_order: 0,
            shaping_lpc_order: 0,
            pitch_estimation_complexity: 0,
            pitch_estimation_lpc_order: 0,
            pitch_estimation_threshold_q16: 0,
            n_states_delayed_decision: 0,
            use_interpolated_nlsfs: false,
            nlsf_msvq_survivors: 0,
            warping_q16: 0,
            n_frames_per_packet: 1,
            packet_loss_perc: 0,
            use_cbr: false,
            lbrr_flag: false,
            pitch_lag_low_bits_icdf: &UNIFORM4_I_CDF,
            pitch_contour_icdf: &PITCH_CONTOUR_NB_I_CDF,
            vad: vad::VadState::default(),
            nsq: NsqState::default(),
            shape: ShapeState::default(),
            x_buf: vec![0; 2 * MAX_FRAME_LENGTH + LA_SHAPE_MAX],
            ltp_corr_q15: 0,
            prev_nlsfq_q15: [0; MAX_LPC_ORDER],
            speech_activity_q8: 0,
            input_tilt_q15: 0,
            input_quality_bands_q15: [0; 4],
            snr_db_q7: 0,
            target_rate_bps: 0,
            prev_lag: 0,
            prev_signal_type: 0,
            sum_log_gain_q7: 0,
            first_frame_after_reset: true,
            frame_counter: 0,
            ec_prev_signal_type: 0,
            ec_prev_lag_index: 0,
            no_speech_counter: 0,
            in_dtx: false,
            silent: false,
            unshaped: false,
            cheap_nlsf: false,
            indices: SideInfoIndices::default(),
            pulses: vec![0; MAX_FRAME_LENGTH + 16],
        };
        state.setup_fs(fs_khz, packet_size_ms);
        state.setup_complexity(complexity);
        state
    }

    /// `silk_setup_fs` from an uninitialized state.
    fn setup_fs(&mut self, fs_khz: usize, packet_size_ms: usize) {
        if packet_size_ms <= 10 {
            self.n_frames_per_packet = 1;
            self.nb_subfr = if packet_size_ms == 10 { 2 } else { 1 };
        } else {
            self.n_frames_per_packet = packet_size_ms / 20;
            self.nb_subfr = MAX_NB_SUBFR;
        }
        self.target_rate_bps = 0;
        self.shape = ShapeState::default();
        self.nsq = NsqState::default();
        self.prev_nlsfq_q15 = [0; MAX_LPC_ORDER];
        self.prev_lag = 100;
        self.first_frame_after_reset = true;
        self.shape.last_gain_index = 10;
        self.nsq.lag_prev = 100;
        self.nsq.prev_gain_q16 = 65536;
        self.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
        self.fs_khz = fs_khz;
        self.pitch_contour_icdf = match (fs_khz == 8, self.nb_subfr == MAX_NB_SUBFR) {
            (true, true) => &PITCH_CONTOUR_NB_I_CDF,
            (true, false) => &PITCH_CONTOUR_10_MS_NB_I_CDF,
            (false, true) => &PITCH_CONTOUR_I_CDF,
            (false, false) => &PITCH_CONTOUR_10_MS_I_CDF,
        };
        self.predict_lpc_order = if fs_khz == 16 { MAX_LPC_ORDER } else { 10 };
        self.subfr_length = SUB_FRAME_LENGTH_MS * fs_khz;
        self.frame_length = self.subfr_length * self.nb_subfr;
        self.ltp_mem_length = LTP_MEM_LENGTH_MS * fs_khz;
        self.la_pitch = LA_PITCH_MS * fs_khz;
        self.pitch_lpc_win_length = if self.nb_subfr == MAX_NB_SUBFR {
            FIND_PITCH_LPC_WIN_MS * fs_khz
        } else {
            FIND_PITCH_LPC_WIN_MS_2_SF * fs_khz
        };
        self.pitch_lag_low_bits_icdf = match fs_khz {
            16 => &UNIFORM8_I_CDF,
            12 => &UNIFORM6_I_CDF,
            _ => &UNIFORM4_I_CDF,
        };
    }

    /// `silk_setup_complexity`.
    fn setup_complexity(&mut self, complexity: usize) {
        let fs = self.fs_khz;
        let warping = fs as i32 * fix_const_f32(0.015, 16);
        let (
            pe_complexity,
            threshold,
            pe_order,
            shaping_order,
            la_shape,
            states,
            interp,
            survivors,
            warp,
        ) = match complexity {
            0 => (pitch::PE_MIN_COMPLEX, 0.8, 6, 12, 3 * fs, 1, false, 2, 0),
            1 => (1, 0.76, 8, 14, 5 * fs, 1, false, 3, 0),
            2 => (pitch::PE_MIN_COMPLEX, 0.8, 6, 12, 3 * fs, 2, false, 2, 0),
            3 => (1, 0.76, 8, 14, 5 * fs, 2, false, 4, 0),
            4 | 5 => (1, 0.74, 10, 16, 5 * fs, 2, true, 6, warping),
            6 | 7 => (1, 0.72, 12, 20, 5 * fs, 3, true, 8, warping),
            _ => (
                pitch::PE_MAX_COMPLEX,
                0.7,
                16,
                24,
                5 * fs,
                4,
                true,
                16,
                warping,
            ),
        };
        self.pitch_estimation_complexity = pe_complexity;
        self.pitch_estimation_threshold_q16 = fix_const(threshold, 16);
        self.pitch_estimation_lpc_order = pe_order.min(self.predict_lpc_order);
        self.shaping_lpc_order = shaping_order;
        self.la_shape = la_shape;
        self.n_states_delayed_decision = states;
        self.use_interpolated_nlsfs = interp;
        self.nlsf_msvq_survivors = survivors;
        self.warping_q16 = warp;
        self.shape_win_length = SUB_FRAME_LENGTH_MS * fs + 2 * self.la_shape;
    }

    fn nlsf_codebook(&self) -> &'static lpc::NlsfCodebook {
        if self.fs_khz == 16 {
            &lpc::NLSF_CB_WB
        } else {
            &lpc::NLSF_CB_NB_MB
        }
    }

    /// `silk_control_SNR`.
    pub(super) fn control_snr(&mut self, target_rate_bps: i32) {
        const NB: [u8; 107] = [
            0, 15, 39, 52, 61, 68, 74, 79, 84, 88, 92, 95, 99, 102, 105, 108, 111, 114, 117, 119,
            122, 124, 126, 129, 131, 133, 135, 137, 139, 142, 143, 145, 147, 149, 151, 153, 155,
            157, 158, 160, 162, 163, 165, 167, 168, 170, 171, 173, 174, 176, 177, 179, 180, 182,
            183, 185, 186, 187, 189, 190, 192, 193, 194, 196, 197, 199, 200, 201, 203, 204, 205,
            207, 208, 209, 211, 212, 213, 215, 216, 217, 219, 220, 221, 223, 224, 225, 227, 228,
            230, 231, 232, 234, 235, 236, 238, 239, 241, 242, 243, 245, 246, 248, 249, 250, 252,
            253, 255,
        ];
        const MB: [u8; 155] = [
            0, 0, 28, 43, 52, 59, 65, 70, 74, 78, 81, 85, 87, 90, 93, 95, 98, 100, 102, 105, 107,
            109, 111, 113, 115, 116, 118, 120, 122, 123, 125, 127, 128, 130, 131, 133, 134, 136,
            137, 138, 140, 141, 143, 144, 145, 147, 148, 149, 151, 152, 153, 154, 156, 157, 158,
            159, 160, 162, 163, 164, 165, 166, 167, 168, 169, 171, 172, 173, 174, 175, 176, 177,
            178, 179, 180, 181, 182, 183, 184, 185, 186, 187, 188, 188, 189, 190, 191, 192, 193,
            194, 195, 196, 197, 198, 199, 200, 201, 202, 203, 203, 204, 205, 206, 207, 208, 209,
            210, 211, 212, 213, 214, 214, 215, 216, 217, 218, 219, 220, 221, 222, 223, 224, 224,
            225, 226, 227, 228, 229, 230, 231, 232, 233, 234, 235, 236, 236, 237, 238, 239, 240,
            241, 242, 243, 244, 245, 246, 247, 248, 249, 250, 251, 252, 253, 254, 255,
        ];
        const WB: [u8; 191] = [
            0, 0, 0, 8, 29, 41, 49, 56, 62, 66, 70, 74, 77, 80, 83, 86, 88, 91, 93, 95, 97, 99,
            101, 103, 105, 107, 108, 110, 112, 113, 115, 116, 118, 119, 121, 122, 123, 125, 126,
            127, 129, 130, 131, 132, 134, 135, 136, 137, 138, 140, 141, 142, 143, 144, 145, 146,
            147, 148, 149, 150, 151, 152, 153, 154, 156, 157, 158, 159, 159, 160, 161, 162, 163,
            164, 165, 166, 167, 168, 169, 170, 171, 171, 172, 173, 174, 175, 176, 177, 177, 178,
            179, 180, 181, 181, 182, 183, 184, 185, 185, 186, 187, 188, 189, 189, 190, 191, 192,
            192, 193, 194, 195, 195, 196, 197, 198, 198, 199, 200, 200, 201, 202, 203, 203, 204,
            205, 206, 206, 207, 208, 209, 209, 210, 211, 211, 212, 213, 214, 214, 215, 216, 216,
            217, 218, 219, 219, 220, 221, 221, 222, 223, 224, 224, 225, 226, 226, 227, 228, 229,
            229, 230, 231, 232, 232, 233, 234, 234, 235, 236, 237, 237, 238, 239, 240, 240, 241,
            242, 243, 243, 244, 245, 246, 246, 247, 248, 249, 249, 250, 251, 252, 253, 255,
        ];
        self.target_rate_bps = target_rate_bps;
        let mut rate = target_rate_bps;
        if self.nb_subfr == 2 {
            rate -= 2000 + self.fs_khz as i32 / 16;
        }
        let table: &[u8] = match self.fs_khz {
            8 => &NB,
            12 => &MB,
            _ => &WB,
        };
        let id = ((rate + 200) / 400 - 10).min(table.len() as i32 - 1);
        self.snr_db_q7 = if id <= 0 {
            0
        } else {
            i32::from(table[id as usize]) * 21
        };
    }

    /// `silk_encode_do_VAD_FIX` on the frame about to be coded: returns the
    /// frame's VAD flag. `opus_vad_active` is the Opus-level VAD decision.
    pub(super) fn do_vad(&mut self, frame: &[i16], opus_vad_active: bool) -> bool {
        let activity_threshold = fix_const_f32(0.05, 8);
        let out = self.vad.analyze(frame, self.fs_khz);
        self.speech_activity_q8 = out.speech_activity_q8;
        self.input_tilt_q15 = out.input_tilt_q15;
        self.input_quality_bands_q15 = out.input_quality_bands_q15;
        if !opus_vad_active && self.speech_activity_q8 >= activity_threshold {
            self.speech_activity_q8 = activity_threshold - 1;
        }
        if self.speech_activity_q8 < activity_threshold {
            self.indices.signal_type = TYPE_NO_VOICE_ACTIVITY;
            self.no_speech_counter += 1;
            if self.no_speech_counter <= NB_SPEECH_FRAMES_BEFORE_DTX {
                self.in_dtx = false;
            } else if self.no_speech_counter > MAX_CONSECUTIVE_DTX + NB_SPEECH_FRAMES_BEFORE_DTX {
                self.no_speech_counter = NB_SPEECH_FRAMES_BEFORE_DTX;
                self.in_dtx = false;
            }
            false
        } else {
            self.no_speech_counter = 0;
            self.in_dtx = false;
            self.indices.signal_type = TYPE_UNVOICED;
            true
        }
    }

    /// `silk_find_pitch_lags_FIX`.
    fn find_pitch_lags(&mut self, ctrl: &mut EncoderControl, res: &mut [i16]) {
        let buf_len = self.la_pitch + self.frame_length + self.ltp_mem_length;
        let win = self.pitch_lpc_win_length;
        let order = self.pitch_estimation_lpc_order;
        let x = &self.x_buf;
        let mut wsig = vec![0_i16; win];
        let x0 = buf_len - win;
        sigproc::apply_sine_window(&mut wsig, &x[x0..], 1, self.la_pitch);
        let mid = win - (self.la_pitch << 1);
        wsig[self.la_pitch..self.la_pitch + mid]
            .copy_from_slice(&x[x0 + self.la_pitch..x0 + self.la_pitch + mid]);
        let tail = self.la_pitch + mid;
        sigproc::apply_sine_window(&mut wsig[tail..], &x[x0 + tail..], 2, self.la_pitch);

        let mut auto_corr = [0_i32; MAX_LPC_ORDER + 1];
        sigproc::autocorr(&mut auto_corr, &wsig, order + 1);
        auto_corr[0] = smlawb(auto_corr[0], auto_corr[0], fix_const_f32(1e-3, 16)) + 1;
        let mut rc_q15 = [0_i16; MAX_LPC_ORDER];
        let res_nrg = sigproc::schur(&mut rc_q15, &auto_corr, order);
        ctrl.pred_gain_q16 = macros::div32_var_q(auto_corr[0], res_nrg.max(1), 16);
        let mut a_q24 = [0_i32; MAX_LPC_ORDER];
        sigproc::k2a(&mut a_q24, &rc_q15, order);
        let mut a_q12 = [0_i16; MAX_LPC_ORDER];
        for i in 0..order {
            a_q12[i] = sat16(a_q24[i] >> 12) as i16;
        }
        sigproc::bwexpander(&mut a_q12[..order], fix_const_f32(0.99, 16));
        sigproc::lpc_analysis_filter(res, x, &a_q12[..order], buf_len, order);

        if self.indices.signal_type != TYPE_NO_VOICE_ACTIVITY && !self.first_frame_after_reset {
            let mut thrhld_q13 = fix_const(0.6, 13);
            thrhld_q13 = smlabb(thrhld_q13, fix_const(-0.004, 13), order as i32);
            thrhld_q13 = smlawb(thrhld_q13, fix_const(-0.1, 21), self.speech_activity_q8);
            thrhld_q13 = smlabb(
                thrhld_q13,
                fix_const(-0.15, 13),
                i32::from(self.prev_signal_type >> 1),
            );
            thrhld_q13 = smlawb(thrhld_q13, fix_const(-0.1, 14), self.input_tilt_q15);
            thrhld_q13 = sat16(thrhld_q13);
            if let Some(result) = pitch::pitch_analysis_core(
                res,
                &mut self.ltp_corr_q15,
                self.prev_lag,
                self.pitch_estimation_threshold_q16,
                thrhld_q13,
                self.fs_khz as i32,
                self.pitch_estimation_complexity,
                self.nb_subfr,
            ) {
                ctrl.pitch_l = result.pitch;
                self.indices.lag_index = result.lag_index;
                self.indices.contour_index = result.contour_index;
                self.indices.signal_type = TYPE_VOICED;
            } else {
                ctrl.pitch_l = [0; MAX_NB_SUBFR];
                self.indices.lag_index = 0;
                self.indices.contour_index = 0;
                self.indices.signal_type = TYPE_UNVOICED;
            }
        } else {
            ctrl.pitch_l = [0; MAX_NB_SUBFR];
            self.indices.lag_index = 0;
            self.indices.contour_index = 0;
            self.ltp_corr_q15 = 0;
        }
    }

    const fn nsq_config(&self) -> NsqConfig {
        NsqConfig {
            ltp_mem_length: self.ltp_mem_length,
            frame_length: self.frame_length,
            subfr_length: self.subfr_length,
            nb_subfr: self.nb_subfr,
            shaping_lpc_order: self.shaping_lpc_order,
            predict_lpc_order: self.predict_lpc_order,
            warping_q16: self.warping_q16,
            n_states: self.n_states_delayed_decision,
        }
    }

    fn quantize(&mut self, ctrl: &EncoderControl) {
        let cfg = self.nsq_config();
        let frame = self.ltp_mem_length;
        let x = self.x_buf[frame..frame + self.frame_length].to_vec();
        let inputs = NsqInputs {
            pred_coef_q12: &ctrl.pred_coef_q12,
            ltp_coef_q14: &ctrl.ltp_coef_q14,
            ar_q13: &ctrl.ar_q13,
            harm_shape_gain_q14: &ctrl.harm_shape_gain_q14,
            tilt_q14: &ctrl.tilt_q14,
            lf_shp_q14: &ctrl.lf_shp_q14,
            gains_q16: &ctrl.gains_q16,
            pitch_l: &ctrl.pitch_l,
            lambda_q10: ctrl.lambda_q10,
            ltp_scale_q14: ctrl.ltp_scale_q14,
        };
        let mut indices = self.indices;
        self.nsq
            .quantize_del_dec(&cfg, &mut indices, &x, &mut self.pulses, &inputs);
        self.indices = indices;
    }

    fn encode_payload(&mut self, enc: &mut RangeEncoder, cond_coding: CondCoding) {
        let indices = self.indices;
        self.encode_indices(enc, &indices, false, cond_coding);
        let frame_length = self.frame_length;
        entropy::encode_pulses(
            enc,
            indices.signal_type,
            indices.quant_offset_type,
            &mut self.pulses,
            frame_length,
        );
    }

    /// `silk_encode_frame_FIX` for the frame in `input` (`frame_length`
    /// samples: libopus's `inputBuf + 1`).
    pub(super) fn encode_frame(
        &mut self,
        input: &[i16],
        enc: &mut RangeEncoder,
        cond_coding: CondCoding,
        max_bits: i32,
        use_cbr: bool,
    ) {
        let bits_margin = if use_cbr { 5 } else { max_bits / 4 };
        let mut ctrl = EncoderControl::default();
        self.indices.seed = (self.frame_counter & 3) as i8;
        self.frame_counter += 1;

        let frame = self.ltp_mem_length;
        let la_shape_offset = LA_SHAPE_MS * self.fs_khz;
        self.x_buf[frame + la_shape_offset..frame + la_shape_offset + self.frame_length]
            .copy_from_slice(&input[..self.frame_length]);

        let mut res_pitch = vec![0_i16; self.la_pitch + self.frame_length + self.ltp_mem_length];
        self.find_pitch_lags(&mut ctrl, &mut res_pitch);
        let x_buf = self.x_buf.clone();
        self.noise_shape_analysis(&mut ctrl, &res_pitch[self.ltp_mem_length..], &x_buf, frame);
        if self.unshaped {
            ctrl.ar_q13.fill(0);
            ctrl.harm_shape_gain_q14.fill(0);
            ctrl.tilt_q14.fill(0);
            ctrl.lf_shp_q14.fill(0);
        }
        self.find_pred_coefs(
            &mut ctrl,
            &res_pitch,
            self.ltp_mem_length,
            &x_buf,
            frame,
            cond_coding,
        );
        self.process_gains(&mut ctrl, cond_coding);

        let max_iter = 6;
        let mut gain_mult_q8: i32 = 1 << 8;
        let mut found_lower = false;
        let mut found_upper = false;
        let mut gains_id = gain::gains_id(&self.indices.gains_indices, self.nb_subfr);
        let mut gains_id_lower = -1;
        let mut gains_id_upper = -1;
        let mut n_bits_lower = 0;
        let mut n_bits_upper = 0;
        let mut gain_mult_lower = 0;
        let mut gain_mult_upper = 0;
        let mut gain_lock = [false; MAX_NB_SUBFR];
        let mut best_gain_mult = [0_i32; MAX_NB_SUBFR];
        let mut best_sum = [0_i32; MAX_NB_SUBFR];
        let range_copy = enc.clone();
        let nsq_copy = self.nsq.clone();
        let seed_copy = self.indices.seed;
        let ec_prev_lag_index_copy = self.ec_prev_lag_index;
        let ec_prev_signal_type_copy = self.ec_prev_signal_type;
        let mut range_copy2: Option<RangeEncoder> = None;
        let mut nsq_copy2 = None;
        let mut last_gain_index_copy2 = 0;
        let mut n_bits;
        let mut iter = 0;
        loop {
            if gains_id == gains_id_lower {
                n_bits = n_bits_lower;
            } else if gains_id == gains_id_upper {
                n_bits = n_bits_upper;
            } else {
                if iter > 0 {
                    *enc = range_copy.clone();
                    self.nsq = nsq_copy.clone();
                    self.indices.seed = seed_copy;
                    self.ec_prev_lag_index = ec_prev_lag_index_copy;
                    self.ec_prev_signal_type = ec_prev_signal_type_copy;
                }
                self.quantize(&ctrl);
                if iter == max_iter && !found_lower {
                    range_copy2 = Some(enc.clone());
                }
                self.encode_payload(enc, cond_coding);
                n_bits = enc.tell() as i32;
                if iter == max_iter && !found_lower && n_bits > max_bits {
                    *enc = range_copy2
                        .clone()
                        .expect("copied before the last iteration");
                    self.shape.last_gain_index = ctrl.last_gain_index_prev;
                    for gain in &mut self.indices.gains_indices[..self.nb_subfr] {
                        *gain = 4;
                    }
                    if cond_coding != CondCoding::Conditionally {
                        self.indices.gains_indices[0] = ctrl.last_gain_index_prev;
                    }
                    self.ec_prev_lag_index = ec_prev_lag_index_copy;
                    self.ec_prev_signal_type = ec_prev_signal_type_copy;
                    self.pulses[..self.frame_length].fill(0);
                    self.encode_payload(enc, cond_coding);
                    n_bits = enc.tell() as i32;
                }
                if !use_cbr && iter == 0 && n_bits <= max_bits {
                    break;
                }
            }
            if iter == max_iter {
                if found_lower && (gains_id == gains_id_lower || n_bits > max_bits) {
                    *enc = range_copy2.take().expect("lower result saved");
                    self.nsq = nsq_copy2.take().expect("lower state saved");
                    self.shape.last_gain_index = last_gain_index_copy2;
                }
                break;
            }
            if n_bits > max_bits {
                if !found_lower && iter >= 2 {
                    ctrl.lambda_q10 += ctrl.lambda_q10 >> 1;
                    found_upper = false;
                    gains_id_upper = -1;
                } else {
                    found_upper = true;
                    n_bits_upper = n_bits;
                    gain_mult_upper = gain_mult_q8;
                    gains_id_upper = gains_id;
                }
            } else if n_bits < max_bits - bits_margin {
                found_lower = true;
                n_bits_lower = n_bits;
                gain_mult_lower = gain_mult_q8;
                if gains_id != gains_id_lower {
                    gains_id_lower = gains_id;
                    range_copy2 = Some(enc.clone());
                    nsq_copy2 = Some(self.nsq.clone());
                    last_gain_index_copy2 = self.shape.last_gain_index;
                }
            } else {
                break;
            }
            if !found_lower && n_bits > max_bits {
                for i in 0..self.nb_subfr {
                    let sum: i32 = self.pulses[i * self.subfr_length..(i + 1) * self.subfr_length]
                        .iter()
                        .map(|&p| i32::from(p).abs())
                        .sum();
                    if iter == 0 || (sum < best_sum[i] && !gain_lock[i]) {
                        best_sum[i] = sum;
                        best_gain_mult[i] = gain_mult_q8;
                    } else {
                        gain_lock[i] = true;
                    }
                }
            }
            if found_lower && found_upper {
                gain_mult_q8 = gain_mult_lower
                    + (gain_mult_upper - gain_mult_lower) * (max_bits - n_bits_lower)
                        / (n_bits_upper - n_bits_lower);
                if gain_mult_q8 > gain_mult_lower + ((gain_mult_upper - gain_mult_lower) >> 2) {
                    gain_mult_q8 = gain_mult_lower + ((gain_mult_upper - gain_mult_lower) >> 2);
                } else if gain_mult_q8
                    < gain_mult_upper - ((gain_mult_upper - gain_mult_lower) >> 2)
                {
                    gain_mult_q8 = gain_mult_upper - ((gain_mult_upper - gain_mult_lower) >> 2);
                }
            } else {
                gain_mult_q8 = if n_bits > max_bits {
                    1024.min(gain_mult_q8 * 3 / 2)
                } else {
                    64.max(gain_mult_q8 * 4 / 5)
                };
            }
            for i in 0..self.nb_subfr {
                let tmp = if gain_lock[i] {
                    best_gain_mult[i]
                } else {
                    gain_mult_q8
                };
                ctrl.gains_q16[i] =
                    lshift_sat32(smulwb(ctrl.gains_unq_q16[i], i32::from(tmp as i16)), 8);
            }
            self.shape.last_gain_index = ctrl.last_gain_index_prev;
            gain::gains_quant(
                &mut self.indices.gains_indices,
                &mut ctrl.gains_q16,
                &mut self.shape.last_gain_index,
                cond_coding == CondCoding::Conditionally,
                self.nb_subfr,
                self.silent,
            );
            gains_id = gain::gains_id(&self.indices.gains_indices, self.nb_subfr);
            iter += 1;
        }

        self.x_buf.copy_within(
            self.frame_length..self.frame_length + self.ltp_mem_length + la_shape_offset,
            0,
        );
        self.prev_lag = ctrl.pitch_l[self.nb_subfr - 1];
        self.prev_signal_type = self.indices.signal_type;
        self.first_frame_after_reset = false;
    }

    /// `silk_encode_frame_FIX` with `prefillFlag` set: advance the frame
    /// counter and pass the frame through the input buffer, without analysis
    /// or coding.
    fn prefill_frame(&mut self, input: &[i16]) {
        self.indices.seed = (self.frame_counter & 3) as i8;
        self.frame_counter += 1;
        let frame = self.ltp_mem_length;
        let la_shape_offset = LA_SHAPE_MS * self.fs_khz;
        self.x_buf[frame + la_shape_offset..frame + la_shape_offset + self.frame_length]
            .copy_from_slice(&input[..self.frame_length]);
        self.x_buf.copy_within(
            self.frame_length..self.frame_length + self.ltp_mem_length + la_shape_offset,
            0,
        );
    }

    /// `silk_control_encoder` after a prefill: `silk_setup_fs` for a changed
    /// packet size (which keeps the coding state) and
    /// `silk_setup_complexity`.
    fn reconfigure(&mut self, packet_size_ms: usize, complexity: usize) {
        let packet_size = if self.nb_subfr == MAX_NB_SUBFR {
            self.n_frames_per_packet * 20
        } else {
            self.nb_subfr * SUB_FRAME_LENGTH_MS
        };
        if packet_size_ms != packet_size {
            if packet_size_ms <= 10 {
                self.n_frames_per_packet = 1;
                self.nb_subfr = if packet_size_ms == 10 { 2 } else { 1 };
                self.pitch_lpc_win_length = FIND_PITCH_LPC_WIN_MS_2_SF * self.fs_khz;
                self.pitch_contour_icdf = if self.fs_khz == 8 {
                    &PITCH_CONTOUR_10_MS_NB_I_CDF
                } else {
                    &PITCH_CONTOUR_10_MS_I_CDF
                };
            } else {
                self.n_frames_per_packet = packet_size_ms / 20;
                self.nb_subfr = MAX_NB_SUBFR;
                self.pitch_lpc_win_length = FIND_PITCH_LPC_WIN_MS * self.fs_khz;
                self.pitch_contour_icdf = if self.fs_khz == 8 {
                    &PITCH_CONTOUR_NB_I_CDF
                } else {
                    &PITCH_CONTOUR_I_CDF
                };
            }
            self.frame_length = self.subfr_length * self.nb_subfr;
            self.target_rate_bps = 0;
        }
        self.setup_complexity(complexity);
    }

    /// Side channel reset before its first coded frame after mid-only frames
    /// (`silk_Encode`).
    fn reset_side(&mut self) {
        self.shape = ShapeState::default();
        self.nsq = NsqState::default();
        self.prev_nlsfq_q15 = [0; MAX_LPC_ORDER];
        self.prev_lag = 100;
        self.nsq.lag_prev = 100;
        self.shape.last_gain_index = 10;
        self.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
        self.nsq.prev_gain_q16 = 65536;
        self.first_frame_after_reset = true;
    }
}

impl CoreEncoder {
    /// Native departure: bring an encoder whose packets the decoder has not
    /// been receiving (another internal rate) back in step with the decoder
    /// when the stream switches to it. The decoder resets its SILK state on
    /// an internal-rate change (`silk_decoder_set_fs`: first frame after
    /// reset, lag 100, gain index 10, no voice activity, cleared LPC and
    /// output history); every channel resets the same way here, and the
    /// stereo and mid-only state follow `active`, the encoder whose packets
    /// the decoder last decoded.
    pub(super) fn reset_for_rate_switch(&mut self, active: &Self) {
        for channel in &mut self.channels {
            channel.reset_side();
        }
        self.stereo = active.stereo.clone();
        self.n_channels_internal = active.n_channels_internal;
        self.n_prev_channels_internal = active.n_prev_channels_internal;
        self.prev_decode_only_middle = active.prev_decode_only_middle;
    }
}

/// `silk_Encode` for one SILK packet of 10, 20, 40 or 60 ms (one, or two or
/// three 20 ms frames with conditional coding) at the API rate: the input
/// resampler (API to internal rate, with its delay), mid/side conversion,
/// VAD, bit reservoir and the per-channel frame coding. No LBRR, DTX or
/// prefill.
#[derive(Clone, Debug)]
pub(in crate::encoder) struct CoreEncoder {
    channels: Vec<ChannelEncoder>,
    resamplers: [resampler::Resampler; 2],
    input_buf: [Vec<i16>; 2],
    stereo: stereo::StereoState,
    n_bits_exceeded: i32,
    payload_ms: usize,
    /// API (input) and internal rates.
    api_khz: usize,
    fs_khz: usize,
    complexity: usize,
    n_channels_internal: usize,
    n_prev_channels_internal: usize,
    prev_decode_only_middle: bool,
    /// Whether the previous frame's input was digital silence.
    prev_input_zero: bool,
    /// Whether digital silence takes the native silent-frame coding (see
    /// `ChannelEncoder::silent`); off codes it as libopus does.
    silence_coding: SilenceCoding,
    /// Consecutive digitally silent frames.
    silent_run: u32,
    /// `allowBandwidthSwitch` and `timeSinceSwitchAllowed_ms`.
    allow_bandwidth_switch: bool,
    time_since_switch_allowed_ms: i32,
}

/// The `silk_EncControlStruct` outputs of the last packet.
#[derive(Clone, Copy, Debug)]
pub(in crate::encoder) struct CoreStatus {
    /// `signalType` of the last coded frame of the first channel.
    pub signal_type: i32,
    /// `offset`: its quantization offset (Q10).
    pub offset: i32,
    /// `stereoWidth_Q14` (zero while `toMono`).
    pub stereo_width_q14: i32,
    /// `allowBandwidthSwitch`.
    pub allow_bandwidth_switch: bool,
    /// `internalSampleRate` in kHz.
    pub internal_khz: usize,
}

/// Coding of digitally silent frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::encoder) enum SilenceCoding {
    /// The native departure: drop the gain at once, stereo as mid-only.
    Native,
    /// Drop the gain at once, but code stereo as mid-only only from the
    /// second silent frame: a single silent frame keeps libopus's stereo
    /// decision, so the stereo state stays where libopus's decoder expects
    /// it when the input turns near-silent.
    GainOnly,
    /// As libopus codes any other frame.
    Libopus,
}

/// Per-packet controls (the `silk_EncControlStruct` fields used here).
#[derive(Clone, Copy, Debug)]
pub(in crate::encoder) struct PacketControl {
    pub channels_api: usize,
    pub channels_internal: usize,
    pub bit_rate: i32,
    pub max_bits: i32,
    pub use_cbr: bool,
    pub to_mono: bool,
    pub opus_vad_active: bool,
    /// Native deviation: code both stereo channels at full width.
    pub force_stereo: bool,
    /// Native departure: quantize without perceptual noise shaping (see
    /// `ChannelEncoder::unshaped`).
    pub unshaped: bool,
    /// Native departure: double the NLSF quantizer's rate weight (see
    /// `ChannelEncoder::cheap_nlsf`).
    pub cheap_nlsf: bool,
}

impl CoreEncoder {
    /// Input at the API rate `api_khz` (8, 12, 16, 24 or 48), coded at the
    /// internal rate `fs_khz` (8, 12 or 16, at most the API rate).
    #[must_use]
    pub(in crate::encoder) fn new(
        api_khz: usize,
        fs_khz: usize,
        payload_ms: usize,
        complexity: usize,
    ) -> Self {
        let channel = ChannelEncoder::new(fs_khz, payload_ms, complexity);
        let length = channel.frame_length + 2;
        let resampler = resampler::Resampler::new(api_khz * 1000, fs_khz * 1000);
        Self {
            channels: vec![channel.clone(), channel],
            resamplers: [resampler.clone(), resampler],
            input_buf: [vec![0; length], vec![0; length]],
            stereo: stereo::StereoState::default(),
            n_bits_exceeded: 0,
            prev_input_zero: true,
            silence_coding: SilenceCoding::Native,
            silent_run: 0,
            allow_bandwidth_switch: false,
            time_since_switch_allowed_ms: 0,
            payload_ms,
            api_khz,
            fs_khz,
            complexity,
            n_channels_internal: 1,
            n_prev_channels_internal: 0,
            prev_decode_only_middle: false,
        }
    }

    /// Code digitally silent frames as `coding` says.
    pub(in crate::encoder) const fn set_silence_coding(&mut self, coding: SilenceCoding) {
        self.silence_coding = coding;
    }

    /// The packet duration in ms.
    pub(in crate::encoder) const fn payload_ms(&self) -> usize {
        self.payload_ms
    }

    /// The control outputs of the last packet; `to_mono` is that packet's
    /// `toMono` control.
    pub(in crate::encoder) fn status(&self, to_mono: bool) -> CoreStatus {
        let indices = &self.channels[0].indices;
        CoreStatus {
            signal_type: i32::from(indices.signal_type),
            offset: i32::from(
                tables::QUANTIZATION_OFFSETS_Q10
                    [(indices.signal_type >> 1) as usize * 2 + indices.quant_offset_type as usize],
            ),
            stereo_width_q14: if to_mono {
                0
            } else {
                i32::from(self.stereo.smth_width_q14())
            },
            allow_bandwidth_switch: self.allow_bandwidth_switch,
            internal_khz: self.fs_khz,
        }
    }

    /// `silk_resampler` into the channel's input buffer.
    fn resample(&mut self, channel: usize, input: &[i16]) {
        let frame_length = self.channels[0].frame_length;
        self.resamplers[channel].process(&mut self.input_buf[channel][2..2 + frame_length], input);
    }

    /// Buffer one frame of interleaved input (`silk_Encode`'s input loop).
    fn buffer_frame(&mut self, pcm: &[i16], control: PacketControl, first: bool) {
        let frame_length = self.channels[0].frame_length;
        let channels_internal = control.channels_internal;
        if control.channels_api == 2 && channels_internal == 2 {
            let left: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|s| s[0]).collect();
            let right: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|s| s[1]).collect();
            if self.n_prev_channels_internal == 1 && first {
                self.resamplers[1] = self.resamplers[0].clone();
            }
            self.resample(0, &left);
            self.resample(1, &right);
        } else if control.channels_api == 2 {
            let mixed: Vec<i16> = pcm
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| macros::rshift_round(i32::from(s[0]) + i32::from(s[1]), 1) as i16)
                .collect();
            self.resample(0, &mixed);
            if self.n_prev_channels_internal == 2 && first {
                self.resample(1, &mixed);
                for n in 0..frame_length {
                    self.input_buf[0][n + 2] = ((i32::from(self.input_buf[0][n + 2])
                        + i32::from(self.input_buf[1][n + 2]))
                        >> 1) as i16;
                }
            }
        } else {
            self.resample(0, pcm);
        }
    }

    /// `silk_Encode` with `prefillFlag` 1, as `opus_encode_native` calls it
    /// on entering SILK or hybrid coding from CELT (after
    /// `silk_InitEncoder`): reset the coded channels, then pass 10 ms of
    /// input (`pcm`, interleaved at the API rate) through the resamplers,
    /// stereo conversion, VAD and input buffers at complexity 0, coding
    /// nothing. The next [`Self::encode`] codes at the configured packet
    /// size and complexity again.
    pub(in crate::encoder) fn prefill(&mut self, pcm: &[i16], control: PacketControl) {
        let channels_internal = control.channels_internal;
        if channels_internal > self.n_channels_internal {
            self.stereo.reset_for_stereo();
        }
        for n in 0..channels_internal {
            self.channels[n] = ChannelEncoder::new(self.fs_khz, 10, 0);
            self.resamplers[n] = resampler::Resampler::new(self.api_khz * 1000, self.fs_khz * 1000);
            self.input_buf[n].fill(0);
        }
        self.n_channels_internal = channels_internal;
        let frame_length = self.channels[0].frame_length;

        let input_zero = pcm.iter().all(|&sample| sample == 0);
        let silent =
            input_zero && self.prev_input_zero && self.silence_coding != SilenceCoding::Libopus;
        self.silent_run = if silent { self.silent_run + 1 } else { 0 };
        let stereo_silent = silent
            && (self.silence_coding == SilenceCoding::Native
                || (self.silence_coding == SilenceCoding::GainOnly && self.silent_run > 1));
        self.prev_input_zero = input_zero;
        self.buffer_frame(pcm, control, true);

        let n_bits = control.bit_rate * 10 / 1000;
        let mut target_rate_bps = smulbb(n_bits, 100);
        target_rate_bps -= self.n_bits_exceeded * 1000 / BITRESERVOIR_DECAY_TIME_MS;
        target_rate_bps = macros::limit(target_rate_bps, control.bit_rate, 5000);

        let mut rates = [target_rate_bps, 0];
        let mut mid_only = false;
        if channels_internal == 2 {
            let [first, second] = &mut self.input_buf;
            let prev_speech = self.channels[0].speech_activity_q8;
            let ms = self.stereo.lr_to_ms(
                first,
                second,
                target_rate_bps,
                prev_speech,
                control.to_mono,
                stereo_silent,
                control.force_stereo,
                self.fs_khz,
                frame_length,
            );
            rates = ms.rates_bps;
            mid_only = ms.mid_only;
            if !mid_only {
                if self.prev_decode_only_middle {
                    self.channels[1].reset_side();
                }
                let frame = self.input_buf[1][1..=frame_length].to_vec();
                self.channels[1].do_vad(&frame, control.opus_vad_active);
            }
        } else {
            let buf = &mut self.input_buf[0];
            self.stereo.buffer_mono(buf, frame_length);
        }
        let frame = self.input_buf[0][1..=frame_length].to_vec();
        self.channels[0].do_vad(&frame, control.opus_vad_active);

        for n in 0..channels_internal {
            let channel_rate = if channels_internal == 1 {
                target_rate_bps
            } else {
                rates[n]
            };
            if channel_rate > 0 {
                let channel = &mut self.channels[n];
                channel.use_cbr = control.use_cbr;
                channel.silent = silent;
                channel.control_snr(channel_rate);
                let frame = self.input_buf[n][1..=frame_length].to_vec();
                channel.prefill_frame(&frame);
            }
        }
        self.prev_decode_only_middle = mid_only;
        self.n_prev_channels_internal = channels_internal;
        for channel in &mut self.channels[..channels_internal] {
            channel.reconfigure(self.payload_ms, self.complexity);
        }
    }

    /// Encode one packet (`payload_ms` of input per API channel,
    /// interleaved) into `enc`, which must be empty on entry.
    pub(in crate::encoder) fn encode(
        &mut self,
        pcm: &[i16],
        enc: &mut RangeEncoder,
        control: PacketControl,
    ) {
        let frame_length = self.channels[0].frame_length;
        let api_frame_length = frame_length * self.api_khz / self.fs_khz;
        let n_frames = self.channels[0].n_frames_per_packet;
        let channels_internal = control.channels_internal;
        if channels_internal > self.n_channels_internal {
            self.channels[1] = ChannelEncoder::new(self.fs_khz, self.payload_ms, self.complexity);
            self.stereo.reset_for_stereo();
            if control.channels_api == 2 {
                self.resamplers[1] = self.resamplers[0].clone();
            }
        }
        self.n_channels_internal = channels_internal;
        let blocks = (self.payload_ms / 10).max(2) >> 1;

        let mut vad = [[false; 3]; 2];
        for frame_index in 0..n_frames {
            let input = &pcm[frame_index * api_frame_length * control.channels_api
                ..(frame_index + 1) * api_frame_length * control.channels_api];
            // Native deviation (see `ChannelEncoder::silent`). The coded
            // frame lags the input by the shaping lookahead (plus resampler
            // and stereo delays, together less than a frame), so it is silent
            // only when this frame's input and the previous frame's are.
            let input_zero = input.iter().all(|&sample| sample == 0);
            let silent =
                input_zero && self.prev_input_zero && self.silence_coding != SilenceCoding::Libopus;
            self.silent_run = if silent { self.silent_run + 1 } else { 0 };
            let stereo_silent = silent
                && (self.silence_coding == SilenceCoding::Native
                    || (self.silence_coding == SilenceCoding::GainOnly && self.silent_run > 1));
            self.prev_input_zero = input_zero;
            self.buffer_frame(input, control, frame_index == 0);
            if frame_index == 0 {
                // VAD and LBRR flags: one reserved symbol, patched after coding.
                let flag_bits = ((n_frames + 1) * channels_internal) as u32;
                let reserve = [(256 - (256 >> flag_bits)) as u8, 0];
                entropy::enc_icdf(enc, 0, &reserve);
            }

            let n_bits = control.bit_rate * self.payload_ms as i32 / 1000 / n_frames as i32;
            let mut target_rate_bps = if self.payload_ms == 10 {
                smulbb(n_bits, 100)
            } else {
                smulbb(n_bits, 50)
            };
            target_rate_bps -= self.n_bits_exceeded * 1000 / BITRESERVOIR_DECAY_TIME_MS;
            if frame_index > 0 {
                let bits_balance = enc.tell() as i32 - n_bits * frame_index as i32;
                target_rate_bps -= bits_balance * 1000 / BITRESERVOIR_DECAY_TIME_MS;
            }
            target_rate_bps = macros::limit(target_rate_bps, control.bit_rate, 5000);

            let mut rates = [target_rate_bps, 0];
            let mut mid_only = false;
            if channels_internal == 2 {
                let [first, second] = &mut self.input_buf;
                let prev_speech = self.channels[0].speech_activity_q8;
                let ms = self.stereo.lr_to_ms(
                    first,
                    second,
                    target_rate_bps,
                    prev_speech,
                    control.to_mono,
                    stereo_silent,
                    control.force_stereo,
                    self.fs_khz,
                    frame_length,
                );
                rates = ms.rates_bps;
                mid_only = ms.mid_only;
                if !mid_only {
                    if self.prev_decode_only_middle {
                        self.channels[1].reset_side();
                    }
                    let frame = self.input_buf[1][1..=frame_length].to_vec();
                    vad[1][frame_index] = self.channels[1].do_vad(&frame, control.opus_vad_active);
                }
                stereo::encode_pred(enc, ms.ix);
                if !vad[1][frame_index] {
                    stereo::encode_mid_only(enc, mid_only);
                }
            } else {
                let buf = &mut self.input_buf[0];
                self.stereo.buffer_mono(buf, frame_length);
            }
            let frame = self.input_buf[0][1..=frame_length].to_vec();
            vad[0][frame_index] = self.channels[0].do_vad(&frame, control.opus_vad_active);

            for n in 0..channels_internal {
                let mut max_bits = control.max_bits;
                if blocks == 2 && frame_index == 0 {
                    max_bits = max_bits * 3 / 5;
                } else if blocks == 3 {
                    if frame_index == 0 {
                        max_bits = max_bits * 2 / 5;
                    } else if frame_index == 1 {
                        max_bits = max_bits * 3 / 4;
                    }
                }
                let mut use_cbr = control.use_cbr && frame_index == blocks - 1;
                let channel_rate = if channels_internal == 1 {
                    target_rate_bps
                } else {
                    if n == 0 && rates[1] > 0 {
                        use_cbr = false;
                        max_bits -= control.max_bits / (blocks as i32 * 2);
                    }
                    rates[n]
                };
                if channel_rate > 0 {
                    let cond_coding = if frame_index == 0 {
                        CondCoding::Independently
                    } else if n > 0 && self.prev_decode_only_middle {
                        CondCoding::IndependentlyNoLtpScaling
                    } else {
                        CondCoding::Conditionally
                    };
                    let channel = &mut self.channels[n];
                    // `silk_control_encoder` keeps the packet-level CBR flag.
                    channel.use_cbr = control.use_cbr;
                    channel.silent = silent;
                    channel.unshaped = control.unshaped;
                    channel.cheap_nlsf = control.cheap_nlsf;
                    channel.control_snr(channel_rate);
                    let frame = self.input_buf[n][1..=frame_length].to_vec();
                    channel.encode_frame(&frame, enc, cond_coding, max_bits, use_cbr);
                }
            }
            self.prev_decode_only_middle = mid_only;
        }

        let mut flags = 0_u32;
        for channel_vad in &vad[..channels_internal] {
            for &flag in &channel_vad[..n_frames] {
                flags = (flags << 1) | u32::from(flag);
            }
            flags <<= 1;
        }
        enc.patch_initial_bits(flags, ((n_frames + 1) * channels_internal) as u32);
        let bytes = ((enc.tell() + 7) >> 3) as i32;
        self.n_bits_exceeded += bytes * 8;
        self.n_bits_exceeded -= control.bit_rate * self.payload_ms as i32 / 1000;
        self.n_bits_exceeded = macros::limit(self.n_bits_exceeded, 0, 10000);
        // Update the flag indicating whether bandwidth switching is allowed.
        let speech_act_thr_for_switch_q8 = smlawb(
            fix_const_f32(0.05, 8),
            fix_const_f32(0.95 / 5000.0, 16 + 8),
            self.time_since_switch_allowed_ms,
        );
        if self.channels[0].speech_activity_q8 < speech_act_thr_for_switch_q8 {
            self.allow_bandwidth_switch = true;
            self.time_since_switch_allowed_ms = 0;
        } else {
            self.allow_bandwidth_switch = false;
            self.time_since_switch_allowed_ms += self.payload_ms as i32;
        }
        self.n_prev_channels_internal = channels_internal;
    }
}

#[cfg(test)]
mod prefill_tests {
    use super::{CoreEncoder, PacketControl};
    use crate::range::RangeEncoder;

    /// `prefill_oracle.c`'s input: a 300/430 Hz stereo tone pair with LCG
    /// noise.
    // C's separate multiply and add, not a fused one.
    #[allow(clippy::cast_possible_truncation, clippy::suboptimal_flops)]
    fn sample(n: u32, channel: u32) -> i16 {
        let v = (n * 2 + channel)
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let t = f64::from(n) / 48000.0;
        let f = if channel == 1 { 430.0 } else { 300.0 };
        (9000.0 * (std::f64::consts::TAU * f * t).sin() + f64::from((v >> 16) & 1023) - 512.0)
            as i16
    }

    /// `silk_Encode` with a 10 ms prefill and then six packets, against the
    /// pinned C archive (`prefill_oracle.c`, `reference/prefill.bin`).
    #[test]
    fn prefill_then_packets_match_pinned_c() {
        let bytes = include_bytes!("reference/prefill.bin");
        let mut cursor = 0;
        for (channels, ms, bit_rate, max_bits) in [
            (2_usize, 10_usize, 42_800, 479),
            (2, 20, 43_000, 963),
            (1, 10, 37_700, 441),
        ] {
            let mut core = CoreEncoder::new(48, 16, ms, 10);
            let control = PacketControl {
                channels_api: channels,
                channels_internal: channels,
                bit_rate,
                max_bits,
                use_cbr: false,
                to_mono: false,
                opus_vad_active: true,
                force_stereo: false,
                unshaped: false,
                cheap_nlsf: false,
            };
            let mut position = 0_u32;
            for packet in -1..6 {
                let n = if packet < 0 { 480 } else { 48 * ms };
                let mut input = Vec::with_capacity(n * channels);
                for _ in 0..n {
                    for channel in 0..channels {
                        input.push(sample(position, channel as u32));
                    }
                    position += 1;
                }
                if packet < 0 {
                    core.prefill(&input, control);
                    continue;
                }
                let mut enc = RangeEncoder::new(1275).unwrap();
                core.encode(&input, &mut enc, control);
                let length = (enc.tell() as usize).div_ceil(8);
                let payload = enc.finish().unwrap();
                let expected_length =
                    usize::from(u16::from_le_bytes([bytes[cursor], bytes[cursor + 1]]));
                let expected = &bytes[cursor + 2..cursor + 2 + expected_length];
                cursor += 2 + expected_length;
                assert_eq!(
                    &payload[..length],
                    expected,
                    "channels {channels}, {ms} ms, packet {packet}"
                );
            }
        }
        assert_eq!(cursor, bytes.len());
    }
}
