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

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncWrite};

use crate::addr::{AddrHint, IncomingAddr, PeerAddr};
use crate::error::{CloseReason, ConnectError, DatagramError};
use crate::identity::{PeerId, SecretKey};
use crate::observe::{ConnectionEvent, Details, EndpointEvent, Observer};
use crate::route::{RelayStatus, RouteInfo};

/// Limits for a connection. `None` keeps the backend's default.
///
/// The contract carries bidirectional streams only, so by default no backend
/// accepts unidirectional ones from a peer (QUIC backends advertise a limit
/// of zero), and a peer cannot make an endpoint buffer data nobody reads;
/// see [`Self::max_concurrent_uni_streams`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TransportLimits {
    /// Close the connection after this long without hearing from the peer.
    pub max_idle_timeout: Option<Duration>,
    /// Bidirectional streams the peer may have open at once.
    pub max_concurrent_bidi_streams: Option<u32>,
    /// Unidirectional streams the peer may have open at once.
    ///
    /// The contract has no unidirectional stream API, so this only matters
    /// to backends whose peers may open them anyway (a QUIC peer outside
    /// `switchy_p2p`, speaking the same protocol). `None` keeps the backend's
    /// default, which for QUIC backends is zero. Backends without
    /// unidirectional streams (the simulator) ignore it.
    pub max_concurrent_uni_streams: Option<u32>,
    /// Bytes the peer may send across all streams of the connection before
    /// they are read: the most one connection makes this side buffer.
    pub receive_window: Option<u32>,
    /// Bytes the peer may send on one stream before it is read (never more
    /// than [`Self::receive_window`] when both are set).
    pub stream_receive_window: Option<u32>,
}

impl TransportLimits {
    /// These limits, with each one unset here taken from `fallback`.
    #[must_use]
    pub fn or(self, fallback: &Self) -> Self {
        Self {
            max_idle_timeout: self.max_idle_timeout.or(fallback.max_idle_timeout),
            max_concurrent_bidi_streams: self
                .max_concurrent_bidi_streams
                .or(fallback.max_concurrent_bidi_streams),
            max_concurrent_uni_streams: self
                .max_concurrent_uni_streams
                .or(fallback.max_concurrent_uni_streams),
            receive_window: self.receive_window.or(fallback.receive_window),
            stream_receive_window: self
                .stream_receive_window
                .or(fallback.stream_receive_window),
        }
    }
}

/// How to dial: what [`Endpoint::connect_with`] takes beyond the peer, the
/// protocol and the limits. `Default` is a plain dial.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct DialOptions {
    /// A number the caller chose for this dial, recorded on its
    /// [`EndpointEvent::DialStarted`], [`EndpointEvent::DialSucceeded`] and
    /// [`EndpointEvent::DialFailed`] so the caller can join its own records
    /// of the dial (its own attempt number, say) to the endpoint's exactly,
    /// instead of by peer and time. The endpoint does nothing else with it
    /// and does not require it to be unique.
    pub tag: Option<u64>,
}

impl DialOptions {
    /// A plain dial.
    #[must_use]
    pub const fn new() -> Self {
        Self { tag: None }
    }

    /// These options with the dial tagged `tag` ([`Self::tag`]).
    #[must_use]
    pub const fn with_tag(mut self, tag: u64) -> Self {
        self.tag = Some(tag);
        self
    }
}

