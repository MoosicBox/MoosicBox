//! UDP sockets on Windows.
//!
//! Sends and receives are overlapped `WSASendTo`/`WSARecvFrom` operations on the runtime's
//! completion port, so a waiting socket holds no thread. Each socket has at most one receive
//! and one send in flight:
//!
//! * A receive goes into the socket's own 64 KiB buffer (room for any IPv4 or non-jumbo IPv6
//!   datagram). A `recv`/`recv_from`/`readable` starts one when none is in flight; its
//!   completion keeps the datagram (and sender) until the next receive takes it, so a dropped
//!   receive future loses nothing.
//! * A send copies the datagram into its op and reports it sent once the op has started; an
//!   error the completion reports surfaces from the next send. A send waits only while the
//!   previous one is still in flight.
//!
//! Dropping the socket cancels what is in flight; each op keeps the socket open until its
//! completion is dequeued.
//!
//! # Datagrams larger than the buffer
//!
//! As with `std` (and Tokio) on Windows, a receive into a buffer smaller than the datagram
//! fails with `WSAEMSGSIZE` (OS error 10040), and the datagram is discarded.

use std::{
    fmt, io,
    mem::{self, ManuallyDrop},
    net::{self, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    os::windows::io::{
        AsRawSocket, AsSocket, BorrowedSocket, FromRawSocket, IntoRawSocket, OwnedSocket, RawSocket,
    },
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
};

use windows_sys::Win32::{
    Foundation::HANDLE,
    Networking::WinSock::{
        AF_INET, AF_INET6, IN_ADDR, IN_ADDR_0, IN6_ADDR, IN6_ADDR_0, INVALID_SOCKET, SOCKADDR,
        SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_IN6_0, SOCKADDR_STORAGE, SOCKET, WSA_IO_PENDING,
        WSA_OPERATION_ABORTED, WSABUF, WSAEMSGSIZE, WSAGetLastError, WSAGetOverlappedResult,
        WSARecvFrom, WSASendTo,
    },
    System::IO::CancelIoEx,
};

use super::addr::{ToSocketAddrs, resolve};
use crate::{
    native::{
        no_runtime,
        scheduler::{Shared, current},
        sys::iocp::Op,
    },
    shared::io::ReadBuf,
};

/// The receive buffer: the largest UDP payload (IPv4 or non-jumbo IPv6) fits.
const RECV_SIZE: usize = 64 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn last_wsa_error() -> io::Error {
    // SAFETY: reads this thread's last socket error.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

fn no_addresses() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "could not resolve to any address",
    )
}

/// `addr` as a Winsock socket address and its length.
fn to_sockaddr(addr: &SocketAddr) -> (SOCKADDR_STORAGE, i32) {
    let mut storage = SOCKADDR_STORAGE::default();
    let len = match addr {
        SocketAddr::V4(v4) => {
            let sin = SOCKADDR_IN {
                sin_family: AF_INET,
                sin_port: v4.port().to_be(),
                sin_addr: IN_ADDR {
                    S_un: IN_ADDR_0 {
                        S_addr: u32::from_ne_bytes(v4.ip().octets()),
                    },
                },
                sin_zero: [0; 8],
            };
            // SAFETY: `SOCKADDR_IN` fits in `SOCKADDR_STORAGE`; both are plain old data.
            unsafe { (&raw mut storage).cast::<SOCKADDR_IN>().write(sin) };
            mem::size_of::<SOCKADDR_IN>()
        }
        SocketAddr::V6(v6) => {
            let sin6 = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_port: v6.port().to_be(),
                sin6_flowinfo: v6.flowinfo(),
                sin6_addr: IN6_ADDR {
                    u: IN6_ADDR_0 {
                        Byte: v6.ip().octets(),
                    },
                },
                Anonymous: SOCKADDR_IN6_0 {
                    sin6_scope_id: v6.scope_id(),
                },
            };
            // SAFETY: `SOCKADDR_IN6` fits in `SOCKADDR_STORAGE`; both are plain old data.
            unsafe { (&raw mut storage).cast::<SOCKADDR_IN6>().write(sin6) };
            mem::size_of::<SOCKADDR_IN6>()
        }
    };
    (storage, i32::try_from(len).unwrap_or(i32::MAX))
}

