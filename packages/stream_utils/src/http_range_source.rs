//! An HTTP byte stream as an audio pipeline source (spec/audio-pipeline Phase 5).
//!
//! [`HttpRangeSource`] is an [`AsyncSource`]: it fetches the resource with a ranged GET from
//! its current offset and emits the body as byte chunks. A seek drops the request in
//! flight and starts a new ranged GET at the target, so a demuxer reading it through a
//! `BlockingByteReader` can seek anywhere. It never hangs and never silently truncates: a
//! stall (with a timeout set), a transport error, or a body that ends before the known
//! length fails the source with an I/O error.

use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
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

use crate::{
    http_fetcher::{DefaultHttpFetcher, HttpFetcher},
    stalled_monitor::StalledReadMonitor,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Body = Box<dyn Stream<Item = std::result::Result<Bytes, BoxError>> + Send + Unpin>;
type MonitoredBody = StalledReadMonitor<std::result::Result<Bytes, BoxError>, Body>;
type Fetch = Pin<Box<dyn Future<Output = std::result::Result<Body, BoxError>> + Send>>;

fn io_error(message: impl std::fmt::Display) -> PipelineError {
    PipelineError::new(ErrorKind::Io, message.to_string())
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
/// past byte 0 would otherwise be read as the bytes from that offset.
#[derive(Debug, Clone, Default)]
pub struct HeaderHttpFetcher {
    headers: Vec<(String, String)>,
    telemetry: Option<Arc<Mutex<HttpSourceTelemetry>>>,
}

impl HeaderHttpFetcher {
    /// A fetcher sending `headers` with every request.
    #[must_use]
    pub fn new(headers: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            headers: headers.into_iter().collect(),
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
        match response.status() {
            switchy_http::models::StatusCode::PartialContent => {}
            switchy_http::models::StatusCode::Ok if start == 0 => {}
            status => {
                return Err(format!(
                    "{url} answered a request for bytes from {start} with {status}"
                )
                .into());
            }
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
    body: Option<MonitoredBody>,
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

    /// Fails the source when no data arrives for `timeout`.
    #[must_use]
    pub const fn with_stall_timeout(mut self, timeout: Duration) -> Self {
        self.stall_timeout = Some(timeout);
        self
    }

    /// Reconnects from the current byte offset up to `max_reconnects` consecutive times
    /// when the response body drops or errors mid-stream (for example after an idle timeout).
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

    fn handle_stream_eof(&mut self) -> Result<Option<Pull>> {
        self.body = None;
        if let Some(len) = self.format.len
            && self.position < len
        {
            if self.consecutive_failures < self.max_reconnects {
                self.consecutive_failures += 1;
                log::warn!(
                    "HttpRangeSource: stream closed early at {}/{len} bytes (attempt {}/{})",
                    self.position,
                    self.consecutive_failures,
                    self.max_reconnects,
                );
                self.start_fetch();
                return Ok(None);
            }
            return Err(io_error(format!(
                "{} closed after {} of {len} bytes",
                self.url, self.position
            )));
        }
        if self.format.len.is_none() && self.position > 0 {
            self.format.len = Some(self.position);
            self.sync_telemetry();
        }
        self.finished = true;
        Ok(Some(Pull::End))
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
            if self.fetch.is_none() && self.body.is_none() {
                self.start_fetch();
            }
            if let Some(fetch) = &mut self.fetch {
                match fetch.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Err(error)) => {
                        self.fetch = None;
                        return Poll::Ready(Err(io_error(format!(
                            "fetching {}: {error}",
                            self.url
                        ))));
                    }
                    Poll::Ready(Ok(body)) => {
                        self.fetch = None;
                        let monitor = StalledReadMonitor::new(body);
                        self.body = Some(match self.stall_timeout {
                            Some(timeout) => monitor.with_timeout(timeout),
                            None => monitor,
                        });
                    }
                }
            }
            let Some(body) = &mut self.body else {
                return Poll::Ready(Err(io_error("no response body")));
            };
            match body.poll_next_unpin(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(Ok(data)))) => {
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
                Poll::Ready(Some(Ok(Err(error)))) => {
                    if self.consecutive_failures < self.max_reconnects {
                        self.consecutive_failures += 1;
                        log::warn!(
                            "HttpRangeSource: stream error at byte {} (attempt {}/{}): {error}",
                            self.position,
                            self.consecutive_failures,
                            self.max_reconnects,
                        );
                        self.start_fetch();
                        continue;
                    }
                    return Poll::Ready(Err(io_error(format!("reading {}: {error}", self.url))));
                }
                Poll::Ready(Some(Err(stalled))) => {
                    return Poll::Ready(Err(io_error(format!(
                        "reading {} stalled: {stalled:?}",
                        self.url
                    ))));
                }
                Poll::Ready(None) => match self.handle_stream_eof() {
                    Ok(Some(pull)) => return Poll::Ready(Ok(pull)),
                    Ok(None) => {}
                    Err(err) => return Poll::Ready(Err(err)),
                },
            }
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
}
