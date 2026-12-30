//! From the pipeline's settings to the crate's.

use moosicbox_video_encoder::{EncodeError, av1_quantizer, check, level};
use moosicbox_video_pipeline_models::{
    BackendKind, Capabilities, CodecProfile, ColorInfo, ColorRange, EncoderSettings, EncoderSpeed,
    PixelFormat, RateControl, Unsupported, VideoCodec,
};
use rav1e::prelude::{
    ColorDescription, ColorPrimaries, EncoderConfig, MatrixCoefficients, PixelRange, Rational,
    SceneDetectionSpeed, TransferCharacteristics,
};

/// The name this backend has in a registry and in its "why not" reasons.
pub const BACKEND_NAME: &str = "rav1e";

/// The shortest side the crate encodes.
const MIN_SIDE: u32 = 16;

/// The most frames the crate reorders.
const MAX_B_FRAMES: u8 = 3;

/// The frames over which the crate can keep to a bitrate.
const RESERVOIR_FRAMES: (u64, u64) = (12, 131_072);

/// Luma samples per tile. Tiles are coded in parallel; their number must not depend on the
/// machine, or segments of two machines would differ.
const TILE_SAMPLES: u64 = 500_000;

/// The most tiles used.
const MAX_TILES: u64 = 16;

/// What this backend encodes.
#[must_use]
pub fn capabilities() -> Capabilities {
    Capabilities {
        codecs: [VideoCodec::Av1].into(),
        pixel_formats: [
            PixelFormat::Yuv420p,
            PixelFormat::Nv12,
            PixelFormat::Yuv420p10,
            PixelFormat::P010,
        ]
        .into(),
        profiles: [CodecProfile::Av1Main].into(),
        max_width: 7_680,
        max_height: 4_352,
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
/// * [`EncodeError::NoLevel`] if no level allows the stream
pub fn encoder_config(settings: &EncoderSettings) -> Result<EncoderConfig, EncodeError> {
    check(settings, &capabilities())?;
    let frame = &settings.frame;
    let (width, height) = (frame.width.get(), frame.height.get());
    if width.min(height) < MIN_SIDE {
        return Err(Unsupported::Unavailable(format!(
            "{width}x{height} is below {MIN_SIDE}x{MIN_SIDE}"
        ))
        .into());
    }
    let mut config = EncoderConfig::with_speed_preset(match settings.speed {
        EncoderSpeed::Fastest => 10,
        EncoderSpeed::Fast => 8,
        EncoderSpeed::Balanced => 6,
        EncoderSpeed::Slow => 4,
        EncoderSpeed::Slowest => 2,
    });
    config.speed_settings.scene_detection_mode = SceneDetectionSpeed::None;
    config.width = width as usize;
    config.height = height as usize;
    config.bit_depth = frame.format.bit_depth().into();
    let aspect = frame.sample_aspect.reduced();
    config.sample_aspect_ratio = Rational::new(aspect.num().into(), aspect.den().into());
    let rate = settings.frame_rate.reduced();
    config.time_base = Rational::new(rate.den().into(), rate.num().into());
    config.pixel_range = match frame.color.range {
        ColorRange::Full => PixelRange::Full,
        ColorRange::Limited => PixelRange::Limited,
    };
    config.color_description = Some(color_description(frame.color));
    config.level_idx = Some(level(settings, 0)?);
    let interval = settings.keyframes.max_interval.get().into();
    config.min_key_frame_interval = interval;
    config.max_key_frame_interval = interval;
    config.low_latency = settings.keyframes.b_frames == 0;
    let samples = u64::from(width) * u64::from(height);
    config.tiles =
        usize::from(u8::try_from(samples.div_ceil(TILE_SAMPLES).min(MAX_TILES)).unwrap_or(u8::MAX));
    set_rate_control(&mut config, settings);
    Ok(config)
}

/// The crate has two modes: a fixed quantiser, or a bitrate kept over a number of frames (its
/// reservoir) with the finest and coarsest quantiser bounded.
fn set_rate_control(config: &mut EncoderConfig, settings: &EncoderSettings) {
    let kbps = match settings.rate_control {
        RateControl::ConstantQuality {
            level,
            max_kbps: None,
        } => {
            config.quantizer = av1_quantizer(level).into();
            return;
        }
        RateControl::ConstantQuality {
            level,
            max_kbps: Some(cap),
        } => {
            config.min_quantizer = av1_quantizer(level);
            cap
        }
        RateControl::Vbr { target_kbps, .. } => target_kbps,
        RateControl::Cbr { kbps } => kbps,
    }
    .get();
    config.quantizer = u8::MAX.into();
    config.bitrate = i32::try_from(u64::from(kbps) * 1_000).unwrap_or(i32::MAX);
    // One second at the peak unless a buffer is given.
    let buffer_kbits = settings
        .buffer_kbits
        .or_else(|| settings.rate_control.peak_kbps())
        .map_or(kbps, Into::into);
    let rate = settings.frame_rate;
    let frames =
        u64::from(buffer_kbits) * u64::from(rate.num()) / (u64::from(kbps) * u64::from(rate.den()));
    let frames = frames.clamp(RESERVOIR_FRAMES.0, RESERVOIR_FRAMES.1);
    config.reservoir_frame_delay = i32::try_from(frames).ok();
}

/// The colour in the crate's terms, whose variants have the H.273 codes as values.
fn color_description(color: ColorInfo) -> ColorDescription {
    use ColorPrimaries as P;
    use MatrixCoefficients as M;
    use TransferCharacteristics as T;

    let primaries = [
        P::BT709,
        P::BT470M,
        P::BT470BG,
        P::BT601,
        P::SMPTE240,
        P::BT2020,
    ];
    let transfers = [
        T::BT709,
        T::BT470M,
        T::BT470BG,
        T::BT601,
        T::SMPTE240,
        T::Linear,
        T::SRGB,
        T::BT2020_10Bit,
        T::BT2020_12Bit,
        T::SMPTE2084,
        T::HLG,
    ];
    let matrices = [
        M::BT709,
        M::FCC,
        M::BT470BG,
        M::BT601,
        M::SMPTE240,
        M::BT2020NCL,
        M::BT2020CL,
    ];
    ColorDescription {
        color_primaries: (primaries.into_iter())
            .find(|value| *value as u8 == color.primaries.h273())
            .unwrap_or(P::Unspecified),
        transfer_characteristics: (transfers.into_iter())
            .find(|value| *value as u8 == color.transfer.h273())
            .unwrap_or(T::Unspecified),
        matrix_coefficients: (matrices.into_iter())
            .find(|value| *value as u8 == color.matrix.h273())
            .unwrap_or(M::Unspecified),
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use moosicbox_video_pipeline_models::{FrameSpec, KeyframePolicy, Rational as Ratio};
    use pretty_assertions::assert_eq;

    use super::*;

    fn kbps(kbps: u32) -> NonZeroU32 {
        NonZeroU32::new(kbps).unwrap()
    }

    fn settings(rate_control: RateControl) -> EncoderSettings {
        let frame_rate = Ratio::new(25, 1).unwrap();
        EncoderSettings {
            codec: VideoCodec::Av1,
            frame: FrameSpec::new(PixelFormat::Yuv420p, 1_920, 1_080)
                .unwrap()
                .with_color(ColorInfo::BT709),
            frame_rate,
            time_base: Ratio::MPEG_CLOCK,
            profile: None,
            level: None,
            rate_control,
            buffer_kbits: None,
            keyframes: KeyframePolicy::for_segments(Ratio::new(4, 1).unwrap(), frame_rate, 0),
            speed: EncoderSpeed::Balanced,
        }
    }

    #[test]
    fn rate_controls_map_onto_the_crate() {
        let config = |rate_control| encoder_config(&settings(rate_control)).unwrap();
        let quality = config(RateControl::ConstantQuality {
            level: 20,
            max_kbps: None,
        });
        assert_eq!((quality.quantizer, quality.bitrate), (100, 0));
        let capped = config(RateControl::ConstantQuality {
            level: 20,
            max_kbps: Some(kbps(3_000)),
        });
        assert_eq!(
            (capped.quantizer, capped.min_quantizer, capped.bitrate),
            (255, 100, 3_000_000)
        );
        let vbr = config(RateControl::Vbr {
            target_kbps: kbps(2_000),
            max_kbps: kbps(4_000),
        });
        assert_eq!(
            (vbr.min_quantizer, vbr.bitrate, vbr.reservoir_frame_delay),
            (0, 2_000_000, Some(50))
        );
        let mut cbr = settings(RateControl::Cbr { kbps: kbps(2_000) });
        cbr.buffer_kbits = Some(kbps(100));
        let cbr = encoder_config(&cbr).unwrap();
        assert_eq!(cbr.reservoir_frame_delay, Some(12));
    }

    #[test]
    fn keyframes_come_only_from_the_policy() {
        let config = encoder_config(&settings(RateControl::Cbr { kbps: kbps(2_000) })).unwrap();
        assert_eq!(config.max_key_frame_interval, 100);
        assert_eq!(
            config.speed_settings.scene_detection_mode,
            SceneDetectionSpeed::None
        );
        assert!(config.low_latency);
        assert_eq!((config.tiles, config.level_idx), (5, Some(8)));
    }

    #[test]
    fn the_colour_is_translated_by_its_code() {
        let color = color_description(ColorInfo::NTSC);
        assert_eq!(
            (
                color.color_primaries as u8,
                color.transfer_characteristics as u8,
                color.matrix_coefficients as u8
            ),
            (
                ColorInfo::NTSC.primaries.h273(),
                ColorInfo::NTSC.transfer.h273(),
                ColorInfo::NTSC.matrix.h273()
            )
        );
    }

    #[test]
    fn what_the_crate_cannot_do_is_refused() {
        let base = settings(RateControl::Cbr { kbps: kbps(2_000) });
        for frame in [
            FrameSpec::new(PixelFormat::Yuv420p, 1_920, 8),
            FrameSpec::new(PixelFormat::Yuv420p, 1_919, 1_080),
            FrameSpec::new(PixelFormat::Yuv444p, 1_920, 1_080),
            FrameSpec::new(PixelFormat::Yuv420p, 8_192, 1_080),
        ] {
            let mut settings = base;
            settings.frame = frame.unwrap();
            assert!(
                matches!(encoder_config(&settings), Err(EncodeError::Unsupported(_))),
                "{frame:?}"
            );
        }
    }
}
