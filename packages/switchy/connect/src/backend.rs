//! The contract a way of reaching hosts implements.
//!
//! A [`Backend`] is one mechanism: peer-to-peer (any `switchy_p2p` endpoint,
//! through [`crate::p2p::P2pBackend`]), plain TCP, a WebSocket relay, a
//! simulated network, something not invented yet. It hands the connector a
//! [`Channel`] per dial or accept, in whichever of two shapes it has:
//!
//! * [`Channel::Session`]: the backend multiplexes streams itself and has
//!   authenticated the peer (QUIC-like backends; iroh through `switchy_p2p`).
//! * [`Channel::Pipe`]: one ordered, reliable byte pipe. The connector runs its
//!   own handshake over it (identity proof, protocol choice and, unless the
//!   pipe says it is already encrypted, encryption) and its own stream
//!   multiplexer, so the pipe becomes a [`Session`] like any other.
//!
//! So the least a backend must provide is a byte pipe that reaches a host;
//! everything else is either native to it or supplied here.

use std::io;
use std::pin::Pin;

use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncWrite};
use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, DatagramError, PeerAddr, PeerId, RecvStream, RouteInfo,
    SendStream,
};

/// A stream's sending half, from any backend.
pub type BoxSendStream = Pin<Box<dyn SendStream>>;

/// A stream's receiving half, from any backend.
pub type BoxRecvStream = Pin<Box<dyn RecvStream>>;

/// An ordered, reliable byte pipe.
pub trait Pipe: AsyncRead + AsyncWrite + Send + Unpin + 'static {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Pipe for T {}

/// What a pipe already guarantees, so the connector's handshake adds only
/// what is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipeSecurity {
    /// The pipe is already confidential and tamper-proof end to end (the
    /// connector still proves identities over it).
    pub encrypted: bool,
}

/// An authenticated connection that carries streams, from any backend.
#[async_trait]
pub trait Session: Send + Sync + 'static {
    /// The peer, as proven.
    fn peer(&self) -> PeerId;

    /// The protocol both sides agreed on.
    fn protocol(&self) -> Vec<u8>;

    /// How it reaches the peer now.
    fn routes(&self) -> Vec<RouteInfo>;

    /// Open a bidirectional stream.
    ///
    /// # Errors
    ///
    /// * The session closed
    async fn open_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason>;

    /// The next stream the peer opened.
    ///
    /// # Errors
    ///
    /// * The session closed
    async fn accept_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason>;

    /// The largest datagram it carries; `None` when it carries none.
    fn max_datagram_size(&self) -> Option<usize>;

    /// Send an unreliable datagram.
    ///
    /// # Errors
    ///
    /// * See [`switchy_p2p::Connection::send_datagram`]
    fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError>;

    /// The next datagram.
    ///
    /// # Errors
    ///
    /// * See [`switchy_p2p::Connection::read_datagram`]
    async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError>;

    /// Close it.
    fn close(&self, code: u64, reason: &[u8]);

    /// Why it closed, once it has.
    fn close_reason(&self) -> Option<CloseReason>;

    /// Wait until it closes.
    async fn closed(&self) -> CloseReason;
}

/// What a backend produced for one dial or accept.
pub enum Channel {
    /// Streams and peer authentication are native.
    Session(Box<dyn Session>),
    /// One byte pipe; the connector authenticates and multiplexes it.
    Pipe {
        /// The pipe.
        pipe: Box<dyn Pipe>,
        /// What it already guarantees.
        security: PipeSecurity,
        /// How it reaches the peer, for scoring and display.
        route: RouteInfo,
    },
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session(session) => formatter
                .debug_struct("Session")
                .field("peer", &session.peer())
                .finish_non_exhaustive(),
            Self::Pipe {
                security, route, ..
            } => formatter
                .debug_struct("Pipe")
                .field("security", security)
                .field("route", route)
                .finish_non_exhaustive(),
        }
    }
}

/// One way of reaching hosts.
#[async_trait]
pub trait Backend: Send + Sync + 'static {
    /// A short name for logs, route reports and policy (`"iroh"`, `"tcp"`).
    fn name(&self) -> &str;

    /// Whether a dial to `addr` could work: it has a hint this backend uses,
    /// or the backend can look peers up by id.
    fn can_reach(&self, addr: &PeerAddr) -> bool;

    /// The hints peers should be given to reach this host through this
    /// backend.
    fn local_hints(&self) -> Vec<AddrHint>;

    /// Dial `addr` for `protocol`. A [`Channel::Session`] must already have
    /// proven `addr.id` and agreed on `protocol`; a [`Channel::Pipe`] has
    /// done neither yet.
    ///
    /// # Errors
    ///
    /// * [`ConnectError`] when the backend cannot reach the peer
    async fn dial(&self, addr: &PeerAddr, protocol: &[u8]) -> Result<Channel, ConnectError>;

    /// The next inbound channel; `None` once the backend is closed.
    async fn accept(&self) -> Option<Channel>;

    /// Replace the protocols accepted from peers (backends that negotiate
    /// protocols natively need this; pipe backends ignore it).
    ///
    /// # Errors
    ///
    /// * The backend is closed
    fn set_protocols(&self, protocols: &[Vec<u8>]) -> io::Result<()>;

    /// Stop dialing and accepting, and close what is open.
    async fn close(&self);
}
