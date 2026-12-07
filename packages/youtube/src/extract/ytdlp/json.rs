//! Reading `yt-dlp -J`'s JSON into an [`ExtractedVideo`].
//!
//! Each format becomes an [`ExtractedFormat`] with its
//! [`StreamFormat`]: the container from `ext`, an audio stream unless
//! `acodec` is `none` (an absent `acodec`, as on HLS itags 233/234, is audio
//! of an unknown codec), and a video stream when `vcodec` names one.
//! Formats with neither (storyboards), without a URL, or without a numeric
//! itag are dropped.

use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use moosicbox_media_models::{
    AudioCodec, AudioStreamInfo, ContainerFormat, StreamFormat, VideoCodec, VideoStreamInfo,
};
use moosicbox_youtube_models::{
    extract::{ExtractedFormat, ExtractedVideo, StreamProtocol, VideoMetadata},
    innertube::LiveStatus,
};
use serde::Deserialize;
use serde_json::Value;

use crate::extract::ExtractError;

/// The fields of `yt-dlp -J`'s output the extractor reads.
#[derive(Debug, Deserialize)]
struct RawVideo {
    #[serde(rename = "_type")]
    kind: Option<String>,
    id: String,
    #[serde(default)]
    title: String,
    description: Option<String>,
    duration: Option<f64>,
    channel_id: Option<String>,
    channel: Option<String>,
    uploader_id: Option<String>,
    thumbnail: Option<String>,
    view_count: Option<f64>,
    timestamp: Option<f64>,
    live_status: Option<String>,
    is_live: Option<bool>,
    age_limit: Option<f64>,
    availability: Option<String>,
    #[serde(default)]
    formats: Vec<RawFormat>,
}

/// One entry of `formats`.
#[derive(Debug, Deserialize)]
struct RawFormat {
    format_id: String,
    url: Option<String>,
    protocol: Option<String>,
    manifest_url: Option<String>,
    #[serde(default)]
    http_headers: BTreeMap<String, String>,
    ext: Option<String>,
    acodec: Option<String>,
    vcodec: Option<String>,
    abr: Option<f64>,
    vbr: Option<f64>,
    tbr: Option<f64>,
    asr: Option<f64>,
    audio_channels: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
    fps: Option<f64>,
    filesize: Option<f64>,
    downloader_options: Option<DownloaderOptions>,
    language: Option<String>,
    language_preference: Option<f64>,
    #[serde(default)]
    has_drm: Value,
    format_note: Option<String>,
    available_at: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct DownloaderOptions {
    http_chunk_size: Option<f64>,
}

/// Parses `yt-dlp -J`'s output.
///
/// # Errors
///
/// * [`ExtractError::InvalidOutput`] if the output isn't JSON of a single
///   video (a playlist, or a missing `id`)
pub fn parse(stdout: &[u8]) -> Result<ExtractedVideo, ExtractError> {
    let info: RawVideo = serde_json::from_slice(stdout)
        .map_err(|error| ExtractError::InvalidOutput(format!("not a yt-dlp video: {error}")))?;
    if let Some(kind) = info.kind.as_deref().filter(|kind| *kind != "video") {
        return Err(ExtractError::InvalidOutput(format!(
            "expected a video, got a '{kind}'"
        )));
    }

    let live_status = match info.live_status.as_deref() {
        Some("is_live") => LiveStatus::Live,
        Some("is_upcoming") => LiveStatus::Upcoming,
        None if info.is_live == Some(true) => LiveStatus::Live,
        _ => LiveStatus::None,
    };
    let channel_handle = info
        .uploader_id
        .filter(|uploader| uploader.starts_with('@'));
    let metadata = VideoMetadata {
        id: info.id,
        title: info.title,
        description: info
            .description
            .filter(|description| !description.is_empty()),
        duration: info.duration.filter(|duration| *duration > 0.0),
        channel_id: info.channel_id,
        channel: info.channel,
        channel_handle,
        thumbnail: info.thumbnail,
        view_count: info.view_count.and_then(to_u64),
        timestamp: info.timestamp.and_then(to_i64),
        live_status,
        age_limit: info.age_limit.and_then(to_u32).unwrap_or(0),
        availability: info.availability,
    };
    let formats = info.formats.into_iter().filter_map(format).collect();

    Ok(ExtractedVideo::new(metadata, formats))
}

/// The format `format` describes, if it is a playable stream.
fn format(format: RawFormat) -> Option<ExtractedFormat> {
    let url = format.url.filter(|url| !url.is_empty())?;
    let itag = format
        .format_id
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|digits| digits.parse::<u32>().ok())?;

