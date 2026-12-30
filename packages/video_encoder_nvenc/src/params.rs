//! From the pipeline's settings to NVENC's.

use moosicbox_video_encoder::{EncodeError, hardware_format, level};
use moosicbox_video_pipeline_models::{
    CodecProfile, ColorInfo, ColorRange, EncoderSettings, EncoderSpeed, PixelFormat, RateControl,
    Unsupported, VideoCodec,
};

use crate::{
    ffi::{
        ADAPTIVE_TRANSFORM_AUTOSELECT, ADAPTIVE_TRANSFORM_DISABLE, Av1Config,
        BFRAME_REF_MODE_DISABLED, BUFFER_FORMAT_NV12, BUFFER_FORMAT_YUV420_10BIT, CODEC_AV1,
        CODEC_H264, CODEC_HEVC, CodecConfig, Config, ENTROPY_CODING_CABAC, ENTROPY_CODING_CAVLC,
        FRAME_FIELD_MODE_FRAME, Guid, H264Config, HevcConfig, InitializeParams, PARAMS_RC_CBR,
        PARAMS_RC_VBR, PRESET_P1, PRESET_P3, PRESET_P4, PRESET_P6, PRESET_P7, PROFILE_AV1_MAIN,
        PROFILE_H264_BASELINE, PROFILE_H264_HIGH, PROFILE_H264_MAIN, PROFILE_HEVC_MAIN,
        PROFILE_HEVC_MAIN10, RcParams, SLICE_MODE_COUNT, TUNING_INFO_HIGH_QUALITY,
        VIDEO_FORMAT_UNSPECIFIED, Vui, Zeroed as _,
    },
    session::Shape,
};

/// The driver's own keyframe interval: out of reach (half a day at 24 frames per second), as
/// every keyframe is asked for. The header's "infinite" does not go with B-frames.
const NO_INTERVAL: u32 = 1_000_000;

/// The highest target quality of AV1; that of H.264 and HEVC is the pipeline's own scale.
const MAX_AV1_QUALITY: u32 = 63;
const MAX_QUALITY: u32 = moosicbox_video_pipeline_models::MAX_QUALITY_LEVEL as u32;

/// The decoded pictures an H.264 decoder has to hold for what the presets use, for the level.
const H264_REFERENCES: u32 = 4;

/// The name of `codec`, if NVENC has it.
pub const fn codec_guid(codec: VideoCodec) -> Option<Guid> {
    match codec {
        VideoCodec::H264 => Some(CODEC_H264),
        VideoCodec::Hevc => Some(CODEC_HEVC),
        VideoCodec::Av1 => Some(CODEC_AV1),
        _ => None,
    }
}

/// The preset for `speed`.
pub const fn preset_guid(speed: EncoderSpeed) -> Guid {
    match speed {
        EncoderSpeed::Fastest => PRESET_P1,
        EncoderSpeed::Fast => PRESET_P3,
        EncoderSpeed::Balanced => PRESET_P4,
        EncoderSpeed::Slow => PRESET_P6,
        EncoderSpeed::Slowest => PRESET_P7,
    }
}

/// The shape of the driver's input buffers.
///
/// # Errors
///
/// * [`EncodeError::Unsupported`] if the frames are not 4:2:0
pub fn shape(settings: &EncoderSettings) -> Result<Shape, EncodeError> {
    let format = match hardware_format(settings.frame.format) {
        Some(PixelFormat::Nv12) => BUFFER_FORMAT_NV12,
        Some(PixelFormat::P010) => BUFFER_FORMAT_YUV420_10BIT,
        _ => return Err(Unsupported::PixelFormat(settings.frame.format).into()),
    };
    Ok(Shape {
        width: settings.frame.width.get(),
        height: settings.frame.height.get(),
        format,
    })
}

