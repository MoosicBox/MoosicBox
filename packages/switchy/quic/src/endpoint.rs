//! Endpoints, connections and streams.

use std::future::poll_fn;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};
use switchy_udp::UdpSocket;

use crate::core::{Config, Core, Direction, Id, ReadError, Stats, WriteError};
use crate::driver::{self, End, Shared, State, register};
use crate::error::{Error, StreamError};
use crate::ours::Ours;

/// Who speaks the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Backend {
    /// `switchy_quic_wire`, our own. In a simulation it does not encrypt.
    #[default]
    Ours,
    /// `quinn-proto`.
    #[cfg(feature = "quinn")]
    Quinn,
    /// `noq-proto`.
    #[cfg(feature = "noq")]
    Noq,
}

/// How an endpoint behaves.
#[derive(Debug, Clone)]
pub struct EndpointConfig {
    /// Who speaks the protocol.
    pub backend: Backend,
    /// The TLS configuration for connecting, with the protocols to offer (`alpn_protocols`).
    /// Without one, the endpoint does not connect.
    pub client: Option<Arc<rustls::ClientConfig>>,
    /// The TLS configuration for accepting, with the protocols to accept. Without one, the
    /// endpoint does not accept.
    pub server: Option<Arc<rustls::ServerConfig>>,
    /// How its connections behave.
    pub transport: Config,
    /// Connections it accepts at most.
    pub max_connections: usize,
    /// With this many handshakes under way, clients have to show that they are where they say
    /// first, which takes a round trip more.
    pub max_unvalidated: usize,
}

impl Default for EndpointConfig {
    fn default() -> Self {
        Self {
            backend: Backend::default(),
            client: None,
            server: None,
            transport: Config::default(),
            max_connections: 10_000,
            max_unvalidated: 100,
        }
    }
}

impl EndpointConfig {
    /// An endpoint that connects.
    #[must_use]
    pub fn client(tls: Arc<rustls::ClientConfig>) -> Self {
        Self {
            client: Some(tls),
            ..Self::default()
        }
    }

    /// An endpoint that accepts.
    #[must_use]
    pub fn server(tls: Arc<rustls::ServerConfig>) -> Self {
        Self {
            server: Some(tls),
            ..Self::default()
        }
    }

    /// The backend, without a socket.
    ///
    /// # Errors
    ///
    /// * If a TLS configuration is not fit for QUIC
    pub fn core(&self) -> Result<Box<dyn Core>, Error> {
        let core: Result<Box<dyn Core>, String> = match self.backend {
            #[cfg(feature = "simulator")]
            Backend::Ours => Ok(Box::new(Ours::plain(crate::now(), self))),
            #[cfg(not(feature = "simulator"))]
            Backend::Ours => Ours::new(crate::now(), self).map(|core| Box::new(core) as _),
            #[cfg(feature = "quinn")]
            Backend::Quinn => crate::quinn::Quinn::new(self).map(|core| Box::new(core) as _),
            #[cfg(feature = "noq")]
            Backend::Noq => crate::noq::Noq::new(self).map(|core| Box::new(core) as _),
        };
        core.map_err(Error::Config)
    }
}

/// A UDP socket with QUIC connections. Clones share it. Once all are dropped it accepts no more
/// connections; those it has go on.
#[derive(Clone)]
pub struct Endpoint(Arc<EndpointHandle>);

struct EndpointHandle(Arc<Shared>);

impl Drop for EndpointHandle {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.is_dropped = true;
        state.core.stop_accepting();
        let now = crate::now();
        while let Some(id) = state.incoming.pop_front() {
            state.connections.remove(&id);
            state.core.close(now, id, 0, b"");
        }
        state.wake_driver();
    }
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Endpoint").field(&self.local_addr()).finish()
    }
}

impl Endpoint {
    /// Bind a socket to `address`.
    ///
    /// # Errors
    ///
    /// * If it cannot be bound, or the configuration is of no use
    pub async fn bind(address: SocketAddr, config: &EndpointConfig) -> Result<Self, Error> {
        let core = config.core()?;
        let socket = UdpSocket::bind(address).await?;
        Self::with_core(core, socket)
    }

