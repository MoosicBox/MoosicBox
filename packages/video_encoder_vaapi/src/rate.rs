//! From the pipeline's rate control and speed to VA-API's.

use moosicbox_video_encoder::av1_quantizer;
use moosicbox_video_pipeline_models::{EncoderSettings, EncoderSpeed, VideoCodec};

use crate::ffi::{
    FrameRate, Hrd, RC_CBR, RC_CQP, RC_QVBR, RC_VBR, RateControl as Control, Zeroed as _,
};

/// How much finer keyframes are quantised at constant quality, on the H.264 scale: all that
/// follows is predicted from them. It is x264's usual difference.
const KEY_BONUS: u8 = 3;

/// The quantiser that rate-controlled streams state in their headers, on the H.264 scale.
const NOMINAL_LEVEL: u8 = 26;

/// How a stream's rate is controlled.
#[derive(Debug, Clone, Copy)]
pub struct Rate {
    /// The `VA_RC` mode.
    pub mode: u32,
    /// Quantisers on the codec's scale for keyframes and others: what is used at constant
    /// quality, and only what headers start from otherwise.
    pub key_quantizer: u8,
    pub quantizer: u8,
    /// The most bits per second, 0 when unlimited.
    pub peak: u32,
    /// The parameters, unless the quantiser is constant.
    pub control: Option<(Control, Hrd)>,
}

impl Rate {
    /// The rate control for `settings` on a driver with the `VA_RC` modes `modes`.
    pub fn new(settings: &EncoderSettings, modes: u32) -> Self {
        use moosicbox_video_pipeline_models::RateControl;

        let scale = |level: u8| match settings.codec {
            // 0 would be lossless.
            VideoCodec::Av1 => av1_quantizer(level).max(1),
            _ => level,
        };
        let bits = |kbits: u32| kbits.saturating_mul(1_000);
        let mut control = Control::zeroed();
        // The container needs no filling up, not even at constant bitrate.
        control.rc_flags = Control::DISABLE_BIT_STUFFING;
        let (mode, target, peak) = match settings.rate_control {
            RateControl::ConstantQuality {
                level,
                max_kbps: None,
            } => {
                return Self {
                    mode: RC_CQP,
                    key_quantizer: scale(level.saturating_sub(KEY_BONUS)),
                    quantizer: scale(level),
                    peak: 0,
                    control: None,
                };
            }
            RateControl::ConstantQuality {
                level,
                max_kbps: Some(cap),
            } => {
                let quality = u32::from(scale(level).max(1));
                if modes & RC_QVBR != 0 {
                    control.icq_quality_factor = quality;
                    control.quality_factor = quality;
                    (RC_QVBR, cap, cap)
                } else {
                    // The driver may spend up to the cap, but never on more than the quality.
                    control.min_qp = quality;
                    (RC_VBR, cap, cap)
                }
            }
            RateControl::Vbr {
                target_kbps,
                max_kbps,
            } => (RC_VBR, target_kbps, max_kbps),
            RateControl::Cbr { kbps } => (RC_CBR, kbps, kbps),
        };
        let peak = peak.get();
        let percentage = u64::from(target.get()) * 100 / u64::from(peak);
        // One second at the peak unless a buffer is given.
        let buffer = settings.buffer_kbits.map_or(peak, Into::into);
        control.bits_per_second = bits(peak);
        control.target_percentage = u32::try_from(percentage.clamp(1, 100)).unwrap_or(100);
        control.window_size =
            u32::try_from(u64::from(buffer) * 1_000 / u64::from(peak)).unwrap_or(u32::MAX);
        let mut hrd = Hrd::zeroed();
        hrd.buffer_size = bits(buffer);
        hrd.initial_buffer_fullness = hrd.buffer_size / 4 * 3;
        Self {
            mode,
            key_quantizer: scale(NOMINAL_LEVEL),
            quantizer: scale(NOMINAL_LEVEL),
            peak: bits(peak),
            control: Some((control, hrd)),
        }
    }
}

/// The frame rate as the driver takes it: the numerator in the low half, the denominator in
/// the high one. A rate that does not fit is rounded to whole frames.
pub fn frame_rate(settings: &EncoderSettings) -> FrameRate {
    let rate = settings.frame_rate.reduced();
    let mut parameter = FrameRate::zeroed();
    parameter.framerate = if rate.num() <= 0xFFFF && rate.den() <= 0xFFFF {
        rate.num() | rate.den() << 16
    } else {
        (rate.num().saturating_add(rate.den() / 2) / rate.den()).clamp(1, 0xFFFF)
    };
    parameter
}

