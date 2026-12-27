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
//!
//! Bytes are fetched in bounded ranges of at most [`DEFAULT_CHUNK_SIZE`] (10 MiB) asked for
//! back to back ([`RemoteLocation::open_range`]), never with one open-ended request:
//! googlevideo paces any larger or open-ended request at about twice the format's bitrate
//! (spec/youtube Phase 0), and a bounded request is cheap to repeat. A stream cut short is
//! resumed where it stopped, and a URL refused between ranges is renewed, so a stream
//! carries on at the same byte offset from the URL resolved again.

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

use super::track::MediaSourceError;

/// How long before its own expiry a URL is renewed, so a request made with it still has
/// time to be answered.
pub const RENEW_MARGIN: Duration = Duration::from_secs(30);

/// The longest range one request asks for (10 MiB).
///
/// googlevideo serves a request for at most ~11 MiB at full speed, and paces anything
/// larger (or open-ended) at about twice the format's bitrate (spec/youtube Phase 0;
/// yt-dlp's `http_chunk_size` is the same 10 MiB).
pub const DEFAULT_CHUNK_SIZE: u64 = 10 * 1024 * 1024;

/// How many times in a row a stream is resumed after its upstream cut it short.
pub const MAX_RECONNECT_ATTEMPTS: usize = 3;

/// How many times one request renews a URL its upstream refused.
///
/// A URL resolved again and refused too is reported once more, so the source can tell
/// that resolving it again doesn't help (`YouTube`'s possibly outdated extractor).
pub const MAX_RENEWALS: usize = 2;

/// A future resolving a source again.
pub type RefreshFuture =
    Pin<Box<dyn Future<Output = Result<MediaStreamSource, std::io::Error>> + Send>>;

/// Why a remote source is resolved again.
#[derive(Debug, Clone)]
pub enum RenewReason {
    /// Its URL is (about to be) past its `expires_at`.
    Expiring,
    /// The upstream refused `source` (the source as it was resolved) with `status`
    /// (`401`, `403`, or `410`). A source that caches its URLs (`YouTube`'s extractions)
    /// must not hand the same one out again.
    Refused {
        /// The source whose URL was refused.
        source: Box<MediaStreamSource>,
        /// The status it was refused with.
        status: u16,
    },
}

/// Resolves a remote source again, for a fresh URL.
#[derive(Clone)]
pub struct SourceRefresher(Arc<dyn Fn(RenewReason) -> RefreshFuture + Send + Sync>);

impl SourceRefresher {
    /// A refresher calling `refresh` for each renewal, with why it's renewed.
    #[must_use]
    pub fn new(refresh: impl Fn(RenewReason) -> RefreshFuture + Send + Sync + 'static) -> Self {
        Self(Arc::new(refresh))
    }

    /// Resolves the source again, because of `reason`.
    ///
    /// # Errors
    ///
    /// * If resolving it fails
    pub async fn refresh(&self, reason: RenewReason) -> Result<MediaStreamSource, std::io::Error> {
        (self.0)(reason).await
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

/// Whether reading a source failed because the item isn't there (any more): anything that
/// caused `error` says so.
pub(crate) fn is_unavailable(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut next = Some(error);
    while let Some(error) = next {
        let source = error.downcast_ref::<MediaSourceError>();
        let answer = error.downcast_ref::<UnexpectedStatus>();
        if source.is_some_and(MediaSourceError::is_unavailable)
            || answer.is_some_and(|answer| matches!(answer.status, 404 | 410 | 451))
        {
            return true;
        }
        // The source of an I/O error is that of the error it wraps, not the error itself
        next = error.downcast_ref::<std::io::Error>().map_or_else(
            || error.source(),
            |error| error.get_ref().map(|error| error as _),
        );
    }
    false
}

/// An upstream answer with other bytes than the ones asked for.
#[derive(Debug, thiserror::Error)]
#[error("{url} answered a request for bytes from {start} with bytes from {answered}")]
pub struct WrongRange {
    /// The URL asked, without its query.
    pub url: String,
    /// Where the bytes asked for started.
    pub start: u64,
    /// Where the bytes it answered with start.
    pub answered: u64,
}

/// A resource whose content isn't what it was, by its length or validators (see
/// [`RemoteLocation::expecting`]).
#[derive(Debug, thiserror::Error)]
#[error("{url} has other content than before")]
pub struct ContentChanged {
    /// The URL asked, without its query.
    pub url: String,
}

/// What tells one version of a resource's content from another: its length, and the
/// validators its answers carry (`ETag`, `Last-Modified`), each when known.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContentIdentity {
    /// The content's length in bytes.
    pub len: Option<u64>,
    /// Its `ETag`.
    pub etag: Option<String>,
    /// When it was last modified, as the source says it.
    pub last_modified: Option<String>,
}

impl ContentIdentity {
    /// Whether nothing is known of the content.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len.is_none() && self.etag.is_none() && self.last_modified.is_none()
    }

