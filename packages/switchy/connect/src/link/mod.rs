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
//!
//! # Routes over time
//!
//! [`Connector::connect`] dials every backend that could reach the peer at
//! once and returns the link as soon as the first channel is up; channels
//! that come up later join it as standby routes (at most one per backend,
//! and at most [`MAX_ROUTES`] in all). Every [`RoutePolicy::interval`] the
//! dialing side measures its routes (see the `meter` notes on
//! [`PLATEAU_INTERVALS`] for how throttling is detected), scores them, and
//! moves to a candidate that has beaten the current route by
//! [`RoutePolicy::min_improvement`] for [`RoutePolicy::settle`]. The old
//! route drains: it carries the streams already open on it until both sides
//! have finished them, or for at most [`RoutePolicy::drain`] (when set).
//!
//! # Streams and routes
//!
//! A stream stays on the route it opened on: a link survives losing a route,
//! but the streams on that route do not (they fail as the route's session
//! closes). A switch is announced as [`LinkEvent::Switched`] and then
//! [`LinkEvent::RouteDraining`] for the old route; a consumer with
//! long-lived streams finds which route each is on from
//! [`Link::open_bi_routed`] / [`Link::accept_bi_routed`] and reopens them on
//! the new route when it sees that event (or [`LinkEvent::RouteClosed`]).
//!
//! # Protocols on the wire
//!
//! On backends that negotiate protocols themselves (QUIC ALPNs), a link's
//! channels name the protocol [`link_protocol`] makes, so a peer without links
//! refuses them as an unknown protocol and one endpoint can also serve raw
//! connections for other protocols ([`Connector::set_raw_protocols`],
//! [`Connector::accept_raw`]).
//!
//! When the current route fails, the link moves to the best remaining one at
//! once; with none left it redials (backing off from
//! [`RECONNECT_BACKOFF_MIN`] to [`RECONNECT_BACKOFF_MAX`]), and closes only
//! when nothing comes back within [`RoutePolicy::reconnect_window`]. Backends that could
//! reach the peer but have no route are redialed every [`REDIAL_INTERVAL`],
//! so a better way that becomes available is found.
//!
//! The dialing side leads: it decides switches and retirements and tells
//! the accepting side over each channel's control stream, so both send new
//! streams the same way and agree on when a drained route may close.
//! [`ROUTE_RETIRED`] and [`LINK_LOST`] are reserved close codes; any other
//! code a peer closes a channel with closes the link.

mod core;
mod meter;
pub(crate) mod queue;
mod registry;
mod stream;
mod wire;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use switchy_async::task::{JoinHandle, spawn};
use switchy_async::time::timeout;
use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, DatagramError, PeerAddr, PeerId, RouteInfo, SecretKey,
    TransportLimits,
};

pub use self::core::{
    HANDSHAKE_TIMEOUT, LINK_LOST, LINK_PROTOCOL_PREFIX, MAX_ROUTES, RECONNECT_BACKOFF_MAX,
    RECONNECT_BACKOFF_MIN, RECONNECT_WINDOW, REDIAL_INTERVAL, ROUTE_RETIRED, link_protocol,
};
pub use self::meter::{
    MAX_THROTTLE_HOLD, PLATEAU_BAND, PLATEAU_INTERVALS, RTT_RISE, THROTTLE_HOLD,
};
pub use self::registry::{MAX_PENDING_LINKS, MAX_PENDING_RAW};

use self::core::{Dialer, Joined, LinkInner, dial_channel, error_rank};
use self::queue::Queue;
use self::registry::Registry;

/// The most inbound channels one backend may have in their handshakes at
/// once.
///
/// Past it new ones (a pipe's upgrade, a link hello) are closed at once, so
/// peers that open channels and go silent cannot exhaust tasks or
/// descriptors.
pub const MAX_PENDING_CHANNELS: usize = 64;

/// The protocols a connector accepts: for links, and raw.
#[derive(Debug, Default)]
struct Protocols {
    link: Vec<Vec<u8>>,
    raw: Vec<Vec<u8>>,
}

