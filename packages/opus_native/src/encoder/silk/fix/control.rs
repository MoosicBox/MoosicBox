//! `silk_control_encoder` (`control_codec.c`), `silk_control_audio_bandwidth`
//! (`control_audio_bandwidth.c`), `silk_LP_variable_cutoff`
//! (`LP_variable_cutoff.c`) and `silk_biquad_alt_stride1` (`biquad_alt.c`):
//! the internal-rate and packet-size control of the SILK encoder, with the
//! variable low-pass that smooths internal-rate (bandwidth) transitions.

use super::macros::{lshift, rshift_round, sat16, smlawb, smulwb};
use super::resampler::Resampler;
use super::{ChannelEncoder, LA_SHAPE_MS, MAX_NB_SUBFR};

/// `TRANSITION_FRAMES`: 5120 ms of 20 ms frames.
pub(super) const TRANSITION_FRAMES: i32 = 5120 / 20;
const TRANSITION_INT_NUM: usize = 5;

/// `silk_Transition_LP_B_Q28`.
const TRANSITION_LP_B_Q28: [[i32; 3]; TRANSITION_INT_NUM] = [
    [250_767_114, 501_534_038, 250_767_114],
    [209_867_381, 419_732_057, 209_867_381],
    [170_987_846, 341_967_853, 170_987_846],
    [131_531_482, 263_046_905, 131_531_482],
    [89_306_658, 178_584_282, 89_306_658],
];

/// `silk_Transition_LP_A_Q28`.
const TRANSITION_LP_A_Q28: [[i32; 2]; TRANSITION_INT_NUM] = [
    [506_393_414, 239_854_379],
    [411_067_935, 169_683_996],
    [306_733_530, 116_694_253],
    [185_807_084, 77_959_395],
    [35_497_197, 57_401_098],
];

/// `silk_LP_state`.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::encoder) struct LpState {
    pub in_state: [i32; 2],
    pub transition_frame_no: i32,
    /// `mode`: below zero switching down, above zero up, zero idle.
    pub mode: i32,
    /// `saved_fs_kHz`: the internal rate before a bandwidth-switching reset.
    pub saved_fs_khz: usize,
}

/// The `silk_EncControlStruct` fields `silk_control_encoder` reads or
/// writes.
#[derive(Clone, Copy, Debug)]
pub(in crate::encoder) struct RateControl {
    /// `API_sampleRate` in kHz.
    pub api_khz: usize,
    /// `maxInternalSampleRate`, `minInternalSampleRate` and
    /// `desiredInternalSampleRate` in kHz.
    pub max_internal_khz: usize,
    pub min_internal_khz: usize,
    pub desired_internal_khz: usize,
    /// `payloadSize_ms`.
    pub payload_ms: usize,
    /// `complexity`.
    pub complexity: usize,
    /// `opusCanSwitch`.
    pub opus_can_switch: bool,
    /// `switchReady` (output).
    pub switch_ready: bool,
}

/// `silk_biquad_alt_stride1`, in place.
fn biquad_alt_stride1(frame: &mut [i16], b_q28: [i32; 3], a_q28: [i32; 2], s: &mut [i32; 2]) {
    let a0_l_q28 = (-a_q28[0]) & 0x0000_3FFF;
    let a0_u_q28 = (-a_q28[0]) >> 14;
    let a1_l_q28 = (-a_q28[1]) & 0x0000_3FFF;
    let a1_u_q28 = (-a_q28[1]) >> 14;
    for sample in frame {
        let inval = i32::from(*sample);
        let out32_q14 = lshift(smlawb(s[0], b_q28[0], inval), 2);
        s[0] = s[1].wrapping_add(rshift_round(smulwb(out32_q14, a0_l_q28), 14));
        s[0] = smlawb(s[0], out32_q14, a0_u_q28);
        s[0] = smlawb(s[0], b_q28[1], inval);
        s[1] = rshift_round(smulwb(out32_q14, a1_l_q28), 14);
        s[1] = smlawb(s[1], out32_q14, a1_u_q28);
        s[1] = smlawb(s[1], b_q28[2], inval);
        *sample = sat16(out32_q14.wrapping_add((1 << 14) - 1) >> 14) as i16;
    }
}