    /// Whether `other` is known to be other content: something both know of differs.
    #[must_use]
    pub fn conflicts_with(&self, other: &Self) -> bool {
        fn differ<T: PartialEq>(a: Option<&T>, b: Option<&T>) -> bool {
            matches!((a, b), (Some(a), Some(b)) if a != b)
        }
        differ(self.len.as_ref(), other.len.as_ref())
            || differ(self.etag.as_ref(), other.etag.as_ref())
            || differ(self.last_modified.as_ref(), other.last_modified.as_ref())
    }

    /// Fills in what isn't known of the content from `other`.
    fn learn(&mut self, other: Self) {
        self.len = self.len.or(other.len);
        self.etag = self.etag.take().or(other.etag);
        self.last_modified = self.last_modified.take().or(other.last_modified);
    }
}

#[derive(Debug, Clone)]
struct Current {
    url: String,
    headers: Vec<(String, String)>,
    expires_at: Option<SystemTime>,
    format: StreamFormat,
    /// The source the URL was resolved as.
    source: MediaStreamSource,
    /// The resource's length and validators, once an answer said.
    identity: ContentIdentity,
}

/// A remote source's URL and request headers, renewed when they expire or are refused.
#[derive(Debug, Clone)]
pub struct RemoteLocation {
    current: Arc<Mutex<Current>>,
    refresh: Option<SourceRefresher>,
    chunk_size: u64,
    /// Whether every answer must be the same content ([`Self::expecting`]).
    unchanging: bool,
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
                source: source.clone(),
                identity: ContentIdentity::default(),
            })),
            refresh,
            chunk_size: DEFAULT_CHUNK_SIZE,
            unchanging: false,
        })
    }

    /// This location, fetching at most `chunk_size` bytes (at least one) per request
    /// instead of [`DEFAULT_CHUNK_SIZE`].
    #[must_use]
    pub fn with_chunk_size(mut self, chunk_size: u64) -> Self {
        self.chunk_size = chunk_size.max(1);
        self
    }

    /// This location, whose every answer must be the content `identity` describes (and,
    /// for what it doesn't say, the content the first answer has).
    ///
    /// An answer that is other content fails with [`ContentChanged`], so bytes kept from
    /// an earlier read (or an earlier range) are never continued with another content's.
    #[must_use]
    pub fn expecting(mut self, identity: ContentIdentity) -> Self {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .identity = identity;
        self.unchanging = true;
        self
    }

    /// What the answers so far said of the resource's content.
    #[must_use]
    pub fn identity(&self) -> ContentIdentity {
        self.current().identity
    }

    /// Takes note of what an answer says of the content.
    ///
    /// # Errors
    ///
    /// * [`ContentChanged`] if the content must not change and isn't what it was
    fn identify(&self, answered: ContentIdentity) -> Result<(), std::io::Error> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if self.unchanging && current.identity.conflicts_with(&answered) {
            return Err(std::io::Error::other(ContentChanged {
                url: redacted(&current.url),
            }));
        }
        current.identity.learn(answered);
        drop(current);
        Ok(())
    }

    /// The most bytes one request asks for.
    #[must_use]
    pub const fn chunk_size(&self) -> u64 {
        self.chunk_size
    }

    /// The resource's length, when an answer said.
    #[must_use]
    pub fn known_len(&self) -> Option<u64> {
        self.current().identity.len
    }

    fn learn_len(&self, len: u64) {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .identity
            .len = Some(len);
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

    /// Replaces the URL with a freshly resolved one, because of `reason`.
    ///
    /// # Errors
    ///
    /// * If there is no refresher, or resolving the source again fails
    /// * If the source isn't a remote URL anymore, or is in another format
    pub async fn renew(&self, reason: RenewReason) -> Result<(), std::io::Error> {
        let Some(refresh) = &self.refresh else {
            return Err(std::io::Error::other(format!(
                "{} can't be resolved again",
                redacted(&self.url())
            )));
        };
        let renewed = refresh.refresh(reason).await?;
        let MediaStreamSource::RemoteUrl {
            ref url,
            format,
            ref headers,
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
            redacted(url)
        );
        // The same format is the same bytes: the length carries over.
        *current = Current {
            url: url.clone(),
            headers: headers.clone().unwrap_or_default(),
            expires_at,
            format,
            identity: current.identity.clone(),
            source: renewed,
        };
        drop(current);
        Ok(())
    }

    async fn renew_if_expiring(&self) {
        if self.refresh.is_some()
            && self.is_expiring_at(SystemTime::now())
            && let Err(error) = self.renew(RenewReason::Expiring).await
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
    /// whole resource, to the current URL: renewed first when it's expiring, and when the
    /// upstream refuses it (up to [`MAX_RENEWALS`] times).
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
        let mut response = self.send_once(head, start, end).await?;
        for _ in 0..MAX_RENEWALS {
            let status = u16::from(response.status());
            if !is_refused(status) || self.refresh.is_none() {
                break;
            }
            log::debug!(
                "RemoteLocation: {} refused with {status}; resolving it again",
                redacted(&self.url())
            );
            // A URL resolved again and refused too is reported as well: a source that
            // caches its URLs (`YouTube`) then gives up on it rather than retrying forever.
            let source = Box::new(self.current().source);
            self.renew(RenewReason::Refused { source, status }).await?;
            response = self.send_once(head, start, end).await?;
        }
        Ok(response)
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
        let len = response
            .headers()
            .get(switchy_http::Header::ContentLength.as_ref())
            .map(|value| value.parse::<u64>())
            .transpose()
            .map_err(std::io::Error::other)?;
        if let Some(len) = len {
            self.learn_len(len);
        }
        Ok(len)
    }

    /// Bytes `start..end` (to the resource's end when `None`) as a stream, fetched in
    /// ranges of at most [`Self::chunk_size`] bytes asked for back to back.
    ///
    /// The first range is asked for before this returns, so a source that can't be read
    /// fails here rather than mid stream. A range cut short is asked for again from where
    /// it stopped (up to [`MAX_RECONNECT_ATTEMPTS`] times in a row), and every request is
    /// renewed when its URL is expiring or refused (see [`Self::send`]), so a stream
    /// resumes at its byte offset from a URL resolved again. A request that fails even so
    /// ends the stream with its error.
    ///
    /// # Errors
    ///
    /// * If the first range can't be requested, or is answered with an unusable status
    ///   ([`UnexpectedStatus`]: anything but `206`, or `200` for a request from the start)
    ///   or with other bytes ([`WrongRange`])
    pub async fn open_range(
        &self,
        start: u64,
        end: Option<u64>,
    ) -> Result<RemoteByteStream, std::io::Error> {
        let mut chunked = Chunked {
            location: self.clone(),
            offset: start,
            end,
            response: None,
            failures: 0,
            done: false,
        };
        match chunked.request().await? {
            Some(response) => chunked.response = Some(response),
            None => chunked.done = true,
        }
        Ok(Box::pin(futures::stream::unfold(
            chunked,
            |mut chunked| async move { chunked.next().await.map(|item| (item, chunked)) },
        )))
    }
}

