//! Video codecs, their decoder configuration, and the description of a video stream.

use alloc::vec::Vec;

use crate::{frame::FrameSpec, time::Rational};

/// A video coding format the pipeline can name. Whether any backend decodes or encodes it is
/// a matter of [`crate::Capabilities`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum VideoCodec {
    /// MPEG-1 and MPEG-2 video (H.262): DVDs, some Blu-rays.
    Mpeg2,
    /// H.264 / AVC: Blu-rays, and the universal delivery fallback.
    H264,
    /// H.265 / HEVC.
    Hevc,
    /// AV1.
    Av1,
    /// SMPTE 421M / VC-1: some Blu-rays.
    Vc1,
}

impl VideoCodec {
    /// A short lowercase name (`mpeg2`, `h264`, `hevc`, `av1`, `vc1`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Mpeg2 => "mpeg2",
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
            Self::Vc1 => "vc1",
        }
    }

    /// The codec a Matroska `CodecID` names, or `None` for any other.
    #[must_use]
    pub fn from_matroska_id(id: &str) -> Option<Self> {
        Some(match id {
            "V_MPEG1" | "V_MPEG2" => Self::Mpeg2,
            "V_MPEG4/ISO/AVC" => Self::H264,
            "V_MPEGH/ISO/HEVC" => Self::Hevc,
            "V_AV1" => Self::Av1,
            "V_MS/VFW/FOURCC" | "V_VC1" => Self::Vc1,
            _ => return None,
        })
    }

    /// Whether streams of this codec can go into fragmented MP4 for HLS (the delivery codecs).
    #[must_use]
    pub const fn is_delivery_codec(self) -> bool {
        matches!(self, Self::H264 | Self::Hevc | Self::Av1)
    }
}

impl core::fmt::Display for VideoCodec {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.name())
    }
}

/// Out-of-band decoder configuration, in the form the containers store it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum CodecConfig {
    /// The MPEG-2 sequence header (and extension), as Matroska's `CodecPrivate` holds it.
    Mpeg2SequenceHeader(Vec<u8>),
    /// An `AVCDecoderConfigurationRecord` (`avcC`).
    Avc(Vec<u8>),
    /// An `HEVCDecoderConfigurationRecord` (`hvcC`).
    Hevc(Vec<u8>),
    /// An `AV1CodecConfigurationRecord` (`av1C`).
    Av1(Vec<u8>),
    /// VC-1 sequence data (a `BITMAPINFOHEADER` extension or the raw sequence header).
    Vc1(Vec<u8>),
}

impl CodecConfig {
    /// The codec this configuration is for.
    #[must_use]
    pub const fn codec(&self) -> VideoCodec {
        match self {
            Self::Mpeg2SequenceHeader(_) => VideoCodec::Mpeg2,
            Self::Avc(_) => VideoCodec::H264,
            Self::Hevc(_) => VideoCodec::Hevc,
            Self::Av1(_) => VideoCodec::Av1,
            Self::Vc1(_) => VideoCodec::Vc1,
        }
    }

    /// The configuration bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Mpeg2SequenceHeader(bytes)
            | Self::Avc(bytes)
            | Self::Hevc(bytes)
            | Self::Av1(bytes)
            | Self::Vc1(bytes) => bytes,
        }
    }

    /// The configuration for `codec` holding `bytes`.
    #[must_use]
    pub const fn new(codec: VideoCodec, bytes: Vec<u8>) -> Self {
        match codec {
            VideoCodec::Mpeg2 => Self::Mpeg2SequenceHeader(bytes),
            VideoCodec::H264 => Self::Avc(bytes),
            VideoCodec::Hevc => Self::Hevc(bytes),
            VideoCodec::Av1 => Self::Av1(bytes),
            VideoCodec::Vc1 => Self::Vc1(bytes),
        }
    }
}

/// A video stream: its codec, frames, timing, and decoder configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct VideoStreamSpec {
    /// The codec.
    pub codec: VideoCodec,
    /// The decoded frames' shape.
    pub frame: FrameSpec,
    /// Frames per second when constant (`30000/1001`), `None` when variable or unknown.
    pub frame_rate: Option<Rational>,
    /// The time base packet timestamps are in.
    pub time_base: Rational,
    /// Out-of-band decoder configuration, when the container carries one.
    pub config: Option<CodecConfig>,
}

impl VideoStreamSpec {
    /// A stream of `codec` with frames `frame` and timestamps in `time_base`, with no known
    /// frame rate or configuration.
    #[must_use]
    pub const fn new(codec: VideoCodec, frame: FrameSpec, time_base: Rational) -> Self {
        Self {
            codec,
            frame,
            frame_rate: None,
            time_base,
            config: None,
        }
    }

    /// The same stream with constant frame rate `frame_rate`.
    #[must_use]
    pub const fn with_frame_rate(mut self, frame_rate: Rational) -> Self {
        self.frame_rate = Some(frame_rate);
        self
    }

    /// The same stream with configuration `config`.
    ///
    /// The configuration's codec should match [`Self::codec`];
    /// [`Self::config_matches_codec`] checks it.
    #[must_use]
    pub fn with_config(mut self, config: CodecConfig) -> Self {
        self.config = Some(config);
        self
    }