/// `silk_LP_interpolate_filter_taps`.
fn interpolate_filter_taps(ind: usize, fac_q16: i32) -> ([i32; 3], [i32; 2]) {
    if ind >= TRANSITION_INT_NUM - 1 {
        return (
            TRANSITION_LP_B_Q28[TRANSITION_INT_NUM - 1],
            TRANSITION_LP_A_Q28[TRANSITION_INT_NUM - 1],
        );
    }
    if fac_q16 <= 0 {
        return (TRANSITION_LP_B_Q28[ind], TRANSITION_LP_A_Q28[ind]);
    }
    let (b0, b1) = (&TRANSITION_LP_B_Q28[ind], &TRANSITION_LP_B_Q28[ind + 1]);
    let (a0, a1) = (&TRANSITION_LP_A_Q28[ind], &TRANSITION_LP_A_Q28[ind + 1]);
    let mut b = [0; 3];
    let mut a = [0; 2];
    if fac_q16 < 32768 {
        for k in 0..3 {
            b[k] = smlawb(b0[k], b1[k] - b0[k], fac_q16);
        }
        for k in 0..2 {
            a[k] = smlawb(a0[k], a1[k] - a0[k], fac_q16);
        }
    } else {
        for k in 0..3 {
            b[k] = smlawb(b1[k], b1[k] - b0[k], fac_q16 - (1 << 16));
        }
        for k in 0..2 {
            a[k] = smlawb(a1[k], a1[k] - a0[k], fac_q16 - (1 << 16));
        }
    }
    (b, a)
}

/// `silk_LP_variable_cutoff`: low-pass `frame` in place while a transition
/// runs.
pub(super) fn lp_variable_cutoff(lp: &mut LpState, frame: &mut [i16]) {
    if lp.mode == 0 {
        return;
    }
    // TRANSITION_INT_STEPS == 64.
    let mut fac_q16 = (TRANSITION_FRAMES - lp.transition_frame_no) << (16 - 6);
    let ind = fac_q16 >> 16;
    fac_q16 -= ind << 16;
    let (b_q28, a_q28) = interpolate_filter_taps(ind as usize, fac_q16);
    lp.transition_frame_no = (lp.transition_frame_no + lp.mode).clamp(0, TRANSITION_FRAMES);
    biquad_alt_stride1(frame, b_q28, a_q28, &mut lp.in_state);
}

impl ChannelEncoder {
    /// `silk_control_audio_bandwidth`: the internal rate in kHz.
    /// `allow_bandwidth_switch` is `psEncC->allow_bandwidth_switch`.
    fn control_audio_bandwidth(
        &mut self,
        control: &mut RateControl,
        max_bits: &mut i32,
        allow_bandwidth_switch: bool,
    ) -> usize {
        let mut orig_khz = self.fs_khz;
        if orig_khz == 0 {
            orig_khz = self.lp.saved_fs_khz;
        }
        let mut fs_khz = orig_khz;
        if fs_khz == 0 {
            // Encoder has just been initialized.
            return control.desired_internal_khz.min(control.api_khz);
        }
        if fs_khz > control.api_khz
            || fs_khz > control.max_internal_khz
            || fs_khz < control.min_internal_khz
        {
            return control
                .api_khz
                .min(control.max_internal_khz)
                .max(control.min_internal_khz);
        }
        if self.lp.transition_frame_no >= TRANSITION_FRAMES {
            self.lp.mode = 0;
        }
        if allow_bandwidth_switch || control.opus_can_switch {
            let payload_ms = control.payload_ms as i32;
            if orig_khz > control.desired_internal_khz {
                // Switch down.
                if self.lp.mode == 0 {
                    self.lp.transition_frame_no = TRANSITION_FRAMES;
                    self.lp.in_state = [0; 2];
                }
                if control.opus_can_switch {
                    self.lp.mode = 0;
                    fs_khz = if orig_khz == 16 { 12 } else { 8 };
                } else if self.lp.transition_frame_no <= 0 {
                    control.switch_ready = true;
                    *max_bits -= *max_bits * 5 / (payload_ms + 5);
                } else {
                    self.lp.mode = -2;
                }
            } else if orig_khz < control.desired_internal_khz {
                // Switch up.
                if control.opus_can_switch {
                    fs_khz = if orig_khz == 8 { 12 } else { 16 };
                    self.lp.transition_frame_no = 0;
                    self.lp.in_state = [0; 2];
                    self.lp.mode = 1;
                } else if self.lp.mode == 0 {
                    control.switch_ready = true;
                    *max_bits -= *max_bits * 5 / (payload_ms + 5);
                } else {
                    self.lp.mode = 1;
                }
            } else if self.lp.mode < 0 {
                self.lp.mode = 1;
            }
        }
        fs_khz
    }

