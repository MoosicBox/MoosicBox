//! UDP sockets of the simulation run.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    sync::{Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker, ready},
};

use switchy_async::io::ReadBuf;
use switchy_network::{Endpoint, Error};

/// The most a datagram carries.
pub const MAX_DATAGRAM: usize = 65_507;

/// Where ports given to sockets that ask for any begin.
const EPHEMERAL_PORTS: std::ops::RangeInclusive<u64> = 49_152..=65_535;

/// The node of code that runs as none.
const NOWHERE: &str = "localhost";

/// Values that resolve to socket addresses (as `std::net::ToSocketAddrs`): a host's name is one
/// of the run's network.
pub trait ToSocketAddrs {
    /// The addresses.
    ///
    /// # Errors
    ///
    /// * If it is no address, or names no host of the run
    fn addresses(&self) -> io::Result<Vec<SocketAddr>>;
}

macro_rules! ready_addresses {
    ($($ty:ty),*) => {$(
        impl ToSocketAddrs for $ty {
            fn addresses(&self) -> io::Result<Vec<SocketAddr>> {
                Ok(vec![SocketAddr::from(*self)])
            }
        }
    )*};
}

ready_addresses!(
    SocketAddr,
    SocketAddrV4,
    SocketAddrV6,
    (IpAddr, u16),
    (Ipv4Addr, u16),
    (Ipv6Addr, u16)
);

impl ToSocketAddrs for [SocketAddr] {
    fn addresses(&self) -> io::Result<Vec<SocketAddr>> {
        Ok(self.to_vec())
    }
}

impl ToSocketAddrs for (&str, u16) {
    fn addresses(&self) -> io::Result<Vec<SocketAddr>> {
        let (host, port) = *self;
        let ip = if let Ok(ip) = host.parse() {
            ip
        } else if host == "localhost" {
            Ipv4Addr::LOCALHOST.into()
        } else {
            switchy_network::lookup(host)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, format!("no host is named {host}"))
                })?
                .into()
        };
        Ok(vec![SocketAddr::new(ip, port)])
    }
}

impl ToSocketAddrs for (String, u16) {
    fn addresses(&self) -> io::Result<Vec<SocketAddr>> {
        (self.0.as_str(), self.1).addresses()
    }
}

impl ToSocketAddrs for str {
    fn addresses(&self) -> io::Result<Vec<SocketAddr>> {
        if let Ok(address) = self.parse() {
            return Ok(vec![address]);
        }
        self.rsplit_once(':')
            .and_then(|(host, port)| Some((host, port.parse::<u16>().ok()?)))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid socket address"))?
            .addresses()
    }
}

impl ToSocketAddrs for String {
    fn addresses(&self) -> io::Result<Vec<SocketAddr>> {
        self.as_str().addresses()
    }
}

impl<T: ToSocketAddrs + ?Sized> ToSocketAddrs for &T {
    fn addresses(&self) -> io::Result<Vec<SocketAddr>> {
        (**self).addresses()
    }
}

/// The address of the node `node`, of the family `like` is of: its IPv6 one holds its IPv4 one.
#[must_use]
pub fn address_of(node: &str, like: IpAddr) -> IpAddr {
    let v4 = switchy_network::address_of(node);
    if like.is_ipv4() {
        return v4.into();
    }
    let [a, b, c, d] = v4.octets().map(u16::from);
    Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, a << 8 | b, c << 8 | d).into()
}

/// The node `ip` leads to from `here`, if any.
fn node_at(here: &str, ip: IpAddr) -> Option<String> {
    // As on Unix, sending to the unspecified address reaches this machine.
    if ip.is_loopback() || ip.is_unspecified() {
        return Some(here.to_owned());
    }
    let v4 = match ip {
        IpAddr::V4(ip) => ip,
        IpAddr::V6(ip) => {
            let [0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, a, b, c, d] = ip.octets() else {
                return None;
            };
            Ipv4Addr::new(a, b, c, d)
        }
    };
    switchy_network::host_at(v4)
}

/// The channel of the network a port is: each family has its own, and the network's first
/// channel is not a port's.
fn channel(address: SocketAddr) -> u32 {
    let family = if address.is_ipv4() { 0 } else { 1 << 16 };
    1 + family + u32::from(address.port())
}

/// A datagram with what a receiver needs of its header.
struct Packet {
    from: SocketAddr,
    /// The address it was sent to.
    to: IpAddr,
    data: Vec<u8>,
}

