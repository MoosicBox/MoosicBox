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
//!   pipe is encrypted end to end and bound to its peer, see
//!   [`PipeSecurity`], encryption) and its own stream multiplexer, so the
//!   pipe becomes a [`Session`] like any other.
//!
//! So the least a backend must provide is a byte pipe that reaches a host;
//! everything else is either native to it or supplied here.

use std::io;
use std::pin::Pin;

use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncWrite};
use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, ConnectionEvent, DatagramError, Details, EndpointEvent,
    Observer, PeerAddr, PeerId, RecvStream, RouteInfo, SendStream, TransportLimits,
};

use crate::observe::{BackendReport, Security};

/// A stream's sending half, from any backend.
pub type BoxSendStream = Pin<Box<dyn SendStream>>;

/// A stream's receiving half, from any backend.
pub type BoxRecvStream = Pin<Box<dyn RecvStream>>;

/// An ordered, reliable byte pipe.
pub trait Pipe: AsyncRead + AsyncWrite + Send + Unpin + 'static {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Pipe for T {}

/// What a pipe already guarantees, so the connector's handshake adds only
/// what is missing.
///
/// The connector skips its own encryption only for a pipe that is
/// encrypted *and* gives a channel binding: then both sides sign the
/// binding with their identities, so a party in the middle (a relay or
/// proxy where the pipe's encryption ends, holding two pipes) cannot pass
/// the proofs from one pipe off on the other. Any other pipe, encrypted or
/// not, gets the full Noise handshake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipeSecurity {
    /// The pipe is confidential and tamper-proof end to end: its encryption
    /// ends at the peer, not at a relay, proxy or CDN on the way.
    pub encrypted: bool,
    /// A secret both ends of this pipe, and nobody else, derive from its key
    /// exchange (a TLS exporter value for this connection, say): equal at
    /// both ends of one pipe, different for any other. Without one, an
    /// encrypted pipe is still treated as unencrypted.
    pub channel_binding: Option<[u8; 32]>,
}

impl PipeSecurity {
    /// A pipe with no security of its own: the connector encrypts it.
    pub const NONE: Self = Self {
        encrypted: false,
        channel_binding: None,
    };

    /// A pipe encrypted end to end, with the channel binding its key exchange
    /// gives both ends.
    #[must_use]
    pub const fn bound(channel_binding: [u8; 32]) -> Self {
        Self {
            encrypted: true,
            channel_binding: Some(channel_binding),
        }
    }

    /// Whether the connector may rely on the pipe's encryption (and so runs
    /// no Noise of its own).
    #[must_use]
    pub const fn skips_noise(&self) -> bool {
        self.encrypted && self.channel_binding.is_some()
    }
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

    /// What happens to it underneath (paths opening, closing and being
    /// selected: a hole punch), with a bounded history; `None` when the
    /// session has no observer. Links forward these events as
    /// [`crate::LinkEvent::Path`].
    fn observer(&self) -> Option<Observer<ConnectionEvent>> {
        None
    }

    /// What the session knows about itself beyond [`Session::routes`]
    /// (windows, frame and ping counts, congestion state), by name.
    fn details(&self) -> Details {
        Details::new()
    }

    /// How it is secured. A backend's session proved the peer itself, so
    /// the default is [`Security::Native`] without a description.
    fn security(&self) -> Security {
        Security::Native { description: None }
    }

    /// What the backend proved about the channel beyond the peer's key, for
    /// an [`Admission`](crate::admission::Admission) to read
    /// ([`PeerInfo::credential`](crate::admission::PeerInfo::credential));
    /// `None` (the default) when nothing. [`Credentialed`](crate::admission::Credentialed)
    /// attaches one to any session.
    fn credential(&self) -> Option<crate::admission::Credential> {
        None
    }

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

