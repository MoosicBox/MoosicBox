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
//!
//! Redials that keep failing the same way are coalesced (see
//! [`ConnectorEvent::RedialsRepeated`]): every event of a redial is counted
//! when it happens, but a redial that ends exactly as its link's previous
//! one did is left out of the histories, so a backend that never reaches
//! the peer cannot push everything else out. [`Attempt`] holds a redial's
//! events while it might be such a repeat; [`Hub::redial_ended`] decides.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};
use switchy_thread::sync::atomic::{AtomicU64, Ordering};
use switchy_thread::sync::{Arc, Mutex, MutexGuard, PoisonError};

use switchy_async::time::Instant;
use switchy_p2p::{AddrHint, ConnectError, PeerAddr, Recorder, RouteKind};
use switchy_time::now;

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
    /// Per open link, its streak of identically failing redials, if any.
    streaks: Mutex<BTreeMap<u64, Option<Streak>>>,
    /// When the connector started.
    pub started_at: SystemTime,
    /// How its links' resumable streams behave ([`crate::Connector::set_resume`]).
    /// `None` until set (the default configuration).
    #[cfg(feature = "resume")]
    resume: Mutex<Option<Arc<crate::resume::ResumeConfig>>>,
}

/// How a redial failed, for telling whether the next fails the same way:
/// its events without their numbers and timings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Failure {
    /// The peer and hints it was started with.
    addr: Option<PeerAddr>,
    /// Each backend skipped, with why.
    skipped: BTreeMap<String, String>,
    /// Each backend dialed: the hints it used, and how it failed.
    dials: BTreeMap<String, (Vec<AddrHint>, Vec<ConnectError>)>,
    /// Channels that came up but were closed instead of joining: backend
    /// and why.
    refused: Vec<(String, String)>,
    /// The error it finished with.
    error: Option<ConnectError>,
}

impl Failure {
    /// Add `event` (one of a redial's own) to what it says about the redial;
    /// `false` when the event shows the redial did not merely fail (a
    /// channel came up).
    fn add(&mut self, event: &ConnectorEvent) -> bool {
        match event {
            ConnectorEvent::ConnectStarted { addr, .. } => self.addr = Some(addr.clone()),
            ConnectorEvent::BackendSkipped {
                backend, reason, ..
            } => {
                self.skipped.insert(backend.clone(), reason.clone());
            }
            ConnectorEvent::DialStarted { backend, hints, .. } => {
                self.dials
                    .entry(backend.clone())
                    .or_default()
                    .0
                    .clone_from(hints);
            }
            ConnectorEvent::DialFailed { backend, error, .. } => {
                self.dials
                    .entry(backend.clone())
                    .or_default()
                    .1
                    .push(error.clone());
            }
            ConnectorEvent::RouteRefused {
                backend, reason, ..
            } => self.refused.push((backend.clone(), reason.clone())),
            ConnectorEvent::ConnectFinished { link, error, .. } => {
                if link.is_some() {
                    return false;
                }
                self.error.clone_from(error);
            }
            _ => return false,
        }
        true
    }
}

/// A link's redials since one failed: that one, recorded in full, and the
/// identical failures after it, left out.
#[derive(Debug)]
struct Streak {
    /// How it failed.
    failure: Failure,
    /// The redial recorded in full.
    like: u64,
    /// Redials since that failed identically.
    repeats: u64,
    /// `repeats` as last recorded in a [`ConnectorEvent::RedialsRepeated`].
    reported: u64,
    /// The latest repeat.
    last_attempt: u64,
    /// When the first repeat ended.
    first_at: SystemTime,
    /// When the latest repeat ended.
    last_at: SystemTime,
}

