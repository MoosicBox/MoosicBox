//! Links: one logical connection to a host, over whichever route is best.
//!
//! A [`Connector`] holds this host's identity and its [`Backend`]s. Its
//! [`Connector::connect`] returns a [`Link`] to a peer: streams opened on the
//! link go over its current route, and the link keeps looking for better
//! ones as its [`RoutePolicy`] says. When it moves, it moves make-before-break:
//! the new route is established first, new streams go to it, and streams
//! already open finish on the old one (until [`RoutePolicy::drain`]), so
//! callers never see a switch except as a [`LinkEvent`].
//!
//! Both sides see the same link: each channel starts with a link handshake
//! naming the link, so the accepting side adds a second channel to the link
//! it already has instead of reporting a new one from [`Connector::accept`].

use std::sync::Arc;

use switchy_p2p::{
    CloseReason, ConnectError, DatagramError, PeerAddr, PeerId, RouteInfo, SecretKey,
};

use crate::backend::{Backend, BoxRecvStream, BoxSendStream};
use crate::policy::RoutePolicy;

/// What a connector needs.
#[derive(Clone, Debug)]
pub struct ConnectorConfig {
    /// This host's identity.
    pub secret: SecretKey,
    /// Protocols accepted from peers.
    pub protocols: Vec<Vec<u8>>,
    /// How links choose routes.
    pub policy: RoutePolicy,
}

/// This host's identity on every backend it has.
#[derive(Clone)]
pub struct Connector {
    _private: Arc<()>,
}

impl Connector {
    /// A connector over `backends`, which it starts accepting on.
    #[must_use]
    pub fn new(config: ConnectorConfig, backends: Vec<Arc<dyn Backend>>) -> Self {
        let _ = (config, backends);
        todo!("switchy_connect: Connector::new")
    }

    /// This host's identity.
    #[must_use]
    pub fn id(&self) -> PeerId {
        todo!("switchy_connect: Connector::id")
    }

    /// This host's address: its id and every backend's hints.
    #[must_use]
    pub fn addr(&self) -> PeerAddr {
        todo!("switchy_connect: Connector::addr")
    }

    /// A link to `addr` for `protocol`, over the best route found first.
    ///
    /// # Errors
    ///
    /// * [`ConnectError`] when no backend reaches the peer (the error of the
    ///   most promising attempt)
    pub async fn connect(&self, addr: &PeerAddr, protocol: &[u8]) -> Result<Link, ConnectError> {
        let _ = (addr, protocol);
        todo!("switchy_connect: Connector::connect")
    }

    /// The next new link a peer opened; `None` once the connector is closed.
    pub async fn accept(&self) -> Option<Link> {
        todo!("switchy_connect: Connector::accept")
    }

    /// Close every link and backend.
    pub async fn close(&self) {
        todo!("switchy_connect: Connector::close")
    }
}

/// A route a link has, as reported by [`Link::routes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkRoute {
    /// The backend that provides it.
    pub backend: String,
    /// The backend's report of it.
    pub route: RouteInfo,
    /// Whether new streams go to it.
    pub current: bool,
    /// Whether it is draining (replaced, finishing its open streams).
    pub draining: bool,
    /// Sustained throughput measured on it, in bytes per second.
    pub throughput: Option<u64>,
    /// Whether throttling was detected on it.
    pub throttled: bool,
}

/// Something that happened to a link.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkEvent {
    /// New streams now go over `to` (it was `from`, if any).
    Switched {
        /// The previous route.
        from: Option<LinkRoute>,
        /// The new one.
        to: LinkRoute,
    },
    /// A route failed or finished draining and is gone.
    RouteClosed {
        /// The route.
        route: LinkRoute,
        /// Why.
        reason: CloseReason,
    },
    /// The link closed: no route is left and none could be re-established.
    Closed {
        /// Why.
        reason: CloseReason,
    },
}

/// One logical connection to a peer. Clones share it.
#[derive(Clone)]
pub struct Link {
    _private: Arc<()>,
}

impl Link {
    /// The peer.
    #[must_use]
    pub fn peer(&self) -> PeerId {
        todo!("switchy_connect: Link::peer")
    }

    /// The protocol.
    #[must_use]
    pub fn protocol(&self) -> Vec<u8> {
        todo!("switchy_connect: Link::protocol")
    }

    /// Its routes, current first.
    #[must_use]
    pub fn routes(&self) -> Vec<LinkRoute> {
        todo!("switchy_connect: Link::routes")
    }

    /// Open a bidirectional stream on the current route.
    ///
    /// # Errors
    ///
    /// * The link closed
    pub async fn open_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        todo!("switchy_connect: Link::open_bi")
    }

    /// The next stream the peer opened, on any of the link's routes.
    ///
    /// # Errors
    ///
    /// * The link closed
    pub async fn accept_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        todo!("switchy_connect: Link::accept_bi")
    }

    /// The largest datagram the current route carries.
    #[must_use]
    pub fn max_datagram_size(&self) -> Option<usize> {
        todo!("switchy_connect: Link::max_datagram_size")
    }

    /// Send a datagram on the current route.
    ///
    /// # Errors
    ///
    /// * See [`switchy_p2p::Connection::send_datagram`]
    pub fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        drop(data);
        todo!("switchy_connect: Link::send_datagram")
    }

    /// The next datagram, from any route.
    ///
    /// # Errors
    ///
    /// * See [`switchy_p2p::Connection::read_datagram`]
    pub async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        todo!("switchy_connect: Link::read_datagram")
    }

    /// The next thing that happens to the link.
    ///
    /// # Errors
    ///
    /// * The link closed and every event was already read
    pub async fn next_event(&self) -> Result<LinkEvent, CloseReason> {
        todo!("switchy_connect: Link::next_event")
    }

    /// Close the link and all its routes.
    pub fn close(&self, code: u64, reason: &[u8]) {
        let _ = (code, reason);
        todo!("switchy_connect: Link::close")
    }

    /// Wait until the link closes.
    pub async fn closed(&self) -> CloseReason {
        todo!("switchy_connect: Link::closed")
    }
}
