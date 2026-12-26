//! The one bridge from a byte stream in the pipeline to blocking `Read + Seek` (what
//! symphonia's demuxers consume).
//!
//! A [`BlockingByteReader`] reads the byte chunks an upstream segment pushes into a queue.
//! Seeking within what has arrived is free; seeking elsewhere asks the upstream source to
//! restart at the new offset (an HTTP range request, a file seek) through an
//! [`UpstreamSeek`], flushing everything queued from before. Reads block on the queue,
//! wake when the pipeline stops, and surface upstream failures as `io::Error`s carrying the
//! [`PipelineError`] (never `unwrap`, never hang, never silently truncate).

use std::io::{self, Read, Seek, SeekFrom};

use bytes::Bytes;
use moosicbox_audio_pipeline_models::{Epoch, Format};
use switchy_thread::sync::Arc;

use crate::{
    error::{ErrorKind, PipelineError, Result},
    item::{Data, Item, StreamEvent},
    queue::BoundedQueue,
};

/// Forward seeks up to this far are served by reading and discarding instead of asking
/// the upstream source to restart.
pub const SKIP_LIMIT: u64 = 256 * 1024;

/// Repositions the upstream byte source.
pub trait UpstreamSeek: Send + Sync + 'static {
    /// Restarts the upstream source at byte `offset`, returning the epoch its new data is
    /// stamped with (everything older has been flushed from the queue).
    ///
    /// # Errors
    ///
    /// * If the source cannot seek or the seek fails
    fn seek_bytes(&self, offset: u64) -> Result<Epoch>;
}

fn io_error(error: PipelineError) -> io::Error {
    let kind = match error.kind {
        // Not `Interrupted`: readers (symphonia's among them) retry that forever, and a
        // stopped pipeline's queue never yields again.
        ErrorKind::Cancelled | ErrorKind::Closed => io::ErrorKind::ConnectionAborted,
        ErrorKind::Unsupported => io::ErrorKind::Unsupported,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}

/// `Read + Seek` over the byte chunks in a queue.
pub struct BlockingByteReader {
    queue: Arc<BoundedQueue>,
    seeker: Option<Arc<dyn UpstreamSeek>>,
    chunk: Bytes,
    chunk_offset: u64,
    position: u64,
    len: Option<u64>,
    epoch: Epoch,
    ended: bool,
}

impl std::fmt::Debug for BlockingByteReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockingByteReader")
            .field("position", &self.position)
            .field("len", &self.len)
            .field("seekable", &self.seeker.is_some())
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl BlockingByteReader {
    /// A reader over `queue`, seeking upstream through `seeker` when given.
    #[must_use]
    pub fn new(queue: Arc<BoundedQueue>, seeker: Option<Arc<dyn UpstreamSeek>>) -> Self {
        Self {
            queue,
            seeker,
            chunk: Bytes::new(),
            chunk_offset: 0,
            position: 0,
            len: None,
            epoch: Epoch::INITIAL,
            ended: false,
        }
    }

    /// The stream's total length, once the upstream source announced it.
    #[must_use]
    pub const fn len(&self) -> Option<u64> {
        self.len
    }

    /// Whether the stream is known to be empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == Some(0)
    }

    /// Whether the reader can seek anywhere (it has an upstream seeker).
    #[must_use]
    pub const fn can_seek(&self) -> bool {
        self.seeker.is_some()
    }

    /// Pulls the next chunk (or event) from the queue. Returns whether data may follow.
    fn next_chunk(&mut self) -> io::Result<bool> {
        loop {
            let Some((epoch, item)) = self.queue.pop_blocking().map_err(io_error)? else {
                self.ended = true;
                return Ok(false);
            };
            if epoch < self.epoch {
                continue;
            }
            match item {
                Item::Data(Data::Bytes(chunk)) => {
                    self.chunk_offset = chunk.offset;
                    self.chunk = chunk.data;
                    return Ok(true);
                }
                Item::Data(other) => {
                    return Err(io_error(PipelineError::new(
                        ErrorKind::Internal,
                        format!("a byte reader received {:?} data", other.port_kind()),
                    )));
                }
                Item::Event(StreamEvent::Format(info)) => {
                    if let Format::Bytes(format) = &info.format {
                        self.len = format.len.or(self.len);
                    }
                }
                Item::Event(StreamEvent::EndOfStream) => {
                    self.ended = true;
                    return Ok(false);
                }
                Item::Event(
                    StreamEvent::Discontinuity { .. }
                    | StreamEvent::Track(_)
                    | StreamEvent::Retract { .. },
                ) => {}
            }
        }
    }

    const fn chunk_end(&self) -> u64 {
        self.chunk_offset + self.chunk.len() as u64
    }

    fn seek_to(&mut self, target: u64) -> io::Result<u64> {
        if target >= self.chunk_offset && target <= self.chunk_end() {
            self.position = target;
            return Ok(target);
        }
        let forward = target > self.position;
        if forward && (self.seeker.is_none() || target - self.position <= SKIP_LIMIT) {
            // Read forward, discarding.
            self.position = self.position.max(self.chunk_end());
            while target > self.chunk_end() {
                if !self.next_chunk()? {
                    self.position = self.chunk_end();
                    return Ok(self.position);
                }
            }
            self.position = target;
            return Ok(target);
        }
        let Some(seeker) = &self.seeker else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "this byte stream cannot seek backwards",
            ));
        };
        self.epoch = seeker.seek_bytes(target).map_err(io_error)?;
        self.chunk = Bytes::new();
        self.chunk_offset = target;
        self.position = target;
        self.ended = false;
        Ok(target)
    }
}

