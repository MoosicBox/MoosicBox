//! TCP sockets on Windows.
//!
//! Reads and writes are overlapped operations on the runtime's completion port. Connecting runs a
//! blocking call on the blocking pool (one thread per connect in flight). A listener does not block:
//! the system signals an event when a connection comes, and a wait of the thread pool on that event
//! wakes who accepts. It holds no thread, and dropping it frees its port at once.

use std::{
    ffi::c_void,
    fmt, io,
    mem::ManuallyDrop,
    net::{self, SocketAddr},
    os::windows::io::{
        AsRawHandle, AsRawSocket, AsSocket, BorrowedSocket, FromRawHandle, FromRawSocket,
        IntoRawSocket, OwnedHandle, OwnedSocket, RawSocket,
    },
    pin::Pin,
    ptr,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll, Waker, ready},
};

use socket2::{Domain, Protocol, Socket, Type};
use windows_sys::Win32::{
    Foundation::HANDLE,
    Networking::WinSock::{
        FD_ACCEPT, SIO_TCP_INITIAL_RTO, SOCKET, TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS,
        TCP_INITIAL_RTO_PARAMETERS, WSAEVENT, WSAEventSelect, WSAGetLastError, WSAIoctl,
    },
    System::Threading::{
        CloseThreadpoolWait, CreateEventW, CreateThreadpoolWait,
        DisassociateCurrentThreadFromCallback, PTP_CALLBACK_INSTANCE, PTP_WAIT, SetThreadpoolWait,
        WaitForThreadpoolWaitCallbacks,
    },
};

use super::addr::{ToSocketAddrs, resolve};
use crate::{
    native::{
        task::spawn_blocking,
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
        let stream = spawn_blocking(move || connect_first(&addrs))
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

impl AsSocket for TcpStream {
    fn as_socket(&self) -> BorrowedSocket<'_> {
        match self.io.owner() {
            Owner::Socket(socket) => socket.as_socket(),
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

/// Connects to the first of `addrs` that accepts.
fn connect_first(addrs: &[SocketAddr]) -> io::Result<net::TcpStream> {
    let mut error = None;
    for addr in addrs {
        let connected = if addr.ip().is_loopback() {
            connect_loopback(*addr)
        } else {
            net::TcpStream::connect(addr)
        };
        match connected {
            Ok(stream) => return Ok(stream),
            Err(e) => error = Some(e),
        }
    }
    Err(error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "could not resolve to any address",
        )
    }))
}

/// Connects to a port of this machine. That nobody listens there is known after the first attempt;
/// by default the system tries again for two seconds.
fn connect_loopback(addr: SocketAddr) -> io::Result<net::TcpStream> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    connect_in_one_attempt(&socket)?;
    socket.connect(&addr.into())?;
    Ok(socket.into())
}

/// Has `socket` send its first packet only once. (Windows 10 has this since version 1709; older
/// ones go on trying as usual.)
fn connect_in_one_attempt(socket: &Socket) -> io::Result<()> {
    let wanted = TCP_INITIAL_RTO_PARAMETERS {
        // (The time to wait stays that of the system.)
        Rtt: 0,
        #[allow(clippy::cast_possible_truncation)] // The field is a byte, as in C.
        MaxSynRetransmissions: TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS as u8,
    };
    let size = u32::try_from(size_of::<TCP_INITIAL_RTO_PARAMETERS>()).map_err(io::Error::other)?;
    let socket = SOCKET::try_from(socket.as_raw_socket()).map_err(io::Error::other)?;
    let mut written = 0;
    // SAFETY: `socket` is live, `wanted` is as long as told, nothing but the number is written, and
    // nothing goes on after the call.
    unsafe {
        WSAIoctl(
            socket,
            SIO_TCP_INITIAL_RTO,
            (&raw const wanted).cast(),
            size,
            ptr::null_mut(),
            0,
            &raw mut written,
            ptr::null_mut(),
            None,
        );
    }
    Ok(())
}

