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
//! With the `resume` feature, `Link::open_resumable` does all of that for
//! a stream: it follows the link from route to route and resumes where it
//! got to (see `crate::resume`).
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
//! when nothing comes back within [`RoutePolicy::reconnect_window`], or the peer answers
//! that it no longer has the link (it was restarted, say). Backends that could
//! reach the peer but have no route are redialed every [`REDIAL_INTERVAL`],
//! so a better way that becomes available is found.
//!
//! The dialing side leads: it decides switches and retirements and tells
//! the accepting side over each channel's control stream, so both send new
//! streams the same way and agree on when a drained route may close. It
//! also tells it why: every decision it acts on, recorded on the accepting
//! side as [`LinkEvent::PeerDecided`] and [`LinkReport::peer_decision`];
//! and each side tells the other its evidence when it catches a route
//! throttling. Each channel's handshake names what its side sends and
//! understands, so a peer from before these is never sent them and both
//! work together as before.
//! [`ROUTE_RETIRED`] and [`LINK_LOST`] are reserved close codes; any other
//! code a peer closes a channel with closes the link.
//!
//! # Seeing what links do
//!
//! [`Connector::observer`] and [`Link::observer`] record everything (see
//! [`crate::observe`]): every connect and each backend's dial in it, inbound
//! channels, links opening and closing, every backend's own events; and per
//! link, routes joining, every route decision with each candidate's score by
//! criterion, switches and why, throttling and its evidence, and the paths
//! under each route changing (a hole punch). [`Connector::report`] and
//! [`Link::report`] snapshot it all, [`Connector::counters`] counts it.

pub(crate) mod core;
mod hub;
mod meter;
pub(crate) mod queue;
mod registry;
pub(crate) mod stream;
mod wire;

use std::collections::BTreeSet;
use switchy_thread::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use switchy_thread::sync::{Arc, Mutex, PoisonError, RwLock};

use switchy_async::task::{JoinHandle, spawn};
use switchy_async::time::timeout;
use switchy_async::util::CancellationToken;
use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, ConnectionEvent, DatagramError, IncomingAddr, Observer,
    PeerAddr, PeerId, RouteInfo, SecretKey, TransportLimits,
};

use self::core::{ANSWER_LINGER, LINK_REFUSED};
pub use self::core::{
    HANDSHAKE_TIMEOUT, LINK_LOST, LINK_PROTOCOL_PREFIX, MAX_ROUTES, PEER_DECISION_GAP,
    PEER_EVENT_BURST, RECONNECT_BACKOFF_MAX, RECONNECT_BACKOFF_MIN, RECONNECT_WINDOW,
    REDIAL_INTERVAL, ROUTE_RETIRED, link_protocol,
};
pub use self::meter::{
    MAX_PLATEAU_INTERVALS, MAX_THROTTLE_HOLD, MIN_QUEUE_DELAY, MIN_WAITING_RATE, PLATEAU_BAND,
    PLATEAU_INTERVALS, PLATEAU_SPAN, RTT_RISE, THROTTLE_HOLD, THROTTLE_HOLD_LIMIT,
};
#[cfg(all(test, feature = "tcp"))]
pub(crate) use self::meter::{is_plateau, is_queueing};
pub use self::registry::{MAX_PENDING_LINKS, MAX_PENDING_RAW};
pub use self::stream::HoldBack;

use self::core::{Dialer, Joined, LinkInner, dial_into, error_rank};
use self::hub::{Attempt, Hub};
use self::queue::Queue;
use self::registry::Registry;
use crate::observe::{
    ConnectorCounters, ConnectorEvent, ConnectorReport, LinkReport, RouteDecision, SwitchReason,
    ThrottleEvidence, ThrottleSource,
};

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

fn read(protocols: &RwLock<Protocols>) -> switchy_thread::sync::RwLockReadGuard<'_, Protocols> {
    protocols.read().unwrap_or_else(PoisonError::into_inner)
}

