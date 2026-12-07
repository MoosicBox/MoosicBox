//! Where a connector's records go: its event history and its counters.
//!
//! Every [`ConnectorEvent`] is recorded through [`Hub::record`], which also
//! counts it, so the counters can never disagree with the events. What
//! links learn about their routes (how each joined, hole punches,
//! throttling, switches, bytes) is counted through the other methods.
//!
//! Backends' own events ([`ConnectorEvent::Backend`]) go to the live
//! observer only: they are kept in each backend's own history
//! ([`crate::BackendReport::history`]), so a chatty backend (iroh's network
//! reports, say) never pushes the connector's own events out of
//! [`crate::ConnectorReport::history`].

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use switchy_async::time::Instant;
use switchy_p2p::{AddrHint, ConnectError, PeerAddr, Recorder, RouteKind};

use super::stream::ByteTotals;
use crate::backend::Backend;
use crate::observe::{BackendCounters, ConnectorCounters, ConnectorEvent, SwitchReason};

/// A connector's records, shared with its links.
pub struct Hub {
    /// Every event, backends' too: the live observer.
    recorder: Recorder<ConnectorEvent>,
    /// The connector's own events: the report's history.
    own: Recorder<ConnectorEvent>,
    counters: Mutex<ConnectorCounters>,
    /// Each backend's bytes, counted as they move.
    bytes: Mutex<BTreeMap<String, Arc<ByteTotals>>>,
    next_attempt: AtomicU64,
    /// When the connector started.
    pub started_at: SystemTime,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Hub").finish_non_exhaustive()
    }
}

/// The key [`BackendCounters::routes`] counts a route kind under.
pub fn kind_name(kind: &RouteKind) -> String {
    match kind {
        RouteKind::Direct => "direct".to_string(),
        RouteKind::Relayed { .. } => "relayed".to_string(),
        RouteKind::Other { kind } => kind.clone(),
        _ => "other".to_string(),
    }
}

impl Hub {
    /// Empty records.
    pub fn new() -> Self {
        Self {
            recorder: Recorder::default(),
            own: Recorder::default(),
            counters: Mutex::new(ConnectorCounters::default()),
            bytes: Mutex::new(BTreeMap::new()),
            next_attempt: AtomicU64::new(1),
            started_at: switchy_time::now(),
        }
    }

    fn counters(&self) -> MutexGuard<'_, ConnectorCounters> {
        self.counters.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn backend<'a>(counters: &'a mut ConnectorCounters, name: &str) -> &'a mut BackendCounters {
        counters.backends.entry(name.to_string()).or_default()
    }

    /// The recorder of every event (for the live observer).
    pub const fn recorder(&self) -> &Recorder<ConnectorEvent> {
        &self.recorder
    }

    /// The connector's own recent events (not its backends'), oldest first.
    pub fn own_history(&self) -> Vec<switchy_p2p::Observed<ConnectorEvent>> {
        self.own.observer().history()
    }

    /// Pass a backend's own event on to the live observer (its history is
    /// the backend's).
    pub fn forward(&self, event: ConnectorEvent) {
        self.recorder.record(event);
    }

    /// The counters so far.
    pub fn snapshot(&self) -> ConnectorCounters {
        let mut counters = self.counters().clone();
        for (backend, bytes) in self
            .bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            let backend = Self::backend(&mut counters, backend);
            backend.bytes_sent = bytes.sent.load(Ordering::Relaxed);
            backend.bytes_received = bytes.received.load(Ordering::Relaxed);
        }
        counters
    }

    /// The byte totals of `backend`'s routes, which its routes' streams
    /// add to as they move bytes.
    pub fn bytes(&self, backend: &str) -> Arc<ByteTotals> {
        self.bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(backend.to_string())
            .or_default()
            .clone()
    }

    /// A new connect's number.
    pub fn next_attempt(&self) -> u64 {
        self.next_attempt.fetch_add(1, Ordering::Relaxed)
    }

    /// Count `event`, then record it.
    pub fn record(&self, event: ConnectorEvent) {
        {
            let mut counters = self.counters();
            match &event {
                ConnectorEvent::ConnectStarted { link: None, .. } => counters.connects += 1,
                ConnectorEvent::ConnectStarted { link: Some(_), .. } => counters.redials += 1,
                ConnectorEvent::ConnectFinished {
                    redial: None,
                    error: Some(_),
                    ..
                } => counters.connects_failed += 1,
                ConnectorEvent::ConnectFinished {
                    redial: Some(_),
                    error: Some(_),
                    ..
                } => counters.redials_failed += 1,
                ConnectorEvent::BackendSkipped { backend, .. } => {
                    Self::backend(&mut counters, backend).skipped += 1;
                }
                ConnectorEvent::DialStarted { backend, .. } => {
                    Self::backend(&mut counters, backend).dials += 1;
                }
                ConnectorEvent::DialConnected { backend, .. } => {
                    Self::backend(&mut counters, backend).dials_connected += 1;
                }
                ConnectorEvent::DialFailed { backend, .. } => {
                    Self::backend(&mut counters, backend).dials_failed += 1;
                }
                ConnectorEvent::InboundAccepted { backend, .. } => {
                    Self::backend(&mut counters, backend).inbound += 1;
                }
                ConnectorEvent::InboundFailed { backend, .. } => {
                    Self::backend(&mut counters, backend).inbound_failed += 1;
                }
                ConnectorEvent::RouteRefused { backend, .. } => {
                    Self::backend(&mut counters, backend).routes_refused += 1;
                }
                ConnectorEvent::LinkOpened { .. } => counters.links_opened += 1,
                ConnectorEvent::LinkClosed { .. } => counters.links_closed += 1,
                _ => {}
            }
        }
        self.own.record(event.clone());
        self.recorder.record(event);
    }

    /// A route of `backend` joined a link, reaching the peer as `kind`.
    pub fn route_joined(&self, backend: &str, kind: &RouteKind) {
        *Self::backend(&mut self.counters(), backend)
            .routes
            .entry(kind_name(kind))
            .or_default() += 1;
    }

    /// A route of `backend` went from relayed to direct.
    pub fn went_direct(&self, backend: &str) {
        Self::backend(&mut self.counters(), backend).went_direct += 1;
    }

    /// A route of `backend` was caught throttling.
    pub fn throttled(&self, backend: &str) {
        Self::backend(&mut self.counters(), backend).throttled += 1;
    }

    /// A link switched routes.
    pub fn switched(&self, reason: &SwitchReason) {
        *self.counters().switches.entry(reason.clone()).or_default() += 1;
    }

    /// Close the event history (the connector closed).
    pub fn close(&self) {
        self.own.close();
        self.recorder.close();
    }
}

