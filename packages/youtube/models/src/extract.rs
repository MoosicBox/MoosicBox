//! What a stream extractor (yt-dlp first) resolves a video into: its playable
//! formats, each described as a [`StreamFormat`], when their URLs expire, and
//! the video's metadata as the extractor saw it.
//!
//! Formats keep every stream they describe, video included: only the
//! provider's selection policy is audio-only for now.

use std::{collections::BTreeMap, time::SystemTime};

use moosicbox_media_models::StreamFormat;
use serde::{Deserialize, Serialize};

use crate::innertube::LiveStatus;

/// How a format's bytes are fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StreamProtocol {
    /// One HTTP(S) resource, read with `Range` requests (`YouTube`'s DASH
    /// "progressive" formats and the muxed itag 18)
    Https,
    /// An HLS playlist of segments (`m3u8`): live streams and the itag 9x/2xx
    /// manifest formats
    Hls,
    /// A DASH manifest of segments
    Dash,
    /// Anything else, by yt-dlp's protocol name (storyboards are `mhtml`)
    Other(String),
}

impl StreamProtocol {
    /// The protocol yt-dlp's `protocol` field names: `https`/`http` are
    /// [`Self::Https`], `m3u8`/`m3u8_native` are [`Self::Hls`], and
    /// `http_dash_segments` is [`Self::Dash`].
    #[must_use]
    pub fn from_ytdlp(protocol: &str) -> Self {
        match protocol {
            "https" | "http" => Self::Https,
            "m3u8" | "m3u8_native" => Self::Hls,
            "http_dash_segments" | "http_dash_segments_generator" => Self::Dash,
            other => Self::Other(other.to_string()),
        }
    }
}

/// One playable format of a video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedFormat {
    /// The extractor's id for the format (`251`, `140-drc`, …)
    pub format_id: String,
    /// `YouTube`'s format number: the leading number of `format_id`
    pub itag: u32,
    /// Where the bytes are: the media itself for [`StreamProtocol::Https`],
    /// the playlist for [`StreamProtocol::Hls`]
    pub url: String,
    /// How the bytes are fetched
    pub protocol: StreamProtocol,
    /// The master manifest the format came from, for segmented formats
    pub manifest_url: Option<String>,
    /// Headers the extractor sends with requests for the bytes (none are
    /// required by googlevideo, spec/youtube Phase 0)
    pub headers: BTreeMap<String, String>,
    /// The container and the audio and video streams in it
    pub format: StreamFormat,
    /// The exact size in bytes, when known
    pub filesize: Option<u64>,
    /// The largest range the extractor fetches at once (googlevideo throttles
    /// larger requests, spec/youtube Phase 0)
    pub http_chunk_size: Option<u64>,
    /// The audio track's language, for videos with several
    pub language: Option<String>,
    /// How much the extractor prefers this audio language: the original
    /// track ranks above dubs
    pub language_preference: Option<i32>,
    /// Whether the audio is `YouTube`'s dynamic-range-compressed ("DRC")
    /// variant
    pub is_drc: bool,
    /// Whether the format is DRM protected
    pub has_drm: bool,
    /// The extractor's description of the format (`medium`, `720p`, …)
    pub note: Option<String>,
    /// When the URL stops working, from its `expire` parameter
    pub expires_at: Option<SystemTime>,
    /// When the URL starts working: googlevideo refuses (`403`) a freshly
    /// extracted URL of some formats for a few seconds (yt-dlp's
    /// `available_at`, which yt-dlp waits for before it downloads)
    #[serde(default)]
    pub available_at: Option<SystemTime>,
}

impl ExtractedFormat {
    /// Whether the format has audio and no video.
    #[must_use]
    pub const fn is_audio_only(&self) -> bool {
        self.format.audio.is_some() && self.format.video.is_none()
    }

    /// Whether the format has both audio and video.
    #[must_use]
    pub const fn is_muxed(&self) -> bool {
        self.format.audio.is_some() && self.format.video.is_some()
    }

    /// Whether the format has video and no audio.
    #[must_use]
    pub const fn is_video_only(&self) -> bool {
        self.format.audio.is_none() && self.format.video.is_some()
    }