/// The socket address Winsock wrote into `storage`.
fn from_sockaddr(storage: &SOCKADDR_STORAGE) -> io::Result<SocketAddr> {
    match storage.ss_family {
        AF_INET => {
            // SAFETY: the family says `storage` holds a `SOCKADDR_IN`.
            let sin = unsafe { (&raw const *storage).cast::<SOCKADDR_IN>().read() };
            // SAFETY: every variant of the union is a view of the same four bytes.
            let ip = Ipv4Addr::from(unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes());
            Ok(SocketAddr::V4(SocketAddrV4::new(
                ip,
                u16::from_be(sin.sin_port),
            )))
        }
        AF_INET6 => {
            // SAFETY: the family says `storage` holds a `SOCKADDR_IN6`.
            let sin6 = unsafe { (&raw const *storage).cast::<SOCKADDR_IN6>().read() };
            // SAFETY: every variant of the unions is a view of the same bytes.
            let (ip, scope_id) = unsafe { (sin6.sin6_addr.u.Byte, sin6.Anonymous.sin6_scope_id) };
            Ok(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(ip),
                u16::from_be(sin6.sin6_port),
                sin6.sin6_flowinfo,
                scope_id,
            )))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "received from an address that is not IPv4 or IPv6",
        )),
    }
}

#[derive(Debug, Default)]
enum RecvSide {
    #[default]
    Idle,
    Pending(Option<Waker>),
    Ready(Vec<u8>, SocketAddr),
    Error(io::Error),
}

#[derive(Debug, Default)]
enum SendSide {
    #[default]
    Idle,
    Pending(Option<Waker>),
    Error(io::Error),
}

#[derive(Debug)]
struct Inner {
    socket: OwnedSocket,
    recv: Mutex<RecvSide>,
    send: Mutex<SendSide>,
}

impl Inner {
    fn raw(&self) -> SOCKET {
        SOCKET::try_from(self.socket.as_raw_socket()).unwrap_or(INVALID_SOCKET)
    }

    /// The bytes a completed op on this socket transferred.
    fn result(&self, op: &Op) -> io::Result<u32> {
        let mut n = 0_u32;
        let mut flags = 0_u32;
        // SAFETY: `op`'s operation completed; this only reads its result.
        let ok = unsafe {
            WSAGetOverlappedResult(
                self.raw(),
                &raw const op.overlapped,
                &raw mut n,
                0,
                &raw mut flags,
            )
        };
        if ok == 0 {
            Err(last_wsa_error())
        } else {
            Ok(n)
        }
    }
}

/// An overlapped `WSARecvFrom` in flight. Winsock writes the sender and flags at completion,
/// so they live here with the buffer.
#[repr(C)]
struct RecvOp {
    header: Op,
    buf: Vec<u8>,
    from: SOCKADDR_STORAGE,
    from_len: i32,
    flags: u32,
    inner: Arc<Inner>,
}

/// An overlapped `WSASendTo` in flight.
#[repr(C)]
struct SendOp {
    header: Op,
    buf: Vec<u8>,
    to: SOCKADDR_STORAGE,
    inner: Arc<Inner>,
}

fn is_aborted(err: &io::Error) -> bool {
    err.raw_os_error() == Some(WSA_OPERATION_ABORTED)
}

unsafe fn recv_complete(op: *mut Op) {
    // SAFETY: this op was leaked from a `Box<RecvOp>` (its header first) by `start_recv`.
    let mut op = unsafe { Box::from_raw(op.cast::<RecvOp>()) };
    let next = match op.inner.result(&op.header) {
        Ok(n) => {
            op.buf.truncate(usize::try_from(n).unwrap_or(0));
            match from_sockaddr(&op.from) {
                Ok(from) => RecvSide::Ready(mem::take(&mut op.buf), from),
                Err(e) => RecvSide::Error(e),
            }
        }
        Err(e) if is_aborted(&e) => RecvSide::Idle,
        Err(e) => RecvSide::Error(e),
    };
    let waker = {
        let mut side = lock(&op.inner.recv);
        let waker = match &mut *side {
            RecvSide::Pending(waker) => waker.take(),
            _ => None,
        };
        *side = next;
        waker
    };
    drop(op);
    if let Some(waker) = waker {
        waker.wake();
    }
}