/// Counts a backend's inbound channels in their handshakes.
struct PendingGuard(Arc<AtomicUsize>);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
use self::wire::{AckStatus, CAPABILITIES, Control, LinkId, VERSION};
use crate::admission::{Admission, Admitted, PeerInfo};
use crate::backend::{Backend, BoxRecvStream, BoxSendStream, Channel, Session};
use crate::policy::RoutePolicy;

/// The connector's admission, shared with its accept loops.
type AdmissionSlot = Arc<RwLock<Option<Arc<dyn Admission>>>>;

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
    /// The capabilities its links name in their handshakes (all of them,
    /// except in tests that play a peer from before some).
    capabilities: Arc<AtomicU32>,
    protocols: Arc<RwLock<Protocols>>,
    admission: AdmissionSlot,
    backends: Vec<Arc<dyn Backend>>,
    registry: Arc<Registry>,
    hub: Arc<Hub>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// The tasks forwarding each backend's events, and what stops them.
    forwarders: Mutex<Vec<JoinHandle<()>>>,
    closing: CancellationToken,
}

impl Drop for ConnectorInner {
    fn drop(&mut self) {
        self.hub.close();
        for task in self
            .forwarders
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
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
    ///
    /// It admits every channel until [`Self::set_admission`]; to put even
    /// the first inbound channel to an admission, make it with
    /// [`Self::new_admitting`].
    #[must_use]
    pub fn new(config: ConnectorConfig, backends: Vec<Arc<dyn Backend>>) -> Self {
        Self::start(config, backends, None)
    }

    /// [`Self::new`], putting every inbound channel to `admission` from the
    /// start: it is in place before the connector accepts anything, so no
    /// channel slips in unchecked.
    #[must_use]
    pub fn new_admitting(
        config: ConnectorConfig,
        backends: Vec<Arc<dyn Backend>>,
        admission: impl Admission,
    ) -> Self {
        Self::start(config, backends, Some(Arc::new(admission)))
    }

    fn start(
        config: ConnectorConfig,
        backends: Vec<Arc<dyn Backend>>,
        admission: Option<Arc<dyn Admission>>,
    ) -> Self {
        let ConnectorConfig {
            secret,
            protocols,
            policy,
        } = config;
        let registry = Arc::new(Registry::new());
        let hub = Arc::new(Hub::new());
        let protocols = Arc::new(RwLock::new(Protocols {
            link: protocols,
            raw: Vec::new(),
        }));
        let wire = read(&protocols).wire();
        let capabilities = Arc::new(AtomicU32::new(CAPABILITIES));
        let admission: AdmissionSlot = Arc::new(RwLock::new(admission));
        let closing = CancellationToken::new();
        let mut tasks = Vec::with_capacity(backends.len());
        let mut forwarders = Vec::with_capacity(backends.len());
        for backend in &backends {
            if let Err(error) = backend.set_protocols(&wire) {
                log::warn!("{}: setting protocols failed: {error}", backend.name());
            }
            if let Some(observer) = backend.observer() {
                forwarders.push(spawn(forward_backend_events(
                    backend.name().to_string(),
                    observer,
                    hub.clone(),
                    closing.clone(),
                )));
            }
            let context = Inbound {
                backend: backend.clone(),
                registry: registry.clone(),
                hub: hub.clone(),
                secret: secret.clone(),
                policy: policy.clone(),
                capabilities: capabilities.clone(),
                protocols: protocols.clone(),
                admission: admission.clone(),
            };
            tasks.push(spawn(accept_loop(context)));
        }
        Self {
            inner: Arc::new(ConnectorInner {
                secret,
                policy,
                capabilities,
                protocols,
                admission,
                backends,
                registry,
                hub,
                tasks: Mutex::new(tasks),
                forwarders: Mutex::new(forwarders),
                closing,
            }),
        }
    }

    /// What its links share.
    #[cfg(feature = "resume")]
    pub(crate) fn hub(&self) -> &Arc<Hub> {
        &self.inner.hub
    }

    /// What happens to it: every connect and each backend's dial in it,
    /// backends skipped and why, inbound channels, links opening and
    /// closing, and every backend's own events
    /// ([`ConnectorEvent::Backend`]), with a bounded history shared by all
    /// of them. [`Self::report`]'s history keeps the connector's own events
    /// apart (each backend's are in its [`BackendReport`](crate::BackendReport)),
    /// so a chatty backend never pushes them out. Each link's own events
    /// are on [`Link::observer`].
    #[must_use]
    pub fn observer(&self) -> Observer<ConnectorEvent> {
        self.inner.hub.recorder().observer()
    }

    /// Its counts since it started, per backend: dials, inbound channels,
    /// routes by kind, hole punches, throttling, bytes (counted as they
    /// move, so they never go down).
    #[must_use]
    pub fn counters(&self) -> ConnectorCounters {
        self.inner.hub.snapshot()
    }

    /// Everything about it now: its backends (hints, relays, details,
    /// recent events), its open links ([`Link::report`]), its counters and
    /// its recent events.
    #[must_use]
    pub fn report(&self) -> ConnectorReport {
        let mut links: Vec<LinkReport> = self
            .inner
            .registry
            .live()
            .iter()
            .map(|link| link.report())
            .collect();
        links.sort_by_key(|link| link.id);
        ConnectorReport {
            id: self.id(),
            addr: self.addr(),
            started_at: self.inner.hub.started_at,
            backends: self
                .inner
                .backends
                .iter()
                .map(|backend| backend.report())
                .collect(),
            links,
            counters: self.counters(),
            history: self.inner.hub.own_history(),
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

    /// Put every inbound channel to `admission` from now on, before it joins
    /// or starts a link (see [`crate::admission`]); channels already in
    /// links stay.
    pub fn set_admission(&self, admission: impl Admission) {
        *self
            .inner
            .admission
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(admission));
    }

    /// This connector, putting every inbound channel to `admission`
    /// ([`Self::set_admission`]); a channel accepted before it was set was
    /// not put to it ([`Self::new_admitting`] has no such gap).
    #[must_use]
    pub fn with_admission(self, admission: impl Admission) -> Self {
        self.set_admission(admission);
        self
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
        let attempt = Arc::new(Attempt::start(&self.inner.hub, None, addr, protocol));
        let fail = |error: ConnectError| {
            log::debug!("attempt={}: {error}", attempt.number);
            attempt.finish(None, Some(error.clone()));
            Err(error)
        };
        if registry.is_closed() {
            return fail(ConnectError::dial("the connector is closed"));
        }
        // Peers see link ids: they come from secure bytes, never from the
        // general-purpose generator (whose state its outputs would reveal).
        let mut id: LinkId = [0; 16];
        if let Err(error) = switchy_random::secure_fill_bytes(&mut id) {
            return fail(ConnectError::dial(format!(
                "no randomness for a link id: {error}"
            )));
        }
        let reachable = attempt.reachable(&self.inner.backends, addr);
        if reachable.is_empty() {
            return fail(ConnectError::dial(format!(
                "no backend can reach {}",
                addr.id.fmt_short()
            )));
        }
        let capabilities = self.inner.capabilities.load(Ordering::Relaxed);
        let dialer = Arc::new(Dialer::new(
            addr.clone(),
            self.inner.secret.clone(),
            self.inner.backends.clone(),
            *limits,
            capabilities,
        ));
        let inner = LinkInner::new(
            id,
            registry.next_stable_id(),
            addr.id,
            protocol.to_vec(),
            (self.inner.policy.clone(), capabilities),
            Some(dialer.clone()),
            Arc::downgrade(registry),
            self.inner.hub.clone(),
        );
        registry.insert(&inner);
        let stable_id = inner.stable_id;
        log::debug!(
            "link={stable_id} attempt={}: connecting to {} over {} backends",
            attempt.number,
            addr.id.fmt_short(),
            reachable.len()
        );

        // Every dial runs to the end in the background; the first channel
        // up makes the link, later ones join it as standby routes.
        let results = Arc::new(Queue::new(None));
        for (backend, _) in &reachable {
            let (backend, dialer, results, weak, protocol, attempt) = (
                backend.clone(),
                dialer.clone(),
                results.clone(),
                Arc::downgrade(&inner),
                protocol.to_vec(),
                attempt.clone(),
            );
            spawn(async move {
                let result = dial_into(
                    &weak,
                    &dialer,
                    &backend,
                    &attempt,
                    (id, stable_id),
                    &protocol,
                    true,
                )
                .await;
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
        // The forwarders pass on what the backends recorded while closing,
        // then end, and so does the history.
        self.inner.closing.cancel();
        let forwarders: Vec<JoinHandle<()>> = self
            .inner
            .forwarders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect();
        for forwarder in forwarders {
            let _ = forwarder.await;
        }
        self.inner.hub.close();
    }
}

/// Write a hello for an unknown link (generation 0) on `send`, as a peer's
/// channel would.
#[cfg(test)]
pub(crate) async fn wire_hello_for_tests(send: &mut BoxSendStream, may_create: bool) {
    wire_hello_to_for_tests(send, [9; 16], 0, may_create).await;
}

/// Write a hello for `link`'s route `generation` on `send`, as a peer's
/// channel would.
#[cfg(test)]
pub(crate) async fn wire_hello_to_for_tests(
    send: &mut BoxSendStream,
    link: LinkId,
    generation: u32,
    may_create: bool,
) {
    Control::Hello {
        version: VERSION,
        link,
        generation,
        may_create,
        capabilities: 0,
    }
    .write(send)
    .await
    .expect("write a hello");
}

/// Every capability this side names ([`wire`]'s `CAPABILITIES`).
#[cfg(test)]
pub(crate) const fn wire_capabilities_for_tests() -> u32 {
    CAPABILITIES
}

#[cfg(test)]
impl Connector {
    /// Name only `capabilities` in the handshakes of links from now on (0
    /// plays a peer from before capabilities: its hellos and acks are the
    /// version 1 ones byte for byte).
    pub(crate) fn set_capabilities_for_tests(&self, capabilities: u32) {
        self.inner
            .capabilities
            .store(capabilities, Ordering::Relaxed);
    }
}

#[cfg(test)]
impl Link {
    /// The id both sides name the link by on the wire.
    pub(crate) fn wire_id_for_tests(&self) -> LinkId {
        self.inner.id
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
    capabilities: u32,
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
                capabilities,
            })) => Ok(Hello {
                send,
                recv,
                version,
                link,
                generation,
                may_create,
                capabilities,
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

/// Pass `backend`'s endpoint events on to the connector's live observer
/// (from the ones it still holds), until the backend's observer ends or the
/// connector closes (then what is left is passed on first).
async fn forward_backend_events(
    backend: String,
    observer: Observer<switchy_p2p::EndpointEvent>,
    hub: Arc<Hub>,
    closing: CancellationToken,
) {
    let forward = |next: Result<
        switchy_p2p::Observed<switchy_p2p::EndpointEvent>,
        switchy_p2p::Missed,
    >| match next {
        Ok(record) => hub.forward(ConnectorEvent::Backend {
            backend: backend.clone(),
            event: record.event,
        }),
        Err(missed) => log::debug!("{backend}: {missed} of the backend's events"),
    };
    let mut events = observer.replay();
    loop {
        switchy_async::select! {
            next = events.next() => match next {
                Some(next) => forward(next),
                None => return,
            },
            () = closing.cancelled() => {
                while let Some(next) = events.try_next() {
                    forward(next);
                }
                return;
            }
        }
    }
}

/// What a backend's inbound channels need.
struct Inbound {
    backend: Arc<dyn Backend>,
    registry: Arc<Registry>,
    hub: Arc<Hub>,
    secret: SecretKey,
    policy: RoutePolicy,
    capabilities: Arc<AtomicU32>,
    protocols: Arc<RwLock<Protocols>>,
    admission: AdmissionSlot,
}

impl Inbound {
    fn failed(&self, from: Option<IncomingAddr>, reason: String) {
        log::debug!(
            "{}: inbound channel from {from:?} failed: {reason}",
            self.backend.name()
        );
        self.hub.record(ConnectorEvent::InboundFailed {
            backend: self.backend.name().to_string(),
            from,
            reason,
        });
    }

    fn accepted(&self, session: &dyn Session) {
        let (route, _) = self::core::route_info(self.backend.name(), session);
        self.hub.record(ConnectorEvent::InboundAccepted {
            backend: self.backend.name().to_string(),
            peer: session.peer(),
            route,
            security: session.security(),
        });
    }
}

/// Where an inbound channel came from, as its route names it.
fn channel_from(channel: &Channel) -> Option<IncomingAddr> {
    let remote = match channel {
        Channel::Pipe { route, .. } => route.remote.clone(),
        Channel::Session(session) => session.routes().first()?.remote.clone(),
    };
    if remote.is_empty() {
        return None;
    }
    Some(remote.parse().map_or(
        IncomingAddr::Other {
            description: remote,
        },
        IncomingAddr::Direct,
    ))
}

/// Take a backend's inbound channels, each handled in its own task, at
/// most [`MAX_PENDING_CHANNELS`] at once.
async fn accept_loop(inbound: Inbound) {
    let inbound = Arc::new(inbound);
    let pending = Arc::new(AtomicUsize::new(0));
    while let Some(channel) = inbound.backend.accept().await {
        if inbound.registry.is_closed() {
            break;
        }
        let from = channel_from(&channel);
        if pending.load(Ordering::Acquire) >= MAX_PENDING_CHANNELS {
            if let Channel::Session(session) = &channel {
                session.close(ROUTE_RETIRED, b"busy");
            }
            inbound.failed(
                from,
                format!("busy: {MAX_PENDING_CHANNELS} inbound channels in their handshakes"),
            );
            continue;
        }
        pending.fetch_add(1, Ordering::AcqRel);
        let guard = PendingGuard(pending.clone());
        let inbound = inbound.clone();
        spawn(async move {
            let _guard = guard;
            if let Err(error) = accept_channel(channel, &inbound).await {
                inbound.failed(from, error.to_string());
            }
        });
    }
}

/// The session of an inbound channel and the link protocol it is for:
/// a pipe upgraded; `None` for a raw session, handed to
/// [`Connector::accept_raw`].
async fn channel_session(
    channel: Channel,
    inbound: &Inbound,
) -> Result<Option<(Arc<dyn Session>, Vec<u8>)>, ConnectError> {
    match channel {
        Channel::Session(session) => {
            let wire = session.protocol();
            if let Some(protocol) = wire.strip_prefix(LINK_PROTOCOL_PREFIX) {
                let protocol = protocol.to_vec();
                Ok(Some((Arc::from(session), protocol)))
            } else if read(&inbound.protocols).raw.contains(&wire) {
                inbound.accepted(session.as_ref());
                if let Err(session) = inbound.registry.raw.try_push(session, MAX_PENDING_RAW) {
                    session.close(0, b"busy");
                    return Err(ConnectError::handshake(
                        format!("busy: {MAX_PENDING_RAW} raw sessions waiting to be accepted"),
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
            let accepted = read(&inbound.protocols).link.clone();
            let session =
                crate::upgrade::accept(pipe, security, route, &inbound.secret, &accepted).await?;
            let protocol = session.protocol();
            Ok(Some((Arc::from(session), protocol)))
        }
    }
}

/// Put an inbound channel for the link `key` names to the connector's
/// admission, if it has one; a refused channel's session is closed with
/// the refusal (without an ack: the dialer reads it as the close reason).
async fn admit(
    inbound: &Inbound,
    session: &Arc<dyn Session>,
    key: &self::registry::LinkKey,
) -> Result<Option<Admitted>, ConnectError> {
    let admission = inbound
        .admission
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let Some(admission) = admission else {
        return Ok(None);
    };
    let info = PeerInfo {
        peer: key.0,
        protocol: key.1.clone(),
        backend: inbound.backend.name().to_string(),
        route: session.routes().into_iter().next(),
        credential: session.credential(),
        joins: inbound.registry.get(key).map(|inner| inner.stable_id),
    };
    match admission.admit(&info).await {
        Ok(admitted) => Ok(Some(admitted)),
        Err(refusal) => {
            session.close(refusal.code, &refusal.reason);
            Err(ConnectError::handshake(
                format!("not admitted: {refusal}"),
                Some(CloseReason::LocallyClosed),
            ))
        }
    }
}

/// Answer a hello with `status`, a refusal, and close its channel once the
/// answer arrived (or [`ANSWER_LINGER`] passed): closing at once could discard
/// it.
async fn refuse(
    status: AckStatus,
    capabilities: u32,
    mut send: BoxSendStream,
    session: &dyn Session,
) {
    let answer = Control::Ack {
        status,
        capabilities,
    };
    if answer.write(&mut send).await.is_ok() && send.finish().is_ok() {
        let _ = timeout(ANSWER_LINGER, session.closed()).await;
    }
    let reason = match status {
        AckStatus::UnknownLink => LINK_REFUSED,
        AckStatus::Busy => b"busy",
        AckStatus::UnsupportedVersion => b"unsupported link version",
        AckStatus::Accepted => b"",
    };
    session.close(ROUTE_RETIRED, reason);
}

/// Accept one inbound channel: hand a raw one over, upgrade a pipe, read
/// the link hello, and join the link it names (or start one).
async fn accept_channel(channel: Channel, inbound: &Inbound) -> Result<(), ConnectError> {
    let registry = &inbound.registry;
    let Some((session, protocol)) = channel_session(channel, inbound).await? else {
        return Ok(());
    };
    let Hello {
        mut send,
        recv,
        version,
        link,
        generation,
        may_create,
        capabilities: peer_capabilities,
    } = read_hello(&session).await?;
    let capabilities = inbound.capabilities.load(Ordering::Relaxed);
    if version != VERSION {
        refuse(
            AckStatus::UnsupportedVersion,
            capabilities,
            send,
            session.as_ref(),
        )
        .await;
        return Err(ConnectError::handshake(
            format!("peer speaks link version {version}"),
            Some(CloseReason::VersionMismatch),
        ));
    }
    let key = (session.peer(), protocol, link, false);
    let admitted = admit(inbound, &session, &key).await?;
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
            (inbound.policy.clone(), capabilities),
            None,
            Arc::downgrade(registry),
            inbound.hub.clone(),
        ))
    });
    let Some((inner, created)) = found else {
        if busy {
            refuse(AckStatus::Busy, capabilities, send, session.as_ref()).await;
            return Err(ConnectError::handshake(
                format!("busy: {MAX_PENDING_LINKS} new links are waiting to be accepted"),
                None,
            ));
        }
        refuse(AckStatus::UnknownLink, capabilities, send, session.as_ref()).await;
        return Err(ConnectError::handshake(
            "a channel for an unknown link",
            None,
        ));
    };
    let ack = Control::Ack {
        status: AckStatus::Accepted,
        capabilities,
    };
    if let Err(error) = ack.write(&mut send).await {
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
    inbound.accepted(session.as_ref());
    admit_into(&inner, created, &session, admitted);
    inner.add_route(Joined {
        backend: inbound.backend.name().to_string(),
        session,
        generation,
        control: (send, recv),
        attempt: None,
        capabilities: peer_capabilities,
    });
    if created {
        registry.incoming.push(Link { inner });
    }
    Ok(())
}

/// Apply what an admitted channel brings (if it was put to an admission): to the link it started (before
/// anyone can accept the link or its streams), and what it holds until its
/// session closes.
fn admit_into(
    inner: &Arc<LinkInner>,
    created: bool,
    session: &Arc<dyn Session>,
    admitted: Option<Admitted>,
) {
    let Some(Admitted {
        hold,
        grant,
        #[cfg(feature = "resume")]
        accept_limits,
    }) = admitted
    else {
        return;
    };
    if created {
        if let Some(grant) = grant {
            let _ = inner.grant.set(grant);
        }
        #[cfg(feature = "resume")]
        if !accept_limits.is_empty() {
            let link = Link {
                inner: inner.clone(),
            };
            for (kind, limit) in accept_limits {
                link.set_accept_limit(kind, limit);
            }
        }
    }
    if let Some(hold) = hold {
        let session = session.clone();
        drop(spawn(async move {
            session.closed().await;
            drop(hold);
        }));
    }
}

/// A route a link has, as reported by [`Link::routes`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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
///
/// [`Link::next_event`] queues the actionable ones (see
/// [`LinkEvent::is_actionable`]); [`Link::observer`] records every one, the
/// diagnostic ones too.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum LinkEvent {
    /// New streams now go over `to` (it was `from`, if any).
    Switched {
        /// The previous route.
        from: Option<LinkRoute>,
        /// The new one.
        to: LinkRoute,
        /// Why.
        reason: SwitchReason,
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
    /// A channel came up for the link but was closed instead of joining it
    /// (diagnostic): the link already has a live route on that backend, or
    /// has [`MAX_ROUTES`], or that route id. Also recorded as the
    /// connector's [`ConnectorEvent::RouteRefused`].
    RouteRefused {
        /// The backend.
        backend: String,
        /// The channel's route id (its generation).
        route: u32,
        /// Why.
        reason: String,
    },
    /// A channel joined the link as a route (diagnostic).
    RouteAdded {
        /// The route, as it joined.
        route: LinkRoute,
        /// Whether it joined as a standby (the link had a current route).
        standby: bool,
    },
    /// The link evaluated its routes (diagnostic): recorded when what it
    /// concluded, or the best or current route, changed, and with every
    /// switch, not on every evaluation. The latest is in
    /// [`LinkReport::decision`].
    ///
    /// The scores are the ones the link chose by: while it weighs a switch,
    /// the current route is scored among all live routes and each
    /// challenger among the challengers, so relative criteria (latency,
    /// throughput) rank a challenger against the other alternatives.
    Decided {
        /// The evaluation, each candidate's score by criterion.
        decision: RouteDecision,
    },
    /// The peer, which dialed the link and leads it, told this side of a
    /// decision it acted on (diagnostic; only on the side that accepted the
    /// link): the dialer's own evaluation, with every candidate's score by
    /// criterion as it scored them, and for a switch the route it moved
    /// from (`current`), to (`chosen`) and why. The dialer sends each
    /// decision it records as [`Self::Decided`], a switch at once and
    /// others at most one per [`PEER_DECISION_GAP`] (the latest of those
    /// between); recorded at most [`PEER_EVENT_BURST`] at once, then one
    /// per gap. The latest is in [`LinkReport::peer_decision`]. A peer from
    /// before peers shared decisions sends none.
    PeerDecided {
        /// The peer's evaluation; its `at` is when this side received it.
        decision: RouteDecision,
    },
    /// A route was caught throttling (diagnostic; see [`PLATEAU_INTERVALS`]),
    /// by this side or by the peer, which reported it
    /// ([`ThrottleEvidence::source`]).
    Throttled {
        /// The route's id.
        route: u32,
        /// What the link measured.
        evidence: ThrottleEvidence,
    },
    /// A throttled route's hold ran out, or the peer no longer reports it
    /// throttled (diagnostic).
    Unthrottled {
        /// The route's id.
        route: u32,
        /// Whose throttling ended.
        source: ThrottleSource,
    },
    /// Something happened underneath a route (diagnostic): a path of its
    /// session opened, closed or was selected (a relayed path giving way to
    /// a direct one is a hole punch).
    Path {
        /// The route's id.
        route: u32,
        /// What its session recorded.
        event: ConnectionEvent,
    },
    /// The dialer lost every route and is redialing (diagnostic): one round,
    /// whose dials are the connector's attempt `attempt`
    /// ([`ConnectorEvent::ConnectStarted`]).
    Reconnecting {
        /// The connector's attempt number for this round.
        attempt: u64,
    },
}

impl LinkEvent {
    /// Whether a consumer of the link acts on it (and so
    /// [`Link::next_event`] queues it): [`Self::Switched`],
    /// [`Self::RouteDraining`], [`Self::RouteClosed`], [`Self::Closed`].
    /// The others explain what the link does, for [`Link::observer`].
    #[must_use]
    pub const fn is_actionable(&self) -> bool {
        matches!(
            self,
            Self::Switched { .. }
                | Self::RouteDraining { .. }
                | Self::RouteClosed { .. }
                | Self::Closed { .. }
        )
    }
}

/// One logical connection to a peer. Clones share it; dropping the last
/// clone closes it.
#[derive(Clone)]
pub struct Link {
    pub(crate) inner: Arc<LinkInner>,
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

    /// The route new streams go to now, when it has one (the first of
    /// [`Self::routes`] when it is current).
    #[must_use]
    pub fn current_route(&self) -> Option<LinkRoute> {
        self.inner
            .routes()
            .into_iter()
            .next()
            .filter(|route| route.current)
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

    /// What the connector's [`Admission`] granted this link when its first
    /// channel was admitted
    /// ([`Admitted::with_grant`](crate::admission::Admitted::with_grant)):
    /// `None` on the dialing side, and for a link admitted without one.
    #[must_use]
    pub fn grant(&self) -> Option<crate::admission::Credential> {
        self.inner.grant.get().cloned()
    }

    /// A report a writer on this link makes while it holds data back for
    /// its peer, so a route that holds it back is measured as one under
    /// demand (see [`HoldBack`]).
    #[must_use]
    pub fn hold_back(&self) -> HoldBack {
        HoldBack::new(self.inner.held_back.clone())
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

    /// The next actionable thing that happens to the link
    /// ([`LinkEvent::is_actionable`]: switches, routes draining and closing,
    /// the link closing). None is lost unless more than 256 go unread.
    /// [`Self::observer`] has every event, the diagnostic ones too.
    ///
    /// # Errors
    ///
    /// * The link closed and every event was already read
    pub async fn next_event(&self) -> Result<LinkEvent, CloseReason> {
        self.inner.next_event().await
    }

    /// Everything that happens to the link, with a bounded history: routes
    /// joining, every decision with each candidate's score by criterion,
    /// switches and why, throttling and its evidence, the paths under each
    /// route changing, redials. Reading it never slows the link: a reader
    /// that falls behind learns how many events it missed.
    #[must_use]
    pub fn observer(&self) -> Observer<LinkEvent> {
        self.inner.observer()
    }

    /// Everything about the link now: each route with its paths, security,
    /// traffic, throttling evidence and session details, the latest
    /// decision, switches by reason, and the recent history.
    #[must_use]
    pub fn report(&self) -> LinkReport {
        self.inner.report()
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
