//! What a video encoder is asked for: codec, profile, rate control, keyframes, speed.

use core::{fmt, num::NonZeroU32};

use crate::{codec::VideoCodec, frame::FrameSpec, time::Rational};

/// The highest [`RateControl::ConstantQuality`] level (the H.264/HEVC quantiser scale).
pub const MAX_QUALITY_LEVEL: u8 = 51;

/// A codec profile: which coding tools a stream may use, and so which decoders play it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum CodecProfile {
    /// H.264 Constrained Baseline (`profile_idc` 66 with constraint set 1).
    H264ConstrainedBaseline,
    /// H.264 Main (77).
    H264Main,
    /// H.264 High (100), what every current browser plays.
    H264High,
    /// H.264 High 10 (110).
    H264High10,
    /// HEVC Main (1).
    HevcMain,
    /// HEVC Main 10 (2).
    HevcMain10,
    /// AV1 Main (0): 8 and 10-bit 4:2:0.
    Av1Main,
}

impl CodecProfile {
    /// The codec the profile belongs to.
    #[must_use]
    pub const fn codec(self) -> VideoCodec {
        match self {
            Self::H264ConstrainedBaseline | Self::H264Main | Self::H264High | Self::H264High10 => {
                VideoCodec::H264
            }
            Self::HevcMain | Self::HevcMain10 => VideoCodec::Hevc,
            Self::Av1Main => VideoCodec::Av1,
        }
    }

    /// The deepest samples the profile allows.
    #[must_use]
    pub const fn max_bit_depth(self) -> u8 {
        match self {
            Self::H264ConstrainedBaseline | Self::H264Main | Self::H264High | Self::HevcMain => 8,
            Self::H264High10 | Self::HevcMain10 | Self::Av1Main => 10,
        }
    }
}

/// Which family of rate control a [`RateControl`] is, for capability checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum RateControlMode {
    /// Constant quality.
    ConstantQuality,
    /// Variable bitrate.
    Vbr,
    /// Constant bitrate.
    Cbr,
}

/// How an encoder spends bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(
        rename_all = "SCREAMING_SNAKE_CASE",
        rename_all_fields = "SCREAMING_SNAKE_CASE"
    )
)]
pub enum RateControl {
    /// Constant quality at `level`, 0 (best) to [`MAX_QUALITY_LEVEL`] (worst) on the
    /// H.264/HEVC quantiser scale; backends with another scale (AV1) map onto theirs. With
    /// `max_kbps`, the bitrate is capped there (capped CRF), which a ladder rung needs so its
    /// advertised bandwidth holds.
    ConstantQuality {
        /// The quality level.
        level: u8,
        /// The cap in kbit/s, if any.
        max_kbps: Option<NonZeroU32>,
    },
    /// Variable bitrate averaging `target_kbps`, peaking at `max_kbps`.
    Vbr {
        /// The average in kbit/s.
        target_kbps: NonZeroU32,
        /// The peak in kbit/s.
        max_kbps: NonZeroU32,
    },
    /// Constant bitrate.
    Cbr {
        /// The rate in kbit/s.
        kbps: NonZeroU32,
    },
}

impl RateControl {
    /// The family of rate control.
    #[must_use]
    pub const fn mode(self) -> RateControlMode {
        match self {
            Self::ConstantQuality { .. } => RateControlMode::ConstantQuality,
            Self::Vbr { .. } => RateControlMode::Vbr,
            Self::Cbr { .. } => RateControlMode::Cbr,
        }
    }

    /// The most kbit/s the stream should reach, when bounded: what an HLS playlist
    /// advertises as `BANDWIDTH`.
    #[must_use]
    pub const fn peak_kbps(self) -> Option<NonZeroU32> {
        match self {
            Self::ConstantQuality { max_kbps, .. } => max_kbps,
            Self::Vbr { max_kbps, .. } => Some(max_kbps),
            Self::Cbr { kbps } => Some(kbps),
        }
    }
}

