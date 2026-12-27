//! An HTTP byte stream as an audio pipeline source (spec/audio-pipeline Phase 5).
//!
//! [`HttpRangeSource`] is an [`AsyncSource`]: it fetches the resource with a ranged GET from
//! its current offset and emits the body as byte chunks. A seek drops the request in
//! flight and starts a new ranged GET at the target, so a demuxer reading it through a
//! `BlockingByteReader` can seek anywhere. It never hangs and never silently truncates: a
//! stall (with a timeout set), a transport error, a server error, or a body that ends
//! before the known length makes it ask again from the byte it is at (with reconnects
//! allowed, see [`HttpRangeSource::with_max_reconnects`]), and at last fails it: with
//! [`ErrorKind::Unreachable`] if the server doesn't answer, or can't serve now, else (it
//! refuses the request, or its body breaks off each time) with an I/O error. A server that
//! won't continue at a byte offset, as for a transcode, or has another resource there by
//! now, fails it with [`ErrorKind::Seek`]: only opening the stream anew at a time helps then.

use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll, ready},
    time::Duration,
};

use bytes::Bytes;
use futures::{Stream, StreamExt as _};
use moosicbox_audio_pipeline::{
    AsyncSource, ByteChunk, Data, Emitter, ErrorKind, FormatInfo, PipelineError, Pull, Result,
    SeekTarget, SourceCaps,
    models::{ByteFormat, Epoch, Format, NodeDescriptor, PortKind},
    segment::source_descriptor,
};

use crate::http_fetcher::{DefaultHttpFetcher, HttpFetcher, RefusedRange};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Body = Box<dyn Stream<Item = std::result::Result<Bytes, BoxError>> + Send + Unpin>;
type Fetch = Pin<Box<dyn Future<Output = std::result::Result<Body, BoxError>> + Send>>;
type Timer = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Why reading a resource failed. It keeps the cause, so a reader of the pipeline can tell
/// an answer of the server from a lost connection.
#[derive(Debug, thiserror::Error)]
#[error("reading {url}: {source}")]
struct ReadError {
    url: String,
    source: BoxError,
}

fn timer(duration: Duration) -> Timer {
    Box::pin(switchy_async::time::sleep(duration))
}

/// How long to wait before attempt `attempt` (from 1) to reach a server again.
///
/// The first goes at once (an idle connection was closed), and the pauses then grow from
/// half a second to eight, so eight attempts bridge half a minute.
#[must_use]
pub const fn reconnect_pause(attempt: usize) -> Duration {
    match attempt {
        0 | 1 => Duration::ZERO,
        2 => Duration::from_millis(500),
        3 => Duration::from_secs(1),
        4 => Duration::from_secs(2),
        5 => Duration::from_secs(4),
        _ => Duration::from_secs(8),
    }
}

/// Live telemetry captured from an HTTP track stream (response provenance headers
/// and in-memory byte cache fill).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpSourceTelemetry {
    /// Selected response headers (`x-moosicbox-transcode-tier`, `x-moosicbox-source-origin`,
    /// `x-moosicbox-source-format`, `x-moosicbox-served-format`, `content-type`).
    pub headers: BTreeMap<String, String>,
    /// Bytes currently held in `HttpRangeSource`'s active-track memory cache.
    pub cached_bytes: usize,
    /// Total length of the HTTP body in bytes, once known (from header or clean EOF).
    pub total_bytes: Option<u64>,
}

/// Fetches ranges with the given request headers (authentication, profiles).
///
/// It refuses a server that ignores a range: a `200` with the whole body for a request
/// past byte 0 would otherwise be read as the bytes from that offset. It also refuses the
/// part there is so far of a resource still being made (a `Content-Range` of unknown
/// length): where that stops would otherwise be taken for the end. And it refuses bytes from
/// elsewhere than asked for, or of another version of the resource than the answers before
/// (it was replaced meanwhile), so the two are never joined.
#[derive(Debug, Clone, Default)]
pub struct HeaderHttpFetcher {
    headers: Vec<(String, String)>,
    /// The version of each URL's resource that the answers so far were of.
    versions: Arc<Mutex<BTreeMap<String, Version>>>,
    telemetry: Option<Arc<Mutex<HttpSourceTelemetry>>>,
}

