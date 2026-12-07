//! Container-aware stream descriptions.
//!
//! A source is a container ([`ContainerFormat`]) holding an audio stream
//! ([`AudioStreamInfo`]), a video stream ([`VideoStreamInfo`]), or both: Opus in `WebM`, AAC
//! in MP4 with H.264 video, FLAC in a FLAC file. [`StreamFormat`] says which, so file
//! serving can pick a content type, the demuxer a probe hint, and the downloader a file
//! extension. `AudioFormat` stays what the player asks the server to *produce*.

use moosicbox_music_models::{AudioFormat, PlaybackQuality};
use serde::{Deserialize, Serialize};
use strum_macros::{AsRefStr, EnumString};

/// The container a stream comes in.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    EnumString,
    AsRefStr,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ContainerFormat {
    /// A native FLAC file.
    Flac,
    /// An MPEG audio (MP3) file.
    Mp3,
    /// Ogg, holding Opus, Vorbis, or FLAC.
    Ogg,
    /// ISO base media (MP4, M4A), plain or fragmented.
    Mp4,
    /// `WebM`, the Matroska profile `YouTube` serves Opus and VP9 in.
    #[serde(rename = "WEBM")]
    #[strum(serialize = "WEBM")]
    WebM,
    /// Matroska other than `WebM`.
    Matroska,
    /// An MPEG transport stream.
    MpegTs,
    /// Raw AAC in ADTS frames.
    Adts,
    /// A RIFF WAVE file.
    Wav,
    /// Not known.
    #[default]
    Unknown,
}

impl std::fmt::Display for ContainerFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

impl ContainerFormat {
    /// Every container, `Unknown` last.
    pub const ALL: [Self; 10] = [
        Self::Flac,
        Self::Mp3,
        Self::Ogg,
        Self::Mp4,
        Self::WebM,
        Self::Matroska,
        Self::MpegTs,
        Self::Adts,
        Self::Wav,
        Self::Unknown,
    ];

    /// The container a file extension (with or without the dot, any case) names.
    ///
    /// Replaces `from_extension_to_audio_format` for describing sources: `opus` is Ogg,
    /// `m4a` and `mp4` are MP4, `webm`/`weba` are `WebM`, `mkv`/`mka` are Matroska.
    #[must_use]
    pub fn from_extension(extension: &str) -> Option<Self> {
        let extension = extension.trim_start_matches('.').to_ascii_lowercase();
        Some(match extension.as_str() {
            "flac" => Self::Flac,
            "mp3" => Self::Mp3,
            "ogg" | "oga" | "ogv" | "opus" => Self::Ogg,
            "mp4" | "m4a" | "m4b" | "m4v" | "mov" => Self::Mp4,
            "webm" | "weba" => Self::WebM,
            "mkv" | "mka" => Self::Matroska,
            "ts" | "m2ts" | "mts" => Self::MpegTs,
            "aac" | "adts" => Self::Adts,
            "wav" | "wave" => Self::Wav,
            _ => return None,
        })
    }

    /// The container a MIME type (`type/subtype`, parameters ignored, any case) names.
    #[must_use]
    pub fn from_mime(mime: &str) -> Option<Self> {
        let essence = mime_essence(mime);
        Some(match essence.as_str() {
            "audio/flac" | "audio/x-flac" => Self::Flac,
            "audio/mpeg" | "audio/mp3" | "audio/x-mp3" | "audio/mpeg3" => Self::Mp3,
            "audio/ogg" | "application/ogg" | "audio/opus" | "audio/vorbis" | "video/ogg" => {
                Self::Ogg
            }
            "audio/mp4" | "video/mp4" | "audio/x-m4a" | "audio/m4a" | "video/quicktime" => {
                Self::Mp4
            }
            "audio/webm" | "video/webm" => Self::WebM,
            "audio/x-matroska" | "video/x-matroska" | "audio/matroska" | "video/matroska" => {
                Self::Matroska
            }
            "video/mp2t" | "audio/mp2t" => Self::MpegTs,
            "audio/aac" | "audio/aacp" | "audio/x-aac" => Self::Adts,
            "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => Self::Wav,
            _ => return None,
        })
    }

