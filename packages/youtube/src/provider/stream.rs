//! An extraction's selected format as a `MediaStreamSource`, and the size
//! of a stream.
//!
//! The selection ([`crate::extract::select_format`]) only picks formats the
//! server can read directly with `Range` requests, so a stream is always a
//! `MediaStreamSource::RemoteUrl`: the googlevideo URL, the format's
//! `StreamFormat` (container, audio, and any video), the headers the
//! extractor sends, and when the URL expires. File serving re-resolves the
//! video before then. Segmented (HLS or DASH manifest) formats are only
//! offered for live streams and premieres, which aren't supported.

use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use moosicbox_media_models::MediaRef;
use moosicbox_music_api_models::MediaStreamSource;
use moosicbox_music_models::id::Id;
use moosicbox_youtube_models::{
    extract::{ExtractedFormat, ExtractedVideo, StreamProtocol},
    innertube::LiveStatus,
};
use thiserror::Error;

use crate::API_SOURCE;

/// `format` of `video` (the extraction of the `YouTube` video `video_id`) as
/// a remote stream: its URL, format, headers, and expiry (the format's own,
/// else the extraction's).
#[must_use]
pub fn remote_url(
    video_id: &str,
    video: &ExtractedVideo,
    format: &ExtractedFormat,
) -> MediaStreamSource {
    MediaStreamSource::RemoteUrl {
        url: format.url.clone(),
        format: format.format,
        media: MediaRef::video(Id::String(video_id.to_string()), &*API_SOURCE),
        headers: (!format.headers.is_empty()).then(|| {
            format
                .headers
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        }),
        expires_at: format.expires_at.or(video.expires_at),
    }
}

/// The longest [`availability_wait`] waits for a format's URL to start
/// working.
pub const MAX_AVAILABILITY_WAIT: Duration = Duration::from_secs(30);

/// How long after `now` `format`'s URL starts working (its `available_at`;
/// googlevideo refuses it with `403` before then), at most
/// [`MAX_AVAILABILITY_WAIT`]. `None` when it already works.
#[must_use]
pub fn availability_wait(format: &ExtractedFormat, now: SystemTime) -> Option<Duration> {
    let wait = format.available_at?.duration_since(now).ok()?;
    (!wait.is_zero()).then(|| wait.min(MAX_AVAILABILITY_WAIT))
}

/// The size of the format of `video` whose URL is `url`, when the
/// extraction knows it.
#[must_use]
pub fn extracted_size(video: &ExtractedVideo, url: &str) -> Option<u64> {
    video
        .formats
        .iter()
        .find(|format| format.url == url)
        .and_then(|format| format.filesize)
}

/// Why none of `video`'s formats can be streamed directly, for the log.
#[must_use]
pub fn unplayable_reason(video: &ExtractedVideo) -> String {
    match video.metadata.live_status {
        LiveStatus::Live => return "it is live".to_string(),
        LiveStatus::Upcoming => return "it hasn't started".to_string(),
        LiveStatus::None => {}
    }
    if video.formats.is_empty() {
        return "the extractor found no formats".to_string();
    }
    let mut kinds = vec![];
    let count = |f: fn(&ExtractedFormat) -> bool| video.formats.iter().filter(|x| f(x)).count();
    for (n, kind) in [
        (count(|x| x.has_drm), "DRM protected"),
        (count(|x| x.protocol == StreamProtocol::Hls), "HLS"),
        (count(|x| x.protocol == StreamProtocol::Dash), "DASH"),
        (
            count(|x| x.protocol == StreamProtocol::Https && x.url.is_empty()),
            "without a URL",
        ),
        (
            count(|x| matches!(x.protocol, StreamProtocol::Other(_))),
            "of another protocol",
        ),
    ] {
        if n > 0 {
            kinds.push(format!("{n} {kind}"));
        }
    }
    if kinds.is_empty() {
        "no format has audio".to_string()
    } else {
        format!("its formats are {}", kinds.join(", "))
    }
}

/// Why a stream couldn't be sized.
#[derive(Debug, Error)]
pub enum StreamSizeError {
    /// The request failed
    #[error("Sizing the YouTube stream failed: {0}")]
    Http(String),
    /// googlevideo refused the request (an expired or IP-bound URL)
    #[error("googlevideo answered HTTP {status} when sizing the stream")]
    Status {
        /// The HTTP status
        status: u16,
    },
}

/// Finds out how large a stream is.
#[async_trait]
pub trait StreamSizer: Send + Sync {
    /// The size in bytes of the resource at `url`, requested with
    /// `headers`, if the server says.
    ///
    /// # Errors
    ///
    /// * If the request fails or is refused
    async fn size(
        &self,
        url: &str,
        headers: &[(String, String)],
    ) -> Result<Option<u64>, StreamSizeError>;
}