/// A remote source's bytes, ending with an error if fetching them failed.
pub type RemoteByteStream =
    Pin<Box<dyn futures::Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

type HttpBytes = Pin<Box<dyn futures::Stream<Item = Result<Bytes, switchy_http::Error>> + Send>>;

/// One range request being read: its body, and where its bytes end (exclusive; `None`
/// for an answer that ignored the range and sends the resource to its end).
struct Ranged {
    body: HttpBytes,
    end: Option<u64>,
}

/// The state of [`RemoteLocation::open_range`]'s stream.
struct Chunked {
    location: RemoteLocation,
    /// The next byte to read.
    offset: u64,
    /// Where the bytes wanted end (exclusive), `None` for the resource's end.
    end: Option<u64>,
    response: Option<Ranged>,
    /// Consecutive failures to resume.
    failures: usize,
    done: bool,
}

/// The total of a `Content-Range: bytes a-b/total` (`None` for `*`).
fn content_range_total(value: &str) -> Option<u64> {
    value.rsplit_once('/')?.1.trim().parse().ok()
}

/// Where the bytes of a `Content-Range: bytes a-b/total` start (`a`).
fn content_range_start(value: &str) -> Option<u64> {
    let (range, _) = value.rsplit_once('/')?;
    let (first, _) = range.rsplit_once('-')?;
    first.rsplit(' ').next()?.parse().ok()
}

