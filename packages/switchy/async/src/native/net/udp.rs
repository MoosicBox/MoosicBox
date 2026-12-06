//! UDP sockets.
//!
//! A [`UdpSocket`] is a non-blocking `std` socket registered with the runtime's driver
//! (epoll or kqueue) for both directions. Every operation runs the `std` call once the socket
//! may be ready, and a `WouldBlock` clears that readiness, so a waiting send or receive sleeps
//! until the driver reports the socket again.
//!
//! # Datagrams larger than the buffer
//!
//! As with `std` (and Tokio) on Unix, a receive into a buffer smaller than the datagram fills
//! the buffer, reports its length and discards the rest of the datagram.

use std::{
    fmt, io,
    net::{self, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
    task::{Context, Poll, ready},
};

use super::addr::{ToSocketAddrs, resolve};
use crate::{
    native::{driver::Direction, io_source::PollEvented, sys::Interest},
    shared::io::ReadBuf,
};

/// A UDP socket (as `tokio::net::UdpSocket`).
pub struct UdpSocket {
    io: PollEvented<net::UdpSocket>,
}

impl fmt::Debug for UdpSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.io.get_ref().fmt(f)
    }
}

fn no_addresses() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "could not resolve to any address",
    )
}

impl UdpSocket {
    /// Binds a socket to the first address of `addr` that binds.
    ///
    /// # Errors
    ///
    /// * The last bind error, or a resolution error
    /// * Outside a runtime, or if the OS refuses the registration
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

    /// Wraps a std socket (set non-blocking here) on the current runtime. Tokio requires the
    /// socket to be non-blocking already; this accepts either.
    ///
    /// # Errors
    ///
    /// * The OS error setting it non-blocking
    /// * Outside a runtime, or if the OS refuses the registration
    pub fn from_std(socket: net::UdpSocket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Ok(Self {
            io: PollEvented::new(socket, Interest::BOTH)?,
        })
    }

    /// The std socket (left non-blocking).
    ///
    /// # Errors
    ///
    /// * Never; kept for Tokio's signature
    pub fn into_std(self) -> io::Result<net::UdpSocket> {
        Ok(self.io.into_inner())
    }

