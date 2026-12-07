//! The contract every peer-to-peer backend implements.
//!
//! An [`Endpoint`] is one identity on one backend. It dials peers by
//! [`PeerAddr`] and accepts their connections; a [`Connection`] carries any
//! number of independent, ordered, reliable bidirectional streams, and
//! optionally unreliable datagrams, and reports its [`RouteInfo`]s (direct or
//! relayed, with measurements) so callers can see and score how it reaches
//! the peer.
//!
//! Connections name an application protocol (ALPN-style bytes): an endpoint
//! accepts only the protocols it was configured with, and a dial for another
//! fails with [`CloseReason::is_no_application_protocol`].
//!
//! How an endpoint is bound (relays, sockets, a simulated node's name) is the
//! backend's own configuration; [`EndpointConfig`] holds what all backends
//! share. Dropping every clone of an endpoint, or [`Endpoint::close`], closes
//! it and its connections.

use std::io;
use std::time::Duration;

use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncWrite};

use crate::addr::{IncomingAddr, PeerAddr};
use crate::error::{CloseReason, ConnectError, DatagramError};
use crate::identity::{PeerId, SecretKey};
use crate::route::{RelayStatus, RouteInfo};

/// Limits for a connection. `None` keeps the backend's default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransportLimits {
    /// Close the connection after this long without hearing from the peer.
    pub max_idle_timeout: Option<Duration>,
    /// Bidirectional streams the peer may have open at once.
    pub max_concurrent_bidi_streams: Option<u32>,
    /// Bytes the peer may send on one stream before it is read.
    pub receive_window: Option<u32>,
}

/// What every backend's bind configuration includes.
#[derive(Clone, Debug)]
pub struct EndpointConfig {
    /// The endpoint's identity.
    pub secret: SecretKey,
    /// Protocols accepted from peers; empty accepts none (dial only).
    pub protocols: Vec<Vec<u8>>,
    /// Limits for connections this endpoint accepts.
    pub limits: TransportLimits,
}

impl EndpointConfig {
    /// A dial-only endpoint for `secret` with default limits.
    #[must_use]
    pub const fn new(secret: SecretKey) -> Self {
        Self {
            secret,
            protocols: Vec::new(),
            limits: TransportLimits {
                max_idle_timeout: None,
                max_concurrent_bidi_streams: None,
                receive_window: None,
            },
        }
    }

    /// This configuration accepting `protocols`.
    #[must_use]
    pub fn with_protocols(mut self, protocols: Vec<Vec<u8>>) -> Self {
        self.protocols = protocols;
        self
    }
}

/// An endpoint's view of its own reachability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointStatus {
    /// Its address, as peers should be told it.
    pub addr: PeerAddr,
    /// The local sockets it is bound to (empty when it has none).
    pub bound: Vec<std::net::SocketAddr>,
    /// The relays it uses or may use.
    pub relays: Vec<RelayStatus>,
}

/// One identity on one peer-to-peer backend.
#[async_trait]
pub trait Endpoint: Clone + Send + Sync + 'static {
    /// The backend's connections.
    type Connection: Connection;
    /// The backend's not-yet-accepted incoming connections.
    type Incoming: Incoming<Connection = Self::Connection>;

    /// This endpoint's identity.
    fn id(&self) -> PeerId;

    /// This endpoint's address, as peers should be told it.
    fn addr(&self) -> PeerAddr;

    /// Its reachability: address, sockets, relays.
    fn status(&self) -> EndpointStatus;

    /// Replace the protocols accepted from peers.
    ///
    /// # Errors
    ///
    /// * The endpoint is closed
    fn set_protocols(&self, protocols: Vec<Vec<u8>>) -> io::Result<()>;

    /// Wait until peers can reach this endpoint through at least one of the
    /// hints in its address (for a relayed backend: it has a home relay).
    async fn online(&self);

    /// Dial `addr` for `protocol`.
    ///
    /// # Errors
    ///
    /// * [`ConnectError`] at [`ConnectStage::Dial`](crate::error::ConnectStage::Dial)
    ///   when no route to the peer is found or the endpoint is closed
    /// * [`ConnectError`] at [`ConnectStage::Handshake`](crate::error::ConnectStage::Handshake)
    ///   when the peer refuses, does not prove `addr.id`, or accepts no `protocol`
    async fn connect(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
    ) -> Result<Self::Connection, ConnectError>;

    /// The next incoming connection; `None` once the endpoint is closed.
    async fn accept(&self) -> Option<Self::Incoming>;

    /// Close the endpoint and all its connections.
    async fn close(&self);

    /// Whether the endpoint is closed.
    fn is_closed(&self) -> bool;
}