    /// Use `core` for the datagrams of `socket`.
    ///
    /// # Errors
    ///
    /// * If the socket has no address
    pub fn with_core(core: Box<dyn Core>, socket: UdpSocket) -> Result<Self, Error> {
        let shared = driver::start(core, socket, None)?;
        Ok(Self(Arc::new(EndpointHandle(shared))))
    }

    /// The address of the socket.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.0.0.local
    }

    /// Connect to the server `name` at `address`.
    ///
    /// # Errors
    ///
    /// * If the connection cannot be made
    pub async fn connect(&self, address: SocketAddr, name: &str) -> Result<Connection, Error> {
        connect_with(self.0.0.clone(), address, name).await
    }

    /// The next client that connected; `None` once the endpoint is closed.
    pub async fn accept(&self) -> Option<Connection> {
        let shared = &self.0.0;
        poll_fn(|cx| {
            let mut state = shared.lock();
            while let Some(id) = state.incoming.pop_front() {
                if let Some(connection) = Connection::new(shared, &state, id) {
                    return Poll::Ready(Some(connection));
                }
            }
            if state.closed.is_some() {
                return Poll::Ready(None);
            }
            register(&mut state.acceptors, cx.waker());
            Poll::Pending
        })
        .await
    }

    /// Close all connections, telling the peers `code` and `reason`, and accept no more.
    pub fn close(&self, code: u64, reason: &[u8]) {
        let mut state = self.0.0.lock();
        let now = crate::now();
        state.core.stop_accepting();
        let ids: Vec<Id> = state.connections.keys().copied().collect();
        for id in ids {
            state.core.close(now, id, code, reason);
        }
        state.closed.get_or_insert(Error::Endpoint);
        let State {
            acceptors, woken, ..
        } = &mut *state;
        woken.append(acceptors);
        state.wake_driver();
    }
}

