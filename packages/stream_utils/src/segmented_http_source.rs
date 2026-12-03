//! A stream split across several HTTP resources as one audio pipeline source.
//!
//! [`SegmentedHttpSource`] is an [`AsyncSource`] that reads a [`SegmentedStream`]'s
//! initialization segment and then each media segment, in order, as one continuous byte
//! stream, as DASH and HLS deliver audio. It learns every segment's size when it starts
//! (from the manifest's byte ranges, else by asking the server), so the stream has a
//! known length and seeks anywhere: a byte offset maps to a segment and an offset in it,
//! fetched with a ranged request. A segment whose body ends early, or that sends more
//! than its size, fails or is cut off rather than shifting the stream.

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
use moosicbox_stream_utils_models::{Segment, SegmentedStream};

use crate::{
    http_fetcher::{DefaultHttpFetcher, HttpFetcher},
    stalled_monitor::StalledReadMonitor,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Body = Box<dyn Stream<Item = std::result::Result<Bytes, BoxError>> + Send + Unpin>;
type MonitoredBody = StalledReadMonitor<std::result::Result<Bytes, BoxError>, Body>;
type Fetch = Pin<Box<dyn Future<Output = std::result::Result<Body, BoxError>> + Send>>;
type Sizing = Pin<Box<dyn Future<Output = std::result::Result<Layout, PipelineError>> + Send>>;

/// How many segment sizes are asked for at once when the source starts.
const SIZE_REQUESTS: usize = 8;

fn io_error(message: impl std::fmt::Display) -> PipelineError {
    PipelineError::new(ErrorKind::Io, message.to_string())
}

/// One part of the stream: a resource, or a range of one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Part {
    url: String,
    /// Its first byte in the resource.
    start: u64,
    /// How many bytes it is.
    len: u64,
    /// Whether it's a range of its resource, rather than all of it.
    ranged: bool,
}

/// Where each part is in the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    parts: Vec<Part>,
    /// Each part's first byte in the stream.
    offsets: Vec<u64>,
    len: u64,
}

impl Layout {
    fn new(parts: Vec<Part>) -> Self {
        let mut offsets = Vec::with_capacity(parts.len());
        let mut len = 0_u64;
        for part in &parts {
            offsets.push(len);
            len = len.saturating_add(part.len);
        }
        Self {
            parts,
            offsets,
            len,
        }
    }

    /// The part holding the stream's byte `position`, and the offset in it.
    fn locate(&self, position: u64) -> Option<(usize, u64)> {
        if position >= self.len {
            return None;
        }
        let index = self.offsets.partition_point(|x| *x <= position) - 1;
        Some((index, position - self.offsets[index]))
    }
}

/// Learns every segment's size: from its byte range, else from the server.
async fn size<F: HttpFetcher>(
    segments: Vec<Segment>,
    fetcher: F,
) -> std::result::Result<Layout, PipelineError> {
    let lens = futures::stream::iter(segments.clone().into_iter().enumerate())
        .map(|(index, segment)| {
            let fetcher = fetcher.clone();
            async move {
                if let Some(range) = segment.byte_range {
                    return Ok(range.len());
                }
                match fetcher.resource_len(&segment.url).await {
                    Ok(Some(len)) => Ok(len),
                    Ok(None) => Err(io_error(format!(
                        "couldn't learn the size of segment {index} ({})",
                        url_label(&segment.url)
                    ))),
                    Err(error) => Err(io_error(format!(
                        "asking the size of segment {index} ({}): {error}",
                        url_label(&segment.url)
                    ))),
                }
            }
        })
        .buffered(SIZE_REQUESTS)
        .collect::<Vec<_>>()
        .await;

    let parts = segments
        .into_iter()
        .zip(lens)
        .map(|(segment, len)| {
            Ok(Part {
                start: segment.byte_range.map_or(0, |x| x.start),
                ranged: segment.byte_range.is_some(),
                url: segment.url,
                len: len?,
            })
        })
        .collect::<std::result::Result<_, PipelineError>>()?;

    Ok(Layout::new(parts))
}

/// A URL without its query, which may carry credentials.
fn url_label(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or_default()
}