/// Where the bytes of a `Content-Range: bytes a-b/total` end (`b + 1`).
fn content_range_end(value: &str) -> Option<u64> {
    let (range, _) = value.rsplit_once('/')?;
    let last: u64 = range.rsplit_once('-')?.1.trim().parse().ok()?;
    last.checked_add(1)
}

impl Chunked {
    /// Where the bytes read end: the end wanted, else the resource's length when known.
    fn limit(&self) -> Option<u64> {
        self.end.or_else(|| self.location.known_len())
    }

    /// Asks for the next range from [`Self::offset`]; `None` when there is nothing left.
    // `&mut`: borrowed across an await, `&self` would need the response body to be `Sync`.
    #[allow(clippy::needless_pass_by_ref_mut)]
    async fn request(&mut self) -> Result<Option<Ranged>, std::io::Error> {
        let limit = self.limit();
        if limit.is_some_and(|limit| self.offset >= limit) {
            return Ok(None);
        }
        let chunk_end = self
            .offset
            .saturating_add(self.location.chunk_size)
            .min(limit.unwrap_or(u64::MAX));
        let mut response = self
            .location
            .send(false, self.offset, Some(chunk_end))
            .await?;
        let status = u16::from(response.status());
        let header = |response: &mut switchy_http::Response, name: &str| {
            response.headers().get(name).cloned()
        };
        match status {
            206 => {
                let content_range = header(&mut response, "content-range");
                if let Some(answered) = content_range.as_deref().and_then(content_range_start)
                    && answered != self.offset
                {
                    return Err(std::io::Error::other(WrongRange {
                        url: redacted(&self.location.url()),
                        start: self.offset,
                        answered,
                    }));
                }
                let total = content_range.as_deref().and_then(content_range_total);
                self.location.identify(ContentIdentity {
                    len: total,
                    etag: header(&mut response, "etag"),
                    last_modified: header(&mut response, "last-modified"),
                })?;
                if let Some(total) = total {
                    self.location.learn_len(total);
                } else if let Some(end) = content_range.as_deref().and_then(content_range_end)
                    && end < chunk_end
                {
                    // Fewer bytes than asked for: the resource ends there.
                    self.location.learn_len(end);
                }
                Ok(Some(Ranged {
                    body: Box::pin(response.bytes_stream()),
                    end: Some(chunk_end.min(self.location.known_len().unwrap_or(u64::MAX))),
                }))
            }
            // The range was ignored: the whole resource, which is what was asked for
            // when reading from the start.
            200 if self.offset == 0 => {
                let len = header(&mut response, switchy_http::Header::ContentLength.as_ref())
                    .and_then(|value| value.trim().parse().ok());
                self.location.identify(ContentIdentity {
                    len,
                    etag: header(&mut response, "etag"),
                    last_modified: header(&mut response, "last-modified"),
                })?;
                if let Some(len) = len {
                    self.location.learn_len(len);
                }
                Ok(Some(Ranged {
                    body: Box::pin(response.bytes_stream()),
                    end: None,
                }))
            }
            // Past the end of a resource whose length wasn't known: it ended before here.
            416 if limit.is_none() => {
                if let Some(total) = header(&mut response, "content-range")
                    .as_deref()
                    .and_then(content_range_total)
                {
                    self.location.learn_len(total);
                }
                Ok(None)
            }
            _ => Err(std::io::Error::other(UnexpectedStatus {
                url: redacted(&self.location.url()),
                start: self.offset,
                status,
            })),
        }
    }

