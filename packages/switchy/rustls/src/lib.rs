//! Async TLS streams: a `rustls` connection driven over a `switchy_async` byte stream.
//!
//! [`connect`] runs a client handshake and [`accept`] a server handshake. Both return a
//! [`TlsStream`], which is itself `AsyncRead + AsyncWrite`. Verification and every other
//! security decision belong to the `rustls` configuration passed in.
//!
//! A peer that closes the connection without `close_notify` makes reads fail with
//! [`std::io::ErrorKind::UnexpectedEof`], so a truncated stream is never mistaken for a
//! complete one.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    future::poll_fn,
    io::{self, Read, Write},
    ops::{Deref, DerefMut},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

pub use rustls;
use rustls::{ClientConfig, ClientConnection, ConnectionCommon, ServerConfig, ServerConnection};
use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};

/// A TLS connection over `IO`; `C` is [`ClientConnection`] or [`ServerConnection`].
#[derive(Debug)]
pub struct TlsStream<IO, C> {
    io: IO,
    connection: C,
    shutdown: bool,
}

/// A client-side TLS stream.
pub type ClientTlsStream<IO> = TlsStream<IO, ClientConnection>;
/// A server-side TLS stream.
pub type ServerTlsStream<IO> = TlsStream<IO, ServerConnection>;

/// Connect as a client: run the handshake for `name` over `io`.
///
/// # Errors
///
/// * The `rustls` error (as [`io::ErrorKind::InvalidData`]) if the handshake fails,
///   including certificate verification
/// * Any I/O error from `io`; [`io::ErrorKind::UnexpectedEof`] if the peer closes first
pub async fn connect<IO: AsyncRead + AsyncWrite + Unpin>(
    config: Arc<ClientConfig>,
    name: rustls::pki_types::ServerName<'static>,
    io: IO,
) -> io::Result<ClientTlsStream<IO>> {
    let connection = ClientConnection::new(config, name).map_err(invalid)?;
    let mut stream = TlsStream::new(io, connection);
    poll_fn(|cx| stream.poll_handshake(cx)).await?;
    Ok(stream)
}

/// Accept as a server: run the handshake over `io`.
///
/// # Errors
///
/// * As [`connect`]
pub async fn accept<IO: AsyncRead + AsyncWrite + Unpin>(
    config: Arc<ServerConfig>,
    io: IO,
) -> io::Result<ServerTlsStream<IO>> {
    let connection = ServerConnection::new(config).map_err(invalid)?;
    let mut stream = TlsStream::new(io, connection);
    poll_fn(|cx| stream.poll_handshake(cx)).await?;
    Ok(stream)
}

fn invalid(error: rustls::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

/// Adapts the async stream to the blocking `Read`/`Write` rustls drives, turning
/// `Pending` into `WouldBlock` (with the waker registered).
struct SyncIo<'a, 'b, IO> {
    io: &'a mut IO,
    cx: &'a mut Context<'b>,
}

impl<IO: AsyncRead + Unpin> Read for SyncIo<'_, '_, IO> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut buf = ReadBuf::new(buf);
        match Pin::new(&mut *self.io).poll_read(self.cx, &mut buf) {
            Poll::Ready(Ok(())) => Ok(buf.filled().len()),
            Poll::Ready(Err(error)) => Err(error),
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }
}

impl<IO: AsyncWrite + Unpin> Write for SyncIo<'_, '_, IO> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match Pin::new(&mut *self.io).poll_write(self.cx, buf) {
            Poll::Ready(result) => result,
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match Pin::new(&mut *self.io).poll_flush(self.cx) {
            Poll::Ready(result) => result,
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }
}

fn ready<T>(result: io::Result<T>) -> Poll<io::Result<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Poll::Pending,
        other => Poll::Ready(other),
    }
}

