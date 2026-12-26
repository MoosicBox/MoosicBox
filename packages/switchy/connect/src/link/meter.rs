//! Measuring a route: its sustained throughput, and whether it is throttled.
//!
//! # Throughput
//!
//! Every [`RoutePolicy::interval`](crate::RoutePolicy::interval) the link
//! reads how many bytes the route sent since the last reading: from the
//! backend's [`RouteStats`] when it keeps them, otherwise from the link's
//! own count of what its streams on the route wrote. A rate only says what
//! the route can carry when there was more to send than it took, so only
//! intervals with *demand* are measured: a write on the route had to wait
//! during the interval, or one was still waiting at its end while the route
//! carried at least [`MIN_WAITING_RATE`], or a writer reported holding data
//! back for its peer during the interval
//! ([`Link::hold_back`](crate::Link::hold_back)) while the route carried at
//! least as much. An application that paces itself by its peer's
//! acknowledgements never fills the route, so its writes never wait, but
//! behind a route out of capacity it still has more to send than gets
//! through. (A writer can wait for reasons
//! that are not the route's capacity: its peer stopped reading that stream,
//! or the write was abandoned after it had to wait. On a route that carries
//! next to nothing meanwhile, such a writer is not demand; a writer behind a
//! route that is out of capacity sees the route keep carrying bytes.) The
//! route's throughput is the mean rate over its recent demand rounds (or,
//! before it has any, the backend's bandwidth estimate).
//!
//! # Rounds of a round trip
//!
//! The meter measures a route over *rounds*: consecutive readings that
//! together last at least the route's round trip (a single reading while
//! the round trip is no longer than the interval). A round has demand when
//! any of its readings would: a write had to wait during it, or a writer
//! was waiting at one of its readings or held data back during it, while
//! the route carried at least [`MIN_WAITING_RATE`] over the whole round.
//!
//! A writer paced by its peer's acknowledgements sends what its window
//! allows, then waits a round trip for the acknowledgements before sending
//! more. Behind a queue whose round trip has outgrown the interval, one
//! interval catches the window going out (and the writer holding back the
//! rest), and the next catches only the wait: judged alone, every other
//! interval would be idle, no run of demand intervals would ever form, and
//! the route would neither be measured at the rate it carries nor caught
//! throttling. Over a round trip the window and the wait even out to the
//! rate the route actually carries.
//!
//! # Throttling
//!
//! A relay that rate-limits a client lets bytes through at a fixed rate
//! however much is queued, while the queue (and so the round-trip time)
//! grows. The link calls a route throttled when, at once:
//!
//! * for [`PLATEAU_INTERVALS`] rounds in a row there was demand on it;
//! * its rate over each [`PLATEAU_SPAN`] consecutive rounds of those
//!   stayed within [`PLATEAU_BAND`] of their mean (a plateau: a
//!   congestion-controlled path still probing for more bandwidth climbs or
//!   swings by more than that); and
//! * its round-trip time is at least [`RTT_RISE`] times the lowest it has
//!   had, and at least [`MIN_QUEUE_DELAY`] above it (the queue is building
//!   behind the limit).
//!
//! The plateau is judged over spans of rounds rather than single ones
//! because a transport sends in bursts (a congestion window's worth per
//! round trip, each packet whole): behind a limit of a dozen packets a
//! second, one round may catch a burst more than the next even though
//! the rate that gets through never changes. Over a span, the bursts even
//! out (its rate is what its rounds sent over how long they lasted); a path
//! that is still speeding up, or whose rate swings over several rounds,
//! does not.
//!
//! An idle route (no demand) or a merely distant one (its round trip high
//! but steady, so never far above its lowest) is never called throttled,
//! whatever its rate.
//!
//! A saturated bottleneck that is not a rate limit looks the same, and is
//! worth leaving for an unthrottled route all the same. A route stays
//! throttled for [`THROTTLE_HOLD`] after it was last detected (it carries no
//! load once the link leaves it, so it could not be detected again), and the
//! hold doubles each time the same route is caught again, up to
//! [`MAX_THROTTLE_HOLD`], so the link does not keep returning to a relay that
//! keeps throttling it.
//!
//! # Settings
//!
//! Each constant named above is the default of a [`MeterSettings`] field,
//! and a link measures by its policy's
//! [`RoutePolicy::meter`](crate::RoutePolicy::meter). A test that must
//! catch a throttle within a second or two shortens
//! [`RoutePolicy::interval`](crate::RoutePolicy::interval) (the meter reads
//! every route once an interval) and the plateau
//! ([`MeterSettings::plateau_intervals`]); a deployment can tighten or
//! loosen the band and the round-trip rise.