/// How a session for `settings` is set up, without its configuration.
///
/// # Errors
///
/// * [`EncodeError::Unsupported`] if NVENC does not have the codec
pub fn initialize_params(settings: &EncoderSettings) -> Result<InitializeParams, EncodeError> {
    let frame = &settings.frame;
    let mut params = InitializeParams::zeroed();
    params.version = InitializeParams::VERSION;
    params.encode_guid = codec_guid(settings.codec).ok_or(Unsupported::Codec(settings.codec))?;
    params.preset_guid = preset_guid(settings.speed);
    params.tuning_info = TUNING_INFO_HIGH_QUALITY;
    params.encode_width = frame.width.get();
    params.encode_height = frame.height.get();
    params.max_encode_width = frame.width.get();
    params.max_encode_height = frame.height.get();
    // The driver derives the sample aspect ratio it signals from the displayed shape.
    let displayed = frame.display_aspect();
    (params.dar_width, params.dar_height) = displayed.map_or_else(
        || (frame.width.get(), frame.height.get()),
        |aspect| (aspect.num(), aspect.den()),
    );
    let rate = settings.frame_rate.reduced();
    params.frame_rate_num = rate.num();
    params.frame_rate_den = rate.den();
    // The driver decides the picture types (and so reorders), within what the configuration
    // and the requested keyframes leave open.
    params.enable_ptd = 1;
    Ok(params)
}

/// Changes the preset's configuration `config` to what `settings` say.
///
/// # Errors
///
/// * [`EncodeError::Unsupported`] if NVENC does not have the codec
/// * [`EncodeError::NoLevel`] if no level allows the stream
pub fn configure(config: &mut Config, settings: &EncoderSettings) -> Result<(), EncodeError> {
    config.version = Config::VERSION;
    config.gop_length = NO_INTERVAL;
    config.frame_interval_p = i32::from(settings.keyframes.b_frames) + 1;
    config.frame_field_mode = FRAME_FIELD_MODE_FRAME;
    set_rate_control(&mut config.rc, settings);
    let ten_bit = settings.frame.format.bit_depth() > 8;
    let color = settings.frame.color;
    match settings.codec {
        VideoCodec::H264 => {
            let profile = settings.profile.unwrap_or(CodecProfile::H264High);
            config.profile_guid = match profile {
                CodecProfile::H264ConstrainedBaseline => PROFILE_H264_BASELINE,
                CodecProfile::H264Main => PROFILE_H264_MAIN,
                _ => PROFILE_H264_HIGH,
            };
            // SAFETY: the driver filled in the preset of this codec; any bytes are a value.
            let mut h264 = unsafe { config.codec.h264 };
            configure_h264(&mut h264, profile);
            h264.level = level(settings, H264_REFERENCES)?.into();
            set_vui(&mut h264.vui, color);
            config.codec = CodecConfig { h264 };
        }
        VideoCodec::Hevc => {
            let main_10 = ten_bit || settings.profile == Some(CodecProfile::HevcMain10);
            config.profile_guid = if main_10 {
                PROFILE_HEVC_MAIN10
            } else {
                PROFILE_HEVC_MAIN
            };
            // SAFETY: the driver filled in the preset of this codec; any bytes are a value.
            let mut hevc = unsafe { config.codec.hevc };
            configure_hevc(&mut hevc, ten_bit);
            hevc.level = level(settings, 0)?.into();
            set_vui(&mut hevc.vui, color);
            config.codec = CodecConfig { hevc };
        }
        VideoCodec::Av1 => {
            config.profile_guid = PROFILE_AV1_MAIN;
            // SAFETY: the driver filled in the preset of this codec; any bytes are a value.
            let mut av1 = unsafe { config.codec.av1 };
            configure_av1(&mut av1, ten_bit);
            av1.level = level(settings, 0)?.into();
            av1.color_primaries = color.primaries.h273().into();
            av1.transfer_characteristics = color.transfer.h273().into();
            av1.matrix_coefficients = color.matrix.h273().into();
            av1.color_range = (color.range == ColorRange::Full).into();
            config.codec = CodecConfig { av1 };
        }
        codec => return Err(Unsupported::Codec(codec).into()),
    }
    Ok(())
}

