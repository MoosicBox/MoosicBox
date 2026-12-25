//! Unix domain sockets.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use switchy_async::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{UnixListener, UnixStream},
};

use crate::{Name, unsupported};

/// A bound socket, accepting connections.
#[derive(Debug)]
pub struct Listener(UnixListener);

impl Listener {
    /// Binds `name`. Dropping the listener leaves the socket's path behind.
    ///
    /// # Errors
    ///
    /// * If the path exists ([`io::ErrorKind::AddrInUse`]) or cannot be created
    /// * If `name` is a pipe's
    pub fn bind(name: &Name) -> io::Result<Self> {
        match name {
            Name::Path(path) => UnixListener::bind(path).map(Self),
            Name::Pipe(_) => Err(unsupported(name)),
        }
    }

    /// Waits for a connection.
    ///
    /// # Errors
    ///
    /// * The operating system's error
    pub async fn accept(&self) -> io::Result<Stream> {
        self.0.accept().await.map(|(stream, _)| Stream(stream))
    }
}

/// A connection.
#[derive(Debug)]
pub struct Stream(UnixStream);

impl Stream {
    /// Connects to the listener bound to `name`.
    ///
    /// # Errors
    ///
    /// * If nothing is at the path ([`io::ErrorKind::NotFound`]), nothing listens there
    ///   ([`io::ErrorKind::ConnectionRefused`]), or it may not be used
    /// * If `name` is a pipe's
    pub async fn connect(name: &Name) -> io::Result<Self> {
        match name {
            Name::Path(path) => UnixStream::connect(path).await.map(Self),
            Name::Pipe(_) => Err(unsupported(name)),
        }
    }

    /// The user the peer runs as.
    ///
    /// # Errors
    ///
    /// * If the operating system cannot say
    pub fn peer_uid(&self) -> io::Result<u32> {
        self.0.peer_cred().map(|cred| cred.uid())
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