unsafe fn send_complete(op: *mut Op) {
    // SAFETY: this op was leaked from a `Box<SendOp>` (its header first) by `start_send`.
    let op = unsafe { Box::from_raw(op.cast::<SendOp>()) };
    let next = match op.inner.result(&op.header) {
        Ok(_) => SendSide::Idle,
        Err(e) if is_aborted(&e) => SendSide::Idle,
        Err(e) => SendSide::Error(e),
    };
    let waker = {
        let mut side = lock(&op.inner.send);
        let waker = match &mut *side {
            SendSide::Pending(waker) => waker.take(),
            _ => None,
        };
        *side = next;
        waker
    };
    drop(op);
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// Starts an overlapped receive. On an immediate failure no completion is queued: the op is
/// reclaimed and the error returned.
fn start_recv(inner: &Arc<Inner>) -> io::Result<()> {
    let op = Box::into_raw(Box::new(RecvOp {
        header: Op::new(recv_complete),
        buf: vec![0; RECV_SIZE],
        from: SOCKADDR_STORAGE::default(),
        from_len: i32::try_from(mem::size_of::<SOCKADDR_STORAGE>()).unwrap_or(i32::MAX),
        flags: 0,
        inner: Arc::clone(inner),
    }));
    // SAFETY: `op` is a live allocation leaked until its completion (or reclaimed below), so
    // the buffer, sender address, its length and the flags stay valid while Winsock may write
    // them.
    let started = unsafe {
        let wsabuf = WSABUF {
            len: u32::try_from((*op).buf.len()).unwrap_or(u32::MAX),
            buf: (*op).buf.as_mut_ptr(),
        };
        WSARecvFrom(
            inner.raw(),
            &raw const wsabuf,
            1,
            std::ptr::null_mut(),
            &raw mut (*op).flags,
            (&raw mut (*op).from).cast::<SOCKADDR>(),
            &raw mut (*op).from_len,
            &raw mut (*op).header.overlapped,
            None,
        ) == 0
    };
    if started {
        return Ok(());
    }
    let err = last_wsa_error();
    if err.raw_os_error() == Some(WSA_IO_PENDING) {
        return Ok(());
    }
    // SAFETY: the operation failed to start, so no completion will hand the op back.
    drop(unsafe { Box::from_raw(op) });
    Err(err)
}

/// Starts an overlapped send of `buf`, to `target` or (with `None`) the connected peer (see
/// [`start_recv`] for failures).
fn start_send(inner: &Arc<Inner>, buf: Vec<u8>, target: Option<SocketAddr>) -> io::Result<()> {
    let (to, to_len) = target
        .as_ref()
        .map_or_else(|| (SOCKADDR_STORAGE::default(), 0), to_sockaddr);
    let op = Box::into_raw(Box::new(SendOp {
        header: Op::new(send_complete),
        buf,
        to,
        inner: Arc::clone(inner),
    }));
    // SAFETY: `op` is a live allocation leaked until its completion (or reclaimed below).
    let started = unsafe {
        let wsabuf = WSABUF {
            len: u32::try_from((*op).buf.len()).unwrap_or(u32::MAX),
            buf: (*op).buf.as_mut_ptr(),
        };
        let to = if target.is_some() {
            (&raw const (*op).to).cast::<SOCKADDR>()
        } else {
            std::ptr::null()
        };
        WSASendTo(
            inner.raw(),
            &raw const wsabuf,
            1,
            std::ptr::null_mut(),
            0,
            to,
            to_len,
            &raw mut (*op).header.overlapped,
            None,
        ) == 0
    };
    if started {
        return Ok(());
    }
    let err = last_wsa_error();
    if err.raw_os_error() == Some(WSA_IO_PENDING) {
        return Ok(());
    }
    // SAFETY: the operation failed to start, so no completion will hand the op back.
    drop(unsafe { Box::from_raw(op) });
    Err(err)
}

/// A UDP socket (as `tokio::net::UdpSocket`); see the module docs for how it runs.
pub struct UdpSocket {
    inner: Arc<Inner>,
    _runtime: Arc<Shared>,
}

impl fmt::Debug for UdpSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.with_std(|socket| socket.fmt(f))
    }
}