/// Where keyframes go.
///
/// For segmented output (architecture V5) GOPs are closed, scene cuts add no keyframes, and
/// the orchestrator forces a keyframe on the first frame of every segment through the
/// encoder's per-frame request; `max_interval` only bounds the gap between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct KeyframePolicy {
    /// The most frames from one keyframe to the next.
    pub max_interval: NonZeroU32,
    /// Whether no frame refers across a keyframe (IDR / closed GOP).
    pub closed_gop: bool,
    /// Whether the encoder may add keyframes at scene changes.
    pub scene_cut: bool,
    /// The most consecutive B-frames (0 for none).
    pub b_frames: u8,
}

impl KeyframePolicy {
    /// The policy for segments of `segment_seconds` at `frame_rate`: closed GOPs, no
    /// scene-cut keyframes, at most one segment between keyframes, and `b_frames` B-frames.
    #[must_use]
    pub fn for_segments(segment_seconds: Rational, frame_rate: Rational, b_frames: u8) -> Self {
        // frames per segment = seconds * fps, rounded up so a forced keyframe always lands
        // before the bound does.
        let num = u64::from(segment_seconds.num()) * u64::from(frame_rate.num());
        let den = u64::from(segment_seconds.den()) * u64::from(frame_rate.den());
        let frames = u32::try_from(num.div_ceil(den)).unwrap_or(u32::MAX);
        Self {
            max_interval: NonZeroU32::new(frames).unwrap_or(NonZeroU32::MIN),
            closed_gop: true,
            scene_cut: false,
            b_frames,
        }
    }
}

/// How much time an encoder may spend for compression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum EncoderSpeed {
    /// As fast as possible.
    Fastest,
    /// Faster than balanced.
    Fast,
    /// The backend's usual trade-off.
    #[default]
    Balanced,
    /// Slower, smaller.
    Slow,
    /// As small as possible.
    Slowest,
}

/// Everything an encoder is configured with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct EncoderSettings {
    /// The codec to produce.
    pub codec: VideoCodec,
    /// The frames it will be given (size, format, aspect, colour to signal).
    pub frame: FrameSpec,
    /// Frames per second.
    pub frame_rate: Rational,
    /// The time base of the packets it produces.
    pub time_base: Rational,
    /// The profile, or the backend's choice.
    pub profile: Option<CodecProfile>,
    /// The codec's level number (H.264 `level_idc` such as 41, HEVC `general_level_idc`,
    /// AV1 `seq_level_idx`), or the backend's choice.
    pub level: Option<u8>,
    /// How bits are spent.
    pub rate_control: RateControl,
    /// The decoder buffer (VBV/HRD) size in kbit, or the backend's choice.
    pub buffer_kbits: Option<NonZeroU32>,
    /// Where keyframes go.
    pub keyframes: KeyframePolicy,
    /// Speed against size.
    pub speed: EncoderSpeed,
}