/// An incoming connection that has not been accepted yet.
#[async_trait]
pub trait Incoming: Send + 'static {
    /// The connection it becomes.
    type Connection: Connection;

    /// Where it arrived from.
    fn remote(&self) -> IncomingAddr;

    /// Complete the handshake.
    ///
    /// # Errors
    ///
    /// * [`ConnectError`] when the handshake fails
    async fn accept(self) -> Result<Self::Connection, ConnectError>;

    /// Refuse it, telling the peer.
    fn refuse(self);

    /// Drop it without answering.
    fn ignore(self);
}

/// A connection to an authenticated peer. Clones share it.
#[async_trait]
pub trait Connection: Clone + Send + Sync + 'static {
    /// Its send halves.
    type SendStream: SendStream;
    /// Its receive halves.
    type RecvStream: RecvStream;

    /// The peer, as the handshake proved it.
    fn remote_id(&self) -> PeerId;

    /// The protocol both sides agreed on.
    fn protocol(&self) -> Vec<u8>;

    /// An id for this connection, unique within its endpoint.
    fn stable_id(&self) -> u64;

    /// How it reaches the peer now.
    fn routes(&self) -> Vec<RouteInfo>;

    /// Open a bidirectional stream. The peer sees it in
    /// [`Connection::accept_bi`] once this side writes to it.
    ///
    /// # Errors
    ///
    /// * The connection closed
    async fn open_bi(&self) -> Result<(Self::SendStream, Self::RecvStream), CloseReason>;

    /// The next stream the peer opened.
    ///
    /// # Errors
    ///
    /// * The connection closed
    async fn accept_bi(&self) -> Result<(Self::SendStream, Self::RecvStream), CloseReason>;

    /// The largest datagram the connection carries now; `None` when it
    /// carries none.
    fn max_datagram_size(&self) -> Option<usize> {
        None
    }

    /// Send an unreliable datagram.
    ///
    /// # Errors
    ///
    /// * [`DatagramError::Unsupported`] when the connection carries none
    /// * [`DatagramError::TooLarge`] past [`Connection::max_datagram_size`]
    /// * [`DatagramError::Closed`] once the connection closed
    fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        let _ = data;
        Err(DatagramError::Unsupported)
    }

    /// The next datagram from the peer.
    ///
    /// # Errors
    ///
    /// * [`DatagramError::Unsupported`] when the connection carries none
    /// * [`DatagramError::Closed`] once the connection closed
    async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        Err(DatagramError::Unsupported)
    }

    /// Close it, telling the peer `code` and `reason`.
    fn close(&self, code: u64, reason: &[u8]);

    /// Why it closed, once it has.
    fn close_reason(&self) -> Option<CloseReason>;

    /// Wait until it closes.
    async fn closed(&self) -> CloseReason;
}

/// The sending half of a stream.
#[async_trait]
pub trait SendStream: AsyncWrite + Send + Unpin + 'static {
    /// End the stream gracefully: the peer reads to the end of what was written.
    ///
    /// # Errors
    ///
    /// * The stream was already finished or reset
    fn finish(&mut self) -> io::Result<()>;

    /// Abandon the stream, telling the peer `code`.
    ///
    /// # Errors
    ///
    /// * The stream was already finished or reset
    fn reset(&mut self, code: u64) -> io::Result<()>;

    /// Wait until the peer has read everything (`None`) or stopped reading
    /// with a code (`Some`).
    ///
    /// # Errors
    ///
    /// * The connection closed first
    async fn stopped(&mut self) -> Result<Option<u64>, CloseReason>;
}

/// The receiving half of a stream.
pub trait RecvStream: AsyncRead + Send + Unpin + 'static {
    /// Stop reading, telling the peer `code`.
    ///
    /// # Errors
    ///
    /// * The stream was already stopped or finished
    fn stop(&mut self, code: u64) -> io::Result<()>;
}