impl UdpSocket {
    /// Binds a socket to the first address of `addr` that binds.
    ///
    /// # Errors
    ///
    /// * The last bind error, or a resolution error
    /// * Outside a runtime, or if the association with the completion port fails
    pub async fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let addrs = resolve(addr).await?;
        let mut last = None;
        for addr in addrs {
            match net::UdpSocket::bind(addr) {
                Ok(socket) => return Self::from_std(socket),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(no_addresses))
    }

    /// Wraps a std socket on the current runtime. The socket is set blocking (overlapped
    /// operations on a non-blocking socket fail instead of pending) and associated with the
    /// runtime's completion port, which a socket can be only once.
    ///
    /// # Errors
    ///
    /// * The OS error setting it blocking
    /// * Outside a runtime, or if the association with the completion port fails
    pub fn from_std(socket: net::UdpSocket) -> io::Result<Self> {
        socket.set_nonblocking(false)?;
        let runtime = current().ok_or_else(no_runtime)?;
        // SAFETY: the socket comes from a std socket we own and stays owned by the
        // `OwnedSocket`.
        let socket = unsafe { OwnedSocket::from_raw_socket(socket.into_raw_socket()) };
        runtime
            .driver
            .poller()
            .associate(socket.as_raw_socket() as HANDLE)?;
        Ok(Self {
            inner: Arc::new(Inner {
                socket,
                recv: Mutex::new(RecvSide::Idle),
                send: Mutex::new(SendSide::Idle),
            }),
            _runtime: runtime,
        })
    }

    /// A std socket for this socket, after cancelling what is in flight (a datagram already
    /// received but not yet taken is dropped).
    ///
    /// It is a duplicate (`WSADuplicateSocket`) of this socket, left blocking. The underlying
    /// socket stays associated with this runtime's completion port, so use it only with
    /// synchronous calls (as `std` makes), not overlapped I/O.
    ///
    /// # Errors
    ///
    /// * The OS error duplicating the socket
    pub fn into_std(self) -> io::Result<net::UdpSocket> {
        let socket = self.inner.socket.try_clone()?;
        Ok(net::UdpSocket::from(socket))
    }

    fn with_std<R>(&self, f: impl FnOnce(&net::UdpSocket) -> R) -> R {
        // SAFETY: borrows our live socket as a std socket that is never dropped (so never
        // closes it).
        let socket =
            ManuallyDrop::new(unsafe { net::UdpSocket::from_raw_socket(self.as_raw_socket()) });
        f(&socket)
    }