    let container = format
        .ext
        .as_deref()
        .and_then(ContainerFormat::from_extension)
        .unwrap_or_default();
    let audio = match format.acodec.as_deref() {
        Some("none") => None,
        codec => Some(AudioStreamInfo {
            codec: codec
                .and_then(AudioCodec::from_codec_string)
                .or_else(|| container.implied_audio_codec())
                .unwrap_or_default(),
            sample_rate: format.asr.and_then(to_u32),
            channels: format
                .audio_channels
                .and_then(to_u32)
                .and_then(|channels| u8::try_from(channels).ok()),
            bit_depth: None,
            bitrate: format
                .abr
                .filter(|abr| *abr > 0.0)
                .or_else(|| {
                    // An audio-only format's total bitrate is its audio's.
                    (format.vcodec.as_deref() == Some("none"))
                        .then_some(format.tbr)
                        .flatten()
                })
                .and_then(kbps_to_bps),
        }),
    };
    let video = match format.vcodec.as_deref() {
        None | Some("none") => None,
        Some(codec) => Some(VideoStreamInfo {
            codec: VideoCodec::from_codec_string(codec).unwrap_or_default(),
            width: format.width.and_then(to_u32),
            height: format.height.and_then(to_u32),
            fps: format.fps.filter(|fps| *fps > 0.0),
            bitrate: format.vbr.filter(|vbr| *vbr > 0.0).and_then(kbps_to_bps),
        }),
    };
    if audio.is_none() && video.is_none() {
        return None;
    }

    let note = format.format_note.filter(|note| !note.is_empty());
    let is_drc = format.format_id.ends_with("-drc")
        || note.as_deref().is_some_and(|note| note.contains("DRC"));
    let has_drm = match &format.has_drm {
        Value::Bool(has_drm) => *has_drm,
        // yt-dlp says "maybe" when it can't tell.
        Value::String(maybe) => maybe == "maybe",
        _ => false,
    };

    Some(ExtractedFormat {
        itag,
        expires_at: url_expiry(&url),
        protocol: format
            .protocol
            .as_deref()
            .map_or(StreamProtocol::Https, StreamProtocol::from_ytdlp),
        url,
        format_id: format.format_id,
        manifest_url: format.manifest_url,
        headers: format.http_headers,
        format: StreamFormat {
            container,
            audio,
            video,
        },
        filesize: format.filesize.and_then(to_u64),
        http_chunk_size: format
            .downloader_options
            .and_then(|options| options.http_chunk_size)
            .and_then(to_u64),
        language: format.language,
        language_preference: format.language_preference.and_then(to_i32),
        is_drc,
        has_drm,
        note,
        available_at: format.available_at.and_then(unix_time),
    })
}

/// The time `secs` seconds after the Unix epoch, if it is one.
fn unix_time(secs: f64) -> Option<SystemTime> {
    (secs.is_finite() && secs >= 0.0)
        .then(|| Duration::try_from_secs_f64(secs).ok())
        .flatten()
        .and_then(|after| UNIX_EPOCH.checked_add(after))
}

/// When a googlevideo URL expires: its `expire` query parameter, or the
/// value after an `/expire/` path segment (manifest URLs).
#[must_use]
pub fn url_expiry(url: &str) -> Option<SystemTime> {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let from_query = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("expire="));
    let from_path = || {
        let mut segments = path.split('/');
        segments.find(|segment| *segment == "expire")?;
        segments.next()
    };
    let secs = from_query.or_else(from_path)?.parse::<u64>().ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