impl HeaderHttpFetcher {
    /// A fetcher sending `headers` with every request.
    #[must_use]
    pub fn new(headers: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            headers: headers.into_iter().collect(),
            versions: Arc::default(),
            telemetry: None,
        }
    }

    /// Records server provenance headers into `telemetry` when responses arrive.
    #[must_use]
    pub fn with_telemetry(mut self, telemetry: Arc<Mutex<HttpSourceTelemetry>>) -> Self {
        self.telemetry = Some(telemetry);
        self
    }
}

/// What tells one version of a resource from another, as far as an answer says.
#[derive(Debug, Clone, Default)]
struct Version {
    len: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
}

impl Version {
    /// Fills in what isn't known yet from `answered`; `false` if that is another version.
    fn learn(&mut self, answered: Self) -> bool {
        fn learn<T: PartialEq>(known: &mut Option<T>, answered: Option<T>) -> bool {
            if known.is_none() {
                *known = answered;
                return true;
            }
            answered.is_none() || *known == answered
        }
        learn(&mut self.len, answered.len)
            && learn(&mut self.etag, answered.etag)
            && learn(&mut self.last_modified, answered.last_modified)
    }
}

/// The start and the total (`None` for `*`) of a `Content-Range: bytes start-end/total`.
fn content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    Some((start.trim().parse().ok()?, total.trim().parse().ok()))
}

const PROVENANCE_HEADERS: &[&str] = &[
    "x-moosicbox-transcode-tier",
    "x-moosicbox-source-origin",
    "x-moosicbox-source-format",
    "x-moosicbox-served-format",
    "content-type",
];

#[async_trait::async_trait]
impl HttpFetcher for HeaderHttpFetcher {
    async fn fetch_range(
        &self,
        url: &str,
        start: u64,
        end: Option<u64>,
    ) -> std::result::Result<Body, BoxError> {
        let mut request = switchy_http::Client::new().get(url);
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        if start > 0 || end.is_some() {
            let last = end.map_or_else(String::new, |end| end.saturating_sub(1).to_string());
            request = request.header("Range", &format!("bytes={start}-{last}"));
        }
        let mut response = request.send().await?;
        let status = response.status();
        let is_partial = match status {
            switchy_http::models::StatusCode::PartialContent => true,
            switchy_http::models::StatusCode::Ok if start == 0 => false,
            status => return Err(RefusedRange::status(url, start, status).into()),
        };
        let mut header = |name: &str| response.headers().get(name).cloned();
        let mut len = None;
        if !is_partial {
            len = header("content-length").and_then(|len| len.trim().parse().ok());
        } else if let Some((answered, total)) =
            header("content-range").as_deref().and_then(content_range)
        {
            if answered != start {
                let answer = format!("those from {answered}");
                return Err(RefusedRange::other(url, start, answer).into());
            }
            if start > 0 && end.is_none() && total.is_none() {
                return Err(RefusedRange::unfinished(url, start).into());
            }
            len = total;
        }
        let version = Version {
            len,
            etag: header("etag"),
            last_modified: header("last-modified"),
        };
        let is_same = self
            .versions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(url.to_string())
            .or_default()
            .learn(version);
        if !is_same {
            return Err(RefusedRange::other(url, start, "another version of the resource").into());
        }
        if let Some(telemetry) = &self.telemetry {
            let resp_headers = response.headers();
            if let Ok(mut guard) = telemetry.lock() {
                for &key in PROVENANCE_HEADERS {
                    if let Some(value) = resp_headers.get(key) {
                        guard.headers.insert(key.to_string(), value.clone());
                    }
                }
                if guard.total_bytes.is_none()
                    && let Some(len) = resp_headers
                        .get("content-length")
                        .and_then(|v| v.parse::<u64>().ok())
                    && start == 0
                {
                    guard.total_bytes = Some(len);
                }
            }
        }
        Ok(Box::new(Box::pin(response.bytes_stream().map(|item| {
            item.map_err(|error| Box::new(error) as BoxError)
        }))))
    }