use std::collections::VecDeque;
use std::time::Duration;
use switchy_thread::sync::atomic::Ordering;

use switchy_async::time::Instant;
use switchy_p2p::RouteInfo;

use super::stream::Counters;
use crate::observe::{ThrottleEvidence, ThrottleSource};
use crate::policy::{MeterSettings, mean_rate};

/// Consecutive demand intervals whose rates must plateau. One flat interval
/// happens by chance; four (four seconds at the default interval) is a
/// line, while still reacting within seconds.
pub const PLATEAU_INTERVALS: usize = 4;

/// How many consecutive intervals each rate the plateau compares spans
/// (see the module notes): two even out a transport's bursts, and still
/// leave [`PLATEAU_INTERVALS`] three overlapping spans to agree.
pub const PLATEAU_SPAN: usize = 2;

/// How far (as a fraction of their mean) the plateau's span rates may
/// stray.
///
/// Congestion control probing for bandwidth moves a path's rate by more
/// than this over a couple of seconds; a token bucket does not.
pub const PLATEAU_BAND: f64 = 0.10;

/// How far above its lowest the round-trip time must have risen, as a
/// multiple. Queueing behind a limit at least doubles it; jitter on an
/// unloaded path does not.
pub const RTT_RISE: f64 = 2.0;

/// How far above its lowest the round-trip time must have risen, at least.
///
/// A queue behind a rate limit adds tens to hundreds of milliseconds; on a
/// path whose lowest round trip is a millisecond, a millisecond more is
/// jitter, not a queue.
pub const MIN_QUEUE_DELAY: Duration = Duration::from_millis(20);

/// The least a route must carry, in bytes per second, for an interval in
/// which a writer stayed waiting (without a new write having to wait) to
/// count as demand: about a packet a second.
///
/// A route out of capacity keeps carrying what it can (behind even a
/// harsh rate limit, a dozen packets a second); a route whose only writer
/// is stalled by something else (its peer not reading that stream, a write
/// abandoned after it had to wait) carries no more than keepalives.
pub const MIN_WAITING_RATE: u64 = 1_200;

/// How long a route stays throttled after it was last detected.
pub const THROTTLE_HOLD: Duration = Duration::from_secs(60);

/// The longest a repeatedly throttled route's hold grows to.
pub const MAX_THROTTLE_HOLD: Duration = Duration::from_mins(16);

/// The most [`MeterSettings::plateau_intervals`] a meter judges a plateau
/// over; larger settings are clamped to it.
///
/// A meter keeps that many rates and reads them all every interval, and a
/// throttle has to be caught within that many intervals of load.
pub const MAX_PLATEAU_INTERVALS: usize = 32;

/// The longest [`MeterSettings::throttle_hold`] and
/// [`MeterSettings::max_throttle_hold`]: a week.
///
/// Larger settings, up to [`Duration::MAX`] for "never go back", are clamped
/// to it: far longer than a link is expected to outlive the relay it avoids,
/// and far from overflowing a clock's instants.
pub const THROTTLE_HOLD_LIMIT: Duration = Duration::from_hours(7 * 24);

/// Whether `rates` (one per interval, oldest first) are a plateau by the
/// default settings: there are [`PLATEAU_INTERVALS`] of them, and the rate
/// over each [`PLATEAU_SPAN`] consecutive ones is within [`PLATEAU_BAND`] of
/// those span rates' mean ([`MeterSettings::is_plateau`]).
#[cfg(all(test, feature = "tcp"))]
#[must_use]
pub fn is_plateau(rates: &[u64]) -> bool {
    MeterSettings::default().is_plateau(rates)
}

/// Whether a round trip of `rtt` on a route whose lowest was `min_rtt` shows
/// a queue by the default settings ([`MeterSettings::is_queueing`]).
#[cfg(all(test, feature = "tcp"))]
#[must_use]
pub fn is_queueing(rtt: Duration, min_rtt: Duration) -> bool {
    MeterSettings::default().is_queueing(rtt, min_rtt)
}

/// One route's measurements.
#[derive(Debug, Default)]
pub struct Meter {
    /// How it measures (sanitized: see [`MeterSettings::sanitized`]).
    settings: MeterSettings,
    /// The bytes the route had sent when the open round began.
    last_bytes: Option<u64>,
    /// How many writes on the route had had to wait when the open round began.
    last_blocked: u64,
    /// When the open round began.
    last_at: Option<Instant>,
    /// Whether a writer was still waiting at a reading within the open round.
    round_waiting: bool,
    /// Whether a writer reported holding data back within the open round.
    round_held_back: bool,
    /// The latest consecutive demand rounds: each one's rate, and how many
    /// seconds it lasted.
    window: VecDeque<(u64, f64)>,
    min_rtt: Option<Duration>,
    measured: Option<u64>,
    estimate: Option<u64>,
    throttled_until: Option<Instant>,
    strikes: u32,
    /// What the latest detection saw.
    evidence: Option<ThrottleEvidence>,
}