/// A kbps bitrate in bits per second.
fn kbps_to_bps(kbps: f64) -> Option<u32> {
    to_u32(kbps * 1_000.0)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_u64(value: f64) -> Option<u64> {
    (0.0..18_446_744_073_709_551_616.0)
        .contains(&value)
        .then(|| value.round() as u64)
}

fn to_u32(value: f64) -> Option<u32> {
    to_u64(value).and_then(|value| u32::try_from(value).ok())
}

#[allow(clippy::cast_possible_truncation)]
fn to_i64(value: f64) -> Option<i64> {
    (value.is_finite() && value.abs() < 9_223_372_036_854_775_808.0).then(|| value.round() as i64)
}

fn to_i32(value: f64) -> Option<i32> {
    to_i64(value).and_then(|value| i32::try_from(value).ok())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn parse_json(value: &Value) -> Result<ExtractedVideo, ExtractError> {
        parse(&serde_json::to_vec(value).unwrap())
    }

    #[test]
    fn expiry_comes_from_the_query_or_the_manifest_path() {
        let at = |secs| Some(UNIX_EPOCH + Duration::from_secs(secs));
        assert_eq!(
            url_expiry("https://rr1.googlevideo.com/videoplayback?expire=1796623354&ei=x"),
            at(1_796_623_354)
        );
        assert_eq!(
            url_expiry("https://rr1.googlevideo.com/videoplayback?ei=x&expire=17"),
            at(17)
        );
        assert_eq!(
            url_expiry(
                "https://manifest.googlevideo.com/api/manifest/hls_playlist/expire/1796623354/ei/x/file/index.m3u8"
            ),
            at(1_796_623_354)
        );
        assert_eq!(url_expiry("https://example.com/a?b=c"), None);
        assert_eq!(url_expiry("https://example.com/a?notexpire=5"), None);
        assert_eq!(url_expiry("https://example.com/a?expire=soon"), None);
        assert_eq!(url_expiry("https://example.com/expire"), None);
    }

    #[test]
    fn numbers_convert_only_when_they_fit() {
        assert_eq!(kbps_to_bps(131.602), Some(131_602));
        assert_eq!(kbps_to_bps(-1.0), None);
        assert_eq!(kbps_to_bps(f64::NAN), None);
        assert_eq!(to_u32(5e10), None);
        assert_eq!(to_i64(-3.4), Some(-3));
        assert_eq!(to_i32(-1.0), Some(-1));
        assert_eq!(to_i32(1e12), None);
        assert_eq!(to_u64(f64::INFINITY), None);
    }

    #[test]
    fn non_video_output_is_invalid() {
        for (output, expected) in [
            (b"".as_slice(), "not a yt-dlp video"),
            (b"not json".as_slice(), "not a yt-dlp video"),
            (b"{\"title\": \"no id\"}".as_slice(), "not a yt-dlp video"),
            (
                b"{\"_type\": \"playlist\", \"id\": \"PL1\"}".as_slice(),
                "expected a video, got a 'playlist'",
            ),
        ] {
            match parse(output) {
                Err(ExtractError::InvalidOutput(message)) => {
                    assert!(message.contains(expected), "{message}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn formats_without_streams_urls_or_itags_are_dropped() {
        let video = parse_json(&json!({
            "id": "SkVqJ1SGeL0",
            "formats": [
                {"format_id": "sb0", "url": "https://i.ytimg.com/sb", "acodec": "none", "vcodec": "none", "protocol": "mhtml"},
                {"format_id": "251", "acodec": "opus", "vcodec": "none", "ext": "webm"},
                {"format_id": "251", "url": "", "acodec": "opus", "vcodec": "none", "ext": "webm"},
                {"format_id": "dash-1", "url": "https://x", "acodec": "opus", "vcodec": "none"},
                {"format_id": "140", "url": "https://x/140", "acodec": "mp4a.40.2", "vcodec": "none", "ext": "m4a", "tbr": 129.5, "has_drm": "maybe"},
            ],
        }))
        .unwrap();
        assert_eq!(video.formats.len(), 1);
        let aac = &video.formats[0];
        assert_eq!(aac.itag, 140);
        assert_eq!(aac.protocol, StreamProtocol::Https);
        assert_eq!(
            aac.format,
            StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac).with_audio(
                AudioStreamInfo {
                    bitrate: Some(129_500),
                    ..AudioStreamInfo::new(AudioCodec::Aac)
                }
            )
        );
        assert!(aac.has_drm);
        assert_eq!(video.metadata.title, "");
        assert_eq!(video.metadata.live_status, LiveStatus::None);
        assert_eq!(video.expires_at, None);
    }

    #[test]
    fn formats_say_when_their_urls_start_working() {
        let video = parse_json(&json!({
            "id": "dQw4w9WgXcQ",
            "formats": [
                {"format_id": "251", "url": "https://x/251", "acodec": "opus", "vcodec": "none", "ext": "webm", "available_at": 1_796_681_581},
                {"format_id": "140", "url": "https://x/140", "acodec": "mp4a.40.2", "vcodec": "none", "ext": "m4a"},
                {"format_id": "249", "url": "https://x/249", "acodec": "opus", "vcodec": "none", "ext": "webm", "available_at": -5},
            ],
        }))
        .unwrap();
        let available: Vec<_> = video
            .formats
            .iter()
            .map(|format| format.available_at)
            .collect();
        assert_eq!(
            available,
            [
                Some(UNIX_EPOCH + Duration::from_secs(1_796_681_581)),
                None,
                None
            ]
        );
    }

    #[test]
    fn live_status_falls_back_to_is_live() {
        let live = parse_json(&json!({"id": "a", "is_live": true})).unwrap();
        assert_eq!(live.metadata.live_status, LiveStatus::Live);
        let upcoming = parse_json(&json!({"id": "a", "live_status": "is_upcoming"})).unwrap();
        assert_eq!(upcoming.metadata.live_status, LiveStatus::Upcoming);
        let was_live =
            parse_json(&json!({"id": "a", "live_status": "was_live", "is_live": true})).unwrap();
        assert_eq!(was_live.metadata.live_status, LiveStatus::None);
    }
}