    async fn resource_len(&self, url: &str) -> std::result::Result<Option<u64>, BoxError> {
        crate::http_fetcher::probe_resource_len(url, &self.headers).await
    }
}

/// Streams an HTTP resource by ranged GETs, seekable by byte offset.
pub struct HttpRangeSource<F: HttpFetcher = DefaultHttpFetcher> {
    url: String,
    fetcher: F,
    format: ByteFormat,
    position: u64,
    stall_timeout: Option<Duration>,
    max_reconnects: usize,
    consecutive_failures: usize,
    cache_limit: usize,
    cached_bytes: usize,
    cache: BTreeMap<u64, Bytes>,
    telemetry: Option<Arc<Mutex<HttpSourceTelemetry>>>,
    fetch: Option<Fetch>,
    body: Option<Body>,
    /// The wait before the next attempt to reach the server.
    pause: Option<Timer>,
    /// Runs out when the server has kept the source waiting for too long.
    stall: Option<Timer>,
    finished: bool,
}

impl HttpRangeSource<DefaultHttpFetcher> {
    /// Streams `url` (of `len` bytes, when known) with the default HTTP client.
    #[must_use]
    pub fn new(url: impl Into<String>, len: Option<u64>) -> Self {
        Self::with_fetcher(url, len, DefaultHttpFetcher)
    }
}

impl<F: HttpFetcher> HttpRangeSource<F> {
    /// Streams `url` with a custom fetcher (tests, other clients, [`HeaderHttpFetcher`]).
    #[must_use]
    pub fn with_fetcher(url: impl Into<String>, len: Option<u64>, fetcher: F) -> Self {
        Self {
            url: url.into(),
            fetcher,
            format: ByteFormat {
                len,
                ..ByteFormat::default()
            },
            position: 0,
            stall_timeout: None,
            max_reconnects: 0,
            consecutive_failures: 0,
            cache_limit: 0,
            cached_bytes: 0,
            cache: BTreeMap::new(),
            telemetry: None,
            fetch: None,
            body: None,
            pause: None,
            stall: None,
            finished: false,
        }
    }

    /// Retains up to `max_bytes` of downloaded track bytes in memory so seeks
    /// back into already-downloaded regions are served locally with zero
    /// network requests.
    #[must_use]
    pub const fn with_cache_limit(mut self, max_bytes: usize) -> Self {
        self.cache_limit = max_bytes;
        self
    }

    /// Publishes live byte-cache fill and total length into `telemetry`.
    #[must_use]
    pub fn with_telemetry(mut self, telemetry: Arc<Mutex<HttpSourceTelemetry>>) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    /// Gives up a request when the server, asked for data, sends none for `timeout`: the
    /// source reconnects, or fails.
    #[must_use]
    pub const fn with_stall_timeout(mut self, timeout: Duration) -> Self {
        self.stall_timeout = Some(timeout);
        self
    }

    /// Reconnects from the current byte offset up to `max_reconnects` consecutive times,
    /// with growing pauses (see [`reconnect_pause`]), when the server can't be reached,
    /// answers that it can't serve now, stalls, or drops the response body mid-stream.
    #[must_use]
    pub const fn with_max_reconnects(mut self, max_reconnects: usize) -> Self {
        self.max_reconnects = max_reconnects;
        self
    }