impl Protocols {
    /// What backends that negotiate protocols accept: every link protocol
    /// (prefixed) and every raw one.
    fn wire(&self) -> Vec<Vec<u8>> {
        self.link
            .iter()
            .map(|protocol| link_protocol(protocol))
            .chain(self.raw.iter().cloned())
            .collect()
    }
}

fn read(protocols: &RwLock<Protocols>) -> std::sync::RwLockReadGuard<'_, Protocols> {
    protocols.read().unwrap_or_else(PoisonError::into_inner)
}

/// Counts a backend's inbound channels in their handshakes.
struct PendingGuard(Arc<AtomicUsize>);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
use self::wire::{AckStatus, Control, LinkId, VERSION};
use crate::backend::{Backend, BoxRecvStream, BoxSendStream, Channel, Session};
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

struct ConnectorInner {
    secret: SecretKey,
    policy: RoutePolicy,
    protocols: Arc<RwLock<Protocols>>,
    backends: Vec<Arc<dyn Backend>>,
    registry: Arc<Registry>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for ConnectorInner {
    fn drop(&mut self) {
        for task in self
            .tasks
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
    }
}

/// This host's identity on every backend it has.
#[derive(Clone)]
pub struct Connector {
    inner: Arc<ConnectorInner>,
}

impl std::fmt::Debug for Connector {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Connector")
            .field("id", &self.id())
            .field(
                "backends",
                &self
                    .inner
                    .backends
                    .iter()
                    .map(|backend| backend.name().to_string())
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl Connector {
    /// A connector over `backends`, which it starts accepting on (so it must
    /// be made inside a `switchy_async` runtime).
    #[must_use]
    pub fn new(config: ConnectorConfig, backends: Vec<Arc<dyn Backend>>) -> Self {
        let ConnectorConfig {
            secret,
            protocols,
            policy,
        } = config;
        let registry = Arc::new(Registry::new());
        let protocols = Arc::new(RwLock::new(Protocols {
            link: protocols,
            raw: Vec::new(),
        }));
        let wire = read(&protocols).wire();
        let mut tasks = Vec::with_capacity(backends.len());
        for backend in &backends {
            if let Err(error) = backend.set_protocols(&wire) {
                log::warn!("{}: setting protocols failed: {error}", backend.name());
            }
            let backend = backend.clone();
            let registry = registry.clone();
            let (secret, policy, protocols) = (secret.clone(), policy.clone(), protocols.clone());
            let pending = Arc::new(AtomicUsize::new(0));
            tasks.push(spawn(async move {
                while let Some(channel) = backend.accept().await {
                    if registry.is_closed() {
                        break;
                    }
                    if pending.load(Ordering::Acquire) >= MAX_PENDING_CHANNELS {
                        log::debug!(
                            "{}: {MAX_PENDING_CHANNELS} inbound channels in their handshakes; closing another",
                            backend.name()
                        );
                        if let Channel::Session(session) = &channel {
                            session.close(ROUTE_RETIRED, b"busy");
                        }
                        continue;
                    }
                    pending.fetch_add(1, Ordering::AcqRel);
                    let guard = PendingGuard(pending.clone());
                    let (backend, registry) = (backend.clone(), registry.clone());
                    let (secret, policy, protocols) =
                        (secret.clone(), policy.clone(), protocols.clone());
                    spawn(async move {
                        let _guard = guard;
                        if let Err(error) = accept_channel(
                            channel, &backend, &registry, &secret, &protocols, &policy,
                        )
                        .await
                        {
                            log::debug!("{}: inbound channel failed: {error}", backend.name());
                        }
                    });
                }
            }));
        }
        Self {
            inner: Arc::new(ConnectorInner {
                secret,
                policy,
                protocols,
                backends,
                registry,
                tasks: Mutex::new(tasks),
            }),
        }
    }

    /// The protocols links are accepted for.
    #[must_use]
    pub fn protocols(&self) -> Vec<Vec<u8>> {
        read(&self.inner.protocols).link.clone()
    }

    /// Replace the protocols links are accepted for (on every backend, and
    /// for pipe upgrades from now on). Links already up are not affected.
    pub fn set_protocols(&self, protocols: Vec<Vec<u8>>) {
        self.inner
            .protocols
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .link = protocols;
        self.update_backends();
    }

    /// Replace the raw protocols: protocols accepted on backends that
    /// negotiate protocols themselves (QUIC ALPNs) whose connections are not
    /// links but handed over as they are, from [`Self::accept_raw`] (old
    /// peers that dial the endpoint directly, say). Pipe backends carry
    /// links only.
    pub fn set_raw_protocols(&self, protocols: Vec<Vec<u8>>) {
        self.inner
            .protocols
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .raw = protocols;
        self.update_backends();
    }

    fn update_backends(&self) {
        let wire = read(&self.inner.protocols).wire();
        for backend in &self.inner.backends {
            if let Err(error) = backend.set_protocols(&wire) {
                log::warn!("{}: setting protocols failed: {error}", backend.name());
            }
        }
    }

    /// The next raw session a peer opened for one of the raw protocols
    /// ([`Self::set_raw_protocols`]); `None` once the connector is closed.
    /// At most [`MAX_PENDING_RAW`] wait; more are closed at once.
    pub async fn accept_raw(&self) -> Option<Box<dyn Session>> {
        self.inner.registry.raw.pop().await
    }

    /// This host's identity.
    #[must_use]
    pub fn id(&self) -> PeerId {
        self.inner.secret.public()
    }

    /// This host's address: its id and every backend's hints.
    #[must_use]
    pub fn addr(&self) -> PeerAddr {
        let mut seen = BTreeSet::new();
        let hints: Vec<AddrHint> = self
            .inner
            .backends
            .iter()
            .flat_map(|backend| backend.local_hints())
            .filter(|hint| seen.insert(hint.clone()))
            .collect();
        PeerAddr {
            id: self.id(),
            hints,
        }
    }

    /// A link to `addr` for `protocol`, over the best route found first,
    /// with the backends' own limits.
    ///
    /// # Errors
    ///
    /// * See [`Self::connect_with`]
    pub async fn connect(&self, addr: &PeerAddr, protocol: &[u8]) -> Result<Link, ConnectError> {
        self.connect_with(addr, protocol, &TransportLimits::default())
            .await
    }

    /// A link to `addr` for `protocol`, over the best route found first,
    /// its channels (the first and every later one) dialed with `limits`.
    ///
    /// # Errors
    ///
    /// * [`ConnectError`] when no backend reaches the peer (the error of the
    ///   most promising attempt)
    pub async fn connect_with(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
    ) -> Result<Link, ConnectError> {
        let registry = &self.inner.registry;
        if registry.is_closed() {
            return Err(ConnectError::dial("the connector is closed"));
        }
        let reachable: Vec<Arc<dyn Backend>> = self
            .inner
            .backends
            .iter()
            .filter(|backend| backend.can_reach(addr))
            .cloned()
            .collect();
        if reachable.is_empty() {
            return Err(ConnectError::dial(format!(
                "no backend can reach {}",
                addr.id.fmt_short()
            )));
        }
        // Peers see link ids: they come from secure bytes, never from the
        // general-purpose generator (whose state its outputs would reveal).
        let mut id: LinkId = [0; 16];
        switchy_random::secure_fill_bytes(&mut id)
            .map_err(|error| ConnectError::dial(format!("no randomness for a link id: {error}")))?;
        let dialer = Arc::new(Dialer::new(
            addr.clone(),
            self.inner.secret.clone(),
            self.inner.backends.clone(),
            *limits,
        ));
        let inner = LinkInner::new(
            id,
            registry.next_stable_id(),
            addr.id,
            protocol.to_vec(),
            self.inner.policy.clone(),
            Some(dialer.clone()),
            Arc::downgrade(registry),
        );
        registry.insert(&inner);

        // Every dial runs to the end in the background; the first channel
        // up makes the link, later ones join it as standby routes.
        let results = Arc::new(Queue::new(None));
        for backend in &reachable {
            let (backend, dialer, results, weak, protocol) = (
                backend.clone(),
                dialer.clone(),
                results.clone(),
                Arc::downgrade(&inner),
                protocol.to_vec(),
            );
            spawn(async move {
                let result = dial_channel(&dialer, &backend, id, &protocol, true).await;
                let result = match (result, weak.upgrade()) {
                    (Ok(joined), Some(inner)) => {
                        let added = inner.add_route(joined);
                        if added {
                            Ok(())
                        } else {
                            Err(ConnectError::dial("the link closed"))
                        }
                    }
                    (Ok(joined), None) => {
                        joined.session.close(ROUTE_RETIRED, b"link closed");
                        Ok(())
                    }
                    (Err(error), _) => {
                        log::debug!("{}: dial failed: {error}", backend.name());
                        Err(error)
                    }
                };
                results.push(result);
            });
        }
        let mut best: Option<ConnectError> = None;
        for _ in 0..reachable.len() {
            match results.pop().await {
                Some(Ok(())) => return Ok(Link { inner }),
                Some(Err(error)) => {
                    if best
                        .as_ref()
                        .is_none_or(|best| error_rank(&error) > error_rank(best))
                    {
                        best = Some(error);
                    }
                }
                None => break,
            }
        }
        inner.close(CloseReason::LocallyClosed, ROUTE_RETIRED, b"connect failed");
        Err(best.unwrap_or_else(|| ConnectError::dial("no backend reached the peer")))
    }

    /// The next new link a peer opened; `None` once the connector is closed.
    pub async fn accept(&self) -> Option<Link> {
        self.inner.registry.incoming.pop().await
    }

    /// Close every link and backend.
    pub async fn close(&self) {
        self.inner.registry.close();
        let tasks: Vec<JoinHandle<()>> = self
            .inner
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect();
        for task in tasks {
            task.abort();
        }
        for backend in &self.inner.backends {
            backend.close().await;
        }
    }
}

/// What an accepted channel's hello said, with its control stream.
struct Hello {
    send: BoxSendStream,
    recv: BoxRecvStream,
    version: u8,
    link: LinkId,
    generation: u32,
    may_create: bool,
}

/// Accept a channel's control stream and read its hello, closing the
/// channel when that fails.
async fn read_hello(session: &Arc<dyn Session>) -> Result<Hello, ConnectError> {
    let handshake = async {
        let (mut send, mut recv) = session.accept_bi().await.map_err(|reason| {
            ConnectError::handshake(format!("link handshake: {reason}"), Some(reason))
        })?;
        match Control::read(&mut recv).await {
            Ok(Some(Control::Hello {
                version,
                link,
                generation,
                may_create,
            })) => Ok(Hello {
                send,
                recv,
                version,
                link,
                generation,
                may_create,
            }),
            Ok(_) => {
                let _ = send.reset(0);
                Err(ConnectError::handshake("link handshake: no hello", None))
            }
            Err(error) => Err(ConnectError::handshake(
                format!("link handshake: {error}"),
                None,
            )),
        }
    };
    match timeout(HANDSHAKE_TIMEOUT, handshake).await {
        Ok(Ok(hello)) => Ok(hello),
        Ok(Err(error)) => {
            session.close(ROUTE_RETIRED, b"link handshake failed");
            Err(error)
        }
        Err(_) => {
            session.close(ROUTE_RETIRED, b"link handshake timed out");
            Err(ConnectError::handshake(
                "link handshake timed out",
                Some(CloseReason::TimedOut),
            ))
        }
    }
}

/// The session of an inbound channel and the link protocol it is for:
/// a pipe upgraded; `None` for a raw session, handed to
/// [`Connector::accept_raw`].
async fn channel_session(
    channel: Channel,
    registry: &Arc<Registry>,
    secret: &SecretKey,
    protocols: &RwLock<Protocols>,
) -> Result<Option<(Arc<dyn Session>, Vec<u8>)>, ConnectError> {
    match channel {
        Channel::Session(session) => {
            let wire = session.protocol();
            if let Some(protocol) = wire.strip_prefix(LINK_PROTOCOL_PREFIX) {
                let protocol = protocol.to_vec();
                Ok(Some((Arc::from(session), protocol)))
            } else if read(protocols).raw.contains(&wire) {
                if let Err(session) = registry.raw.try_push(session, MAX_PENDING_RAW) {
                    session.close(0, b"busy");
                    return Err(ConnectError::handshake(
                        "too many raw sessions waiting to be accepted",
                        None,
                    ));
                }
                Ok(None)
            } else {
                session.close(0, b"protocol not accepted");
                Err(ConnectError::handshake(
                    format!(
                        "a channel for protocol {:?}, which is not accepted",
                        String::from_utf8_lossy(&wire)
                    ),
                    None,
                ))
            }
        }
        Channel::Pipe {
            pipe,
            security,
            route,
        } => {
            let accepted = read(protocols).link.clone();
            let session = crate::upgrade::accept(pipe, security, route, secret, &accepted).await?;
            let protocol = session.protocol();
            Ok(Some((Arc::from(session), protocol)))
        }
    }
}

/// Accept one inbound channel: hand a raw one over, upgrade a pipe, read
/// the link hello, and join the link it names (or start one).
async fn accept_channel(
    channel: Channel,
    backend: &Arc<dyn Backend>,
    registry: &Arc<Registry>,
    secret: &SecretKey,
    protocols: &RwLock<Protocols>,
    policy: &RoutePolicy,
) -> Result<(), ConnectError> {
    let Some((session, protocol)) = channel_session(channel, registry, secret, protocols).await?
    else {
        return Ok(());
    };
    let Hello {
        mut send,
        recv,
        version,
        link,
        generation,
        may_create,
    } = read_hello(&session).await?;
    let refuse = |status: AckStatus, mut send: BoxSendStream, session: Arc<dyn Session>| async move {
        let _ = Control::Ack(status).write(&mut send).await;
        session.close(ROUTE_RETIRED, b"link refused");
    };
    if version != VERSION {
        refuse(AckStatus::UnsupportedVersion, send, session).await;
        return Err(ConnectError::handshake(
            format!("peer speaks link version {version}"),
            Some(CloseReason::VersionMismatch),
        ));
    }
    let key = (session.peer(), protocol, link, false);
    let mut busy = false;
    let found = registry.get_or_create(&key, || {
        if !may_create {
            return None;
        }
        if registry.incoming.len() >= MAX_PENDING_LINKS {
            busy = true;
            return None;
        }
        Some(LinkInner::new(
            link,
            registry.next_stable_id(),
            key.0,
            key.1.clone(),
            policy.clone(),
            None,
            Arc::downgrade(registry),
        ))
    });
    let Some((inner, created)) = found else {
        if busy {
            refuse(AckStatus::Busy, send, session).await;
            return Err(ConnectError::handshake(
                format!("{MAX_PENDING_LINKS} new links are waiting to be accepted"),
                None,
            ));
        }
        refuse(AckStatus::UnknownLink, send, session).await;
        return Err(ConnectError::handshake(
            "a channel for an unknown link",
            None,
        ));
    };
    if let Err(error) = Control::Ack(AckStatus::Accepted).write(&mut send).await {
        session.close(ROUTE_RETIRED, b"link handshake failed");
        if created {
            inner.close(
                CloseReason::LocallyClosed,
                ROUTE_RETIRED,
                b"link handshake failed",
            );
        }
        return Err(ConnectError::handshake(
            format!("link handshake: {error}"),
            None,
        ));
    }
    inner.add_route(Joined {
        backend: backend.name().to_string(),
        session,
        generation,
        control: (send, recv),
    });
    if created {
        registry.incoming.push(Link { inner });
    }
    Ok(())
}

/// A route a link has, as reported by [`Link::routes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkRoute {
    /// Its id within the link (streams report the route they are on by it:
    /// [`Link::open_bi_routed`], [`Link::accept_bi_routed`]).
    pub id: u32,
    /// The backend that provides it.
    pub backend: String,
    /// The backend's report of it: the path it sends on, else a direct one,
    /// else its first.
    pub route: RouteInfo,
    /// Every path the backend reports for it (an iroh connection's direct
    /// and relayed paths, say), with their measurements.
    pub paths: Vec<RouteInfo>,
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
// Events are queued a few at a time; boxing the routes they carry would cost
// every reader a pointer chase for no saving worth having.
#[allow(clippy::large_enum_variant)]
pub enum LinkEvent {
    /// New streams now go over `to` (it was `from`, if any).
    Switched {
        /// The previous route.
        from: Option<LinkRoute>,
        /// The new one.
        to: LinkRoute,
    },
    /// A route was replaced: new streams no longer go to it, and it closes
    /// once the streams open on it finish (or [`RoutePolicy::drain`] runs
    /// out). Consumers with long-lived streams on it reopen them now.
    RouteDraining {
        /// The route.
        route: LinkRoute,
    },
    /// A route failed or finished draining and is gone, with any stream
    /// still open on it.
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

/// One logical connection to a peer. Clones share it; dropping the last
/// clone closes it.
#[derive(Clone)]
pub struct Link {
    inner: Arc<LinkInner>,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Link")
            .field("peer", &self.inner.peer)
            .field("protocol", &String::from_utf8_lossy(&self.inner.protocol))
            .field("dialer", &self.inner.is_dialer())
            .finish_non_exhaustive()
    }
}

impl Link {
    /// The peer.
    #[must_use]
    pub fn peer(&self) -> PeerId {
        self.inner.peer
    }

    /// The protocol.
    #[must_use]
    pub fn protocol(&self) -> Vec<u8> {
        self.inner.protocol.clone()
    }

    /// Its routes, current first.
    #[must_use]
    pub fn routes(&self) -> Vec<LinkRoute> {
        self.inner.routes()
    }

    /// An id for this link, unique within its connector.
    #[must_use]
    pub fn stable_id(&self) -> u64 {
        self.inner.stable_id
    }

    /// Why the link closed, once it has.
    #[must_use]
    pub fn close_reason(&self) -> Option<CloseReason> {
        self.inner.close_reason()
    }

    /// Open a bidirectional stream on the current route. While the link has
    /// no route (it is re-establishing one), this waits for one.
    ///
    /// # Errors
    ///
    /// * The link closed
    pub async fn open_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        let (_, send, recv) = self.inner.open_bi().await?;
        Ok((send, recv))
    }

    /// [`Self::open_bi`], with the id of the route the stream is on (see
    /// [`LinkRoute::id`]).
    ///
    /// # Errors
    ///
    /// * The link closed
    pub async fn open_bi_routed(&self) -> Result<(u32, BoxSendStream, BoxRecvStream), CloseReason> {
        self.inner.open_bi().await
    }

    /// The next stream the peer opened, on any of the link's routes.
    ///
    /// # Errors
    ///
    /// * The link closed
    pub async fn accept_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        let (_, send, recv) = self.inner.accept_bi().await?;
        Ok((send, recv))
    }

