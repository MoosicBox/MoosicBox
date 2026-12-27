//! In-memory TCP simulator for testing.
//!
//! This module provides an in-memory implementation of TCP streams and listeners that
//! simulates network behavior without actual network I/O. It includes features like:
//!
//! * In-memory connection handling
//! * DNS simulation for hostname resolution
//! * Ephemeral port management
//! * Connection queue management
//! * The faults of the run's simulated network ([`switchy_network`]): partitions, link latency
//!   and node crashes
//!
//! This is useful for deterministic testing, avoiding port conflicts, and testing
//! network code without requiring actual network access.
//!
//! # Simulated network faults
//!
//! A listener belongs to the network node it was bound by, and a connection to the nodes at
//! both ends: the [current network node](switchy_network::current_node), or else the
//! [current host](current_host). (A `simvar` simulation runs each host and client as the node
//! of its name.) Between two known nodes:
//!
//! * Connecting to a listener whose node is down, or crashed since it bound, is refused.
//! * Connecting across a partition (either direction) stalls until the partition heals, or
//!   fails with [`io::ErrorKind::TimedOut`] after the [connect timeout](set_connect_timeout).
//!   A successful connect takes a round trip of the links' latency.
//! * Data takes the link's latency to arrive (in order), and stalls while a partition blocks
//!   the link.
//! * Once the peer's node goes down (or restarts), reads and writes fail with
//!   [`io::ErrorKind::ConnectionReset`].
//!
//! A stream holds a bounded number of bytes on their way ([`set_stream_buffer`]), so a peer that
//! stops reading blocks its writer. Shutting a stream down ends what its peer reads, once the
//! data before it has arrived; the other direction goes on.
//!
//! All state belongs to the simulation run, whichever of its threads uses it.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{self},
    marker::PhantomData,
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
    str::FromStr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use scoped_tls::scoped_thread_local;
use switchy_async::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    socket::Keepalive,
    time,
};
use switchy_network::Instant;
use switchy_simulation::process::Held;

use crate::{
    Error, GenericTcpListener, GenericTcpStream, GenericTcpStreamReadHalf,
    GenericTcpStreamWriteHalf, ListenOptions,
};

/// The default size of a listener's queue of connections not yet accepted.
pub const DEFAULT_LISTENER_BACKLOG: usize = 64;

/// The default time a connect waits for a partition to heal before it times out.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The default number of bytes on their way a stream holds in each direction.
pub const DEFAULT_STREAM_BUFFER: usize = 256 * 1024;

/// The first port given to a client connection.
const EPHEMERAL_PORT_START: u16 = 40_000;

/// A bound listener.
struct ListenerEntry {
    id: u64,
    /// Connections not accepted yet, at most `backlog`.
    queue: VecDeque<(TcpStream, SocketAddr)>,
    backlog: usize,
    /// Tasks waiting to accept one.
    accepting: Vec<Waker>,
    /// The network node that bound it, and that node's incarnation then.
    node: Option<String>,
    incarnation: u64,
}

impl ListenerEntry {
    /// Whether the node that bound it is still up and has not crashed since.
    fn is_live(&self) -> bool {
        self.node.as_deref().is_none_or(|node| {
            switchy_network::is_up(node) && switchy_network::incarnation(node) == self.incarnation
        })
    }
}

/// The run's TCP: its listeners, and what new sockets get.
struct State {
    listeners: BTreeMap<SocketAddr, ListenerEntry>,
    next_listener: u64,
    next_port: u16,
    backlog: usize,
    connect_timeout: Duration,
    stream_buffer: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            listeners: BTreeMap::new(),
            next_listener: 1,
            next_port: EPHEMERAL_PORT_START,
            backlog: DEFAULT_LISTENER_BACKLOG,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            stream_buffer: DEFAULT_STREAM_BUFFER,
        }
    }
}

#[derive(Default)]
struct Shared(Mutex<State>);

/// Run `f` on the current run's TCP. What `f` takes out must be dropped after: dropping a
/// listener or stream comes back here.
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let shared = switchy_simulation::state::<Shared>();
    let mut state = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
    f(&mut state)
}

/// Returns the starting port number for ephemeral port allocation.
///
/// Ephemeral ports are automatically assigned to client connections when no specific port
/// is requested.
#[must_use]
pub const fn ephemeral_port_start() -> u16 {
    EPHEMERAL_PORT_START
}

/// Resets the ephemeral port counter to its starting value.
///
/// This is useful for test isolation to ensure deterministic port allocation.
pub fn reset_next_port() {
    with_state(|state| state.next_port = EPHEMERAL_PORT_START);
}

/// Allocates and returns the next available ephemeral port number.
///
/// Port numbers automatically wrap around to the ephemeral port start when reaching
/// the maximum port value.
#[must_use]
pub fn next_port() -> u16 {
    with_state(|state| {
        let port = state.next_port;
        if port == u16::MAX {
            state.next_port = EPHEMERAL_PORT_START;
            return EPHEMERAL_PORT_START;
        }
        state.next_port += 1;
        port
    })
}

/// Allocates and returns the next available IP address.
///
/// IP addresses are allocated sequentially starting from the configured IP start value.
/// This is useful for simulating multiple hosts in tests.
///
/// # Panics
///
/// * If ran out of 3rd octet available IPs
#[must_use]
pub fn next_ip() -> Ipv4Addr {
    switchy_network::next_address()
}

/// Returns the starting IP address for IP allocation.
///
/// This is the first IP address that will be allocated when simulating connections.
#[must_use]
pub const fn ip_start() -> Ipv4Addr {
    switchy_network::FIRST_ADDRESS
}

/// Resets the IP address counter to its starting value.
///
/// This is useful for test isolation to ensure deterministic IP allocation.
pub fn reset_next_ip() {
    switchy_network::set_next_address(ip_start());
}

/// Clears all DNS hostname-to-IP mappings.
///
/// This is useful for test isolation to ensure a clean DNS state.
pub fn reset_dns() {
    switchy_network::reset_hosts();
}

/// The size of the queue of connections not yet accepted of listeners bound from now on.
#[must_use]
pub fn listener_backlog() -> usize {
    with_state(|state| state.backlog)
}

/// Set the size (at least 1) of the queue of connections not yet accepted of listeners bound
/// from now on. Connecting to a listener whose queue is full is refused.
pub fn set_listener_backlog(backlog: usize) {
    with_state(|state| state.backlog = backlog.max(1));
}

/// How long a connect waits for a partition between its nodes to heal.
#[must_use]
pub fn connect_timeout() -> Duration {
    with_state(|state| state.connect_timeout)
}

/// Set how long a connect waits for a partition between its nodes to heal before it fails with
/// [`io::ErrorKind::TimedOut`].
pub fn set_connect_timeout(timeout: Duration) {
    with_state(|state| state.connect_timeout = timeout);
}

/// How many bytes on their way a stream connected from now on holds in each direction.
#[must_use]
pub fn stream_buffer() -> usize {
    with_state(|state| state.stream_buffer)
}

/// Set how many bytes (at least 1) on their way a stream connected from now on holds in each
/// direction: a write waits while there are as many.
pub fn set_stream_buffer(bytes: usize) {
    with_state(|state| state.stream_buffer = bytes.max(1));
}

/// Resets all simulator state.
///
/// This includes ephemeral ports, IP addresses, DNS mappings, bound listeners, the listener
/// backlog, the connect timeout and the stream buffer. Useful for ensuring a clean state between tests.
pub fn reset() {
    reset_next_ip();
    reset_dns();
    let old = with_state(std::mem::take);
    drop(old);
}

struct Host {
    addr: String,
}

scoped_thread_local! {
    static HOST: Host
}