impl Packet {
    const HEADER: usize = 35;

    fn encode(from: SocketAddr, to: IpAddr, data: &[u8]) -> Vec<u8> {
        let wide = |ip: IpAddr| match ip {
            IpAddr::V4(ip) => ip.to_ipv6_mapped().octets(),
            IpAddr::V6(ip) => ip.octets(),
        };
        let mut packet = Vec::with_capacity(Self::HEADER + data.len());
        packet.push(u8::from(from.is_ipv6()));
        packet.extend(wide(from.ip()));
        packet.extend(from.port().to_be_bytes());
        packet.extend(wide(to));
        packet.extend(data);
        packet
    }

    fn decode(mut packet: Vec<u8>) -> Self {
        let data = packet.split_off(Self::HEADER);
        let narrow = |bytes: &[u8]| {
            let mut octets = [0; 16];
            octets.copy_from_slice(bytes);
            let ip = Ipv6Addr::from(octets);
            if packet[0] == 0 {
                ip.to_canonical()
            } else {
                ip.into()
            }
        };
        let port = u16::from_be_bytes([packet[17], packet[18]]);
        Self {
            from: SocketAddr::new(narrow(&packet[1..17]), port),
            to: narrow(&packet[19..35]),
            data,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    peer: Option<SocketAddr>,
    /// The peer answered that nobody is bound to its port.
    refused: bool,
    /// The next datagram, received to learn that there is one.
    waiting: Option<(SocketAddr, Vec<u8>)>,
}

/// A UDP socket (as `tokio::net::UdpSocket`).
#[derive(Debug)]
pub struct UdpSocket {
    endpoint: Endpoint,
    bound: SocketAddr,
    state: Mutex<State>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn broken(error: &Error) -> io::Error {
    io::Error::other(error.to_string())
}

impl UdpSocket {
    /// Binds a socket to the first address of `addr` that binds.
    ///
    /// # Errors
    ///
    /// * The last bind error, or a resolution error
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)] // Tokio's signature
    pub async fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let mut last = invalid("could not resolve to any address");
        for address in addr.addresses()? {
            match Self::bind_to(address) {
                Ok(socket) => return Ok(socket),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    fn bind_to(mut address: SocketAddr) -> io::Result<Self> {
        let node = switchy_network::current_node().unwrap_or_else(|| NOWHERE.to_owned());
        let ip = address.ip();
        // Known from now on, so that its name resolves.
        let own = address_of(&node, ip);
        if !ip.is_loopback() && !ip.is_unspecified() && ip != own {
            return Err(io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                format!("{ip} is not an address of {node}"),
            ));
        }
        let any = address.port() == 0;
        for _ in 0..1_000 {
            if any {
                let port = switchy_simulation::stream("switchy_udp")
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .range_inclusive(EPHEMERAL_PORTS);
                address.set_port(u16::try_from(port).unwrap_or(u16::MAX));
            }
            match Endpoint::bind_channel(node.clone(), channel(address)) {
                Ok(endpoint) => {
                    return Ok(Self {
                        endpoint,
                        bound: address,
                        state: Mutex::default(),
                    });
                }
                Err(Error::InUse(..)) if any => {}
                Err(Error::InUse(..)) => break,
                Err(error) => return Err(broken(&error)),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("address in use: {address}"),
        ))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The address its datagrams to `target` come from.
    fn source(&self, target: IpAddr) -> SocketAddr {
        let ip = if !self.bound.ip().is_unspecified() {
            self.bound.ip()
        } else if target.is_loopback() || target.is_unspecified() {
            match target {
                IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
                IpAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
            }
        } else {
            address_of(self.endpoint.node(), target)
        };
        SocketAddr::new(ip, self.bound.port())
    }

    /// Fails for a target the socket cannot send to at all.
    fn check_target(&self, target: SocketAddr) -> io::Result<()> {
        if target.is_ipv4() != self.bound.is_ipv4() {
            return Err(invalid("the address is of another family than the socket"));
        }
        if target.port() == 0 {
            return Err(invalid("cannot send to port 0"));
        }
        let near = target.ip().is_loopback() || target.ip().is_unspecified();
        if self.bound.ip().is_loopback() && !near {
            return Err(invalid("a loopback socket only reaches its own machine"));
        }
        Ok(())
    }

    /// The local address: once connected, the one the peer sees.
    ///
    /// # Errors
    ///
    /// * Never; kept for Tokio's signature
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        let peer = self.state().peer;
        Ok(peer.map_or(self.bound, |peer| self.source(peer.ip())))
    }

    /// The address the socket is connected to.
    ///
    /// # Errors
    ///
    /// * `NotConnected` if the socket is not connected
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.state()
            .peer
            .ok_or_else(|| io::ErrorKind::NotConnected.into())
    }

    /// Connects the socket to the first address of `addr` that accepts: [`Self::send`] then
    /// sends there and [`Self::recv`] receives only from there.
    ///
    /// # Errors
    ///
    /// * The last connection error, or a resolution error
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)] // Tokio's signature
    pub async fn connect<A: ToSocketAddrs>(&self, addr: A) -> io::Result<()> {
        let mut last = invalid("could not resolve to any address");
        for mut address in addr.addresses()? {
            match self.check_target(address) {
                Ok(()) => {
                    if address.ip().is_unspecified() {
                        address.set_ip(self.source(address.ip()).ip());
                    }
                    let mut state = self.state();
                    state.peer = Some(address);
                    state.refused = false;
                    drop(state);
                    return Ok(());
                }
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    /// The error the peer answered an earlier datagram with, once.
    fn refusal(&self) -> io::Result<()> {
        if std::mem::take(&mut self.state().refused) {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        Ok(())
    }

    fn deliver(&self, buf: &[u8], target: SocketAddr) -> io::Result<usize> {
        if buf.len() > MAX_DATAGRAM {
            return Err(invalid("the datagram is too long"));
        }
        let here = self.endpoint.node();
        let Some(node) = node_at(here, target.ip()) else {
            // Nobody has the address: it is lost on the way.
            return Ok(buf.len());
        };
        let from = self.source(target.ip());
        let to = if target.ip().is_unspecified() {
            from.ip()
        } else {
            target.ip()
        };
        let packet = Packet::encode(from, to, buf);
        self.endpoint
            .send_to(&node, channel(target), packet)
            .map_err(|error| broken(&error))?;
        if switchy_network::can_reach(here, &node)
            && switchy_network::can_reach(&node, here)
            && !switchy_network::is_bound(&node, channel(target))
        {
            let mut state = self.state();
            state.refused = state.peer.is_some();
        }
        Ok(buf.len())
    }

    /// Sends `buf` to the connected peer without waiting.
    ///
    /// # Errors
    ///
    /// * `NotConnected` if the socket is not connected, `ConnectionRefused` if the peer answered
    ///   an earlier datagram so, or if the socket's node crashed
    pub fn try_send(&self, buf: &[u8]) -> io::Result<usize> {
        self.refusal()?;
        self.deliver(buf, self.peer_addr()?)
    }

    /// Polls to send `buf` to the connected peer.
    ///
    /// # Errors
    ///
    /// * Those of [`Self::try_send`]
    pub fn poll_send(&self, _cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Poll::Ready(self.try_send(buf))
    }

    /// Sends `buf` to the connected peer, returning the bytes sent.
    ///
    /// # Errors
    ///
    /// * Those of [`Self::try_send`]
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)] // Tokio's signature
    pub async fn send(&self, buf: &[u8]) -> io::Result<usize> {
        self.try_send(buf)
    }

    /// Sends `buf` to `target` without waiting.
    ///
    /// # Errors
    ///
    /// * If the socket is connected, cannot reach `target`'s kind of address, or its node
    ///   crashed
    pub fn try_send_to(&self, buf: &[u8], target: SocketAddr) -> io::Result<usize> {
        if self.state().peer.is_some() {
            // As on some systems; others send it.
            return Err(io::Error::other("the socket is connected"));
        }
        self.check_target(target)?;
        self.deliver(buf, target)
    }

    /// Polls to send `buf` to `target`.
    ///
    /// # Errors
    ///
    /// * Those of [`Self::try_send_to`]
    pub fn poll_send_to(
        &self,
        _cx: &mut Context<'_>,
        buf: &[u8],
        target: SocketAddr,
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(self.try_send_to(buf, target))
    }

    /// Sends `buf` to the first address `target` resolves to, returning the bytes sent.
    ///
    /// # Errors
    ///
    /// * A resolution error, or those of [`Self::try_send_to`]
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)] // Tokio's signature
    pub async fn send_to<A: ToSocketAddrs>(&self, buf: &[u8], target: A) -> io::Result<usize> {
        let target = target
            .addresses()?
            .into_iter()
            .next()
            .ok_or_else(|| invalid("no addresses to send data to"))?;
        self.try_send_to(buf, target)
    }

    /// Whether a socket with this address and `peer` hears `packet`.
    fn hears(&self, packet: &Packet, peer: Option<SocketAddr>) -> bool {
        (self.bound.ip().is_unspecified() || self.bound.ip() == packet.to)
            && peer.is_none_or(|peer| peer == packet.from)
    }

    fn poll_next(&self, cx: &Context<'_>) -> Poll<io::Result<(SocketAddr, Vec<u8>)>> {
        self.refusal()?;
        let peer = {
            let mut state = self.state();
            if let Some(waiting) = state.waiting.take() {
                return Poll::Ready(Ok(waiting));
            }
            state.peer
        };
        loop {
            let datagram = ready!(self.endpoint.poll_recv(cx)).map_err(|error| broken(&error))?;
            let packet = Packet::decode(datagram.payload);
            if self.hears(&packet, peer) {
                return Poll::Ready(Ok((packet.from, packet.data)));
            }
        }
    }

    fn try_next(&self) -> io::Result<(SocketAddr, Vec<u8>)> {
        match self.poll_next(&Context::from_waker(Waker::noop())) {
            Poll::Ready(next) => next,
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }

    /// Polls until the socket may be readable.
    ///
    /// # Errors
    ///
    /// * Those of [`Self::recv_from`]
    pub fn poll_recv_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let next = ready!(self.poll_next(cx))?;
        self.state().waiting = Some(next);
        Poll::Ready(Ok(()))
    }

    /// Waits until the socket may be readable.
    ///
    /// # Errors
    ///
    /// * Those of [`Self::recv_from`]
    pub async fn readable(&self) -> io::Result<()> {
        std::future::poll_fn(|cx| self.poll_recv_ready(cx)).await
    }

    /// Polls until the socket may be writable, which it always is.
    ///
    /// # Errors
    ///
    /// * Never; kept for Tokio's signature
    pub const fn poll_send_ready(&self, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    /// Waits until the socket may be writable, which it always is.
    ///
    /// # Errors
    ///
    /// * Never; kept for Tokio's signature
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)] // Tokio's signature
    pub async fn writable(&self) -> io::Result<()> {
        Ok(())
    }

    /// Polls to receive a datagram into `buf`'s unfilled part, returning its sender.
    ///
    /// # Errors
    ///
    /// * Those of [`Self::recv_from`]
    pub fn poll_recv_from(
        &self,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<SocketAddr>> {
        let (from, data) = ready!(self.poll_next(cx))?;
        buf.put_slice(&data[..data.len().min(buf.remaining())]);
        Poll::Ready(Ok(from))
    }

    /// Receives a datagram into `buf`, returning its length and sender; one longer than `buf`
    /// is cut.
    ///
    /// # Errors
    ///
    /// * `ConnectionRefused` if the connected peer answered an earlier datagram so, or if the
    ///   socket's node crashed
    pub async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let mut buf = ReadBuf::new(buf);
        let from = std::future::poll_fn(|cx| self.poll_recv_from(cx, &mut buf)).await?;
        Ok((buf.filled().len(), from))
    }

    /// Receives a datagram without waiting.
    ///
    /// # Errors
    ///
    /// * `WouldBlock` if no datagram is waiting, or those of [`Self::recv_from`]
    pub fn try_recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let (from, data) = self.try_next()?;
        let length = data.len().min(buf.len());
        buf[..length].copy_from_slice(&data[..length]);
        Ok((length, from))
    }

    /// Polls to receive a datagram into `buf`'s unfilled part.
    ///
    /// # Errors
    ///
    /// * Those of [`Self::recv_from`]
    pub fn poll_recv(&self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.poll_recv_from(cx, buf).map_ok(|_| ())
    }

    /// Receives a datagram into `buf`, returning its length; one longer than `buf` is cut.
    ///
    /// # Errors
    ///
    /// * Those of [`Self::recv_from`]
    pub async fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        Ok(self.recv_from(buf).await?.0)
    }

    /// Receives a datagram without waiting.
    ///
    /// # Errors
    ///
    /// * Those of [`Self::try_recv_from`]
    pub fn try_recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        Ok(self.try_recv_from(buf)?.0)
    }
}
