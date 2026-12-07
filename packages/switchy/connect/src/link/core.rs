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

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use switchy_async::sync::watch;
use switchy_async::task::{JoinHandle, spawn};
use switchy_async::time::{Instant, sleep, timeout};
use switchy_p2p::{
    CloseReason, ConnectError, ConnectStage, DatagramError, PeerAddr, PeerId, RouteInfo, RouteKind,
    SecretKey, TransportLimits,
};

use super::meter::Meter;
use super::queue::Queue;
use super::registry::Registry;
use super::stream::{Counters, Reservation};
use super::wire::{AckStatus, Control, LinkId, VERSION};
use super::{LinkEvent, LinkRoute};
use crate::backend::{Backend, BoxRecvStream, BoxSendStream, Channel, Session};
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

/// Events kept for a caller that does not read them; older ones are dropped.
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
    ) -> Self {
        Self {
            addr,
            secret,
            backends,
            limits,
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
}

struct Route {
    id: u32,
    backend: String,
    session: Arc<dyn Session>,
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
fn route_info(backend: &str, session: &dyn Session) -> (RouteInfo, Vec<RouteInfo>) {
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
}

/// Effects decided under the state lock and carried out after it.
#[derive(Default)]
struct Effects {
    events: Vec<LinkEvent>,
    stop: Vec<(Route, u64, Vec<u8>)>,
    changed: bool,
    lost: bool,
    redial: Vec<Arc<dyn Backend>>,
}

/// A link's shared state.
pub struct LinkInner {
    pub(super) id: LinkId,
    pub(super) stable_id: u64,
    pub(super) peer: PeerId,
    pub(super) protocol: Vec<u8>,
    policy: RoutePolicy,
    dialer: Option<Arc<Dialer>>,
    state: Mutex<State>,
    changed: watch::Sender<u64>,
    closed: watch::Sender<Option<CloseReason>>,
    events: Queue<LinkEvent>,
    incoming: Queue<(u32, BoxSendStream, BoxRecvStream)>,
    datagrams: Queue<Vec<u8>>,
    datagrams_wanted: AtomicBool,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    registry: Weak<Registry>,
}

impl LinkInner {
    /// A link with no routes yet; the dialer's when `dialer` is given.
    pub fn new(
        id: LinkId,
        stable_id: u64,
        peer: PeerId,
        protocol: Vec<u8>,
        policy: RoutePolicy,
        dialer: Option<Arc<Dialer>>,
        registry: Weak<Registry>,
    ) -> Arc<Self> {
        let inner = Arc::new(Self {
            id,
            stable_id,
            peer,
            protocol,
            policy,
            dialer,
            state: Mutex::new(State::default()),
            changed: watch::channel(0).0,
            closed: watch::channel(None).0,
            events: Queue::new(Some(EVENT_BACKLOG)),
            incoming: Queue::new(None),
            datagrams: Queue::new(Some(DATAGRAM_BACKLOG)),
            datagrams_wanted: AtomicBool::new(false),
            tasks: Mutex::new(Vec::new()),
            registry,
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

    fn apply(self: &Arc<Self>, effects: Effects) {
        for event in effects.events {
            self.events.push(event);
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
        for backend in effects.redial {
            self.spawn_dial(backend, false);
        }
    }

    /// Add a joined channel as a route. `false` (and the channel closed)
    /// when the link is closed.
    pub fn add_route(self: &Arc<Self>, joined: Joined) -> bool {
        let Joined {
            backend,
            session,
            generation,
            control: (control_send, control_recv),
        } = joined;
        let now = Instant::now();
        let mut effects = Effects::default();
        {
            let mut state = lock(&self.state);
            if state.closed.is_some() {
                drop(state);
                session.close(ROUTE_RETIRED, b"link closed");
                return false;
            }
            let duplicate = self.is_dialer()
                && state
                    .routes
                    .values()
                    .any(|route| route.backend == backend && route.draining.is_none());
            if duplicate
                || state.routes.len() >= MAX_ROUTES
                || state.routes.contains_key(&generation)
            {
                drop(state);
                log::debug!(
                    "link {}: closing a redundant channel from {backend}",
                    self.peer.fmt_short()
                );
                session.close(ROUTE_RETIRED, b"redundant route");
                return true;
            }
            let counters = Arc::new(Counters::default());
            let outbox = Arc::new(Queue::new(None));
            let (info, paths) = route_info(&backend, session.as_ref());
            let mut route = Route {
                id: generation,
                backend,
                session: session.clone(),
                counters: counters.clone(),
                outbox: outbox.clone(),
                draining: None,
                peer_drained: None,
                drained_sent: None,
                meter: Meter::default(),
                info,
                paths,
                remote: (false, None),
                reported: None,
                datagram_pump: false,
                tasks: Vec::new(),
            };
            route.meter.sample(now, &route.info, &counters);
            route.tasks = self.route_tasks(
                generation,
                &session,
                &counters,
                outbox,
                control_send,
                control_recv,
            );
            if self.datagrams_wanted.load(Ordering::Acquire) {
                route.tasks.push(self.datagram_pump(&session));
                route.datagram_pump = true;
            }
            state.routes.insert(generation, route);
            if state.current.is_none() {
                self.make_current(&mut state, generation, None, now, &mut effects);
            }
            drop(state);
            effects.changed = true;
        }
        self.watch_close(generation, session);
        self.apply(effects);
        true
    }

    /// Make `generation` the current route, recording a switch (unless it is
    /// the link's first route) from `from`.
    fn make_current(
        &self,
        state: &mut State,
        generation: u32,
        from: Option<LinkRoute>,
        now: Instant,
        effects: &mut Effects,
    ) {
        let previous = state.current.replace(generation);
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
                "link {}: switched to {} ({})",
                self.peer.fmt_short(),
                to.backend,
                to.route.remote
            );
            effects.events.push(LinkEvent::Switched { from, to });
        }
        state.established = true;
        effects.changed = true;
    }

    /// The best route by the policy, among the non-draining ones (or the
    /// draining ones when there are no others), other than `except`.
    fn best(&self, state: &State, except: Option<u32>, now: Instant) -> Option<(u32, f64)> {
        let pick = |draining: bool| {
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
            live.iter()
                .map(|(id, candidate)| (*id, self.policy.score(candidate, &all)))
                .fold(None, |best: Option<(u32, f64)>, (id, score)| match best {
                    Some((_, best_score)) if best_score >= score => best,
                    _ => Some((id, score)),
                })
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

    fn datagram_pump(self: &Arc<Self>, session: &Arc<dyn Session>) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        let session = session.clone();
        spawn(async move {
            while let Ok(datagram) = session.read_datagram().await {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                inner.datagrams.push(datagram);
            }
        })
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
                "link {}: route via {} closed: {reason}",
                self.peer.fmt_short(),
                route.backend
            );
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
                    self.make_current(&mut state, next, from.take(), now, &mut effects);
                } else {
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
                        self.make_current(&mut state, generation, None, now, &mut effects);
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
                        self.make_current(&mut state, next, None, now, &mut effects);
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
                        route.remote = (throttled, throughput);
                    }
                }
                _ => {}
            }
        }
        self.apply(effects);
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
    /// side opened and accepted there), or whose drain time is up.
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
            if let Some(route) = state.routes.remove(&id) {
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
            for route in state.routes.values_mut() {
                (route.info, route.paths) = route_info(&route.backend, route.session.as_ref());
                route.meter.sample(now, &route.info, &route.counters);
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
                self.consider_redial(&mut state, now, &mut effects);
            }
            drop(state);
        }
        self.apply(effects);
    }

    /// Move to a candidate that has beaten the current route by the
    /// policy's margin for its settle time.
    fn consider_switch(&self, state: &mut State, now: Instant, effects: &mut Effects) {
        let Some(current) = state.current else {
            return;
        };
        let live: Vec<(u32, Candidate)> = state
            .routes
            .iter()
            .filter(|(_, route)| route.draining.is_none())
            .map(|(id, route)| (*id, route.candidate(now)))
            .collect();
        let all: Vec<Candidate> = live
            .iter()
            .map(|(_, candidate)| candidate.clone())
            .collect();
        let score = |id: u32| {
            live.iter()
                .find(|(other, _)| *other == id)
                .map_or(0.0, |(_, candidate)| self.policy.score(candidate, &all))
        };
        let current_score = score(current);
        let Some((best, best_score)) = self.best(state, Some(current), now) else {
            state.challenger = None;
            return;
        };
        if !self.policy.beats(best_score, current_score) {
            state.challenger = None;
            return;
        }
        match state.challenger {
            Some((challenger, since)) if challenger == best => {
                if now.duration_since(since) >= self.policy.settle {
                    log::debug!(
                        "link {}: route {best} ({best_score:.2}) beat {current} ({current_score:.2}) for {:?}",
                        self.peer.fmt_short(),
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
                    self.make_current(state, best, from.clone(), now, effects);
                    if let Some(route) = from {
                        effects.events.push(LinkEvent::RouteDraining {
                            route: LinkRoute {
                                draining: true,
                                ..route
                            },
                        });
                    }
                }
            }
            _ => state.challenger = Some((best, now)),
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
            if !live
                && !state.dialing.contains(name)
                && state.routes.len() < MAX_ROUTES
                && backend.can_reach(&dialer.addr)
            {
                effects.redial.push(backend.clone());
            }
        }
    }

    /// Dial `backend` for this link in the background.
    fn spawn_dial(self: &Arc<Self>, backend: Arc<dyn Backend>, may_create: bool) {
        let Some(dialer) = self.dialer.clone() else {
            return;
        };
        if !lock(&self.state).dialing.insert(backend.name().to_string()) {
            return;
        }
        let weak = Arc::downgrade(self);
        let (id, protocol) = (self.id, self.protocol.clone());
        let task = spawn(async move {
            let result = dial_channel(&dialer, &backend, id, &protocol, may_create).await;
            let Some(inner) = weak.upgrade() else {
                if let Ok(joined) = result {
                    joined.session.close(ROUTE_RETIRED, b"link closed");
                }
                return;
            };
            lock(&inner.state).dialing.remove(backend.name());
            match result {
                Ok(joined) => {
                    inner.add_route(joined);
                }
                Err(error) => log::debug!(
                    "link {}: redial via {} failed: {error}",
                    inner.peer.fmt_short(),
                    backend.name()
                ),
            }
        });
        self.spawn_task(task);
    }

    /// The link has no route left: the dialer redials with backoff, the
    /// acceptor waits for it; either closes the link when nothing comes back
    /// within the policy's [`RoutePolicy::reconnect_window`].
    ///
    /// Every channel a redial brings up joins the link (the first as its
    /// current route, later ones as standbys or closed as redundant with
    /// [`ROUTE_RETIRED`]): none is dropped, which would close it with code 0
    /// and make the peer close the whole link.
    fn start_reconnect(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let dialer = self.dialer.clone();
        let window = self.policy.reconnect_window;
        let (id, protocol) = (self.id, self.protocol.clone());
        let task = spawn(async move {
            let deadline = Instant::now() + window;
            let mut backoff = RECONNECT_BACKOFF_MIN;
            loop {
                if let Some(dialer) = &dialer {
                    let reachable: Vec<Arc<dyn Backend>> = dialer
                        .backends
                        .iter()
                        .filter(|backend| backend.can_reach(&dialer.addr))
                        .cloned()
                        .collect();
                    let done = Arc::new(Queue::new(None));
                    for backend in &reachable {
                        let (dialer, backend, done, protocol, weak) = (
                            dialer.clone(),
                            backend.clone(),
                            done.clone(),
                            protocol.clone(),
                            weak.clone(),
                        );
                        // Detached: a dial that finishes after the link is
                        // back still hands its channel to the link.
                        spawn(async move {
                            let result =
                                dial_channel(&dialer, &backend, id, &protocol, false).await;
                            match (result, weak.upgrade()) {
                                (Ok(joined), Some(inner)) => {
                                    inner.add_route(joined);
                                }
                                (Ok(joined), None) => {
                                    joined.session.close(ROUTE_RETIRED, b"link closed");
                                }
                                (Err(error), _) => log::debug!(
                                    "link reconnect via {} failed: {error}",
                                    backend.name()
                                ),
                            }
                            done.push(());
                        });
                    }
                    for _ in 0..reachable.len() {
                        if done.pop().await.is_none() {
                            break;
                        }
                        let Some(inner) = weak.upgrade() else {
                            return;
                        };
                        if lock(&inner.state).current.is_some() {
                            break;
                        }
                    }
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
                        "link {}: no route came back within {window:?}",
                        inner.peer.fmt_short()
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

    /// Close the link: every route with `code`, and the link with `reason`.
    pub fn close(&self, reason: CloseReason, code: u64, message: &[u8]) {
        let routes = {
            let mut state = lock(&self.state);
            if state.closed.is_some() {
                return;
            }
            state.closed = Some(reason.clone());
            state.current = None;
            std::mem::take(&mut state.routes)
        };
        for route in routes.into_values() {
            route.stop(code, message);
        }
        self.events.push(LinkEvent::Closed {
            reason: reason.clone(),
        });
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
                        .map(|route| (id, route.session.clone()))
                })
            };
            let Some((id, session)) = target else {
                return Ok(());
            };
            if let Some(reason) = session.close_reason() {
                self.on_route_closed(id, reason);
                continue;
            }
            return session.send_datagram(data.take().unwrap_or_default());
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
                    let pump = self.datagram_pump(&route.session);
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

    /// The next event.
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
            for route in std::mem::take(&mut state.routes).into_values() {
                route.stop(0, b"link dropped");
            }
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

/// Dial one channel for link `id` through `backend` and run the dialer's
/// side of the link handshake on it.
pub async fn dial_channel(
    dialer: &Dialer,
    backend: &Arc<dyn Backend>,
    id: LinkId,
    protocol: &[u8],
    may_create: bool,
) -> Result<Joined, ConnectError> {
    let generation = dialer.next_generation.fetch_add(1, Ordering::Relaxed);
    let channel = backend
        .dial(&dialer.addr, &link_protocol(protocol), &dialer.limits)
        .await?;
    let session: Arc<dyn Session> = match channel {
        Channel::Session(session) => Arc::from(session),
        // A pipe's handshake is the connector's own: it carries links only,
        // so it names the application's protocol.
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
    if session.peer() != dialer.addr.id {
        session.close(ROUTE_RETIRED, b"wrong peer");
        return Err(ConnectError::handshake(
            format!(
                "{} reached {} instead of {}",
                backend.name(),
                session.peer().fmt_short(),
                dialer.addr.id.fmt_short()
            ),
            None,
        ));
    }
    let hello = Control::Hello {
        version: VERSION,
        link: id,
        generation,
        may_create,
    };
    let handshake = async {
        let (mut send, mut recv) = session.open_bi().await.map_err(|reason| {
            ConnectError::handshake(format!("link handshake: {reason}"), Some(reason))
        })?;
        hello
            .write(&mut send)
            .await
            .map_err(|error| ConnectError::handshake(format!("link handshake: {error}"), None))?;
        match Control::read(&mut recv).await {
            Ok(Some(Control::Ack(AckStatus::Accepted))) => Ok((send, recv)),
            Ok(Some(Control::Ack(AckStatus::UnknownLink))) => Err(ConnectError::handshake(
                "the peer no longer has this link",
                None,
            )),
            Ok(Some(Control::Ack(AckStatus::Busy))) => Err(ConnectError::handshake(
                "the peer has too many new links waiting",
                None,
            )),
            Ok(Some(Control::Ack(AckStatus::UnsupportedVersion))) => Err(ConnectError::handshake(
                "the peer speaks no link version this side does",
                Some(CloseReason::VersionMismatch),
            )),
            Ok(_) => Err(ConnectError::handshake("link handshake: no answer", None)),
            Err(error) => Err(ConnectError::handshake(
                format!("link handshake: {error}"),
                None,
            )),
        }
    };
    match timeout(HANDSHAKE_TIMEOUT, handshake).await {
        Ok(Ok(control)) => Ok(Joined {
            backend: backend.name().to_string(),
            session,
            generation,
            control,
        }),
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

/// How informative a dial error is: the furthest-along failure says most.
pub const fn error_rank(error: &ConnectError) -> u8 {
    match (error.stage, &error.closed) {
        (ConnectStage::Handshake, Some(_)) => 2,
        (ConnectStage::Handshake, None) => 1,
        (ConnectStage::Dial, _) => 0,
    }
}
