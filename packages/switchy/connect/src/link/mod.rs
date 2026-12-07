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
//! have finished them, or for at most [`RoutePolicy::drain`].
//!
//! When the current route fails, the link moves to the best remaining one at
//! once; with none left it redials (backing off from
//! [`RECONNECT_BACKOFF_MIN`] to [`RECONNECT_BACKOFF_MAX`]), and closes only
//! when nothing comes back within [`RECONNECT_WINDOW`]. Backends that could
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
use std::sync::{Arc, Mutex, PoisonError};

use switchy_async::task::{JoinHandle, spawn};
use switchy_async::time::timeout;
use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, DatagramError, PeerAddr, PeerId, RouteInfo, SecretKey,
};

pub use self::core::{
    HANDSHAKE_TIMEOUT, LINK_LOST, MAX_ROUTES, RECONNECT_BACKOFF_MAX, RECONNECT_BACKOFF_MIN,
    RECONNECT_WINDOW, REDIAL_INTERVAL, ROUTE_RETIRED,
};
pub use self::meter::{
    MAX_THROTTLE_HOLD, PLATEAU_BAND, PLATEAU_INTERVALS, RTT_RISE, THROTTLE_HOLD,
};

use self::core::{Dialer, Joined, LinkInner, dial_channel, error_rank};
use self::queue::Queue;
use self::registry::Registry;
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
        let protocols = Arc::new(protocols);
        let mut tasks = Vec::with_capacity(backends.len());
        for backend in &backends {
            if let Err(error) = backend.set_protocols(&protocols) {
                log::warn!("{}: setting protocols failed: {error}", backend.name());
            }
            let backend = backend.clone();
            let registry = registry.clone();
            let (secret, policy, protocols) = (secret.clone(), policy.clone(), protocols.clone());
            tasks.push(spawn(async move {
                while let Some(channel) = backend.accept().await {
                    if registry.is_closed() {
                        break;
                    }
                    let (backend, registry) = (backend.clone(), registry.clone());
                    let (secret, policy, protocols) =
                        (secret.clone(), policy.clone(), protocols.clone());
                    spawn(async move {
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
                backends,
                registry,
                tasks: Mutex::new(tasks),
            }),
        }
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

    /// A link to `addr` for `protocol`, over the best route found first.
    ///
    /// # Errors
    ///
    /// * [`ConnectError`] when no backend reaches the peer (the error of the
    ///   most promising attempt)
    pub async fn connect(&self, addr: &PeerAddr, protocol: &[u8]) -> Result<Link, ConnectError> {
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
        let mut id: LinkId = [0; 16];
        switchy_random::rng().fill(&mut id[..]);
        let dialer = Arc::new(Dialer::new(
            addr.clone(),
            self.inner.secret.clone(),
            self.inner.backends.clone(),
        ));
        let inner = LinkInner::new(
            id,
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

/// Accept one inbound channel: upgrade a pipe, read the link hello, and
/// join the link it names (or start one).
async fn accept_channel(
    channel: Channel,
    backend: &Arc<dyn Backend>,
    registry: &Arc<Registry>,
    secret: &SecretKey,
    protocols: &[Vec<u8>],
    policy: &RoutePolicy,
) -> Result<(), ConnectError> {
    let session: Arc<dyn Session> = match channel {
        Channel::Session(session) => Arc::from(session),
        Channel::Pipe {
            pipe,
            security,
            route,
        } => Arc::from(crate::upgrade::accept(pipe, security, route, secret, protocols).await?),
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
    let key = (session.peer(), session.protocol(), link, false);
    let found = registry.get_or_create(&key, || {
        may_create.then(|| {
            LinkInner::new(
                link,
                key.0,
                key.1.clone(),
                policy.clone(),
                None,
                Arc::downgrade(registry),
            )
        })
    });
    let Some((inner, created)) = found else {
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

    /// Open a bidirectional stream on the current route. While the link has
    /// no route (it is re-establishing one), this waits for one.
    ///
    /// # Errors
    ///
    /// * The link closed
    pub async fn open_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        self.inner.open_bi().await
    }

    /// The next stream the peer opened, on any of the link's routes.
    ///
    /// # Errors
    ///
    /// * The link closed
    pub async fn accept_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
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