/// The driver's quality level for `speed`, of `range` levels.
///
/// Mesa packs a preset into the bits of the level; for other drivers 1 is the best and `range`
/// the fastest.
pub fn quality_level(speed: EncoderSpeed, range: u32, mesa: bool) -> u32 {
    /// Says that the other bits are to be used.
    const MESA_VALID: u32 = 1;
    let step = match speed {
        EncoderSpeed::Slowest => 0,
        EncoderSpeed::Slow => 1,
        EncoderSpeed::Balanced => 2,
        EncoderSpeed::Fast => 3,
        EncoderSpeed::Fastest => 4,
    };
    if mesa {
        // Presets: 0 speed, 1 balanced, 2 quality, 3 high quality.
        let preset = [3, 2, 1, 1, 0][step as usize];
        return MESA_VALID | preset << 1;
    }
    1 + (range.max(1) - 1) * step / 4
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use moosicbox_video_pipeline_models::{RateControl, Rational};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::fake::settings;

    const ALL: u32 = RC_CBR | RC_VBR | RC_CQP | RC_QVBR;

    fn kbps(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).unwrap()
    }

    fn rate(codec: VideoCodec, rate_control: RateControl, modes: u32) -> Rate {
        let settings = EncoderSettings {
            rate_control,
            ..settings(codec)
        };
        Rate::new(&settings, modes)
    }

    #[test]
    fn constant_quality_is_a_constant_quantiser() {
        let quality = |level| RateControl::ConstantQuality {
            level,
            max_kbps: None,
        };
        let h264 = rate(VideoCodec::H264, quality(24), ALL);
        assert_eq!((h264.mode, h264.peak), (RC_CQP, 0));
        assert_eq!((h264.key_quantizer, h264.quantizer), (21, 24));
        assert!(h264.control.is_none());
        let av1 = rate(VideoCodec::Av1, quality(24), ALL);
        assert_eq!((av1.key_quantizer, av1.quantizer), (105, 120));
        // Never lossless AV1.
        assert_eq!(rate(VideoCodec::Av1, quality(0), ALL).quantizer, 1);
    }

    #[test]
    fn capped_quality_uses_what_the_driver_has() {
        let capped = RateControl::ConstantQuality {
            level: 24,
            max_kbps: Some(kbps(6_000)),
        };
        let best = rate(VideoCodec::H264, capped, ALL);
        let (control, hrd) = best.control.unwrap();
        assert_eq!(best.mode, RC_QVBR);
        assert_eq!((control.quality_factor, control.min_qp), (24, 0));
        assert_eq!(control.bits_per_second, 6_000_000);
        assert_eq!(hrd.buffer_size, 6_000_000);

        let plain = rate(VideoCodec::Av1, capped, RC_CQP | RC_VBR);
        let (control, _) = plain.control.unwrap();
        assert_eq!(plain.mode, RC_VBR);
        assert_eq!((control.quality_factor, control.min_qp), (0, 120));
        assert_eq!(control.target_percentage, 100);
    }

    #[test]
    fn bitrates_are_a_peak_and_a_share_of_it() {
        let mut settings = EncoderSettings {
            rate_control: RateControl::Vbr {
                target_kbps: kbps(3_000),
                max_kbps: kbps(4_000),
            },
            ..settings(VideoCodec::Hevc)
        };
        settings.buffer_kbits = Some(kbps(6_000));
        let vbr = Rate::new(&settings, ALL);
        let (control, hrd) = vbr.control.unwrap();
        assert_eq!((vbr.mode, vbr.peak), (RC_VBR, 4_000_000));
        assert_eq!(control.bits_per_second, 4_000_000);
        assert_eq!(
            (control.target_percentage, control.window_size),
            (75, 1_500)
        );
        assert_eq!(hrd.buffer_size, 6_000_000);
        assert_eq!(hrd.initial_buffer_fullness, 4_500_000);

        let cbr = rate(
            VideoCodec::Hevc,
            RateControl::Cbr { kbps: kbps(2_000) },
            ALL,
        );
        assert_eq!((cbr.mode, cbr.peak), (RC_CBR, 2_000_000));
    }

    #[test]
    fn frame_rates_are_packed_or_rounded() {
        let mut settings = settings(VideoCodec::H264);
        let mut packed = |num, den| {
            settings.frame_rate = Rational::new(num, den).unwrap();
            frame_rate(&settings).framerate
        };
        assert_eq!(packed(24_000, 1_001), 1_001 * 0x1_0000 + 24_000);
        assert_eq!(packed(25, 1), 0x1_0000 + 25);
        assert_eq!(packed(2_997_003, 100_000), 30);
    }

    #[test]
    fn speeds_span_the_drivers_levels() {
        let levels = |range, mesa| {
            [
                EncoderSpeed::Slowest,
                EncoderSpeed::Slow,
                EncoderSpeed::Balanced,
                EncoderSpeed::Fast,
                EncoderSpeed::Fastest,
            ]
            .map(|speed| quality_level(speed, range, mesa))
        };
        assert_eq!(levels(7, false), [1, 2, 4, 5, 7]);
        assert_eq!(levels(1, false), [1; 5]);
        assert_eq!(levels(32, true), [0b111, 0b101, 0b011, 0b011, 0b001]);
    }
}
