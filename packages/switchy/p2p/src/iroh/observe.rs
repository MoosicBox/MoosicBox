//! What the iroh backend records ([`crate::observe`]): an endpoint's relays,
//! address, network reports, dials and incoming connections, and each
//! connection's paths.
//!
//! An endpoint's events come from three places: its own calls (bind, dial,
//! accept, close, relays added or removed by the application), the fallback
//! watcher ([`super::fallback`]), and a watcher task over iroh's home relay
//! status, address and network report, which ends when the endpoint closes.
//! A connection's events come from a watcher task over iroh's path events,
//! which ends when the connection closes.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ::iroh::endpoint::{ConnectionStats, PathEvent, PathEventStream, PathId, RelayStatus};
use ::iroh::unstable_net_report::NetReport;
use ::iroh::{RelayUrl, Watcher as _};
use futures_core::Stream;

use super::convert;
use crate::error::CloseReason;
use crate::observe::{ConnectionEvent, Detail, Details, EndpointEvent, Observer, Recorder};
use crate::route::RouteInfo;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Iroh runs on Tokio threads, never in a simulation. With the `simulator`
/// feature on as well, `switchy_time` would give each of those threads its own
/// simulated clock, so the iroh backend reads real time: its instants, and the
/// time its events are recorded at.
pub fn real_time<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(feature = "simulator")]
    {
        switchy_time::simulator::with_real_time(f)
    }
    #[cfg(not(feature = "simulator"))]
    {
        f()
    }
}

/// Now, on the clock the iroh backend measures with (see [`real_time`]).
#[must_use]
pub fn now() -> switchy_time::Instant {
    real_time(switchy_time::Instant::now)
}

fn record<E: Clone + Send + 'static>(recorder: &Recorder<E>, event: E) {
    real_time(|| recorder.record(event));
}

fn detail(details: &mut Details, name: &str, value: impl Into<Detail>) {
    details.insert(name.to_owned(), value.into());
}

/// An endpoint's record: its events, and what they are derived from that
/// outlives iroh's own state (refusals of relays since dropped, the relays
/// it was told to use).
#[derive(Debug)]
pub struct EndpointLog {
    recorder: Recorder<EndpointEvent>,
    closed: AtomicBool,
    attempts: AtomicU64,
    /// Relays that refused the endpoint, by URL, with their reasons. Kept
    /// after they are dropped, so the endpoint's status still names them.
    refusals: Mutex<BTreeMap<String, String>>,
    /// The relays it may use: configured, added by the application or the
    /// fallback, less those removed.
    relay_map: Mutex<BTreeSet<String>>,
}

impl EndpointLog {
    /// A log for an endpoint configured with `relays`.
    pub fn new(relays: impl IntoIterator<Item = String>) -> Self {
        Self {
            recorder: real_time(Recorder::default),
            closed: AtomicBool::new(false),
            attempts: AtomicU64::new(0),
            refusals: Mutex::new(BTreeMap::new()),
            relay_map: Mutex::new(relays.into_iter().collect()),
        }
    }

    /// The reading side.
    pub fn observer(&self) -> Observer<EndpointEvent> {
        self.recorder.observer()
    }

    /// Record `event`.
    pub fn record(&self, event: EndpointEvent) {
        record(&self.recorder, event);
    }

    /// The next dial or incoming connection's number.
    pub fn next_attempt(&self) -> u64 {
        self.attempts.fetch_add(1, Ordering::Relaxed)
    }

    /// How many dials and incoming connections there were.
    pub fn attempts(&self) -> u64 {
        self.attempts.load(Ordering::Relaxed)
    }

    /// Record that the relay at `url` refused the endpoint, once per relay
    /// and reason.
    pub fn refused(&self, url: &RelayUrl, reason: &str) {
        let url = url.to_string();
        let mut refusals = lock(&self.refusals);
        if refusals.get(&url).is_some_and(|known| known == reason) {
            return;
        }
        refusals.insert(url.clone(), reason.to_owned());
        // Under the lock: whichever task sees a refusal first records it,
        // and before anything it causes.
        record(
            &self.recorder,
            EndpointEvent::RelayRefused {
                url: url.clone(),
                reason: reason.to_owned(),
            },
        );
        drop(refusals);
        switchy_log::warn!(relay = %url, reason, "p2p.iroh.relay.refused");
    }