/// Returns the current host address if one is set in the current scope.
///
/// This is used by [`with_host`] to provide scoped hostname context for connections.
#[allow(clippy::must_use_candidate)]
pub fn current_host() -> Option<String> {
    if HOST.is_set() {
        Some(HOST.with(|x| x.addr.clone()))
    } else {
        None
    }
}

/// Executes a closure with a specific host address set in the current scope.
///
/// This allows connections to localhost addresses within the closure to be resolved
/// to the specified host address instead.
///
/// # Examples
///
/// ```rust
/// use switchy_tcp::simulator::{current_host, with_host};
///
/// let expected = "test.example.com:8080".to_string();
/// with_host(expected.clone(), |host| {
///     assert_eq!(host, expected);
///     assert_eq!(current_host(), Some(expected.clone()));
/// });
///
/// assert_eq!(current_host(), None);
/// ```
pub fn with_host<T>(addr: String, f: impl FnOnce(&str) -> T) -> T {
    let host = Host { addr };
    HOST.set(&host, || f(&host.addr))
}

/// The network node the current code acts for: the current network node, or else the current
/// host.
fn local_node() -> Option<String> {
    switchy_network::current_node().or_else(current_host)
}

fn is_local_host_name(addr: &str) -> bool {
    matches!(addr, "0.0.0.0" | "127.0.0.1")
}

fn parse_addr(mut addr: String, host: bool) -> Result<(SocketAddr, Option<String>), crate::Error> {
    Ok(if let Some(index) = addr.rfind(':') {
        let port: u16 = addr.split_off(index)[1..].parse()?;
        let mut host_name = addr;

        if host {
            // Within a host, binding a local address binds the host's own name. Any other name
            // is bound as given.
            if is_local_host_name(&host_name)
                && let Some(node) = local_node()
            {
                host_name = node;
            }

            // A name keeps its address, so one host can bind several ports, and bind them again
            // after a restart.
            let ip = switchy_network::address_of(&host_name);
            log::debug!("ip={ip} for host_name={host_name}");

            return Ok((SocketAddr::new(ip.into(), port), Some(host_name)));
        }

        // Within a host, a local address is its own, as binding one was.
        let own = is_local_host_name(&host_name)
            .then(local_node)
            .flatten()
            .and_then(|node| switchy_network::lookup(&node));
        let ip = own
            .or_else(|| switchy_network::lookup(&host_name))
            .or_else(|| Ipv4Addr::from_str(&host_name).ok());
        log::debug!("ip={ip:?} from host_name={host_name}");

        let ip =
            ip.ok_or_else(|| io::Error::new(io::ErrorKind::HostUnreachable, "Host unreachable"))?;
        (SocketAddr::new(ip.into(), port), Some(host_name))
    } else {
        (SocketAddr::from_str(&addr)?, None)
    })
}

/// In-memory TCP listener for the simulator.
///
/// Listens for incoming TCP connections in the simulator without actual network I/O.
/// Dropping it frees its address and closes the connections nobody accepted.
pub struct TcpListener {
    id: u64,
    addr: SocketAddr,
    _open: Held,
}

impl TcpListener {
    /// Binds a TCP listener to the specified address in the simulator.
    ///
    /// # Errors
    ///
    /// * If the `TcpListener` fails to bind the address
    /// * If a listener is already bound to the address (by a node that has not crashed since)
    ///
    /// # Examples
    ///
    /// ```rust
    /// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
    /// use switchy_tcp::simulator::TcpListener;
    ///
    /// let listener = TcpListener::bind("127.0.0.1:21000").await?;
    /// listener.shutdown();
    /// # Ok(())
    /// # }
    /// ```
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)] // Tokio's signature
    pub async fn bind(addr: impl Into<String>) -> Result<Self, crate::Error> {
        Self::listen(addr.into(), listener_backlog())
    }

    /// Binds a TCP listener to `addr` in the simulator as `options` say.
    ///
    /// # Errors
    ///
    /// * As [`TcpListener::bind`]
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)] // Tokio's signature
    pub async fn bind_with(addr: SocketAddr, options: ListenOptions) -> Result<Self, crate::Error> {
        let backlog = usize::try_from(options.backlog).unwrap_or(usize::MAX);
        Self::listen(addr.to_string(), backlog)
    }

    fn listen(addr: String, backlog: usize) -> Result<Self, crate::Error> {
        log::debug!("Binding TCP listener to addr={addr}");

        let (mut addr, _host_name) = parse_addr(addr, true)?;
        // Port 0 asks for any free port, as with a real socket.
        if addr.port() == 0 {
            addr.set_port(next_port());
        }

        let node = local_node();
        let incarnation = node.as_deref().map_or(0, switchy_network::incarnation);
        let (id, dead) = with_state(|state| {
            // A listener of a crashed node no longer holds its address.
            if state
                .listeners
                .get(&addr)
                .is_some_and(ListenerEntry::is_live)
            {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("Address in use: {addr}"),
                ));
            }
            let id = state.next_listener;
            state.next_listener += 1;
            let entry = ListenerEntry {
                id,
                queue: VecDeque::new(),
                backlog,
                accepting: vec![],
                node,
                incarnation,
            };
            Ok((id, state.listeners.insert(addr, entry)))
        })?;
        drop(dead);

        let open = Held::new(move || {
            log::debug!("Shutting down TCP listener at addr={addr}");

            // The address may have been bound again since (after this listener's node crashed).
            let entry = with_state(|state| {
                let bound = state.listeners.get(&addr)?.id == id;
                bound.then(|| state.listeners.remove(&addr)).flatten()
            });
            drop(entry);
        });
        Ok(Self {
            id,
            addr,
            _open: open,
        })
    }

    /// The address the listener is bound to (with the port chosen when port 0 was asked for).
    ///
    /// # Errors
    ///
    /// * Never: the simulator's listener knows its address (the `Result` matches the tokio
    ///   listener's)
    pub const fn local_addr(&self) -> std::io::Result<SocketAddr> {
        Ok(self.addr)
    }

    /// Shuts down the TCP listener and frees its address, as dropping it does.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
    /// use switchy_tcp::simulator::TcpListener;
    ///
    /// let listener = TcpListener::bind("127.0.0.1:22000").await?;
    /// listener.shutdown();
    /// # Ok(())
    /// # }
    /// ```
    pub fn shutdown(self) {
        drop(self);
    }

    /// Polls for the next connection.
    ///
    /// # Errors
    ///
    /// * If the listener's node crashed since it was bound
    pub fn poll_accept(&self, cx: &Context<'_>) -> Poll<io::Result<(TcpStream, SocketAddr)>> {
        let polled = with_state(|state| {
            let entry = state
                .listeners
                .get_mut(&self.addr)
                .filter(|entry| entry.id == self.id && entry.is_live());
            let Some(entry) = entry else {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    format!("Connection refused: {} is no longer bound", self.addr),
                )));
            };
            if let Some(connection) = entry.queue.pop_front() {
                return Poll::Ready(Ok(connection));
            }
            if !entry.accepting.iter().any(|x| x.will_wake(cx.waker())) {
                entry.accepting.push(cx.waker().clone());
            }
            Poll::Pending
        });
        match polled {
            Poll::Ready(Ok((mut stream, address))) => {
                stream.pass_to_current();
                Poll::Ready(Ok((stream, address)))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => {
                // Its node may crash.
                switchy_network::wake_on_change(cx.waker());
                Poll::Pending
            }
        }
    }
}

impl crate::SimulatorTcpListener {
    /// Binds a wrapped TCP listener to the specified address in the simulator.
    ///
    /// # Errors
    ///
    /// * If the `TcpListener` fails to bind the address
    ///
    /// # Examples
    ///
    /// ```rust
    /// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
    /// use switchy_tcp::SimulatorTcpListener;
    ///
    /// let listener = SimulatorTcpListener::bind("127.0.0.1:24000").await?;
    /// drop(listener);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn bind(addr: impl Into<String>) -> Result<Self, Error> {
        Ok(Self(
            TcpListener::bind(addr).await?,
            PhantomData,
            PhantomData,
            PhantomData,
        ))
    }
}

