//! Remote sources whose URLs expire or get refused (signed URLs such as YouTube's).
//!
//! A [`RemoteLocation`] is a remote source's URL and request headers, renewed through a
//! [`SourceRefresher`] (which resolves the item again) when the URL is past its
//! `expires_at` or the upstream refuses it (`401`, `403`, or `410`). Every request for the
//! source's bytes goes through it: passthrough reads and their reconnects, and the
//! pipeline's ranged reads ([`RefreshingFetcher`]), so a URL that expires mid stream is
//! replaced where the stream left off.
//!
//! A renewed source must describe the same bytes (the same [`StreamFormat`]): a stream
//! that resumes at a byte offset can't switch to another encoding.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use bytes::Bytes;
use futures::StreamExt as _;
use moosicbox_music_api::models::{MediaStreamSource, StreamFormat};
use moosicbox_stream_utils::http_fetcher::HttpFetcher;

/// How long before its own expiry a URL is renewed, so a request made with it still has
/// time to be answered.
pub const RENEW_MARGIN: Duration = Duration::from_secs(30);

/// A future resolving a source again.
pub type RefreshFuture =
    Pin<Box<dyn Future<Output = Result<MediaStreamSource, std::io::Error>> + Send>>;

/// Resolves a remote source again, for a fresh URL.
#[derive(Clone)]
pub struct SourceRefresher(Arc<dyn Fn() -> RefreshFuture + Send + Sync>);

impl SourceRefresher {
    /// A refresher calling `refresh` for each renewal.
    #[must_use]
    pub fn new(refresh: impl Fn() -> RefreshFuture + Send + Sync + 'static) -> Self {
        Self(Arc::new(refresh))
    }

    /// Resolves the source again.
    ///
    /// # Errors
    ///
    /// * If resolving it fails
    pub async fn refresh(&self) -> Result<MediaStreamSource, std::io::Error> {
        (self.0)().await
    }
}

impl std::fmt::Debug for SourceRefresher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SourceRefresher")
    }
}

/// Whether an upstream answer means its URL is no longer good (`401 Unauthorized`,
/// `403 Forbidden`, or `410 Gone`), so the source should be resolved again.
#[must_use]
pub const fn is_refused(status: u16) -> bool {
    matches!(status, 401 | 403 | 410)
}

/// An upstream answer a request can't use.
#[derive(Debug, thiserror::Error)]
#[error("{url} answered a request for bytes from {start} with {status}")]
pub struct UnexpectedStatus {
    /// The URL asked, without its query.
    pub url: String,
    /// Where the bytes asked for started.
    pub start: u64,
    /// The status it answered with.
    pub status: u16,
}

#[derive(Debug, Clone)]
struct Current {
    url: String,
    headers: Vec<(String, String)>,
    expires_at: Option<SystemTime>,
    format: StreamFormat,
}

/// A remote source's URL and request headers, renewed when they expire or are refused.
#[derive(Debug, Clone)]
pub struct RemoteLocation {
    current: Arc<Mutex<Current>>,
    refresh: Option<SourceRefresher>,
}

/// `url` without its query (which may carry credentials), for messages.
fn redacted(url: &str) -> String {
    url.split(['?', '#']).next().unwrap_or_default().to_string()
}

impl RemoteLocation {
    /// The location of `source`, renewed through `refresh` when there is one. `None` when
    /// the source isn't a single remote URL.
    #[must_use]
    pub fn new(source: &MediaStreamSource, refresh: Option<SourceRefresher>) -> Option<Self> {
        let MediaStreamSource::RemoteUrl {
            url,
            format,
            headers,
            expires_at,
            ..
        } = source
        else {
            return None;
        };
        Some(Self {
            current: Arc::new(Mutex::new(Current {
                url: url.clone(),
                headers: headers.clone().unwrap_or_default(),
                expires_at: *expires_at,
                format: *format,
            })),
            refresh,
        })
    }