/// Connect to the server `name` at `address` from a socket of its own, which hears at once if
/// nobody is there.
///
/// # Errors
///
/// * If the connection cannot be made
pub async fn connect(
    address: SocketAddr,
    name: &str,
    config: &EndpointConfig,
) -> Result<Connection, Error> {
    let core = config.core()?;
    let any: SocketAddr = match address {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = UdpSocket::bind(any).await?;
    socket.connect(address).await?;
    let shared = driver::start(core, socket, Some(address))?;
    // (It ends with the connection.)
    let endpoint = EndpointHandle(shared);
    connect_with(endpoint.0.clone(), address, name).await
}

async fn connect_with(
    shared: Arc<Shared>,
    address: SocketAddr,
    name: &str,
) -> Result<Connection, Error> {
    let id = {
        let mut state = shared.lock();
        if let Some(error) = &state.closed {
            return Err(error.clone());
        }
        let now = crate::now();
        let id = state
            .core
            .connect(now, address, name)
            .map_err(Error::Config)?;
        state.connections.entry(id).or_default();
        state.wake_driver();
        id
    };
    // (Which closes the connection if this is dropped.)
    let handle = Arc::new(ConnectionHandle {
        shared,
        id,
        remote: address,
    });
    poll_fn(|cx| poll_connected(&mut handle.shared.lock(), id, cx)).await?;
    Ok(Connection(handle))
}

/// Wait until `id` is connected.
fn poll_connected(state: &mut State, id: Id, cx: &Context<'_>) -> Poll<Result<(), Error>> {
    if let Some(error) = state.closed(id) {
        return Poll::Ready(Err(error));
    }
    let Some(waiting) = state.connections.get_mut(&id) else {
        return Poll::Ready(Err(Error::Endpoint));
    };
    if waiting.is_connected {
        return Poll::Ready(Ok(()));
    }
    register(&mut waiting.any, cx.waker());
    Poll::Pending
}

/// Wait until `id` is over.
fn poll_closed(state: &mut State, id: Id, cx: &Context<'_>) -> Poll<Error> {
    if let Some(error) = state.closed(id) {
        return Poll::Ready(error);
    }
    if let Some(waiting) = state.connections.get_mut(&id) {
        register(&mut waiting.any, cx.waker());
    }
    Poll::Pending
}

/// Wait until `try_it` has a stream.
fn poll_stream(
    state: &mut State,
    id: Id,
    try_it: &mut impl FnMut(&mut State, Id) -> Option<u64>,
    cx: &Context<'_>,
) -> Poll<Result<u64, Error>> {
    if let Poll::Ready(error) = poll_closed(state, id, cx) {
        return Poll::Ready(Err(error));
    }
    let stream = try_it(state, id);
    // (Even without one, there may be something to tell the peer.)
    state.wake_driver();
    stream.map_or(Poll::Pending, |stream| Poll::Ready(Ok(stream)))
}

/// Wait until it is known what became of a stream.
fn poll_stopped(
    state: &mut State,
    id: Id,
    stream: u64,
    cx: &Context<'_>,
) -> Poll<Result<Option<u64>, Error>> {
    let waiting = state.connections.get(&id);
    match waiting.and_then(|waiting| waiting.ends.get(&stream)) {
        Some(End::Delivered) => Poll::Ready(Ok(None)),
        Some(End::Stopped(code)) => Poll::Ready(Ok(Some(*code))),
        _ => poll_closed(state, id, cx).map(Err),
    }
}

/// Write to a stream, or wait until there is room.
fn poll_write(
    state: &mut State,
    id: Id,
    stream: u64,
    bytes: &[u8],
    cx: &Context<'_>,
) -> Poll<io::Result<usize>> {
    let written = state.core.write(id, stream, bytes);
    // (Which may be that we have no room.)
    state.wake_driver();
    let waiting = state.connections.get_mut(&id);
    match written {
        Ok(count) => Poll::Ready(Ok(count)),
        Err(WriteError::Blocked) => {
            if let Some(waiting) = waiting {
                waiting.writers.insert(stream, cx.waker().clone());
            }
            Poll::Pending
        }
        Err(WriteError::Stopped(code)) => Poll::Ready(Err(StreamError::Stopped(code).into())),
        // (Once a peer that stopped it was answered, the stream is gone.)
        Err(WriteError::Closed) => Poll::Ready(Err(
            match waiting.and_then(|waiting| waiting.ends.get(&stream)) {
                Some(End::Stopped(code)) => StreamError::Stopped(*code).into(),
                _ => over(state, id),
            },
        )),
    }
}

/// Read from a stream, or wait until something is there. Returns whether it is over.
fn poll_read(
    state: &mut State,
    id: Id,
    stream: u64,
    out: &mut ReadBuf<'_>,
    cx: &Context<'_>,
) -> Poll<(bool, io::Result<()>)> {
    let read = state.core.read(id, stream, out.initialize_unfilled());
    // (Room for more has to be told.)
    state.wake_driver();
    Poll::Ready(match read {
        Ok(count) => {
            out.advance(count);
            (count == 0, Ok(()))
        }
        Err(ReadError::Blocked) => {
            if let Some(waiting) = state.connections.get_mut(&id) {
                waiting.readers.insert(stream, cx.waker().clone());
            }
            return Poll::Pending;
        }
        Err(ReadError::Reset(code)) => (true, Err(StreamError::Reset(code).into())),
        Err(ReadError::Closed) => (true, Err(over(state, id))),
    })
}

/// A connection. Clones share it, and so do its streams; it is closed (with code 0) once all are
/// dropped.
#[derive(Clone)]
pub struct Connection(Arc<ConnectionHandle>);

struct ConnectionHandle {
    shared: Arc<Shared>,
    id: Id,
    remote: SocketAddr,
}

impl Drop for ConnectionHandle {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        let is_closed = state.closed(self.id).is_some();
        if is_closed {
            state.connections.remove(&self.id);
            return;
        }
        if let Some(waiting) = state.connections.get_mut(&self.id) {
            waiting.is_dropped = true;
        }
        let now = crate::now();
        state.core.close(now, self.id, 0, b"");
        state.wake_driver();
    }
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Connection").field(&self.0.remote).finish()
    }
}

impl Connection {
    fn new(shared: &Arc<Shared>, state: &State, id: Id) -> Option<Self> {
        let remote = state.core.remote(id)?;
        Some(Self(Arc::new(ConnectionHandle {
            shared: shared.clone(),
            id,
            remote,
        })))
    }