/// The total size a `Content-Range` header (`bytes 0-0/12345`) gives.
#[must_use]
pub fn content_range_total(value: &str) -> Option<u64> {
    value.trim().rsplit_once('/')?.1.trim().parse().ok()
}

/// [`StreamSizer`] over `switchy_http`.
///
/// It asks for the first byte (`Range: bytes=0-0`) and reads the total from
/// `Content-Range`, or the `Content-Length` of a server that ignores the
/// range. googlevideo paces open-ended requests, so it never asks for the
/// whole resource.
pub struct HttpStreamSizer {
    client: switchy_http::Client,
}

impl std::fmt::Debug for HttpStreamSizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpStreamSizer").finish_non_exhaustive()
    }
}

impl HttpStreamSizer {
    /// A sizer whose requests time out after `timeout`.
    ///
    /// # Errors
    ///
    /// * If the HTTP client can't be built (no TLS backend)
    pub fn new(timeout: Duration) -> Result<Self, StreamSizeError> {
        let client = switchy_http::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| StreamSizeError::Http(e.to_string()))?;
        Ok(Self { client })
    }
}

fn header<'a>(
    headers: &'a std::collections::BTreeMap<String, String>,
    name: &str,
) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[async_trait]
impl StreamSizer for HttpStreamSizer {
    async fn size(
        &self,
        url: &str,
        headers: &[(String, String)],
    ) -> Result<Option<u64>, StreamSizeError> {
        let mut request = self.client.get(url).header("Range", "bytes=0-0");
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let mut response = request
            .send()
            .await
            .map_err(|e| StreamSizeError::Http(e.to_string()))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        // Only the first byte (or nothing) is read.
        drop(response);
        match status {
            206 => Ok(header(&headers, "Content-Range").and_then(content_range_total)),
            200 => Ok(header(&headers, "Content-Length").and_then(|x| x.trim().parse().ok())),
            status => Err(StreamSizeError::Status { status }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        io::{BufRead as _, BufReader, Write as _},
        net::TcpListener,
        time::{Duration, SystemTime},
    };

    use moosicbox_media_models::{AudioCodec, ContainerFormat, MediaKind, StreamFormat};
    use moosicbox_youtube_models::extract::VideoMetadata;
    use pretty_assertions::assert_eq;

    use super::*;

    fn format(
        id: &str,
        protocol: StreamProtocol,
        expires_at: Option<SystemTime>,
    ) -> ExtractedFormat {
        ExtractedFormat {
            format_id: id.to_string(),
            itag: id.parse().unwrap_or(0),
            url: format!("https://googlevideo.example/{id}"),
            protocol,
            manifest_url: None,
            headers: BTreeMap::new(),
            format: StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus),
            filesize: Some(1_234),
            http_chunk_size: None,
            language: None,
            language_preference: None,
            is_drc: false,
            has_drm: false,
            note: None,
            expires_at,
            available_at: None,
        }
    }

    #[test]
    fn a_format_waits_until_its_url_starts_working() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_681_575);
        let mut format = format("251", StreamProtocol::Https, None);
        assert_eq!(availability_wait(&format, now), None, "no availability");

        format.available_at = Some(now + Duration::from_secs(6));
        assert_eq!(
            availability_wait(&format, now),
            Some(Duration::from_secs(6))
        );
        assert_eq!(
            availability_wait(&format, now + Duration::from_secs(6)),
            None,
            "available now"
        );
        assert_eq!(
            availability_wait(&format, now + Duration::from_mins(1)),
            None,
            "available already"
        );