impl<IO, C, D> TlsStream<IO, C>
where
    IO: AsyncRead + AsyncWrite + Unpin,
    C: DerefMut + Deref<Target = ConnectionCommon<D>> + Unpin,
    D: rustls::SideData,
{
    const fn new(io: IO, connection: C) -> Self {
        Self {
            io,
            connection,
            shutdown: false,
        }
    }

    /// The transport and the TLS connection (for the negotiated ALPN protocol, peer
    /// certificates and so on).
    pub const fn get_ref(&self) -> (&IO, &C) {
        (&self.io, &self.connection)
    }

    /// The transport and the TLS connection, mutably.
    pub const fn get_mut(&mut self) -> (&mut IO, &mut C) {
        (&mut self.io, &mut self.connection)
    }

    /// Give back the transport and the TLS connection.
    pub fn into_inner(self) -> (IO, C) {
        (self.io, self.connection)
    }

    /// Read TLS records from the transport and process them. `Ok(0)` is end of stream.
    fn read_tls(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        let mut io = SyncIo {
            io: &mut self.io,
            cx,
        };
        let read = match ready(self.connection.read_tls(&mut io)) {
            Poll::Ready(Ok(read)) => read,
            other => return other,
        };
        if let Err(error) = self.connection.process_new_packets() {
            // Send the alert rustls queued for the peer, then fail.
            let _ = self.write_tls(cx);
            return Poll::Ready(Err(invalid(error)));
        }
        Poll::Ready(Ok(read))
    }

    /// Write queued TLS records to the transport.
    fn write_tls(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        let mut io = SyncIo {
            io: &mut self.io,
            cx,
        };
        ready(self.connection.write_tls(&mut io))
    }

    /// Write every queued record, then flush the transport.
    fn flush_tls(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.connection.wants_write() {
            match self.write_tls(cx) {
                Poll::Ready(Ok(0)) => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
                Poll::Ready(Ok(_)) => {}
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_handshake(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            match self.flush_tls(cx) {
                Poll::Ready(Ok(())) => {}
                other => return other,
            }
            if !self.connection.is_handshaking() {
                return Poll::Ready(Ok(()));
            }
            match self.read_tls(cx) {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "peer closed during the TLS handshake",
                    )));
                }
                Poll::Ready(Ok(_)) => {}
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl<IO, C, D> AsyncRead for TlsStream<IO, C>
where
    IO: AsyncRead + AsyncWrite + Unpin,
    C: DerefMut + Deref<Target = ConnectionCommon<D>> + Unpin,
    D: rustls::SideData,
{
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            match this.connection.reader().read(buf.initialize_unfilled()) {
                Ok(read) => {
                    buf.advance(read);
                    return Poll::Ready(Ok(()));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Poll::Ready(Err(error)),
            }
            // Answer anything the peer needs (key updates, alerts) before waiting.
            if this.connection.wants_write()
                && let Poll::Ready(Err(error)) = this.flush_tls(cx)
            {
                return Poll::Ready(Err(error));
            }
            match this.read_tls(cx) {
                // After end of stream the reader reports `Ok(0)` for a clean close_notify
                // and `UnexpectedEof` otherwise.
                Poll::Ready(Ok(_)) => {}
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl<IO, C, D> AsyncWrite for TlsStream<IO, C>
where
    IO: AsyncRead + AsyncWrite + Unpin,
    C: DerefMut + Deref<Target = ConnectionCommon<D>> + Unpin,
    D: rustls::SideData,
{
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        // Make room: rustls bounds the plaintext it buffers.
        if this.connection.wants_write() {
            match this.flush_tls(cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
        let written = this.connection.writer().write(buf)?;
        // Start sending; completion is `poll_flush`'s job.
        if let Poll::Ready(Err(error)) = this.flush_tls(cx) {
            return Poll::Ready(Err(error));
        }
        if written == 0 && !buf.is_empty() {
            return Poll::Pending;
        }
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.connection.writer().flush()?;
        this.flush_tls(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.shutdown {
            this.connection.send_close_notify();
            this.shutdown = true;
        }
        match this.flush_tls(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut this.io).poll_shutdown(cx),
            other => other,
        }
    }
}