/// One connect (or a link's redial): its number, and recording how it ends,
/// once. Dropped before it ended (its dials were cancelled: a link closing
/// aborts its redials), it records that it was abandoned.
pub struct Attempt {
    hub: Arc<Hub>,
    /// Its number.
    pub number: u64,
    /// The link it redials for, when it is a redial.
    redial: Option<u64>,
    started: Instant,
    state: Mutex<AttemptState>,
}

struct AttemptState {
    remaining: usize,
    best: Option<ConnectError>,
    finished: bool,
}

impl Attempt {
    /// Start an attempt to reach `addr` for `protocol` (for `link`, when it
    /// is a redial), recording it.
    pub fn start(hub: &Arc<Hub>, link: Option<u64>, addr: &PeerAddr, protocol: &[u8]) -> Self {
        let number = hub.next_attempt();
        hub.record(ConnectorEvent::ConnectStarted {
            attempt: number,
            link,
            addr: addr.clone(),
            protocol: protocol.to_vec(),
        });
        Self {
            hub: hub.clone(),
            number,
            redial: link,
            started: Instant::now(),
            state: Mutex::new(AttemptState {
                remaining: 0,
                best: None,
                finished: false,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, AttemptState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record that `backend` was not tried, and why.
    pub fn skipped(&self, backend: &str, reason: String) {
        log::debug!(
            "attempt={} backend={backend}: skipped: {reason}",
            self.number
        );
        self.hub.record(ConnectorEvent::BackendSkipped {
            attempt: self.number,
            backend: backend.to_string(),
            reason,
        });
    }

    /// The `backends` that could reach `addr`, with the hints each would
    /// use, recorded as dialing; the others recorded as skipped, with why.
    pub fn reachable(
        &self,
        backends: &[Arc<dyn Backend>],
        addr: &PeerAddr,
    ) -> Vec<(Arc<dyn Backend>, Vec<AddrHint>)> {
        let mut reachable = Vec::with_capacity(backends.len());
        for backend in backends {
            match backend.reachability(addr) {
                Ok(hints) => reachable.push((backend.clone(), hints)),
                Err(reason) => self.skipped(backend.name(), reason),
            }
        }
        for (backend, hints) in &reachable {
            self.dialing(backend.name(), hints.clone());
        }
        reachable
    }

    /// Record that `backend` starts dialing with `hints`.
    pub fn dialing(&self, backend: &str, hints: Vec<AddrHint>) {
        self.state().remaining += 1;
        self.hub.record(ConnectorEvent::DialStarted {
            attempt: self.number,
            backend: backend.to_string(),
            hints,
        });
    }

    /// The hub it records to.
    pub const fn hub(&self) -> &Arc<Hub> {
        &self.hub
    }

    /// How long since it started.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// A dial of it ended: it finishes on the first success (with `link`),
    /// or with the most informative error once every dial failed.
    pub fn dial_done(&self, result: Result<u64, ConnectError>) {
        let finish = {
            let mut state = self.state();
            state.remaining = state.remaining.saturating_sub(1);
            match result {
                Ok(link) => Some((Some(link), None)),
                Err(error) => {
                    if state.best.as_ref().is_none_or(|best| {
                        super::core::error_rank(&error) > super::core::error_rank(best)
                    }) {
                        state.best = Some(error);
                    }
                    (state.remaining == 0).then(|| (None, state.best.clone()))
                }
            }
        };
        if let Some((link, error)) = finish {
            self.finish(link, error);
        }
    }

    /// Record how it ended, once: the link it made or joined, or the error.
    pub fn finish(&self, link: Option<u64>, error: Option<ConnectError>) {
        {
            let mut state = self.state();
            if state.finished {
                return;
            }
            state.finished = true;
        }
        self.hub.record(ConnectorEvent::ConnectFinished {
            attempt: self.number,
            redial: self.redial,
            link,
            error,
            elapsed: self.elapsed(),
        });
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if !self.state().finished {
            log::debug!("attempt={}: abandoned", self.number);
            self.finish(
                None,
                Some(ConnectError::dial(
                    "abandoned: its dials were cancelled before any finished",
                )),
            );
        }
    }
}
