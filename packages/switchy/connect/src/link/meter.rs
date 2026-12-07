//! Measuring a route: its sustained throughput, and whether it is throttled.
//!
//! # Throughput
//!
//! Every [`RoutePolicy::interval`](crate::RoutePolicy::interval) the link
//! reads how many bytes the route sent since the last reading: from the
//! backend's [`RouteStats`] when it keeps them, otherwise from the link's
//! own count of what its streams on the route wrote. A rate only says what
//! the route can carry when there was more to send than it took, so only
//! intervals with *demand* (a write on the route had to wait) are measured;
//! the route's throughput is the mean of its recent demand intervals (or,
//! before it has any, the backend's bandwidth estimate).
//!
//! # Throttling
//!
//! A relay that rate-limits a client lets bytes through at a fixed rate
//! however much is queued, while the queue (and so the round-trip time)
//! grows. The link calls a route throttled when, at once:
//!
//! * for [`PLATEAU_INTERVALS`] intervals in a row there was demand on it;
//! * its rate over those intervals stayed within [`PLATEAU_BAND`] of their
//!   mean (a plateau: a congestion-controlled path still probing for more
//!   bandwidth wobbles more than that); and
//! * its round-trip time is at least [`RTT_RISE`] times the lowest it has
//!   had (the queue is building behind the limit).
//!
//! A saturated bottleneck that is not a rate limit looks the same, and is
//! worth leaving for an unthrottled route all the same. A route stays
//! throttled for [`THROTTLE_HOLD`] after it was last detected (it carries no
//! load once the link leaves it, so it could not be detected again), and the
//! hold doubles each time the same route is caught again, up to
//! [`MAX_THROTTLE_HOLD`], so the link does not keep returning to a relay that
//! keeps throttling it.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::time::Duration;

use switchy_async::time::Instant;
use switchy_p2p::RouteInfo;

use super::stream::Counters;
use crate::observe::{ThrottleEvidence, ThrottleSource};

/// Consecutive demand intervals whose rates must plateau. One flat interval
/// happens by chance; four (four seconds at the default interval) is a
/// line, while still reacting within seconds.
pub const PLATEAU_INTERVALS: usize = 4;

/// How far (as a fraction of their mean) the plateau's rates may stray.
///
/// Congestion control probing for bandwidth moves a path's rate by more
/// than this from one second to the next; a token bucket does not.
pub const PLATEAU_BAND: f64 = 0.10;

/// How far above its lowest the round-trip time must have risen. Queueing
/// behind a limit at least doubles it; jitter on an unloaded path does not.
pub const RTT_RISE: f64 = 2.0;

/// How long a route stays throttled after it was last detected.
pub const THROTTLE_HOLD: Duration = Duration::from_secs(60);

/// The longest a repeatedly throttled route's hold grows to.
pub const MAX_THROTTLE_HOLD: Duration = Duration::from_mins(16);

/// One route's measurements.
#[derive(Debug, Default)]
pub struct Meter {
    last_bytes: Option<u64>,
    last_blocked: u64,
    last_at: Option<Instant>,
    /// The rates of the latest consecutive demand intervals.
    window: VecDeque<u64>,
    min_rtt: Option<Duration>,
    measured: Option<u64>,
    estimate: Option<u64>,
    throttled_until: Option<Instant>,
    strikes: u32,
    /// What the latest detection saw.
    evidence: Option<ThrottleEvidence>,
}

impl Meter {
    /// Take this interval's reading of a route reporting `route`, whose
    /// streams' counters are `counters`.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    // Byte rates are far below 2^52 (exact in f64) and non-negative.
    pub fn sample(&mut self, now: Instant, route: &RouteInfo, counters: &Counters) {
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
        let (Some(last_bytes), Some(last_at)) = (self.last_bytes, self.last_at) else {
            self.last_bytes = Some(bytes);
            self.last_blocked = blocked;
            self.last_at = Some(now);
            return;
        };
        let elapsed = now.duration_since(last_at).as_secs_f64();
        let demand = blocked > self.last_blocked;
        self.last_bytes = Some(bytes);
        self.last_blocked = blocked;
        self.last_at = Some(now);
        if elapsed <= 0.0 {
            return;
        }
        if !demand {
            self.window.clear();
            return;
        }
        let rate = (bytes.saturating_sub(last_bytes) as f64 / elapsed) as u64;
        self.window.push_back(rate);
        while self.window.len() > PLATEAU_INTERVALS {
            self.window.pop_front();
        }
        let mean = self.window.iter().sum::<u64>() as f64 / self.window.len() as f64;
        self.measured = Some(mean as u64);
        if self.window.len() == PLATEAU_INTERVALS
            && mean > 0.0
            && self
                .window
                .iter()
                .all(|&rate| (rate as f64 - mean).abs() <= mean * PLATEAU_BAND)
            && let (Some(rtt), Some(min_rtt)) = (route.rtt, self.min_rtt)
            && rtt.as_secs_f64() >= min_rtt.as_secs_f64() * RTT_RISE
        {
            if !self.is_throttled(now) {
                self.strikes = self.strikes.saturating_add(1);
            }
            let hold = THROTTLE_HOLD
                .saturating_mul(1 << self.strikes.saturating_sub(1).min(8))
                .min(MAX_THROTTLE_HOLD);
            self.throttled_until = Some(now + hold);
            self.evidence = Some(ThrottleEvidence {
                source: ThrottleSource::Local,
                rates: self.window.iter().copied().collect(),
                rtt: Some(rtt),
                min_rtt: Some(min_rtt),
                hold,
                strikes: self.strikes,
            });
        }
    }

    /// Its sustained throughput, in bytes per second.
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
    use std::sync::atomic::Ordering;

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
            meter.sample(*now, &route(rtt_ms), counters);
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn a_plateau_under_load_with_rising_rtt_is_throttling() {
        let counters = Counters::default();
        let mut meter = Meter::default();
        let mut now = Instant::now();
        meter.sample(now, &route(20), &counters);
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
        idle.sample(now, &route(20), &counters);
        feed(&mut idle, &counters, &mut now, 8, 100_000, false, 80);
        assert!(!idle.is_throttled(now));
        assert_eq!(idle.throughput(), None, "idle intervals measure nothing");

        let mut low_rtt = Meter::default();
        low_rtt.sample(now, &route(20), &counters);
        feed(&mut low_rtt, &counters, &mut now, 8, 100_000, true, 30);
        assert!(!low_rtt.is_throttled(now));

        let mut probing = Meter::default();
        probing.sample(now, &route(20), &counters);
        for rate in [100_000, 140_000, 90_000, 150_000, 120_000, 80_000] {
            feed(&mut probing, &counters, &mut now, 1, rate, true, 80);
        }
        assert!(!probing.is_throttled(now));
    }

    #[test_log::test(switchy_async::test)]
    async fn the_hold_grows_for_a_route_caught_again() {
        let counters = Counters::default();
        let mut meter = Meter::default();
        let mut now = Instant::now();
        meter.sample(now, &route(20), &counters);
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