impl Meter {
    /// A meter measuring by `settings`.
    pub fn new(settings: MeterSettings) -> Self {
        Self {
            settings: settings.sanitized(),
            ..Self::default()
        }
    }

    /// Take this interval's reading of a route reporting `route`, whose
    /// streams' counters are `counters`; `held_back` when a writer reported
    /// holding data back for its peer on the route during the interval.
    ///
    /// Readings add up to a round until it lasts at least the route's round
    /// trip (see the module notes); only then is the round measured.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    // Byte rates are far below 2^52 (exact in f64) and non-negative.
    pub fn sample(
        &mut self,
        now: Instant,
        route: &RouteInfo,
        counters: &Counters,
        held_back: bool,
    ) {
        if let Some(rtt) = route.rtt {
            self.min_rtt = Some(self.min_rtt.map_or(rtt, |min| min.min(rtt)));
        }
        if let Some(stats) = &route.stats {
            self.estimate = stats.bandwidth_estimate;
        }
        let bytes = route.stats.map_or_else(
            || counters.sent.load(Ordering::Relaxed),
            |stats| stats.bytes_sent,
        );
        let blocked = counters.blocked.load(Ordering::Relaxed);
        let waiting = counters.waiting.load(Ordering::Relaxed) > 0;
        let (Some(last_bytes), Some(last_at)) = (self.last_bytes, self.last_at) else {
            self.begin_round(now, bytes, blocked);
            return;
        };
        let round = now.duration_since(last_at);
        if round.is_zero() {
            self.begin_round(now, bytes, blocked);
            return;
        }
        self.round_waiting |= waiting;
        self.round_held_back |= held_back;
        // A writer paced by its peer's acknowledgements sends a window, then
        // waits a round trip for them: a round shorter than the round trip
        // catches the window or the wait, and neither is the route's rate.
        if route.rtt.is_some_and(|rtt| round < rtt) {
            return;
        }
        let was_blocked = blocked > self.last_blocked;
        let (waiting, held_back) = (self.round_waiting, self.round_held_back);
        self.begin_round(now, bytes, blocked);
        let elapsed = round.as_secs_f64();
        let rate = (bytes.saturating_sub(last_bytes) as f64 / elapsed) as u64;
        if !(was_blocked || (waiting || held_back) && rate >= self.settings.min_waiting_rate) {
            self.window.clear();
            return;
        }
        log::trace!(
            "demand round of {round:?}: {rate} B/s, rtt {:?} (lowest {:?})",
            route.rtt,
            self.min_rtt
        );
        self.window.push_back((rate, elapsed));
        while self.window.len() > self.settings.plateau_intervals {
            self.window.pop_front();
        }
        self.measured = Some(mean_rate(self.window.make_contiguous()) as u64);
        if self.settings.is_plateau_over(self.window.make_contiguous())
            && let (Some(rtt), Some(min_rtt)) = (route.rtt, self.min_rtt)
            && self.settings.is_queueing(rtt, min_rtt)
        {
            if !self.is_throttled(now) {
                self.strikes = self.strikes.saturating_add(1);
            }
            let hold = self
                .settings
                .throttle_hold
                .saturating_mul(1 << self.strikes.saturating_sub(1).min(8))
                .min(self.settings.max_throttle_hold);
            // The hold is at most THROTTLE_HOLD_LIMIT (sanitized), so this only
            // fails on a clock near the end of its range: keep the deadline as
            // it was rather than panic in the link's tick.
            if let Some(until) = now.checked_add(hold) {
                self.throttled_until = Some(until);
            }
            self.evidence = Some(ThrottleEvidence {
                source: ThrottleSource::Local,
                rates: self.window.iter().map(|(rate, _)| *rate).collect(),
                rtt: Some(rtt),
                min_rtt: Some(min_rtt),
                hold,
                strikes: self.strikes,
            });
        }
    }

    /// Begin a new round at `now`, the route having sent `bytes` and had
    /// `blocked` writes wait.
    const fn begin_round(&mut self, now: Instant, bytes: u64, blocked: u64) {
        self.last_bytes = Some(bytes);
        self.last_blocked = blocked;
        self.last_at = Some(now);
        self.round_waiting = false;
        self.round_held_back = false;
    }