#[async_trait]
impl GenericTcpListener<crate::SimulatorTcpStream> for TcpListener {
    async fn accept(&self) -> Result<(crate::SimulatorTcpStream, SocketAddr), crate::Error> {
        log::debug!("Accepting connection on TCP listener at addr={}", self.addr);
        let (stream, addr) = std::future::poll_fn(|cx| self.poll_accept(cx)).await?;
        log::debug!(
            "Accepted connection from addr={addr} on TCP listener at addr={}",
            self.addr
        );
        Ok((
            crate::TcpStreamWrapper(stream, PhantomData, PhantomData),
            addr,
        ))
    }
}

/// The network nodes at the two ends of one side of a connection.
#[derive(Debug, Clone, Default)]
struct Link {
    local: Option<String>,
    peer: Option<String>,
    /// The peer's incarnation when the connection was made.
    peer_incarnation: u64,
}

impl Link {
    fn new(local: Option<String>, peer: Option<String>) -> Self {
        let peer_incarnation = peer.as_deref().map_or(0, switchy_network::incarnation);
        Self {
            local,
            peer,
            peer_incarnation,
        }
    }

    /// Both ends, when both are known and distinct (a connection within a node has no link).
    fn nodes(&self) -> Option<(&str, &str)> {
        match (self.local.as_deref(), self.peer.as_deref()) {
            (Some(local), Some(peer)) if local != peer => Some((local, peer)),
            _ => None,
        }
    }

    /// Fail once the peer's node has gone down or restarted since the connection was made.
    fn check(&self) -> io::Result<()> {
        if let Some(peer) = self.peer.as_deref()
            && (!switchy_network::is_up(peer)
                || switchy_network::incarnation(peer) != self.peer_incarnation)
        {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                format!("Connection reset: {peer} went down"),
            ));
        }
        Ok(())
    }

    /// Whether a partition blocks data from the peer to us.
    fn inbound_blocked(&self) -> bool {
        self.nodes()
            .is_some_and(|(local, peer)| switchy_network::is_blocked(peer, local))
    }

    /// When data sent to the peer now arrives, if the link has a latency.
    fn arrival(&self) -> Option<Instant> {
        let (local, peer) = self.nodes()?;
        let now = Instant::now();
        now.checked_add(switchy_network::sample_latency(local, peer))
    }

    /// Wake `cx` when the network's faults change, so a stall or a peer's crash is noticed.
    fn watch(&self, cx: &Context<'_>) {
        if self.peer.is_some() {
            switchy_network::wake_on_change(cx.waker());
        }
    }
}

/// Bytes on their way to the reader, arriving at `at` (immediately without).
struct Segment {
    at: Option<Instant>,
    bytes: Bytes,
}

/// Whether the writer of a [`Direction`] writes any more.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Open,
    /// It does not, which the reader learns at the instant (at once without).
    Ended(Option<Instant>),
    /// It reset the connection, and what was on its way is lost.
    Reset,
}

/// One direction of a connection.
struct Direction {
    segments: VecDeque<Segment>,
    /// The bytes in `segments`, at most `capacity`.
    held: usize,
    capacity: usize,
    end: End,
    /// Closing the writer's end resets the connection.
    resets: bool,
    /// When the last segment sent arrives: later ones never overtake it.
    last_arrival: Option<Instant>,
    /// Nobody reads any more.
    abandoned: bool,
    reader: Option<Waker>,
    writer: Option<Waker>,
}

#[derive(Clone)]
struct Pipe(Arc<Mutex<Direction>>);

impl Pipe {
    fn new(capacity: usize) -> Self {
        Self(Arc::new(Mutex::new(Direction {
            segments: VecDeque::new(),
            held: 0,
            capacity,
            end: End::Open,
            resets: false,
            last_arrival: None,
            abandoned: false,
            reader: None,
            writer: None,
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Direction> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// When what its writer sends over `link` now arrives.
    fn arrival(&self, link: &Link) -> Option<Instant> {
        let at = link.arrival()?;
        let mut direction = self.lock();
        let at = direction.last_arrival.map_or(at, |last| at.max(last));
        direction.last_arrival = Some(at);
        drop(direction);
        Some(at)
    }

    /// Its writer writes no more over `link`.
    fn end(&self, link: &Link) {
        if self.lock().end != End::Open {
            return;
        }
        let at = self.arrival(link);
        let mut direction = self.lock();
        direction.end = End::Ended(at);
        let reader = direction.reader.take();
        drop(direction);
        wake(reader);
    }
}

/// Wake a waker taken from a [`Pipe`], which is unlocked again by now.
fn wake(waker: Option<Waker>) {
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// Resolves once the network's faults change or `deadline` passes.
struct Change {
    version: u64,
    deadline: Instant,
}

impl Future for Change {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if switchy_network::version() != self.version || Instant::now() >= self.deadline {
            return Poll::Ready(());
        }
        // Like the simulator's sleep: poll again as the clock moves.
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// The live listener at `address`: its identifier and node.
fn find_listener(address: SocketAddr) -> io::Result<(u64, Option<String>)> {
    with_state(|state| {
        state
            .listeners
            .get(&address)
            .filter(|entry| entry.is_live())
            .map(|entry| (entry.id, entry.node.clone()))
    })
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("Failed to connect to {address}"),
        )
    })
}

/// Reach the listener at `peer_addr` from the node `client` over the run's network, waiting out
/// partitions up to the connect timeout and taking a round trip. Returns the listener's
/// identifier and node.
async fn handshake(
    client: Option<&str>,
    peer_addr: SocketAddr,
) -> io::Result<(u64, Option<String>)> {
    let (mut listener, server) = find_listener(peer_addr)?;
    if let (Some(client), Some(server)) = (client, server.as_deref())
        && client != server
    {
        let deadline = Instant::now()
            .checked_add(connect_timeout())
            .unwrap_or_else(Instant::now);
        loop {
            // The handshake needs both directions.
            if switchy_network::is_blocked(client, server)
                || switchy_network::is_blocked(server, client)
            {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "Connecting to {peer_addr} timed out: {client} and {server} are partitioned"
                        ),
                    ));
                }
                Change {
                    version: switchy_network::version(),
                    deadline,
                }
                .await;
                // The listener's node may crash meanwhile.
                find_listener(peer_addr)?;
                continue;
            }
            let round_trip = switchy_network::sample_latency(client, server)
                + switchy_network::sample_latency(server, client);
            if round_trip > Duration::ZERO {
                time::sleep(round_trip).await;
            }
            listener = find_listener(peer_addr)?.0;
            if !switchy_network::is_blocked(client, server)
                && !switchy_network::is_blocked(server, client)
            {
                break;
            }
        }
    }
    Ok((listener, server))
}

/// In-memory TCP stream for the simulator.
///
/// Represents a bidirectional TCP connection in the simulator. Data is transferred
/// through in-memory channels rather than actual network sockets.
pub struct TcpStream {
    local_addr: SocketAddr,
    peer_addr: SocketAddr,
    read_half: TcpStreamReadHalf,
    write_half: TcpStreamWriteHalf,
}

impl TcpStream {
    /// The current process holds it from now on.
    fn pass_to_current(&mut self) {
        self.read_half.open.pass_to_current();
        self.write_half.open.pass_to_current();
    }