    fn lock(&self) -> driver::Locked<'_> {
        self.0.shared.lock()
    }

    /// Where the peer is.
    #[must_use]
    pub fn remote_addr(&self) -> SocketAddr {
        self.0.remote
    }

    /// The protocol both sides agreed on (ALPN).
    #[must_use]
    pub fn protocol(&self) -> Option<Vec<u8>> {
        self.lock().core.protocol(self.0.id)
    }

    /// The name the client asked for, if this is the server's end.
    #[must_use]
    pub fn server_name(&self) -> Option<String> {
        self.lock().core.server_name(self.0.id)
    }

    /// The peer's certificates (DER), its own first.
    #[must_use]
    pub fn certificates(&self) -> Vec<Vec<u8>> {
        self.lock().core.certificates(self.0.id)
    }

    /// Measurements; `None` once the connection is over.
    #[must_use]
    pub fn stats(&self) -> Option<Stats> {
        self.lock().core.stats(self.0.id)
    }

    /// Wait until `try_it` has a stream.
    async fn stream(
        &self,
        mut try_it: impl FnMut(&mut State, Id) -> Option<u64>,
    ) -> Result<u64, Error> {
        poll_fn(|cx| poll_stream(&mut self.lock(), self.0.id, &mut try_it, cx)).await
    }

    fn send_half(&self, stream: u64) -> SendStream {
        if let Some(waiting) = self.lock().connections.get_mut(&self.0.id) {
            waiting.ends.entry(stream).or_insert(End::NotYet);
        }
        SendStream {
            connection: self.clone(),
            stream,
            is_over: false,
        }
    }

    fn receive_half(&self, stream: u64) -> RecvStream {
        RecvStream {
            connection: self.clone(),
            stream,
            is_over: false,
        }
    }

    /// Open a stream on which both sides send, waiting until the peer allows another.
    ///
    /// # Errors
    ///
    /// * If the connection is over
    pub async fn open_bi(&self) -> Result<(SendStream, RecvStream), Error> {
        let stream = self
            .stream(|state, id| state.core.open(id, Direction::Both))
            .await?;
        Ok((self.send_half(stream), self.receive_half(stream)))
    }

    /// Open a stream on which only this side sends, waiting until the peer allows another.
    ///
    /// # Errors
    ///
    /// * If the connection is over
    pub async fn open_uni(&self) -> Result<SendStream, Error> {
        let stream = self
            .stream(|state, id| state.core.open(id, Direction::One))
            .await?;
        Ok(self.send_half(stream))
    }

    /// The next stream the peer opened on which both sides send.
    ///
    /// # Errors
    ///
    /// * If the connection is over
    pub async fn accept_bi(&self) -> Result<(SendStream, RecvStream), Error> {
        let stream = self
            .stream(|state, id| state.core.accept(id, Direction::Both))
            .await?;
        let halves = (self.send_half(stream), self.receive_half(stream));
        if let Some(waiting) = self.lock().connections.get_mut(&self.0.id) {
            waiting.next_accepted = waiting.next_accepted.max(stream + 1);
        }
        Ok(halves)
    }

    /// The next stream the peer opened on which only it sends.
    ///
    /// # Errors
    ///
    /// * If the connection is over
    pub async fn accept_uni(&self) -> Result<RecvStream, Error> {
        let stream = self
            .stream(|state, id| state.core.accept(id, Direction::One))
            .await?;
        Ok(self.receive_half(stream))
    }

    /// Close the connection at once, telling the peer `code` and `reason` (its first 256 bytes).
    /// What was not delivered yet may never be.
    pub fn close(&self, code: u64, reason: &[u8]) {
        let mut state = self.lock();
        state.core.close(crate::now(), self.0.id, code, reason);
        state.wake_driver();
    }

    /// Why the connection is over, once it is.
    #[must_use]
    pub fn close_reason(&self) -> Option<Error> {
        self.lock().closed(self.0.id)
    }

    /// Wait until the connection is over.
    pub async fn closed(&self) -> Error {
        poll_fn(|cx| poll_closed(&mut self.lock(), self.0.id, cx)).await
    }
}

/// The error for a stream that is over: that of its connection, if that is why.
fn over(state: &State, id: Id) -> io::Error {
    state
        .closed(id)
        .map_or_else(|| StreamError::Closed.into(), io::Error::from)
}

