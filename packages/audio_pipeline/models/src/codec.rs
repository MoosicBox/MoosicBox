//! Codecs, containers, output formats, and transcode delivery.

use alloc::{collections::BTreeMap, string::String};

use crate::spec::SampleFormat;

/// An audio codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum Codec {
    /// Uncompressed PCM in the given sample format.
    Pcm(SampleFormat),
    /// Free Lossless Audio Codec.
    Flac,
    /// MPEG-1/2 Audio Layer III.
    Mp3,
    /// Advanced Audio Coding (LC).
    Aac,
    /// Opus.
    Opus,
    /// Vorbis.
    Vorbis,
    /// Apple Lossless.
    Alac,
    /// A codec with no variant here (decodable when a decoder for it is registered).
    Other,
}

impl Codec {
    /// Whether the codec is lossless.
    #[must_use]
    pub const fn is_lossless(self) -> bool {
        matches!(self, Self::Pcm(_) | Self::Flac | Self::Alac)
    }

    /// The container this codec is delivered in unless asked otherwise.
    #[must_use]
    pub const fn default_container(self) -> Container {
        match self {
            Self::Pcm(_) => Container::Wav,
            Self::Flac => Container::Flac,
            Self::Mp3 => Container::Mp3,
            Self::Aac => Container::Adts,
            Self::Opus | Self::Vorbis => Container::Ogg,
            Self::Alac => Container::Mp4,
            Self::Other => Container::Raw,
        }
    }
}

/// A byte-level container (or raw elementary stream framing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum Container {
    /// Codec packets back to back with no framing.
    Raw,
    /// Ogg.
    Ogg,
    /// AAC Audio Data Transport Stream.
    Adts,
    /// ISO base media (MP4 / M4A).
    Mp4,
    /// Native FLAC stream.
    Flac,
    /// RIFF WAVE.
    Wav,
    /// MPEG audio frames (with optional ID3/Xing).
    Mp3,
}

/// How an encoder spends bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum RateControl {
    /// Every frame uses the same number of bits per second.
    ConstantBitrate {
        /// Bits per second.
        bits_per_second: u32,
    },
    /// Bits vary per frame around a target average.
    AverageBitrate {
        /// Bits per second.
        bits_per_second: u32,
    },
    /// Bits vary to hold a quality level.
    VariableQuality {
        /// Quality from 0 (smallest) to 100 (best); each encoder maps this onto its own scale.
        quality: u8,
    },
}

/// Encoder settings. Fields an encoder does not support are rejected when the encoder is
/// built, never silently ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct EncoderParams {
    /// Bit allocation; `None` for the encoder's default.
    pub rate_control: Option<RateControl>,
    /// Compression effort for lossless codecs (FLAC 0–8); `None` for the default.
    pub compression_level: Option<u8>,
    /// Encoder-specific settings by name.
    pub extras: BTreeMap<String, String>,
}

/// A complete output format: codec, container, and encoder settings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct OutputFormat {
    /// The codec.
    pub codec: Codec,
    /// The container.
    pub container: Container,
    /// Encoder settings.
    pub params: EncoderParams,
}

impl OutputFormat {
    /// `codec` in its default container with default settings.
    #[must_use]
    pub fn new(codec: Codec) -> Self {
        Self {
            codec,
            container: codec.default_container(),
            params: EncoderParams::default(),
        }
    }

    /// The HTTP `Content-Type` of a body in this format.
    #[must_use]
    pub const fn mime_type(&self) -> &'static str {
        match (self.container, self.codec) {
            (Container::Ogg, Codec::Opus) => "audio/ogg; codecs=opus",
            (Container::Ogg, Codec::Vorbis) => "audio/ogg; codecs=vorbis",
            (Container::Ogg, Codec::Flac) => "audio/ogg; codecs=flac",
            (Container::Ogg, _) => "audio/ogg",
            (Container::Adts, _) => "audio/aac",
            (Container::Mp4, _) => "audio/mp4",
            (Container::Flac, _) => "audio/flac",
            (Container::Wav, _) => "audio/wav",
            (Container::Mp3, _) | (Container::Raw, Codec::Mp3) => "audio/mpeg",
            (Container::Raw, _) => "application/octet-stream",
        }
    }
}

/// How a transcoded response is delivered and seeked (spec/audio-pipeline D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum TranscodeTier {
    /// No transcode: the source bytes, with exact ranges.
    Passthrough,
    /// Started at a requested time position; streamed without a known length.
    TimeSeek,
    /// A range-addressable profile: exact length and byte ranges.
    RangeAddressable,
    /// Served from a shared progressive run (exact once the run completes).
    SharedRun,
}

/// The size of a body, exact or estimated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct SizeEstimate {
    /// Bytes.
    pub bytes: u64,
    /// Whether `bytes` is the exact size rather than an estimate.
    pub exact: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn default_containers_and_mime_types() {
        assert_eq!(
            OutputFormat::new(Codec::Opus).mime_type(),
            "audio/ogg; codecs=opus"
        );
        assert_eq!(OutputFormat::new(Codec::Aac).mime_type(), "audio/aac");
        assert_eq!(OutputFormat::new(Codec::Mp3).mime_type(), "audio/mpeg");
        assert_eq!(OutputFormat::new(Codec::Flac).mime_type(), "audio/flac");
        assert_eq!(
            OutputFormat::new(Codec::Pcm(SampleFormat::S16)).mime_type(),
            "audio/wav"
        );
        assert_eq!(OutputFormat::new(Codec::Alac).mime_type(), "audio/mp4");
    }

    #[test]
    fn lossless_codecs() {
        assert!(Codec::Flac.is_lossless());
        assert!(Codec::Pcm(SampleFormat::S24).is_lossless());
        assert!(!Codec::Opus.is_lossless());
    }
}