    /// Sets `TCP_NODELAY` (a no-op in the simulator, which never delays writes).
    ///
    /// # Errors
    ///
    /// * Never (the `Result` matches the tokio stream's)
    pub const fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        let _ = nodelay;
        Ok(())
    }

    /// Has the peer asked whether it is still there (a no-op in the simulator, where a stream
    /// hears at once that its peer's node went down).
    ///
    /// # Errors
    ///
    /// * Never (the `Result` matches the tokio stream's)
    pub const fn set_keepalive(&self, keepalive: Option<Keepalive>) -> io::Result<()> {
        let _ = keepalive;
        Ok(())
    }

    /// From now on, closing the stream resets the connection.
    ///
    /// # Errors
    ///
    /// * Never (the `Result` matches the tokio stream's)
    pub fn reset_on_close(&mut self) -> io::Result<()> {
        self.write_half.pipe.lock().resets = true;
        Ok(())
    }

    /// Connects to a remote TCP server at the specified address in the simulator.
    ///
    /// # Errors
    ///
    /// * If the underlying `TcpStream` fails to connect
    /// * If the listener's node is down or crashed since it bound ([`io::ErrorKind::ConnectionRefused`])
    /// * If a partition between the nodes does not heal within the
    ///   [connect timeout](set_connect_timeout) ([`io::ErrorKind::TimedOut`])
    ///
    /// # Examples
    ///
    /// ```rust
    /// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
    /// use switchy_tcp::simulator::{TcpListener, TcpStream};
    ///
    /// let _listener = TcpListener::bind("127.0.0.1:23000").await?;
    /// let _stream = TcpStream::connect("127.0.0.1:23000").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect(server_addr: impl Into<String>) -> io::Result<Self> {
        let server_addr = server_addr.into();
        log::debug!("Connecting to server at server_addr={server_addr}");

        let client_port = next_port();
        let (peer_addr, _host_name) = parse_addr(server_addr, false).map_err(|e| match e {
            Error::IO(e) => e,
            Error::AddrParse(..) | Error::ParseInt(..) | Error::Send => io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Failed to connect: {e:?}"),
            ),
        })?;

        let client_node = local_node();
        let (listener, server_node) = handshake(client_node.as_deref(), peer_addr).await?;

        // The address the server sees: this host's own, except from itself.
        let client_ip = client_node
            .as_deref()
            .filter(|_| client_node != server_node)
            .map_or(Ipv4Addr::LOCALHOST, switchy_network::address_of);
        let client_addr = SocketAddr::new(client_ip.into(), client_port);

        let capacity = stream_buffer();
        let (to_server, to_client) = (Pipe::new(capacity), Pipe::new(capacity));
        let client_link = Link::new(client_node.clone(), server_node.clone());
        let server_link = Link::new(server_node, client_node);

        let mut stream_for_client = Self {
            local_addr: client_addr,
            peer_addr,
            read_half: TcpStreamReadHalf::new(to_client.clone(), client_link.clone()),
            write_half: TcpStreamWriteHalf::new(to_server.clone(), client_link),
        };

        stream_for_client.pass_to_current();

        let stream_for_server = Self {
            local_addr: peer_addr,
            peer_addr: client_addr,
            read_half: TcpStreamReadHalf::new(to_server, server_link.clone()),
            write_half: TcpStreamWriteHalf::new(to_client, server_link),
        };

        // Allow the async runtime to switch to a different Task before sending the connection
        time::sleep(Duration::from_nanos(0)).await;

        // What the queue does not take is dropped after the state is unlocked.
        let mut offered = Some((stream_for_server, client_addr));
        let accepting = with_state(|state| {
            let entry = state
                .listeners
                .get_mut(&peer_addr)
                .filter(|entry| entry.id == listener && entry.is_live())
                .ok_or("The listener is gone")?;
            if entry.queue.len() >= entry.backlog {
                return Err("Connection queue is full");
            }
            entry.queue.extend(offered.take());
            Ok(std::mem::take(&mut entry.accepting))
        })
        .map_err(|why| io::Error::new(io::ErrorKind::ConnectionRefused, why))?;
        accepting.into_iter().for_each(Waker::wake);

        Ok(stream_for_client)
    }
}

impl GenericTcpStream<TcpStreamReadHalf, TcpStreamWriteHalf> for TcpStream {
    fn into_split(self) -> (TcpStreamReadHalf, TcpStreamWriteHalf) {
        (self.read_half, self.write_half)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local_addr)
    }

    fn peer_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.peer_addr)
    }
}

/// Read half of an in-memory TCP stream.
///
/// Dropping it makes the peer's writes fail.
pub struct TcpStreamReadHalf {
    pipe: Pipe,
    /// What is left of a segment a read took part of.
    rest: Bytes,
    link: Link,
    open: Held,
}
impl GenericTcpStreamReadHalf for TcpStreamReadHalf {}

impl TcpStreamReadHalf {
    fn new(pipe: Pipe, link: Link) -> Self {
        let open = {
            let pipe = pipe.clone();
            Held::by_nobody(move || {
                let mut direction = pipe.lock();
                direction.abandoned = true;
                direction.segments.clear();
                direction.held = 0;
                let writer = direction.writer.take();
                drop(direction);
                wake(writer);
            })
        };
        Self {
            pipe,
            rest: Bytes::new(),
            link,
            open,
        }
    }
}

/// Write half of an in-memory TCP stream.
///
/// Shutting it down, or dropping it, ends what the peer reads.
pub struct TcpStreamWriteHalf {
    pipe: Pipe,
    link: Link,
    open: Held,
}
impl GenericTcpStreamWriteHalf for TcpStreamWriteHalf {}

impl TcpStreamWriteHalf {
    fn new(pipe: Pipe, link: Link) -> Self {
        let open = {
            let (pipe, link) = (pipe.clone(), link.clone());
            Held::by_nobody(move || {
                let mut direction = pipe.lock();
                if !direction.resets {
                    drop(direction);
                    pipe.end(&link);
                    return;
                }
                direction.segments.clear();
                direction.held = 0;
                direction.end = End::Reset;
                let reader = direction.reader.take();
                drop(direction);
                wake(reader);
            })
        };
        Self { pipe, link, open }
    }
}

impl AsyncRead for TcpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        AsyncRead::poll_read(Pin::new(&mut self.get_mut().read_half), cx, buf)
    }
}

impl AsyncWrite for TcpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        AsyncWrite::poll_write(Pin::new(&mut self.get_mut().write_half), cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        AsyncWrite::poll_flush(Pin::new(&mut self.get_mut().write_half), cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        AsyncWrite::poll_shutdown(Pin::new(&mut self.get_mut().write_half), cx)
    }
}