    /// Whether the server can stream the format as one resource with `Range`
    /// requests: plain HTTPS and not DRM protected.
    #[must_use]
    pub fn is_direct(&self) -> bool {
        self.protocol == StreamProtocol::Https && !self.has_drm
    }

    /// The audio bitrate in bits per second, when known.
    #[must_use]
    pub fn audio_bitrate(&self) -> Option<u32> {
        self.format.audio.and_then(|audio| audio.bitrate)
    }

    /// The video height in pixels, when known.
    #[must_use]
    pub fn height(&self) -> Option<u32> {
        self.format.video.and_then(|video| video.height)
    }
}

/// A video's metadata as the extractor saw it.
///
/// The `InnerTube` client is the source of catalog metadata; this is what the
/// extraction itself says, which the provider uses to explain a failure
/// (live, age-gated) and to fill gaps.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoMetadata {
    /// The video id (11 characters)
    pub id: String,
    /// Its title
    pub title: String,
    /// Its description
    pub description: Option<String>,
    /// Its length in seconds (none for a live stream)
    pub duration: Option<f64>,
    /// The id of the channel that published it (`UC…`)
    pub channel_id: Option<String>,
    /// The channel's name
    pub channel: Option<String>,
    /// The channel's handle (`@name`)
    pub channel_handle: Option<String>,
    /// The best thumbnail's URL
    pub thumbnail: Option<String>,
    /// How many times it was viewed
    pub view_count: Option<u64>,
    /// When it was published, in seconds since the Unix epoch
    pub timestamp: Option<i64>,
    /// Whether it is, or will be, live
    pub live_status: LiveStatus,
    /// The minimum viewer age (18 for age-restricted videos)
    pub age_limit: u32,
    /// Who can watch it (`public`, `unlisted`, `needs_auth`,
    /// `subscriber_only`, …), as the extractor reports it
    pub availability: Option<String>,
}

/// A video resolved into its playable formats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedVideo {
    /// The video's metadata
    pub metadata: VideoMetadata,
    /// Every format the extractor found, in its order (worst first)
    pub formats: Vec<ExtractedFormat>,
    /// When the first of the formats' URLs expires
    pub expires_at: Option<SystemTime>,
}

impl ExtractedVideo {
    /// The video with `formats`, expiring when the first of them does.
    #[must_use]
    pub fn new(metadata: VideoMetadata, formats: Vec<ExtractedFormat>) -> Self {
        let expires_at = formats.iter().filter_map(|format| format.expires_at).min();
        Self {
            metadata,
            formats,
            expires_at,
        }
    }

    /// The format with `format_id`.
    #[must_use]
    pub fn format(&self, format_id: &str) -> Option<&ExtractedFormat> {
        self.formats
            .iter()
            .find(|format| format.format_id == format_id)
    }
}