    /// Announces the body's MIME type (for the demuxer's format hint).
    #[must_use]
    pub fn with_mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.format.mime_type = Some(mime_type.into());
        self
    }

    /// Asks for the bytes from the current offset again, unless that failed too often
    /// already, or can't help: fails with `error` then.
    fn reconnect(&mut self, error: BoxError) -> Result<()> {
        // The server answered, and then its body broke off (rather than stalled)
        let broke_off = self.body.is_some() && self.stall.is_none();
        self.fetch = None;
        self.body = None;
        self.stall = None;
        let answer = error.downcast_ref::<RefusedRange>();
        let refused = answer.is_some_and(|answer| !answer.is_temporary());
        if refused || self.consecutive_failures >= self.max_reconnects {
            let kind = if refused && self.position > 0 {
                ErrorKind::Seek
            } else if refused || broke_off || answer.is_some_and(RefusedRange::is_client_error) {
                ErrorKind::Io
            } else {
                ErrorKind::Unreachable
            };
            let url = self.url.clone();
            return Err(PipelineError::from_source(
                kind,
                ReadError { url, source: error },
            ));
        }
        self.consecutive_failures += 1;
        log::warn!(
            "HttpRangeSource: at byte {} (reconnect {}/{}): {error}",
            self.position,
            self.consecutive_failures,
            self.max_reconnects,
        );
        let pause = reconnect_pause(self.consecutive_failures);
        self.pause = (!pause.is_zero()).then(|| timer(pause));
        Ok(())
    }

    /// Polls whether the server, which has nothing to give yet, has stalled.
    fn poll_stalled(&mut self, cx: &mut Context<'_>) -> Poll<BoxError> {
        let Some(timeout) = self.stall_timeout else {
            return Poll::Pending;
        };
        let stall = self.stall.get_or_insert_with(|| timer(timeout));
        ready!(stall.as_mut().poll(cx));
        Poll::Ready(format!("no data for {} s", timeout.as_secs_f64()).into())
    }

    fn start_fetch(&mut self) {
        let fetcher = self.fetcher.clone();
        let url = self.url.clone();
        let start = self.position;
        self.body = None;
        self.fetch = Some(Box::pin(async move {
            fetcher.fetch_range(&url, start, None).await
        }));
    }

    fn cache_insert(&mut self, offset: u64, data: &Bytes) {
        if self.cache_limit == 0 || data.is_empty() {
            return;
        }
        // Skip if already fully covered by an existing span.
        if let Some((&existing_start, existing)) = self.cache.range(..=offset).next_back() {
            let existing_end = existing_start.saturating_add(existing.len() as u64);
            let new_end = offset.saturating_add(data.len() as u64);
            if new_end <= existing_end {
                return;
            }
            if offset < existing_end {
                let trim = usize::try_from(existing_end - offset).unwrap_or(data.len());
                if trim < data.len() {
                    let tail = data.slice(trim..);
                    if self.cached_bytes.saturating_add(tail.len()) <= self.cache_limit {
                        self.cached_bytes += tail.len();
                        self.cache.insert(existing_end, tail);
                        self.sync_telemetry();
                    }
                }
                return;
            }
        }
        if self.cached_bytes.saturating_add(data.len()) <= self.cache_limit {
            self.cached_bytes += data.len();
            self.cache.insert(offset, data.clone());
            self.sync_telemetry();
        }
    }

    fn sync_telemetry(&self) {
        if let Some(telemetry) = &self.telemetry
            && let Ok(mut guard) = telemetry.lock()
        {
            guard.cached_bytes = self.cached_bytes;
            if self.format.len.is_some() {
                guard.total_bytes = self.format.len;
            }
        }
    }

    fn cache_read(&self, offset: u64) -> Option<Bytes> {
        let (&span_start, span) = self.cache.range(..=offset).next_back()?;
        let span_end = span_start.saturating_add(span.len() as u64);
        if offset >= span_end {
            return None;
        }
        let start_in_span = usize::try_from(offset - span_start).ok()?;
        Some(span.slice(start_in_span..))
    }

    fn emit_cached(&mut self, out: &mut Emitter<'_>) -> Option<Result<Pull>> {
        let cached = self.cache_read(self.position)?;
        let len = cached.len() as u64;
        let chunk = ByteChunk {
            data: cached,
            offset: self.position,
            epoch: Epoch::INITIAL,
        };
        self.position += len;
        if self.format.len.is_some_and(|total| self.position >= total) {
            self.finished = true;
        }
        Some(out.emit(Data::Bytes(chunk)).map(|()| Pull::More))
    }

    /// The body ended: at the end of the resource, or (`false`) before it.
    fn at_end(&mut self) -> bool {
        if self.format.len.is_some_and(|len| self.position < len) {
            return false;
        }
        if self.format.len.is_none() && self.position > 0 {
            self.format.len = Some(self.position);
            self.sync_telemetry();
        }
        self.body = None;
        self.finished = true;
        true
    }

    /// The next bytes from the server: `None` at the end of the resource. Fails when this
    /// request won't give any more.
    fn poll_body(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<std::result::Result<Option<Bytes>, BoxError>> {
        if let Some(fetch) = &mut self.fetch {
            let Poll::Ready(body) = fetch.as_mut().poll(cx) else {
                return self.poll_stalled(cx).map(Err);
            };
            self.fetch = None;
            self.body = Some(body?);
        }
        let Some(body) = &mut self.body else {
            return Poll::Ready(Err("no response body".into()));
        };
        let Poll::Ready(next) = body.poll_next_unpin(cx) else {
            return self.poll_stalled(cx).map(Err);
        };
        self.stall = None;
        Poll::Ready(match next {
            Some(data) => data.map(Some),
            None if self.at_end() => Ok(None),
            None => Err(format!(
                "closed after {} of {} bytes",
                self.position,
                self.format.len.unwrap_or_default()
            )
            .into()),
        })
    }
}