    /// The relays that refused the endpoint, with their reasons.
    pub fn refusals(&self) -> BTreeMap<String, String> {
        lock(&self.refusals).clone()
    }

    /// The relays it may use.
    pub fn relay_map(&self) -> Vec<String> {
        lock(&self.relay_map).iter().cloned().collect()
    }

    /// Record relays it started using, and why (nothing for none).
    pub fn relays_added(&self, urls: Vec<String>, reason: String) {
        if urls.is_empty() {
            return;
        }
        lock(&self.relay_map).extend(urls.iter().cloned());
        switchy_log::info!(relays = ?urls, reason = %reason, "p2p.iroh.relay.added");
        record(&self.recorder, EndpointEvent::RelaysAdded { urls, reason });
    }

    /// Record relays it stopped using, and why (nothing for none).
    pub fn relays_removed(&self, urls: Vec<String>, reason: String) {
        if urls.is_empty() {
            return;
        }
        {
            let mut map = lock(&self.relay_map);
            for url in &urls {
                map.remove(url);
            }
        }
        switchy_log::info!(relays = ?urls, reason = %reason, "p2p.iroh.relay.removed");
        record(
            &self.recorder,
            EndpointEvent::RelaysRemoved { urls, reason },
        );
    }

    /// Record that it closed, once, and stop recording.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            record(&self.recorder, EndpointEvent::Closed);
            self.recorder.close();
        }
    }
}

/// The latency the latest network report measured to `url`.
fn latency(report: Option<&NetReport>, url: &str) -> Option<Duration> {
    report?
        .relay_latency
        .iter()
        .filter(|(_, relay, _)| relay.to_string() == url)
        .map(|(_, _, latency)| latency)
        .min()
}

/// What changes in a network report that is worth an event (latencies
/// change with every report and are left to [`EndpointLog`]'s details).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReportSummary {
    udp_v4: bool,
    udp_v6: bool,
    mapping_varies_by_dest_ipv4: Option<bool>,
    mapping_varies_by_dest_ipv6: Option<bool>,
    global_v4: Option<SocketAddr>,
    global_v6: Option<SocketAddr>,
    preferred_relay: Option<String>,
    captive_portal: Option<bool>,
}

impl ReportSummary {
    fn of(report: &NetReport) -> Self {
        Self {
            udp_v4: report.udp_v4,
            udp_v6: report.udp_v6,
            mapping_varies_by_dest_ipv4: report.mapping_varies_by_dest_ipv4,
            mapping_varies_by_dest_ipv6: report.mapping_varies_by_dest_ipv6,
            global_v4: report.global_v4.map(SocketAddr::V4),
            global_v6: report.global_v6.map(SocketAddr::V6),
            preferred_relay: report.preferred_relay.as_ref().map(ToString::to_string),
            captive_portal: report.captive_portal,
        }
    }
}

/// A network report as details:
///
/// * `udp_v4`, `udp_v6` (flags): whether UDP worked over IPv4 and IPv6
/// * `mapping_varies_by_dest_ipv4`, `mapping_varies_by_dest_ipv6` (flags,
///   when measured): whether the public address differs by destination (a
///   NAT that makes hole punching hard)
/// * `global_v4`, `global_v6` (addresses, when found): the public addresses
/// * `preferred_relay` (text, when any): the relay measured nearest
/// * `captive_portal` (flag, when measured)
/// * `relay_latency` (map of relay URL to duration): the latest latencies
pub fn report_details(report: &NetReport) -> Details {
    let summary = ReportSummary::of(report);
    let mut details = Details::new();
    detail(&mut details, "udp_v4", summary.udp_v4);
    detail(&mut details, "udp_v6", summary.udp_v6);
    if let Some(varies) = summary.mapping_varies_by_dest_ipv4 {
        detail(&mut details, "mapping_varies_by_dest_ipv4", varies);
    }
    if let Some(varies) = summary.mapping_varies_by_dest_ipv6 {
        detail(&mut details, "mapping_varies_by_dest_ipv6", varies);
    }
    if let Some(addr) = summary.global_v4 {
        detail(&mut details, "global_v4", addr);
    }
    if let Some(addr) = summary.global_v6 {
        detail(&mut details, "global_v6", addr);
    }
    if let Some(relay) = summary.preferred_relay {
        detail(&mut details, "preferred_relay", relay);
    }
    if let Some(portal) = summary.captive_portal {
        detail(&mut details, "captive_portal", portal);
    }
    let mut latencies = BTreeMap::<String, Duration>::new();
    for (_, url, latency) in report.relay_latency.iter() {
        let entry = latencies.entry(url.to_string()).or_insert(latency);
        *entry = (*entry).min(latency);
    }
    details.insert(
        "relay_latency".to_owned(),
        Detail::Map(
            latencies
                .into_iter()
                .map(|(url, latency)| (url, Detail::Duration(latency)))
                .collect(),
        ),
    );
    details
}

