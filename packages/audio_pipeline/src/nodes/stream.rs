//! A sink that hands a pipeline's encoded bytes to async code (an HTTP body, a file
//! writer), with backpressure and errors carried to the end.
//!
//! [`byte_stream`] makes a [`ByteStreamSink`] for the pipeline and a [`ByteStream`] for the
//! consumer, joined by a bounded queue costed in bytes. The sink blocks its segment while
//! the queue is full, so a slow client slows the transcode instead of growing memory
//! (K1). The stream yields every byte the pipeline produced and then ends; when the
//! pipeline fails, it ends with the pipeline's error, never as a silently short body
//! (K23). Dropping the stream closes the queue, which stops a
//! sink blocked on it, and (through the handle it holds) the pipeline.

use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use bytes::Bytes;
use moosicbox_audio_pipeline_models::{Epoch, NodeDescriptor, PortKind, QueueId, QueueStats};

use crate::{
    Data, ErrorKind, FormatInfo, Item, Negotiated, PipelineError, PipelineHandle, Result,
    RunSummary, Sink, StreamEvent, queue::BoundedQueue, segment::sink_descriptor,
};

/// Makes a sink and the async stream of what it receives, buffering up to `capacity`
/// bytes between them.
#[must_use]
pub fn byte_stream(capacity: u64) -> (ByteStreamSink, ByteStream) {
    let queue = Arc::new(BoundedQueue::new(
        QueueId(u32::MAX),
        moosicbox_audio_pipeline_models::CostUnit::Bytes,
        capacity.max(1),
    ));
    (
        ByteStreamSink {
            queue: Arc::clone(&queue),
            ended: false,
        },
        ByteStream {
            queue,
            handle: None,
            outcome: None,
            done: false,
        },
    )
}

/// The pipeline end of [`byte_stream`].
pub struct ByteStreamSink {
    queue: Arc<BoundedQueue>,
    ended: bool,
}

impl Sink for ByteStreamSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("byte_stream_sink", PortKind::Bytes)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        match item {
            Item::Data(Data::Bytes(chunk)) if !chunk.data.is_empty() => self
                .queue
                .push_blocking(Epoch::INITIAL, Item::Data(Data::Bytes(chunk))),
            Item::Event(StreamEvent::EndOfStream) => {
                self.ended = true;
                self.queue.close();
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl Drop for ByteStreamSink {
    fn drop(&mut self) {
        // Dropped before the end of stream: the segment failed or was stopped. Wake the
        // consumer; it asks the pipeline for the real error.
        if !self.ended {
            self.queue.fail(PipelineError::new(
                ErrorKind::Cancelled,
                "the pipeline stopped before the end of the stream",
            ));
        }
    }
}

type Outcome = Pin<Box<dyn Future<Output = Result<RunSummary>> + Send>>;

/// The consumer end of [`byte_stream`]: the pipeline's bytes, then its outcome.
pub struct ByteStream {
    queue: Arc<BoundedQueue>,
    handle: Option<PipelineHandle>,
    outcome: Option<Outcome>,
    done: bool,
}

impl ByteStream {
    /// Holds the pipeline feeding this stream: dropping the stream stops it, and a failure
    /// is reported with the pipeline's own error.
    #[must_use]
    pub fn with_handle(mut self, handle: PipelineHandle) -> Self {
        self.handle = Some(handle);
        self
    }

    /// The buffer between the pipeline and this stream: its capacity, high-water mark, and
    /// how often the pipeline waited for room.
    #[must_use]
    pub fn stats(&self) -> QueueStats {
        self.queue.stats()
    }

    /// The pipeline feeding this stream, if attached.
    #[must_use]
    pub const fn handle(&self) -> Option<&PipelineHandle> {
        self.handle.as_ref()
    }

    /// The next chunk; `None` after the last one of a successful run.
    ///
    /// # Errors
    ///
    /// * The pipeline's error (once, in place of the rest of the body); the stream ends
    ///   after an error
    pub async fn next(&mut self) -> Option<Result<Bytes>> {
        std::future::poll_fn(|cx| self.poll_next(cx)).await
    }

    /// Polls for the next chunk; see [`ByteStream::next`].
    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes>>> {
        if self.done {
            return Poll::Ready(None);
        }
        if let Some(outcome) = &mut self.outcome {
            return match outcome.as_mut().poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(result) => {
                    self.done = true;
                    self.outcome = None;
                    Poll::Ready(Some(Err(result.err().unwrap_or_else(|| {
                        PipelineError::new(
                            ErrorKind::Internal,
                            "the stream failed although the pipeline finished",
                        )
                    }))))
                }
            };
        }
        match self.queue.poll_pop(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(Some((_, Item::Data(Data::Bytes(chunk)))))) => {
                Poll::Ready(Some(Ok(chunk.data)))
            }
            Poll::Ready(Ok(Some(_))) => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Poll::Ready(Ok(None)) => {
                self.done = true;
                Poll::Ready(None)
            }
            Poll::Ready(Err(error)) => {
                // Report the pipeline's own error rather than "stopped".
                if let Some(handle) = &self.handle {
                    let handle = handle.clone();
                    self.outcome = Some(Box::pin(async move { handle.finished().await }));
                    self.poll_next(cx)
                } else {
                    self.done = true;
                    Poll::Ready(Some(Err(error)))
                }
            }
        }
    }
}

impl Drop for ByteStream {
    fn drop(&mut self) {
        // Unblocks a sink waiting for room; the handle (if any) stops the pipeline.
        self.queue.close();
    }
}