impl AsyncRead for TcpStreamReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if this.rest.is_empty() {
            this.link.check()?;
            // Data and the end alike stall while a partition blocks them.
            let blocked = this.link.inbound_blocked();
            let mut direction = this.pipe.lock();
            let next = match (direction.segments.front(), direction.end) {
                (_, End::Reset) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::ConnectionReset,
                        "Connection reset by the peer",
                    )));
                }
                (Some(segment), _) => Some(segment.at),
                (None, End::Ended(at)) => Some(at),
                (None, End::Open) => None,
            };
            let Some(at) = next.filter(|_| !blocked) else {
                direction.reader = Some(cx.waker().clone());
                drop(direction);
                this.link.watch(cx);
                return Poll::Pending;
            };
            if at.is_some_and(|at| Instant::now() < at) {
                drop(direction);
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            let Some(segment) = direction.segments.pop_front() else {
                log::trace!("Read the end of the stream");
                return Poll::Ready(Ok(()));
            };
            direction.held -= segment.bytes.len();
            let writer = direction.writer.take();
            drop(direction);
            wake(writer);
            log::trace!("Received {} bytes", segment.bytes.len());
            this.rest = segment.bytes;
        }
        let count = buf.remaining().min(this.rest.len());
        buf.put_slice(&this.rest.split_to(count));
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for TcpStreamWriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        let this = self.get_mut();
        this.link.check()?;
        let room = {
            let mut direction = this.pipe.lock();
            if direction.abandoned || direction.end != End::Open {
                let why = if direction.abandoned {
                    "receiver dropped"
                } else {
                    "the stream was shut down"
                };
                return Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, why)));
            }
            let room = direction.capacity - direction.held;
            if room == 0 {
                direction.writer = Some(cx.waker().clone());
            }
            room
        };
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if room == 0 {
            this.link.watch(cx);
            return Poll::Pending;
        }

        let bytes = Bytes::copy_from_slice(&data[..data.len().min(room)]);
        let count = bytes.len();
        let at = this.pipe.arrival(&this.link);
        let mut direction = this.pipe.lock();
        direction.held += count;
        direction.segments.push_back(Segment { at, bytes });
        let reader = direction.reader.take();
        drop(direction);
        wake(reader);
        log::trace!("Sent {count} bytes");
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        self.pipe.end(&self.link);
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod test {
    use std::{net::Ipv4Addr, sync::LazyLock};

    use pretty_assertions::{assert_eq, assert_ne};
    use serial_test::serial;
    use switchy_async::io::{AsyncReadExt, AsyncWriteExt};
    use switchy_async::{runtime, task, util::CancellationToken};

    use super::*;

    fn is_listening(addr: SocketAddr) -> bool {
        with_state(|state| state.listeners.contains_key(&addr))
    }

    #[switchy_async::test]
    #[test_log::test]
    #[serial]
    async fn tcp_listener_can_bind() {
        let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);

        let listener = TcpListener::bind(addr.to_string()).await;
        assert!(
            listener.is_ok(),
            "Failed to bind TcpListener: {:?}",
            listener.err()
        );
    }

    #[switchy_async::test]
    #[test_log::test]
    #[serial]
    async fn tcp_listener_after_bind_exists_in_tcp_listener() {
        let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);

        let _listener = TcpListener::bind(addr.to_string()).await.unwrap();
        assert!(is_listening(addr));
    }

    #[switchy_async::test]
    #[test_log::test]
    #[serial]
    async fn tcp_listener_addr_matches_bind_addr() {
        let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);

        let listener = TcpListener::bind(addr.to_string()).await.unwrap();
        assert_eq!(listener.addr, addr, "TcpListener address mismatch");
    }

    #[switchy_async::test]
    #[test_log::test]
    #[serial]
    async fn tcp_listener_rx_is_empty_initially() {
        let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);

        let listener = TcpListener::bind(addr.to_string()).await.unwrap();
        assert!(
            with_state(|state| state.listeners[&listener.addr].queue.is_empty()),
            "TcpListener receiver should be empty initially"
        );
    }

    #[switchy_async::test]
    #[test_log::test]
    #[serial]
    async fn tcp_listener_shutdown_removes_from_tcp_listeners() {
        let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);

        let listener = TcpListener::bind(addr.to_string()).await.unwrap();
        listener.shutdown();
        assert!(!is_listening(addr));
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_can_send_message_to_server() {
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
            let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

            task::spawn(async move {
                let (mut stream, addr) = listener.accept().await.unwrap();

                assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);

                let mut buf = vec![];

                let count = stream.read_to_end(&mut buf).await.unwrap();
                assert_eq!(count, 3);

                let bytes = &buf[0..count];
                log::debug!("Received bytes={bytes:?}");
                let value = String::from_utf8(bytes.to_vec()).unwrap();
                assert_eq!(value, "hey");
            });

            let mut connection = TcpStream::connect(server_addr.to_string()).await.unwrap();

            connection.write_all(b"hey").await.unwrap();
        });

        log::debug!("Finished block_on. waiting for Runtime to finish");
        runtime.wait().unwrap();
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_can_send_two_messages_to_server() {
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
            let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

            task::spawn(async move {
                let (mut stream, addr) = listener.accept().await.unwrap();

                assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);

                let mut buf = vec![];

                let count = stream.read_to_end(&mut buf).await.unwrap();
                assert_eq!(count, 6);

                let bytes = &buf[0..3];
                log::debug!("Received bytes={bytes:?}");
                let value = String::from_utf8(bytes.to_vec()).unwrap();
                assert_eq!(value, "hey");

                let bytes = &buf[3..count];
                log::debug!("Received bytes={bytes:?}");
                let value = String::from_utf8(bytes.to_vec()).unwrap();
                assert_eq!(value, "sup");
            });

            let mut connection = TcpStream::connect(server_addr.to_string()).await.unwrap();

            connection.write_all(b"hey").await.unwrap();
            connection.write_all(b"sup").await.unwrap();
        });

        log::debug!("Finished block_on. waiting for Runtime to finish");
        runtime.wait().unwrap();
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_can_handle_multiple_stream_connections() {
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
            let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

            task::spawn(async move {
                let (mut stream, addr) = listener.accept().await.unwrap();

                assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);

                let mut buf = vec![];

                let count = stream.read_to_end(&mut buf).await.unwrap();
                assert_eq!(count, 6);

                let bytes = &buf[0..3];
                log::debug!("Received bytes={bytes:?}");
                let value = String::from_utf8(bytes.to_vec()).unwrap();
                assert_eq!(value, "hey");

                let bytes = &buf[3..count];
                log::debug!("Received bytes={bytes:?}");
                let value = String::from_utf8(bytes.to_vec()).unwrap();
                assert_eq!(value, "sup");

                // Second connection
                let (mut stream, addr) = listener.accept().await.unwrap();

                assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);

                let mut buf = vec![];

                let count = stream.read_to_end(&mut buf).await.unwrap();
                assert_eq!(count, 8);

                let bytes = &buf[0..4];
                log::debug!("Received bytes={bytes:?}");
                let value = String::from_utf8(bytes.to_vec()).unwrap();
                assert_eq!(value, "hey2");

                let bytes = &buf[4..count];
                log::debug!("Received bytes={bytes:?}");
                let value = String::from_utf8(bytes.to_vec()).unwrap();
                assert_eq!(value, "sup2");
            });

            let mut c1 = TcpStream::connect(server_addr.to_string()).await.unwrap();
            assert_eq!(c1.peer_addr, server_addr);

            c1.write_all(b"hey").await.unwrap();
            c1.write_all(b"sup").await.unwrap();

            let mut c2 = TcpStream::connect(server_addr.to_string()).await.unwrap();
            assert_eq!(c2.peer_addr, server_addr);
            assert_ne!(c2.local_addr, c1.local_addr);

            c2.write_all(b"hey2").await.unwrap();
            c2.write_all(b"sup2").await.unwrap();
        });

        log::debug!("Finished block_on. waiting for Runtime to finish");
        runtime.wait().unwrap();
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_should_recycle_ephemeral_ports() {
        {
            static TOKEN: LazyLock<CancellationToken> = LazyLock::new(CancellationToken::new);

            let runtime = runtime::Runtime::new();

            runtime.block_on(async move {
                let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
                let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

                task::spawn(TOKEN.run_until_cancelled(async move {
                    while let Ok((_, addr)) = listener.accept().await {
                        log::debug!("client connected at addr={addr}");
                    }
                }));

                task::spawn(async move {
                    for i in 0..=(u32::from(u16::MAX) + 1) {
                        log::debug!("client {i} connecting");
                        TcpStream::connect(server_addr.to_string()).await.unwrap();
                    }

                    TOKEN.cancel();
                });
            });

            log::debug!("Finished block_on. waiting for Runtime to finish");
            runtime.wait().unwrap();
        }
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_should_error_if_connection_queue_is_full() {
        {
            static TOKEN: LazyLock<CancellationToken> = LazyLock::new(CancellationToken::new);

            let runtime = runtime::Runtime::new();

            runtime.block_on(async move {
                let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
                let _listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

                #[allow(clippy::collection_is_never_read)]
                let mut connections = vec![];

                for i in 0..64 {
                    log::debug!("client {i} connecting");
                    connections.push(TcpStream::connect(server_addr.to_string()).await.unwrap());
                }

                assert_eq!(
                    TcpStream::connect(server_addr.to_string())
                        .await
                        .map_err(|e| e.kind())
                        .err(),
                    Some(io::ErrorKind::ConnectionRefused)
                );

                TOKEN.cancel();
            });

            log::debug!("Finished block_on. waiting for Runtime to finish");
            runtime.wait().unwrap();
        }
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_connect_fails_for_nonexistent_hostname() {
        reset_dns();
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            // Try to connect to a hostname that doesn't exist in DNS
            let result = TcpStream::connect("nonexistent.server:9999".to_string()).await;
            assert!(result.is_err());
            if let Err(err) = result {
                assert_eq!(err.kind(), io::ErrorKind::HostUnreachable);
            }
        });

        log::debug!("Finished block_on. waiting for Runtime to finish");
        runtime.wait().unwrap();
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_connect_fails_for_nonexistent_listener_on_registered_host() {
        reset_dns();
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            // Register a hostname but don't create a listener
            let _result = parse_addr("registered.host:8080".to_string(), true).unwrap();

            // Try to connect to a different port on the registered host
            let result = TcpStream::connect("registered.host:9999".to_string()).await;
            assert!(result.is_err());
            if let Err(err) = result {
                assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
            }
        });

        log::debug!("Finished block_on. waiting for Runtime to finish");
        runtime.wait().unwrap();
    }

    #[switchy_async::test]
    #[test_log::test]
    #[serial]
    async fn tcp_stream_into_split_returns_read_write_halves() {
        let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
        let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

        task::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (_read, _write) = stream.into_split();
            // Successfully split the stream
        });

        let stream = TcpStream::connect(server_addr.to_string()).await.unwrap();
        let (_read_half, _write_half) = stream.into_split();
        // Verify we can split into read and write halves
    }

    #[switchy_async::test]
    #[test_log::test]
    #[serial]
    async fn tcp_stream_local_addr_returns_correct_address() {
        let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
        let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

        task::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            assert_eq!(stream.local_addr().unwrap(), server_addr);
        });

        let stream = TcpStream::connect(server_addr.to_string()).await.unwrap();
        let local_addr = stream.local_addr().unwrap();
        assert_eq!(local_addr.ip(), Ipv4Addr::LOCALHOST);
        assert!(local_addr.port() >= ephemeral_port_start());
    }

    #[switchy_async::test]
    #[test_log::test]
    #[serial]
    async fn tcp_stream_peer_addr_returns_correct_address() {
        let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
        let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

        task::spawn(async move {
            let (stream, client_addr) = listener.accept().await.unwrap();
            assert_eq!(stream.peer_addr().unwrap(), client_addr);
        });

        let stream = TcpStream::connect(server_addr.to_string()).await.unwrap();
        assert_eq!(stream.peer_addr().unwrap(), server_addr);
    }

    #[test_log::test]
    #[serial]
    fn reset_next_port_resets_to_ephemeral_start() {
        // Allocate some ports
        let _p1 = next_port();
        let _p2 = next_port();
        let p3 = next_port();

        // Reset
        reset_next_port();

        // Next port should be back at the start
        let p4 = next_port();
        assert_eq!(p4, ephemeral_port_start());
        assert_ne!(p3, p4);
    }

    #[test_log::test]
    #[serial]
    fn next_ip_increments_correctly() {
        reset_next_ip();
        let start = ip_start();
        let first = next_ip();
        assert_eq!(first, start);

        let second = next_ip();
        assert_ne!(second, first);

        let expected_second = Ipv4Addr::new(
            start.octets()[0],
            start.octets()[1],
            start.octets()[2],
            start.octets()[3] + 1,
        );
        assert_eq!(second, expected_second);
    }

    #[test_log::test]
    #[serial]
    fn next_ip_wraps_fourth_octet_to_third() {
        reset_next_ip();

        // Manually set IP to near overflow of 4th octet
        switchy_network::set_next_address(Ipv4Addr::new(192, 168, 1, 255));

        let current = next_ip();
        assert_eq!(current, Ipv4Addr::new(192, 168, 1, 255));

        let next = next_ip();
        assert_eq!(next, Ipv4Addr::new(192, 168, 2, 1));
    }

    #[test_log::test]
    #[serial]
    fn reset_next_ip_returns_to_start() {
        reset_next_ip();
        let start = ip_start();

        let _ip1 = next_ip();
        let _ip2 = next_ip();

        reset_next_ip();
        let ip3 = next_ip();
        assert_eq!(ip3, start);
    }

    #[test_log::test]
    #[serial]
    fn reset_dns_clears_all_entries() {
        reset_dns();

        // Add some DNS entries by binding
        for name in ["test1.local", "test2.local"] {
            let ip = switchy_network::address_of(name);
            assert_eq!(switchy_network::lookup(name), Some(ip));
        }

        reset_dns();

        for name in ["test1.local", "test2.local"] {
            assert_eq!(switchy_network::lookup(name), None);
        }
    }

    #[test_log::test]
    #[serial]
    fn reset_clears_all_simulator_state() {
        // Set up some state
        let _p1 = next_port();
        let _p2 = next_port();
        let _ip1 = next_ip();
        let _named = switchy_network::address_of("test.local");

        // Reset everything
        reset();

        // Verify state is reset
        let port = next_port();
        assert_eq!(port, ephemeral_port_start());

        let ip = next_ip();
        assert_eq!(ip, ip_start());

        assert_eq!(switchy_network::lookup("test.local"), None);
    }

    #[test_log::test]
    fn current_host_returns_none_when_not_set() {
        assert_eq!(current_host(), None);
    }

    #[test_log::test]
    fn with_host_sets_host_in_scope() {
        let test_addr = "test.example.com:8080".to_string();
        with_host(test_addr.clone(), |addr| {
            assert_eq!(addr, test_addr);
            assert_eq!(current_host(), Some(test_addr.clone()));
        });

        // Host should be unset outside the scope
        assert_eq!(current_host(), None);
    }

    #[test_log::test]
    #[serial]
    fn parse_addr_with_hostname_creates_dns_entry() {
        reset_dns();

        let result = parse_addr("myhost:8080".to_string(), true);
        assert!(result.is_ok());

        let (sock_addr, host_name) = result.unwrap();
        assert_eq!(sock_addr.port(), 8080);
        assert_eq!(host_name, Some("myhost".to_string()));

        // Verify DNS entry was created
        assert!(switchy_network::lookup("myhost").is_some());
    }

    #[test_log::test]
    #[serial]
    fn parse_addr_reuses_the_address_of_a_bound_hostname() {
        reset_dns();

        // A host can bind several ports (and bind them again after a restart).
        let (first, _) = parse_addr("duplicate.host:8080".to_string(), true).unwrap();
        let (second, _) = parse_addr("duplicate.host:9090".to_string(), true).unwrap();
        assert_eq!(first.ip(), second.ip());
        assert_eq!(second.port(), 9090);
    }

    #[switchy_async::test]
    #[test_log::test]
    #[serial]
    async fn binding_an_address_in_use_fails() {
        reset();
        let _listener = TcpListener::bind("in.use:8080").await.unwrap();
        let Err(Error::IO(e)) = TcpListener::bind("in.use:8080").await else {
            panic!("binding twice succeeded");
        };
        assert_eq!(e.kind(), io::ErrorKind::AddrInUse);
        let _other_port = TcpListener::bind("in.use:8081").await.unwrap();
    }

    #[test_log::test]
    #[serial]
    fn parse_addr_resolves_existing_hostname_for_client() {
        reset_dns();

        // First register the hostname
        let _result = parse_addr("resolved.host:8080".to_string(), true).unwrap();

        let registered_ip = switchy_network::lookup("resolved.host").unwrap();

        // Now parse as client (host=false) and verify it resolves to same IP
        let result = parse_addr("resolved.host:9090".to_string(), false);
        assert!(result.is_ok());

        let (sock_addr, _) = result.unwrap();
        assert_eq!(sock_addr.ip(), registered_ip);
        assert_eq!(sock_addr.port(), 9090);
    }

    #[test_log::test]
    #[serial]
    fn parse_addr_fails_for_unresolved_hostname() {
        reset_dns();

        // Try to connect to a hostname that doesn't exist in DNS
        let result = parse_addr("nonexistent.host:8080".to_string(), false);
        assert!(result.is_err());

        let err = result.unwrap_err();
        match err {
            Error::IO(io_err) => {
                assert_eq!(io_err.kind(), io::ErrorKind::HostUnreachable);
            }
            _ => panic!("Expected IO error with HostUnreachable"),
        }
    }

    #[test_log::test]
    #[serial]
    fn parse_addr_with_localhost_uses_host_scope() {
        reset_dns();

        let scoped_addr = "scoped.host";
        with_host(scoped_addr.to_string(), |_| {
            let result = parse_addr("127.0.0.1:8080".to_string(), true);
            assert!(result.is_ok());

            let (_sock_addr, host_name) = result.unwrap();
            assert_eq!(host_name, Some(scoped_addr.to_string()));
        });
    }

    #[test_log::test]
    #[serial]
    fn parse_addr_with_ip_address_works() {
        let result = parse_addr("192.168.1.100:8080".to_string(), true);
        assert!(result.is_ok());

        let (sock_addr, _) = result.unwrap();
        assert_eq!(sock_addr.ip(), Ipv4Addr::new(192, 168, 1, 100));
        assert_eq!(sock_addr.port(), 8080);
    }

    #[test_log::test]
    #[serial]
    fn tcp_listener_drop_triggers_shutdown() {
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);

            {
                let _listener = TcpListener::bind(addr.to_string()).await.unwrap();
                assert!(is_listening(addr));
            } // listener dropped here

            // Verify cleanup happened
            assert!(!is_listening(addr));
        });

        runtime.wait().unwrap();
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_read_handles_partial_data() {
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
            let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

            task::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();

                // Read in small chunks
                let mut buf = [0u8; 2];
                let count1 = stream.read(&mut buf).await.unwrap();
                assert_eq!(count1, 2);
                assert_eq!(&buf[..count1], b"he");

                let count2 = stream.read(&mut buf).await.unwrap();
                assert_eq!(count2, 2);
                assert_eq!(&buf[..count2], b"ll");

                let count3 = stream.read(&mut buf).await.unwrap();
                assert_eq!(count3, 1);
                assert_eq!(&buf[..count3], b"o");
            });

            let mut connection = TcpStream::connect(server_addr.to_string()).await.unwrap();
            connection.write_all(b"hello").await.unwrap();
        });

        runtime.wait().unwrap();
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_write_buffering_with_internal_buffer() {
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
            let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

            task::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();

                // Write multiple small chunks
                stream.write_all(b"a").await.unwrap();
                stream.write_all(b"b").await.unwrap();
                stream.write_all(b"c").await.unwrap();
                stream.flush().await.unwrap();
            });

            let mut connection = TcpStream::connect(server_addr.to_string()).await.unwrap();
            let mut buf = vec![0u8; 10];

            // Read should get all the data that was written
            let count = connection.read(&mut buf).await.unwrap();
            assert!(count >= 1);
            assert!(
                buf[..count].contains(&b'a')
                    || buf[..count].contains(&b'b')
                    || buf[..count].contains(&b'c')
            );
        });

        runtime.wait().unwrap();
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_bidirectional_communication() {
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
            let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

            task::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();

                // Read request from client
                let mut buf = [0u8; 5];
                stream.read_exact(&mut buf).await.unwrap();
                assert_eq!(&buf, b"hello");

                // Send response back to client
                stream.write_all(b"world").await.unwrap();
                stream.flush().await.unwrap();
            });

            let mut connection = TcpStream::connect(server_addr.to_string()).await.unwrap();

            // Send request to server
            connection.write_all(b"hello").await.unwrap();
            connection.flush().await.unwrap();

            // Read response from server
            let mut buf = [0u8; 5];
            connection.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"world");
        });

        runtime.wait().unwrap();
    }

    #[test_log::test]
    #[serial]
    fn next_port_wraps_around_at_u16_max() {
        reset_next_port();

        // Set port counter to u16::MAX - 1
        with_state(|state| state.next_port = u16::MAX - 1);

        // Get port at MAX - 1
        let port1 = next_port();
        assert_eq!(port1, u16::MAX - 1);

        // Get port at MAX - this will trigger wraparound immediately
        // because when fetch_add returns u16::MAX, the code resets to ephemeral_port_start
        let port2 = next_port();
        assert_eq!(port2, ephemeral_port_start());

        // Next call returns ephemeral_port_start again because:
        // 1. The store set the counter to ephemeral_port_start
        // 2. fetch_add returns the old value (ephemeral_port_start) and stores ephemeral_port_start + 1
        // So we get ephemeral_port_start again
        let port3 = next_port();
        assert_eq!(port3, ephemeral_port_start());

        // Now we get ephemeral_port_start + 1
        let port4 = next_port();
        assert_eq!(port4, ephemeral_port_start() + 1);
    }

    #[test_log::test]
    #[serial]
    fn tcp_stream_write_returns_error_when_receiver_dropped() {
        // This test verifies that writing to a stream where the other end has been
        // dropped will eventually return a BrokenPipe error.

        let pipe = Pipe::new(16);
        drop(TcpStreamReadHalf::new(pipe.clone(), Link::default()));
        let mut write_half = TcpStreamWriteHalf::new(pipe, Link::default());

        // Use the low-level poll_write to verify error behavior
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);

        let result = Pin::new(&mut write_half).poll_write(&mut cx, b"test data");

        match result {
            Poll::Ready(Err(e)) => {
                assert_eq!(e.kind(), io::ErrorKind::BrokenPipe);
            }
            Poll::Ready(Ok(_)) => panic!("Expected BrokenPipe error, got success"),
            Poll::Pending => panic!("Expected immediate error, got Pending"),
        }
    }

    #[test_log::test]
    #[serial]
    fn is_local_host_name_recognizes_localhost_addresses() {
        assert!(is_local_host_name("0.0.0.0"));
        assert!(is_local_host_name("127.0.0.1"));
        assert!(!is_local_host_name("192.168.1.1"));
        assert!(!is_local_host_name("localhost"));
        assert!(!is_local_host_name("example.com"));
    }

    #[test_log::test]
    #[serial]
    fn parse_addr_with_zero_addr_uses_host_scope() {
        reset_dns();

        let scoped_addr = "scoped.zero.host";
        with_host(scoped_addr.to_string(), |_| {
            // 0.0.0.0 is also recognized as local host name
            let result = parse_addr("0.0.0.0:9090".to_string(), true);
            assert!(result.is_ok());

            let (_sock_addr, host_name) = result.unwrap();
            assert_eq!(host_name, Some(scoped_addr.to_string()));
        });
    }

    #[test_log::test]
    #[serial]
    fn split_stream_halves_can_be_used_independently() {
        let runtime = runtime::Runtime::new();

        runtime.block_on(async move {
            let server_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 8080);
            let listener = TcpListener::bind(server_addr.to_string()).await.unwrap();

            task::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (mut read_half, mut write_half) = stream.into_split();

                // Use read half in one task
                let read_task = task::spawn(async move {
                    let mut buf = [0u8; 5];
                    read_half.read_exact(&mut buf).await.unwrap();
                    assert_eq!(&buf, b"ping!");
                    buf
                });

                // Use write half concurrently
                write_half.write_all(b"pong!").await.unwrap();
                write_half.flush().await.unwrap();

                read_task.await.unwrap();
            });

            let stream = TcpStream::connect(server_addr.to_string()).await.unwrap();
            let (mut read_half, mut write_half) = stream.into_split();

            // Send data while also preparing to read
            write_half.write_all(b"ping!").await.unwrap();
            write_half.flush().await.unwrap();

            // Read response
            let mut buf = [0u8; 5];
            read_half.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"pong!");
        });

        runtime.wait().unwrap();
    }

    #[test_log::test]
    #[serial]
    #[should_panic(expected = "ran out of available IPs")]
    fn next_ip_panics_when_third_octet_exhausted() {
        reset_next_ip();

        // Set IP to the maximum before third octet overflow
        switchy_network::set_next_address(Ipv4Addr::new(192, 168, 255, 255));

        // First call returns the current IP (192.168.255.255)
        let _ip1 = next_ip();

        // Second call should panic because we're out of IPs
        let _ip2 = next_ip();
    }

    #[test_log::test]
    fn every_thread_of_a_run_shares_its_listeners_and_no_other_run_does() {
        let run = switchy_simulation::Context::new(1);
        let listener = switchy_simulation::with_context(Arc::clone(&run), || {
            futures::executor::block_on(TcpListener::bind("127.0.0.1:8080")).unwrap()
        });
        std::thread::scope(|scope| {
            scope.spawn(|| {
                switchy_simulation::with_context(Arc::clone(&run), || {
                    assert!(is_listening(listener.addr));
                });
                switchy_simulation::with_context(switchy_simulation::Context::new(2), || {
                    assert!(!is_listening(listener.addr));
                });
            });
        });
        switchy_simulation::with_context(run, || drop(listener));
    }

    /// TCP under the faults of the run's simulated network.
    mod network_faults {
        use std::{
            future::Future,
            pin::Pin,
            task::{Context, Poll},
        };

        use pretty_assertions::assert_eq;
        use switchy_network::{LinkPolicy, in_node};
        use switchy_time::simulator::{next_step, set_step_multiplier};

        use super::*;

        /// Advances the simulated clock one step each time it is polled.
        struct Clock;

        impl Future for Clock {
            type Output = ();

            fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
                let _ = next_step();
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }

        /// Run `f` in a fresh simulation context on a runtime whose clock moves.
        fn simulate<F: Future<Output = ()> + 'static>(f: impl FnOnce() -> F) {
            switchy_simulation::with_context(switchy_simulation::Context::new(1), || {
                set_step_multiplier(1);
                reset();
                let runtime = runtime::Runtime::new();
                runtime.block_on(async move {
                    let clock = task::spawn(Clock);
                    f().await;
                    clock.abort();
                });
            });
        }

        async fn serve_echo(addr: &'static str) {
            let listener = TcpListener::bind(addr).await.unwrap();
            task::spawn_local(in_node("server", async move {
                while let Ok((stream, _)) = listener.accept().await {
                    task::spawn_local(in_node("server", async move {
                        let (mut read, mut write) = stream.into_split();
                        let mut buf = [0_u8; 64];
                        while let Ok(count) = read.read(&mut buf).await {
                            if count == 0 || write.write_all(&buf[..count]).await.is_err() {
                                break;
                            }
                        }
                    }));
                }
            }));
        }

        #[test_log::test]
        #[serial]
        fn connecting_across_a_partition_stalls_until_it_heals() {
            simulate(|| {
                in_node("client", async {
                    in_node("server", serve_echo("server:80")).await;
                    switchy_network::partition(["client"], ["server"]);
                    let connect = task::spawn_local(in_node("client", async {
                        TcpStream::connect("server:80").await
                    }));
                    time::sleep(Duration::from_secs(1)).await;
                    assert!(!connect.is_finished(), "connected across a partition");
                    switchy_network::heal();
                    let mut stream = connect.await.unwrap().unwrap();
                    stream.write_all(b"ping").await.unwrap();
                    let mut buf = [0_u8; 4];
                    stream.read_exact(&mut buf).await.unwrap();
                    assert_eq!(&buf, b"ping");
                })
            });
        }

        #[test_log::test]
        #[serial]
        fn a_one_way_partition_times_the_connect_out() {
            simulate(|| {
                in_node("client", async {
                    in_node("server", serve_echo("server:80")).await;
                    set_connect_timeout(Duration::from_millis(500));
                    switchy_network::partition_one_way(["server"], ["client"]);
                    let start = Instant::now();
                    let error = TcpStream::connect("server:80").await.err().unwrap();
                    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
                    assert!(start.elapsed() >= Duration::from_millis(500));
                })
            });
        }

        #[test_log::test]
        #[serial]
        fn data_takes_the_link_latency_and_stalls_during_a_partition() {
            simulate(|| {
                in_node("client", async {
                    switchy_network::set_default_policy(
                        LinkPolicy::reliable()
                            .with_latency(Duration::from_millis(20), Duration::from_millis(20)),
                    );
                    in_node("server", serve_echo("server:80")).await;
                    let start = Instant::now();
                    let mut stream = TcpStream::connect("server:80").await.unwrap();
                    assert!(
                        start.elapsed() >= Duration::from_millis(40),
                        "no round trip"
                    );

                    let start = Instant::now();
                    stream.write_all(b"ping").await.unwrap();
                    let mut buf = [0_u8; 4];
                    stream.read_exact(&mut buf).await.unwrap();
                    assert!(start.elapsed() >= Duration::from_millis(40), "no latency");

                    switchy_network::partition(["client"], ["server"]);
                    stream.write_all(b"pong").await.unwrap();
                    let read = task::spawn_local(in_node("client", async move {
                        let mut buf = [0_u8; 4];
                        stream.read_exact(&mut buf).await.map(|_| buf)
                    }));
                    time::sleep(Duration::from_secs(1)).await;
                    assert!(!read.is_finished(), "data crossed a partition");
                    switchy_network::heal();
                    assert_eq!(&read.await.unwrap().unwrap(), b"pong");
                })
            });
        }

        #[test_log::test]
        #[serial]
        fn a_crashed_peer_resets_connections_and_refuses_new_ones_until_it_rebinds() {
            simulate(|| {
                in_node("client", async {
                    in_node("server", serve_echo("server:80")).await;
                    let mut stream = TcpStream::connect("server:80").await.unwrap();
                    let read = task::spawn_local(in_node("client", async move {
                        let mut buf = [0_u8; 4];
                        stream.read_exact(&mut buf).await.map(|_| ())
                    }));
                    time::sleep(Duration::from_millis(10)).await;

                    switchy_network::node_down("server");
                    let error = read.await.unwrap().unwrap_err();
                    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
                    let error = TcpStream::connect("server:80").await.err().unwrap();
                    assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);

                    // Restarted, the server binds its address again: the crashed
                    // incarnation's listener no longer holds it.
                    switchy_network::node_up("server");
                    in_node("server", serve_echo("server:80")).await;
                    let mut stream = TcpStream::connect("server:80").await.unwrap();
                    stream.write_all(b"back").await.unwrap();
                    let mut buf = [0_u8; 4];
                    stream.read_exact(&mut buf).await.unwrap();
                    assert_eq!(&buf, b"back");
                })
            });
        }
    }
}