    /// Its sustained throughput, in bytes per second.
    #[must_use]
    pub fn throughput(&self) -> Option<u64> {
        self.measured.or(self.estimate)
    }

    /// Whether it is throttled at `now`.
    pub fn is_throttled(&self, now: Instant) -> bool {
        self.throttled_until.is_some_and(|until| until > now)
    }

    /// How many times it was caught throttling (each time it went from
    /// unthrottled to throttled).
    pub const fn strikes(&self) -> u32 {
        self.strikes
    }

    /// The lowest round-trip time seen on the route.
    pub const fn min_rtt(&self) -> Option<Duration> {
        self.min_rtt
    }

    /// What the latest detection saw, while the route counts as throttled.
    pub fn evidence(&self, now: Instant) -> Option<ThrottleEvidence> {
        self.evidence.clone().filter(|_| self.is_throttled(now))
    }
}

#[cfg(test)]
mod tests {
    use switchy_thread::sync::atomic::Ordering;

    use switchy_p2p::RouteKind;

    use super::*;

    fn route(rtt_ms: u64) -> RouteInfo {
        RouteInfo {
            kind: RouteKind::Direct,
            remote: String::new(),
            rtt: Some(Duration::from_millis(rtt_ms)),
            selected: true,
            stats: None,
            details: switchy_p2p::Details::new(),
        }
    }

