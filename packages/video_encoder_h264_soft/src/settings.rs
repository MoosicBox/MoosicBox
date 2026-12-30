//! From the pipeline's settings to the crate's, and the `avcC` record that goes with them.

use moosicbox_video_codec_config::avc;
use moosicbox_video_encoder::{EncodeError, check, level};
use moosicbox_video_pipeline_models::{
    BackendKind, Capabilities, CodecConfig, CodecProfile, EncoderSettings, EncoderSpeed,
    PixelFormat, RateControl, Unsupported, VideoCodec,
};
use oxideav_h264::encoder::{
    rate_control::RateControlConfig,
    session::{EncoderSession, SessionConfig},
};

/// The name this backend has in a registry and in its "why not" reasons.
pub const BACKEND_NAME: &str = "h264-soft";

/// The most B-frames in a row that the crate codes.
const MAX_B_FRAMES: u8 = 16;

/// How far below the quantiser it aims at the crate's constant quality number is.
const QUALITY_OFFSET: u8 = 5;

/// `constraint_set1_flag`: with profile 66, Constrained Baseline.
const CONSTRAINT_SET1: u8 = 0x40;

/// What this backend encodes.
#[must_use]
pub fn capabilities() -> Capabilities {
    Capabilities {
        codecs: [VideoCodec::H264].into(),
        pixel_formats: [PixelFormat::Yuv420p, PixelFormat::Nv12].into(),
        profiles: [
            CodecProfile::H264ConstrainedBaseline,
            CodecProfile::H264Main,
            CodecProfile::H264High,
        ]
        .into(),
        max_width: 4_096,
        max_height: 2_304,
        max_b_frames: MAX_B_FRAMES,
        ..Capabilities::new(BACKEND_NAME, BackendKind::Quarantined)
    }
}

/// The crate's configuration for `settings`.
///
/// # Errors
///
/// * [`EncodeError::Settings`] if the settings contradict themselves
/// * [`EncodeError::Unsupported`] if this backend cannot do what they ask for
pub fn session_config(settings: &EncoderSettings) -> Result<SessionConfig, EncodeError> {
    check(settings, &capabilities())?;
    let profile = settings.profile.unwrap_or(CodecProfile::H264High);
    let baseline = profile == CodecProfile::H264ConstrainedBaseline;
    if baseline && settings.keyframes.b_frames > 0 {
        return Err(Unsupported::BFrames {
            asked: settings.keyframes.b_frames,
            max: 0,
        }
        .into());
    }
    let (width, height) = (settings.frame.width.get(), settings.frame.height.get());
    let mut config = if let RateControl::ConstantQuality {
        level,
        max_kbps: None,
    } = settings.rate_control
    {
        let number = level.saturating_sub(QUALITY_OFFSET);
        SessionConfig::constant_quality(width, height, f32::from(number))
    } else {
        SessionConfig::rate_controlled(width, height, rate_control(settings)?)
    };
    config.gop_length = settings.keyframes.max_interval.get();
    config.b_frames = settings.keyframes.b_frames.into();
    config.cabac = !baseline;
    config.transform_8x8 = profile == CodecProfile::H264High;
    (config.effort, config.refs) = match settings.speed {
        EncoderSpeed::Fastest | EncoderSpeed::Fast => (0, 1),
        EncoderSpeed::Balanced => (1, 1),
        EncoderSpeed::Slow => (2, 1),
        EncoderSpeed::Slowest => (2, 3),
    };
    Ok(config)
}

/// The rate controller for every mode but uncapped constant quality.
fn rate_control(settings: &EncoderSettings) -> Result<RateControlConfig, EncodeError> {
    let bits = |kbits: u32| kbits.saturating_mul(1_000);
    let rate = settings.frame_rate.reduced();
    let (num, den) = (rate.num(), rate.den());
    // The crate signals the rate in field periods.
    if num.checked_mul(2).is_none() {
        return Err(Unsupported::Unavailable(format!("{num}/{den} frames per second")).into());
    }
    let mut config = match settings.rate_control {
        RateControl::ConstantQuality { level, max_kbps } => {
            // Spend up to the cap, but never on a finer quantiser than the quality asked for.
            let cap = max_kbps.map_or(u32::MAX, |cap| bits(cap.get()));
            let mut config = RateControlConfig::capped_vbr(cap, cap, num, den);
            config.min_qp = level.into();
            config
        }
        RateControl::Vbr {
            target_kbps,
            max_kbps,
        } => RateControlConfig::capped_vbr(bits(target_kbps.get()), bits(max_kbps.get()), num, den),
        RateControl::Cbr { kbps } => RateControlConfig::cbr(bits(kbps.get()), num, den),
    };
    if let Some(buffer) = settings.buffer_kbits {
        config.vbv_buffer_bits = bits(buffer.get());
    }
    Ok(config)
}

