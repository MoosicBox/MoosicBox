//! TCP sockets on Windows.
//!
//! Reads and writes are overlapped operations on the runtime's completion port. Connecting and
//! accepting run the `std` calls on the blocking pool (one thread per accept or connect in
//! flight); an accept whose future was dropped keeps its connection for the next `accept`.

use std::{
    fmt,
    future::Future as _,
    io,
    mem::ManuallyDrop,
    net::{self, SocketAddr},
    os::windows::io::{AsRawSocket, FromRawSocket, IntoRawSocket, OwnedSocket, RawSocket},
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll, ready},
};

use super::addr::{ToSocketAddrs, resolve};
use crate::{
    native::{
        task::{JoinHandle, spawn_blocking},
        windows_io::{OverlappedIo, Owner},
    },
    shared::io::{AsyncRead, AsyncWrite, ReadBuf},
};

/// A TCP connection.
pub struct TcpStream {
    io: OverlappedIo,
}

impl fmt::Debug for TcpStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.with_std(|stream| stream.fmt(f))
    }
}

impl TcpStream {
    /// Connects to the first address of `addr` that accepts.
    ///
    /// # Errors
    ///
    /// * The last connection error, or a resolution error
    pub async fn connect<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let addrs = resolve(addr).await?;
        let stream = spawn_blocking(move || net::TcpStream::connect(&addrs[..]))
            .await
            .map_err(io::Error::from)??;
        Self::from_std(stream)
    }

    /// Wraps a std stream on the current runtime.
    ///
    /// # Errors
    ///
    /// * Outside a runtime, or if the association fails
    pub fn from_std(stream: net::TcpStream) -> io::Result<Self> {
        // SAFETY: the socket comes from a stream we own and stays owned by the `OwnedSocket`.
        let socket = unsafe { OwnedSocket::from_raw_socket(stream.into_raw_socket()) };
        Ok(Self {
            io: OverlappedIo::new(Owner::Socket(socket))?,
        })
    }

    fn with_std<R>(&self, f: impl FnOnce(&net::TcpStream) -> R) -> R {
        // SAFETY: borrows our live socket as a std stream that is never dropped (so never
        // closes it).
        let stream =
            ManuallyDrop::new(unsafe { net::TcpStream::from_raw_socket(self.as_raw_socket()) });
        f(&stream)
    }

    /// The local address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.with_std(net::TcpStream::local_addr)
    }

    /// The peer's address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.with_std(net::TcpStream::peer_addr)
    }

    /// Sets `TCP_NODELAY`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        self.with_std(|stream| stream.set_nodelay(nodelay))
    }

    /// Whether `TCP_NODELAY` is set.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn nodelay(&self) -> io::Result<bool> {
        self.with_std(net::TcpStream::nodelay)
    }

    /// Owned read and write halves.
    #[must_use]
    pub fn into_split(self) -> (OwnedReadHalf, OwnedWriteHalf) {
        let shared = Arc::new(self);
        (
            OwnedReadHalf {
                inner: Arc::clone(&shared),
            },
            OwnedWriteHalf { inner: shared },
        )
    }

    fn shutdown_write(&self) -> io::Result<()> {
        match self.with_std(|stream| stream.shutdown(net::Shutdown::Write)) {
            Err(e) if e.kind() == io::ErrorKind::NotConnected => Ok(()),
            other => other,
        }
    }

    fn poll_shutdown_write(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.io.poll_flush(cx))?;
        Poll::Ready(self.shutdown_write())
    }
}

impl AsRawSocket for TcpStream {
    fn as_raw_socket(&self) -> RawSocket {
        match self.io.owner() {
            Owner::Socket(socket) => socket.as_raw_socket(),
            Owner::Handle(_) => unreachable!("a TCP stream owns a socket"),
        }
    }
}

impl AsyncRead for TcpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.io.poll_read(cx, buf)
    }
}

impl AsyncWrite for TcpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.io.poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.io.poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_shutdown_write(cx)
    }
}

/// The owned read half of a [`TcpStream`].
#[derive(Debug)]
pub struct OwnedReadHalf {
    inner: Arc<TcpStream>,
}

/// The owned write half of a [`TcpStream`].
#[derive(Debug)]
pub struct OwnedWriteHalf {
    inner: Arc<TcpStream>,
}

impl OwnedReadHalf {
    /// The peer's address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.inner.peer_addr()
    }

    /// The local address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }
}

impl OwnedWriteHalf {
    /// The peer's address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.inner.peer_addr()
    }

    /// The local address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }
}

impl AsyncRead for OwnedReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.inner.io.poll_read(cx, buf)
    }
}

impl AsyncWrite for OwnedWriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.inner.io.poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.inner.io.poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.inner.poll_shutdown_write(cx)
    }
}

type Accepted = io::Result<(net::TcpStream, SocketAddr)>;

/// A TCP socket listening for connections.
pub struct TcpListener {
    listener: Arc<net::TcpListener>,
    in_flight: Mutex<Option<JoinHandle<Accepted>>>,
}

impl fmt::Debug for TcpListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.listener.fmt(f)
    }
}

impl TcpListener {
    /// Binds a listener to the first address of `addr` that binds.
    ///
    /// # Errors
    ///
    /// * The last bind error, or a resolution error
    pub async fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let addrs = resolve(addr).await?;
        Self::from_std(net::TcpListener::bind(&addrs[..])?)
    }

    /// Wraps a std listener (left blocking: accepts run on the blocking pool).
    ///
    /// # Errors
    ///
    /// * The OS error setting it blocking
    pub fn from_std(listener: net::TcpListener) -> io::Result<Self> {
        listener.set_nonblocking(false)?;
        Ok(Self {
            listener: Arc::new(listener),
            in_flight: Mutex::new(None),
        })
    }

    /// Waits for a connection.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub async fn accept(&self) -> io::Result<(TcpStream, SocketAddr)> {
        std::future::poll_fn(|cx| self.poll_accept(cx)).await
    }

    /// Polls for a connection.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn poll_accept(&self, cx: &mut Context<'_>) -> Poll<io::Result<(TcpStream, SocketAddr)>> {
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let handle = in_flight.get_or_insert_with(|| {
            let listener = Arc::clone(&self.listener);
            spawn_blocking(move || listener.accept())
        });
        let result = ready!(Pin::new(handle).poll(cx));
        *in_flight = None;
        let (stream, addr) = result.map_err(io::Error::from)??;
        Poll::Ready(TcpStream::from_std(stream).map(|stream| (stream, addr)))
    }

    /// The local address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}
