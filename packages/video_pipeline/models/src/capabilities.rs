//! What a decoder or encoder backend can do, and why it cannot do something (V2).
//!
//! The registry asks every backend in preference order and keeps each refusal's reason, so a
//! user can see why the fast backend was skipped ("NVENC: the driver is not loaded").

use alloc::{collections::BTreeSet, string::String};
use core::fmt;

use crate::{
    codec::{VideoCodec, VideoStreamSpec},
    encoder::{CodecProfile, EncoderSettings, RateControlMode},
    frame::PixelFormat,
};

/// Where a backend's implementation comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum BackendKind {
    /// `MoosicBox`'s own code.
    Native,
    /// A hardware API driven directly (NVENC, VA-API), loaded at run time.
    Hardware,
    /// A third-party crate behind an adapter crate, to be replaced when it falls short.
    Quarantined,
}

/// What a backend can do. Empty sets of profiles and rate controls mean "no restriction".
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct Capabilities {
    /// The backend's name, as the registry and its "why not" reasons show it.
    pub backend: String,
    /// Where its implementation comes from.
    pub kind: BackendKind,
    /// The codecs it handles.
    pub codecs: BTreeSet<VideoCodec>,
    /// The pixel formats it takes (encoders) or produces (decoders).
    pub pixel_formats: BTreeSet<PixelFormat>,
    /// The profiles it encodes; empty for any.
    pub profiles: BTreeSet<CodecProfile>,
    /// The rate controls it encodes with; empty for any.
    pub rate_controls: BTreeSet<RateControlMode>,
    /// The widest frame.
    pub max_width: u32,
    /// The tallest frame.
    pub max_height: u32,
    /// The most consecutive B-frames it encodes.
    pub max_b_frames: u8,
    /// Whether it can take or hand over frames in device memory without a copy.
    pub device_frames: bool,
}

impl Capabilities {
    /// A backend named `backend` of `kind` with no codecs, no formats, no size, no B-frames,
    /// and no device frames; fill in what it has.
    #[must_use]
    pub fn new(backend: impl Into<String>, kind: BackendKind) -> Self {
        Self {
            backend: backend.into(),
            kind,
            codecs: BTreeSet::new(),
            pixel_formats: BTreeSet::new(),
            profiles: BTreeSet::new(),
            rate_controls: BTreeSet::new(),
            max_width: 0,
            max_height: 0,
            max_b_frames: 0,
            device_frames: false,
        }
    }

    /// Checks that the backend can decode `stream`.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Codec`] if it does not handle the stream's codec
    /// * [`Unsupported::PixelFormat`] if it cannot produce the stream's pixel format
    /// * [`Unsupported::Size`] if the frames are larger than it handles
    pub fn check_decode(&self, stream: &VideoStreamSpec) -> Result<(), Unsupported> {
        self.check_codec(stream.codec)?;
        self.check_format(stream.frame.format)?;
        self.check_size(stream.frame.width.get(), stream.frame.height.get())
    }

    /// Checks that the backend can encode with `settings`.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Codec`] if it does not handle the codec
    /// * [`Unsupported::PixelFormat`] if it does not take the frames' pixel format
    /// * [`Unsupported::Size`] if the frames are larger than it handles
    /// * [`Unsupported::Profile`] if it does not encode the profile
    /// * [`Unsupported::RateControl`] if it does not offer the rate control
    /// * [`Unsupported::BFrames`] if it encodes fewer consecutive B-frames than asked
    pub fn check_encode(&self, settings: &EncoderSettings) -> Result<(), Unsupported> {
        self.check_codec(settings.codec)?;
        self.check_format(settings.frame.format)?;
        self.check_size(settings.frame.width.get(), settings.frame.height.get())?;
        if let Some(profile) = settings.profile
            && !self.profiles.is_empty()
            && !self.profiles.contains(&profile)
        {
            return Err(Unsupported::Profile(profile));
        }
        let mode = settings.rate_control.mode();
        if !self.rate_controls.is_empty() && !self.rate_controls.contains(&mode) {
            return Err(Unsupported::RateControl(mode));
        }
        if settings.keyframes.b_frames > self.max_b_frames {
            return Err(Unsupported::BFrames {
                asked: settings.keyframes.b_frames,
                max: self.max_b_frames,
            });
        }
        Ok(())
    }