/// The endpoint's socket counters (iroh's metrics) as details: see
/// [`super::IrohEndpoint`]'s `details`.
pub fn metrics_details(metrics: &::iroh::metrics::SocketMetrics) -> Detail {
    let counts = [
        ("holepunch_attempts", metrics.holepunch_attempts.get()),
        ("relay_home_changes", metrics.relay_home_change.get()),
        ("relay_conns_success", metrics.relay_conns_success.get()),
        ("relay_conns_failed", metrics.relay_conns_failed.get()),
        ("relay_conns_closed", metrics.relay_conns_closed.get()),
        ("conns_opened", metrics.num_conns_opened.get()),
        ("conns_closed", metrics.num_conns_closed.get()),
        ("conns_direct", metrics.num_conns_direct.get()),
        ("paths_direct", metrics.paths_direct.get()),
        ("paths_relay", metrics.paths_relay.get()),
        ("send_ipv4", metrics.send_ipv4.get()),
        ("send_ipv6", metrics.send_ipv6.get()),
        ("send_relay", metrics.send_relay.get()),
        ("recv_data_ipv4", metrics.recv_data_ipv4.get()),
        ("recv_data_ipv6", metrics.recv_data_ipv6.get()),
        ("recv_data_relay", metrics.recv_data_relay.get()),
        ("portmap_changes", metrics.actor_tick_portmap_changed.get()),
    ];
    Detail::Map(
        counts
            .into_iter()
            .map(|(name, count)| (name.to_owned(), Detail::Count(count)))
            .collect(),
    )
}

/// What the endpoint watcher last saw.
#[derive(Default)]
struct Seen {
    /// Home relays by URL, and whether each was connected.
    relays: BTreeMap<String, bool>,
    home: Option<String>,
    addr: Option<crate::addr::PeerAddr>,
    report: Option<ReportSummary>,
    portmap_changes: u64,
}

impl Seen {
    fn relays(&mut self, log: &EndpointLog, status: &[RelayStatus], report: Option<&NetReport>) {
        let mut now = BTreeMap::new();
        for relay in status {
            let url = relay.url().to_string();
            let was = self.relays.get(&url).copied().unwrap_or(false);
            let connected = relay.is_connected();
            if connected && !was {
                let latency = latency(report, &url);
                switchy_log::info!(relay = %url, ?latency, "p2p.iroh.relay.connected");
                log.record(EndpointEvent::RelayConnected {
                    url: url.clone(),
                    latency,
                });
            } else if !connected && was {
                let reason = relay.last_error().map(|error| format!("{error:#}"));
                switchy_log::info!(relay = %url, ?reason, "p2p.iroh.relay.disconnected");
                log.record(EndpointEvent::RelayDisconnected {
                    url: url.clone(),
                    reason,
                });
            }
            if let Some(reason) = relay.auth_denied_reason() {
                log.refused(relay.url(), reason);
            }
            now.insert(url, connected);
        }
        for (url, was) in &self.relays {
            if *was && !now.contains_key(url) {
                switchy_log::info!(relay = %url, "p2p.iroh.relay.disconnected");
                log.record(EndpointEvent::RelayDisconnected {
                    url: url.clone(),
                    reason: Some("no longer a home relay".to_owned()),
                });
            }
        }
        self.relays = now;
        let home = status.first().map(|relay| relay.url().to_string());
        if home != self.home {
            switchy_log::info!(from = ?self.home, to = ?home, "p2p.iroh.relay.home");
            log.record(EndpointEvent::HomeRelayChanged {
                from: self.home.take(),
                to: home.clone(),
            });
            self.home = home;
        }
    }