impl Streak {
    const fn summary(&mut self, link: u64) -> ConnectorEvent {
        self.reported = self.repeats;
        ConnectorEvent::RedialsRepeated {
            link,
            like: self.like,
            repeats: self.repeats,
            last_attempt: self.last_attempt,
            first_at: self.first_at,
            last_at: self.last_at,
        }
    }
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
            streaks: Mutex::new(BTreeMap::new()),
            started_at: now(),
            #[cfg(feature = "resume")]
            resume: Mutex::new(None),
        }
    }

    /// How links' resumable streams behave from now on.
    #[cfg(feature = "resume")]
    pub fn resume_config(&self) -> Arc<crate::resume::ResumeConfig> {
        self.resume
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_default()
    }

    /// Replace how links' resumable streams behave (for links that start
    /// using them from now on).
    #[cfg(feature = "resume")]
    pub fn set_resume_config(&self, config: crate::resume::ResumeConfig) {
        *self.resume.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(config));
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
        self.count(&event);
        match &event {
            ConnectorEvent::LinkOpened { link, .. } => {
                self.streaks().entry(*link).or_default();
            }
            ConnectorEvent::LinkClosed { link, .. } => {
                // The link's last repeats, if not recorded yet, then the
                // close.
                let mut streaks = self.streaks();
                if let Some(Some(mut streak)) = streaks.remove(link)
                    && streak.repeats > streak.reported
                {
                    self.store(streak.summary(*link));
                }
                self.store(event);
                drop(streaks);
                return;
            }
            _ => {}
        }
        self.store(event);
    }

    fn streaks(&self) -> MutexGuard<'_, BTreeMap<u64, Option<Streak>>> {
        self.streaks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `link`'s latest redial failed (so the next may repeat it).
    fn failing(&self, link: u64) -> bool {
        self.streaks().get(&link).is_some_and(Option::is_some)
    }

    /// Record `event` in the histories, uncounted.
    fn store(&self, event: ConnectorEvent) {
        self.own.record(event.clone());
        self.recorder.record(event);
    }

    /// A redial of `link` (attempt `attempt`) ended: failed as `failure`
    /// says, or not merely failed (`None`). `held` are its events, when it
    /// held them (see [`Attempt`]); they are recorded unless it repeated
    /// the link's previous failure exactly.
    fn redial_ended(
        &self,
        link: u64,
        attempt: u64,
        failure: Option<Failure>,
        held: Option<Vec<ConnectorEvent>>,
    ) {
        let mut streaks = self.streaks();
        let Some(slot) = streaks.get_mut(&link) else {
            // The link is gone (its last redials were abandoned as it
            // closed): nothing more to coalesce.
            drop(streaks);
            for event in held.into_iter().flatten() {
                self.store(event);
            }
            return;
        };
        if let (Some(streak), Some(failure), true) = (slot.as_mut(), &failure, held.is_some())
            && streak.failure == *failure
        {
            let at = now();
            if streak.repeats == 0 {
                streak.first_at = at;
            }
            streak.repeats += 1;
            streak.last_attempt = attempt;
            streak.last_at = at;
            if streak.repeats.is_power_of_two() {
                let summary = streak.summary(link);
                self.store(summary);
            }
            return;
        }
        if let Some(mut streak) = slot.take()
            && streak.repeats > streak.reported
        {
            self.store(streak.summary(link));
        }
        *slot = failure.map(|failure| Streak {
            failure,
            like: attempt,
            repeats: 0,
            reported: 0,
            last_attempt: attempt,
            first_at: self.started_at,
            last_at: self.started_at,
        });
        for event in held.into_iter().flatten() {
            self.store(event);
        }
        drop(streaks);
    }

    /// Count `event`.
    fn count(&self, event: &ConnectorEvent) {
        {
            let mut counters = self.counters();
            match event {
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
///
/// Its events go through [`Attempt::record`], counted at once. A redial
/// that starts while its link's latest redial failed holds its events until
/// it ends, when the hub records them, unless it failed exactly as that one
/// did ([`ConnectorEvent::RedialsRepeated`]).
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
    /// A redial's events so far, while it holds them.
    held: Option<Vec<ConnectorEvent>>,
    /// How a redial failed so far; `None` once it did more than fail (and
    /// for a connect, which is never coalesced).
    failure: Option<Failure>,
    /// The peer answered that it does not have the link.
    link_unknown: bool,
}

impl Attempt {
    /// Start an attempt to reach `addr` for `protocol` (for `link`, when it
    /// is a redial), recording it.
    pub fn start(hub: &Arc<Hub>, link: Option<u64>, addr: &PeerAddr, protocol: &[u8]) -> Self {
        let number = hub.next_attempt();
        let attempt = Self {
            hub: hub.clone(),
            number,
            redial: link,
            started: Instant::now(),
            state: Mutex::new(AttemptState {
                remaining: 0,
                best: None,
                finished: false,
                held: link.filter(|link| hub.failing(*link)).map(|_| Vec::new()),
                failure: link.map(|_| Failure::default()),
                link_unknown: false,
            }),
        };
        attempt.record(ConnectorEvent::ConnectStarted {
            attempt: number,
            link,
            addr: addr.clone(),
            protocol: protocol.to_vec(),
        });
        attempt
    }

    /// Count `event`, one of this attempt's own, and record it (or hold it,
    /// see [`Attempt`]).
    pub fn record(&self, event: ConnectorEvent) {
        self.hub.count(&event);
        let mut state = self.state();
        if let Some(failure) = &mut state.failure
            && !failure.add(&event)
        {
            // It did more than fail: not a repeat, so nothing to hold.
            state.failure = None;
            if let Some(held) = state.held.take() {
                drop(state);
                for held in held {
                    self.hub.store(held);
                }
                self.hub.store(event);
                return;
            }
        }
        if let Some(held) = &mut state.held {
            held.push(event);
        } else {
            drop(state);
            self.hub.store(event);
        }
    }

    fn state(&self) -> MutexGuard<'_, AttemptState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The peer (whose identity the channel proved) answered this attempt's
    /// hello that it does not have the link.
    pub fn link_is_unknown(&self) {
        self.state().link_unknown = true;
    }

    /// Whether the peer answered this attempt that it does not have the link.
    pub fn found_link_unknown(&self) -> bool {
        self.state().link_unknown
    }

    /// Record that `backend` was not tried, and why.
    pub fn skipped(&self, backend: &str, reason: String) {
        log::debug!(
            "attempt={} backend={backend}: skipped: {reason}",
            self.number
        );
        self.record(ConnectorEvent::BackendSkipped {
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
        self.record(ConnectorEvent::DialStarted {
            attempt: self.number,
            backend: backend.to_string(),
            hints,
        });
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
        self.record(ConnectorEvent::ConnectFinished {
            attempt: self.number,
            redial: self.redial,
            link,
            error,
            elapsed: self.elapsed(),
        });
        if let Some(redial) = self.redial {
            let (failure, held) = {
                let mut state = self.state();
                (state.failure.take(), state.held.take())
            };
            self.hub.redial_ended(redial, self.number, failure, held);
        }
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

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use switchy_p2p::{CloseReason, RouteInfo, SecretKey};

    use super::*;
    use crate::observe::Security;

    const LINK: u64 = 7;

    fn addr() -> PeerAddr {
        PeerAddr::new(SecretKey::from_bytes(&[3; 32]).public())
    }

    /// A redial of [`LINK`] whose one dial, on `broken`, fails with `error`.
    fn failed_redial(hub: &Arc<Hub>, error: &str) -> u64 {
        let attempt = Attempt::start(hub, Some(LINK), &addr(), b"proto");
        attempt.dialing("broken", Vec::new());
        attempt.record(ConnectorEvent::DialFailed {
            attempt: attempt.number,
            backend: "broken".to_string(),
            error: ConnectError::dial(error),
            // Timings differ between repeats; they still repeat.
            elapsed: Duration::from_millis(attempt.number),
        });
        attempt.dial_done(Err(ConnectError::dial(error)));
        attempt.number
    }

    fn history(hub: &Hub) -> Vec<ConnectorEvent> {
        hub.own_history()
            .into_iter()
            .map(|observed| observed.event)
            .collect()
    }

    fn attempt_of(event: &ConnectorEvent) -> Option<u64> {
        match event {
            ConnectorEvent::ConnectStarted { attempt, .. }
            | ConnectorEvent::BackendSkipped { attempt, .. }
            | ConnectorEvent::DialStarted { attempt, .. }
            | ConnectorEvent::DialConnected { attempt, .. }
            | ConnectorEvent::DialFailed { attempt, .. }
            | ConnectorEvent::ConnectFinished { attempt, .. } => Some(*attempt),
            _ => None,
        }
    }

    /// The `repeats` of each [`ConnectorEvent::RedialsRepeated`] in `events`
    /// that repeat `like`.
    fn summaries(events: &[ConnectorEvent], like: u64) -> Vec<u64> {
        events
            .iter()
            .filter_map(|event| match event {
                ConnectorEvent::RedialsRepeated {
                    link: LINK,
                    like: number,
                    repeats,
                    ..
                } if *number == like => Some(*repeats),
                _ => None,
            })
            .collect()
    }

    /// A connect that opened [`LINK`].
    fn opened(hub: &Arc<Hub>) -> u64 {
        let connect = Attempt::start(hub, None, &addr(), b"proto");
        connect.dialing("ok", Vec::new());
        hub.record(ConnectorEvent::LinkOpened {
            link: LINK,
            peer: addr().id,
            protocol: b"proto".to_vec(),
            dialer: true,
        });
        connect.dial_done(Ok(LINK));
        connect.number
    }

    /// Asserts `events` still hold how `connect` opened [`LINK`].
    fn assert_opened_kept(events: &[ConnectorEvent], connect: u64) {
        assert!(
            events.iter().any(|event| matches!(
                event,
                ConnectorEvent::ConnectStarted { attempt, link: None, .. } if *attempt == connect
            )),
            "{events:#?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ConnectorEvent::LinkOpened { link: LINK, .. })),
            "{events:#?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                ConnectorEvent::ConnectFinished { attempt, link: Some(LINK), .. } if *attempt == connect
            )),
            "{events:#?}"
        );
    }

    #[test_log::test]
    fn a_thousand_failed_redials_leave_the_earlier_events_in_history() {
        let hub = Arc::new(Hub::new());
        let connect = opened(&hub);
        let first = failed_redial(&hub, "unreachable");
        let mut last = first;
        for _ in 1..1000 {
            last = failed_redial(&hub, "unreachable");
        }

        let events = history(&hub);
        assert_opened_kept(&events, connect);
        // The first failure in full; none of the repeats.
        assert_eq!(
            events
                .iter()
                .filter(|event| attempt_of(event) == Some(first))
                .count(),
            4,
            "{events:#?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| attempt_of(event).is_some_and(|attempt| attempt > first)),
            "{events:#?}"
        );
        assert_eq!(
            summaries(&events, first),
            vec![1, 2, 4, 8, 16, 32, 64, 128, 256, 512]
        );
        // The live observer's history holds the same.
        assert_eq!(
            hub.recorder()
                .observer()
                .history()
                .into_iter()
                .map(|observed| observed.event)
                .collect::<Vec<_>>(),
            events
        );
        // Every redial and its dial is counted.
        let counters = hub.snapshot();
        assert_eq!((counters.redials, counters.redials_failed), (1000, 1000));
        let broken = &counters.backends["broken"];
        assert_eq!((broken.dials, broken.dials_failed), (1000, 1000));

        // A redial failing otherwise ends the streak: its last repeats, then
        // the new failure in full.
        let other = failed_redial(&hub, "refused");
        let events = history(&hub);
        let summary = events
            .iter()
            .position(|event| {
                matches!(
                    event,
                    ConnectorEvent::RedialsRepeated { repeats: 999, last_attempt, .. }
                        if *last_attempt == last
                )
            })
            .expect("the streak's last summary");
        let started = events
            .iter()
            .position(|event| attempt_of(event) == Some(other))
            .expect("the new failure");
        assert!(summary < started, "{events:#?}");
        assert_eq!(
            events
                .iter()
                .filter(|event| attempt_of(event) == Some(other))
                .count(),
            4
        );

        // Closing the link summarizes repeats not summarized yet.
        for _ in 0..3 {
            failed_redial(&hub, "refused");
        }
        hub.record(ConnectorEvent::LinkClosed {
            link: LINK,
            reason: CloseReason::LocallyClosed,
        });
        let events = history(&hub);
        assert_eq!(summaries(&events, other), vec![1, 2, 3]);
        assert!(matches!(
            events.last(),
            Some(ConnectorEvent::LinkClosed { link: LINK, .. })
        ));
        // A redial abandoned after its link closed is recorded as it is.
        let late = failed_redial(&hub, "refused");
        assert!(
            history(&hub)
                .iter()
                .any(|event| attempt_of(event) == Some(late))
        );
    }

    #[test_log::test]
    fn a_redial_that_brings_a_channel_up_is_recorded_at_once() {
        let hub = Arc::new(Hub::new());
        opened(&hub);
        failed_redial(&hub, "unreachable");
        failed_redial(&hub, "unreachable");
        let attempt = Attempt::start(&hub, Some(LINK), &addr(), b"proto");
        attempt.dialing("broken", Vec::new());
        // Held: it may yet repeat the failure.
        assert!(
            !history(&hub)
                .iter()
                .any(|event| attempt_of(event) == Some(attempt.number))
        );
        attempt.record(ConnectorEvent::DialConnected {
            attempt: attempt.number,
            backend: "broken".to_string(),
            route: RouteInfo {
                kind: RouteKind::Direct,
                remote: "somewhere".to_string(),
                rtt: None,
                selected: true,
                stats: None,
                details: switchy_p2p::Details::new(),
            },
            security: Security::Native { description: None },
            elapsed: Duration::ZERO,
        });
        assert_eq!(
            history(&hub)
                .iter()
                .filter(|event| attempt_of(event) == Some(attempt.number))
                .count(),
            3
        );
        attempt.dial_done(Ok(LINK));
        // The streak ended; the next failure is recorded in full again.
        let next = failed_redial(&hub, "unreachable");
        assert_eq!(
            history(&hub)
                .iter()
                .filter(|event| attempt_of(event) == Some(next))
                .count(),
            4
        );
    }
}