    /// Gives up on the range being read, cut short by `cause`: it's asked for again from
    /// where it stopped, unless that failed too often in a row.
    fn resume_after(&mut self, cause: std::io::Error) -> Result<(), std::io::Error> {
        self.response = None;
        if self.failures >= MAX_RECONNECT_ATTEMPTS {
            return Err(cause);
        }
        self.failures += 1;
        log::warn!(
            "RemoteLocation: {} interrupted at byte {} (attempt {}/{MAX_RECONNECT_ATTEMPTS}): {cause}",
            redacted(&self.location.url()),
            self.offset,
            self.failures,
        );
        Ok(())
    }

    async fn next(&mut self) -> Option<Result<Bytes, std::io::Error>> {
        loop {
            if self.done {
                return None;
            }
            let Some(response) = &mut self.response else {
                match self.request().await {
                    Ok(Some(response)) => {
                        self.response = Some(response);
                        continue;
                    }
                    Ok(None) => {
                        self.done = true;
                        return None;
                    }
                    // A request that fails (the upstream refuses it even from a URL
                    // resolved again, or can't be reached) ends the stream: asking again
                    // would only resolve the source again and again.
                    Err(error) => {
                        self.done = true;
                        return Some(Err(error));
                    }
                }
            };
            let response_end = response.end;
            match response.body.next().await {
                Some(Ok(mut bytes)) => {
                    let bound = match (response_end, self.end) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                    if let Some(bound) = bound {
                        let remaining = bound.saturating_sub(self.offset);
                        if remaining == 0 {
                            self.response = None;
                            continue;
                        }
                        if bytes.len() as u64 > remaining {
                            bytes.truncate(usize::try_from(remaining).unwrap_or(bytes.len()));
                        }
                    }
                    if bytes.is_empty() {
                        continue;
                    }
                    self.failures = 0;
                    self.offset += bytes.len() as u64;
                    if bound.is_some_and(|bound| self.offset >= bound) {
                        self.response = None;
                    }
                    return Some(Ok(bytes));
                }
                Some(Err(error)) => {
                    if let Err(error) = self.resume_after(std::io::Error::other(error)) {
                        self.done = true;
                        return Some(Err(error));
                    }
                }
                None => {
                    let short = match response_end {
                        // A range ends where it was asked to.
                        Some(end) => self.offset < end,
                        // The whole resource: it ended, short of the end wanted if any.
                        None => {
                            if let Some(end) = self.end
                                && self.offset < end
                            {
                                true
                            } else {
                                self.location.learn_len(self.offset);
                                false
                            }
                        }
                    };
                    if !short {
                        self.response = None;
                        continue;
                    }
                    let cause = std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!("the upstream ended early at byte {}", self.offset),
                    );
                    if let Err(error) = self.resume_after(cause) {
                        self.done = true;
                        return Some(Err(error));
                    }
                }
            }
        }
    }
}