    fn check_codec(&self, codec: VideoCodec) -> Result<(), Unsupported> {
        if self.codecs.contains(&codec) {
            Ok(())
        } else {
            Err(Unsupported::Codec(codec))
        }
    }

    fn check_format(&self, format: PixelFormat) -> Result<(), Unsupported> {
        if self.pixel_formats.contains(&format) {
            Ok(())
        } else {
            Err(Unsupported::PixelFormat(format))
        }
    }

    const fn check_size(&self, width: u32, height: u32) -> Result<(), Unsupported> {
        if width <= self.max_width && height <= self.max_height {
            Ok(())
        } else {
            Err(Unsupported::Size {
                width,
                height,
                max_width: self.max_width,
                max_height: self.max_height,
            })
        }
    }
}

/// Why a backend cannot take a job.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(
        rename_all = "SCREAMING_SNAKE_CASE",
        rename_all_fields = "SCREAMING_SNAKE_CASE"
    )
)]
pub enum Unsupported {
    /// It does not handle the codec.
    Codec(VideoCodec),
    /// It does not take or produce the pixel format.
    PixelFormat(PixelFormat),
    /// The frames are larger than it handles.
    Size {
        /// The frames' width.
        width: u32,
        /// The frames' height.
        height: u32,
        /// Its widest frame.
        max_width: u32,
        /// Its tallest frame.
        max_height: u32,
    },
    /// It does not encode the profile.
    Profile(CodecProfile),
    /// It does not offer the rate control.
    RateControl(RateControlMode),
    /// It encodes fewer consecutive B-frames than asked.
    BFrames {
        /// The B-frames asked for.
        asked: u8,
        /// The most it encodes.
        max: u8,
    },
    /// It cannot run here at all (no device, the driver or library is missing), and why.
    Unavailable(String),
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Codec(codec) => write!(f, "does not handle {codec}"),
            Self::PixelFormat(format) => write!(f, "does not handle {format:?} frames"),
            Self::Size {
                width,
                height,
                max_width,
                max_height,
            } => write!(
                f,
                "{width}x{height} is larger than its {max_width}x{max_height}"
            ),
            Self::Profile(profile) => write!(f, "does not encode profile {profile:?}"),
            Self::RateControl(mode) => write!(f, "does not offer {mode:?} rate control"),
            Self::BFrames { asked, max } => {
                write!(f, "encodes at most {max} B-frames in a row, not {asked}")
            }
            Self::Unavailable(reason) => write!(f, "unavailable: {reason}"),
        }
    }
}