    fn addr(&mut self, log: &EndpointLog, addr: &::iroh::EndpointAddr) {
        let addr = convert::peer_addr(addr);
        if self.addr.as_ref() != Some(&addr) {
            switchy_log::debug!(addr = ?addr.hints, "p2p.iroh.addr.changed");
            log.record(EndpointEvent::AddrChanged { addr: addr.clone() });
            self.addr = Some(addr);
        }
    }

    fn report(&mut self, log: &EndpointLog, report: Option<&NetReport>) {
        let Some(report) = report else {
            return;
        };
        let summary = ReportSummary::of(report);
        if self.report.as_ref() != Some(&summary) {
            switchy_log::info!(report = ?summary, "p2p.iroh.net_report");
            log.record(EndpointEvent::Note {
                message: "network report".to_owned(),
                details: report_details(report),
            });
            self.report = Some(summary);
        }
    }

    fn portmap(&mut self, log: &EndpointLog, metrics: &::iroh::metrics::SocketMetrics) {
        let changes = metrics.actor_tick_portmap_changed.get();
        if changes > self.portmap_changes {
            self.portmap_changes = changes;
            switchy_log::info!(changes, "p2p.iroh.portmap.changed");
            let mut details = Details::new();
            detail(&mut details, "portmap_changes", changes);
            log.record(EndpointEvent::Note {
                message: "port mapping changed".to_owned(),
                details,
            });
        }
    }
}

/// Record what happens to `endpoint`'s relays, address and network until
/// iroh's watchers end; then (or when the caller stops it as the endpoint
/// closes) the caller records [`EndpointEvent::Closed`].
pub async fn watch_endpoint(endpoint: ::iroh::Endpoint, log: Arc<EndpointLog>) {
    let metrics = Arc::clone(&endpoint.metrics().socket);
    let mut status = endpoint.home_relay_status();
    let mut addr = endpoint.watch_addr();
    let mut report = endpoint.net_report();
    // The watchers live on; the endpoint itself is not kept by this task.
    drop(endpoint);
    let mut seen = Seen::default();
    seen.addr(&log, &addr.get());
    seen.report(&log, report.get().as_ref());
    seen.relays(&log, &status.get(), report.get().as_ref());
    loop {
        switchy_async::tokio::select! {
            relays = status.updated() => {
                let Ok(relays) = relays else { return };
                seen.relays(&log, &relays, report.get().as_ref());
            }
            current = addr.updated() => {
                let Ok(current) = current else { return };
                seen.addr(&log, &current);
            }
            current = report.updated() => {
                let Ok(current) = current else { return };
                seen.report(&log, current.as_ref());
            }
        }
        seen.portmap(&log, &metrics);
    }
}

/// A connection's record.
#[derive(Debug)]
pub struct ConnectionLog {
    recorder: Recorder<ConnectionEvent>,
    /// When the connection was established.
    pub established: switchy_time::Instant,
    /// How long its handshake took (from the dial or the incoming
    /// connection to establishment).
    pub handshake: Duration,
}

impl ConnectionLog {
    /// The reading side.
    pub fn observer(&self) -> Observer<ConnectionEvent> {
        self.recorder.observer()
    }
}

/// What the connection watcher knows of the connection's paths.
#[derive(Default)]
struct Paths {
    open: BTreeMap<PathId, RouteInfo>,
    selected: Option<PathId>,
}

impl Paths {
    /// Record a path opening; its selection is its own event.
    fn opened(&mut self, recorder: &Recorder<ConnectionEvent>, id: PathId, mut route: RouteInfo) {
        if self.open.contains_key(&id) {
            return;
        }
        route.selected = false;
        switchy_log::debug!(path = %id, kind = ?route.kind, remote = %route.remote, "p2p.iroh.path.opened");
        self.open.insert(id, route.clone());
        record(recorder, ConnectionEvent::PathOpened { path: route });
    }