    fn current(&self) -> Current {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The URL requests go to now.
    #[must_use]
    pub fn url(&self) -> String {
        self.current().url
    }

    /// Whether the URL is (within [`RENEW_MARGIN`] of being) past its expiry at `now`.
    #[must_use]
    pub fn is_expiring_at(&self, now: SystemTime) -> bool {
        self.current()
            .expires_at
            .is_some_and(|expires_at| now + RENEW_MARGIN >= expires_at)
    }

    /// Replaces the URL with a freshly resolved one.
    ///
    /// # Errors
    ///
    /// * If there is no refresher, or resolving the source again fails
    /// * If the source isn't a remote URL anymore, or is in another format
    pub async fn renew(&self) -> Result<(), std::io::Error> {
        let Some(refresh) = &self.refresh else {
            return Err(std::io::Error::other(format!(
                "{} can't be resolved again",
                redacted(&self.url())
            )));
        };
        let renewed = refresh.refresh().await?;
        let MediaStreamSource::RemoteUrl {
            url,
            format,
            headers,
            expires_at,
            ..
        } = renewed
        else {
            return Err(std::io::Error::other(
                "the source resolved again is not a remote URL",
            ));
        };
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if format != current.format {
            return Err(std::io::Error::other(format!(
                "the source resolved again is {} instead of {}",
                format.label(),
                current.format.label()
            )));
        }
        log::debug!(
            "RemoteLocation: renewed {} as {}",
            redacted(&current.url),
            redacted(&url)
        );
        *current = Current {
            url,
            headers: headers.unwrap_or_default(),
            expires_at,
            format,
        };
        drop(current);
        Ok(())
    }

    async fn renew_if_expiring(&self) {
        if self.refresh.is_some()
            && self.is_expiring_at(SystemTime::now())
            && let Err(error) = self.renew().await
        {
            log::warn!("RemoteLocation: failed to renew an expiring URL: {error}");
        }
    }

    async fn send_once(
        &self,
        head: bool,
        start: u64,
        end: Option<u64>,
    ) -> Result<switchy_http::Response, std::io::Error> {
        let current = self.current();
        let client = switchy_http::Client::new();
        let mut request = if head {
            client.head(&current.url)
        } else {
            client.get(&current.url)
        };
        for (name, value) in &current.headers {
            request = request.header(name, value);
        }
        if !head && (start > 0 || end.is_some()) {
            // Byte ranges here are end exclusive; HTTP's are inclusive.
            let last = end.map_or_else(String::new, |end| end.saturating_sub(1).to_string());
            request = request.header(
                switchy_http::Header::Range.as_ref(),
                &format!("bytes={start}-{last}"),
            );
        }
        request.send().await.map_err(std::io::Error::other)
    }

    /// Sends a `GET` for bytes `start..end` (to the end when `None`), or a `HEAD` for the
    /// whole resource, to the current URL: renewed first when it's expiring, and once more
    /// when the upstream refuses it.
    ///
    /// # Errors
    ///
    /// * If the request can't be sent
    /// * If the upstream refuses it and the URL can't be renewed
    pub async fn send(
        &self,
        head: bool,
        start: u64,
        end: Option<u64>,
    ) -> Result<switchy_http::Response, std::io::Error> {
        self.renew_if_expiring().await;
        let response = self.send_once(head, start, end).await?;
        let status = u16::from(response.status());
        if !is_refused(status) || self.refresh.is_none() {
            return Ok(response);
        }
        log::debug!(
            "RemoteLocation: {} refused with {status}; resolving it again",
            redacted(&self.url())
        );
        self.renew().await?;
        self.send_once(head, start, end).await
    }

    /// Sends a `GET` for bytes `start..end` (see [`Self::send`]) and checks the answer:
    /// `206`, or `200` for a request from the start.
    ///
    /// # Errors
    ///
    /// * If the request fails, or is answered with another status ([`UnexpectedStatus`])
    pub async fn get_range(
        &self,
        start: u64,
        end: Option<u64>,
    ) -> Result<switchy_http::Response, std::io::Error> {
        let response = self.send(false, start, end).await?;
        let status = u16::from(response.status());
        if status == 206 || (status == 200 && start == 0) {
            return Ok(response);
        }
        Err(std::io::Error::other(UnexpectedStatus {
            url: redacted(&self.url()),
            start,
            status,
        }))
    }

    /// The resource's length from a `HEAD` (see [`Self::send`]), when the upstream says.
    ///
    /// # Errors
    ///
    /// * If the request fails, or is answered with an error status
    pub async fn len(&self) -> Result<Option<u64>, std::io::Error> {
        let mut response = self.send(true, 0, None).await?;
        let status = u16::from(response.status());
        if status >= 400 {
            return Err(std::io::Error::other(UnexpectedStatus {
                url: redacted(&self.url()),
                start: 0,
                status,
            }));
        }
        response
            .headers()
            .get(switchy_http::Header::ContentLength.as_ref())
            .map(|value| value.parse::<u64>())
            .transpose()
            .map_err(std::io::Error::other)
    }
}

/// Fetches a remote source's ranges for the pipeline's HTTP source through its
/// [`RemoteLocation`] (the URL it is asked for is the location's, as it was when the
/// source started).
#[derive(Debug, Clone)]
pub struct RefreshingFetcher {
    location: RemoteLocation,
}

impl RefreshingFetcher {
    /// A fetcher reading through `location`.
    #[must_use]
    pub const fn new(location: RemoteLocation) -> Self {
        Self { location }
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[async_trait::async_trait]
impl HttpFetcher for RefreshingFetcher {
    async fn fetch_range(
        &self,
        _url: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<Box<dyn futures::Stream<Item = Result<Bytes, BoxError>> + Send + Unpin>, BoxError>
    {
        let response = self.location.get_range(start, end).await?;
        Ok(Box::new(Box::pin(response.bytes_stream().map(|item| {
            item.map_err(|error| Box::new(error) as BoxError)
        }))))
    }

    async fn resource_len(&self, _url: &str) -> Result<Option<u64>, BoxError> {
        Ok(self.location.len().await?)
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_api::models::{AudioCodec, ContainerFormat, MediaRef};
    use pretty_assertions::assert_eq;

    use super::*;

    fn remote(
        url: &str,
        format: StreamFormat,
        expires_at: Option<SystemTime>,
    ) -> MediaStreamSource {
        MediaStreamSource::RemoteUrl {
            url: url.to_string(),
            format,
            media: MediaRef::video("abc", moosicbox_music_models::ApiSource::library()),
            headers: Some(vec![("x-token".to_string(), url.to_string())]),
            expires_at,
        }
    }

    fn webm() -> StreamFormat {
        StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus)
    }

    fn refresher(sources: Vec<MediaStreamSource>) -> SourceRefresher {
        let sources = Arc::new(Mutex::new(sources));
        SourceRefresher::new(move || {
            let next = sources.lock().unwrap().remove(0);
            Box::pin(async move { Ok(next) })
        })
    }

    #[test_log::test]
    fn refused_answers_are_the_ones_a_fresh_url_may_fix() {
        for status in [401, 403, 410] {
            assert!(is_refused(status), "{status}");
        }
        for status in [200, 206, 404, 416, 500, 503] {
            assert!(!is_refused(status), "{status}");
        }
    }

    #[test_log::test]
    fn only_a_remote_url_has_a_location() {
        let local = MediaStreamSource::LocalFilePath {
            path: "/music/a.flac".to_string(),
            format: webm(),
            media: MediaRef::track(1, moosicbox_music_models::ApiSource::library()),
        };
        assert!(RemoteLocation::new(&local, None).is_none());
        let location = RemoteLocation::new(&remote("https://a", webm(), None), None).unwrap();
        assert_eq!(location.url(), "https://a");
    }

    #[test_log::test]
    fn a_url_is_expiring_within_the_margin_of_its_expiry() {
        let now = SystemTime::now();
        let expires_at = now + Duration::from_secs(60);
        let location =
            RemoteLocation::new(&remote("https://a", webm(), Some(expires_at)), None).unwrap();
        assert!(!location.is_expiring_at(now));
        assert!(location.is_expiring_at(expires_at - RENEW_MARGIN));
        assert!(location.is_expiring_at(expires_at + Duration::from_secs(1)));
        let forever = RemoteLocation::new(&remote("https://a", webm(), None), None).unwrap();
        assert!(!forever.is_expiring_at(now + Duration::from_secs(1_000_000)));
    }

    #[test_log::test(switchy_async::test)]
    async fn renewing_takes_the_fresh_url_and_headers() {
        let later = SystemTime::now() + Duration::from_secs(3_600);
        let location = RemoteLocation::new(
            &remote("https://a", webm(), Some(SystemTime::now())),
            Some(refresher(vec![remote("https://b", webm(), Some(later))])),
        )
        .unwrap();

        location.renew().await.unwrap();

        let current = location.current();
        assert_eq!(current.url, "https://b");
        assert_eq!(
            current.headers,
            vec![("x-token".to_string(), "https://b".to_string())]
        );
        assert_eq!(current.expires_at, Some(later));
        assert!(!location.is_expiring_at(SystemTime::now()));
    }

    #[test_log::test(switchy_async::test)]
    async fn a_url_renews_only_as_the_same_bytes() {
        // Without a refresher
        let location = RemoteLocation::new(&remote("https://a", webm(), None), None).unwrap();
        assert!(location.renew().await.is_err());

        // In another format: a stream resuming at an offset can't switch encodings
        let location = RemoteLocation::new(
            &remote("https://a", webm(), None),
            Some(refresher(vec![remote(
                "https://b",
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac),
                None,
            )])),
        )
        .unwrap();
        let error = location.renew().await.unwrap_err();
        assert!(error.to_string().contains("instead of"), "{error}");
        assert_eq!(location.url(), "https://a");

        // No longer a remote URL
        let location = RemoteLocation::new(
            &remote("https://a", webm(), None),
            Some(refresher(vec![MediaStreamSource::LocalFilePath {
                path: "/a.webm".to_string(),
                format: webm(),
                media: MediaRef::track(1, moosicbox_music_models::ApiSource::library()),
            }])),
        )
        .unwrap();
        assert!(location.renew().await.is_err());
        assert_eq!(location.url(), "https://a");
    }
}