/// Streams a [`SegmentedStream`]'s segments in order as one byte stream, seekable by byte
/// offset.
pub struct SegmentedHttpSource<F: HttpFetcher = DefaultHttpFetcher> {
    stream: SegmentedStream,
    fetcher: F,
    stall_timeout: Option<Duration>,
    layout: Option<Layout>,
    sizing: Option<Sizing>,
    /// The stream's byte offset.
    position: u64,
    /// The part being read, and the offset in it.
    part: usize,
    within: u64,
    fetch: Option<Fetch>,
    body: Option<MonitoredBody>,
    finished: bool,
}

impl SegmentedHttpSource<DefaultHttpFetcher> {
    /// Streams `stream` with the default HTTP client.
    #[must_use]
    pub const fn new(stream: SegmentedStream) -> Self {
        Self::with_fetcher(stream, DefaultHttpFetcher)
    }
}

impl<F: HttpFetcher> SegmentedHttpSource<F> {
    /// Streams `stream` with a custom fetcher (tests, other clients,
    /// [`HeaderHttpFetcher`](crate::http_range_source::HeaderHttpFetcher)).
    #[must_use]
    pub const fn with_fetcher(stream: SegmentedStream, fetcher: F) -> Self {
        Self {
            stream,
            fetcher,
            stall_timeout: None,
            layout: None,
            sizing: None,
            position: 0,
            part: 0,
            within: 0,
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

    /// The segments read in order: the initialization segment, then the media segments.
    fn segments(&self) -> Vec<Segment> {
        self.stream
            .init
            .iter()
            .chain(&self.stream.segments)
            .cloned()
            .collect()
    }

    fn format(&self) -> ByteFormat {
        ByteFormat {
            len: self.layout.as_ref().map(|x| x.len),
            mime_type: Some(self.stream.container.mime_type().to_string()),
            ..ByteFormat::default()
        }
    }

    /// Starts fetching the rest of the current part.
    fn start_fetch(&mut self, layout: &Layout) {
        let part = &layout.parts[self.part];
        let fetcher = self.fetcher.clone();
        let url = part.url.clone();
        let start = part.start + self.within;
        // A range of a resource ends with it; a whole resource ends on its own
        let end = part.ranged.then_some(part.start + part.len);
        self.body = None;
        self.fetch = Some(Box::pin(async move {
            fetcher.fetch_range(&url, start, end).await
        }));
    }

    /// Moves on to the next part.
    fn next_part(&mut self) {
        self.part += 1;
        self.within = 0;
        self.fetch = None;
        self.body = None;
    }
}

impl<F: HttpFetcher> AsyncSource for SegmentedHttpSource<F> {
    fn descriptor(&self) -> NodeDescriptor {
        let first = self
            .stream
            .init
            .as_ref()
            .or_else(|| self.stream.segments.first())
            .map_or("", |x| url_label(&x.url));
        source_descriptor("segmented_http_source", PortKind::Bytes)
            .with_config("first", first)
            .with_config("segments", &self.stream.segments.len().to_string())
            .with_config(
                "len",
                &self
                    .layout
                    .as_ref()
                    .map_or_else(|| "unknown".to_string(), |x| x.len.to_string()),
            )
    }

    fn poll_start(&mut self, cx: &mut Context<'_>) -> Poll<Result<FormatInfo>> {
        if self.layout.is_none() {
            if self.sizing.is_none() {
                self.sizing = Some(Box::pin(size(self.segments(), self.fetcher.clone())));
            }
            let Some(sizing) = &mut self.sizing else {
                return Poll::Ready(Err(PipelineError::new(ErrorKind::Internal, "no sizing")));
            };
            match sizing.as_mut().poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => {
                    self.sizing = None;
                    match result {
                        Ok(layout) => {
                            log::debug!(
                                "segmented_http_source: {} parts, {} bytes",
                                layout.parts.len(),
                                layout.len
                            );
                            self.finished = layout.len == 0;
                            self.layout = Some(layout);
                        }
                        Err(error) => return Poll::Ready(Err(error)),
                    }
                }
            }
        }

        Poll::Ready(Ok(FormatInfo::new(Format::Bytes(self.format()))))
    }

    fn poll_pull(&mut self, cx: &mut Context<'_>, out: &mut Emitter<'_>) -> Poll<Result<Pull>> {
        let Some(layout) = self.layout.take() else {
            return Poll::Ready(Err(PipelineError::new(
                ErrorKind::Internal,
                "pulled before starting",
            )));
        };
        let result = self.pull(cx, out, &layout);
        self.layout = Some(layout);
        result
    }

    fn start_seek(&mut self, to: SeekTarget) -> Result<()> {
        let SeekTarget::Byte(offset) = to else {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                "a segmented byte stream seeks by byte offset",
            ));
        };
        let layout = self
            .layout
            .as_ref()
            .ok_or_else(|| PipelineError::new(ErrorKind::Internal, "seeked before starting"))?;

