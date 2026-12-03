//! An HTTP byte stream as an audio pipeline source (spec/audio-pipeline Phase 5).
//!
//! [`HttpRangeSource`] is an [`AsyncSource`]: it fetches the resource with a ranged GET from
//! its current offset and emits the body as byte chunks. A seek drops the request in
//! flight and starts a new ranged GET at the target, so a demuxer reading it through a
//! `BlockingByteReader` can seek anywhere. It never hangs and never silently truncates: a
//! stall (with a timeout set), a transport error, or a body that ends before the known
//! length fails the source with an I/O error.

use std::{
    future::Future,
    pin::Pin,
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

/// Fetches ranges with the given request headers (authentication, profiles).
///
/// It refuses a server that ignores a range: a `200` with the whole body for a request
/// past byte 0 would otherwise be read as the bytes from that offset.
#[derive(Debug, Clone, Default)]
pub struct HeaderHttpFetcher {
    headers: Vec<(String, String)>,
}

impl HeaderHttpFetcher {
    /// A fetcher sending `headers` with every request.
    #[must_use]
    pub fn new(headers: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            headers: headers.into_iter().collect(),
        }
    }
}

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
        let response = request.send().await?;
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
            fetch: None,
            body: None,
            finished: false,
        }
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
                Poll::Ready(None) => {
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
                            continue;
                        }
                        return Poll::Ready(Err(io_error(format!(
                            "{} closed after {} of {len} bytes",
                            self.url, self.position
                        ))));
                    }
                    self.finished = true;
                    return Poll::Ready(Ok(Pull::End));
                }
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
}