    /// The registered MIME type of this container holding only audio.
    #[must_use]
    pub const fn audio_mime(self) -> Option<&'static str> {
        Some(match self {
            Self::Flac => "audio/flac",
            Self::Mp3 => "audio/mpeg",
            Self::Ogg => "audio/ogg",
            Self::Mp4 => "audio/mp4",
            Self::WebM => "audio/webm",
            Self::Matroska => "audio/x-matroska",
            Self::MpegTs => "video/mp2t",
            Self::Adts => "audio/aac",
            Self::Wav => "audio/wav",
            Self::Unknown => return None,
        })
    }

    /// The MIME type of this container holding video, for containers that can.
    #[must_use]
    pub const fn video_mime(self) -> Option<&'static str> {
        Some(match self {
            Self::Ogg => "video/ogg",
            Self::Mp4 => "video/mp4",
            Self::WebM => "video/webm",
            Self::Matroska => "video/x-matroska",
            Self::MpegTs => "video/mp2t",
            Self::Flac | Self::Mp3 | Self::Adts | Self::Wav | Self::Unknown => return None,
        })
    }

    /// Whether this container can hold video.
    #[must_use]
    pub const fn can_hold_video(self) -> bool {
        self.video_mime().is_some()
    }

    /// The container `MoosicBox`'s encoders write `format` in: ADTS for AAC (a transcode is a
    /// stream, with no MP4 index to write up front), Ogg for Opus, and the format's own
    /// container for FLAC and MP3. `None` for `AudioFormat::Source` and formats this build
    /// doesn't have.
    #[must_use]
    pub fn of_encoded(format: AudioFormat) -> Option<Self> {
        Some(match format.as_ref() {
            "AAC" => Self::Adts,
            "FLAC" => Self::Flac,
            "MP3" => Self::Mp3,
            "OPUS" => Self::Ogg,
            _ => return None,
        })
    }

    /// The file extension that names this container, for a demuxer's probe hint: `flac`,
    /// `mp3`, `ogg`, `m4a`, `webm`, `mka`, `ts`, `aac`, or `wav`. `None` when unknown.
    #[must_use]
    pub fn extension(self) -> Option<&'static str> {
        StreamFormat::audio(self, AudioCodec::Unknown).extension()
    }

    /// The audio codec a container of this kind always holds, if there is only one.
    #[must_use]
    pub const fn implied_audio_codec(self) -> Option<AudioCodec> {
        match self {
            Self::Flac => Some(AudioCodec::Flac),
            Self::Mp3 => Some(AudioCodec::Mp3),
            Self::Adts => Some(AudioCodec::Aac),
            Self::Wav => Some(AudioCodec::Pcm),
            Self::Ogg | Self::Mp4 | Self::WebM | Self::Matroska | Self::MpegTs | Self::Unknown => {
                None
            }
        }
    }
}

/// The lowercase `type/subtype` of a MIME type, without parameters.
fn mime_essence(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// The `codecs` parameter of a MIME type (RFC 6381), split into its codec strings.
fn mime_codecs(mime: &str) -> Vec<String> {
    mime.split(';')
        .skip(1)
        .filter_map(|parameter| {
            let (name, value) = parameter.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("codecs")
                .then(|| value.trim().trim_matches('"').to_string())
        })
        .flat_map(|codecs| {
            codecs
                .split(',')
                .map(|codec| codec.trim().to_string())
                .filter(|codec| !codec.is_empty())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// An audio codec.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    EnumString,
    AsRefStr,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AudioCodec {
    /// AAC (any profile).
    Aac,
    /// FLAC.
    Flac,
    /// MPEG-1/2 Layer III.
    Mp3,
    /// Opus.
    Opus,
    /// Vorbis.
    Vorbis,
    /// Apple Lossless.
    Alac,
    /// Uncompressed PCM.
    Pcm,
    /// Not known.
    #[default]
    Unknown,
}

impl std::fmt::Display for AudioCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

impl AudioCodec {
    /// The codec an RFC 6381 codec string (a MIME `codecs` entry, any case) names:
    /// `opus`, `mp4a.40.2` (AAC), `mp4a.69`/`mp4a.6b`/`mp4a.40.34` (MP3), `flac`,
    /// `vorbis`, `alac`, `mp3`, `aac`.
    #[must_use]
    pub fn from_codec_string(codec: &str) -> Option<Self> {
        let codec = codec.trim().to_ascii_lowercase();
        Some(match codec.as_str() {
            "opus" => Self::Opus,
            "flac" => Self::Flac,
            "vorbis" => Self::Vorbis,
            "alac" => Self::Alac,
            "mp3" | "mp4a.69" | "mp4a.6b" | "mp4a.40.34" => Self::Mp3,
            "aac" => Self::Aac,
            "pcm" | "lpcm" | "1" => Self::Pcm,
            _ if codec.starts_with("mp4a.") => Self::Aac,
            _ => return None,
        })
    }
}

/// A video codec.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    EnumString,
    AsRefStr,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum VideoCodec {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    H265,
    /// VP8.
    Vp8,
    /// VP9.
    Vp9,
    /// AV1.
    Av1,
    /// Not known.
    #[default]
    Unknown,
}

impl std::fmt::Display for VideoCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

impl VideoCodec {
    /// The codec an RFC 6381 codec string (any case) names: `avc1.*`/`avc3.*` (H.264),
    /// `hev1.*`/`hvc1.*` (H.265), `vp8`, `vp9`/`vp09.*`, `av01.*`.
    #[must_use]
    pub fn from_codec_string(codec: &str) -> Option<Self> {
        let codec = codec.trim().to_ascii_lowercase();
        let family = codec.split('.').next().unwrap_or_default();
        Some(match family {
            "avc1" | "avc3" | "h264" => Self::H264,
            "hev1" | "hvc1" | "h265" | "hevc" => Self::H265,
            "vp8" | "vp08" => Self::Vp8,
            "vp9" | "vp09" => Self::Vp9,
            "av01" | "av1" => Self::Av1,
            _ => return None,
        })
    }
}

/// The audio stream of a source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AudioStreamInfo {
    /// Its codec.
    pub codec: AudioCodec,
    /// Its sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// How many channels it has.
    pub channels: Option<u8>,
    /// Its bit depth, for formats that have one.
    pub bit_depth: Option<u8>,
    /// Its bitrate in bits per second.
    pub bitrate: Option<u32>,
}

impl AudioStreamInfo {
    /// An audio stream in `codec`, its other properties unknown.
    #[must_use]
    pub const fn new(codec: AudioCodec) -> Self {
        Self {
            codec,
            sample_rate: None,
            channels: None,
            bit_depth: None,
            bitrate: None,
        }
    }
}

/// The video stream of a source. Players don't use it yet: they play the audio.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct VideoStreamInfo {
    /// Its codec.
    pub codec: VideoCodec,
    /// Its width in pixels.
    pub width: Option<u32>,
    /// Its height in pixels.
    pub height: Option<u32>,
    /// Its frame rate.
    pub fps: Option<f64>,
    /// Its bitrate in bits per second.
    pub bitrate: Option<u32>,
}

impl VideoStreamInfo {
    /// A video stream in `codec`, its other properties unknown.
    #[must_use]
    pub const fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            width: None,
            height: None,
            fps: None,
            bitrate: None,
        }
    }
}