    /// `silk_setup_resamplers`: on an internal-rate change, bring the
    /// buffered input (`x_buf`) to the new rate through the API rate and
    /// restart `resampler` (API to internal rate) from it.
    fn setup_resamplers(&mut self, resampler: &mut Resampler, api_khz: usize, fs_khz: usize) {
        if self.fs_khz == fs_khz && self.api_khz == api_khz {
            return;
        }
        if self.fs_khz == 0 {
            *resampler = Resampler::new(api_khz * 1000, fs_khz * 1000);
        } else {
            let buf_length_ms = ((self.nb_subfr * 5) << 1) + LA_SHAPE_MS;
            let old_buf_samples = buf_length_ms * self.fs_khz;
            let mut temp = Resampler::new_for_decoder(self.fs_khz * 1000, api_khz * 1000);
            let api_buf_samples = buf_length_ms * api_khz;
            let mut x_buf_api = vec![0_i16; api_buf_samples];
            temp.process(&mut x_buf_api, &self.x_buf[..old_buf_samples]);
            *resampler = Resampler::new(api_khz * 1000, fs_khz * 1000);
            let new_buf_samples = buf_length_ms * fs_khz;
            resampler.process(&mut self.x_buf[..new_buf_samples], &x_buf_api);
        }
        self.api_khz = api_khz;
    }

    /// `silk_setup_fs` (`fs_khz` 8, 12 or 16; packets of 10, 20, 40 or
    /// 60 ms).
    pub(super) fn setup_fs(&mut self, fs_khz: usize, packet_size_ms: usize) {
        use super::tables::{
            PITCH_CONTOUR_10_MS_I_CDF, PITCH_CONTOUR_10_MS_NB_I_CDF, PITCH_CONTOUR_I_CDF,
            PITCH_CONTOUR_NB_I_CDF, UNIFORM4_I_CDF, UNIFORM6_I_CDF, UNIFORM8_I_CDF,
        };
        use super::{
            FIND_PITCH_LPC_WIN_MS, FIND_PITCH_LPC_WIN_MS_2_SF, LA_PITCH_MS, LTP_MEM_LENGTH_MS,
            MAX_LPC_ORDER, NsqState, SUB_FRAME_LENGTH_MS, ShapeState, TYPE_NO_VOICE_ACTIVITY,
        };
        if packet_size_ms != self.packet_size_ms {
            if packet_size_ms <= 10 {
                self.n_frames_per_packet = 1;
                self.nb_subfr = if packet_size_ms == 10 { 2 } else { 1 };
                self.frame_length = packet_size_ms * fs_khz;
                self.pitch_lpc_win_length = FIND_PITCH_LPC_WIN_MS_2_SF * fs_khz;
                self.pitch_contour_icdf = if self.fs_khz == 8 {
                    &PITCH_CONTOUR_10_MS_NB_I_CDF
                } else {
                    &PITCH_CONTOUR_10_MS_I_CDF
                };
            } else {
                self.n_frames_per_packet = packet_size_ms / 20;
                self.nb_subfr = MAX_NB_SUBFR;
                self.frame_length = 20 * fs_khz;
                self.pitch_lpc_win_length = FIND_PITCH_LPC_WIN_MS * fs_khz;
                self.pitch_contour_icdf = if self.fs_khz == 8 {
                    &PITCH_CONTOUR_NB_I_CDF
                } else {
                    &PITCH_CONTOUR_I_CDF
                };
            }
            self.packet_size_ms = packet_size_ms;
            self.target_rate_bps = 0;
        }
        if self.fs_khz != fs_khz {
            self.shape = ShapeState::default();
            self.nsq = NsqState::default();
            self.prev_nlsfq_q15 = [0; MAX_LPC_ORDER];
            self.lp.in_state = [0; 2];
            self.target_rate_bps = 0;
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
    }

    /// `silk_control_encoder` (no DTX, FEC or LBRR). `force_fs_khz`, when
    /// set, overrides the internal rate (the side channel follows the mid).
    /// `max_bits` is `encControl->maxBits`, cut to make room for redundancy
    /// when a switch is ready.
    pub(super) fn control_encoder(
        &mut self,
        resampler: &mut Resampler,
        control: &mut RateControl,
        max_bits: &mut i32,
        use_cbr: bool,
        allow_bandwidth_switch: bool,
        force_fs_khz: Option<usize>,
    ) {
        self.use_cbr = use_cbr;
        let fs_khz = self.control_audio_bandwidth(control, max_bits, allow_bandwidth_switch);
        let fs_khz = force_fs_khz.unwrap_or(fs_khz);
        self.setup_resamplers(resampler, control.api_khz, fs_khz);
        self.setup_fs(fs_khz, control.payload_ms);
        self.setup_complexity(control.complexity);
    }
}