/// Fetches a remote source's ranges for the pipeline's HTTP source through its
/// [`RemoteLocation`].
///
/// The URL it is asked for is the location's, as it was when the source started. The
/// pipeline's reads are open-ended; they're fetched in bounded ranges asked for back to
/// back ([`RemoteLocation::open_range`]).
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
        let stream = self.location.open_range(start, end).await?;
        Ok(Box::new(stream.map(|item| {
            item.map_err(|error| Box::new(error) as BoxError)
        })))
    }

    async fn resource_len(&self, _url: &str) -> Result<Option<u64>, BoxError> {
        if let Some(len) = self.location.known_len() {
            return Ok(Some(len));
        }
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
        SourceRefresher::new(move |_| {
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
    fn content_is_other_content_when_something_known_of_both_differs() {
        let identity = |len: Option<u64>, etag: Option<&str>| ContentIdentity {
            len,
            etag: etag.map(str::to_string),
            last_modified: None,
        };
        let known = identity(Some(10), Some("a"));
        assert!(!known.conflicts_with(&known));
        assert!(!known.conflicts_with(&identity(None, Some("a"))));
        assert!(!known.conflicts_with(&identity(None, None)));
        assert!(known.conflicts_with(&identity(Some(11), Some("a"))));
        assert!(known.conflicts_with(&identity(Some(10), Some("b"))));

        // Only a location expecting its content minds
        let location = || RemoteLocation::new(&remote("https://a?key", webm(), None), None);
        let expecting = location().unwrap().expecting(known);
        expecting.identify(identity(Some(10), None)).unwrap();
        let error = expecting.identify(identity(None, Some("b"))).unwrap_err();
        let changed = error.get_ref().unwrap().downcast_ref::<ContentChanged>();
        assert_eq!(changed.unwrap().url, "https://a");
        let any = location().unwrap();
        any.identify(identity(None, Some("a"))).unwrap();
        any.identify(identity(None, Some("b"))).unwrap();
        assert_eq!(any.identity(), identity(None, Some("a")));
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

        location.renew(RenewReason::Expiring).await.unwrap();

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
        assert!(location.renew(RenewReason::Expiring).await.is_err());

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
        let error = location.renew(RenewReason::Expiring).await.unwrap_err();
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
        assert!(location.renew(RenewReason::Expiring).await.is_err());
        assert_eq!(location.url(), "https://a");
    }

    /// What [`serve`]'s handler answers: a status, headers, and a body.
    type Answer = (u16, Vec<(String, String)>, Vec<u8>);

    /// A minimal HTTP server answering every request with `handler(path, range)` (the
    /// `Range` header's value), recording each as `"<path> <range>"`.
    fn serve(
        handler: impl Fn(&str, Option<&str>) -> Answer + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(vec![]));
        let handler = Arc::new(handler);
        {
            let requests = Arc::clone(&requests);
            std::thread::spawn(move || {
                for socket in listener.incoming() {
                    let Ok(mut socket) = socket else { return };
                    let requests = Arc::clone(&requests);
                    let handler = Arc::clone(&handler);
                    std::thread::spawn(move || {
                        socket
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let mut request = vec![];
                        let mut byte = [0];
                        while !request.ends_with(b"\r\n\r\n") {
                            if socket.read_exact(&mut byte).is_err() {
                                return;
                            }
                            request.push(byte[0]);
                        }
                        let request = String::from_utf8(request).unwrap();
                        let path = request.split(' ').nth(1).unwrap().to_string();
                        let range = request
                            .lines()
                            .filter_map(|line| line.split_once(':'))
                            .find(|(name, _)| name.eq_ignore_ascii_case("range"))
                            .map(|(_, value)| value.trim().to_string());
                        requests
                            .lock()
                            .unwrap()
                            .push(format!("{path} {}", range.clone().unwrap_or_default()));
                        let (status, headers, body) = handler(&path, range.as_deref());
                        let mut head = format!(
                            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                            body.len()
                        );
                        for (name, value) in headers {
                            head.push_str(&name);
                            head.push_str(": ");
                            head.push_str(&value);
                            head.push_str("\r\n");
                        }
                        head.push_str("\r\n");
                        let _ = socket.write_all(head.as_bytes());
                        let _ = socket.write_all(&body);
                    });
                }
            });
        }
        (address, requests)
    }

    /// Answers `range` of `file` like googlevideo: `206` with `Content-Range` (its total
    /// left out when `with_total` is false), `416` past the end, `200` without a range.
    fn ranged(file: &[u8], range: Option<&str>, with_total: bool) -> Answer {
        let len = file.len();
        let Some((first, last)) = range
            .and_then(|range| range.strip_prefix("bytes="))
            .and_then(|range| range.split_once('-'))
        else {
            return (200, vec![], file.to_vec());
        };
        let first = first.parse::<usize>().unwrap();
        if first >= len {
            return (
                416,
                vec![("Content-Range".to_string(), format!("bytes */{len}"))],
                vec![],
            );
        }
        let end = last
            .parse::<usize>()
            .map_or(len, |last| (last + 1).min(len));
        let total = if with_total {
            len.to_string()
        } else {
            "*".to_string()
        };
        (
            206,
            vec![(
                "Content-Range".to_string(),
                format!("bytes {first}-{}/{total}", end - 1),
            )],
            file[first..end].to_vec(),
        )
    }

    const FILE: &[u8] = b"abcdefghijklmnopqrstuvwxy";

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    async fn collect(stream: RemoteByteStream) -> Result<Vec<u8>, std::io::Error> {
        let mut bytes = vec![];
        let mut stream = stream;
        while let Some(chunk) = stream.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        Ok(bytes)
    }

    #[test_log::test]
    fn bytes_are_fetched_in_bounded_ranges_back_to_back() {
        let (address, requests) = serve(|_, range| ranged(FILE, range, true));
        let location = RemoteLocation::new(&remote(&format!("{address}/a"), webm(), None), None)
            .unwrap()
            .with_chunk_size(10);
        let bytes = block_on(async { collect(location.open_range(0, None).await?).await }).unwrap();
        assert_eq!(bytes, FILE);
        // The first answer names the length: the last range stops at it.
        assert_eq!(
            *requests.lock().unwrap(),
            ["/a bytes=0-9", "/a bytes=10-19", "/a bytes=20-24"]
        );
        assert_eq!(location.known_len(), Some(25));
        assert_eq!(location.chunk_size(), 10);
    }

    #[test_log::test]
    fn a_range_is_fetched_within_its_bounds() {
        let (address, requests) = serve(|_, range| ranged(FILE, range, true));
        let location = RemoteLocation::new(&remote(&format!("{address}/a"), webm(), None), None)
            .unwrap()
            .with_chunk_size(10);
        let bytes =
            block_on(async { collect(location.open_range(5, Some(17)).await?).await }).unwrap();
        assert_eq!(bytes, &FILE[5..17]);
        assert_eq!(
            *requests.lock().unwrap(),
            ["/a bytes=5-14", "/a bytes=15-16"]
        );

        // An empty range asks for nothing.
        requests.lock().unwrap().clear();
        let bytes =
            block_on(async { collect(location.open_range(25, None).await?).await }).unwrap();
        assert_eq!(bytes, b"");
        assert!(requests.lock().unwrap().is_empty());
    }

    #[test_log::test]
    fn a_resource_of_unknown_length_ends_where_the_upstream_says() {
        // No total in `Content-Range`: the range past the end is refused with `416`.
        let (address, requests) = serve(|_, range| ranged(FILE, range, false));
        let location = RemoteLocation::new(&remote(&format!("{address}/a"), webm(), None), None)
            .unwrap()
            .with_chunk_size(10);
        let bytes = block_on(async { collect(location.open_range(0, None).await?).await }).unwrap();
        assert_eq!(bytes, FILE);
        // The last range is short: the resource ends there.
        assert_eq!(
            *requests.lock().unwrap(),
            ["/a bytes=0-9", "/a bytes=10-19", "/a bytes=20-29"]
        );
        assert_eq!(location.known_len(), Some(25));

        // Starting past the end, the upstream's `416` ends it.
        let location = RemoteLocation::new(&remote(&format!("{address}/a"), webm(), None), None)
            .unwrap()
            .with_chunk_size(10);
        requests.lock().unwrap().clear();
        let bytes =
            block_on(async { collect(location.open_range(30, None).await?).await }).unwrap();
        assert_eq!(bytes, b"");
        assert_eq!(*requests.lock().unwrap(), ["/a bytes=30-39"]);
        assert_eq!(location.known_len(), Some(25));
    }

    #[test_log::test]
    fn a_range_that_starts_elsewhere_is_not_read() {
        let (address, _) = serve(|_, range| {
            // Two bytes early, but for the first range
            let range = range.map(|range| range.replace("bytes=10-", "bytes=8-"));
            ranged(FILE, range.as_deref(), true)
        });
        let location = RemoteLocation::new(&remote(&address, webm(), None), None)
            .unwrap()
            .with_chunk_size(10);

        let error = block_on(async { collect(location.open_range(0, None).await?).await })
            .expect_err("the second range is not the one asked for");
        let wrong = error
            .get_ref()
            .and_then(|error| error.downcast_ref::<WrongRange>())
            .unwrap();
        assert_eq!((wrong.start, wrong.answered), (10, 8));

        assert_eq!(content_range_start("bytes 5-9/10"), Some(5));
        assert_eq!(content_range_start("bytes */10"), None);
        assert_eq!(content_range_start("nonsense"), None);
    }

    #[test_log::test]
    fn an_upstream_ignoring_ranges_is_read_from_the_start_only() {
        let (address, requests) = serve(|_, _| (200, vec![], FILE.to_vec()));
        let location = RemoteLocation::new(&remote(&format!("{address}/a"), webm(), None), None)
            .unwrap()
            .with_chunk_size(10);
        // From the start, the whole resource is what was asked for.
        let bytes = block_on(async { collect(location.open_range(0, None).await?).await }).unwrap();
        assert_eq!(bytes, FILE);
        assert_eq!(*requests.lock().unwrap(), ["/a bytes=0-9"]);
        // From anywhere else it's the wrong bytes.
        let error = block_on(location.open_range(5, None)).err().unwrap();
        let status = error
            .get_ref()
            .and_then(|error| error.downcast_ref::<UnexpectedStatus>())
            .map(|error| error.status);
        assert_eq!(status, Some(200), "{error}");
    }

    #[test_log::test]
    fn a_refused_range_renews_the_url_and_resumes_at_its_offset() {
        // `/a` serves its first range, then refuses; `/b` serves everything.
        let served_a = Arc::new(Mutex::new(0));
        let (address, requests) = {
            let served_a = Arc::clone(&served_a);
            serve(move |path, range| {
                if path == "/a" {
                    let mut served = served_a.lock().unwrap();
                    *served += 1;
                    if *served > 1 {
                        return (403, vec![], vec![]);
                    }
                }
                ranged(FILE, range, true)
            })
        };
        let reasons = Arc::new(Mutex::new(vec![]));
        let refresher = {
            let reasons = Arc::clone(&reasons);
            let fresh = remote(&format!("{address}/b"), webm(), None);
            SourceRefresher::new(move |reason| {
                let reason = match reason {
                    RenewReason::Expiring => "expiring".to_string(),
                    RenewReason::Refused { source, status } => {
                        let MediaStreamSource::RemoteUrl { url, .. } = *source else {
                            unreachable!()
                        };
                        format!("{status} {}", url.rsplit('/').next().unwrap())
                    }
                };
                reasons.lock().unwrap().push(reason);
                let fresh = fresh.clone();
                Box::pin(async move { Ok(fresh) })
            })
        };
        let location = RemoteLocation::new(
            &remote(&format!("{address}/a"), webm(), None),
            Some(refresher),
        )
        .unwrap()
        .with_chunk_size(10);
        let bytes = block_on(async { collect(location.open_range(0, None).await?).await }).unwrap();
        assert_eq!(bytes, FILE);
        assert_eq!(
            *requests.lock().unwrap(),
            [
                "/a bytes=0-9",
                "/a bytes=10-19",
                "/b bytes=10-19",
                "/b bytes=20-24"
            ]
        );
        // The refresher heard which source was refused.
        assert_eq!(*reasons.lock().unwrap(), ["403 a"]);
        assert_eq!(location.url(), format!("{address}/b"));
    }

    #[test_log::test]
    fn a_url_refused_again_after_renewal_fails_the_stream() {
        let (address, _requests) = serve(|path, range| {
            if path == "/a" && range != Some("bytes=0-9") {
                return (403, vec![], vec![]);
            }
            ranged(FILE, range, true)
        });
        let renewals = Arc::new(Mutex::new(0));
        let refresher = {
            let stale = remote(&format!("{address}/a"), webm(), None);
            let renewals = Arc::clone(&renewals);
            SourceRefresher::new(move |_| {
                *renewals.lock().unwrap() += 1;
                let stale = stale.clone();
                Box::pin(async move { Ok(stale) })
            })
        };
        let location = RemoteLocation::new(
            &remote(&format!("{address}/a"), webm(), None),
            Some(refresher),
        )
        .unwrap()
        .with_chunk_size(10);
        let error =
            block_on(async { collect(location.open_range(0, None).await?).await }).unwrap_err();
        assert!(error.to_string().contains("403"), "{error}");
        // The URL resolved again and refused was reported too, then given up on.
        assert_eq!(*renewals.lock().unwrap(), MAX_RENEWALS);
    }
}