    fn closed(
        &mut self,
        recorder: &Recorder<ConnectionEvent>,
        id: PathId,
        route: Option<RouteInfo>,
        reason: Option<String>,
    ) {
        let known = self.open.remove(&id);
        let Some(mut path) = route.or(known) else {
            return;
        };
        if self.selected == Some(id) {
            self.selected = None;
        }
        path.selected = false;
        switchy_log::debug!(path = %id, kind = ?path.kind, remote = %path.remote, ?reason, "p2p.iroh.path.closed");
        record(recorder, ConnectionEvent::PathClosed { path, reason });
    }

    fn selected(
        &mut self,
        recorder: &Recorder<ConnectionEvent>,
        id: PathId,
        route: RouteInfo,
        after: Duration,
    ) {
        if self.selected == Some(id) {
            return;
        }
        if !self.open.contains_key(&id) {
            self.opened(recorder, id, route.clone());
        }
        let from = self.selected.and_then(|previous| {
            self.open.get(&previous).cloned().map(|mut route| {
                route.selected = false;
                route
            })
        });
        switchy_log::info!(
            path = %id,
            kind = ?route.kind,
            remote = %route.remote,
            from = ?from.as_ref().map(|from| &from.kind),
            ?after,
            "p2p.iroh.path.selected"
        );
        self.selected = Some(id);
        record(
            recorder,
            ConnectionEvent::PathSelected {
                from,
                to: route,
                after,
            },
        );
    }

    /// Catch up with the connection's paths now (after missed events).
    fn resync(
        &mut self,
        recorder: &Recorder<ConnectionEvent>,
        routes: &[(PathId, RouteInfo)],
        after: Duration,
    ) {
        let now: BTreeSet<PathId> = routes.iter().map(|(id, _)| *id).collect();
        let gone: Vec<PathId> = self
            .open
            .keys()
            .filter(|id| !now.contains(id))
            .copied()
            .collect();
        for id in gone {
            self.closed(recorder, id, None, None);
        }
        for (id, route) in routes {
            self.opened(recorder, *id, route.clone());
        }
        if let Some((id, route)) = routes.iter().find(|(_, route)| route.selected) {
            self.selected(recorder, *id, route.clone(), after);
        }
    }
}

/// The route a connection's handshake ran on (its first path, multipath
/// QUIC's path 0) while it is open, else the one it sends on now.
pub fn first_route(connection: &::iroh::endpoint::Connection) -> Option<RouteInfo> {
    let routes = path_routes(connection);
    routes
        .iter()
        .find(|(id, _)| *id == PathId::ZERO)
        .or_else(|| routes.iter().find(|(_, route)| route.selected))
        .map(|(_, route)| route.clone())
}

/// The connection's paths now, by id.
fn path_routes(connection: &::iroh::endpoint::Connection) -> Vec<(PathId, RouteInfo)> {
    connection
        .paths()
        .iter()
        .map(|path| {
            (
                path.id(),
                convert::route_info(
                    path.id(),
                    path.remote_addr(),
                    path.local_addr(),
                    Some(&path.stats()),
                    path.is_selected(),
                ),
            )
        })
        .collect()
}

/// Start recording `connection`'s paths: those it has now (recorded before
/// this returns), then each change, until it closes; then why it closed.
pub fn watch_connection(
    connection: &::iroh::endpoint::Connection,
    established: switchy_time::Instant,
    handshake: Duration,
) -> Arc<ConnectionLog> {
    let log = Arc::new(ConnectionLog {
        recorder: real_time(Recorder::default),
        established,
        handshake,
    });
    let recorder = log.recorder.clone();
    let connection_id = connection.stable_id() as u64;
    // Subscribed before the snapshot, so no change falls between them.
    let mut events = connection.path_events();
    let weak = connection.weak_handle();
    // Registered while the connection lives, so it resolves however it ends.
    let closed = weak.closed();
    let mut paths = Paths::default();
    let routes = path_routes(connection);
    // The handshake ran on the first path (multipath QUIC's path 0). When
    // the connection already moved off it (a hole punch that finished
    // within the handshake), that move is recorded too, as happening at
    // establishment: the selection on path 0, then on the current path.
    if let Some((id, route)) = routes
        .iter()
        .find(|(id, route)| *id == PathId::ZERO && !route.selected)
        && routes.iter().any(|(_, route)| route.selected)
    {
        let mut first = route.clone();
        paths.opened(&recorder, *id, first.clone());
        first.selected = true;
        paths.selected(&recorder, *id, first, Duration::ZERO);
    }
    paths.resync(&recorder, &routes, established.elapsed());
    drop(switchy_async::tokio::task::spawn(async move {
        let mut closed = std::pin::pin!(closed);
        let closed = loop {
            switchy_async::tokio::select! {
                event = next_event(&mut events) => {
                    let Some(event) = event else {
                        break (&mut closed).await;
                    };
                    let after = established.elapsed();
                    on_path_event(&recorder, &mut paths, &weak, event, after);
                }
                closed = &mut closed => break closed,
            }
        };
        let reason = closed.map_or_else(
            || CloseReason::Other {
                message: "the connection was dropped".to_owned(),
            },
            |closed| convert::close_reason(&closed.reason),
        );
        for (id, path) in std::mem::take(&mut paths.open) {
            paths.closed(
                &recorder,
                id,
                Some(path),
                Some("the connection closed".to_owned()),
            );
        }
        switchy_log::info!(connection = connection_id, reason = %reason, "p2p.iroh.connection.closed");
        record(&recorder, ConnectionEvent::Closed { reason });
        recorder.close();
    }));
    log
}