/// Whether a stream extractor can run, for the settings UI and
/// `/youtube/status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExtractorStatus {
    /// The extractor's name (`yt-dlp`)
    pub name: String,
    /// Whether it ran
    pub available: bool,
    /// Its version, when it reports one
    pub version: Option<String>,
    /// Whether it looks outdated: `YouTube` refused URLs it extracted even
    /// after a fresh extraction, or it failed to solve `YouTube`'s challenges
    pub outdated: bool,
    /// The JavaScript runtimes it can use for `YouTube`'s signature and `n`
    /// challenges (`deno-2.9.8`, ...): `None` when it couldn't tell, empty
    /// when it found none (then it can't extract most videos)
    pub js_runtimes: Option<Vec<String>>,
    /// Why it isn't available, why it looks outdated, or what it lacks
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use moosicbox_media_models::{
        AudioCodec, AudioStreamInfo, ContainerFormat, VideoCodec, VideoStreamInfo,
    };
    use pretty_assertions::assert_eq;

    use super::*;

    fn format(id: &str, format: StreamFormat, expires: Option<u64>) -> ExtractedFormat {
        ExtractedFormat {
            format_id: id.to_string(),
            itag: id.parse().unwrap(),
            url: format!("https://example.com/{id}"),
            protocol: StreamProtocol::Https,
            manifest_url: None,
            headers: BTreeMap::new(),
            format,
            filesize: None,
            http_chunk_size: None,
            language: None,
            language_preference: None,
            is_drc: false,
            has_drm: false,
            note: None,
            expires_at: expires.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)),
            available_at: None,
        }
    }

    #[test]
    fn protocols_read_ytdlp_names() {
        assert_eq!(StreamProtocol::from_ytdlp("https"), StreamProtocol::Https);
        assert_eq!(StreamProtocol::from_ytdlp("http"), StreamProtocol::Https);
        assert_eq!(
            StreamProtocol::from_ytdlp("m3u8_native"),
            StreamProtocol::Hls
        );
        assert_eq!(StreamProtocol::from_ytdlp("m3u8"), StreamProtocol::Hls);
        assert_eq!(
            StreamProtocol::from_ytdlp("http_dash_segments"),
            StreamProtocol::Dash
        );
        assert_eq!(
            StreamProtocol::from_ytdlp("mhtml"),
            StreamProtocol::Other("mhtml".into())
        );
        assert_eq!(
            serde_json::to_value(StreamProtocol::Hls).unwrap(),
            serde_json::json!("HLS")
        );
    }

    #[test]
    fn formats_know_their_streams() {
        let audio = format(
            "251",
            StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus).with_audio(
                AudioStreamInfo {
                    bitrate: Some(131_602),
                    ..AudioStreamInfo::new(AudioCodec::Opus)
                },
            ),
            None,
        );
        assert!(audio.is_audio_only());
        assert!(!audio.is_muxed());
        assert!(!audio.is_video_only());
        assert!(audio.is_direct());
        assert_eq!(audio.audio_bitrate(), Some(131_602));
        assert_eq!(audio.height(), None);

        let video = VideoStreamInfo {
            height: Some(360),
            ..VideoStreamInfo::new(VideoCodec::H264)
        };
        let muxed = format(
            "18",
            StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac).with_video(video),
            None,
        );
        assert!(muxed.is_muxed());
        assert_eq!(muxed.height(), Some(360));

        let mut video_only = format(
            "137",
            StreamFormat {
                container: ContainerFormat::Mp4,
                audio: None,
                video: Some(video),
            },
            None,
        );
        assert!(video_only.is_video_only());
        video_only.protocol = StreamProtocol::Hls;
        assert!(!video_only.is_direct());
        video_only.protocol = StreamProtocol::Https;
        video_only.has_drm = true;
        assert!(!video_only.is_direct());
    }

    #[test]
    fn a_video_expires_with_its_first_format() {
        let opus = StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus);
        let video = ExtractedVideo::new(
            VideoMetadata::default(),
            vec![
                format("251", opus, Some(2_000)),
                format("250", opus, None),
                format("249", opus, Some(1_000)),
            ],
        );
        assert_eq!(
            video.expires_at,
            Some(UNIX_EPOCH + Duration::from_secs(1_000))
        );
        assert_eq!(video.format("250").unwrap().itag, 250);
        assert!(video.format("140").is_none());

        let never = ExtractedVideo::new(VideoMetadata::default(), vec![format("251", opus, None)]);
        assert_eq!(never.expires_at, None);
    }

    #[test]
    fn extracted_videos_round_trip_through_json() {
        let opus = StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus);
        let video = ExtractedVideo::new(
            VideoMetadata {
                id: "SkVqJ1SGeL0".into(),
                title: "A video".into(),
                live_status: LiveStatus::None,
                age_limit: 18,
                ..VideoMetadata::default()
            },
            vec![format("251", opus, Some(1_796_623_354))],
        );
        let json = serde_json::to_value(&video).unwrap();
        assert_eq!(json["formats"][0]["formatId"], "251");
        assert_eq!(json["formats"][0]["format"]["container"], "WEBM");
        assert_eq!(json["metadata"]["ageLimit"], 18);
        assert_eq!(
            serde_json::from_value::<ExtractedVideo>(json).unwrap(),
            video
        );
    }
}
