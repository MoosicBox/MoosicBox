//! A link's shared state and the work that keeps it: routes, their tasks,
//! measuring and scoring them, switching, draining, failover and redialing.
//!
//! The dialer of a link leads it: it measures and scores routes, decides
//! switches, retires routes, and redials. The acceptor follows what the
//! dialer tells it over each channel's control stream ([`Control::Current`],
//! [`Control::Draining`]), so both sides agree on the route new streams take
//! and on when a draining route may close; it reports its own measurements
//! back ([`Control::Report`]) so throttling the acceptor sees (it often
//! sends most of the bytes) counts too. When its current route fails, the
//! acceptor fails over on its own at once, and the dialer's choice follows.
//!
//! Everything a link does is recorded as a [`LinkEvent`] in its observer;
//! the actionable ones ([`LinkEvent::is_actionable`]) also go to the queue
//! [`crate::Link::next_event`] reads. Route choices are made from the same
//! scores the decisions report ([`LinkInner::scored`]). Logs name the link
//! by its stable id and each route by its id (`link=` `route=`), and dials
//! by their connector attempt (`attempt=`).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};
use switchy_thread::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use switchy_thread::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use switchy_async::sync::watch;
use switchy_async::task::{JoinHandle, spawn};
use switchy_async::time::{Instant, sleep, timeout};
use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, ConnectStage, ConnectionEvent, DatagramError, Observed,
    Observer, PeerAddr, PeerId, Recorder, RouteInfo, RouteKind, SecretKey, TransportLimits,
};

use super::hub::{Attempt, Hub};
use super::meter::Meter;
use super::queue::Queue;
use super::registry::Registry;
use super::stream::{ByteTotals, Counters, HeldBack, Reservation, add_traffic};
use super::wire::{AckStatus, CAP_DECISIONS, CAP_THROTTLE_EVIDENCE, Control, LinkId, VERSION};
use super::{LinkEvent, LinkRoute};
use crate::backend::{Backend, BoxRecvStream, BoxSendStream, Channel, DialContext, Session};
use crate::observe::{
    ConnectorEvent, DecisionOutcome, LinkReport, RouteDecision, RouteReport, ScoredRoute, Security,
    SwitchReason, ThrottleEvidence, ThrottleSource, TrafficCounts,
};
use crate::policy::{Candidate, RoutePolicy};
use crate::upgrade::UpgradeConfig;

/// The prefix of what a link's channels name as their protocol to a backend
/// that negotiates protocols itself (a QUIC ALPN).
///
/// The application's protocol follows it. A peer that does not speak links refuses it as
/// an unknown protocol (so a caller can tell and fall back), and a peer
/// that does tells link channels from raw ones on the same endpoint.
pub const LINK_PROTOCOL_PREFIX: &[u8] = b"switchy-link/1:";

/// The protocol a link for `protocol` uses on the wire of a backend that
/// negotiates protocols itself.
#[must_use]
pub fn link_protocol(protocol: &[u8]) -> Vec<u8> {
    let mut wire = LINK_PROTOCOL_PREFIX.to_vec();
    wire.extend_from_slice(protocol);
    wire
}

/// The close code of a route its link retired (replaced and drained, or not
/// needed).
///
/// A peer seeing a channel closed with it knows the link lives on;
/// any other application close of a link's channel closes the link.
pub const ROUTE_RETIRED: u64 = 0x7377_636c_0001;

/// The reason (with [`ROUTE_RETIRED`]) an acceptor closes a channel with for a
/// link it does not have, and for nothing else.
///
/// It may be all the dialer hears: a QUIC close discards what was not
/// delivered, the acceptor's answer included. Earlier acceptors closed
/// with it for an unsupported version too, and for being busy, which only a
/// hello that starts a link is told.
pub const LINK_REFUSED: &[u8] = b"link refused";

/// How long an acceptor that refused a hello lets its answer arrive (the
/// dialer closes the channel once it read it) before it closes the channel.
pub const ANSWER_LINGER: Duration = Duration::from_secs(1);

/// The close code a link's remaining channels get when it closes because it
/// lost every route (rather than by [`crate::Link::close`]).
pub const LINK_LOST: u64 = 0x7377_636c_0002;

/// How long a channel's link handshake may take.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a link with no route left keeps trying to get one back (the
/// dialer redialing, the acceptor waiting for it) before it closes, by
/// default ([`RoutePolicy::reconnect_window`]).
pub const RECONNECT_WINDOW: Duration = Duration::from_secs(30);

/// The first wait between reconnect attempts; it doubles up to
/// [`RECONNECT_BACKOFF_MAX`].
pub const RECONNECT_BACKOFF_MIN: Duration = Duration::from_millis(250);

/// The longest wait between reconnect attempts.
pub const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(5);

/// How often the dialer redials backends that could reach the peer but have
/// no live route, so a better one that becomes available is found. Rare
/// enough that an unreachable backend costs little.
pub const REDIAL_INTERVAL: Duration = Duration::from_secs(30);

/// The most routes (current, standby and draining) a link keeps; a channel
/// past it is closed at once.
pub const MAX_ROUTES: usize = 4;

/// The least time between two route decisions the dialer sends its peer
/// ([`crate::LinkEvent::PeerDecided`]).
///
/// A switch is sent at once; other decisions in between are coalesced, and
/// the latest is sent once the gap is up.
pub const PEER_DECISION_GAP: Duration = Duration::from_millis(100);

/// How many events the peer's messages may record at once: its decisions,
/// and throttles from its evidence.
///
/// Past it the link records at most one per [`PEER_DECISION_GAP`], so a
/// peer that sends more cannot push this side's own events out of the
/// history. The latest decision is kept in the report either way.
pub const PEER_EVENT_BURST: u32 = 8;

/// Actionable events kept for a caller that does not read them; older ones
/// are dropped.
const EVENT_BACKLOG: usize = 256;

/// Datagrams kept for a caller that does not read them; older ones are
/// dropped (datagrams are unreliable).
const DATAGRAM_BACKLOG: usize = 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the dialer of a link needs to dial more channels for it.
pub struct Dialer {
    /// The peer's address.
    pub addr: PeerAddr,
    /// This host's identity (for pipe upgrades).
    pub secret: SecretKey,
    /// The connector's backends.
    pub backends: Vec<Arc<dyn Backend>>,
    /// Limits for the channels it dials.
    pub limits: TransportLimits,
    /// The capabilities its hellos name.
    pub capabilities: u32,
    /// The next channel generation.
    next_generation: AtomicU32,
}

impl Dialer {
    /// The dialer's context for a link to `addr`.
    pub const fn new(
        addr: PeerAddr,
        secret: SecretKey,
        backends: Vec<Arc<dyn Backend>>,
        limits: TransportLimits,
        capabilities: u32,
    ) -> Self {
        Self {
            addr,
            secret,
            backends,
            limits,
            capabilities,
            next_generation: AtomicU32::new(0),
        }
    }
}

/// A channel whose link handshake is done.
pub struct Joined {
    /// The backend that provides it.
    pub backend: String,
    /// The session.
    pub session: Arc<dyn Session>,
    /// The channel's generation (the dialer's count).
    pub generation: u32,
    /// The control stream.
    pub control: (BoxSendStream, BoxRecvStream),
    /// The connector attempt that dialed it; `None` when this side accepted
    /// it.
    pub attempt: Option<u64>,
    /// The capabilities the peer named in its handshake.
    pub capabilities: u32,
}

/// Whether a route that started relayed went direct (a hole punch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Punch {
    /// It did not start relayed.
    NotRelayed,
    /// It started relayed, and has not been seen direct since.
    Relayed,
    /// It started relayed, then went direct.
    WentDirect,
}