        format.available_at = Some(now + Duration::from_hours(1));
        assert_eq!(
            availability_wait(&format, now),
            Some(MAX_AVAILABILITY_WAIT),
            "never longer than the cap"
        );
    }

    #[test]
    fn a_format_is_a_remote_url_with_its_headers_and_expiry() {
        let expires = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_001);
        let mut with_headers = format("251", StreamProtocol::Https, None);
        with_headers
            .headers
            .insert("User-Agent".into(), "Mozilla/5.0".into());
        let later = format(
            "140",
            StreamProtocol::Https,
            Some(expires + Duration::from_secs(5)),
        );
        let video = ExtractedVideo {
            metadata: VideoMetadata::default(),
            formats: vec![with_headers.clone(), later.clone()],
            expires_at: Some(expires),
        };

        let MediaStreamSource::RemoteUrl {
            url,
            format: stream_format,
            media,
            headers,
            expires_at,
        } = remote_url("SkVqJ1SGeL0", &video, &with_headers)
        else {
            panic!("not a remote URL");
        };
        assert_eq!(url, "https://googlevideo.example/251");
        assert_eq!(
            stream_format,
            StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus)
        );
        assert_eq!(media.kind, MediaKind::Video);
        assert_eq!(media.id, Id::String("SkVqJ1SGeL0".into()));
        assert_eq!(media.api_source(), *API_SOURCE);
        assert_eq!(
            headers,
            Some(vec![("User-Agent".to_string(), "Mozilla/5.0".to_string())])
        );
        assert_eq!(expires_at, Some(expires), "the extraction's expiry");

        // A format's own expiry wins, and no headers is `None`.
        let MediaStreamSource::RemoteUrl {
            headers,
            expires_at,
            ..
        } = remote_url("SkVqJ1SGeL0", &video, &later)
        else {
            panic!("not a remote URL");
        };
        assert_eq!(headers, None);
        assert_eq!(expires_at, Some(expires + Duration::from_secs(5)));

        assert_eq!(
            extracted_size(&video, "https://googlevideo.example/140"),
            Some(1_234)
        );
        assert_eq!(extracted_size(&video, "https://elsewhere"), None);
    }

    #[test]
    fn unplayable_extractions_say_why() {
        let video = |live_status, formats| ExtractedVideo {
            metadata: VideoMetadata {
                live_status,
                ..VideoMetadata::default()
            },
            formats,
            expires_at: None,
        };
        assert_eq!(
            unplayable_reason(&video(
                LiveStatus::Live,
                vec![format("233", StreamProtocol::Hls, None)]
            )),
            "it is live"
        );
        assert_eq!(
            unplayable_reason(&video(LiveStatus::Upcoming, vec![])),
            "it hasn't started"
        );
        assert_eq!(
            unplayable_reason(&video(LiveStatus::None, vec![])),
            "the extractor found no formats"
        );
        let mut drm = format("251", StreamProtocol::Https, None);
        drm.has_drm = true;
        let mut sabr = format("140", StreamProtocol::Https, None);
        sabr.url = String::new();
        assert_eq!(
            unplayable_reason(&video(
                LiveStatus::None,
                vec![
                    drm,
                    sabr,
                    format("233", StreamProtocol::Hls, None),
                    format("1", StreamProtocol::Dash, None),
                    format("sb0", StreamProtocol::Other("mhtml".into()), None),
                ]
            )),
            "its formats are 1 DRM protected, 1 HLS, 1 DASH, 1 without a URL, 1 of another \
             protocol"
        );
        let mut video_only = format("248", StreamProtocol::Https, None);
        video_only.format.audio = None;
        assert_eq!(
            unplayable_reason(&video(LiveStatus::None, vec![video_only])),
            "no format has audio"
        );
    }

    #[test]
    fn content_ranges_give_the_total() {
        assert_eq!(content_range_total("bytes 0-0/12345"), Some(12_345));
        assert_eq!(content_range_total(" bytes 0-0/ 7 "), Some(7));
        assert_eq!(content_range_total("bytes 0-0/*"), None);
        assert_eq!(content_range_total("garbage"), None);
    }

    /// Serves one request on a local port with `response` (raw HTTP), and
    /// returns its URL and the request head it read.
    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/videoplayback", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                head.push_str(&line);
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            let mut stream = stream;
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            head
        });
        (url, handle)
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn the_http_sizer_asks_for_one_byte_and_reads_the_total() {
        let sizer = HttpStreamSizer::new(Duration::from_secs(5)).unwrap();

        let (url, server) = serve_once(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/4567\r\n\
             Content-Length: 1\r\nConnection: close\r\n\r\nx",
        );
        let size = sizer
            .size(&url, &[("X-Test".to_string(), "yes".to_string())])
            .await
            .unwrap();
        assert_eq!(size, Some(4_567));
        let head = server.join().unwrap().to_ascii_lowercase();
        assert!(head.contains("range: bytes=0-0"), "{head}");
        assert!(head.contains("x-test: yes"), "{head}");

        // A server ignoring the range answers the whole length.
        let (url, server) =
            serve_once("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc");
        assert_eq!(sizer.size(&url, &[]).await.unwrap(), Some(3));
        server.join().unwrap();

        // A refusal is an error.
        let (url, server) =
            serve_once("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        assert!(matches!(
            sizer.size(&url, &[]).await,
            Err(StreamSizeError::Status { status: 403 })
        ));
        server.join().unwrap();
    }
}