fn configure_h264(h264: &mut H264Config, profile: CodecProfile) {
    // Parameter sets come with each requested keyframe, and go into the container's header.
    h264.flags &= !(H264Config::OUTPUT_AUD
        | H264Config::DISABLE_SPS_PPS
        | H264Config::ENABLE_INTRA_REFRESH
        | H264Config::REPEAT_SPS_PPS);
    h264.idr_period = NO_INTERVAL;
    h264.chroma_format_idc = 1;
    h264.entropy_coding_mode = if profile == CodecProfile::H264ConstrainedBaseline {
        ENTROPY_CODING_CAVLC
    } else {
        ENTROPY_CODING_CABAC
    };
    h264.adaptive_transform_mode = if profile == CodecProfile::H264High {
        ADAPTIVE_TRANSFORM_AUTOSELECT
    } else {
        ADAPTIVE_TRANSFORM_DISABLE
    };
    h264.use_b_frames_as_ref = BFRAME_REF_MODE_DISABLED;
    h264.slice_mode = SLICE_MODE_COUNT;
    h264.slice_mode_data = 1;
}

const fn configure_hevc(hevc: &mut HevcConfig, ten_bit: bool) {
    hevc.flags &= !(HevcConfig::OUTPUT_AUD
        | HevcConfig::DISABLE_SPS_PPS
        | HevcConfig::REPEAT_SPS_PPS
        | HevcConfig::ENABLE_INTRA_REFRESH
        | HevcConfig::CHROMA_FORMAT_IDC
        | HevcConfig::PIXEL_BIT_DEPTH_MINUS8);
    hevc.flags |= HevcConfig::CHROMA_FORMAT_420;
    if ten_bit {
        hevc.flags |= HevcConfig::PIXEL_BIT_DEPTH_10;
    }
    hevc.tier = 0;
    hevc.idr_period = NO_INTERVAL;
    hevc.use_b_frames_as_ref = BFRAME_REF_MODE_DISABLED;
    hevc.slice_mode = SLICE_MODE_COUNT;
    hevc.slice_mode_data = 1;
}

const fn configure_av1(av1: &mut Av1Config, ten_bit: bool) {
    av1.flags &= !(Av1Config::OUTPUT_ANNEX_B
        | Av1Config::DISABLE_SEQ_HDR
        | Av1Config::ENABLE_INTRA_REFRESH
        | Av1Config::CHROMA_FORMAT_IDC
        | Av1Config::PIXEL_BIT_DEPTHS_MINUS8);
    // Key frames in MP4 carry their sequence header, unlike the parameter sets above.
    av1.flags |= Av1Config::REPEAT_SEQ_HDR | Av1Config::CHROMA_FORMAT_420;
    if ten_bit {
        av1.flags |= Av1Config::PIXEL_BIT_DEPTHS_10;
    }
    av1.tier = 0;
    av1.idr_period = NO_INTERVAL;
    av1.use_b_frames_as_ref = BFRAME_REF_MODE_DISABLED;
}

fn set_vui(vui: &mut Vui, color: ColorInfo) {
    vui.video_signal_type_present_flag = 1;
    vui.video_format = VIDEO_FORMAT_UNSPECIFIED;
    vui.video_full_range_flag = (color.range == ColorRange::Full).into();
    vui.colour_description_present_flag = 1;
    vui.colour_primaries = color.primaries.h273().into();
    vui.transfer_characteristics = color.transfer.h273().into();
    vui.colour_matrix = color.matrix.h273().into();
}