    /// Feed `meter` `intervals` one-second intervals of `rate` bytes, with or
    /// without demand, at `rtt_ms`.
    fn feed(
        meter: &mut Meter,
        counters: &Counters,
        now: &mut Instant,
        intervals: usize,
        rate: u64,
        demand: bool,
        rtt_ms: u64,
    ) {
        for _ in 0..intervals {
            *now += Duration::from_secs(1);
            counters.sent.fetch_add(rate, Ordering::Relaxed);
            if demand {
                counters.blocked.fetch_add(1, Ordering::Relaxed);
            }
            meter.sample(*now, &route(rtt_ms), counters, false);
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn a_plateau_under_load_with_rising_rtt_is_throttling() {
        let counters = Counters::default();
        let mut meter = Meter::default();
        let mut now = Instant::now();
        meter.sample(now, &route(20), &counters, false);
        feed(&mut meter, &counters, &mut now, 3, 100_000, true, 80);
        assert!(
            !meter.is_throttled(now),
            "three intervals are not a plateau"
        );
        feed(&mut meter, &counters, &mut now, 1, 100_000, true, 80);
        assert!(meter.is_throttled(now));
        assert_eq!(
            meter.evidence(now),
            Some(ThrottleEvidence {
                source: ThrottleSource::Local,
                rates: vec![100_000; PLATEAU_INTERVALS],
                rtt: Some(Duration::from_millis(80)),
                min_rtt: Some(Duration::from_millis(20)),
                hold: THROTTLE_HOLD,
                strikes: 1,
            })
        );
        assert_eq!(meter.evidence(now + THROTTLE_HOLD), None);
        assert_eq!(meter.throughput(), Some(100_000));
        assert!(meter.is_throttled(now + THROTTLE_HOLD - Duration::from_secs(1)));
        assert!(!meter.is_throttled(now + THROTTLE_HOLD));
    }

    #[test_log::test(switchy_async::test)]
    async fn no_throttling_without_demand_rtt_rise_or_plateau() {
        let counters = Counters::default();
        let mut now = Instant::now();

        let mut idle = Meter::default();
        idle.sample(now, &route(20), &counters, false);
        feed(&mut idle, &counters, &mut now, 8, 100_000, false, 80);
        assert!(!idle.is_throttled(now));
        assert_eq!(idle.throughput(), None, "idle intervals measure nothing");

        let mut low_rtt = Meter::default();
        low_rtt.sample(now, &route(20), &counters, false);
        feed(&mut low_rtt, &counters, &mut now, 8, 100_000, true, 30);
        assert!(!low_rtt.is_throttled(now));

        // Still speeding up: each span faster than the last.
        let mut ramping = Meter::default();
        ramping.sample(now, &route(20), &counters, false);
        for rate in [100_000, 125_000, 150_000, 175_000, 200_000, 225_000] {
            feed(&mut ramping, &counters, &mut now, 1, rate, true, 80);
        }
        assert!(!ramping.is_throttled(now));

        // Swinging over several intervals, as a sawtooth does.
        let mut swinging = Meter::default();
        swinging.sample(now, &route(20), &counters, false);
        for rate in [
            100_000, 100_000, 150_000, 150_000, 100_000, 100_000, 150_000,
        ] {
            feed(&mut swinging, &counters, &mut now, 1, rate, true, 80);
        }
        assert!(!swinging.is_throttled(now));
    }

    /// A transport sends in whole-packet bursts, so behind a limit of a few
    /// packets a second consecutive intervals alternate between more and
    /// fewer packets; the rate over spans of them is still flat.
    #[test_log::test(switchy_async::test)]
    async fn a_bursty_plateau_is_still_a_plateau() {
        let counters = Counters::default();
        let mut meter = Meter::default();
        let mut now = Instant::now();
        meter.sample(now, &route(5), &counters, false);
        for rate in [180_000, 262_000, 197_000, 246_000] {
            feed(&mut meter, &counters, &mut now, 1, rate, true, 430);
        }
        assert!(meter.is_throttled(now));
        assert_eq!(
            meter.evidence(now).map(|evidence| evidence.rates),
            Some(vec![180_000, 262_000, 197_000, 246_000])
        );
    }

    /// A distant route under load (its round trip high but never far above
    /// its lowest) and a near one whose round trip jitters by a
    /// millisecond or two are not throttled, however flat their rate.
    #[test_log::test(switchy_async::test)]
    async fn a_slow_or_jittery_route_is_not_throttled() {
        let counters = Counters::default();
        let mut now = Instant::now();

        let mut distant = Meter::default();
        distant.sample(now, &route(300), &counters, false);
        for rtt in [310, 330, 305, 320, 340, 300, 315, 325] {
            feed(&mut distant, &counters, &mut now, 1, 100_000, true, rtt);
        }
        assert!(!distant.is_throttled(now));
        assert_eq!(distant.throughput(), Some(100_000));

        let mut jittery = Meter::default();
        jittery.sample(now, &route(1), &counters, false);
        for rtt in [2, 3, 1, 3, 2, 3, 3, 2] {
            feed(&mut jittery, &counters, &mut now, 1, 100_000, true, rtt);
        }
        assert!(!jittery.is_throttled(now));
    }

    /// A writer stalled through whole intervals (it waits, and is not woken
    /// to try again) is demand all the same.
    #[test_log::test(switchy_async::test)]
    async fn a_writer_still_waiting_is_demand() {
        let counters = Counters::default();
        let mut meter = Meter::default();
        let mut now = Instant::now();
        meter.sample(now, &route(20), &counters, false);
        counters.waiting.store(1, Ordering::Relaxed);
        feed(&mut meter, &counters, &mut now, 4, 50_000, false, 400);
        assert!(meter.is_throttled(now));
        assert_eq!(meter.throughput(), Some(50_000));

        counters.waiting.store(0, Ordering::Relaxed);
        let mut idle = Meter::default();
        idle.sample(now, &route(20), &counters, false);
        feed(&mut idle, &counters, &mut now, 8, 50_000, false, 400);
        assert!(!idle.is_throttled(now), "nothing waits: no demand");
    }

    /// A writer holding data back for its peer's acknowledgements never
    /// waits on the route, but behind a route out of capacity it is demand:
    /// a plateau with a rising round trip while it holds back is throttling.
    #[test_log::test(switchy_async::test)]
    async fn a_writer_holding_back_is_demand() {
        let counters = Counters::default();
        let mut meter = Meter::default();
        let mut now = Instant::now();
        meter.sample(now, &route(20), &counters, false);
        for _ in 0..PLATEAU_INTERVALS {
            now += Duration::from_secs(1);
            counters.sent.fetch_add(16_000, Ordering::Relaxed);
            meter.sample(now, &route(400), &counters, true);
        }
        assert!(meter.is_throttled(now));
        assert_eq!(meter.throughput(), Some(16_000));
        assert_eq!(
            meter.evidence(now).map(|evidence| evidence.rates),
            Some(vec![16_000; PLATEAU_INTERVALS])
        );

        // The same route without the report: nothing waits, so no demand.
        let mut unreported = Meter::default();
        unreported.sample(now, &route(20), &counters, false);
        feed(&mut unreported, &counters, &mut now, 8, 16_000, false, 400);
        assert!(!unreported.is_throttled(now));
    }

    /// A writer holding back on a route carrying next to nothing (its peer
    /// stopped acknowledging, not the route) is not demand.
    #[test_log::test(switchy_async::test)]
    async fn a_writer_holding_back_on_an_idle_route_is_not_demand() {
        for rate in [0, 40, MIN_WAITING_RATE - 1] {
            let counters = Counters::default();
            let mut meter = Meter::default();
            let mut now = Instant::now();
            meter.sample(now, &route(20), &counters, false);
            for _ in 0..8 {
                now += Duration::from_secs(1);
                counters.sent.fetch_add(rate, Ordering::Relaxed);
                meter.sample(now, &route(400), &counters, true);
            }
            assert_eq!(meter.throughput(), None, "{rate} B/s: measured");
            assert!(!meter.is_throttled(now), "{rate} B/s: throttled");
        }
    }

    /// A writer stalled by something other than the route (its peer stopped
    /// reading that stream, or the write was abandoned after it had to
    /// wait) on a route carrying next to nothing is not demand: the route
    /// keeps the throughput it measured, and is not throttled.
    #[test_log::test(switchy_async::test)]
    async fn a_writer_waiting_on_an_idle_route_is_not_demand() {
        for rate in [0, 40, MIN_WAITING_RATE - 1] {
            let counters = Counters::default();
            let mut meter = Meter::default();
            let mut now = Instant::now();
            meter.sample(now, &route(20), &counters, false);
            feed(&mut meter, &counters, &mut now, 2, 800_000, true, 20);
            assert_eq!(meter.throughput(), Some(800_000));

            // The writer's last write had to wait, and it stays waiting.
            counters.waiting.store(1, Ordering::Relaxed);
            feed(&mut meter, &counters, &mut now, 1, rate, true, 400);
            let measured = meter.throughput();
            assert_eq!(measured, Some((1_600_000 + rate) / 3));
            feed(&mut meter, &counters, &mut now, 8, rate, false, 400);
            assert_eq!(
                meter.throughput(),
                measured,
                "{rate} B/s while a writer waits: measured nothing more"
            );
            assert!(!meter.is_throttled(now), "{rate} B/s: throttled");
        }
    }

    /// Read `meter` every `interval`, `readings` times from `start`, on a
    /// route whose round trip is `rtt_ms` and whose writer is paced by its
    /// peer's acknowledgements: it sends `window` bytes at once, holding the
    /// rest of what it has back, then waits a round trip for the
    /// acknowledgements before sending the next window. Returns whether the
    /// meter caught the throttle, and when.
    #[allow(clippy::too_many_arguments)] // Each is one of the scenario's knobs.
    fn paced(
        meter: &mut Meter,
        counters: &Counters,
        start: Instant,
        interval: Duration,
        rtt_ms: u64,
        window: u64,
        readings: u32,
    ) -> Option<Duration> {
        let rtt = Duration::from_millis(rtt_ms);
        let mut next_window = start + rtt;
        for reading in 1..=readings {
            let now = start + interval * reading;
            let mut held_back = false;
            while next_window <= now {
                counters.sent.fetch_add(window, Ordering::Relaxed);
                held_back = true;
                next_window += rtt;
            }
            meter.sample(now, &route(rtt_ms), counters, held_back);
            if meter.is_throttled(now) {
                return Some(now.duration_since(start));
            }
        }
        None
    }

    /// Behind a throttled relay's queue the round trip (400ms) outgrows the
    /// interval (250ms), and a writer paced by acknowledgements sends a
    /// window, then waits the round trip: one interval catches the window,
    /// the next only the wait. Judged interval by interval, every other one
    /// is idle and the plateau never forms; judged over rounds of at least
    /// a round trip, the route is caught carrying the rate it carries.
    #[test_log::test(switchy_async::test)]
    async fn a_round_trip_longer_than_the_interval_is_measured_over_rounds() {
        let settings = MeterSettings {
            plateau_intervals: 4,
            plateau_band: 0.35,
            ..MeterSettings::default()
        };
        let interval = Duration::from_millis(250);
        let counters = Counters::default();
        let mut meter = Meter::new(settings);
        let start = Instant::now();
        meter.sample(start, &route(20), &counters, false);

        // 6,400 bytes a 400ms round trip: 16,000 bytes a second.
        let mut now = start + interval;
        meter.sample(now, &route(400), &counters, false);
        assert_eq!(
            meter.throughput(),
            None,
            "a reading shorter than the round trip measures nothing yet"
        );
        now += interval;
        counters.sent.fetch_add(6_400, Ordering::Relaxed);
        meter.sample(now, &route(400), &counters, true);
        assert_eq!(meter.throughput(), Some(12_800), "one window in 500ms");

        let mut meter = Meter::new(settings);
        meter.sample(start, &route(20), &counters, false);
        let caught = paced(&mut meter, &counters, start, interval, 400, 6_400, 40);
        // Four rounds of two readings each.
        assert_eq!(caught, Some(Duration::from_secs(2)));
        assert_eq!(meter.throughput(), Some(16_000));
        let evidence = meter.evidence(start + Duration::from_secs(2));
        assert_eq!(
            evidence.map(|evidence| evidence.rates),
            Some(vec![12_800, 12_800, 12_800, 25_600])
        );
    }

    /// The same at the default settings: a writer behind a queue whose round
    /// trip (2s) is twice the default interval sends a window every other
    /// reading, and is caught throttling (where every other reading would
    /// otherwise have cleared the plateau).
    #[test_log::test(switchy_async::test)]
    async fn a_round_trip_longer_than_the_default_interval_is_caught() {
        let interval = crate::RoutePolicy::default().interval;
        let counters = Counters::default();
        let mut meter = Meter::default();
        let start = Instant::now();
        meter.sample(start, &route(20), &counters, false);
        let caught = paced(&mut meter, &counters, start, interval, 2_000, 32_000, 40);
        assert_eq!(caught, Some(Duration::from_secs(8)));
        assert_eq!(meter.throughput(), Some(16_000));
        assert_eq!(
            meter
                .evidence(start + Duration::from_secs(8))
                .map(|evidence| evidence.rates),
            Some(vec![16_000; PLATEAU_INTERVALS])
        );
    }

    /// Rounds of a long round trip do not make an idle route, or one whose
    /// writer holds back while it carries next to nothing, into demand.
    #[test_log::test(switchy_async::test)]
    async fn a_long_round_trip_does_not_make_an_idle_route_demand() {
        let interval = Duration::from_millis(250);
        for (window, label) in [(0, "idle"), (40, "carrying next to nothing")] {
            let counters = Counters::default();
            let mut meter = Meter::default();
            let start = Instant::now();
            meter.sample(start, &route(20), &counters, false);
            assert_eq!(
                paced(&mut meter, &counters, start, interval, 900, window, 80),
                None,
                "{label}: throttled"
            );
            assert_eq!(meter.throughput(), None, "{label}: measured");
        }
    }

    /// The defaults are the documented constants, so a policy that does not
    /// set the meter measures exactly as before it could.
    #[test_log::test]
    fn the_default_settings_are_the_constants() {
        assert_eq!(
            MeterSettings::default(),
            MeterSettings {
                plateau_intervals: 4,
                plateau_span: 2,
                plateau_band: 0.10,
                rtt_rise: 2.0,
                min_queue_delay: Duration::from_millis(20),
                min_waiting_rate: 1_200,
                throttle_hold: Duration::from_secs(60),
                max_throttle_hold: Duration::from_mins(16),
            }
        );
        assert_eq!(
            crate::RoutePolicy::default().meter,
            MeterSettings::default()
        );
        assert_eq!(
            MeterSettings::default().detection_window(crate::RoutePolicy::default().interval),
            Duration::from_secs(4)
        );
        assert_eq!(Meter::default().settings, MeterSettings::default());
    }

    /// Settings out of range are brought into it rather than breaking the
    /// meter: no plateau of zero intervals, no span longer than the plateau.
    #[test_log::test]
    fn settings_are_sanitized() {
        let settings = MeterSettings {
            plateau_intervals: 0,
            plateau_span: 9,
            plateau_band: f64::NAN,
            rtt_rise: -1.0,
            throttle_hold: Duration::from_secs(10),
            max_throttle_hold: Duration::from_secs(1),
            ..MeterSettings::default()
        }
        .sanitized();
        assert_eq!(settings.plateau_intervals, 1);
        assert_eq!(settings.plateau_span, 1);
        assert!(settings.plateau_band.abs() < f64::EPSILON);
        assert!(settings.rtt_rise.abs() < f64::EPSILON);
        assert_eq!(settings.max_throttle_hold, Duration::from_secs(10));
        assert!(settings.is_plateau(&[5]));
        assert!(!settings.is_plateau(&[]));
    }

    /// A short window (readings a quarter second apart, a plateau of three)
    /// catches a throttle within a second of load, and holds it for the
    /// configured hold; the defaults on the same readings have not caught
    /// it yet.
    #[test_log::test(switchy_async::test)]
    async fn a_short_window_catches_a_throttle_quickly() {
        let settings = MeterSettings {
            plateau_intervals: 3,
            throttle_hold: Duration::from_secs(5),
            ..MeterSettings::default()
        };
        let interval = Duration::from_millis(250);
        assert_eq!(
            settings.detection_window(interval),
            Duration::from_millis(750)
        );
        let counters = Counters::default();
        let mut fast = Meter::new(settings);
        let mut default = Meter::default();
        let start = Instant::now();
        let mut now = start;
        fast.sample(now, &route(20), &counters, false);
        default.sample(now, &route(20), &counters, false);
        let mut caught = None;
        for _ in 0..8 {
            now += interval;
            counters.sent.fetch_add(25_000, Ordering::Relaxed);
            counters.blocked.fetch_add(1, Ordering::Relaxed);
            fast.sample(now, &route(80), &counters, false);
            default.sample(now, &route(80), &counters, false);
            if fast.is_throttled(now) {
                caught = Some(now.duration_since(start));
                break;
            }
        }
        assert_eq!(caught, Some(Duration::from_millis(750)));
        assert!(
            !default.is_throttled(now),
            "the defaults need four readings"
        );
        let evidence = fast.evidence(now).expect("evidence");
        assert_eq!(evidence.rates, vec![100_000; 3]);
        assert_eq!(evidence.hold, Duration::from_secs(5));
        assert!(fast.is_throttled(now + Duration::from_millis(4_999)));
        assert!(!fast.is_throttled(now + Duration::from_secs(5)));
    }

    #[test_log::test(switchy_async::test)]
    async fn out_of_range_settings_are_clamped() {
        let settings = MeterSettings {
            plateau_intervals: usize::MAX,
            plateau_span: usize::MAX,
            throttle_hold: Duration::MAX,
            max_throttle_hold: Duration::MAX,
            ..MeterSettings::default()
        }
        .sanitized();
        assert_eq!(settings.plateau_intervals, MAX_PLATEAU_INTERVALS);
        assert_eq!(settings.plateau_span, MAX_PLATEAU_INTERVALS);
        assert_eq!(settings.throttle_hold, THROTTLE_HOLD_LIMIT);
        assert_eq!(settings.max_throttle_hold, THROTTLE_HOLD_LIMIT);
        let interval = Duration::from_secs(1);
        assert_eq!(
            settings.detection_window(interval),
            interval * u32::try_from(MAX_PLATEAU_INTERVALS).unwrap()
        );
    }

    /// A hold of `Duration::MAX` ("never go back") is a long hold, not an
    /// overflowing deadline that panics in the link's tick.
    #[test_log::test(switchy_async::test)]
    async fn an_unbounded_hold_is_held_at_the_limit() {
        let counters = Counters::default();
        let mut meter = Meter::new(MeterSettings {
            throttle_hold: Duration::MAX,
            max_throttle_hold: Duration::MAX,
            ..MeterSettings::default()
        });
        let mut now = Instant::now();
        meter.sample(now, &route(20), &counters, false);
        feed(&mut meter, &counters, &mut now, 4, 100_000, true, 80);
        assert!(meter.is_throttled(now));
        assert_eq!(
            meter.evidence(now).expect("evidence").hold,
            THROTTLE_HOLD_LIMIT
        );
        assert!(meter.is_throttled(now + THROTTLE_HOLD_LIMIT - Duration::from_secs(1)));
        assert!(!meter.is_throttled(now + THROTTLE_HOLD_LIMIT));
    }

    /// The window never grows past the clamped plateau, however long a
    /// loaded route stays flat without its round trip rising.
    #[test_log::test(switchy_async::test)]
    async fn a_huge_plateau_setting_keeps_a_bounded_window() {
        let counters = Counters::default();
        let mut meter = Meter::new(MeterSettings {
            plateau_intervals: usize::MAX,
            ..MeterSettings::default()
        });
        let mut now = Instant::now();
        meter.sample(now, &route(20), &counters, false);
        feed(
            &mut meter,
            &counters,
            &mut now,
            MAX_PLATEAU_INTERVALS * 4,
            100_000,
            true,
            20,
        );
        assert_eq!(meter.window.len(), MAX_PLATEAU_INTERVALS);
        assert!(!meter.is_throttled(now));
    }

    #[test_log::test(switchy_async::test)]
    async fn the_hold_grows_for_a_route_caught_again() {
        let counters = Counters::default();
        let mut meter = Meter::default();
        let mut now = Instant::now();
        meter.sample(now, &route(20), &counters, false);
        feed(&mut meter, &counters, &mut now, 4, 50_000, true, 100);
        assert!(meter.is_throttled(now));
        now += THROTTLE_HOLD;
        assert!(!meter.is_throttled(now));
        feed(&mut meter, &counters, &mut now, 1, 0, false, 20);
        feed(&mut meter, &counters, &mut now, 4, 50_000, true, 100);
        assert!(meter.is_throttled(now + THROTTLE_HOLD));
        assert!(!meter.is_throttled(now + THROTTLE_HOLD * 2));
    }
}