impl EncoderSettings {
    /// Checks that the settings agree with themselves (independent of any backend).
    ///
    /// # Errors
    ///
    /// * [`InvalidSettings::NotADeliveryCodec`] if the codec is not one encoders produce
    /// * [`InvalidSettings::ProfileOfOtherCodec`] if the profile belongs to another codec
    /// * [`InvalidSettings::TooDeepForProfile`] if the frames are deeper than the profile
    ///   allows
    /// * [`InvalidSettings::QualityOutOfRange`] if a constant-quality level exceeds
    ///   [`MAX_QUALITY_LEVEL`]
    /// * [`InvalidSettings::PeakBelowTarget`] if a VBR peak is below its average
    pub const fn validate(&self) -> Result<(), InvalidSettings> {
        if !self.codec.is_delivery_codec() {
            return Err(InvalidSettings::NotADeliveryCodec(self.codec));
        }
        if let Some(profile) = self.profile {
            if !matches!(
                (profile.codec(), self.codec),
                (VideoCodec::H264, VideoCodec::H264)
                    | (VideoCodec::Hevc, VideoCodec::Hevc)
                    | (VideoCodec::Av1, VideoCodec::Av1)
            ) {
                return Err(InvalidSettings::ProfileOfOtherCodec {
                    profile,
                    codec: self.codec,
                });
            }
            if self.frame.format.bit_depth() > profile.max_bit_depth() {
                return Err(InvalidSettings::TooDeepForProfile {
                    profile,
                    bit_depth: self.frame.format.bit_depth(),
                });
            }
        }
        match self.rate_control {
            RateControl::ConstantQuality { level, .. } if level > MAX_QUALITY_LEVEL => {
                Err(InvalidSettings::QualityOutOfRange(level))
            }
            RateControl::Vbr {
                target_kbps,
                max_kbps,
            } if max_kbps.get() < target_kbps.get() => Err(InvalidSettings::PeakBelowTarget {
                target_kbps: target_kbps.get(),
                max_kbps: max_kbps.get(),
            }),
            _ => Ok(()),
        }
    }
}

/// Why [`EncoderSettings`] contradict themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(
        rename_all = "SCREAMING_SNAKE_CASE",
        rename_all_fields = "SCREAMING_SNAKE_CASE"
    )
)]
pub enum InvalidSettings {
    /// The codec is a source codec, not one to encode for delivery.
    NotADeliveryCodec(VideoCodec),
    /// The profile is of another codec.
    ProfileOfOtherCodec {
        /// The profile asked for.
        profile: CodecProfile,
        /// The codec asked for.
        codec: VideoCodec,
    },
    /// The frames are deeper than the profile allows.
    TooDeepForProfile {
        /// The profile asked for.
        profile: CodecProfile,
        /// The frames' bit depth.
        bit_depth: u8,
    },
    /// A constant-quality level above [`MAX_QUALITY_LEVEL`].
    QualityOutOfRange(u8),
    /// A VBR peak below its average.
    PeakBelowTarget {
        /// The average in kbit/s.
        target_kbps: u32,
        /// The peak in kbit/s.
        max_kbps: u32,
    },
}

impl fmt::Display for InvalidSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotADeliveryCodec(codec) => write!(f, "{codec} is not a codec to encode to"),
            Self::ProfileOfOtherCodec { profile, codec } => {
                write!(f, "profile {profile:?} is not a {codec} profile")
            }
            Self::TooDeepForProfile { profile, bit_depth } => {
                write!(
                    f,
                    "profile {profile:?} does not allow {bit_depth}-bit samples"
                )
            }
            Self::QualityOutOfRange(level) => {
                write!(f, "quality level {level} is above {MAX_QUALITY_LEVEL}")
            }
            Self::PeakBelowTarget {
                target_kbps,
                max_kbps,
            } => write!(
                f,
                "peak {max_kbps} kbit/s is below the average {target_kbps} kbit/s"
            ),
        }
    }
}

impl core::error::Error for InvalidSettings {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::PixelFormat;
    use pretty_assertions::assert_eq;