fn set_rate_control(rc: &mut RcParams, settings: &EncoderSettings) {
    let bits = |kbits: u32| kbits.saturating_mul(1_000);
    rc.target_quality = 0;
    rc.target_quality_lsb = 0;
    match settings.rate_control {
        RateControl::ConstantQuality { level, max_kbps } => {
            let quality = match settings.codec {
                VideoCodec::Av1 => u32::from(level) * MAX_AV1_QUALITY / MAX_QUALITY,
                _ => u32::from(level),
            };
            // Variable bitrate without a target follows the quality; 0 would turn that off.
            rc.rate_control_mode = PARAMS_RC_VBR;
            rc.average_bit_rate = 0;
            rc.max_bit_rate = max_kbps.map_or(0, |cap| bits(cap.get()));
            rc.target_quality = u8::try_from(quality.max(1)).unwrap_or(u8::MAX);
        }
        RateControl::Vbr {
            target_kbps,
            max_kbps,
        } => {
            rc.rate_control_mode = PARAMS_RC_VBR;
            rc.average_bit_rate = bits(target_kbps.get());
            rc.max_bit_rate = bits(max_kbps.get());
        }
        RateControl::Cbr { kbps } => {
            rc.rate_control_mode = PARAMS_RC_CBR;
            rc.average_bit_rate = bits(kbps.get());
            rc.max_bit_rate = bits(kbps.get());
        }
    }
    // One second at the peak unless a buffer is given; without a peak the driver's choice.
    let buffer = (settings.buffer_kbits).or_else(|| settings.rate_control.peak_kbps());
    rc.vbv_buffer_size = buffer.map_or(0, |buffer| bits(buffer.get()));
    rc.vbv_initial_delay = 0;
    // Looking ahead is what could move keyframes to scene cuts.
    rc.flags &= !(RcParams::ENABLE_LOOKAHEAD | RcParams::ENABLE_NON_REF_P);
    rc.flags |= RcParams::DISABLE_IADAPT | RcParams::DISABLE_BADAPT;
    rc.lookahead_depth = 0;
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use moosicbox_video_pipeline_models::{FrameSpec, KeyframePolicy, Rational};
    use pretty_assertions::assert_eq;

    use super::*;

    fn kbps(kbps: u32) -> NonZeroU32 {
        NonZeroU32::new(kbps).unwrap()
    }

    fn settings(codec: VideoCodec, format: PixelFormat) -> EncoderSettings {
        let frame_rate = Rational::new(48_000, 2_002).unwrap();
        EncoderSettings {
            codec,
            frame: FrameSpec::new(format, 1_920, 1_080)
                .unwrap()
                .with_color(ColorInfo::BT709),
            frame_rate,
            time_base: Rational::MPEG_CLOCK,
            profile: None,
            level: None,
            rate_control: RateControl::Vbr {
                target_kbps: kbps(6_000),
                max_kbps: kbps(9_000),
            },
            buffer_kbits: None,
            keyframes: KeyframePolicy::for_segments(Rational::ONE, frame_rate, 2),
            speed: EncoderSpeed::Balanced,
        }
    }

    fn configured(settings: &EncoderSettings) -> Config {
        let mut config = Config::zeroed();
        // What presets come with and the pipeline does not want.
        config.rc.flags = RcParams::ENABLE_LOOKAHEAD | RcParams::ENABLE_NON_REF_P;
        config.rc.lookahead_depth = 20;
        config.rc.target_quality_lsb = 9;
        configure(&mut config, settings).unwrap();
        config
    }

    #[test]
    fn keyframes_and_b_frames_follow_the_policy_alone() {
        let config = configured(&settings(VideoCodec::H264, PixelFormat::Nv12));
        assert_eq!((config.gop_length, config.frame_interval_p), (1_000_000, 3));
        assert_eq!(
            config.rc.flags,
            RcParams::DISABLE_IADAPT | RcParams::DISABLE_BADAPT
        );
        assert_eq!(config.rc.lookahead_depth, 0);
    }

    #[test]
    fn rate_controls_map_onto_the_drivers() {
        let rate = |codec, rate_control, buffer: Option<u32>| {
            let mut settings = settings(codec, PixelFormat::Nv12);
            settings.rate_control = rate_control;
            settings.buffer_kbits = buffer.map(kbps);
            let rc = configured(&settings).rc;
            (
                (rc.rate_control_mode, rc.average_bit_rate, rc.max_bit_rate),
                (rc.vbv_buffer_size, rc.target_quality, rc.target_quality_lsb),
            )
        };
        let vbr = RateControl::Vbr {
            target_kbps: kbps(6_000),
            max_kbps: kbps(9_000),
        };
        let cbr = RateControl::Cbr { kbps: kbps(5_000) };
        let quality = |level, cap| RateControl::ConstantQuality {
            level,
            max_kbps: NonZeroU32::new(cap),
        };
        let h264 = VideoCodec::H264;
        assert_eq!(
            rate(h264, vbr, None),
            ((PARAMS_RC_VBR, 6_000_000, 9_000_000), (9_000_000, 0, 0))
        );
        assert_eq!(
            rate(h264, cbr, Some(2_500)),
            ((PARAMS_RC_CBR, 5_000_000, 5_000_000), (2_500_000, 0, 0))
        );
        assert_eq!(
            rate(h264, quality(23, 0), None),
            ((PARAMS_RC_VBR, 0, 0), (0, 23, 0))
        );
        assert_eq!(
            rate(h264, quality(23, 8_000), None),
            ((PARAMS_RC_VBR, 0, 8_000_000), (8_000_000, 23, 0))
        );
        // Not 0, which would mean no quality target.
        assert_eq!(rate(h264, quality(0, 0), None).1.1, 1);
        assert_eq!(rate(VideoCodec::Av1, quality(51, 0), None).1.1, 63);
    }

    #[test]
    fn h264_profiles_choose_the_tools() {
        for (profile, guid, entropy, transform) in [
            (None, PROFILE_H264_HIGH, ENTROPY_CODING_CABAC, 0),
            (
                Some(CodecProfile::H264Main),
                PROFILE_H264_MAIN,
                ENTROPY_CODING_CABAC,
                1,
            ),
            (
                Some(CodecProfile::H264ConstrainedBaseline),
                PROFILE_H264_BASELINE,
                ENTROPY_CODING_CAVLC,
                1,
            ),
        ] {
            let mut settings = settings(VideoCodec::H264, PixelFormat::Nv12);
            settings.profile = profile;
            let config = configured(&settings);
            // SAFETY: `configure` wrote this field.
            let h264 = unsafe { config.codec.h264 };
            assert_eq!(config.profile_guid, guid);
            assert_eq!(h264.entropy_coding_mode, entropy);
            assert_eq!(h264.adaptive_transform_mode, transform);
            assert_eq!((h264.level, h264.chroma_format_idc), (40, 1));
            assert_eq!((h264.vui.colour_primaries, h264.vui.colour_matrix), (1, 1));
        }
    }

    #[test]
    fn hevc_and_av1_carry_depth_and_colour() {
        let mut hevc_settings = settings(VideoCodec::Hevc, PixelFormat::P010);
        hevc_settings.level = Some(153);
        let config = configured(&hevc_settings);
        // SAFETY: `configure` wrote this field.
        let hevc = unsafe { config.codec.hevc };
        assert_eq!(config.profile_guid, PROFILE_HEVC_MAIN10);
        assert_eq!((hevc.level, hevc.tier), (153, 0));
        assert_eq!(
            hevc.flags,
            HevcConfig::CHROMA_FORMAT_420 | HevcConfig::PIXEL_BIT_DEPTH_10
        );

        let config = configured(&settings(VideoCodec::Av1, PixelFormat::Yuv420p10));
        // SAFETY: `configure` wrote this field.
        let av1 = unsafe { config.codec.av1 };
        assert_eq!(config.profile_guid, PROFILE_AV1_MAIN);
        assert_eq!((av1.level, av1.color_primaries), (8, 1));
        assert_eq!(
            av1.flags,
            Av1Config::REPEAT_SEQ_HDR
                | Av1Config::CHROMA_FORMAT_420
                | Av1Config::PIXEL_BIT_DEPTHS_10
        );
    }

    #[test]
    fn the_session_is_told_rate_and_displayed_shape() {
        let mut settings = settings(VideoCodec::H264, PixelFormat::Yuv420p);
        settings.frame = FrameSpec::new(PixelFormat::Yuv420p, 720, 480)
            .unwrap()
            .with_sample_aspect(Rational::new(32, 27).unwrap());
        let params = initialize_params(&settings).unwrap();
        assert_eq!((params.dar_width, params.dar_height), (16, 9));
        assert_eq!(
            (params.frame_rate_num, params.frame_rate_den),
            (24_000, 1_001)
        );
        assert_eq!((params.encode_width, params.encode_height), (720, 480));
        assert_eq!(params.enable_ptd, 1);
        assert_eq!(params.preset_guid, PRESET_P4);
        assert_eq!(shape(&settings).unwrap().format, BUFFER_FORMAT_NV12);
    }

    #[test]
    fn what_nvenc_does_not_have_is_refused() {
        let mpeg2 = settings(VideoCodec::Mpeg2, PixelFormat::Nv12);
        assert!(initialize_params(&mpeg2).is_err());
        assert!(configure(&mut Config::zeroed(), &mpeg2).is_err());
        assert!(shape(&settings(VideoCodec::H264, PixelFormat::Yuv444p)).is_err());
    }
}