    /// [`Self::accept_bi`], with the id of the route the stream is on (see
    /// [`LinkRoute::id`]).
    ///
    /// # Errors
    ///
    /// * The link closed
    pub async fn accept_bi_routed(
        &self,
    ) -> Result<(u32, BoxSendStream, BoxRecvStream), CloseReason> {
        self.inner.accept_bi().await
    }

    /// The largest datagram the current route carries.
    #[must_use]
    pub fn max_datagram_size(&self) -> Option<usize> {
        self.inner.max_datagram_size()
    }

    /// Send a datagram on the current route. While the link has no route it
    /// is dropped, as an unreliable datagram may be.
    ///
    /// # Errors
    ///
    /// * See [`switchy_p2p::Connection::send_datagram`]
    pub fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        self.inner.send_datagram(data)
    }

    /// The next datagram, from any route.
    ///
    /// # Errors
    ///
    /// * See [`switchy_p2p::Connection::read_datagram`]
    pub async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        self.inner.read_datagram().await
    }

    /// The next thing that happens to the link.
    ///
    /// # Errors
    ///
    /// * The link closed and every event was already read
    pub async fn next_event(&self) -> Result<LinkEvent, CloseReason> {
        self.inner.next_event().await
    }

    /// Close the link and all its routes.
    pub fn close(&self, code: u64, reason: &[u8]) {
        self.inner.close(CloseReason::LocallyClosed, code, reason);
    }

    /// Wait until the link closes.
    pub async fn closed(&self) -> CloseReason {
        self.inner.closed().await
    }
}