/// What a source is: a container, and the audio and video streams in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct StreamFormat {
    /// The container.
    pub container: ContainerFormat,
    /// The audio stream, if there is one.
    pub audio: Option<AudioStreamInfo>,
    /// The video stream, if there is one.
    pub video: Option<VideoStreamInfo>,
}

impl StreamFormat {
    /// Audio in `codec` in a `container`, with no video.
    #[must_use]
    pub const fn audio(container: ContainerFormat, codec: AudioCodec) -> Self {
        Self {
            container,
            audio: Some(AudioStreamInfo::new(codec)),
            video: None,
        }
    }

    /// Audio in an unknown codec and container, for the decoder to probe: what a source
    /// is when nothing says what it holds.
    #[must_use]
    pub const fn unknown_audio() -> Self {
        Self::audio(ContainerFormat::Unknown, AudioCodec::Unknown)
    }

    /// This format with a video stream.
    #[must_use]
    pub const fn with_video(mut self, video: VideoStreamInfo) -> Self {
        self.video = Some(video);
        self
    }

    /// This format with its audio stream's properties.
    #[must_use]
    pub const fn with_audio(mut self, audio: AudioStreamInfo) -> Self {
        self.audio = Some(audio);
        self
    }

    /// Whether the source has a video stream.
    #[must_use]
    pub const fn has_video(&self) -> bool {
        self.video.is_some()
    }

    /// The audio codec, if the source has audio.
    #[must_use]
    pub fn audio_codec(&self) -> Option<AudioCodec> {
        self.audio.map(|audio| audio.codec)
    }

    /// What a file with this extension (any case, with or without the dot) holds, as far
    /// as the extension tells: its container and, where the container implies it or the
    /// extension names it (`opus`, `m4a`/`mp4` as AAC), its audio codec. Video can't be
    /// told from an extension, so it is `None`.
    #[must_use]
    pub fn from_extension(extension: &str) -> Option<Self> {
        let container = ContainerFormat::from_extension(extension)?;
        let extension = extension.trim_start_matches('.').to_ascii_lowercase();
        let codec = container
            .implied_audio_codec()
            .or(match extension.as_str() {
                "opus" => Some(AudioCodec::Opus),
                "m4a" | "mp4" | "m4b" => Some(AudioCodec::Aac),
                _ => None,
            })
            .unwrap_or_default();
        Some(Self::audio(container, codec))
    }

    /// What a MIME type describes, including its RFC 6381 `codecs` parameter:
    /// `audio/webm; codecs="opus"` is Opus in `WebM`, `video/mp4; codecs="avc1.4d401e,
    /// mp4a.40.2"` is H.264 and AAC in MP4.
    ///
    /// Without codecs, an `audio/*` type has an audio stream in the container's implied
    /// codec (or [`AudioCodec::Unknown`]) and a `video/*` type a video stream of
    /// [`VideoCodec::Unknown`] and no known audio. With codecs, the first audio and the
    /// first video codec are the streams, and an `audio/*` type whose codecs are all
    /// unrecognized has an unknown audio stream.
    #[must_use]
    pub fn from_mime(mime: &str) -> Option<Self> {
        let container = ContainerFormat::from_mime(mime)?;
        let is_video = mime_essence(mime).starts_with("video/");
        let codecs = mime_codecs(mime);
        let mut format = Self {
            container,
            audio: None,
            video: None,
        };
        for codec in &codecs {
            if format.video.is_none()
                && let Some(codec) = VideoCodec::from_codec_string(codec)
            {
                format.video = Some(VideoStreamInfo::new(codec));
            } else if format.audio.is_none()
                && let Some(codec) = AudioCodec::from_codec_string(codec)
            {
                format.audio = Some(AudioStreamInfo::new(codec));
            }
        }
        if codecs.is_empty() && is_video {
            format.video = Some(VideoStreamInfo::new(VideoCodec::Unknown));
        } else if !is_video && format.audio.is_none() {
            format.audio = Some(AudioStreamInfo::new(
                container.implied_audio_codec().unwrap_or_default(),
            ));
        }
        Some(format)
    }