impl Read for BlockingByteReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.position >= self.chunk_offset && self.position < self.chunk_end() {
                let start = usize::try_from(self.position - self.chunk_offset).unwrap_or(0);
                let n = (self.chunk.len() - start).min(buf.len());
                buf[..n].copy_from_slice(&self.chunk[start..start + n]);
                self.position += n as u64;
                return Ok(n);
            }
            if self.ended || !self.next_chunk()? {
                return Ok(0);
            }
            if self.chunk_offset > self.position {
                return Err(io_error(PipelineError::new(
                    ErrorKind::Io,
                    format!(
                        "byte stream skipped from {} to {}",
                        self.position, self.chunk_offset
                    ),
                )));
            }
        }
    }
}

impl Seek for BlockingByteReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => {
                let len = self.len.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::Unsupported,
                        "cannot seek from the end of a stream of unknown length",
                    )
                })?;
                len.checked_add_signed(delta)
            }
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        self.seek_to(target)
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline_models::{ByteFormat, CostUnit, QueueId};
    use switchy_thread::sync::Mutex;

    use super::*;
    use crate::item::{ByteChunk, FormatInfo};

    fn queue() -> Arc<BoundedQueue> {
        Arc::new(BoundedQueue::new(QueueId(0), CostUnit::Bytes, 1 << 20))
    }

    fn push(queue: &BoundedQueue, epoch: Epoch, offset: u64, data: &[u8]) {
        queue
            .push_now(
                epoch,
                Item::Data(Data::Bytes(ByteChunk {
                    data: Bytes::copy_from_slice(data),
                    offset,
                    epoch,
                })),
            )
            .unwrap();
    }

    fn announce(queue: &BoundedQueue, len: u64) {
        queue
            .push_now(
                Epoch(0),
                Item::Event(StreamEvent::Format(FormatInfo::new(Format::Bytes(
                    ByteFormat {
                        len: Some(len),
                        ..ByteFormat::default()
                    },
                )))),
            )
            .unwrap();
    }

    /// Serves a 100-byte stream (byte i == i) from any offset, recording seeks.
    struct FakeUpstream {
        queue: Arc<BoundedQueue>,
        seeks: Mutex<Vec<u64>>,
    }

    impl UpstreamSeek for FakeUpstream {
        fn seek_bytes(&self, offset: u64) -> Result<Epoch> {
            let mut seeks = self.seeks.lock().unwrap();
            seeks.push(offset);
            let epoch = Epoch(seeks.len() as u64);
            drop(seeks);
            self.queue.flush_before(epoch);
            let data: Vec<u8> = (offset..100).map(|b| u8::try_from(b).unwrap()).collect();
            push(&self.queue, epoch, offset, &data);
            self.queue
                .push_now(epoch, Item::Event(StreamEvent::EndOfStream))
                .unwrap();
            Ok(epoch)
        }
    }

    fn stream_of_100() -> (BlockingByteReader, Arc<FakeUpstream>) {
        let queue = queue();
        announce(&queue, 100);
        let data: Vec<u8> = (0..100).collect();
        for (i, chunk) in data.chunks(10).enumerate() {
            push(&queue, Epoch(0), i as u64 * 10, chunk);
        }
        queue
            .push_now(Epoch(0), Item::Event(StreamEvent::EndOfStream))
            .unwrap();
        let upstream = Arc::new(FakeUpstream {
            queue: Arc::clone(&queue),
            seeks: Mutex::new(vec![]),
        });
        (
            BlockingByteReader::new(queue, Some(Arc::clone(&upstream) as Arc<dyn UpstreamSeek>)),
            upstream,
        )
    }

    #[test]
    fn reads_the_whole_stream_across_chunks() {
        let (mut reader, _) = stream_of_100();
        let mut all = vec![];
        reader.read_to_end(&mut all).unwrap();
        assert_eq!(all, (0..100).collect::<Vec<u8>>());
        assert_eq!(reader.len(), Some(100));
    }

    #[test]
    fn seek_from_end_lands_before_the_end() {
        // K8/K10: SeekFrom::End(-n) must land n bytes before the end.
        let (mut reader, _) = stream_of_100();
        let mut first = [0u8; 1];
        reader.read_exact(&mut first).unwrap();
        assert_eq!(reader.seek(SeekFrom::End(-10)).unwrap(), 90);
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).unwrap();
        assert_eq!(byte[0], 90);
    }

    #[test]
    fn seek_from_end_without_a_length_is_an_error_not_a_panic() {
        // K10.
        let mut reader = BlockingByteReader::new(queue(), None);
        let error = reader.seek(SeekFrom::End(0)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn short_forward_seeks_read_ahead_and_far_or_backward_ones_go_upstream() {
        // K10: a forward seek past the buffer must return the bytes at the target.
        let (mut reader, upstream) = stream_of_100();
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).unwrap();
        reader.seek(SeekFrom::Start(55)).unwrap();
        reader.read_exact(&mut byte).unwrap();
        assert_eq!(byte[0], 55);
        assert!(
            upstream.seeks.lock().unwrap().is_empty(),
            "served from the queue"
        );

        reader.seek(SeekFrom::Start(20)).unwrap();
        reader.read_exact(&mut byte).unwrap();
        assert_eq!(byte[0], 20);
        assert_eq!(*upstream.seeks.lock().unwrap(), [20]);
        let mut rest = vec![];
        reader.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, (21..100).collect::<Vec<u8>>());
    }

    #[test]
    fn a_failed_upstream_is_a_read_error_not_a_hang() {
        // K8: a mid-stream failure must fail the read.
        let queue = queue();
        push(&queue, Epoch(0), 0, b"0123456789");
        queue.fail(PipelineError::new(ErrorKind::Io, "connection reset"));
        let mut reader = BlockingByteReader::new(queue, None);
        let mut all = vec![];
        let error = reader.read_to_end(&mut all).unwrap_err();
        assert!(error.to_string().contains("connection reset"), "{error}");
    }

    #[test]
    fn backward_seeks_without_an_upstream_are_unsupported() {
        let queue = queue();
        push(&queue, Epoch(0), 0, b"0123456789");
        push(&queue, Epoch(0), 10, b"abcdefghij");
        let mut reader = BlockingByteReader::new(queue, None);
        let mut buf = [0u8; 15];
        reader.read_exact(&mut buf).unwrap();
        // Within the current chunk is fine; before it is not.
        reader.seek(SeekFrom::Start(12)).unwrap();
        let error = reader.seek(SeekFrom::Start(2)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
}