    /// The local address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.get_ref().local_addr()
    }

    /// The address the socket is connected to.
    ///
    /// # Errors
    ///
    /// * `NotConnected` if the socket is not connected, or the OS error
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.io.get_ref().peer_addr()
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
            match self.io.get_ref().connect(addr) {
                Ok(()) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(no_addresses))
    }

    /// Waits until the socket may be readable.
    ///
    /// # Errors
    ///
    /// * If the runtime shut down
    pub async fn readable(&self) -> io::Result<()> {
        self.io.registration().ready(Direction::Read).await
    }

    /// Waits until the socket may be writable.
    ///
    /// # Errors
    ///
    /// * If the runtime shut down
    pub async fn writable(&self) -> io::Result<()> {
        self.io.registration().ready(Direction::Write).await
    }

    /// Polls until the socket may be readable.
    ///
    /// # Errors
    ///
    /// * If the runtime shut down
    pub fn poll_recv_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.io.registration().poll_ready(cx, Direction::Read)
    }

    /// Polls until the socket may be writable.
    ///
    /// # Errors
    ///
    /// * If the runtime shut down
    pub fn poll_send_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.io.registration().poll_ready(cx, Direction::Write)
    }

    /// Sends `buf` to the connected peer, returning the bytes sent.
    ///
    /// # Errors
    ///
    /// * `NotConnected` if the socket is not connected, or the OS error
    pub async fn send(&self, buf: &[u8]) -> io::Result<usize> {
        std::future::poll_fn(|cx| self.poll_send(cx, buf)).await
    }

    /// Polls to send `buf` to the connected peer.
    ///
    /// # Errors
    ///
    /// * `NotConnected` if the socket is not connected, or the OS error
    pub fn poll_send(&self, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let socket = self.io.get_ref();
        self.io
            .registration()
            .poll_io(cx, Direction::Write, || socket.send(buf))
    }

    /// Sends `buf` to the connected peer without waiting.
    ///
    /// # Errors
    ///
    /// * `WouldBlock` if the socket is not ready, or the OS error
    pub fn try_send(&self, buf: &[u8]) -> io::Result<usize> {
        let socket = self.io.get_ref();
        self.io
            .registration()
            .try_io(Direction::Write, || socket.send(buf))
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
        let socket = self.io.get_ref();
        let n = ready!(self.io.registration().poll_io(cx, Direction::Read, || {
            socket.recv(buf.initialize_unfilled())
        }))?;
        buf.advance(n);
        Poll::Ready(Ok(()))
    }

    /// Receives a datagram from the connected peer without waiting.
    ///
    /// # Errors
    ///
    /// * `WouldBlock` if no datagram is waiting, or the OS error
    pub fn try_recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let socket = self.io.get_ref();
        self.io
            .registration()
            .try_io(Direction::Read, || socket.recv(buf))
    }

    /// Sends `buf` to the first address `target` resolves to, returning the bytes sent.
    ///
    /// # Errors
    ///
    /// * `InvalidInput` if `target` resolves to no address, a resolution error, or the OS
    ///   error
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
    /// * The OS error
    pub fn poll_send_to(
        &self,
        cx: &mut Context<'_>,
        buf: &[u8],
        target: SocketAddr,
    ) -> Poll<io::Result<usize>> {
        let socket = self.io.get_ref();
        self.io
            .registration()
            .poll_io(cx, Direction::Write, || socket.send_to(buf, target))
    }

    /// Sends `buf` to `target` without waiting.
    ///
    /// # Errors
    ///
    /// * `WouldBlock` if the socket is not ready, or the OS error
    pub fn try_send_to(&self, buf: &[u8], target: SocketAddr) -> io::Result<usize> {
        let socket = self.io.get_ref();
        self.io
            .registration()
            .try_io(Direction::Write, || socket.send_to(buf, target))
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
        let socket = self.io.get_ref();
        let (n, addr) = ready!(self.io.registration().poll_io(cx, Direction::Read, || {
            socket.recv_from(buf.initialize_unfilled())
        }))?;
        buf.advance(n);
        Poll::Ready(Ok(addr))
    }

    /// Receives a datagram without waiting.
    ///
    /// # Errors
    ///
    /// * `WouldBlock` if no datagram is waiting, or the OS error
    pub fn try_recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let socket = self.io.get_ref();
        self.io
            .registration()
            .try_io(Direction::Read, || socket.recv_from(buf))
    }

    /// Whether `SO_BROADCAST` is set.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn broadcast(&self) -> io::Result<bool> {
        self.io.get_ref().broadcast()
    }

    /// Sets `SO_BROADCAST`, which allows sending to a broadcast address.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_broadcast(&self, on: bool) -> io::Result<()> {
        self.io.get_ref().set_broadcast(on)
    }

    /// Whether `IP_MULTICAST_LOOP` is set.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn multicast_loop_v4(&self) -> io::Result<bool> {
        self.io.get_ref().multicast_loop_v4()
    }

    /// Sets `IP_MULTICAST_LOOP`: whether IPv4 multicast sent here loops back to this host.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_multicast_loop_v4(&self, on: bool) -> io::Result<()> {
        self.io.get_ref().set_multicast_loop_v4(on)
    }

    /// The `IP_MULTICAST_TTL` value.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn multicast_ttl_v4(&self) -> io::Result<u32> {
        self.io.get_ref().multicast_ttl_v4()
    }

    /// Sets `IP_MULTICAST_TTL`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_multicast_ttl_v4(&self, ttl: u32) -> io::Result<()> {
        self.io.get_ref().set_multicast_ttl_v4(ttl)
    }

    /// Whether `IPV6_MULTICAST_LOOP` is set.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn multicast_loop_v6(&self) -> io::Result<bool> {
        self.io.get_ref().multicast_loop_v6()
    }

    /// Sets `IPV6_MULTICAST_LOOP`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_multicast_loop_v6(&self, on: bool) -> io::Result<()> {
        self.io.get_ref().set_multicast_loop_v6(on)
    }

    /// The `IP_TTL` value.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn ttl(&self) -> io::Result<u32> {
        self.io.get_ref().ttl()
    }

    /// Sets `IP_TTL`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.io.get_ref().set_ttl(ttl)
    }

    /// Joins the IPv4 multicast group `multiaddr` on `interface` (`UNSPECIFIED` lets the OS
    /// choose).
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn join_multicast_v4(&self, multiaddr: Ipv4Addr, interface: Ipv4Addr) -> io::Result<()> {
        self.io.get_ref().join_multicast_v4(&multiaddr, &interface)
    }

    /// Joins the IPv6 multicast group `multiaddr` on the interface with index `interface`
    /// (`0` lets the OS choose).
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn join_multicast_v6(&self, multiaddr: &Ipv6Addr, interface: u32) -> io::Result<()> {
        self.io.get_ref().join_multicast_v6(multiaddr, interface)
    }

    /// Leaves the IPv4 multicast group `multiaddr` on `interface`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn leave_multicast_v4(&self, multiaddr: Ipv4Addr, interface: Ipv4Addr) -> io::Result<()> {
        self.io.get_ref().leave_multicast_v4(&multiaddr, &interface)
    }

    /// Leaves the IPv6 multicast group `multiaddr` on the interface with index `interface`.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn leave_multicast_v6(&self, multiaddr: &Ipv6Addr, interface: u32) -> io::Result<()> {
        self.io.get_ref().leave_multicast_v6(multiaddr, interface)
    }

    /// A pending socket error (`SO_ERROR`), if any, clearing it.
    ///
    /// # Errors
    ///
    /// * The OS error reading it
    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        self.io.get_ref().take_error()
    }
}

impl AsRawFd for UdpSocket {
    fn as_raw_fd(&self) -> RawFd {
        self.io.get_ref().as_raw_fd()
    }
}

impl AsFd for UdpSocket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.io.get_ref().as_fd()
    }
}