    /// The most bidirectional streams the peer may have open on it at once
    /// (the credit this side grants), when the backend knows it. A peer
    /// opening more waits for credit rather than failing, so layers that
    /// accept streams on demand ([`crate::resume`], with the `resume`
    /// feature) refuse them past this instead. `None` (the default): no
    /// known limit.
    fn incoming_stream_limit(&self) -> Option<usize> {
        None
    }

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
// One per dial or accept, handed over at once: its size costs nothing worth
// a box around the route its callers read.
#[allow(clippy::large_enum_variant)]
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

/// What a connector tells a backend about one dial, beyond the peer, the
/// protocol and the limits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DialContext {
    /// The connector attempt the dial is part of: the `attempt` of its
    /// [`crate::ConnectorEvent::DialStarted`] and how it ended. `None` for
    /// a dial outside a connector (a backend dialed directly).
    ///
    /// A backend that records its dials puts it on them (as
    /// [`EndpointEvent::DialStarted::tag`] and the `tag` of how each ended:
    /// [`crate::P2pBackend`] gives it to its endpoint as
    /// [`switchy_p2p::DialOptions::tag`]), so the connector's events of a
    /// dial join the backend's exactly: the backend's dial events whose
    /// `tag` is `n` are those of the connector's dial with `attempt` `n`
    /// on that backend.
    pub attempt: Option<u64>,
}

impl DialContext {
    /// A dial outside any connector attempt.
    #[must_use]
    pub const fn new() -> Self {
        Self { attempt: None }
    }

    /// A dial for the connector's attempt `attempt`.
    #[must_use]
    pub const fn for_attempt(attempt: u64) -> Self {
        Self {
            attempt: Some(attempt),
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

    /// Whether a dial to `addr` could work, and why: the hints of `addr` it
    /// would use (empty when it finds the peer by id), or why it cannot
    /// reach the peer (no hint it dials, closed). Connectors report it
    /// ([`crate::ConnectorEvent::DialStarted`],
    /// [`crate::ConnectorEvent::BackendSkipped`]).
    ///
    /// The default goes by [`Backend::can_reach`] and gives every hint.
    ///
    /// # Errors
    ///
    /// * Why the backend cannot reach the peer, for people
    fn reachability(&self, addr: &PeerAddr) -> Result<Vec<AddrHint>, String> {
        if self.can_reach(addr) {
            Ok(addr.hints.clone())
        } else {
            Err(unreachable_reason(addr))
        }
    }

    /// What happens to it (relays, dials, incoming connections), with a
    /// bounded history; `None` when it records nothing. Connectors forward
    /// these events as [`crate::ConnectorEvent::Backend`].
    fn observer(&self) -> Option<Observer<EndpointEvent>> {
        None
    }

    /// Everything about it now. The default gives its name, hints and its
    /// observer's history.
    fn report(&self) -> BackendReport {
        BackendReport {
            name: self.name().to_string(),
            hints: self.local_hints(),
            relays: Vec::new(),
            details: Details::new(),
            history: self
                .observer()
                .map_or_default(|observer| observer.history()),
        }
    }

    /// Dial `addr` for `protocol`, with `limits` for the connection (unset
    /// ones keep the backend's own). A [`Channel::Session`] must already have
    /// proven `addr.id` and agreed on `protocol`; a [`Channel::Pipe`] has
    /// done neither yet (the connector applies `limits` to the session it
    /// runs over the pipe). `context` says which connector attempt the dial
    /// is for; a backend that records dials records it with them (see
    /// [`DialContext::attempt`]).
    ///
    /// # Errors
    ///
    /// * [`ConnectError`] when the backend cannot reach the peer
    async fn dial(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
        context: &DialContext,
    ) -> Result<Channel, ConnectError>;

    /// The next inbound channel; `None` once the backend is closed.
    ///
    /// A backend must not hold this up for one peer: work that may stall on
    /// the peer (a QUIC handshake, say) runs concurrently, bounded, and with
    /// a timeout, so one silent peer cannot keep others out. (A pipe's
    /// handshake is the connector's, which runs each concurrently.)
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

/// Why a backend that dials none of `addr`'s hints cannot reach it.
#[must_use]
pub fn unreachable_reason(addr: &PeerAddr) -> String {
    if addr.hints.is_empty() {
        format!(
            "no hints for {} and no way to look it up",
            addr.id.fmt_short()
        )
    } else {
        let hints: Vec<String> = addr.hints.iter().map(ToString::to_string).collect();
        format!(
            "dials none of the hints for {} ({}) and cannot look it up",
            addr.id.fmt_short(),
            hints.join(", ")
        )
    }
}
