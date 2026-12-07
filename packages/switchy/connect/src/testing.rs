//! In-memory pipes for tests.

use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};

/// How many bytes one direction of a [`pipe_pair`] buffers before writes
/// wait for the reader.
pub const PIPE_CAPACITY: usize = 64 * 1024;

#[derive(Default)]
struct Direction {
    buffer: VecDeque<u8>,
    /// The writer shut down or dropped its end.
    write_closed: bool,
    /// The reader dropped its end.
    read_closed: bool,
    read_waker: Option<Waker>,
    write_waker: Option<Waker>,
}

type Shared = Arc<Mutex<Direction>>;

fn lock(direction: &Shared) -> std::sync::MutexGuard<'_, Direction> {
    direction.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One end of an in-memory, ordered, reliable byte pipe (see [`pipe_pair`]).
pub struct MemoryPipe {
    incoming: Shared,
    outgoing: Shared,
}

/// Two connected ends of an in-memory pipe: what one writes, the other
/// reads. Dropping (or shutting down) an end ends what the other reads;
/// writes to an end whose peer is dropped fail.
#[must_use]
pub fn pipe_pair() -> (MemoryPipe, MemoryPipe) {
    let forward = Shared::default();
    let backward = Shared::default();
    (
        MemoryPipe {
            incoming: backward.clone(),
            outgoing: forward.clone(),
        },
        MemoryPipe {
            incoming: forward,
            outgoing: backward,
        },
    )
}

impl AsyncRead for MemoryPipe {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut direction = lock(&self.incoming);
        if direction.buffer.is_empty() {
            if direction.write_closed {
                return Poll::Ready(Ok(()));
            }
            direction.read_waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let length = direction.buffer.len().min(buf.remaining());
        let (front, back) = direction.buffer.as_slices();
        let from_front = length.min(front.len());
        buf.put_slice(&front[..from_front]);
        buf.put_slice(&back[..length - from_front]);
        direction.buffer.drain(..length);
        if let Some(waker) = direction.write_waker.take() {
            waker.wake();
        }
        drop(direction);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for MemoryPipe {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut direction = lock(&self.outgoing);
        if direction.read_closed || direction.write_closed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the pipe is closed",
            )));
        }
        let room = PIPE_CAPACITY - direction.buffer.len();
        if room == 0 {
            direction.write_waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let length = room.min(buf.len());
        direction.buffer.extend(&buf[..length]);
        if let Some(waker) = direction.read_waker.take() {
            waker.wake();
        }
        drop(direction);
        Poll::Ready(Ok(length))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut direction = lock(&self.outgoing);
        direction.write_closed = true;
        if let Some(waker) = direction.read_waker.take() {
            waker.wake();
        }
        drop(direction);
        Poll::Ready(Ok(()))
    }
}

impl Drop for MemoryPipe {
    fn drop(&mut self) {
        let mut outgoing = lock(&self.outgoing);
        outgoing.write_closed = true;
        if let Some(waker) = outgoing.read_waker.take() {
            waker.wake();
        }
        drop(outgoing);
        let mut incoming = lock(&self.incoming);
        incoming.read_closed = true;
        if let Some(waker) = incoming.write_waker.take() {
            waker.wake();
        }
    }
}