async fn next_event(events: &mut PathEventStream) -> Option<PathEvent> {
    std::future::poll_fn(|cx| Pin::new(&mut *events).poll_next(cx)).await
}

fn on_path_event(
    recorder: &Recorder<ConnectionEvent>,
    paths: &mut Paths,
    weak: &::iroh::endpoint::WeakConnectionHandle,
    event: PathEvent,
    after: Duration,
) {
    // The path as it is now, when the connection still has it.
    let current = |id: PathId| {
        weak.upgrade().and_then(|connection| {
            path_routes(&connection)
                .into_iter()
                .find_map(|(path, route)| (path == id).then_some(route))
        })
    };
    match event {
        PathEvent::Opened {
            id,
            remote_addr,
            local_addr,
            ..
        } => {
            let route = current(id)
                .unwrap_or_else(|| convert::route_info(id, &remote_addr, &local_addr, None, false));
            paths.opened(recorder, id, route);
        }
        PathEvent::Closed {
            id,
            remote_addr,
            local_addr,
            last_stats,
            ..
        } => {
            let route =
                convert::route_info(id, &remote_addr, &local_addr, Some(&last_stats), false);
            paths.closed(recorder, id, Some(route), None);
        }
        PathEvent::Selected {
            id,
            remote_addr,
            local_addr,
            ..
        } => {
            let mut route = current(id)
                .unwrap_or_else(|| convert::route_info(id, &remote_addr, &local_addr, None, true));
            route.selected = true;
            paths.selected(recorder, id, route, after);
        }
        PathEvent::Lagged { missed, .. } => {
            let mut details = Details::new();
            detail(&mut details, "missed", missed);
            record(
                recorder,
                ConnectionEvent::Note {
                    message: "missed path events; caught up from the current paths".to_owned(),
                    details,
                },
            );
            if let Some(connection) = weak.upgrade() {
                paths.resync(recorder, &path_routes(&connection), after);
            }
        }
        _ => {}
    }
}

/// Connection-wide counters as details (see [`super::IrohConnection`]'s
/// `details`).
pub fn connection_stats(stats: &ConnectionStats, details: &mut Details) {
    detail(details, "sent_packets", stats.sent_packets);
    details.insert("sent_bytes".to_owned(), Detail::Bytes(stats.sent_bytes));
    detail(details, "lost_packets", stats.lost_packets);
    details.insert("lost_bytes".to_owned(), Detail::Bytes(stats.lost_bytes));
    details.insert("udp_tx_bytes".to_owned(), Detail::Bytes(stats.udp_tx.bytes));
    details.insert("udp_rx_bytes".to_owned(), Detail::Bytes(stats.udp_rx.bytes));
    detail(details, "udp_tx_datagrams", stats.udp_tx.datagrams);
    detail(details, "udp_rx_datagrams", stats.udp_rx.datagrams);
    details.insert("frames_sent".to_owned(), convert::frames(&stats.frame_tx));
    details.insert(
        "frames_received".to_owned(),
        convert::frames(&stats.frame_rx),
    );
}