/// What [`SendStream::stopped`] returns: a future that owns what it needs,
/// so it may be awaited after the stream is moved, dropped, or written to
/// by another task.
pub type Stopped = Pin<Box<dyn Future<Output = Result<Option<u64>, CloseReason>> + Send + 'static>>;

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
                max_concurrent_uni_streams: None,
                receive_window: None,
                stream_receive_window: None,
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
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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

    /// What happens to it: relays, dials, incoming connections, address
    /// changes, with a bounded history. Every backend records every
    /// [`EndpointEvent`] that applies to it; see [`crate::observe`].
    fn observer(&self) -> Observer<EndpointEvent>;

    /// What the backend knows about the endpoint beyond [`Endpoint::status`]
    /// (a NAT report, port mappings), by name. Backends document theirs.
    fn details(&self) -> Details {
        Details::new()
    }

    /// Replace the protocols accepted from peers.
    ///
    /// # Errors
    ///
    /// * The endpoint is closed
    fn set_protocols(&self, protocols: Vec<Vec<u8>>) -> io::Result<()>;

    /// Whether a dial could use `hint` (a direct socket, a relay URL, its own
    /// `Other` scheme), whatever this endpoint's own address shows now: an
    /// endpoint that has no home relay yet can still dial through a relay.
    ///
    /// The default answers for the kinds of hint in [`Endpoint::addr`].
    fn can_dial(&self, hint: &AddrHint) -> bool {
        self.addr().hints.iter().any(|own| match (own, hint) {
            (AddrHint::Direct(_), AddrHint::Direct(_))
            | (AddrHint::Relay(_), AddrHint::Relay(_)) => true,
            (AddrHint::Other { scheme, .. }, AddrHint::Other { scheme: wanted, .. }) => {
                scheme == wanted
            }
            _ => false,
        })
    }

    /// Whether the endpoint can find a peer from its id alone (address
    /// lookup), so a dial is worth trying whatever the hints.
    fn can_look_up(&self) -> bool {
        false
    }

    /// Wait until peers can reach this endpoint through at least one of the
    /// hints in its address (for a relayed backend: it has a home relay).
    async fn online(&self);

    /// Dial `addr` for `protocol`: [`Endpoint::connect_with`] with default
    /// [`DialOptions`].
    ///
    /// # Errors
    ///
    /// * As for [`Endpoint::connect_with`]
    async fn connect(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
    ) -> Result<Self::Connection, ConnectError> {
        self.connect_with(addr, protocol, limits, DialOptions::default())
            .await
    }

    /// Dial `addr` for `protocol`, as `options` say. Every backend records
    /// [`DialOptions::tag`] on the dial's events.
    ///
    /// # Errors
    ///
    /// * [`ConnectError`] at [`ConnectStage::Dial`](crate::error::ConnectStage::Dial)
    ///   when no route to the peer is found or the endpoint is closed
    /// * [`ConnectError`] at [`ConnectStage::Handshake`](crate::error::ConnectStage::Handshake)
    ///   when the peer refuses, does not prove `addr.id`, or accepts no `protocol`
    async fn connect_with(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
        options: DialOptions,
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

    /// Refuse it, telling the peer, recording `reason` as why
    /// ([`EndpointEvent::IncomingRefused`])
    /// instead of a refusal by the application (an admission limit, say).
    /// Backends that record refusals implement it; by default it is
    /// [`Incoming::refuse`].
    fn refuse_with(self, reason: &str)
    where
        Self: Sized,
    {
        let _ = reason;
        self.refuse();
    }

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

    /// What happens to it: paths opening, closing and being selected (a hole
    /// punch), with a bounded history. Every backend records every
    /// [`ConnectionEvent`] that applies to it; see [`crate::observe`].
    fn observer(&self) -> Observer<ConnectionEvent>;

    /// What the backend knows about the connection beyond
    /// [`Connection::routes`] (congestion controller, MTU, handshake
    /// timings), by name. Backends document theirs.
    fn details(&self) -> Details {
        Details::new()
    }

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

    /// The most bidirectional streams the peer may have open on it at once
    /// (the credit this side grants it, [`TransportLimits::max_concurrent_bidi_streams`]
    /// of the dial or of the accepting endpoint), when the backend knows it.
    ///
    /// A peer that opens more waits for credit rather than failing (QUIC
    /// flow control), so a layer that opens streams for the peer to accept
    /// on demand can refuse them past this limit instead of letting them
    /// stall.
    fn incoming_stream_limit(&self) -> Option<u32> {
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

    /// A future that resolves once the peer has read everything (`None`) or
    /// stopped reading with a code (`Some`). It owns what it needs: it may be
    /// awaited while another task writes, or after this half is dropped.
    ///
    /// Its output is an error when the connection closed first.
    fn stopped(&self) -> Stopped;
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