        self.position = offset;
        self.fetch = None;
        self.body = None;
        if let Some((part, within)) = layout.locate(offset) {
            self.part = part;
            self.within = within;
            self.finished = false;
        } else {
            self.part = layout.parts.len();
            self.within = 0;
            self.finished = true;
        }
        Ok(())
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: true,
            duration: None,
            byte_len: self.layout.as_ref().map(|x| x.len),
            live: false,
        }
    }
}

impl<F: HttpFetcher> SegmentedHttpSource<F> {
    fn pull(
        &mut self,
        cx: &mut Context<'_>,
        out: &mut Emitter<'_>,
        layout: &Layout,
    ) -> Poll<Result<Pull>> {
        loop {
            if self.finished || self.part >= layout.parts.len() {
                self.finished = true;
                return Poll::Ready(Ok(Pull::End));
            }
            let part_len = layout.parts[self.part].len;
            if self.within >= part_len {
                self.next_part();
                continue;
            }

            if self.fetch.is_none() && self.body.is_none() {
                self.start_fetch(layout);
            }
            if let Some(fetch) = &mut self.fetch {
                match fetch.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Err(error)) => {
                        self.fetch = None;
                        return Poll::Ready(Err(io_error(format!(
                            "fetching segment {} ({}): {error}",
                            self.part,
                            url_label(&layout.parts[self.part].url)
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

            let url = url_label(&layout.parts[self.part].url);
            return match body.poll_next_unpin(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(Some(Ok(Ok(mut data)))) => {
                    // Never past the part: a server sending more would shift the stream
                    let remaining = part_len - self.within;
                    if data.len() as u64 > remaining {
                        data.truncate(usize::try_from(remaining).unwrap_or(usize::MAX));
                    }
                    let len = data.len() as u64;
                    let chunk = ByteChunk {
                        data,
                        offset: self.position,
                        epoch: Epoch::INITIAL,
                    };
                    self.position += len;
                    self.within += len;
                    if self.within >= part_len {
                        self.next_part();
                    }
                    if len == 0 {
                        continue;
                    }
                    Poll::Ready(out.emit(Data::Bytes(chunk)).map(|()| Pull::More))
                }
                Poll::Ready(Some(Ok(Err(error)))) => Poll::Ready(Err(io_error(format!(
                    "reading segment {} ({url}): {error}",
                    self.part
                )))),
                Poll::Ready(Some(Err(stalled))) => Poll::Ready(Err(io_error(format!(
                    "reading segment {} ({url}) stalled: {stalled:?}",
                    self.part
                )))),
                Poll::Ready(None) => Poll::Ready(Err(io_error(format!(
                    "segment {} ({url}) closed after {} of {part_len} bytes",
                    self.part, self.within
                )))),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(len: u64) -> Part {
        Part {
            url: String::new(),
            start: 0,
            len,
            ranged: false,
        }
    }

    #[test]
    fn locates_a_byte_in_its_part() {
        let layout = Layout::new(vec![part(10), part(5), part(20)]);

        assert_eq!(layout.len, 35);
        assert_eq!(layout.locate(0), Some((0, 0)));
        assert_eq!(layout.locate(9), Some((0, 9)));
        assert_eq!(layout.locate(10), Some((1, 0)));
        assert_eq!(layout.locate(14), Some((1, 4)));
        assert_eq!(layout.locate(15), Some((2, 0)));
        assert_eq!(layout.locate(34), Some((2, 19)));
        assert_eq!(layout.locate(35), None);
    }

    #[test]
    fn an_empty_part_is_skipped_over() {
        let layout = Layout::new(vec![part(4), part(0), part(4)]);

        assert_eq!(layout.locate(4), Some((2, 0)));
    }
}
