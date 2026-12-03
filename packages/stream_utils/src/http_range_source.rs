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
        if self.fetch.is_none() && self.body.is_none() {
            self.start_fetch();
        }
        if let Some(fetch) = &mut self.fetch {
            match fetch.as_mut().poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(error)) => {
                    self.fetch = None;
                    return Poll::Ready(Err(io_error(format!("fetching {}: {error}", self.url))));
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
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(Ok(data)))) => {
                let len = data.len() as u64;
                let chunk = ByteChunk {
                    data,
                    offset: self.position,
                    epoch: Epoch::INITIAL,
                };
                self.position += len;
                Poll::Ready(out.emit(Data::Bytes(chunk)).map(|()| Pull::More))
            }
            Poll::Ready(Some(Ok(Err(error)))) => {
                Poll::Ready(Err(io_error(format!("reading {}: {error}", self.url))))
            }
            Poll::Ready(Some(Err(stalled))) => Poll::Ready(Err(io_error(format!(
                "reading {} stalled: {stalled:?}",
                self.url
            )))),
            Poll::Ready(None) => {
                self.body = None;
                if let Some(len) = self.format.len
                    && self.position < len
                {
                    return Poll::Ready(Err(io_error(format!(
                        "{} closed after {} of {len} bytes",
                        self.url, self.position
                    ))));
                }
                self.finished = true;
                Poll::Ready(Ok(Pull::End))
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
