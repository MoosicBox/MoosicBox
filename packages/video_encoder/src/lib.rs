//! What the video encoder backends of the `MoosicBox` video pipeline share: the frames they
//! take, the packets they give, where keyframes go, and how timestamps survive reordering.
//!
//! A backend offers `open(&EncoderSettings)`, `config()`, `send(&InputFrame, force_key)`,
//! `receive()` and `flush()`, all in terms of these types, so the pipeline's encoder trait is
//! a thin layer over any of them.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod frame;
mod schedule;
#[cfg(feature = "synthetic")]
pub mod synthetic;

pub use frame::{InputFrame, Plane};
pub use schedule::{KeySchedule, PacketTimes, Timeline};

use moosicbox_video_codec_config::{ConfigError, level};
use moosicbox_video_pipeline_models::{
    Capabilities, EncoderSettings, InvalidSettings, PixelFormat, Timestamp, Unsupported, VideoCodec,
};

/// Why encoding failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    /// The settings contradict themselves.
    #[error("invalid encoder settings: {0}")]
    Settings(#[from] InvalidSettings),
    /// The backend cannot do what the settings ask for, or cannot run here.
    #[error("unsupported by this encoder: {0}")]
    Unsupported(#[from] Unsupported),
    /// The stream is larger, faster or fatter than any level of its codec allows.
    #[error("no {0} level allows this size, frame rate and bitrate")]
    NoLevel(VideoCodec),
    /// A frame does not have the shape the encoder was opened with, or its planes are too
    /// short, or its time does not follow the frame before.
    #[error("invalid frame: {0}")]
    Frame(String),
    /// A frame was sent after the end of the stream.
    #[error("the encoder was already flushed")]
    Flushed,
    /// The backend produced a stream whose headers cannot be read.
    #[error("unreadable encoder output: {0}")]
    Output(#[from] ConfigError),
    /// The backend failed.
    #[error("the encoder failed: {0}")]
    Backend(String),
}

/// One coded picture, as an MP4 sample: length-prefixed NAL units without parameter sets
/// (H.264, HEVC), or OBUs without temporal delimiters (AV1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedPacket {
    /// The sample.
    pub data: Vec<u8>,
    /// When the picture is shown, in the settings' time base.
    pub pts: Timestamp,
    /// When it is decoded: in packet order, increasing, and never after `pts`.
    pub dts: Timestamp,
    /// How long it is shown.
    pub duration: Timestamp,
    /// Whether decoding can start here (IDR or AV1 key frame).
    pub key: bool,
}

/// Checks `settings` on their own, then against what the backend can do.
///
/// # Errors
///
/// * [`EncodeError::Settings`] if the settings contradict themselves
/// * [`EncodeError::Unsupported`] if the backend cannot do what they ask for, or the frame has
///   an odd side with subsampled chroma
pub fn check(settings: &EncoderSettings, capabilities: &Capabilities) -> Result<(), EncodeError> {
    settings.validate()?;
    capabilities.check_encode(settings)?;
    let (width, height) = (settings.frame.width.get(), settings.frame.height.get());
    let (across, down) = settings.frame.format.chroma_shift();
    if !width.is_multiple_of(1 << across) || !height.is_multiple_of(1 << down) {
        return Err(Unsupported::Unavailable(format!(
            "{width}x{height} frames cannot be subsampled evenly"
        ))
        .into());
    }
    Ok(())
}

/// The level to signal: the one asked for, or the lowest that fits the stream.
///
/// `reference_frames` is the decoded picture buffer the stream needs (H.264 only).
///
/// # Errors
///
/// * [`EncodeError::NoLevel`] if no level allows the stream
pub fn level(settings: &EncoderSettings, reference_frames: u32) -> Result<u8, EncodeError> {
    if let Some(level) = settings.level {
        return Ok(level);
    }
    let demand = level::Demand {
        width: settings.frame.width.get(),
        height: settings.frame.height.get(),
        frame_rate: settings.frame_rate,
        peak_kbps: settings.rate_control.peak_kbps().map_or(0, Into::into),
        reference_frames,
    };
    match settings.codec {
        VideoCodec::H264 => level::h264(&demand),
        VideoCodec::Hevc => level::hevc(&demand),
        VideoCodec::Av1 => level::av1(&demand),
        _ => None,
    }
    .ok_or(EncodeError::NoLevel(settings.codec))
}

/// The AV1 quantiser index (0 to 255) for a quality level on the H.264/HEVC scale (0 to 51):
/// both scales are roughly logarithmic in the step size, so they map linearly.
#[must_use]
pub const fn av1_quantizer(quality_level: u8) -> u8 {
    quality_level.saturating_mul(5)
}

/// The semi-planar 4:2:0 format of the same depth, what hardware encoders take.
#[must_use]
pub const fn hardware_format(format: PixelFormat) -> Option<PixelFormat> {
    match format {
        PixelFormat::Yuv420p | PixelFormat::Nv12 => Some(PixelFormat::Nv12),
        PixelFormat::Yuv420p10 | PixelFormat::P010 => Some(PixelFormat::P010),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use moosicbox_video_pipeline_models::{
        BackendKind, EncoderSpeed, FrameSpec, KeyframePolicy, RateControl, Rational,
    };
    use pretty_assertions::assert_eq;

    use super::*;

    fn settings(width: u32, height: u32) -> EncoderSettings {
        let frame_rate = Rational::per_second(25).inverse();
        EncoderSettings {
            codec: VideoCodec::H264,
            frame: FrameSpec::new(PixelFormat::Yuv420p, width, height).unwrap(),
            frame_rate,
            time_base: Rational::MPEG_CLOCK,
            profile: None,
            level: None,
            rate_control: RateControl::Cbr {
                kbps: NonZeroU32::new(4_000).unwrap(),
            },
            buffer_kbits: None,
            keyframes: KeyframePolicy::for_segments(Rational::ONE, frame_rate, 0),
            speed: EncoderSpeed::Balanced,
        }
    }

    fn capabilities() -> Capabilities {
        Capabilities {
            codecs: [VideoCodec::H264].into(),
            pixel_formats: [PixelFormat::Yuv420p].into(),
            max_width: 1_920,
            max_height: 1_080,
            ..Capabilities::new("test", BackendKind::Native)
        }
    }

    #[test]
    fn settings_are_checked_against_themselves_and_the_backend() {
        assert_eq!(check(&settings(1_280, 720), &capabilities()), Ok(()));
        assert!(matches!(
            check(&settings(3_840, 2_160), &capabilities()),
            Err(EncodeError::Unsupported(Unsupported::Size { .. }))
        ));
        assert!(matches!(
            check(&settings(1_279, 720), &capabilities()),
            Err(EncodeError::Unsupported(Unsupported::Unavailable(_)))
        ));
        let mut wrong = settings(1_280, 720);
        wrong.codec = VideoCodec::Mpeg2;
        assert!(matches!(
            check(&wrong, &capabilities()),
            Err(EncodeError::Settings(_))
        ));
    }

    #[test]
    fn the_level_is_the_one_asked_for_or_the_lowest_that_fits() {
        let mut settings = settings(1_280, 720);
        assert_eq!(level(&settings, 2), Ok(31));
        settings.level = Some(41);
        assert_eq!(level(&settings, 2), Ok(41));
        settings.level = None;
        settings.frame = FrameSpec::new(PixelFormat::Yuv420p, 60_000, 60_000).unwrap();
        assert_eq!(
            level(&settings, 2),
            Err(EncodeError::NoLevel(VideoCodec::H264))
        );
    }

    #[test]
    fn the_quality_scale_spans_the_av1_quantiser() {
        assert_eq!(av1_quantizer(0), 0);
        assert_eq!(av1_quantizer(51), 255);
        assert_eq!(av1_quantizer(255), 255);
    }

    #[test]
    fn hardware_takes_semi_planar_420_only() {
        assert_eq!(
            hardware_format(PixelFormat::Yuv420p10),
            Some(PixelFormat::P010)
        );
        assert_eq!(hardware_format(PixelFormat::Yuv444p), None);
    }
}