    fn kbps(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).unwrap()
    }

    fn ntsc_film() -> Rational {
        Rational::new(24_000, 1_001).unwrap()
    }

    fn settings() -> EncoderSettings {
        EncoderSettings {
            codec: VideoCodec::Hevc,
            frame: FrameSpec::new(PixelFormat::Nv12, 854, 480).unwrap(),
            frame_rate: ntsc_film(),
            time_base: ntsc_film().inverse(),
            profile: Some(CodecProfile::HevcMain),
            level: None,
            rate_control: RateControl::ConstantQuality {
                level: 26,
                max_kbps: Some(kbps(1_200)),
            },
            buffer_kbits: None,
            keyframes: KeyframePolicy::for_segments(Rational::new(6, 1).unwrap(), ntsc_film(), 3),
            speed: EncoderSpeed::default(),
        }
    }

    #[test]
    fn segment_keyframe_policy_bounds_one_segment() {
        let policy = settings().keyframes;
        assert_eq!(policy.max_interval.get(), 144); // 6 s * 23.976 = 143.86, rounded up
        assert!(policy.closed_gop);
        assert!(!policy.scene_cut);
        assert_eq!(policy.b_frames, 3);
        let pal = KeyframePolicy::for_segments(
            Rational::new(6, 1).unwrap(),
            Rational::new(25, 1).unwrap(),
            0,
        );
        assert_eq!(pal.max_interval.get(), 150);
    }

    #[test]
    fn consistent_settings_validate() {
        assert_eq!(settings().validate(), Ok(()));
        let no_profile = EncoderSettings {
            profile: None,
            ..settings()
        };
        assert_eq!(no_profile.validate(), Ok(()));
    }

    #[test]
    fn contradictions_are_named() {
        let source = EncoderSettings {
            codec: VideoCodec::Mpeg2,
            profile: None,
            ..settings()
        };
        assert_eq!(
            source.validate(),
            Err(InvalidSettings::NotADeliveryCodec(VideoCodec::Mpeg2))
        );
        let other = EncoderSettings {
            profile: Some(CodecProfile::H264High),
            ..settings()
        };
        assert_eq!(
            other.validate(),
            Err(InvalidSettings::ProfileOfOtherCodec {
                profile: CodecProfile::H264High,
                codec: VideoCodec::Hevc,
            })
        );
        let deep = EncoderSettings {
            frame: settings().frame.with_format(PixelFormat::P010),
            ..settings()
        };
        assert_eq!(
            deep.validate(),
            Err(InvalidSettings::TooDeepForProfile {
                profile: CodecProfile::HevcMain,
                bit_depth: 10,
            })
        );
        let ten = EncoderSettings {
            profile: Some(CodecProfile::HevcMain10),
            ..deep
        };
        assert_eq!(ten.validate(), Ok(()));
        let blurry = EncoderSettings {
            rate_control: RateControl::ConstantQuality {
                level: 52,
                max_kbps: None,
            },
            ..settings()
        };
        assert_eq!(
            blurry.validate(),
            Err(InvalidSettings::QualityOutOfRange(52))
        );
        let inverted = EncoderSettings {
            rate_control: RateControl::Vbr {
                target_kbps: kbps(2_000),
                max_kbps: kbps(1_000),
            },
            ..settings()
        };
        let error = inverted.validate().unwrap_err();
        assert_eq!(
            error.to_string(),
            "peak 1000 kbit/s is below the average 2000 kbit/s"
        );
    }

    #[test]
    fn rate_control_reports_its_peak() {
        assert_eq!(settings().rate_control.peak_kbps(), Some(kbps(1_200)));
        assert_eq!(
            settings().rate_control.mode(),
            RateControlMode::ConstantQuality
        );
        let uncapped = RateControl::ConstantQuality {
            level: 23,
            max_kbps: None,
        };
        assert_eq!(uncapped.peak_kbps(), None);
        assert_eq!(
            RateControl::Cbr { kbps: kbps(800) }.peak_kbps(),
            Some(kbps(800))
        );
        assert_eq!(
            RateControl::Cbr { kbps: kbps(800) }.mode(),
            RateControlMode::Cbr
        );
    }

    #[test]
    fn profiles_know_codec_and_depth() {
        assert_eq!(CodecProfile::Av1Main.codec(), VideoCodec::Av1);
        assert_eq!(CodecProfile::H264High.max_bit_depth(), 8);
        assert_eq!(CodecProfile::H264High10.max_bit_depth(), 10);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn settings_serde_round_trips() {
        let json = serde_json::to_string(&settings()).unwrap();
        assert!(
            json.contains(r#""RATE_CONTROL":{"CONSTANT_QUALITY":{"LEVEL":26,"MAX_KBPS":1200}}"#),
            "{json}"
        );
        let back: EncoderSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, settings());
    }
}