    /// The HTTP content type to serve this source as: the container's video type when it
    /// has video, its audio type otherwise.
    #[must_use]
    pub const fn content_type(&self) -> Option<&'static str> {
        if self.has_video()
            && let Some(mime) = self.container.video_mime()
        {
            return Some(mime);
        }
        self.container.audio_mime()
    }

    /// The file extension to save this source with: `m4a` for audio-only MP4 and `mp4`
    /// with video, `opus` for Opus in Ogg and `ogg` otherwise, `mka`/`mkv` for Matroska,
    /// `webm` for `WebM` either way. `None` for an unknown container.
    #[must_use]
    pub fn extension(&self) -> Option<&'static str> {
        Some(match self.container {
            ContainerFormat::Flac => "flac",
            ContainerFormat::Mp3 => "mp3",
            ContainerFormat::Ogg if self.has_video() => "ogv",
            ContainerFormat::Ogg if self.audio_codec() == Some(AudioCodec::Opus) => "opus",
            ContainerFormat::Ogg => "ogg",
            ContainerFormat::Mp4 if self.has_video() => "mp4",
            ContainerFormat::Mp4 => "m4a",
            ContainerFormat::WebM => "webm",
            ContainerFormat::Matroska if self.has_video() => "mkv",
            ContainerFormat::Matroska => "mka",
            ContainerFormat::MpegTs => "ts",
            ContainerFormat::Adts => "aac",
            ContainerFormat::Wav => "wav",
            ContainerFormat::Unknown => return None,
        })
    }

    /// The `AudioFormat` a source in this format already is, so a request for that output
    /// can be served without transcoding: FLAC in FLAC, MP3, Opus in Ogg, AAC in MP4.
    /// `None` for anything else (Opus in `WebM` is not an `AudioFormat::Opus` file), for
    /// any source with video, and for formats this build's `AudioFormat` doesn't have.
    ///
    /// The mapping goes through `AudioFormat`'s names, so it holds whichever format
    /// features the music models were built with, whatever this crate's features are.
    #[must_use]
    pub fn as_audio_format(&self) -> Option<AudioFormat> {
        if self.has_video() {
            return None;
        }
        let name = match (self.container, self.audio_codec()?) {
            (ContainerFormat::Flac, AudioCodec::Flac) => "FLAC",
            (ContainerFormat::Mp3, AudioCodec::Mp3) => "MP3",
            (ContainerFormat::Ogg, AudioCodec::Opus) => "OPUS",
            (ContainerFormat::Mp4, AudioCodec::Aac) => "AAC",
            _ => return None,
        };
        name.parse().ok()
    }

    /// The `AudioFormat` with this source's audio codec, whatever its container: what
    /// serving the source "in its own format" through a transcode produces (Opus in
    /// `WebM` becomes an Ogg Opus file). `None` when the codec has no `AudioFormat` in this
    /// build, or the source has no audio.
    #[must_use]
    pub fn nearest_audio_format(&self) -> Option<AudioFormat> {
        let name = match self.audio_codec()? {
            AudioCodec::Flac => "FLAC",
            AudioCodec::Mp3 => "MP3",
            AudioCodec::Opus => "OPUS",
            AudioCodec::Aac => "AAC",
            AudioCodec::Vorbis | AudioCodec::Alac | AudioCodec::Pcm | AudioCodec::Unknown => {
                return None;
            }
        };
        name.parse().ok()
    }

    /// A short label of what the source is, for display and provenance headers: its
    /// `AudioFormat` name when it has one (`FLAC`), else its audio codec (`OPUS`, `VORBIS`),
    /// else `SOURCE`.
    #[must_use]
    pub fn label(&self) -> String {
        self.as_audio_format()
            .or_else(|| self.nearest_audio_format())
            .map(|format| format.to_string())
            .or_else(|| {
                self.audio_codec()
                    .filter(|codec| *codec != AudioCodec::Unknown)
                    .map(|codec| codec.to_string())
            })
            .unwrap_or_else(|| "SOURCE".to_string())
    }

    /// Whether a source in this format is served as it is at `quality`: the source format
    /// was asked for, or the `AudioFormat` this source already is, with no bitrate to
    /// encode at (see `PlaybackQuality::passes_through`).
    #[must_use]
    pub fn passes_through(&self, quality: &PlaybackQuality) -> bool {
        quality.passes_through(self.as_audio_format().unwrap_or(AudioFormat::Source))
    }

    /// The source format a file in `format` has: the inverse of
    /// [`StreamFormat::as_audio_format`]. `None` for `AudioFormat::Source`, which names no
    /// format.
    #[must_use]
    pub fn from_audio_format(format: AudioFormat) -> Option<Self> {
        Some(match format.as_ref() {
            "FLAC" => Self::audio(ContainerFormat::Flac, AudioCodec::Flac),
            "MP3" => Self::audio(ContainerFormat::Mp3, AudioCodec::Mp3),
            "OPUS" => Self::audio(ContainerFormat::Ogg, AudioCodec::Opus),
            "AAC" => Self::audio(ContainerFormat::Mp4, AudioCodec::Aac),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test_log::test]
    fn extensions_name_containers() {
        for (extensions, container) in [
            (&["flac", ".FLAC"][..], ContainerFormat::Flac),
            (&["mp3", "MP3"], ContainerFormat::Mp3),
            (
                &["ogg", "oga", "ogv", "opus", ".Opus"],
                ContainerFormat::Ogg,
            ),
            (&["mp4", "m4a", "m4b", "m4v", "mov"], ContainerFormat::Mp4),
            (&["webm", "weba", "WebM"], ContainerFormat::WebM),
            (&["mkv", "mka"], ContainerFormat::Matroska),
            (&["ts", "m2ts", "mts"], ContainerFormat::MpegTs),
            (&["aac", "adts"], ContainerFormat::Adts),
            (&["wav", "wave"], ContainerFormat::Wav),
        ] {
            for extension in extensions {
                assert_eq!(
                    ContainerFormat::from_extension(extension),
                    Some(container),
                    "{extension}"
                );
            }
        }
        for unknown in ["", ".", "txt", "jpg", "m3u8", "mpd", "flacc"] {
            assert_eq!(ContainerFormat::from_extension(unknown), None, "{unknown}");
        }
    }

    #[test_log::test]
    fn mime_types_name_containers() {
        for (mimes, container) in [
            (&["audio/flac", "audio/x-flac"][..], ContainerFormat::Flac),
            (
                &["audio/mpeg", "audio/mp3", "audio/x-mp3", "audio/mpeg3"],
                ContainerFormat::Mp3,
            ),
            (
                &[
                    "audio/ogg",
                    "application/ogg",
                    "audio/opus",
                    "audio/vorbis",
                    "video/ogg",
                ],
                ContainerFormat::Ogg,
            ),
            (
                &[
                    "audio/mp4",
                    "video/mp4",
                    "audio/x-m4a",
                    "audio/m4a",
                    "video/quicktime",
                ],
                ContainerFormat::Mp4,
            ),
            (
                &["audio/webm", "video/webm", "Audio/WebM; codecs=\"opus\""],
                ContainerFormat::WebM,
            ),
            (
                &[
                    "audio/x-matroska",
                    "video/x-matroska",
                    "audio/matroska",
                    "video/matroska",
                ],
                ContainerFormat::Matroska,
            ),
            (&["video/mp2t", "audio/mp2t"], ContainerFormat::MpegTs),
            (
                &["audio/aac", "audio/aacp", "audio/x-aac"],
                ContainerFormat::Adts,
            ),
            (
                &["audio/wav", "audio/x-wav", "audio/wave", "audio/vnd.wave"],
                ContainerFormat::Wav,
            ),
        ] {
            for mime in mimes {
                assert_eq!(ContainerFormat::from_mime(mime), Some(container), "{mime}");
            }
        }
        for unknown in ["", "text/html", "audio/x-unknown", "application/dash+xml"] {
            assert_eq!(ContainerFormat::from_mime(unknown), None, "{unknown}");
        }
    }

    #[test_log::test]
    fn every_container_has_its_mime_types() {
        let table = [
            (ContainerFormat::Flac, Some("audio/flac"), None),
            (ContainerFormat::Mp3, Some("audio/mpeg"), None),
            (ContainerFormat::Ogg, Some("audio/ogg"), Some("video/ogg")),
            (ContainerFormat::Mp4, Some("audio/mp4"), Some("video/mp4")),
            (
                ContainerFormat::WebM,
                Some("audio/webm"),
                Some("video/webm"),
            ),
            (
                ContainerFormat::Matroska,
                Some("audio/x-matroska"),
                Some("video/x-matroska"),
            ),
            (
                ContainerFormat::MpegTs,
                Some("video/mp2t"),
                Some("video/mp2t"),
            ),
            (ContainerFormat::Adts, Some("audio/aac"), None),
            (ContainerFormat::Wav, Some("audio/wav"), None),
            (ContainerFormat::Unknown, None, None),
        ];
        assert_eq!(table.len(), ContainerFormat::ALL.len());
        for (container, audio, video) in table {
            assert_eq!(container.audio_mime(), audio, "{container}");
            assert_eq!(container.video_mime(), video, "{container}");
            assert_eq!(container.can_hold_video(), video.is_some(), "{container}");
            // Each MIME type reads back as the container it came from.
            for mime in [audio, video].into_iter().flatten() {
                assert_eq!(ContainerFormat::from_mime(mime), Some(container), "{mime}");
            }
        }
    }

    #[test_log::test]
    fn names_serialize_screaming_snake_case() {
        for (container, name) in [
            (ContainerFormat::Flac, "FLAC"),
            (ContainerFormat::Mp4, "MP4"),
            (ContainerFormat::WebM, "WEBM"),
            (ContainerFormat::MpegTs, "MPEG_TS"),
            (ContainerFormat::Unknown, "UNKNOWN"),
        ] {
            assert_eq!(container.to_string(), name);
            assert_eq!(name.parse::<ContainerFormat>().unwrap(), container);
            assert_eq!(
                serde_json::to_string(&container).unwrap(),
                format!("\"{name}\"")
            );
            assert_eq!(
                serde_json::from_str::<ContainerFormat>(&format!("\"{name}\"")).unwrap(),
                container
            );
        }
        assert!("WEB_M".parse::<ContainerFormat>().is_err());
        assert_eq!(AudioCodec::Opus.to_string(), "OPUS");
        assert_eq!("AAC".parse::<AudioCodec>().unwrap(), AudioCodec::Aac);
        assert_eq!(VideoCodec::H264.to_string(), "H264");
        assert_eq!(VideoCodec::Av1.to_string(), "AV1");
        assert_eq!("VP9".parse::<VideoCodec>().unwrap(), VideoCodec::Vp9);
        assert!("H.264".parse::<VideoCodec>().is_err());
    }

    #[test_log::test]
    fn codec_strings_name_codecs() {
        for (codec, expected) in [
            ("opus", AudioCodec::Opus),
            ("Opus", AudioCodec::Opus),
            ("mp4a.40.2", AudioCodec::Aac),
            ("mp4a.40.5", AudioCodec::Aac),
            ("mp4a.67", AudioCodec::Aac),
            ("mp4a.69", AudioCodec::Mp3),
            ("mp4a.6B", AudioCodec::Mp3),
            ("mp4a.40.34", AudioCodec::Mp3),
            ("fLaC", AudioCodec::Flac),
            ("vorbis", AudioCodec::Vorbis),
            ("alac", AudioCodec::Alac),
            ("mp3", AudioCodec::Mp3),
            ("aac", AudioCodec::Aac),
            ("1", AudioCodec::Pcm),
        ] {
            assert_eq!(
                AudioCodec::from_codec_string(codec),
                Some(expected),
                "{codec}"
            );
        }
        for (codec, expected) in [
            ("avc1.4d401e", VideoCodec::H264),
            ("avc3.640028", VideoCodec::H264),
            ("hev1.1.6.L93.B0", VideoCodec::H265),
            ("hvc1.2.4.L123.B0", VideoCodec::H265),
            ("vp8", VideoCodec::Vp8),
            ("vp9", VideoCodec::Vp9),
            ("vp09.00.10.08", VideoCodec::Vp9),
            ("av01.0.05M.08", VideoCodec::Av1),
        ] {
            assert_eq!(
                VideoCodec::from_codec_string(codec),
                Some(expected),
                "{codec}"
            );
            assert_eq!(AudioCodec::from_codec_string(codec), None, "{codec}");
        }
        for unknown in ["", "ec-3", "ac-3", "theora"] {
            assert_eq!(AudioCodec::from_codec_string(unknown), None, "{unknown}");
            assert_eq!(VideoCodec::from_codec_string(unknown), None, "{unknown}");
        }
    }

    #[test_log::test]
    fn mime_types_with_codecs_describe_the_streams() {
        // YouTube's adaptive audio and muxed formats.
        assert_eq!(
            StreamFormat::from_mime("audio/webm; codecs=\"opus\""),
            Some(StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus))
        );
        assert_eq!(
            StreamFormat::from_mime("audio/mp4; codecs=\"mp4a.40.2\""),
            Some(StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac))
        );
        assert_eq!(
            StreamFormat::from_mime("video/mp4; codecs=\"avc1.42001E, mp4a.40.2\""),
            Some(
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
                    .with_video(VideoStreamInfo::new(VideoCodec::H264))
            )
        );
        // Video only.
        assert_eq!(
            StreamFormat::from_mime("video/webm; codecs=\"vp9\""),
            Some(StreamFormat {
                container: ContainerFormat::WebM,
                audio: None,
                video: Some(VideoStreamInfo::new(VideoCodec::Vp9)),
            })
        );
        // Without codecs.
        assert_eq!(
            StreamFormat::from_mime("audio/flac"),
            Some(StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac))
        );
        assert_eq!(
            StreamFormat::from_mime("audio/ogg"),
            Some(StreamFormat::audio(
                ContainerFormat::Ogg,
                AudioCodec::Unknown
            ))
        );
        assert_eq!(
            StreamFormat::from_mime("video/mp4"),
            Some(StreamFormat {
                container: ContainerFormat::Mp4,
                audio: None,
                video: Some(VideoStreamInfo::new(VideoCodec::Unknown)),
            })
        );
        // Unrecognized codecs on an audio type leave the audio unknown.
        assert_eq!(
            StreamFormat::from_mime("audio/mp4; codecs=ec-3"),
            Some(StreamFormat::audio(
                ContainerFormat::Mp4,
                AudioCodec::Unknown
            ))
        );
        // Other parameters are ignored; an unquoted codecs list works.
        assert_eq!(
            StreamFormat::from_mime("audio/webm;charset=x;codecs=opus"),
            Some(StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus))
        );
        assert_eq!(StreamFormat::from_mime("text/plain; codecs=opus"), None);
    }

    #[test_log::test]
    fn extensions_describe_what_they_can() {
        for (extension, container, codec) in [
            ("flac", ContainerFormat::Flac, AudioCodec::Flac),
            ("mp3", ContainerFormat::Mp3, AudioCodec::Mp3),
            ("opus", ContainerFormat::Ogg, AudioCodec::Opus),
            ("ogg", ContainerFormat::Ogg, AudioCodec::Unknown),
            ("m4a", ContainerFormat::Mp4, AudioCodec::Aac),
            ("mp4", ContainerFormat::Mp4, AudioCodec::Aac),
            ("webm", ContainerFormat::WebM, AudioCodec::Unknown),
            ("mka", ContainerFormat::Matroska, AudioCodec::Unknown),
            ("aac", ContainerFormat::Adts, AudioCodec::Aac),
            ("WAV", ContainerFormat::Wav, AudioCodec::Pcm),
        ] {
            assert_eq!(
                StreamFormat::from_extension(extension),
                Some(StreamFormat::audio(container, codec)),
                "{extension}"
            );
        }
        assert_eq!(StreamFormat::from_extension("txt"), None);
    }

    #[test_log::test]
    fn content_types_and_extensions_follow_the_streams() {
        let video = VideoStreamInfo::new(VideoCodec::H264);
        for (format, content_type, extension) in [
            (
                StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac),
                Some("audio/flac"),
                Some("flac"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3),
                Some("audio/mpeg"),
                Some("mp3"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Opus),
                Some("audio/ogg"),
                Some("opus"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Vorbis),
                Some("audio/ogg"),
                Some("ogg"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Vorbis)
                    .with_video(VideoStreamInfo::new(VideoCodec::Unknown)),
                Some("video/ogg"),
                Some("ogv"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac),
                Some("audio/mp4"),
                Some("m4a"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac).with_video(video),
                Some("video/mp4"),
                Some("mp4"),
            ),
            (
                StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus),
                Some("audio/webm"),
                Some("webm"),
            ),
            (
                StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus).with_video(video),
                Some("video/webm"),
                Some("webm"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Matroska, AudioCodec::Flac),
                Some("audio/x-matroska"),
                Some("mka"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Matroska, AudioCodec::Flac).with_video(video),
                Some("video/x-matroska"),
                Some("mkv"),
            ),
            (
                StreamFormat::audio(ContainerFormat::MpegTs, AudioCodec::Aac),
                Some("video/mp2t"),
                Some("ts"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Adts, AudioCodec::Aac),
                Some("audio/aac"),
                Some("aac"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Wav, AudioCodec::Pcm),
                Some("audio/wav"),
                Some("wav"),
            ),
            // A container that can't hold video keeps its audio type.
            (
                StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac).with_video(video),
                Some("audio/flac"),
                Some("flac"),
            ),
            (StreamFormat::default(), None, None),
        ] {
            assert_eq!(format.content_type(), content_type, "{format:?}");
            assert_eq!(format.extension(), extension, "{format:?}");
        }
    }

    #[cfg(all(feature = "aac", feature = "flac", feature = "mp3", feature = "opus"))]
    #[test_log::test]
    fn audio_formats_map_to_the_files_they_are() {
        for (format, stream) in [
            (
                AudioFormat::Flac,
                StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac),
            ),
            (
                AudioFormat::Mp3,
                StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3),
            ),
            (
                AudioFormat::Opus,
                StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Opus),
            ),
            (
                AudioFormat::Aac,
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac),
            ),
        ] {
            assert_eq!(
                StreamFormat::from_audio_format(format),
                Some(stream),
                "{format}"
            );
            assert_eq!(stream.as_audio_format(), Some(format), "{format}");
        }
        assert_eq!(StreamFormat::from_audio_format(AudioFormat::Source), None);
        // Not an AudioFormat file: Opus in WebM, ADTS AAC, unknown codecs, or with video.
        for stream in [
            StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus),
            StreamFormat::audio(ContainerFormat::Adts, AudioCodec::Aac),
            StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Vorbis),
            StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
                .with_video(VideoStreamInfo::new(VideoCodec::H264)),
            StreamFormat {
                container: ContainerFormat::Flac,
                audio: None,
                video: None,
            },
        ] {
            assert_eq!(stream.as_audio_format(), None, "{stream:?}");
        }
    }

    #[cfg(all(feature = "flac", feature = "opus"))]
    #[test_log::test]
    fn sources_pass_through_only_as_the_format_they_are() {
        let flac = StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac);
        let webm = StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus);
        let source = PlaybackQuality::new(AudioFormat::Source);
        // The source format passes anything through, video included.
        for format in [
            flac,
            webm,
            StreamFormat::default(),
            webm.with_video(VideoStreamInfo::new(VideoCodec::Vp9)),
        ] {
            assert!(format.passes_through(&source), "{format:?}");
        }
        assert!(flac.passes_through(&PlaybackQuality::new(AudioFormat::Flac)));
        assert!(!flac.passes_through(&PlaybackQuality::new(AudioFormat::Opus)));
        // Opus in WebM isn't an Ogg Opus file: it's transcoded to one.
        assert!(!webm.passes_through(&PlaybackQuality::new(AudioFormat::Opus)));
        // A bitrate means encoding.
        let opus = PlaybackQuality::new(AudioFormat::Opus).with_bitrate(Some(96));
        assert!(!StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Opus).passes_through(&opus));
        assert!(
            StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Opus)
                .passes_through(&PlaybackQuality::new(AudioFormat::Opus))
        );
    }

    #[cfg(all(feature = "aac", feature = "flac", feature = "mp3", feature = "opus"))]
    #[test_log::test]
    fn sources_name_their_nearest_audio_format_and_label() {
        for (format, nearest, label) in [
            (
                StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac),
                Some(AudioFormat::Flac),
                "FLAC",
            ),
            (
                StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus),
                Some(AudioFormat::Opus),
                "OPUS",
            ),
            (
                StreamFormat::audio(ContainerFormat::Adts, AudioCodec::Aac),
                Some(AudioFormat::Aac),
                "AAC",
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
                    .with_video(VideoStreamInfo::new(VideoCodec::H264)),
                Some(AudioFormat::Aac),
                "AAC",
            ),
            (
                StreamFormat::audio(ContainerFormat::Matroska, AudioCodec::Mp3),
                Some(AudioFormat::Mp3),
                "MP3",
            ),
            (
                StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Vorbis),
                None,
                "VORBIS",
            ),
            (
                StreamFormat::audio(ContainerFormat::Unknown, AudioCodec::Unknown),
                None,
                "SOURCE",
            ),
            (StreamFormat::default(), None, "SOURCE"),
        ] {
            assert_eq!(format.nearest_audio_format(), nearest, "{format:?}");
            assert_eq!(format.label(), label, "{format:?}");
        }
    }

    #[cfg(all(feature = "aac", feature = "flac", feature = "mp3", feature = "opus"))]
    #[test_log::test]
    fn encoders_write_formats_in_their_containers() {
        for (format, container, extension) in [
            (AudioFormat::Aac, ContainerFormat::Adts, "aac"),
            (AudioFormat::Flac, ContainerFormat::Flac, "flac"),
            (AudioFormat::Mp3, ContainerFormat::Mp3, "mp3"),
            (AudioFormat::Opus, ContainerFormat::Ogg, "ogg"),
        ] {
            assert_eq!(ContainerFormat::of_encoded(format), Some(container));
            assert_eq!(container.extension(), Some(extension));
        }
        assert_eq!(ContainerFormat::of_encoded(AudioFormat::Source), None);
    }

    #[test_log::test]
    fn containers_name_their_probe_extension() {
        for (container, extension) in [
            (ContainerFormat::Mp4, Some("m4a")),
            (ContainerFormat::WebM, Some("webm")),
            (ContainerFormat::Matroska, Some("mka")),
            (ContainerFormat::MpegTs, Some("ts")),
            (ContainerFormat::Wav, Some("wav")),
            (ContainerFormat::Unknown, None),
        ] {
            assert_eq!(container.extension(), extension, "{container}");
            if let Some(extension) = extension {
                assert_eq!(ContainerFormat::from_extension(extension), Some(container));
            }
        }
    }

    #[test_log::test]
    fn stream_formats_serialize_camel_case() {
        let format = StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
            .with_audio(AudioStreamInfo {
                codec: AudioCodec::Aac,
                sample_rate: Some(44_100),
                channels: Some(2),
                bit_depth: None,
                bitrate: Some(128_000),
            })
            .with_video(VideoStreamInfo {
                codec: VideoCodec::H264,
                width: Some(640),
                height: Some(360),
                fps: Some(29.97),
                bitrate: Some(500_000),
            });
        let json = serde_json::to_value(format).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "container": "MP4",
                "audio": {"codec": "AAC", "sampleRate": 44_100, "channels": 2, "bitDepth": null, "bitrate": 128_000},
                "video": {"codec": "H264", "width": 640, "height": 360, "fps": 29.97, "bitrate": 500_000},
            })
        );
        assert_eq!(
            serde_json::from_value::<StreamFormat>(json).unwrap(),
            format
        );
        assert!(format.has_video());
        assert_eq!(format.audio_codec(), Some(AudioCodec::Aac));
        assert_eq!(StreamFormat::default().audio_codec(), None);
    }
}