impl core::error::Error for Unsupported {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        encoder::{EncoderSpeed, KeyframePolicy, RateControl},
        frame::FrameSpec,
        time::Rational,
    };
    use core::num::NonZeroU32;
    use pretty_assertions::assert_eq;

    fn nvenc() -> Capabilities {
        Capabilities {
            codecs: [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1].into(),
            pixel_formats: [PixelFormat::Nv12, PixelFormat::P010].into(),
            profiles: [
                CodecProfile::H264High,
                CodecProfile::HevcMain,
                CodecProfile::Av1Main,
            ]
            .into(),
            rate_controls: [RateControlMode::ConstantQuality, RateControlMode::Vbr].into(),
            max_width: 4_096,
            max_height: 4_096,
            max_b_frames: 4,
            device_frames: true,
            ..Capabilities::new("nvenc", BackendKind::Hardware)
        }
    }

    fn settings() -> EncoderSettings {
        let rate = Rational::new(24_000, 1_001).unwrap();
        EncoderSettings {
            codec: VideoCodec::Hevc,
            frame: FrameSpec::new(PixelFormat::Nv12, 1_280, 720).unwrap(),
            frame_rate: rate,
            time_base: rate.inverse(),
            profile: Some(CodecProfile::HevcMain),
            level: None,
            rate_control: RateControl::ConstantQuality {
                level: 24,
                max_kbps: None,
            },
            buffer_kbits: None,
            keyframes: KeyframePolicy::for_segments(Rational::new(6, 1).unwrap(), rate, 2),
            speed: EncoderSpeed::Fast,
        }
    }

    #[test]
    fn a_capable_backend_accepts() {
        assert_eq!(nvenc().check_encode(&settings()), Ok(()));
        let any_profile = Capabilities {
            profiles: BTreeSet::new(),
            ..nvenc()
        };
        let main10 = EncoderSettings {
            profile: Some(CodecProfile::HevcMain10),
            ..settings()
        };
        assert_eq!(any_profile.check_encode(&main10), Ok(()));
    }

    #[test]
    fn each_refusal_names_its_reason() {
        let caps = nvenc();
        let mpeg2 = EncoderSettings {
            codec: VideoCodec::Mpeg2,
            ..settings()
        };
        assert_eq!(
            caps.check_encode(&mpeg2),
            Err(Unsupported::Codec(VideoCodec::Mpeg2))
        );
        let planar = EncoderSettings {
            frame: settings().frame.with_format(PixelFormat::Yuv420p),
            ..settings()
        };
        assert_eq!(
            caps.check_encode(&planar),
            Err(Unsupported::PixelFormat(PixelFormat::Yuv420p))
        );
        let huge = EncoderSettings {
            frame: FrameSpec::new(PixelFormat::Nv12, 8_192, 4_320).unwrap(),
            ..settings()
        };
        let error = caps.check_encode(&huge).unwrap_err();
        assert_eq!(error.to_string(), "8192x4320 is larger than its 4096x4096");
        let main10 = EncoderSettings {
            profile: Some(CodecProfile::HevcMain10),
            ..settings()
        };
        assert_eq!(
            caps.check_encode(&main10),
            Err(Unsupported::Profile(CodecProfile::HevcMain10))
        );
        let cbr = EncoderSettings {
            rate_control: RateControl::Cbr {
                kbps: NonZeroU32::new(900).unwrap(),
            },
            ..settings()
        };
        assert_eq!(
            caps.check_encode(&cbr),
            Err(Unsupported::RateControl(RateControlMode::Cbr))
        );
        let mut many_b = settings();
        many_b.keyframes.b_frames = 7;
        assert_eq!(
            caps.check_encode(&many_b),
            Err(Unsupported::BFrames { asked: 7, max: 4 })
        );
    }

    #[test]
    fn decoders_are_checked_on_codec_format_and_size() {
        let decoder = Capabilities {
            codecs: [VideoCodec::Mpeg2].into(),
            pixel_formats: [PixelFormat::Yuv420p].into(),
            max_width: 1_920,
            max_height: 1_152,
            ..Capabilities::new("mpeg2", BackendKind::Native)
        };
        let frame = FrameSpec::new(PixelFormat::Yuv420p, 720, 480).unwrap();
        let dvd = VideoStreamSpec::new(VideoCodec::Mpeg2, frame, Rational::MILLISECONDS);
        assert_eq!(decoder.check_decode(&dvd), Ok(()));
        let avc = VideoStreamSpec::new(VideoCodec::H264, frame, Rational::MILLISECONDS);
        assert_eq!(
            decoder.check_decode(&avc),
            Err(Unsupported::Codec(VideoCodec::H264))
        );
        let four_two_two = VideoStreamSpec::new(
            VideoCodec::Mpeg2,
            frame.with_format(PixelFormat::Yuv422p),
            Rational::MILLISECONDS,
        );
        assert_eq!(
            decoder.check_decode(&four_two_two),
            Err(Unsupported::PixelFormat(PixelFormat::Yuv422p))
        );
        let empty = Capabilities::new("nothing", BackendKind::Quarantined);
        assert!(empty.check_decode(&dvd).is_err());
        assert_eq!(
            Unsupported::Unavailable("libnvidia-encode.so.1 not found".into()).to_string(),
            "unavailable: libnvidia-encode.so.1 not found"
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn capabilities_and_reasons_serde_round_trip() {
        let json = serde_json::to_string(&nvenc()).unwrap();
        assert!(json.contains(r#""KIND":"HARDWARE""#), "{json}");
        let back: Capabilities = serde_json::from_str(&json).unwrap();
        assert_eq!(back, nvenc());
        let reason = Unsupported::BFrames { asked: 7, max: 4 };
        let json = serde_json::to_string(&reason).unwrap();
        assert_eq!(json, r#"{"B_FRAMES":{"ASKED":7,"MAX":4}}"#);
        assert_eq!(serde_json::from_str::<Unsupported>(&json).unwrap(), reason);
    }
}