impl<F: HttpFetcher> AsyncSource for HttpRangeSource<F> {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("http_range_source", PortKind::Bytes)
            .with_config("url", &self.url)
            .with_config(
                "len",
                &self
                    .format
                    .len
                    .map_or_else(|| "unknown".to_string(), |len| len.to_string()),
            )
    }

    fn poll_start(&mut self, _cx: &mut Context<'_>) -> Poll<Result<FormatInfo>> {
        self.start_fetch();
        Poll::Ready(Ok(FormatInfo::new(Format::Bytes(self.format.clone()))))
    }

    fn poll_pull(&mut self, cx: &mut Context<'_>, out: &mut Emitter<'_>) -> Poll<Result<Pull>> {
        if self.finished {
            return Poll::Ready(Ok(Pull::End));
        }

        loop {
            if let Some(res) = self.emit_cached(out) {
                return Poll::Ready(res);
            }
            if let Some(pause) = &mut self.pause {
                ready!(pause.as_mut().poll(cx));
                self.pause = None;
            }
            if self.fetch.is_none() && self.body.is_none() {
                self.start_fetch();
            }
            let data = match ready!(self.poll_body(cx)) {
                Ok(Some(data)) => data,
                Ok(None) => return Poll::Ready(Ok(Pull::End)),
                Err(error) => {
                    self.reconnect(error)?;
                    continue;
                }
            };
            let len = data.len() as u64;
            if len > 0 {
                self.consecutive_failures = 0;
                self.cache_insert(self.position, &data);
            }
            let chunk = ByteChunk {
                data,
                offset: self.position,
                epoch: Epoch::INITIAL,
            };
            self.position += len;
            return Poll::Ready(out.emit(Data::Bytes(chunk)).map(|()| Pull::More));
        }
    }

    fn start_seek(&mut self, to: SeekTarget) -> Result<()> {
        let SeekTarget::Byte(offset) = to else {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                "an HTTP byte stream seeks by byte offset",
            ));
        };
        self.position = offset;
        self.consecutive_failures = 0;
        self.finished = self.format.len.is_some_and(|len| offset >= len);
        self.fetch = None;
        self.body = None;
        self.pause = None;
        self.stall = None;
        Ok(())
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: true,
            duration: None,
            byte_len: self.format.len,
            live: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;
    use moosicbox_audio_pipeline::{PipelineBuilder, models::PortKind, nodes::byte_stream};
    use switchy_http::models::StatusCode;

    use super::*;

    #[derive(Clone)]
    struct FlakyFetcher {
        data: Bytes,
        fail_after: usize,
        starts: Arc<Mutex<Vec<u64>>>,
    }

    #[async_trait::async_trait]
    impl HttpFetcher for FlakyFetcher {
        async fn fetch_range(
            &self,
            _url: &str,
            start: u64,
            _end: Option<u64>,
        ) -> std::result::Result<Body, BoxError> {
            self.starts.lock().unwrap().push(start);
            let start = usize::try_from(start).unwrap();
            let remaining = self.data.slice(start..);
            if remaining.len() > self.fail_after {
                let first = remaining.slice(..self.fail_after);
                let items: Vec<std::result::Result<Bytes, BoxError>> =
                    vec![Ok(first), Err("connection reset by peer".into())];
                Ok(Box::new(futures::stream::iter(items)))
            } else {
                Ok(Box::new(futures::stream::iter([Ok(remaining)])))
            }
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn http_range_source_reconnects_after_mid_stream_error() {
        let data = Bytes::from_static(b"0123456789abcdef");
        let starts = Arc::new(Mutex::new(Vec::new()));
        let fetcher = FlakyFetcher {
            data: data.clone(),
            fail_after: 5,
            starts: Arc::clone(&starts),
        };
        let source = HttpRangeSource::with_fetcher(
            "https://example.test/track",
            Some(data.len() as u64),
            fetcher,
        )
        .with_max_reconnects(2);
        let (sink, mut stream) = byte_stream(1024);
        let handle = PipelineBuilder::new_async(source).start(sink).unwrap();
        let mut received = Vec::new();
        while let Some(chunk) = stream.next().await {
            received.extend_from_slice(&chunk.unwrap());
        }
        handle.finished().await.unwrap();
        handle.stop().await;

        assert_eq!(received, data.as_ref());
        assert_eq!(*starts.lock().unwrap(), vec![0, 5, 10, 15]);
        let _ = PortKind::Bytes;
    }

    #[test_log::test(switchy_async::test)]
    async fn http_range_source_serves_cached_seeks_without_refetching() {
        let data = Bytes::from_static(b"0123456789abcdef");
        let starts = Arc::new(Mutex::new(Vec::new()));
        let fetcher = FlakyFetcher {
            data: data.clone(),
            fail_after: data.len() + 1,
            starts: Arc::clone(&starts),
        };
        let mut source = HttpRangeSource::with_fetcher(
            "https://example.test/track",
            Some(data.len() as u64),
            fetcher,
        )
        .with_cache_limit(1024);

        // First pass downloads the resource once (1 fetch at offset 0).
        let (sink, mut stream) = byte_stream(1024);
        let handle = PipelineBuilder::new_async(
            HttpRangeSource::with_fetcher(
                "https://example.test/track",
                Some(data.len() as u64),
                FlakyFetcher {
                    data: data.clone(),
                    fail_after: data.len() + 1,
                    starts: Arc::clone(&starts),
                },
            )
            .with_cache_limit(1024),
        )
        .start(sink)
        .unwrap();
        let mut received = Vec::new();
        while let Some(chunk) = stream.next().await {
            received.extend_from_slice(&chunk.unwrap());
        }
        handle.finished().await.unwrap();
        handle.stop().await;
        assert_eq!(received, data.as_ref());
        assert_eq!(*starts.lock().unwrap(), vec![0]);

        // Populate cache directly and verify seeks inside cached spans hit cache
        // without starting any new HTTP fetch.
        source.cache_insert(0, &data);
        source.start_seek(SeekTarget::Byte(4)).unwrap();
        assert_eq!(
            source.cache_read(4),
            Some(Bytes::from_static(b"456789abcdef"))
        );
        source.start_seek(SeekTarget::Byte(12)).unwrap();
        assert_eq!(source.cache_read(12), Some(Bytes::from_static(b"cdef")));
        assert_eq!(source.cache_read(16), None);
    }

    /// What the server does, one request after another.
    #[derive(Clone, Copy)]
    enum Answer {
        /// Sends this many bytes, then nothing.
        Stall(usize),
        /// Sends this many bytes, then breaks off.
        Break(usize),
        Status(StatusCode),
        /// Sends everything asked for.
        Rest,
    }

    #[derive(Clone)]
    struct ScriptedFetcher {
        answers: Arc<Mutex<std::collections::VecDeque<Answer>>>,
        starts: Arc<Mutex<Vec<u64>>>,
    }

    const RESOURCE: Bytes = Bytes::from_static(b"0123456789abcdef");

    #[async_trait::async_trait]
    impl HttpFetcher for ScriptedFetcher {
        async fn fetch_range(
            &self,
            url: &str,
            start: u64,
            _end: Option<u64>,
        ) -> std::result::Result<Body, BoxError> {
            self.starts.lock().unwrap().push(start);
            let rest = RESOURCE.slice(usize::try_from(start).unwrap()..);
            let answer = self.answers.lock().unwrap().pop_front().unwrap();
            Ok(match answer {
                Answer::Stall(sent) => Box::new(
                    futures::stream::iter([Ok(rest.slice(..sent))])
                        .chain(futures::stream::pending()),
                ),
                Answer::Break(sent) => Box::new(futures::stream::iter([
                    Ok(rest.slice(..sent)),
                    Err("connection reset by peer".into()),
                ])),
                Answer::Status(status) => {
                    return Err(RefusedRange::status(url, start, status).into());
                }
                Answer::Rest => Box::new(futures::stream::iter([Ok(rest)])),
            })
        }
    }

    /// Reads a resource from a server that gives `answers`, reconnecting up to twice in a
    /// row: how it ended, and the offsets asked for.
    async fn read(answers: &[Answer]) -> (Result<Vec<u8>>, Vec<u64>) {
        let fetcher = ScriptedFetcher {
            answers: Arc::new(Mutex::new(answers.iter().copied().collect())),
            starts: Arc::default(),
        };
        let starts = Arc::clone(&fetcher.starts);
        let source = HttpRangeSource::with_fetcher(
            "https://example.test/track",
            Some(RESOURCE.len() as u64),
            fetcher,
        )
        .with_max_reconnects(2)
        .with_stall_timeout(Duration::from_millis(100));
        let (sink, mut stream) = byte_stream(1024);
        let handle = PipelineBuilder::new_async(source).start(sink).unwrap();
        let mut received = Vec::new();
        while let Some(Ok(chunk)) = stream.next().await {
            received.extend_from_slice(&chunk);
        }
        let result = handle.finished().await.map(|_| received);
        handle.stop().await;
        let starts = starts.lock().unwrap().clone();
        (result, starts)
    }

    #[test_log::test(switchy_async::test)]
    async fn http_range_source_reconnects_when_the_server_stalls_or_fails() {
        let (received, starts) = read(&[
            Answer::Stall(3),
            // Reconnecting may fail too, twice since anything was received
            Answer::Status(StatusCode::InternalServerError),
            Answer::Break(4),
            Answer::Status(StatusCode::ServiceUnavailable),
            Answer::Rest,
        ])
        .await;
        assert_eq!(received.unwrap(), RESOURCE.as_ref());
        assert_eq!(starts, [0, 3, 3, 7, 7]);
    }

    #[test_log::test(switchy_async::test)]
    async fn http_range_source_gives_up_at_last() {
        let (received, starts) =
            read(&[Answer::Stall(3), Answer::Stall(0), Answer::Stall(0)]).await;
        let error = received.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unreachable, "{error}");
        assert!(error.message.contains("no data for 0.1 s"), "{error}");
        assert_eq!(starts, [0, 3, 3]);

        for (last, kind) in [
            (
                Answer::Status(StatusCode::InternalServerError),
                ErrorKind::Unreachable,
            ),
            // It isn't the server that is at fault
            (Answer::Status(StatusCode::TooManyRequests), ErrorKind::Io),
            (Answer::Break(0), ErrorKind::Io),
        ] {
            let (received, _) = read(&[Answer::Break(3), last, last]).await;
            assert_eq!(received.unwrap_err().kind, kind);
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn http_range_source_does_not_repeat_what_the_server_refuses() {
        let (received, starts) = read(&[Answer::Status(StatusCode::NotFound)]).await;
        assert_eq!(received.unwrap_err().kind, ErrorKind::Io);
        assert_eq!(starts, [0]);
        // It has no bytes from there on: only the stream from another time helps
        let (received, starts) = read(&[Answer::Break(3), Answer::Status(StatusCode::Ok)]).await;
        assert_eq!(received.unwrap_err().kind, ErrorKind::Seek);
        assert_eq!(starts, [0, 3]);
    }
}