    /// The local address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.with_std(net::UdpSocket::local_addr)
    }

    /// The address the socket is connected to.
    ///
    /// # Errors
    ///
    /// * `NotConnected` if the socket is not connected, or the OS error
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.with_std(net::UdpSocket::peer_addr)
    }

    /// Connects the socket to the first address of `addr` that accepts: [`Self::send`] then
    /// sends there and [`Self::recv`] receives only from there.
    ///
    /// # Errors
    ///
    /// * The last connection error, or a resolution error
    pub async fn connect<A: ToSocketAddrs>(&self, addr: A) -> io::Result<()> {
        let addrs = resolve(addr).await?;
        let mut last = None;
        for addr in addrs {
            match self.with_std(|socket| socket.connect(addr)) {
                Ok(()) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(no_addresses))
    }

    /// Waits until a datagram (or a receive error) is waiting.
    ///
    /// # Errors
    ///
    /// * Never; kept for Tokio's signature (a receive error is left for the next receive)
    pub async fn readable(&self) -> io::Result<()> {
        std::future::poll_fn(|cx| self.poll_recv_ready(cx)).await
    }

    /// Waits until no send is in flight.
    ///
    /// # Errors
    ///
    /// * Never; kept for Tokio's signature (a send error is left for the next send)
    pub async fn writable(&self) -> io::Result<()> {
        std::future::poll_fn(|cx| self.poll_send_ready(cx)).await
    }

    /// Polls until a datagram (or a receive error) is waiting, starting a receive if none is
    /// in flight.
    ///
    /// # Errors
    ///
    /// * Never; kept for Tokio's signature (a receive error is left for the next receive)
    pub fn poll_recv_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut side = lock(&self.inner.recv);
        match &mut *side {
            RecvSide::Ready(..) | RecvSide::Error(_) => Poll::Ready(Ok(())),
            RecvSide::Pending(waker) => {
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
            RecvSide::Idle => {
                *side = RecvSide::Pending(Some(cx.waker().clone()));
                if let Err(e) = start_recv(&self.inner) {
                    *side = RecvSide::Error(e);
                    return Poll::Ready(Ok(()));
                }
                Poll::Pending
            }
        }
    }

    /// Polls until no send is in flight.
    ///
    /// # Errors
    ///
    /// * Never; kept for Tokio's signature (a send error is left for the next send)
    pub fn poll_send_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut side = lock(&self.inner.send);
        match &mut *side {
            SendSide::Pending(waker) => {
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
            SendSide::Idle | SendSide::Error(_) => Poll::Ready(Ok(())),
        }
    }

    /// Takes the received datagram, starting a receive if none is in flight.
    fn poll_take(&self, cx: &mut Context<'_>) -> Poll<io::Result<(Vec<u8>, SocketAddr)>> {
        let mut side = lock(&self.inner.recv);
        loop {
            match mem::take(&mut *side) {
                RecvSide::Ready(data, from) => return Poll::Ready(Ok((data, from))),
                RecvSide::Error(e) => return Poll::Ready(Err(e)),
                RecvSide::Pending(_) => {
                    *side = RecvSide::Pending(Some(cx.waker().clone()));
                    return Poll::Pending;
                }
                RecvSide::Idle => {
                    *side = RecvSide::Pending(Some(cx.waker().clone()));
                    if let Err(e) = start_recv(&self.inner) {
                        *side = RecvSide::Error(e);
                    }
                }
            }
        }
    }

    /// Copies a received datagram into `buf` (see the module docs for one larger than it).
    fn deliver(data: &[u8], buf: &mut ReadBuf<'_>) -> io::Result<()> {
        if data.len() > buf.remaining() {
            return Err(io::Error::from_raw_os_error(WSAEMSGSIZE));
        }
        buf.put_slice(data);
        Ok(())
    }

    /// Starts a send unless one is in flight; reports the previous send's error first.
    fn poll_start_send(
        &self,
        cx: &mut Context<'_>,
        buf: &[u8],
        target: Option<SocketAddr>,
    ) -> Poll<io::Result<usize>> {
        let mut side = lock(&self.inner.send);
        match mem::take(&mut *side) {
            SendSide::Pending(_) => {
                *side = SendSide::Pending(Some(cx.waker().clone()));
                Poll::Pending
            }
            SendSide::Error(e) => Poll::Ready(Err(e)),
            SendSide::Idle => {
                *side = SendSide::Pending(None);
                match start_send(&self.inner, buf.to_vec(), target) {
                    Ok(()) => Poll::Ready(Ok(buf.len())),
                    Err(e) => {
                        *side = SendSide::Idle;
                        Poll::Ready(Err(e))
                    }
                }
            }
        }
    }

    /// Sends `buf` to the connected peer, returning the bytes sent.
    ///
    /// # Errors
    ///
    /// * `NotConnected` if the socket is not connected, or the OS error (of this send, or of
    ///   the previous one if it failed after starting)
    pub async fn send(&self, buf: &[u8]) -> io::Result<usize> {
        std::future::poll_fn(|cx| self.poll_send(cx, buf)).await
    }

    /// Polls to send `buf` to the connected peer.
    ///
    /// # Errors
    ///
    /// * `NotConnected` if the socket is not connected, or the OS error (of this send, or of
    ///   the previous one if it failed after starting)
    pub fn poll_send(&self, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.poll_start_send(cx, buf, None)
    }

    /// Sends `buf` to the connected peer without waiting.
    ///
    /// # Errors
    ///
    /// * `WouldBlock` if a send is in flight, or the OS error
    pub fn try_send(&self, buf: &[u8]) -> io::Result<usize> {
        let mut cx = Context::from_waker(Waker::noop());
        match self.poll_start_send(&mut cx, buf, None) {
            Poll::Ready(result) => result,
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }

    /// Receives a datagram from the connected peer into `buf`, returning its length (see the
    /// module docs for datagrams larger than `buf`).
    ///
    /// # Errors
    ///
    /// * The OS error
    pub async fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut buf = ReadBuf::new(buf);
        std::future::poll_fn(|cx| self.poll_recv(cx, &mut buf)).await?;
        Ok(buf.filled().len())
    }

    /// Polls to receive a datagram from the connected peer into `buf`'s unfilled part.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn poll_recv(&self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.poll_recv_from(cx, buf).map_ok(|_| ())
    }

    /// Receives a datagram from the connected peer without waiting (starting a receive if
    /// none is in flight).
    ///
    /// # Errors
    ///
    /// * `WouldBlock` if no datagram is waiting, or the OS error
    pub fn try_recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.try_recv_from(buf).map(|(n, _)| n)
    }

    /// Sends `buf` to the first address `target` resolves to, returning the bytes sent.
    ///
    /// # Errors
    ///
    /// * `InvalidInput` if `target` resolves to no address, a resolution error, or the OS
    ///   error (of this send, or of the previous one if it failed after starting)
    pub async fn send_to<A: ToSocketAddrs>(&self, buf: &[u8], target: A) -> io::Result<usize> {
        let target = resolve(target).await?.into_iter().next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "no addresses to send data to")
        })?;
        std::future::poll_fn(|cx| self.poll_send_to(cx, buf, target)).await
    }

    /// Polls to send `buf` to `target`.
    ///
    /// # Errors
    ///
    /// * The OS error (of this send, or of the previous one if it failed after starting)
    pub fn poll_send_to(
        &self,
        cx: &mut Context<'_>,
        buf: &[u8],
        target: SocketAddr,
    ) -> Poll<io::Result<usize>> {
        self.poll_start_send(cx, buf, Some(target))
    }

    /// Sends `buf` to `target` without waiting.
    ///
    /// # Errors
    ///
    /// * `WouldBlock` if a send is in flight, or the OS error
    pub fn try_send_to(&self, buf: &[u8], target: SocketAddr) -> io::Result<usize> {
        let mut cx = Context::from_waker(Waker::noop());
        match self.poll_start_send(&mut cx, buf, Some(target)) {
            Poll::Ready(result) => result,
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }

    /// Receives a datagram into `buf`, returning its length and sender (see the module docs
    /// for datagrams larger than `buf`).
    ///
    /// # Errors
    ///
    /// * The OS error
    pub async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let mut buf = ReadBuf::new(buf);
        let addr = std::future::poll_fn(|cx| self.poll_recv_from(cx, &mut buf)).await?;
        Ok((buf.filled().len(), addr))
    }

    /// Polls to receive a datagram into `buf`'s unfilled part, returning its sender.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn poll_recv_from(
        &self,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<SocketAddr>> {
        self.poll_take(cx).map(|result| {
            let (data, from) = result?;
            Self::deliver(&data, buf)?;
            Ok(from)
        })
    }

    /// Receives a datagram without waiting (starting a receive if none is in flight).
    ///
    /// # Errors
    ///
    /// * `WouldBlock` if no datagram is waiting, or the OS error
    pub fn try_recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let mut cx = Context::from_waker(Waker::noop());
        let mut buf = ReadBuf::new(buf);
        match self.poll_recv_from(&mut cx, &mut buf) {
            Poll::Ready(result) => result.map(|from| (buf.filled().len(), from)),
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }

    /// Whether `SO_BROADCAST` is set.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn broadcast(&self) -> io::Result<bool> {
        self.with_std(net::UdpSocket::broadcast)
    }

    /// Sets `SO_BROADCAST`, which allows sending to a broadcast address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_broadcast(&self, on: bool) -> io::Result<()> {
        self.with_std(|socket| socket.set_broadcast(on))
    }

    /// Whether `IP_MULTICAST_LOOP` is set.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn multicast_loop_v4(&self) -> io::Result<bool> {
        self.with_std(net::UdpSocket::multicast_loop_v4)
    }

    /// Sets `IP_MULTICAST_LOOP`: whether IPv4 multicast sent here loops back to this host.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_multicast_loop_v4(&self, on: bool) -> io::Result<()> {
        self.with_std(|socket| socket.set_multicast_loop_v4(on))
    }

    /// The `IP_MULTICAST_TTL` value.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn multicast_ttl_v4(&self) -> io::Result<u32> {
        self.with_std(net::UdpSocket::multicast_ttl_v4)
    }

    /// Sets `IP_MULTICAST_TTL`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_multicast_ttl_v4(&self, ttl: u32) -> io::Result<()> {
        self.with_std(|socket| socket.set_multicast_ttl_v4(ttl))
    }

    /// Whether `IPV6_MULTICAST_LOOP` is set.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn multicast_loop_v6(&self) -> io::Result<bool> {
        self.with_std(net::UdpSocket::multicast_loop_v6)
    }

    /// Sets `IPV6_MULTICAST_LOOP`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_multicast_loop_v6(&self, on: bool) -> io::Result<()> {
        self.with_std(|socket| socket.set_multicast_loop_v6(on))
    }

    /// The `IP_TTL` value.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn ttl(&self) -> io::Result<u32> {
        self.with_std(net::UdpSocket::ttl)
    }

    /// Sets `IP_TTL`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.with_std(|socket| socket.set_ttl(ttl))
    }

    /// Joins the IPv4 multicast group `multiaddr` on `interface` (`UNSPECIFIED` lets the OS
    /// choose).
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn join_multicast_v4(&self, multiaddr: Ipv4Addr, interface: Ipv4Addr) -> io::Result<()> {
        self.with_std(|socket| socket.join_multicast_v4(&multiaddr, &interface))
    }

    /// Joins the IPv6 multicast group `multiaddr` on the interface with index `interface`
    /// (`0` lets the OS choose).
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn join_multicast_v6(&self, multiaddr: &Ipv6Addr, interface: u32) -> io::Result<()> {
        self.with_std(|socket| socket.join_multicast_v6(multiaddr, interface))
    }

    /// Leaves the IPv4 multicast group `multiaddr` on `interface`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn leave_multicast_v4(&self, multiaddr: Ipv4Addr, interface: Ipv4Addr) -> io::Result<()> {
        self.with_std(|socket| socket.leave_multicast_v4(&multiaddr, &interface))
    }

    /// Leaves the IPv6 multicast group `multiaddr` on the interface with index `interface`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn leave_multicast_v6(&self, multiaddr: &Ipv6Addr, interface: u32) -> io::Result<()> {
        self.with_std(|socket| socket.leave_multicast_v6(multiaddr, interface))
    }

    /// A pending socket error (`SO_ERROR`), if any, clearing it.
    ///
    /// # Errors
    ///
    /// * The OS error reading it
    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        self.with_std(net::UdpSocket::take_error)
    }
}

impl Drop for UdpSocket {
    fn drop(&mut self) {
        // Cancel what is in flight; the completions (aborted) release the shared state, and
        // with it the socket.
        // SAFETY: cancels every operation on our live socket.
        unsafe {
            CancelIoEx(
                self.inner.socket.as_raw_socket() as HANDLE,
                std::ptr::null(),
            )
        };
    }
}

impl AsRawSocket for UdpSocket {
    fn as_raw_socket(&self) -> RawSocket {
        self.inner.socket.as_raw_socket()
    }
}

impl AsSocket for UdpSocket {
    fn as_socket(&self) -> BorrowedSocket<'_> {
        self.inner.socket.as_socket()
    }
}