/// Has the system signal `event` for `events` of `socket`; none for no events.
fn select_events(socket: &impl AsRawSocket, event: HANDLE, events: u32) -> io::Result<()> {
    let socket = SOCKET::try_from(socket.as_raw_socket()).map_err(io::Error::other)?;
    // SAFETY: `socket` is live, and so is `event` where it is not null.
    let failed = unsafe { WSAEventSelect(socket, event as WSAEVENT, events.cast_signed()) } != 0;
    if failed {
        // SAFETY: reads this thread's last socket error.
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    Ok(())
}

/// Who waits for a connection.
#[derive(Default)]
struct Waiting(Mutex<Option<Waker>>);

impl Waiting {
    fn replace(&self, waker: Option<Waker>) -> Option<Waker> {
        std::mem::replace(
            &mut *self.0.lock().unwrap_or_else(PoisonError::into_inner),
            waker,
        )
    }
}

/// The thread pool's wait on an event, which wakes who waits when the event is signalled.
struct EventWait {
    wait: PTP_WAIT,
    waiting: Arc<Waiting>,
    /// Resets itself. (Closed after the wait, which `drop` ends.)
    event: OwnedHandle,
}

impl EventWait {
    fn new() -> io::Result<Self> {
        // SAFETY: an unnamed event that resets itself, not signalled, owned here.
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new handle that nothing else owns.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        let waiting = Arc::new(Waiting::default());
        // SAFETY: `waiting` lives until `drop` has ended the wait and its callbacks.
        let wait = unsafe {
            CreateThreadpoolWait(
                Some(signalled),
                Arc::as_ptr(&waiting).cast_mut().cast(),
                ptr::null(),
            )
        };
        if wait == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            wait,
            waiting,
            event,
        })
    }

    /// Has the next signal wake `waker`, also one that came already and woke nobody.
    fn wake_later(&self, waker: &Waker) {
        // (Dropped here, without the lock.)
        drop(self.waiting.replace(Some(waker.clone())));
        // SAFETY: both handles are live. A callback is for one signal, so this asks for the next.
        unsafe { SetThreadpoolWait(self.wait, self.event.as_raw_handle(), ptr::null()) };
    }
}

impl Drop for EventWait {
    fn drop(&mut self) {
        // SAFETY: ends our wait. No callback starts after the first call, and the second returns when
        // none sees `waiting` any more: one that wakes somebody no longer counts as running, so this
        // may be called by that waker. Nothing waits on the event when it is closed.
        unsafe {
            SetThreadpoolWait(self.wait, ptr::null_mut(), ptr::null());
            WaitForThreadpoolWaitCallbacks(self.wait, 1);
            CloseThreadpoolWait(self.wait);
        }
    }
}

unsafe extern "system" fn signalled(
    callback: PTP_CALLBACK_INSTANCE,
    waiting: *mut c_void,
    _wait: PTP_WAIT,
    _result: u32,
) {
    // SAFETY: `EventWait` keeps it alive while a callback counts as running, as this one does.
    let waker = unsafe { &*waiting.cast::<Waiting>() }.replace(None);
    // The waker may drop the listener, whose `drop` waits for running callbacks. From here on this
    // one is none, and uses nothing of the listener.
    // SAFETY: `callback` is the one that runs on this thread.
    unsafe { DisassociateCurrentThreadFromCallback(callback) };
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// A TCP socket listening for connections.
pub struct TcpListener {
    listener: net::TcpListener,
    wait: EventWait,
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

    /// Wraps a std listener, which no longer blocks.
    ///
    /// # Errors
    ///
    /// * The OS error waiting for its connections
    pub fn from_std(listener: net::TcpListener) -> io::Result<Self> {
        let wait = EventWait::new()?;
        // (This also makes it non-blocking.)
        select_events(&listener, wait.event.as_raw_handle(), FD_ACCEPT)?;
        Ok(Self { listener, wait })
    }

    /// Waits for a connection.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub async fn accept(&self) -> io::Result<(TcpStream, SocketAddr)> {
        std::future::poll_fn(|cx| self.poll_accept(cx)).await
    }

    /// Polls for a connection. Only the task that polled last is woken.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn poll_accept(&self, cx: &mut Context<'_>) -> Poll<io::Result<(TcpStream, SocketAddr)>> {
        // First, so that a connection that comes meanwhile wakes. The event is signalled again only
        // after a call of `accept`, then also for a connection that waits already.
        self.wait.wake_later(cx.waker());
        let (stream, addr) = match self.listener.accept() {
            Ok(accepted) => accepted,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
            Err(e) => return Poll::Ready(Err(e)),
        };
        // A connection inherits the event and that it does not block.
        select_events(&stream, ptr::null_mut(), 0)?;
        stream.set_nonblocking(false)?;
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
