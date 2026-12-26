//! Forwards a resolver can end later: a destination wrapped with a stop
//! signal ([`Stoppable`], [`Destination::stream_until`],
//! [`Destination::datagrams_until`]).

use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use switchy_thread::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::{ByteStream, DatagramSocket, Destination};

/// A stop signal: a future that completes when the forward must end.
type Signal = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// A stop signal polled through `&self`; `None` once it fired.
struct StopCell(Mutex<Option<Signal>>);

impl StopCell {
    fn new(signal: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(Mutex::new(Some(Box::pin(signal))))
    }

    /// Whether the signal fired (waking `cx` when it does, if not yet).
    fn stopped(&self, cx: &mut Context<'_>) -> bool {
        let mut signal = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let fired = signal
            .as_mut()
            .is_none_or(|pending| pending.as_mut().poll(cx).is_ready());
        if fired {
            *signal = None;
        }
        drop(signal);
        fired
    }
}

/// The error a stopped destination fails with.
fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "the forward was stopped")
}

/// A destination (a byte stream, or a datagram socket) that a forward
/// joined to it can be ended through: a stop signal.
///
/// Once the signal completes, every read, write, send and receive fails
/// with [`io::ErrorKind::ConnectionAborted`], so the forward ends then (a
/// share revoked or expired, say, ending the streams it had already
/// joined). Shutting down still reaches the destination.
///
/// The signal is polled by whichever task uses the destination (a
/// forward's task), and wakes it.
pub struct Stoppable<D> {
    inner: D,
    stop: StopCell,
}

impl<D> fmt::Debug for Stoppable<D> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Stoppable").finish_non_exhaustive()
    }
}

impl<D> Stoppable<D> {
    /// `inner`, until `stop` completes.
    pub fn new(inner: D, stop: impl Future<Output = ()> + Send + 'static) -> Self {
        Self {
            inner,
            stop: StopCell::new(stop),
        }
    }

    /// The destination it wraps.
    pub fn into_inner(self) -> D {
        self.inner
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Stoppable<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.stop.stopped(cx) {
            return Poll::Ready(Err(stopped()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Stoppable<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.stop.stopped(cx) {
            return Poll::Ready(Err(stopped()));
        }
        Pin::new(&mut this.inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.stop.stopped(cx) {
            return Poll::Ready(Err(stopped()));
        }
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[async_trait]
impl<D: DatagramSocket> DatagramSocket for Stoppable<D> {
    async fn send(&self, datagram: &[u8]) -> io::Result<()> {
        let mut sending = self.inner.send(datagram);
        std::future::poll_fn(|cx| {
            if self.stop.stopped(cx) {
                return Poll::Ready(Err(stopped()));
            }
            sending.as_mut().poll(cx)
        })
        .await
    }

    async fn recv(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut receiving = self.inner.recv(buffer);
        std::future::poll_fn(|cx| {
            if self.stop.stopped(cx) {
                return Poll::Ready(Err(stopped()));
            }
            receiving.as_mut().poll(cx)
        })
        .await
    }
}

impl Destination {
    /// Join the forward to `stream` until `stop` completes: then the
    /// forward ends ([`Stoppable`]).
    pub fn stream_until(
        stream: impl ByteStream,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> Self {
        Self::stream(Stoppable::new(stream, stop))
    }

    /// Carry the forward's datagrams to and from `socket` until `stop`
    /// completes: then the forward ends ([`Stoppable`]).
    pub fn datagrams_until(
        socket: impl DatagramSocket,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> Self {
        Self::datagrams(Stoppable::new(socket, stop))
    }
}

#[cfg(test)]
mod tests {
    use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use switchy_async::sync::oneshot;

    use super::*;

    #[switchy_async::test]
    async fn a_stopped_stream_fails_reads_and_writes() {
        let (near, mut far) = switchy_async::io::duplex(64);
        let (stop, stopped_rx) = oneshot::channel::<()>();
        let mut stream = Stoppable::new(near, async move {
            let _ = stopped_rx.await;
        });
        far.write_all(b"hi").await.unwrap();
        let mut buffer = [0; 2];
        stream.read_exact(&mut buffer).await.unwrap();
        assert_eq!(&buffer, b"hi");
        let reading = switchy_async::task::spawn(async move {
            let mut buffer = [0; 1];
            let read = stream.read(&mut buffer).await;
            (read, stream)
        });
        stop.send(()).unwrap();
        let (read, mut stream) = reading.await.unwrap();
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(
            stream.write_all(b"x").await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        stream.shutdown().await.unwrap();
    }
}