/// The parameter sets of `session` as an `avcC` record, with what the crate does not signal:
/// the level of this size, rate and bitrate, the colour, and the sample aspect ratio.
///
/// # Errors
///
/// * [`EncodeError::NoLevel`] if no level allows the stream
/// * [`EncodeError::Output`] if the crate's parameter sets cannot be read
pub fn codec_config(
    settings: &EncoderSettings,
    session: &EncoderSession,
) -> Result<CodecConfig, EncodeError> {
    let config = avc::AvcConfig::from_annex_b(&session.parameter_sets_annex_b())?;
    let mut parameter_sets = Vec::new();
    for unit in &config.sps {
        let references = avc::SpsInfo::parse(unit)?.max_num_ref_frames;
        let mut unit =
            avc::with_vui_signal(unit, settings.frame.sample_aspect, settings.frame.color)?;
        // The header byte, profile_idc, the constraint flags, level_idc.
        if settings.profile == Some(CodecProfile::H264ConstrainedBaseline) {
            unit[2] |= CONSTRAINT_SET1;
        }
        unit[3] = level(settings, references)?;
        parameter_sets.push(unit);
    }
    Ok(avc::AvcConfig::new(parameter_sets, config.pps)?.to_codec_config()?)
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use moosicbox_video_codec_config::avc::{AvcConfig, SpsInfo};
    use moosicbox_video_pipeline_models::{ColorInfo, FrameSpec, KeyframePolicy, Rational};
    use oxideav_h264::encoder::session::SessionRateControl;
    use pretty_assertions::assert_eq;

    use super::*;

    fn settings(rate_control: RateControl) -> EncoderSettings {
        let frame_rate = Rational::new(30_000, 1_001).unwrap();
        EncoderSettings {
            codec: VideoCodec::H264,
            frame: FrameSpec::new(PixelFormat::Yuv420p, 1_280, 720)
                .unwrap()
                .with_color(ColorInfo::BT709),
            frame_rate,
            time_base: Rational::MPEG_CLOCK,
            profile: None,
            level: None,
            rate_control,
            buffer_kbits: None,
            keyframes: KeyframePolicy::for_segments(Rational::ONE, frame_rate, 2),
            speed: EncoderSpeed::Balanced,
        }
    }

    fn kbps(kbps: u32) -> NonZeroU32 {
        NonZeroU32::new(kbps).unwrap()
    }

    fn controlled(settings: &EncoderSettings) -> RateControlConfig {
        match session_config(settings).unwrap().rate_control {
            SessionRateControl::Controlled(config) => config,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rate_controls_map_onto_the_crate() {
        let quality = |level| {
            let settings = settings(RateControl::ConstantQuality {
                level,
                max_kbps: None,
            });
            match session_config(&settings).unwrap().rate_control {
                SessionRateControl::ConstantQuality(number) => number,
                other => panic!("{other:?}"),
            }
        };
        assert!((quality(23) - 18.0).abs() < f32::EPSILON);
        assert!(quality(2).abs() < f32::EPSILON);

        let capped = controlled(&settings(RateControl::ConstantQuality {
            level: 21,
            max_kbps: Some(kbps(4_000)),
        }));
        assert_eq!((capped.min_qp, capped.max_bitrate), (21, 4_000_000));

        let mut vbr = settings(RateControl::Vbr {
            target_kbps: kbps(3_000),
            max_kbps: kbps(4_500),
        });
        vbr.buffer_kbits = Some(kbps(6_000));
        let vbr = controlled(&vbr);
        assert_eq!(
            (vbr.target_bitrate, vbr.max_bitrate, vbr.vbv_buffer_bits),
            (3_000_000, 4_500_000, 6_000_000)
        );
        assert_eq!((vbr.fps_num, vbr.fps_den), (30_000, 1_001));

        let cbr = controlled(&settings(RateControl::Cbr { kbps: kbps(5_000) }));
        assert_eq!(
            (cbr.target_bitrate, cbr.max_bitrate),
            (5_000_000, 5_000_000)
        );
    }

    #[test]
    fn profiles_choose_the_tools_and_the_record_says_so() {
        for (profile, b_frames, expected) in [
            (None, 2, (100, 0)),
            (Some(CodecProfile::H264High), 0, (100, 0)),
            (Some(CodecProfile::H264Main), 2, (77, 0)),
            (Some(CodecProfile::H264ConstrainedBaseline), 0, (66, 0x40)),
        ] {
            let mut settings = settings(RateControl::Cbr { kbps: kbps(4_000) });
            settings.profile = profile;
            settings.keyframes.b_frames = b_frames;
            let session = EncoderSession::new(session_config(&settings).unwrap());
            let config = codec_config(&settings, &session).unwrap();
            let config = AvcConfig::parse(config.bytes()).unwrap();
            let info = SpsInfo::parse(&config.sps[0]).unwrap();
            assert_eq!(
                (info.profile_idc, info.constraints & 0x40),
                expected,
                "{profile:?}"
            );
            assert_eq!((info.level_idc, info.width, info.height), (31, 1_280, 720));
        }
    }

    #[test]
    fn what_the_crate_cannot_do_is_refused_before_it_panics() {
        let base = settings(RateControl::Cbr { kbps: kbps(4_000) });
        let refused = |change: fn(&mut EncoderSettings)| {
            let mut settings = base;
            change(&mut settings);
            session_config(&settings).unwrap_err()
        };
        assert!(matches!(
            refused(|s| s.profile = Some(CodecProfile::H264ConstrainedBaseline)),
            EncodeError::Unsupported(Unsupported::BFrames { max: 0, .. })
        ));
        assert!(matches!(
            refused(|s| s.keyframes.b_frames = 17),
            EncodeError::Unsupported(Unsupported::BFrames { max: 16, .. })
        ));
        assert!(matches!(
            refused(|s| s.frame = FrameSpec::new(PixelFormat::Yuv420p, 1_281, 720).unwrap()),
            EncodeError::Unsupported(Unsupported::Unavailable(_))
        ));
        assert!(matches!(
            refused(|s| s.frame.format = PixelFormat::P010),
            EncodeError::Unsupported(Unsupported::PixelFormat(_))
        ));
        assert!(matches!(
            refused(|s| s.frame_rate = Rational::new(u32::MAX, 1).unwrap()),
            EncodeError::Unsupported(Unsupported::Unavailable(_))
        ));
    }
}