/// The sending half of a stream. Dropping it finishes the stream.
///
/// Shutting it down (as [`AsyncWrite`]) finishes it too.
pub struct SendStream {
    connection: Connection,
    stream: u64,
    is_over: bool,
}

impl std::fmt::Debug for SendStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SendStream").field(&self.stream).finish()
    }
}

impl SendStream {
    /// The stream's number (RFC 9000 section 2.1).
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.stream
    }

    /// End the stream after what was written.
    ///
    /// # Errors
    ///
    /// * If it is over already
    pub fn finish(&mut self) -> io::Result<()> {
        let id = self.connection.0.id;
        let mut state = self.connection.lock();
        if self.is_over {
            return Err(StreamError::Closed.into());
        }
        self.is_over = true;
        let finished = state.core.finish(id, self.stream);
        let finished = match finished {
            Ok(()) => Ok(()),
            Err(WriteError::Stopped(code)) => Err(StreamError::Stopped(code).into()),
            Err(_) => Err(over(&state, id)),
        };
        state.wake_driver();
        drop(state);
        finished
    }

    /// Abandon the stream, telling the peer `code`.
    ///
    /// # Errors
    ///
    /// * If everything was delivered, or it was reset already
    pub fn reset(&mut self, code: u64) -> io::Result<()> {
        let id = self.connection.0.id;
        let mut state = self.connection.lock();
        self.is_over = true;
        let reset = state.core.reset(id, self.stream, code);
        let reset = reset.map_err(|_| over(&state, id));
        state.wake_driver();
        drop(state);
        reset
    }

    /// Wait until the peer has everything (`None`), or has stopped reading with a code.
    ///
    /// # Errors
    ///
    /// * If the connection ends before
    pub async fn stopped(&self) -> Result<Option<u64>, Error> {
        let id = self.connection.0.id;
        poll_fn(|cx| poll_stopped(&mut self.connection.lock(), id, self.stream, cx)).await
    }
}

impl AsyncWrite for SendStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.is_over {
            return Poll::Ready(Err(StreamError::Closed.into()));
        }
        let id = self.connection.0.id;
        poll_write(&mut self.connection.lock(), id, self.stream, bytes, cx)
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.is_over {
            return Poll::Ready(Ok(()));
        }
        Poll::Ready(this.finish())
    }
}

impl Drop for SendStream {
    fn drop(&mut self) {
        let id = self.connection.0.id;
        let mut state = self.connection.lock();
        if let Some(waiting) = state.connections.get_mut(&id) {
            waiting.ends.remove(&self.stream);
            waiting.writers.remove(&self.stream);
        }
        if !self.is_over {
            let _ = state.core.finish(id, self.stream);
            state.wake_driver();
        }
    }
}

/// The receiving half of a stream. Dropping it before its end stops the stream with code 0.
pub struct RecvStream {
    connection: Connection,
    stream: u64,
    is_over: bool,
}

impl std::fmt::Debug for RecvStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RecvStream").field(&self.stream).finish()
    }
}

impl RecvStream {
    /// The stream's number (RFC 9000 section 2.1).
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.stream
    }

    /// Read no more, telling the peer `code`.
    ///
    /// # Errors
    ///
    /// * If the stream is over already
    pub fn stop(&mut self, code: u64) -> io::Result<()> {
        let id = self.connection.0.id;
        let mut state = self.connection.lock();
        if self.is_over {
            return Err(StreamError::Closed.into());
        }
        self.is_over = true;
        let stopped = state.core.stop(id, self.stream, code);
        let stopped = stopped.map_err(|_| over(&state, id));
        state.wake_driver();
        drop(state);
        stopped
    }
}

impl AsyncRead for RecvStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.is_over || out.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let id = this.connection.0.id;
        let read = poll_read(&mut this.connection.lock(), id, this.stream, out, cx);
        read.map(|(is_over, result)| {
            this.is_over = is_over;
            result
        })
    }
}

impl Drop for RecvStream {
    fn drop(&mut self) {
        let id = self.connection.0.id;
        let mut state = self.connection.lock();
        if let Some(waiting) = state.connections.get_mut(&id) {
            waiting.readers.remove(&self.stream);
        }
        if !self.is_over {
            let _ = state.core.stop(id, self.stream, 0);
            state.wake_driver();
        }
    }
}