/// How a session reached the peer when it started: where its first
/// recorded path selection moved from (or to, when nothing was selected
/// before), else `now`, how it reaches the peer now. A hole punch that beat
/// the link handshake still counts as starting relayed.
fn started_kind(now: &RouteKind, history: &[Observed<ConnectionEvent>]) -> RouteKind {
    history
        .iter()
        .find_map(|record| match &record.event {
            ConnectionEvent::PathSelected { from, to, .. } => {
                Some(from.as_ref().unwrap_or(to).kind.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| now.clone())
}

struct Route {
    id: u32,
    backend: String,
    session: Arc<dyn Session>,
    security: Security,
    observer: Option<Observer<ConnectionEvent>>,
    joined_at: SystemTime,
    /// The connector attempt that dialed it ([`RouteReport::attempt`]).
    attempt: Option<u64>,
    /// Whether it was seen relayed, and then direct (counted once).
    punch: Punch,
    /// Whether a [`LinkEvent::Throttled`] of this side's is outstanding.
    throttle_reported: bool,
    /// What the peer reported while it reports the route throttled.
    peer_throttle: Option<ThrottleEvidence>,
    /// The evidence the peer sent with its latest catch, until it no
    /// longer reports the route throttled.
    peer_evidence: Option<ThrottleEvidence>,
    /// The capabilities both sides of the channel named.
    shared: u32,
    counters: Arc<Counters>,
    outbox: Arc<Queue<Control>>,
    draining: Option<Instant>,
    /// The acceptor's latest `Drained`: the streams it had opened and
    /// accepted on the route then.
    peer_drained: Option<(u64, u64)>,
    /// What the acceptor's latest `Drained` said.
    drained_sent: Option<(u64, u64)>,
    meter: Meter,
    info: RouteInfo,
    paths: Vec<RouteInfo>,
    remote: (bool, Option<u64>),
    reported: Option<(bool, Option<u64>)>,
    datagram_pump: bool,
    tasks: Vec<JoinHandle<()>>,
}

impl Route {
    fn throttled(&self, now: Instant) -> bool {
        self.meter.is_throttled(now) || self.remote.0
    }

    fn throughput(&self) -> Option<u64> {
        match (self.meter.throughput(), self.remote.1) {
            (Some(local), Some(remote)) => Some(local.max(remote)),
            (local, remote) => local.or(remote),
        }
    }

    fn candidate(&self, now: Instant) -> Candidate {
        Candidate {
            backend: self.backend.clone(),
            route: self.info.clone(),
            throughput: self.throughput(),
            throttled: self.throttled(now),
        }
    }

    fn report(&self, current: bool, now: Instant) -> LinkRoute {
        LinkRoute {
            id: self.id,
            backend: self.backend.clone(),
            route: self.info.clone(),
            paths: self.paths.clone(),
            current,
            draining: self.draining.is_some(),
            throughput: self.throughput(),
            throttled: self.throttled(now),
        }
    }

    fn send(&self, message: Control) {
        self.outbox.push(message);
    }

    fn route_report(&self, current: bool, now: Instant) -> RouteReport {
        RouteReport {
            route: self.report(current, now),
            security: self.security.clone(),
            joined_at: self.joined_at,
            attempt: self.attempt,
            traffic: self.counters.traffic(),
            throttle: self
                .meter
                .evidence(now)
                .or_else(|| self.peer_throttle.clone()),
            details: switchy_p2p::Details::new(),
            path_history: Vec::new(),
        }
    }

    /// Note that it was seen as `kind`: `true` the first time a route that
    /// started relayed is seen direct (a hole punch, counted once).
    fn saw_kind(&mut self, kind: &RouteKind) -> bool {
        if *kind == RouteKind::Direct && self.punch == Punch::Relayed {
            self.punch = Punch::WentDirect;
            return true;
        }
        false
    }

    fn stop(self, code: u64, reason: &[u8]) {
        self.outbox.close();
        self.session.close(code, reason);
        for task in self.tasks {
            task.abort();
        }
    }
}

/// The route a session reports (the one it sends on, else a direct one,
/// else its first, else one named after the backend), and all its paths.
pub fn route_info(backend: &str, session: &dyn Session) -> (RouteInfo, Vec<RouteInfo>) {
    let routes = session.routes();
    let index = routes
        .iter()
        .position(|route| route.selected)
        .or_else(|| {
            routes
                .iter()
                .position(|route| route.kind == RouteKind::Direct)
        })
        .unwrap_or(0);
    let info = routes.get(index).cloned().unwrap_or_else(|| RouteInfo {
        kind: RouteKind::Other {
            kind: backend.to_string(),
        },
        remote: String::new(),
        rtt: None,
        selected: true,
        stats: None,
        details: switchy_p2p::Details::new(),
    });
    (info, routes)
}

#[derive(Default)]
struct State {
    routes: BTreeMap<u32, Route>,
    current: Option<u32>,
    closed: Option<CloseReason>,
    /// A candidate beating the current route, and since when.
    challenger: Option<(u32, Instant)>,
    /// Backends the dialer is dialing now.
    dialing: BTreeSet<String>,
    /// When the link lost its last route, while it has none.
    lost_since: Option<Instant>,
    /// Why the latest route closed.
    last_reason: Option<CloseReason>,
    /// When the dialer last redialed backends without a route.
    last_redial: Option<Instant>,
    /// Whether the link ever had a route (its first is not a switch).
    established: bool,
    /// The latest route decision.
    decision: Option<RouteDecision>,
    /// What the latest recorded decision concluded, about which routes.
    decided: Option<(u8, Option<u32>, Option<u32>)>,
    /// Switches so far, by reason.
    switches: BTreeMap<SwitchReason, u64>,
    /// What went over routes that are gone.
    retired: TrafficCounts,
    /// The latest decision the peer (the dialer) sent.
    peer_decision: Option<RouteDecision>,
    /// Whether the dialer has a recorded decision its peer was not sent.
    decision_unsent: bool,
    /// How many times a writer began holding data back, as of the last tick.
    held_back_reports: u64,
    /// When the dialer last sent its peer a decision.
    decision_sent_at: Option<Instant>,
    /// How many events the peer's messages may still record now
    /// ([`PEER_EVENT_BURST`]), as of `peer_tokens_at`.
    peer_tokens: f64,
    peer_tokens_at: Option<Instant>,
}

/// Effects decided under the state lock and carried out after it.
#[derive(Default)]
struct Effects {
    events: Vec<LinkEvent>,
    connector: Vec<ConnectorEvent>,
    stop: Vec<(Route, u64, Vec<u8>)>,
    changed: bool,
    lost: bool,
    /// Backends to redial, with the hints they would use, and those that
    /// cannot reach the peer, with why.
    redial: Vec<(Arc<dyn Backend>, Vec<AddrHint>)>,
    redial_skipped: Vec<(String, String)>,
}

/// Which kind of outcome a decision is, to tell when it changed.
const fn outcome_kind(outcome: &DecisionOutcome) -> u8 {
    match outcome {
        DecisionOutcome::Keep => 0,
        DecisionOutcome::Switch { .. } => 1,
        DecisionOutcome::NotBetterEnough { .. } => 2,
        DecisionOutcome::Settling { .. } => 3,
    }
}

/// A link's shared state.
pub struct LinkInner {
    pub(super) id: LinkId,
    pub(crate) stable_id: u64,
    pub(super) peer: PeerId,
    pub(super) protocol: Vec<u8>,
    policy: RoutePolicy,
    /// This side's capabilities.
    capabilities: u32,
    dialer: Option<Arc<Dialer>>,
    state: Mutex<State>,
    pub(crate) changed: watch::Sender<u64>,
    closed: watch::Sender<Option<CloseReason>>,
    /// The actionable events, for [`LinkInner::next_event`].
    events: Queue<LinkEvent>,
    /// Every event.
    recorder: Recorder<LinkEvent>,
    pub(crate) hub: Arc<Hub>,
    /// The link's bytes, counted as they move (on routes since gone too).
    bytes: Arc<ByteTotals>,
    /// Its writers holding data back for the peer ([`Link::hold_back`](super::Link::hold_back)).
    pub(crate) held_back: Arc<HeldBack>,
    opened_at: SystemTime,
    pub(crate) incoming: Arc<Queue<(u32, BoxSendStream, BoxRecvStream)>>,
    datagrams: Queue<Vec<u8>>,
    datagrams_wanted: AtomicBool,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    registry: Weak<Registry>,
    /// What the admission of its first channel granted it (accepting side).
    pub(crate) grant: switchy_thread::sync::OnceLock<crate::admission::Credential>,
    /// Its resumable streams, once it has used them.
    #[cfg(feature = "resume")]
    pub(crate) resume: switchy_thread::sync::OnceLock<Arc<crate::resume::LinkStreams>>,
}

impl LinkInner {
    /// A link with no routes yet; the dialer's when `dialer` is given.
    #[allow(clippy::too_many_arguments)] // Each is one fact of the new link.
    pub fn new(
        id: LinkId,
        stable_id: u64,
        peer: PeerId,
        protocol: Vec<u8>,
        (policy, capabilities): (RoutePolicy, u32),
        dialer: Option<Arc<Dialer>>,
        registry: Weak<Registry>,
        hub: Arc<Hub>,
    ) -> Arc<Self> {
        let inner = Arc::new(Self {
            id,
            stable_id,
            peer,
            protocol,
            policy,
            capabilities,
            dialer,
            state: Mutex::new(State::default()),
            changed: watch::channel(0).0,
            closed: watch::channel(None).0,
            events: Queue::new(Some(EVENT_BACKLOG)),
            recorder: Recorder::default(),
            hub,
            bytes: Arc::new(ByteTotals::default()),
            held_back: Arc::default(),
            opened_at: switchy_time::now(),
            incoming: Arc::new(Queue::new(None)),
            datagrams: Queue::new(Some(DATAGRAM_BACKLOG)),
            datagrams_wanted: AtomicBool::new(false),
            tasks: Mutex::new(Vec::new()),
            registry,
            grant: switchy_thread::sync::OnceLock::new(),
            #[cfg(feature = "resume")]
            resume: switchy_thread::sync::OnceLock::new(),
        });
        let weak = Arc::downgrade(&inner);
        let interval = inner.policy.interval.max(Duration::from_millis(1));
        let ticker = spawn(async move {
            loop {
                sleep(interval).await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if inner.is_closed() {
                    return;
                }
                inner.tick();
            }
        });
        lock(&inner.tasks).push(ticker);
        inner
    }

    /// Whether this side dialed the link.
    pub const fn is_dialer(&self) -> bool {
        self.dialer.is_some()
    }

    /// Run `task` until the link closes (or is dropped); `false`, with the
    /// task aborted, when it already has.
    #[cfg(feature = "resume")]
    pub(crate) fn hold_task(&self, task: JoinHandle<()>) -> bool {
        let mut tasks = lock(&self.tasks);
        if self.is_closed() {
            drop(tasks);
            task.abort();
            return false;
        }
        tasks.push(task);
        true
    }

    /// The id of the route new streams go to now, when it has one.
    #[cfg(feature = "resume")]
    pub(crate) fn current_route(&self) -> Option<u32> {
        lock(&self.state).current
    }

    /// The fewest streams the peer may have open on any live route at once
    /// ([`Session::incoming_stream_limit`]), when a route knows its limit.
    #[cfg(feature = "resume")]
    pub(crate) fn incoming_stream_limit(&self) -> Option<usize> {
        lock(&self.state)
            .routes
            .values()
            .filter(|route| route.draining.is_none())
            .filter_map(|route| route.session.incoming_stream_limit())
            .min()
    }

    /// Whether route `id` is live and not draining.
    #[cfg(feature = "resume")]
    pub(crate) fn route_is_up(&self, id: u32) -> bool {
        lock(&self.state)
            .routes
            .get(&id)
            .is_some_and(|route| route.draining.is_none())
    }

    /// Whether the link closed.
    pub fn is_closed(&self) -> bool {
        lock(&self.state).closed.is_some()
    }

    /// Why the link closed, once it has.
    pub fn close_reason(&self) -> Option<CloseReason> {
        lock(&self.state).closed.clone()
    }

    /// Its routes, current first.
    pub fn routes(&self) -> Vec<LinkRoute> {
        let now = Instant::now();
        let state = lock(&self.state);
        let mut routes = Vec::with_capacity(state.routes.len());
        if let Some(current) = state.current.and_then(|id| state.routes.get(&id)) {
            routes.push(current.report(true, now));
        }
        for (id, route) in &state.routes {
            if Some(*id) != state.current {
                routes.push(route.report(false, now));
            }
        }
        routes
    }

    fn notify_changed(&self) {
        self.changed
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    /// Every event so far and from now on.
    pub fn observer(&self) -> Observer<LinkEvent> {
        self.recorder.observer()
    }

    /// Record `event`, and queue it for [`Self::next_event`] when it is
    /// actionable.
    fn record(&self, event: LinkEvent) {
        if event.is_actionable() {
            self.events.push(event.clone());
        }
        self.recorder.record(event);
    }

    fn apply(self: &Arc<Self>, effects: Effects) {
        for event in effects.connector {
            self.hub.record(event);
        }
        for event in effects.events {
            self.record(event);
        }
        for (route, code, reason) in effects.stop {
            route.stop(code, &reason);
        }
        if effects.changed {
            self.notify_changed();
        }
        if effects.lost {
            self.start_reconnect();
        }
        if !effects.redial.is_empty() {
            self.redial(effects.redial, effects.redial_skipped);
        }
    }

    /// Count what went over `route`, which is leaving the link (its bytes
    /// were counted toward the link's and its backend's as they moved).
    fn retire(state: &mut State, route: &Route) {
        let traffic = route.counters.traffic();
        add_traffic(
            &mut state.retired,
            &TrafficCounts {
                streams_open: 0,
                ..traffic
            },
        );
    }

    /// Everything about the link now.
    pub fn report(&self) -> LinkReport {
        let now = Instant::now();
        let (mut routes, sessions, (decision, peer_decision), switches, mut traffic) = {
            let state = lock(&self.state);
            let order = state.current.into_iter().chain(
                state
                    .routes
                    .keys()
                    .copied()
                    .filter(|id| Some(*id) != state.current),
            );
            let mut routes = Vec::with_capacity(state.routes.len());
            let mut sessions = Vec::with_capacity(state.routes.len());
            for id in order {
                if let Some(route) = state.routes.get(&id) {
                    routes.push(route.route_report(state.current == Some(id), now));
                    sessions.push((route.session.clone(), route.observer.clone()));
                }
            }
            (
                routes,
                sessions,
                (state.decision.clone(), state.peer_decision.clone()),
                state.switches.clone(),
                state.retired,
            )
        };
        for (route, (session, observer)) in routes.iter_mut().zip(sessions) {
            route.details = session.details();
            route.path_history = observer.map_or_default(|observer| observer.history());
            add_traffic(&mut traffic, &route.traffic);
        }
        // Bytes as they moved: of streams outliving their route too.
        traffic.bytes_sent = self.bytes.sent.load(Ordering::Relaxed);
        traffic.bytes_received = self.bytes.received.load(Ordering::Relaxed);
        LinkReport {
            id: self.stable_id,
            peer: self.peer,
            protocol: self.protocol.clone(),
            dialer: self.is_dialer(),
            opened_at: self.opened_at,
            routes,
            decision,
            peer_decision,
            traffic,
            switches,
            closed: self.close_reason(),
            history: self.recorder.observer().history(),
            #[cfg(feature = "resume")]
            resumable: self.resume.get().map(|streams| streams.report()),
            #[cfg(not(feature = "resume"))]
            resumable: None,
        }
    }

    /// A route over `session`, its tasks running.
    fn new_route(
        self: &Arc<Self>,
        generation: u32,
        backend: String,
        session: &Arc<dyn Session>,
        (control_send, control_recv): (BoxSendStream, BoxRecvStream),
        peer_capabilities: u32,
        now: Instant,
    ) -> Route {
        let counters = Arc::new(Counters::new(vec![
            self.bytes.clone(),
            self.hub.bytes(&backend),
        ]));
        let outbox = Arc::new(Queue::new(None));
        let (info, paths) = route_info(&backend, session.as_ref());
        let observer = session.observer();
        let mut route = Route {
            id: generation,
            backend,
            session: session.clone(),
            security: session.security(),
            observer: observer.clone(),
            joined_at: switchy_time::now(),
            attempt: None,
            punch: Punch::NotRelayed,
            throttle_reported: false,
            peer_throttle: None,
            peer_evidence: None,
            shared: self.capabilities & peer_capabilities,
            counters: counters.clone(),
            outbox: outbox.clone(),
            draining: None,
            peer_drained: None,
            drained_sent: None,
            meter: Meter::new(self.policy.meter),
            info,
            paths,
            remote: (false, None),
            reported: None,
            datagram_pump: false,
            tasks: Vec::new(),
        };
        route.meter.sample(now, &route.info, &counters, false);
        route.tasks = self.route_tasks(
            generation,
            session,
            &counters,
            outbox,
            control_send,
            control_recv,
        );
        if self.datagrams_wanted.load(Ordering::Acquire) {
            route.tasks.push(self.datagram_pump(session, &counters));
            route.datagram_pump = true;
        }
        if let Some(observer) = observer {
            route.tasks.push(self.forward_paths(generation, &observer));
        }
        route
    }

    /// Record that the channel of `backend` for route `generation` was
    /// closed instead of joining the link, and why.
    fn refused(&self, backend: &str, generation: u32, reason: String, link_open: bool) {
        log::debug!(
            "link={} route={generation}: closing a channel from {backend}: {reason}",
            self.stable_id
        );
        if link_open {
            self.record(LinkEvent::RouteRefused {
                backend: backend.to_string(),
                route: generation,
                reason: reason.clone(),
            });
        }
        self.hub.record(ConnectorEvent::RouteRefused {
            link: self.stable_id,
            backend: backend.to_string(),
            route: generation,
            reason,
        });
    }

    /// Add a joined channel as a route. `false` (and the channel closed)
    /// when the link is closed. A channel the link does not need is closed
    /// too; either way, it is recorded ([`LinkEvent::RouteRefused`]).
    pub fn add_route(self: &Arc<Self>, joined: Joined) -> bool {
        let Joined {
            backend,
            session,
            generation,
            control,
            attempt,
            capabilities,
        } = joined;
        let now = Instant::now();
        let mut effects = Effects::default();
        {
            let mut state = lock(&self.state);
            if state.closed.is_some() {
                drop(state);
                session.close(ROUTE_RETIRED, b"link closed");
                self.refused(&backend, generation, "the link closed".to_string(), false);
                return false;
            }
            let duplicate = self.is_dialer()
                && state
                    .routes
                    .values()
                    .any(|route| route.backend == backend && route.draining.is_none());
            let refusal = if duplicate {
                Some(format!("redundant: {backend} already has a live route"))
            } else if state.routes.len() >= MAX_ROUTES {
                Some(format!("the link has {MAX_ROUTES} routes already"))
            } else if state.routes.contains_key(&generation) {
                Some(format!("the link already has route {generation}"))
            } else {
                None
            };
            if let Some(reason) = refusal {
                drop(state);
                session.close(ROUTE_RETIRED, b"redundant route");
                self.refused(&backend, generation, reason, true);
                return true;
            }
            let mut route =
                self.new_route(generation, backend, &session, control, capabilities, now);
            route.attempt = attempt;
            let started = started_kind(
                &route.info.kind,
                &route.observer.as_ref().map_or_default(Observer::history),
            );
            if started.is_relayed() {
                // Already direct, it went direct before it joined: the
                // session's history, replayed to the route, counts the punch.
                route.punch = Punch::Relayed;
            }
            self.hub.route_joined(&route.backend, &started);
            log::debug!(
                "link={} route={generation}: {} joined ({:?} via {}, {:?})",
                self.stable_id,
                route.backend,
                route.info.kind,
                route.info.remote,
                route.security
            );
            effects.events.push(LinkEvent::RouteAdded {
                route: route.report(false, now),
                standby: state.current.is_some(),
            });
            state.routes.insert(generation, route);
            if state.current.is_none() {
                let reason = if state.established {
                    SwitchReason::Failover
                } else {
                    SwitchReason::First
                };
                self.make_current(
                    &mut state,
                    generation,
                    None,
                    reason,
                    None,
                    now,
                    &mut effects,
                );
            }
            drop(state);
            effects.changed = true;
        }
        self.watch_close(generation, session);
        self.apply(effects);
        true
    }

    /// Make `generation` the current route for `reason`, recording the
    /// decision (scored now, unless the caller scored the `candidates`) and
    /// a switch from `from` (unless it is the link's first route).
    #[allow(clippy::too_many_arguments)] // Each is one fact of the switch.
    fn make_current(
        &self,
        state: &mut State,
        generation: u32,
        from: Option<LinkRoute>,
        reason: SwitchReason,
        candidates: Option<Vec<ScoredRoute>>,
        now: Instant,
        effects: &mut Effects,
    ) {
        // Scored among the set it was chosen from: the live routes, or the
        // draining ones when no live route is left (see `best`).
        let candidates = candidates.unwrap_or_else(|| {
            let live = self.scored(state, false, None, now);
            if live.is_empty() {
                self.scored(state, true, None, now)
            } else {
                live
            }
        });
        let previous = state.current.replace(generation);
        self.note_decision(
            state,
            candidates,
            previous,
            Some(generation),
            DecisionOutcome::Switch {
                reason: reason.clone(),
            },
            effects,
        );
        state.challenger = None;
        state.lost_since = None;
        let Some(route) = state.routes.get_mut(&generation) else {
            return;
        };
        route.draining = None;
        if self.is_dialer() {
            route.send(Control::Current);
        }
        let to = route.report(true, now);
        if state.established {
            let from = from.or_else(|| {
                previous
                    .and_then(|id| state.routes.get(&id))
                    .map(|route| route.report(false, now))
            });
            log::debug!(
                "link={} route={generation}: switched from route={} ({reason:?}) to {} ({})",
                self.stable_id,
                from.as_ref()
                    .map_or_else(|| "none".to_string(), |from| from.id.to_string()),
                to.backend,
                to.route.remote
            );
            *state.switches.entry(reason.clone()).or_default() += 1;
            self.hub.switched(&reason);
            effects
                .events
                .push(LinkEvent::Switched { from, to, reason });
        } else {
            log::debug!(
                "link={} route={generation}: opened over {} ({})",
                self.stable_id,
                to.backend,
                to.route.remote
            );
            effects.connector.push(ConnectorEvent::LinkOpened {
                link: self.stable_id,
                peer: self.peer,
                protocol: self.protocol.clone(),
                dialer: self.is_dialer(),
            });
        }
        state.established = true;
        effects.changed = true;
    }

    /// Keep `outcome` (of scoring `candidates` with `current` the route new
    /// streams went to, and `chosen` the one they go to after it) as the
    /// latest decision, recording it when what it concluded, about which
    /// routes, changed (and on every switch).
    fn note_decision(
        &self,
        state: &mut State,
        candidates: Vec<ScoredRoute>,
        current: Option<u32>,
        chosen: Option<u32>,
        outcome: DecisionOutcome,
        effects: &mut Effects,
    ) {
        let best = candidates.first().map(|candidate| candidate.route);
        let key = (outcome_kind(&outcome), current, best);
        let decision = RouteDecision {
            at: switchy_time::now(),
            candidates,
            current,
            best,
            chosen,
            outcome,
        };
        let switch = matches!(decision.outcome, DecisionOutcome::Switch { .. });
        if switch || state.decided != Some(key) {
            state.decided = Some(key);
            log::trace!(
                "link={}: decided {:?} (current route={current:?}, best route={best:?}, chosen route={chosen:?})",
                self.stable_id,
                decision.outcome
            );
            effects.events.push(LinkEvent::Decided {
                decision: decision.clone(),
            });
            state.decision = Some(decision);
            if self.is_dialer() {
                state.decision_unsent = true;
                Self::share_decision(state, switch);
            }
            return;
        }
        state.decision = Some(decision);
    }

    /// The dialer sends its peer the latest recorded decision, if it was
    /// not sent yet: at once for a switch (`now_or_never`), otherwise once
    /// [`PEER_DECISION_GAP`] has passed since the last one sent (the
    /// decisions between are coalesced). It goes on the route the decision
    /// chose, ahead of a switch's [`Control::Current`], else on the current
    /// route, else on any, of those whose peer can read it
    /// ([`CAP_DECISIONS`]); a peer that cannot is never sent one.
    fn share_decision(state: &mut State, now_or_never: bool) {
        if !state.decision_unsent {
            return;
        }
        let Some(decision) = state.decision.as_ref() else {
            return;
        };
        let now = Instant::now();
        if !now_or_never
            && state
                .decision_sent_at
                .is_some_and(|at| now.duration_since(at) < PEER_DECISION_GAP)
        {
            return;
        }
        let readable = |id: &Option<u32>| {
            id.and_then(|id| state.routes.get(&id))
                .filter(|route| route.shared & CAP_DECISIONS != 0)
        };
        let Some(route) = readable(&decision.chosen)
            .or_else(|| readable(&state.current))
            .or_else(|| {
                state
                    .routes
                    .values()
                    .find(|route| route.shared & CAP_DECISIONS != 0)
            })
        else {
            return;
        };
        route.send(Control::Decision(Box::new(decision.clone())));
        state.decision_unsent = false;
        state.decision_sent_at = Some(now);
    }

    /// Whether the peer's messages may record another event now (see
    /// [`PEER_EVENT_BURST`]), taking it if so.
    fn peer_event_allowed(state: &mut State, now: Instant) -> bool {
        let burst = f64::from(PEER_EVENT_BURST);
        let refill = state.peer_tokens_at.map_or(burst, |at| {
            now.duration_since(at).as_secs_f64() / PEER_DECISION_GAP.as_secs_f64()
        });
        state.peer_tokens = (state.peer_tokens + refill).min(burst);
        state.peer_tokens_at = Some(now);
        if state.peer_tokens >= 1.0 {
            state.peer_tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// The acceptor was told a decision the dialer acted on: kept as the
    /// latest, and recorded ([`LinkEvent::PeerDecided`]) unless the peer
    /// sends them faster than [`PEER_EVENT_BURST`] allows.
    fn on_peer_decision(
        &self,
        state: &mut State,
        decision: RouteDecision,
        now: Instant,
        effects: &mut Effects,
    ) {
        log::trace!(
            "link={}: the peer decided {:?} (current route={:?}, chosen route={:?})",
            self.stable_id,
            decision.outcome,
            decision.current,
            decision.chosen
        );
        if Self::peer_event_allowed(state, now) {
            effects.events.push(LinkEvent::PeerDecided {
                decision: decision.clone(),
            });
        } else {
            log::debug!(
                "link={}: the peer sends decisions faster than they are recorded; keeping the latest only",
                self.stable_id
            );
        }
        state.peer_decision = Some(decision);
    }

    /// The peer sent the evidence of its catch of route `generation`
    /// throttling: the route's peer throttle evidence from now on. Before
    /// the peer reports it throttled (as it does next), it is kept for that
    /// report; when the peer already reports it throttled, it is a new
    /// catch, recorded as one.
    fn on_peer_evidence(
        &self,
        state: &mut State,
        generation: u32,
        evidence: ThrottleEvidence,
        now: Instant,
        effects: &mut Effects,
    ) {
        let already = state
            .routes
            .get(&generation)
            .is_some_and(|route| route.remote.0);
        let record = already && Self::peer_event_allowed(state, now);
        let Some(route) = state.routes.get_mut(&generation) else {
            return;
        };
        let evidence = ThrottleEvidence {
            source: ThrottleSource::Peer,
            ..evidence
        };
        route.peer_evidence = Some(evidence.clone());
        if already {
            log::debug!(
                "link={} route={generation}: {} caught throttling again, the peer reports ({evidence:?})",
                self.stable_id,
                route.backend
            );
            route.peer_throttle = Some(evidence.clone());
            if record {
                self.hub.throttled(&route.backend);
                effects.events.push(LinkEvent::Throttled {
                    route: generation,
                    evidence,
                });
            }
        }
    }

    /// The routes the policy would choose among, scored, best first (ties
    /// to the older route): the non-draining ones, or the draining ones,
    /// other than `except`. Every route choice is made from these scores,
    /// which are also what decisions report.
    fn scored(
        &self,
        state: &State,
        draining: bool,
        except: Option<u32>,
        now: Instant,
    ) -> Vec<ScoredRoute> {
        let live: Vec<(u32, Candidate)> = state
            .routes
            .iter()
            .filter(|(id, route)| Some(**id) != except && route.draining.is_some() == draining)
            .map(|(id, route)| (*id, route.candidate(now)))
            .collect();
        let all: Vec<Candidate> = live
            .iter()
            .map(|(_, candidate)| candidate.clone())
            .collect();
        let mut scored: Vec<ScoredRoute> = live
            .into_iter()
            .map(|(id, candidate)| {
                let breakdown = self.policy.breakdown(&candidate, &all);
                ScoredRoute {
                    route: id,
                    total: RoutePolicy::total(&breakdown),
                    breakdown,
                    backend: candidate.backend,
                    kind: candidate.route.kind,
                    rtt: candidate.route.rtt,
                    throughput: candidate.throughput,
                    throttled: candidate.throttled,
                }
            })
            .collect();
        scored.sort_by(|a, b| b.total.total_cmp(&a.total).then(a.route.cmp(&b.route)));
        scored
    }

    /// The best route by the policy, among the non-draining ones (or the
    /// draining ones when there are no others), other than `except`.
    fn best(&self, state: &State, except: Option<u32>, now: Instant) -> Option<(u32, f64)> {
        let pick = |draining: bool| {
            self.scored(state, draining, except, now)
                .first()
                .map(|best| (best.route, best.total))
        };
        pick(false).or_else(|| pick(true))
    }

    fn spawn_task(&self, task: JoinHandle<()>) {
        let mut tasks = lock(&self.tasks);
        tasks.retain(|task| !task.is_finished());
        tasks.push(task);
    }

    /// The tasks a route runs: its accept pump and its control stream's
    /// reader and writer.
    fn route_tasks(
        self: &Arc<Self>,
        generation: u32,
        session: &Arc<dyn Session>,
        counters: &Arc<Counters>,
        outbox: Arc<Queue<Control>>,
        mut control_send: BoxSendStream,
        mut control_recv: BoxRecvStream,
    ) -> Vec<JoinHandle<()>> {
        let accept = {
            let weak = Arc::downgrade(self);
            let session = session.clone();
            let counters = counters.clone();
            spawn(async move {
                while let Ok((send, recv)) = session.accept_bi().await {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    counters.accepted.fetch_add(1, Ordering::AcqRel);
                    let (send, recv) = Reservation::new(&counters).wrap(send, recv);
                    if !inner.incoming.push((generation, send, recv)) {
                        return;
                    }
                }
            })
        };
        let writer = spawn(async move {
            while let Some(message) = outbox.pop().await {
                if message.write(&mut control_send).await.is_err() {
                    return;
                }
            }
            let _ = control_send.finish();
        });
        let reader = {
            let weak = Arc::downgrade(self);
            spawn(async move {
                while let Ok(Some(message)) = Control::read(&mut control_recv).await {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    inner.on_control(generation, message);
                }
            })
        };
        vec![accept, writer, reader]
    }

    fn datagram_pump(
        self: &Arc<Self>,
        session: &Arc<dyn Session>,
        counters: &Arc<Counters>,
    ) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        let (session, counters) = (session.clone(), counters.clone());
        spawn(async move {
            while let Ok(datagram) = session.read_datagram().await {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                counters.datagrams_received.fetch_add(1, Ordering::Relaxed);
                inner.datagrams.push(datagram);
            }
        })
    }

    /// Forward a route's session events (paths opening, closing, selected)
    /// as [`LinkEvent::Path`], from the ones it still holds on, until the
    /// session closes. A reader that falls behind loses events; the session
    /// is never slowed.
    fn forward_paths(
        self: &Arc<Self>,
        generation: u32,
        observer: &Observer<ConnectionEvent>,
    ) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        let mut events = observer.replay();
        spawn(async move {
            while let Some(next) = events.next().await {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                match next {
                    Ok(record) => inner.on_path_event(generation, record.event),
                    Err(missed) => log::debug!(
                        "link={} route={generation}: {missed} of the session's events",
                        inner.stable_id
                    ),
                }
            }
        })
    }

    /// Something happened underneath route `generation`: record it, and
    /// count a relayed path giving way to a direct one (a hole punch).
    fn on_path_event(&self, generation: u32, event: ConnectionEvent) {
        let mut state = lock(&self.state);
        if state.closed.is_some() {
            return;
        }
        let Some(route) = state.routes.get_mut(&generation) else {
            return;
        };
        let went_direct = if let ConnectionEvent::PathSelected { from, to, .. } = &event {
            log::debug!(
                "link={} route={generation}: path selected: {:?} -> {:?} ({})",
                self.stable_id,
                from.as_ref().map(|from| &from.kind),
                to.kind,
                to.remote
            );
            route.saw_kind(&to.kind).then(|| route.backend.clone())
        } else {
            None
        };
        drop(state);
        if let Some(backend) = went_direct {
            self.hub.went_direct(&backend);
        }
        self.recorder.record(LinkEvent::Path {
            route: generation,
            event,
        });
    }

    /// Watch a route's session and handle it closing.
    fn watch_close(self: &Arc<Self>, generation: u32, session: Arc<dyn Session>) {
        let weak = Arc::downgrade(self);
        let task = spawn(async move {
            let reason = session.closed().await;
            if let Some(inner) = weak.upgrade() {
                inner.on_route_closed(generation, reason);
            }
        });
        self.spawn_task(task);
    }

    /// A route's session closed (or failed to open a stream).
    pub fn on_route_closed(self: &Arc<Self>, generation: u32, reason: CloseReason) {
        let now = Instant::now();
        let mut effects = Effects::default();
        let peer_closed_link;
        {
            let mut state = lock(&self.state);
            if state.closed.is_some() {
                return;
            }
            let Some(route) = state.routes.remove(&generation) else {
                return;
            };
            log::debug!(
                "link={} route={generation}: {} closed: {reason}",
                self.stable_id,
                route.backend
            );
            Self::retire(&mut state, &route);
            let was_current = state.current == Some(generation);
            let report = route.report(was_current, now);
            effects.events.push(LinkEvent::RouteClosed {
                route: report.clone(),
                reason: reason.clone(),
            });
            peer_closed_link = matches!(
                reason,
                CloseReason::ApplicationClosed { code, .. }
                    if code != ROUTE_RETIRED && code != LINK_LOST
            ) && route.draining.is_none();
            state.last_reason = Some(reason.clone());
            effects.stop.push((route, ROUTE_RETIRED, Vec::new()));
            effects.changed = true;
            if !peer_closed_link && was_current {
                state.current = None;
                let mut from = Some(LinkRoute {
                    current: false,
                    ..report
                });
                if let Some((next, _)) = self.best(&state, None, now) {
                    self.make_current(
                        &mut state,
                        next,
                        from.take(),
                        SwitchReason::Failover,
                        None,
                        now,
                        &mut effects,
                    );
                } else {
                    log::debug!(
                        "link={} route={generation}: the current route closed and no other is left",
                        self.stable_id
                    );
                    state.lost_since = Some(now);
                    effects.lost = true;
                }
            }
            drop(state);
        }
        if peer_closed_link {
            self.apply(effects);
            self.close(reason, LINK_LOST, b"peer closed the link");
            return;
        }
        self.apply(effects);
    }

    fn on_control(self: &Arc<Self>, generation: u32, message: Control) {
        let now = Instant::now();
        let mut effects = Effects::default();
        {
            let mut state = lock(&self.state);
            if state.closed.is_some() || !state.routes.contains_key(&generation) {
                return;
            }
            match message {
                Control::Current if !self.is_dialer() => {
                    if state.current != Some(generation) {
                        self.make_current(
                            &mut state,
                            generation,
                            None,
                            SwitchReason::Peer,
                            None,
                            now,
                            &mut effects,
                        );
                    }
                }
                Control::Draining if !self.is_dialer() => {
                    if let Some(route) = state.routes.get_mut(&generation)
                        && route.draining.is_none()
                    {
                        route.draining = Some(now);
                        effects.events.push(LinkEvent::RouteDraining {
                            route: route.report(false, now),
                        });
                    }
                    if state.current == Some(generation)
                        && let Some((next, _)) = self.best(&state, Some(generation), now)
                    {
                        self.make_current(
                            &mut state,
                            next,
                            None,
                            SwitchReason::Peer,
                            None,
                            now,
                            &mut effects,
                        );
                    }
                    self.check_drained(&mut state);
                }
                Control::Drained { opened, accepted } if self.is_dialer() => {
                    if let Some(route) = state.routes.get_mut(&generation) {
                        route.peer_drained = Some((opened, accepted));
                    }
                    self.retire_drained(&mut state, now, &mut effects);
                }
                Control::Report {
                    throttled,
                    throughput,
                } => {
                    if let Some(route) = state.routes.get_mut(&generation) {
                        self.on_peer_report(route, throttled, throughput, &mut effects);
                    }
                }
                Control::Decision(decision) if !self.is_dialer() => {
                    self.on_peer_decision(&mut state, *decision, now, &mut effects);
                }
                Control::Evidence(evidence) => {
                    self.on_peer_evidence(&mut state, generation, *evidence, now, &mut effects);
                }
                _ => {}
            }
        }
        self.apply(effects);
    }

    /// The peer reported what it measures on `route`: its throughput, and
    /// whether it is throttled, recorded (as the peer's) when that changes.
    fn on_peer_report(
        &self,
        route: &mut Route,
        throttled: bool,
        throughput: Option<u64>,
        effects: &mut Effects,
    ) {
        let generation = route.id;
        if route.remote == (throttled, throughput) {
            return;
        }
        log::trace!(
            "link={} route={generation}: the peer measures {throughput:?} B/s, throttled: {throttled}",
            self.stable_id
        );
        let was_throttled = route.remote.0;
        route.remote = (throttled, throughput);
        if throttled && !was_throttled {
            let evidence = route
                .peer_evidence
                .clone()
                .unwrap_or_else(|| ThrottleEvidence {
                    source: ThrottleSource::Peer,
                    rates: throughput.into_iter().collect(),
                    rtt: route.info.rtt,
                    min_rtt: route.meter.min_rtt(),
                    hold: Duration::ZERO,
                    strikes: 0,
                });
            log::debug!(
                "link={} route={generation}: {} throttled, the peer reports ({evidence:?})",
                self.stable_id,
                route.backend
            );
            route.peer_throttle = Some(evidence.clone());
            self.hub.throttled(&route.backend);
            effects.events.push(LinkEvent::Throttled {
                route: generation,
                evidence,
            });
        } else if !throttled && was_throttled {
            log::debug!(
                "link={} route={generation}: {} no longer throttled, the peer reports",
                self.stable_id,
                route.backend
            );
            route.peer_throttle = None;
            route.peer_evidence = None;
            effects.events.push(LinkEvent::Unthrottled {
                route: generation,
                source: ThrottleSource::Peer,
            });
        } else if route.peer_evidence.is_none()
            && let Some(evidence) = &mut route.peer_throttle
        {
            evidence.rates = throughput.into_iter().collect();
        }
    }

    /// The acceptor tells the dialer when a draining route has no streams
    /// left, with how many it opened and accepted there; again whenever
    /// those counts change (a stream it had not seen yet arrived and
    /// finished).
    fn check_drained(&self, state: &mut State) {
        if self.is_dialer() {
            return;
        }
        for route in state.routes.values_mut() {
            if route.draining.is_none() || route.counters.open.load(Ordering::Acquire) != 0 {
                continue;
            }
            let counts = (
                route.counters.opened.load(Ordering::Acquire),
                route.counters.accepted.load(Ordering::Acquire),
            );
            if route.drained_sent != Some(counts) {
                route.drained_sent = Some(counts);
                route.send(Control::Drained {
                    opened: counts.0,
                    accepted: counts.1,
                });
            }
        }
    }

    /// The dialer closes draining routes whose streams are all done on both
    /// sides (the acceptor's latest `Drained` accounts for every stream this
    /// side opened and accepted there), or whose drain time is up; one still
    /// throttled is kept as a standby instead, so its throttle hold lasts.
    fn retire_drained(&self, state: &mut State, now: Instant, effects: &mut Effects) {
        if !self.is_dialer() {
            return;
        }
        let done: Vec<u32> = state
            .routes
            .iter()
            .filter(|(_, route)| {
                route.draining.is_some_and(|since| {
                    let counters = &route.counters;
                    let both_done = route.peer_drained.is_some_and(|(opened, accepted)| {
                        accepted == counters.opened.load(Ordering::Acquire)
                            && opened == counters.accepted.load(Ordering::Acquire)
                    }) && counters.open.load(Ordering::Acquire) == 0;
                    both_done
                        || self
                            .policy
                            .drain
                            .is_some_and(|drain| now.duration_since(since) >= drain)
                })
            })
            .map(|(id, _)| *id)
            .collect();
        for id in done {
            // A throttled route stays, as a standby, until its hold ends: retired, it would be
            // redialed and come back measured afresh (unthrottled), and the link would return to
            // the relay it left. Its streams are gone; it carries none unless chosen again.
            if let Some(route) = state.routes.get_mut(&id)
                && route.throttled(now)
            {
                log::debug!(
                    "link={} route={id}: {} drained; kept while throttled",
                    self.stable_id,
                    route.backend
                );
                route.draining = None;
                route.peer_drained = None;
                effects.changed = true;
                continue;
            }
            if let Some(route) = state.routes.remove(&id) {
                log::debug!(
                    "link={} route={id}: {} drained; retiring it",
                    self.stable_id,
                    route.backend
                );
                Self::retire(state, &route);
                effects.events.push(LinkEvent::RouteClosed {
                    route: route.report(false, now),
                    reason: CloseReason::LocallyClosed,
                });
                effects
                    .stop
                    .push((route, ROUTE_RETIRED, b"route retired".to_vec()));
                effects.changed = true;
            }
        }
    }

    /// One policy interval: measure every route, report, drain, and (the
    /// dialer) switch and redial.
    fn tick(self: &Arc<Self>) {
        let now = Instant::now();
        let mut effects = Effects::default();
        {
            let mut state = lock(&self.state);
            if state.closed.is_some() {
                return;
            }
            // A writer holding data back during the interval holds it back
            // from the current route, where its next bytes go.
            let (held, reports) = self.held_back.read();
            let held_back = held > 0 || reports != state.held_back_reports;
            state.held_back_reports = reports;
            let current = state.current;
            for (id, route) in &mut state.routes {
                (route.info, route.paths) = route_info(&route.backend, route.session.as_ref());
                if route.saw_kind(&route.info.kind.clone()) {
                    log::debug!(
                        "link={} route={id}: {} went direct",
                        self.stable_id,
                        route.backend
                    );
                    self.hub.went_direct(&route.backend);
                }
                let strikes = route.meter.strikes();
                route.meter.sample(
                    now,
                    &route.info,
                    &route.counters,
                    held_back && current == Some(*id),
                );
                if route.meter.strikes() > strikes
                    && let Some(evidence) = route.meter.evidence(now)
                {
                    log::debug!(
                        "link={} route={id}: {} throttled ({evidence:?})",
                        self.stable_id,
                        route.backend
                    );
                    route.throttle_reported = true;
                    self.hub.throttled(&route.backend);
                    if route.shared & CAP_THROTTLE_EVIDENCE != 0 {
                        // Ahead of the report that it is throttled.
                        route.send(Control::Evidence(Box::new(evidence.clone())));
                    }
                    effects.events.push(LinkEvent::Throttled {
                        route: *id,
                        evidence,
                    });
                } else if route.throttle_reported && !route.meter.is_throttled(now) {
                    log::debug!(
                        "link={} route={id}: {} no longer counts as throttled",
                        self.stable_id,
                        route.backend
                    );
                    route.throttle_reported = false;
                    effects.events.push(LinkEvent::Unthrottled {
                        route: *id,
                        source: ThrottleSource::Local,
                    });
                }
                let report = (route.meter.is_throttled(now), route.meter.throughput());
                if route.reported != Some(report) {
                    route.reported = Some(report);
                    route.send(Control::Report {
                        throttled: report.0,
                        throughput: report.1,
                    });
                }
            }
            self.check_drained(&mut state);
            self.retire_drained(&mut state, now, &mut effects);
            if self.is_dialer() {
                self.consider_switch(&mut state, now, &mut effects);
                Self::share_decision(&mut state, false);
                self.consider_redial(&mut state, now, &mut effects);
            }
            drop(state);
        }
        self.apply(effects);
    }

    /// Move to a candidate that has beaten the current route by the
    /// policy's margin for its settle time, recording the decision.
    fn consider_switch(&self, state: &mut State, now: Instant, effects: &mut Effects) {
        let Some(current) = state.current else {
            return;
        };
        // The current route is scored among all the live routes; each
        // challenger among the challengers, so relative criteria (latency,
        // throughput) rank it against the other alternatives.
        let mut candidates = self.scored(state, false, Some(current), now);
        let challenger = candidates
            .first()
            .map(|candidate| (candidate.route, candidate.total));
        let incumbent = self
            .scored(state, false, None, now)
            .into_iter()
            .find(|candidate| candidate.route == current);
        let (current_score, current_throttled) =
            incumbent.as_ref().map_or((0.0, false), |candidate| {
                (candidate.total, candidate.throttled)
            });
        candidates.extend(incumbent);
        candidates.sort_by(|a, b| b.total.total_cmp(&a.total).then(a.route.cmp(&b.route)));
        let outcome = match challenger {
            Some((best, best_score)) if self.policy.beats(best_score, current_score) => {
                match state.challenger {
                    Some((challenger, since)) if challenger == best => {
                        let held = now.duration_since(since);
                        if held >= self.policy.settle {
                            None
                        } else {
                            Some(DecisionOutcome::Settling {
                                remaining: self.policy.settle.saturating_sub(held),
                            })
                        }
                    }
                    _ => {
                        state.challenger = Some((best, now));
                        Some(DecisionOutcome::Settling {
                            remaining: self.policy.settle,
                        })
                    }
                }
            }
            Some((_, best_score)) if best_score > current_score => {
                state.challenger = None;
                Some(DecisionOutcome::NotBetterEnough {
                    improvement: if current_score.abs() > f64::EPSILON {
                        (best_score - current_score) / current_score.abs()
                    } else {
                        best_score - current_score
                    },
                })
            }
            _ => {
                state.challenger = None;
                Some(DecisionOutcome::Keep)
            }
        };
        if let Some(outcome) = outcome {
            let current = Some(current);
            self.note_decision(state, candidates, current, current, outcome, effects);
            return;
        }
        let Some((best, best_score)) = challenger else {
            return;
        };
        log::debug!(
            "link={} route={best}: scored {best_score:.2} over route={current}'s {current_score:.2} for {:?}",
            self.stable_id,
            self.policy.settle
        );
        if let Some(old) = state.routes.get_mut(&current) {
            old.draining = Some(now);
            old.send(Control::Draining);
        }
        let from = state
            .routes
            .get(&current)
            .map(|route| route.report(false, now));
        let reason = if current_throttled {
            SwitchReason::Throttled
        } else {
            SwitchReason::Better
        };
        self.make_current(
            state,
            best,
            from.clone(),
            reason,
            Some(candidates),
            now,
            effects,
        );
        if let Some(route) = from {
            effects.events.push(LinkEvent::RouteDraining {
                route: LinkRoute {
                    draining: true,
                    ..route
                },
            });
        }
    }

    /// Redial (at [`REDIAL_INTERVAL`]) backends that could reach the peer
    /// but have no live route.
    fn consider_redial(&self, state: &mut State, now: Instant, effects: &mut Effects) {
        let Some(dialer) = &self.dialer else {
            return;
        };
        if state.lost_since.is_some() {
            return;
        }
        let since = *state.last_redial.get_or_insert(now);
        if now.duration_since(since) < REDIAL_INTERVAL {
            return;
        }
        state.last_redial = Some(now);
        for backend in &dialer.backends {
            let name = backend.name();
            let live = state
                .routes
                .values()
                .any(|route| route.backend == name && route.draining.is_none());
            if live || state.dialing.contains(name) || state.routes.len() >= MAX_ROUTES {
                continue;
            }
            match backend.reachability(&dialer.addr) {
                Ok(hints) => effects.redial.push((backend.clone(), hints)),
                Err(reason) => effects.redial_skipped.push((name.to_string(), reason)),
            }
        }
    }

    /// Redial `backends` (with the hints each would use) for this link in
    /// the background, as one connector attempt that also reports the
    /// backends `skipped`.
    fn redial(
        self: &Arc<Self>,
        backends: Vec<(Arc<dyn Backend>, Vec<AddrHint>)>,
        skipped: Vec<(String, String)>,
    ) {
        let Some(dialer) = self.dialer.clone() else {
            return;
        };
        let backends: Vec<(Arc<dyn Backend>, Vec<AddrHint>)> = {
            let mut state = lock(&self.state);
            backends
                .into_iter()
                .filter(|(backend, _)| state.dialing.insert(backend.name().to_string()))
                .collect()
        };
        if backends.is_empty() {
            return;
        }
        let attempt = Arc::new(Attempt::start(
            &self.hub,
            Some(self.stable_id),
            &dialer.addr,
            &self.protocol,
        ));
        log::debug!(
            "link={} attempt={}: redialing {} backends without a route",
            self.stable_id,
            attempt.number,
            backends.len()
        );
        for (backend, reason) in skipped {
            attempt.skipped(&backend, reason);
        }
        for (backend, hints) in &backends {
            attempt.dialing(backend.name(), hints.clone());
        }
        for (backend, _) in backends {
            let weak = Arc::downgrade(self);
            let (dialer, attempt) = (dialer.clone(), attempt.clone());
            let (id, link, protocol) = (self.id, self.stable_id, self.protocol.clone());
            let task = spawn(async move {
                let _ = dial_into(
                    &weak,
                    &dialer,
                    &backend,
                    &attempt,
                    (id, link),
                    &protocol,
                    false,
                )
                .await;
                if let Some(inner) = weak.upgrade() {
                    lock(&inner.state).dialing.remove(backend.name());
                }
            });
            self.spawn_task(task);
        }
    }

    /// The link has no route left: the dialer redials with backoff, the
    /// acceptor waits for it; either closes the link when nothing comes back
    /// within the policy's [`RoutePolicy::reconnect_window`], and the dialer
    /// at once when the peer answers that it no longer has the link (it was
    /// restarted, say): no redial could bring it back, and what waits for a
    /// route on it could be using a new link.
    ///
    /// Every channel a redial brings up joins the link (the first as its
    /// current route, later ones as standbys or closed as redundant with
    /// [`ROUTE_RETIRED`]): none is dropped, which would close it with code 0
    /// and make the peer close the whole link.
    fn start_reconnect(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let dialer = self.dialer.clone();
        let window = self.policy.reconnect_window;
        let task = spawn(async move {
            let deadline = Instant::now() + window;
            let mut backoff = RECONNECT_BACKOFF_MIN;
            loop {
                if let Some(dialer) = &dialer
                    && !Self::reconnect_round(&weak, dialer).await
                {
                    return;
                }
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                {
                    let state = lock(&inner.state);
                    if state.closed.is_some() || state.current.is_some() {
                        return;
                    }
                }
                let now = Instant::now();
                if now >= deadline {
                    let reason = lock(&inner.state)
                        .last_reason
                        .clone()
                        .unwrap_or(CloseReason::TimedOut);
                    log::debug!(
                        "link={}: no route came back within {window:?}",
                        inner.stable_id
                    );
                    inner.close(reason, LINK_LOST, b"no route left");
                    return;
                }
                let wait = if dialer.is_some() {
                    backoff.min(deadline.duration_since(now))
                } else {
                    deadline.duration_since(now)
                };
                let mut changed = inner.changed.subscribe();
                drop(inner);
                let _ = timeout(wait, changed.changed()).await;
                backoff = (backoff * 2).min(RECONNECT_BACKOFF_MAX);
            }
        });
        self.spawn_task(task);
    }

    /// One round of the dialer's reconnect: dial every backend that could
    /// reach the peer, as one connector attempt, until a route is back or
    /// every dial ended. `false` once the link is gone.
    ///
    /// Every channel a redial brings up joins the link (the first as its
    /// current route, later ones as standbys or closed as redundant).
    async fn reconnect_round(weak: &Weak<Self>, dialer: &Arc<Dialer>) -> bool {
        let Some(inner) = weak.upgrade() else {
            return false;
        };
        let (id, link, protocol) = (inner.id, inner.stable_id, inner.protocol.clone());
        let attempt = Arc::new(Attempt::start(
            &inner.hub,
            Some(inner.stable_id),
            &dialer.addr,
            &protocol,
        ));
        inner.recorder.record(LinkEvent::Reconnecting {
            attempt: attempt.number,
        });
        log::debug!(
            "link={} attempt={}: no route left; redialing",
            inner.stable_id,
            attempt.number
        );
        drop(inner);
        let reachable = attempt.reachable(&dialer.backends, &dialer.addr);
        if reachable.is_empty() {
            attempt.finish(
                None,
                Some(ConnectError::dial(format!(
                    "no backend can reach {}",
                    dialer.addr.id.fmt_short()
                ))),
            );
        }
        let done = Arc::new(Queue::new(None));
        for (backend, _) in &reachable {
            let (dialer, backend, done, protocol, weak, attempt) = (
                dialer.clone(),
                backend.clone(),
                done.clone(),
                protocol.clone(),
                weak.clone(),
                attempt.clone(),
            );
            // Detached: a dial that finishes after the link is back still
            // hands its channel to the link.
            spawn(async move {
                let _ = dial_into(
                    &weak,
                    &dialer,
                    &backend,
                    &attempt,
                    (id, link),
                    &protocol,
                    false,
                )
                .await;
                done.push(());
            });
        }
        for _ in 0..reachable.len() {
            if done.pop().await.is_none() {
                break;
            }
            let Some(inner) = weak.upgrade() else {
                return false;
            };
            if lock(&inner.state).current.is_some() {
                break;
            }
            if attempt.found_link_unknown() && inner.close_forgotten() {
                return false;
            }
        }
        true
    }

    /// Close the link because the peer no longer has it; `false` (leaving it
    /// as it is) when it has a route.
    fn close_forgotten(&self) -> bool {
        let reason = {
            let state = lock(&self.state);
            state.last_reason.clone().unwrap_or(CloseReason::Reset)
        };
        log::debug!("link={}: the peer no longer has it", self.stable_id);
        self.close_if(reason, LINK_LOST, b"the peer lost the link", |state| {
            state.current.is_none()
        })
    }

    /// Close the link: every route with `code`, and the link with `reason`.
    pub fn close(&self, reason: CloseReason, code: u64, message: &[u8]) {
        self.close_if(reason, code, message, |_| true);
    }

    /// Close the link as [`Self::close`] does if its state is as `wanted`
    /// says; whether it is closed now.
    fn close_if(
        &self,
        reason: CloseReason,
        code: u64,
        message: &[u8],
        wanted: impl FnOnce(&State) -> bool,
    ) -> bool {
        let (routes, opened) = {
            let mut state = lock(&self.state);
            if state.closed.is_some() {
                return true;
            }
            if !wanted(&state) {
                return false;
            }
            state.closed = Some(reason.clone());
            state.current = None;
            let routes = std::mem::take(&mut state.routes);
            for route in routes.values() {
                Self::retire(&mut state, route);
            }
            (routes, state.established)
        };
        log::debug!("link={}: closed: {reason}", self.stable_id);
        for route in routes.into_values() {
            route.stop(code, message);
        }
        self.record(LinkEvent::Closed {
            reason: reason.clone(),
        });
        self.recorder.close();
        if opened {
            self.hub.record(ConnectorEvent::LinkClosed {
                link: self.stable_id,
                reason: reason.clone(),
            });
        }
        self.events.close();
        self.incoming.close();
        self.datagrams.close();
        self.closed.send_replace(Some(reason));
        self.notify_changed();
        for task in lock(&self.tasks).drain(..) {
            task.abort();
        }
        if let Some(registry) = self.registry.upgrade() {
            registry.remove(self);
        }
        true
    }

    /// Open a stream on the current route, waiting for one while the link
    /// has none; with the route's id.
    pub async fn open_bi(
        self: &Arc<Self>,
    ) -> Result<(u32, BoxSendStream, BoxRecvStream), CloseReason> {
        loop {
            let mut changed = self.changed.subscribe();
            let target = {
                let state = lock(&self.state);
                if let Some(reason) = &state.closed {
                    return Err(reason.clone());
                }
                state.current.and_then(|id| {
                    state.routes.get(&id).map(|route| {
                        (
                            id,
                            route.session.clone(),
                            route.counters.clone(),
                            Reservation::new(&route.counters),
                        )
                    })
                })
            };
            let Some((id, session, counters, reservation)) = target else {
                let _ = changed.changed().await;
                continue;
            };
            match session.open_bi().await {
                Ok((send, recv)) => {
                    counters.opened.fetch_add(1, Ordering::AcqRel);
                    let (send, recv) = reservation.wrap(send, recv);
                    return Ok((id, send, recv));
                }
                Err(reason) => {
                    drop(reservation);
                    self.on_route_closed(id, reason);
                }
            }
        }
    }

    /// The next stream the peer opened, on any route; with the route's id.
    pub async fn accept_bi(&self) -> Result<(u32, BoxSendStream, BoxRecvStream), CloseReason> {
        self.incoming
            .pop()
            .await
            .ok_or_else(|| self.close_reason().unwrap_or(CloseReason::LocallyClosed))
    }

    /// The largest datagram the current route carries.
    pub fn max_datagram_size(&self) -> Option<usize> {
        let state = lock(&self.state);
        state
            .current
            .and_then(|id| state.routes.get(&id))
            .and_then(|route| route.session.max_datagram_size())
    }

    /// Send a datagram on the current route. While the link has no route it
    /// is dropped, as an unreliable datagram may be. A current route found
    /// closed is failed over from first.
    pub fn send_datagram(self: &Arc<Self>, data: Vec<u8>) -> Result<(), DatagramError> {
        let mut data = Some(data);
        loop {
            let target = {
                let state = lock(&self.state);
                if let Some(reason) = &state.closed {
                    return Err(DatagramError::Closed(reason.clone()));
                }
                state.current.and_then(|id| {
                    state
                        .routes
                        .get(&id)
                        .map(|route| (id, route.session.clone(), route.counters.clone()))
                })
            };
            let Some((id, session, counters)) = target else {
                return Ok(());
            };
            if let Some(reason) = session.close_reason() {
                self.on_route_closed(id, reason);
                continue;
            }
            session.send_datagram(data.take().unwrap_or_default())?;
            counters.datagrams_sent.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
    }

    /// The next datagram from any route.
    pub async fn read_datagram(self: &Arc<Self>) -> Result<Vec<u8>, DatagramError> {
        {
            let mut state = lock(&self.state);
            if let Some(reason) = &state.closed {
                return Err(DatagramError::Closed(reason.clone()));
            }
            self.datagrams_wanted.store(true, Ordering::Release);
            let mut supported = state.routes.is_empty();
            for route in state.routes.values_mut() {
                if route.session.max_datagram_size().is_some() {
                    supported = true;
                }
                if !route.datagram_pump {
                    route.datagram_pump = true;
                    let pump = self.datagram_pump(&route.session, &route.counters);
                    route.tasks.push(pump);
                }
            }
            drop(state);
            if !supported {
                return Err(DatagramError::Unsupported);
            }
        }
        self.datagrams.pop().await.ok_or_else(|| {
            DatagramError::Closed(self.close_reason().unwrap_or(CloseReason::LocallyClosed))
        })
    }

    /// The next actionable event.
    pub async fn next_event(&self) -> Result<LinkEvent, CloseReason> {
        self.events
            .pop()
            .await
            .ok_or_else(|| self.close_reason().unwrap_or(CloseReason::LocallyClosed))
    }

    /// Wait until the link closes.
    pub async fn closed(&self) -> CloseReason {
        let mut closed = self.closed.subscribe();
        let result = closed
            .wait_for(Option::is_some)
            .await
            .map(|reason| (*reason).clone());
        match result {
            Ok(Some(reason)) => reason,
            _ => CloseReason::LocallyClosed,
        }
    }
}

impl Drop for LinkInner {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if state.closed.is_none() {
            let opened = state.established;
            for route in std::mem::take(&mut state.routes).into_values() {
                route.stop(0, b"link dropped");
            }
            log::debug!("link={}: dropped", self.stable_id);
            self.recorder.record(LinkEvent::Closed {
                reason: CloseReason::LocallyClosed,
            });
            if opened {
                self.hub.record(ConnectorEvent::LinkClosed {
                    link: self.stable_id,
                    reason: CloseReason::LocallyClosed,
                });
            }
        }
        self.recorder.close();
        self.incoming.close();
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

/// Dial a channel for the link `weak` (whose id is `id`, and stable id
/// `link`) through `backend`, add it to the link, and record how the dial
/// ended under `attempt`.
///
/// # Errors
///
/// * Why the dial failed, or that the link closed meanwhile
#[allow(clippy::too_many_arguments)] // The dial's context, passed once.
pub async fn dial_into(
    weak: &Weak<LinkInner>,
    dialer: &Dialer,
    backend: &Arc<dyn Backend>,
    attempt: &Attempt,
    (id, link): (LinkId, u64),
    protocol: &[u8],
    may_create: bool,
) -> Result<(), ConnectError> {
    let result = dial_channel(dialer, backend, attempt, id, protocol, may_create).await;
    let result = match (result, weak.upgrade()) {
        (Ok(joined), Some(inner)) => {
            if inner.add_route(joined) {
                Ok(inner.stable_id)
            } else {
                Err(ConnectError::dial("the link closed"))
            }
        }
        (Ok(joined), None) => {
            joined.session.close(ROUTE_RETIRED, b"link closed");
            log::debug!(
                "link={link} route={}: closing a channel from {}: the link is gone",
                joined.generation,
                joined.backend
            );
            attempt.record(ConnectorEvent::RouteRefused {
                link,
                backend: joined.backend,
                route: joined.generation,
                reason: "the link is gone".to_string(),
            });
            Err(ConnectError::dial("the link closed"))
        }
        (Err(error), _) => Err(error),
    };
    attempt.dial_done(result.clone());
    result.map(|_| ())
}

/// Dial one channel for link `id` through `backend` and run the dialer's
/// side of the link handshake on it, recording how the dial went under
/// `attempt` (whose [`Attempt::dialing`] the caller recorded).
pub async fn dial_channel(
    dialer: &Dialer,
    backend: &Arc<dyn Backend>,
    attempt: &Attempt,
    id: LinkId,
    protocol: &[u8],
    may_create: bool,
) -> Result<Joined, ConnectError> {
    let generation = dialer.next_generation.fetch_add(1, Ordering::Relaxed);
    let name = backend.name();
    let mut dial = DialRecord {
        attempt,
        backend: name,
        generation,
        started: Instant::now(),
        ended: false,
    };
    let channel = async {
        let channel = backend
            .dial(
                &dialer.addr,
                &link_protocol(protocol),
                &dialer.limits,
                &DialContext::for_attempt(attempt.number),
            )
            .await?;
        let session: Arc<dyn Session> = match channel {
            Channel::Session(session) => Arc::from(session),
            // A pipe's handshake is the connector's own: it carries links
            // only, so it names the application's protocol.
            Channel::Pipe {
                pipe,
                security,
                route,
            } => Arc::from(
                crate::upgrade::dial_with(
                    pipe,
                    security,
                    route,
                    &dialer.secret,
                    dialer.addr.id,
                    protocol,
                    &UpgradeConfig::default().with_limits(&dialer.limits),
                )
                .await?,
            ),
        };
        Ok::<_, ConnectError>(session)
    };
    let session = match channel.await {
        Ok(session) => session,
        Err(error) => return Err(dial.failed(error)),
    };
    if session.peer() != dialer.addr.id {
        session.close(ROUTE_RETIRED, b"wrong peer");
        return Err(dial.failed(ConnectError::handshake(
            format!(
                "{name} reached {} instead of {}",
                session.peer().fmt_short(),
                dialer.addr.id.fmt_short()
            ),
            None,
        )));
    }
    dial.connected(session.as_ref());
    let hello = Control::Hello {
        version: VERSION,
        link: id,
        generation,
        may_create,
        capabilities: dialer.capabilities,
    };
    match timeout(
        HANDSHAKE_TIMEOUT,
        link_handshake(session.as_ref(), hello, attempt),
    )
    .await
    {
        Ok(Ok((control, capabilities))) => {
            dial.ended = true;
            Ok(Joined {
                backend: name.to_string(),
                session,
                generation,
                control,
                attempt: Some(attempt.number),
                capabilities,
            })
        }
        Ok(Err(error)) => {
            if !may_create && error.closed.as_ref().is_some_and(says_link_unknown) {
                attempt.link_is_unknown();
            }
            session.close(ROUTE_RETIRED, b"link handshake failed");
            Err(dial.failed(error))
        }
        Err(_) => {
            session.close(ROUTE_RETIRED, b"link handshake timed out");
            Err(dial.failed(ConnectError::handshake(
                "link handshake timed out",
                Some(CloseReason::TimedOut),
            )))
        }
    }
}

/// Records how one backend's dial for a connector attempt goes. Dropped
/// before the dial ended (the dial was cancelled: its link closed, say), it
/// records the dial as failed, so every `DialStarted` has an end.
struct DialRecord<'a> {
    attempt: &'a Attempt,
    backend: &'a str,
    generation: u32,
    started: Instant,
    ended: bool,
}

impl DialRecord<'_> {
    /// The dial produced a channel (its link handshake follows).
    fn connected(&self, session: &dyn Session) {
        let (route, _) = route_info(self.backend, session);
        let security = session.security();
        log::debug!(
            "attempt={} route={}: {} connected over {:?} ({}), {security:?}",
            self.attempt.number,
            self.generation,
            self.backend,
            route.kind,
            route.remote
        );
        self.attempt.record(ConnectorEvent::DialConnected {
            attempt: self.attempt.number,
            backend: self.backend.to_string(),
            route,
            security,
            elapsed: self.started.elapsed(),
        });
    }

    /// The dial failed with `error`.
    fn failed(&mut self, error: ConnectError) -> ConnectError {
        self.ended = true;
        log::debug!(
            "attempt={} route={}: {} failed: {error}",
            self.attempt.number,
            self.generation,
            self.backend
        );
        self.attempt.record(ConnectorEvent::DialFailed {
            attempt: self.attempt.number,
            backend: self.backend.to_string(),
            error: error.clone(),
            elapsed: self.started.elapsed(),
        });
        error
    }
}

impl Drop for DialRecord<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.failed(ConnectError::dial("cancelled: the dial was abandoned"));
        }
    }
}

/// The dialer's side of a channel's link handshake: send `hello` on a new
/// control stream and read the acceptor's answer: the control stream and
/// the acceptor's capabilities. `attempt` hears when the acceptor does not
/// have the link.
async fn link_handshake(
    session: &dyn Session,
    hello: Control,
    attempt: &Attempt,
) -> Result<((BoxSendStream, BoxRecvStream), u32), ConnectError> {
    let (mut send, mut recv) = session.open_bi().await.map_err(|reason| {
        ConnectError::handshake(format!("link handshake: {reason}"), Some(reason))
    })?;
    if let Err(error) = hello.write(&mut send).await {
        return Err(ConnectError::handshake(
            format!("link handshake: {error}"),
            peer_close(session).await,
        ));
    }
    match Control::read(&mut recv).await {
        Ok(Some(Control::Ack {
            status: AckStatus::Accepted,
            capabilities,
        })) => Ok(((send, recv), capabilities)),
        Ok(Some(Control::Ack {
            status: AckStatus::UnknownLink,
            ..
        })) => {
            attempt.link_is_unknown();
            Err(ConnectError::handshake(
                "the peer no longer has this link",
                None,
            ))
        }
        Ok(Some(Control::Ack {
            status: AckStatus::Busy,
            ..
        })) => Err(ConnectError::handshake(
            "the peer has too many new links waiting",
            None,
        )),
        Ok(Some(Control::Ack {
            status: AckStatus::UnsupportedVersion,
            ..
        })) => Err(ConnectError::handshake(
            "the peer speaks no link version this side does",
            Some(CloseReason::VersionMismatch),
        )),
        Ok(_) => Err(ConnectError::handshake(
            "link handshake: no answer",
            peer_close(session).await,
        )),
        Err(error) => Err(ConnectError::handshake(
            format!("link handshake: {error}"),
            peer_close(session).await,
        )),
    }
}

/// Whether an acceptor that closed a channel for `reason`, after a hello for an
/// existing link, does not have that link ([`LINK_REFUSED`]).
fn says_link_unknown(reason: &CloseReason) -> bool {
    matches!(
        reason,
        CloseReason::ApplicationClosed { code, reason }
            if *code == ROUTE_RETIRED && reason == LINK_REFUSED
    )
}

/// How long a dialer whose handshake got no answer waits for the session's
/// close reason: a peer that refuses a channel (an
/// [`Admission`](crate::admission::Admission)'s refusal) closes it with
/// one instead of answering.
const REFUSAL_GRACE: Duration = Duration::from_secs(1);

/// Why `session` closed, waiting up to [`REFUSAL_GRACE`] for it to.
async fn peer_close(session: &dyn Session) -> Option<CloseReason> {
    if let Some(reason) = session.close_reason() {
        return Some(reason);
    }
    timeout(REFUSAL_GRACE, session.closed()).await.ok()
}

/// How informative a dial error is: the furthest-along failure says most.
pub const fn error_rank(error: &ConnectError) -> u8 {
    match (error.stage, &error.closed) {
        (ConnectStage::Handshake, Some(_)) => 2,
        (ConnectStage::Handshake, None) => 1,
        (ConnectStage::Dial, _) => 0,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use pretty_assertions::assert_eq;
    use switchy_p2p::{ConnectionEvent, Details, Observed, RouteInfo, RouteKind};

    use switchy_async::time::Instant;

    use super::{LinkInner, PEER_DECISION_GAP, PEER_EVENT_BURST, State, started_kind};

    fn path(kind: RouteKind) -> RouteInfo {
        RouteInfo {
            kind,
            remote: String::new(),
            rtt: None,
            selected: true,
            stats: None,
            details: Details::new(),
        }
    }

    fn observed(event: ConnectionEvent) -> Observed<ConnectionEvent> {
        Observed {
            seq: 0,
            at: SystemTime::UNIX_EPOCH,
            uptime: Duration::ZERO,
            event,
        }
    }

    fn relayed() -> RouteKind {
        RouteKind::Relayed {
            relay: "relay".to_string(),
        }
    }

    #[test]
    fn a_session_starts_as_its_first_selection_says() {
        // No selection recorded: as it is now.
        assert_eq!(started_kind(&RouteKind::Direct, &[]), RouteKind::Direct);
        // Punched through before it joined: it started relayed.
        let punched = [
            observed(ConnectionEvent::PathOpened {
                path: path(relayed()),
            }),
            observed(ConnectionEvent::PathSelected {
                from: Some(path(relayed())),
                to: path(RouteKind::Direct),
                after: Duration::from_millis(5),
            }),
        ];
        assert_eq!(started_kind(&RouteKind::Direct, &punched), relayed());
        // A first selection with nothing before it: what it selected.
        let first = [observed(ConnectionEvent::PathSelected {
            from: None,
            to: path(relayed()),
            after: Duration::ZERO,
        })];
        assert_eq!(started_kind(&RouteKind::Direct, &first), relayed());
    }

    /// The peer's messages record at most a burst of events at once, then
    /// one per gap, and a long quiet refills no more than the burst.
    #[test_log::test(switchy_async::test)]
    async fn the_peers_events_are_a_burst_then_one_per_gap() {
        let mut state = State::default();
        let now = Instant::now();
        for _ in 0..PEER_EVENT_BURST {
            assert!(LinkInner::peer_event_allowed(&mut state, now));
        }
        assert!(!LinkInner::peer_event_allowed(&mut state, now));
        let next = now + PEER_DECISION_GAP;
        assert!(LinkInner::peer_event_allowed(&mut state, next));
        assert!(!LinkInner::peer_event_allowed(&mut state, next));
        let later = next + PEER_DECISION_GAP * 1000;
        for _ in 0..PEER_EVENT_BURST {
            assert!(LinkInner::peer_event_allowed(&mut state, later));
        }
        assert!(!LinkInner::peer_event_allowed(&mut state, later));
    }
}