    /// Whether the configuration, if any, is for this stream's codec.
    #[must_use]
    pub fn config_matches_codec(&self) -> bool {
        self.config
            .as_ref()
            .is_none_or(|config| config.codec() == self.codec)
    }
}

#[cfg(feature = "media-models")]
impl From<VideoCodec> for moosicbox_media_models::VideoCodec {
    /// The catalog's name for the codec; MPEG-2 and VC-1, which it does not list, are
    /// `Unknown`.
    fn from(codec: VideoCodec) -> Self {
        match codec {
            VideoCodec::H264 => Self::H264,
            VideoCodec::Hevc => Self::H265,
            VideoCodec::Av1 => Self::Av1,
            VideoCodec::Mpeg2 | VideoCodec::Vc1 => Self::Unknown,
        }
    }
}

#[cfg(feature = "media-models")]
impl TryFrom<moosicbox_media_models::VideoCodec> for VideoCodec {
    type Error = moosicbox_media_models::VideoCodec;

    /// The pipeline codec for a catalog codec.
    ///
    /// # Errors
    ///
    /// * The catalog codec itself, when the pipeline has no such codec (VP8, VP9, unknown)
    fn try_from(codec: moosicbox_media_models::VideoCodec) -> Result<Self, Self::Error> {
        use moosicbox_media_models::VideoCodec as Catalog;
        match codec {
            Catalog::H264 => Ok(Self::H264),
            Catalog::H265 => Ok(Self::Hevc),
            Catalog::Av1 => Ok(Self::Av1),
            Catalog::Vp8 | Catalog::Vp9 | Catalog::Unknown => Err(codec),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::PixelFormat;
    use pretty_assertions::assert_eq;

    fn dvd_frame() -> FrameSpec {
        FrameSpec::new(PixelFormat::Yuv420p, 720, 480).unwrap()
    }

    #[test]
    fn matroska_ids_name_codecs() {
        assert_eq!(
            VideoCodec::from_matroska_id("V_MPEG2"),
            Some(VideoCodec::Mpeg2)
        );
        assert_eq!(
            VideoCodec::from_matroska_id("V_MPEG4/ISO/AVC"),
            Some(VideoCodec::H264)
        );
        assert_eq!(
            VideoCodec::from_matroska_id("V_MPEGH/ISO/HEVC"),
            Some(VideoCodec::Hevc)
        );
        assert_eq!(VideoCodec::from_matroska_id("V_AV1"), Some(VideoCodec::Av1));
        assert_eq!(
            VideoCodec::from_matroska_id("V_MS/VFW/FOURCC"),
            Some(VideoCodec::Vc1)
        );
        assert_eq!(VideoCodec::from_matroska_id("V_VP9"), None);
        assert_eq!(VideoCodec::Hevc.to_string(), "hevc");
        assert!(VideoCodec::Av1.is_delivery_codec());
        assert!(!VideoCodec::Mpeg2.is_delivery_codec());
    }

    #[test]
    fn configs_know_their_codec() {
        for codec in [
            VideoCodec::Mpeg2,
            VideoCodec::H264,
            VideoCodec::Hevc,
            VideoCodec::Av1,
            VideoCodec::Vc1,
        ] {
            let config = CodecConfig::new(codec, alloc::vec![1, 2, 3]);
            assert_eq!(config.codec(), codec);
            assert_eq!(config.bytes(), &[1, 2, 3]);
        }
    }

    #[test]
    fn streams_check_their_config() {
        let stream = VideoStreamSpec::new(VideoCodec::Mpeg2, dvd_frame(), Rational::MILLISECONDS)
            .with_frame_rate(Rational::new(30_000, 1_001).unwrap());
        assert!(stream.config_matches_codec());
        let right = stream
            .clone()
            .with_config(CodecConfig::Mpeg2SequenceHeader(alloc::vec![0, 0, 1, 0xB3]));
        assert!(right.config_matches_codec());
        let wrong = stream.with_config(CodecConfig::Avc(alloc::vec![1]));
        assert!(!wrong.config_matches_codec());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn stream_serde_round_trips() {
        let stream = VideoStreamSpec::new(VideoCodec::H264, dvd_frame(), Rational::MPEG_CLOCK)
            .with_config(CodecConfig::Avc(alloc::vec![1, 100, 0, 31]));
        let json = serde_json::to_string(&stream).unwrap();
        assert!(json.contains(r#""CODEC":"H264""#), "{json}");
        assert!(json.contains(r#""CONFIG":{"AVC":[1,100,0,31]}"#), "{json}");
        let back: VideoStreamSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(back, stream);
    }

    #[cfg(feature = "media-models")]
    #[test]
    fn catalog_codecs_convert() {
        use moosicbox_media_models::VideoCodec as Catalog;
        assert_eq!(Catalog::from(VideoCodec::Hevc), Catalog::H265);
        assert_eq!(Catalog::from(VideoCodec::Mpeg2), Catalog::Unknown);
        assert_eq!(VideoCodec::try_from(Catalog::Av1), Ok(VideoCodec::Av1));
        assert_eq!(VideoCodec::try_from(Catalog::Vp9), Err(Catalog::Vp9));
    }
}
