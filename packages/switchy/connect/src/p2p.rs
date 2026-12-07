//! Any `switchy_p2p` endpoint as a [`Backend`].
//!
//! Peer-to-peer endpoints authenticate peers and multiplex streams
//! themselves, so every channel a [`P2pBackend`] produces is a
//! [`Channel::Session`] passing the endpoint's connection through.

use std::collections::BTreeSet;
use std::io;

use async_trait::async_trait;
use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, Connection, DatagramError, Endpoint, Incoming, PeerAddr,
    PeerId, RouteInfo, TransportLimits,
};

use crate::backend::{Backend, BoxRecvStream, BoxSendStream, Channel, Session};

/// The name a [`P2pBackend`] has unless given another.
pub const DEFAULT_NAME: &str = "p2p";

/// A `switchy_p2p` endpoint as a [`Backend`].
pub struct P2pBackend<E: Endpoint> {
    endpoint: E,
    name: String,
    lookup: bool,
    limits: TransportLimits,
}

impl<E: Endpoint> std::fmt::Debug for P2pBackend<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("P2pBackend")
            .field("name", &self.name)
            .field("id", &self.endpoint.id())
            .field("lookup", &self.lookup)
            .finish_non_exhaustive()
    }
}

impl<E: Endpoint> P2pBackend<E> {
    /// `endpoint` as a backend named [`DEFAULT_NAME`], which reaches only
    /// peers whose address has a hint of a kind the endpoint itself
    /// advertises (direct sockets, relays, or the same `Other` scheme).
    #[must_use]
    pub fn new(endpoint: E) -> Self {
        Self {
            endpoint,
            name: DEFAULT_NAME.to_string(),
            lookup: false,
            limits: TransportLimits::default(),
        }
    }

    /// This backend named `name`.
    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Whether the endpoint can look peers up by id alone (address
    /// discovery), so any address is worth a dial.
    #[must_use]
    pub const fn with_lookup(mut self, lookup: bool) -> Self {
        self.lookup = lookup;
        self
    }

    /// Limits for the connections it dials.
    #[must_use]
    pub const fn with_limits(mut self, limits: TransportLimits) -> Self {
        self.limits = limits;
        self
    }

    /// The endpoint.
    #[must_use]
    pub const fn endpoint(&self) -> &E {
        &self.endpoint
    }
}

/// What makes two hints the same kind: the variant, and for `Other` hints
/// the scheme.
const fn hint_kind(hint: &AddrHint) -> (u8, Option<&str>) {
    match hint {
        AddrHint::Direct(_) => (0, None),
        AddrHint::Relay(_) => (1, None),
        AddrHint::Other { scheme, .. } => (2, Some(scheme.as_str())),
        _ => (3, None),
    }
}

#[async_trait]
impl<E: Endpoint> Backend for P2pBackend<E> {
    fn name(&self) -> &str {
        &self.name
    }

    fn can_reach(&self, addr: &PeerAddr) -> bool {
        if self.endpoint.is_closed() {
            return false;
        }
        if self.lookup {
            return true;
        }
        let own = self.endpoint.addr();
        let kinds: BTreeSet<_> = own.hints.iter().map(hint_kind).collect();
        addr.hints
            .iter()
            .any(|hint| kinds.contains(&hint_kind(hint)))
    }

    fn local_hints(&self) -> Vec<AddrHint> {
        self.endpoint.addr().hints
    }

    async fn dial(&self, addr: &PeerAddr, protocol: &[u8]) -> Result<Channel, ConnectError> {
        let connection = self.endpoint.connect(addr, protocol, &self.limits).await?;
        Ok(Channel::Session(Box::new(P2pSession(connection))))
    }

    async fn accept(&self) -> Option<Channel> {
        loop {
            let incoming = self.endpoint.accept().await?;
            match incoming.accept().await {
                Ok(connection) => return Some(Channel::Session(Box::new(P2pSession(connection)))),
                Err(error) => {
                    log::debug!("{}: incoming connection failed: {error}", self.name);
                }
            }
        }
    }

    fn set_protocols(&self, protocols: &[Vec<u8>]) -> io::Result<()> {
        self.endpoint.set_protocols(protocols.to_vec())
    }

    async fn close(&self) {
        self.endpoint.close().await;
    }
}

/// A `switchy_p2p` connection as a [`Session`].
#[derive(Clone)]
pub struct P2pSession<C: Connection>(pub C);

#[async_trait]
impl<C: Connection> Session for P2pSession<C> {
    fn peer(&self) -> PeerId {
        self.0.remote_id()
    }

    fn protocol(&self) -> Vec<u8> {
        self.0.protocol()
    }

    fn routes(&self) -> Vec<RouteInfo> {
        self.0.routes()
    }

    async fn open_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        let (send, recv) = self.0.open_bi().await?;
        Ok((Box::pin(send), Box::pin(recv)))
    }

    async fn accept_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        let (send, recv) = self.0.accept_bi().await?;
        Ok((Box::pin(send), Box::pin(recv)))
    }

    fn max_datagram_size(&self) -> Option<usize> {
        self.0.max_datagram_size()
    }

    fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        self.0.send_datagram(data)
    }

    async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        self.0.read_datagram().await
    }

    fn close(&self, code: u64, reason: &[u8]) {
        self.0.close(code, reason);
    }

    fn close_reason(&self) -> Option<CloseReason> {
        self.0.close_reason()
    }

    async fn closed(&self) -> CloseReason {
        self.0.closed().await
    }
}
