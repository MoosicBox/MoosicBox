//! How a link chooses among the routes it could use.
//!
//! Every candidate route (a backend's channel to the peer, and within it the
//! route that backend reports) is scored by a [`RoutePolicy`]'s criteria;
//! the link sends new streams on the best one, and moves to a better one only
//! when it beats the current one by [`RoutePolicy::min_improvement`] for
//! [`RoutePolicy::settle`] (so measurements that wobble do not make it flap).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use switchy_p2p::{RouteInfo, RouteKind};

use crate::observe::CriterionScore;

/// A candidate route, as the policy sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The backend that provides it.
    pub backend: String,
    /// The route the backend reports.
    pub route: RouteInfo,
    /// Sustained throughput measured on it, in bytes per second, when the
    /// link has measured any.
    pub throughput: Option<u64>,
    /// Whether the link detected throttling on it: throughput held near a
    /// ceiling while round-trip time rose (a relay's rate limit).
    pub throttled: bool,
}

/// One thing a policy weighs. Each produces a score in `0.0..=1.0` (higher is
/// better) multiplied by its weight; a candidate's score is the sum.
#[derive(Clone)]
#[non_exhaustive]
pub enum Criterion {
    /// Lower round-trip time is better.
    Latency {
        /// Its weight.
        weight: f64,
    },
    /// Higher measured throughput is better.
    Throughput {
        /// Its weight.
        weight: f64,
    },
    /// Direct routes over relayed ones.
    Direct {
        /// Its weight.
        weight: f64,
    },
    /// Backends (or relays, by URL) earlier in `order` are better; ones not
    /// listed score zero.
    Prefer {
        /// Backend names or relay URLs, best first.
        order: Vec<String>,
        /// Its weight.
        weight: f64,
    },
    /// A throttled route scores zero, others one.
    AvoidThrottled {
        /// Its weight.
        weight: f64,
    },
    /// Anything else.
    Custom {
        /// For logs.
        name: String,
        /// The score, in `0.0..=1.0`.
        score: Arc<dyn Fn(&Candidate) -> f64 + Send + Sync>,
        /// Its weight.
        weight: f64,
    },
}

impl fmt::Debug for Criterion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Latency { weight } => write!(formatter, "Latency({weight})"),
            Self::Throughput { weight } => write!(formatter, "Throughput({weight})"),
            Self::Direct { weight } => write!(formatter, "Direct({weight})"),
            Self::Prefer { order, weight } => write!(formatter, "Prefer({order:?}, {weight})"),
            Self::AvoidThrottled { weight } => write!(formatter, "AvoidThrottled({weight})"),
            Self::Custom { name, weight, .. } => write!(formatter, "Custom({name}, {weight})"),
        }
    }
}

/// Its name in decisions ([`CriterionScore::criterion`]): `latency`,
/// `throughput`, `direct`, `prefer`, `avoid_throttled`, or `custom:` and the
/// custom criterion's name.
impl fmt::Display for Criterion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Latency { .. } => formatter.write_str("latency"),
            Self::Throughput { .. } => formatter.write_str("throughput"),
            Self::Direct { .. } => formatter.write_str("direct"),
            Self::Prefer { .. } => formatter.write_str("prefer"),
            Self::AvoidThrottled { .. } => formatter.write_str("avoid_throttled"),
            Self::Custom { name, .. } => write!(formatter, "custom:{name}"),
        }
    }
}

/// How a link picks and changes routes.
#[derive(Clone, Debug)]
pub struct RoutePolicy {
    /// What to weigh.
    pub criteria: Vec<Criterion>,
    /// How much better (as a fraction of the current score) a candidate
    /// must be to replace the current route.
    pub min_improvement: f64,
    /// How long a candidate must stay better before the link moves to it.
    pub settle: Duration,
    /// How often to re-score routes and look for new ones.
    pub interval: Duration,
    /// How long a replaced route may keep carrying its open streams before
    /// it is closed; `None` keeps it until they are all finished, however
    /// long that is (streams that last hours, an attach or a forward, keep
    /// their route). Streams stay on the route they opened on: a consumer
    /// that wants a long-lived stream on the new route reopens it when the
    /// link reports [`crate::LinkEvent::RouteDraining`].
    pub drain: Option<Duration>,
    /// How long a link with no route left keeps trying to get one back (the
    /// dialer redialing, the acceptor waiting for it) before it closes.
    pub reconnect_window: Duration,
    /// How each route's throughput is measured and throttling detected
    /// (both sides measure; the meter reads every route once an
    /// [`Self::interval`]).
    pub meter: MeterSettings,
}

/// How a link measures its routes and tells a throttled one (see
/// [`PLATEAU_INTERVALS`](crate::link::PLATEAU_INTERVALS) for the method).
///
/// The defaults are the constants in [`crate::link`] each field names, tuned
/// to catch a relay's rate limit within seconds without ever calling a
/// congestion-controlled path throttled. The meter reads each route once
/// every [`RoutePolicy::interval`], so a throttle is caught after about
/// `interval * plateau_intervals` of load.
///
/// # Catching a throttle quickly
///
/// Integration tests that must see a throttled route switched away from
/// within a couple of seconds shorten the interval and the plateau, and the
/// hold so the route comes back soon after:
///
/// ```
/// use std::time::Duration;
///
/// use switchy_connect::{MeterSettings, RoutePolicy};
///
/// let policy = RoutePolicy {
///     interval: Duration::from_millis(250),
///     settle: Duration::from_millis(250),
///     meter: MeterSettings {
///         plateau_intervals: 3,
///         throttle_hold: Duration::from_secs(5),
///         ..MeterSettings::default()
///     },
///     ..RoutePolicy::default()
/// };
/// // Three readings 250ms apart: caught after about 750ms of load.
/// assert_eq!(
///     policy.meter.detection_window(policy.interval),
///     Duration::from_millis(750)
/// );
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeterSettings {
    /// Consecutive demand intervals whose rates must plateau
    /// ([`PLATEAU_INTERVALS`](crate::link::PLATEAU_INTERVALS)); from 1 to
    /// [`MAX_PLATEAU_INTERVALS`](crate::link::MAX_PLATEAU_INTERVALS).
    pub plateau_intervals: usize,
    /// How many consecutive intervals each rate the plateau compares spans
    /// ([`PLATEAU_SPAN`](crate::link::PLATEAU_SPAN)); from 1 to
    /// [`Self::plateau_intervals`].
    pub plateau_span: usize,
    /// How far (as a fraction of their mean) the plateau's span rates may
    /// stray ([`PLATEAU_BAND`](crate::link::PLATEAU_BAND)).
    pub plateau_band: f64,
    /// How far above its lowest the round-trip time must have risen, as a
    /// multiple ([`RTT_RISE`](crate::link::RTT_RISE)).
    pub rtt_rise: f64,
    /// How far above its lowest the round-trip time must have risen, at
    /// least ([`MIN_QUEUE_DELAY`](crate::link::MIN_QUEUE_DELAY)).
    pub min_queue_delay: Duration,
    /// The least a route must carry, in bytes per second, for an interval
    /// in which a writer stayed waiting to count as demand
    /// ([`MIN_WAITING_RATE`](crate::link::MIN_WAITING_RATE)).
    pub min_waiting_rate: u64,
    /// How long a route stays throttled after it was last detected
    /// ([`THROTTLE_HOLD`](crate::link::THROTTLE_HOLD)); it doubles each
    /// time the same route is caught again. At most
    /// [`THROTTLE_HOLD_LIMIT`](crate::link::THROTTLE_HOLD_LIMIT).
    pub throttle_hold: Duration,
    /// The longest a repeatedly throttled route's hold grows to
    /// ([`MAX_THROTTLE_HOLD`](crate::link::MAX_THROTTLE_HOLD)); never less
    /// than [`Self::throttle_hold`], and at most
    /// [`THROTTLE_HOLD_LIMIT`](crate::link::THROTTLE_HOLD_LIMIT).
    pub max_throttle_hold: Duration,
}

impl Default for MeterSettings {
    fn default() -> Self {
        use crate::link::{
            MAX_THROTTLE_HOLD, MIN_QUEUE_DELAY, MIN_WAITING_RATE, PLATEAU_BAND, PLATEAU_INTERVALS,
            PLATEAU_SPAN, RTT_RISE, THROTTLE_HOLD,
        };
        Self {
            plateau_intervals: PLATEAU_INTERVALS,
            plateau_span: PLATEAU_SPAN,
            plateau_band: PLATEAU_BAND,
            rtt_rise: RTT_RISE,
            min_queue_delay: MIN_QUEUE_DELAY,
            min_waiting_rate: MIN_WAITING_RATE,
            throttle_hold: THROTTLE_HOLD,
            max_throttle_hold: MAX_THROTTLE_HOLD,
        }
    }
}

impl MeterSettings {
    /// These settings with every value in range: from one to
    /// [`MAX_PLATEAU_INTERVALS`](crate::link::MAX_PLATEAU_INTERVALS) plateau
    /// intervals, a span from one to the plateau's length, no negative (or
    /// NaN) band or rise, and holds of at most
    /// [`THROTTLE_HOLD_LIMIT`](crate::link::THROTTLE_HOLD_LIMIT), the maximum
    /// no shorter than the hold. A link measures by its policy's settings
    /// sanitized so.
    #[must_use]
    pub fn sanitized(self) -> Self {
        use crate::link::{MAX_PLATEAU_INTERVALS, THROTTLE_HOLD_LIMIT};
        let plateau_intervals = self.plateau_intervals.clamp(1, MAX_PLATEAU_INTERVALS);
        let throttle_hold = self.throttle_hold.min(THROTTLE_HOLD_LIMIT);
        let non_negative = |value: f64| if value.is_nan() { 0.0 } else { value.max(0.0) };
        Self {
            plateau_intervals,
            plateau_span: self.plateau_span.clamp(1, plateau_intervals),
            plateau_band: non_negative(self.plateau_band),
            rtt_rise: non_negative(self.rtt_rise),
            throttle_hold,
            max_throttle_hold: self
                .max_throttle_hold
                .min(THROTTLE_HOLD_LIMIT)
                .max(throttle_hold),
            ..self
        }
    }

    /// About how long a route must be under load before a throttle on it is
    /// caught, when the meter reads it every `interval`:
    /// `interval * plateau_intervals` (sanitized).
    ///
    /// That holds while the route's round trip is no longer than `interval`.
    /// The meter measures a route over rounds of readings lasting at least
    /// its round trip, so behind a queue whose round trip outgrows `interval`,
    /// each of the plateau's readings lasts the round trip rounded up to
    /// whole intervals.
    #[must_use]
    pub fn detection_window(&self, interval: Duration) -> Duration {
        let intervals = u32::try_from(self.sanitized().plateau_intervals).unwrap_or(u32::MAX);
        interval.saturating_mul(intervals)
    }

    /// Whether `rates` (one per interval, oldest first) are a plateau: there
    /// are [`Self::plateau_intervals`] of them, and the rate over each
    /// [`Self::plateau_span`] consecutive ones is within
    /// [`Self::plateau_band`] of those span rates' mean.
    #[must_use]
    pub fn is_plateau(&self, rates: &[u64]) -> bool {
        let timed: Vec<(u64, f64)> = rates.iter().map(|rate| (*rate, 1.0)).collect();
        self.is_plateau_over(&timed)
    }

    /// [`Self::is_plateau`] over readings that may have lasted different
    /// times: `readings` are each one's rate and how many seconds it lasted,
    /// and the rate over consecutive ones is what they sent over how long
    /// they lasted.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // Byte rates are far below 2^52 (exact in f64).
    pub(crate) fn is_plateau_over(&self, readings: &[(u64, f64)]) -> bool {
        let settings = self.sanitized();
        if readings.len() != settings.plateau_intervals {
            return false;
        }
        let spans: Vec<f64> = readings
            .windows(settings.plateau_span)
            .map(mean_rate)
            .collect();
        let mean = spans.iter().sum::<f64>() / spans.len() as f64;
        mean > 0.0
            && spans
                .iter()
                .all(|rate| (rate - mean).abs() <= mean * settings.plateau_band)
    }

    /// Whether a round trip of `rtt` on a route whose lowest was `min_rtt`
    /// shows a queue: at least [`Self::rtt_rise`] times the lowest and
    /// [`Self::min_queue_delay`] above it.
    #[must_use]
    pub fn is_queueing(&self, rtt: Duration, min_rtt: Duration) -> bool {
        rtt.as_secs_f64() >= min_rtt.as_secs_f64() * self.rtt_rise
            && rtt.saturating_sub(min_rtt) >= self.min_queue_delay
    }
}

/// The rate over consecutive `readings` (each one's rate in bytes per
/// second, and how many seconds it lasted): what they sent over how long
/// they lasted; zero over no time.
#[allow(clippy::cast_precision_loss)] // Byte rates are far below 2^52 (exact in f64).
pub(crate) fn mean_rate(readings: &[(u64, f64)]) -> f64 {
    let (sent, seconds) = readings
        .iter()
        .fold((0.0, 0.0), |(sent, seconds), (rate, elapsed)| {
            (sent + *rate as f64 * elapsed, seconds + elapsed)
        });
    if seconds > 0.0 { sent / seconds } else { 0.0 }
}

impl Default for RoutePolicy {
    /// Avoid throttled routes above all, then prefer direct routes, then
    /// lower latency and higher throughput.
    fn default() -> Self {
        Self {
            criteria: vec![
                Criterion::AvoidThrottled { weight: 4.0 },
                Criterion::Direct { weight: 2.0 },
                Criterion::Latency { weight: 1.0 },
                Criterion::Throughput { weight: 1.0 },
            ],
            min_improvement: 0.2,
            settle: Duration::from_secs(3),
            interval: Duration::from_secs(1),
            drain: Some(Duration::from_secs(120)),
            reconnect_window: crate::link::RECONNECT_WINDOW,
            meter: MeterSettings::default(),
        }
    }
}

/// The score a route with no measurement of something gets for it: neither
/// rewarded nor punished for what is unknown.
const UNKNOWN_SCORE: f64 = 0.5;

/// The score [`Criterion::Direct`] gives a route that is neither direct nor
/// relayed ([`RouteKind::Other`]): a LAN socket or a tunnel may be as good as
/// a direct path or no better than a relay, so it sits between them.
const OTHER_KIND_DIRECT_SCORE: f64 = 0.5;

impl Criterion {
    /// Its weight.
    #[must_use]
    pub const fn weight(&self) -> f64 {
        match self {
            Self::Latency { weight }
            | Self::Throughput { weight }
            | Self::Direct { weight }
            | Self::Prefer { weight, .. }
            | Self::AvoidThrottled { weight }
            | Self::Custom { weight, .. } => *weight,
        }
    }

    /// The score, in `0.0..=1.0`, it gives `candidate` among `all` (relative
    /// criteria, latency and throughput, compare against the best of `all`).
    #[must_use]
    pub fn score(&self, candidate: &Candidate, all: &[Candidate]) -> f64 {
        let score = match self {
            Self::Latency { .. } => latency_score(candidate, all),
            Self::Throughput { .. } => throughput_score(candidate, all),
            Self::Direct { .. } => match candidate.route.kind {
                RouteKind::Direct => 1.0,
                RouteKind::Relayed { .. } => 0.0,
                _ => OTHER_KIND_DIRECT_SCORE,
            },
            Self::Prefer { order, .. } => prefer_score(order, candidate),
            Self::AvoidThrottled { .. } => {
                if candidate.throttled {
                    0.0
                } else {
                    1.0
                }
            }
            Self::Custom { score, .. } => score(candidate),
        };
        if score.is_nan() {
            0.0
        } else {
            score.clamp(0.0, 1.0)
        }
    }
}

/// The best round-trip time among `all` over this one's (`1.0` for the
/// fastest); [`UNKNOWN_SCORE`] when it has none measured.
fn latency_score(candidate: &Candidate, all: &[Candidate]) -> f64 {
    let Some(rtt) = candidate.route.rtt else {
        return UNKNOWN_SCORE;
    };
    let best = all
        .iter()
        .filter_map(|other| other.route.rtt)
        .chain(std::iter::once(rtt))
        .min()
        .unwrap_or(rtt);
    if rtt.is_zero() {
        return 1.0;
    }
    best.as_secs_f64() / rtt.as_secs_f64()
}

/// This one's throughput over the best among `all` (`1.0` for the
/// fastest); [`UNKNOWN_SCORE`] when it has none measured.
#[allow(clippy::cast_precision_loss)] // Byte rates far below 2^52 are exact; ratios need no more.
fn throughput_score(candidate: &Candidate, all: &[Candidate]) -> f64 {
    let Some(throughput) = candidate.throughput else {
        return UNKNOWN_SCORE;
    };
    let best = all
        .iter()
        .filter_map(|other| other.throughput)
        .chain(std::iter::once(throughput))
        .max()
        .unwrap_or(throughput);
    if best == 0 {
        return UNKNOWN_SCORE;
    }
    throughput as f64 / best as f64
}

/// `1.0` for the first of `order`, falling evenly to `1/len` for the last;
/// `0.0` when neither the backend nor the relay is listed.
#[allow(clippy::cast_precision_loss)] // Preference lists are short.
fn prefer_score(order: &[String], candidate: &Candidate) -> f64 {
    let relay = match &candidate.route.kind {
        RouteKind::Relayed { relay } => Some(relay.as_str()),
        _ => None,
    };
    order
        .iter()
        .position(|name| name == &candidate.backend || Some(name.as_str()) == relay)
        .map_or(0.0, |index| {
            (order.len() - index) as f64 / order.len() as f64
        })
}

impl RoutePolicy {
    /// `candidate`'s score among `all`: each criterion's score times its
    /// weight, summed ([`Self::total`] of [`Self::breakdown`]).
    #[must_use]
    pub fn score(&self, candidate: &Candidate, all: &[Candidate]) -> f64 {
        Self::total(&self.breakdown(candidate, all))
    }

    /// Each criterion's weight and score for `candidate` among `all`, in
    /// the policy's order: what [`Self::score`] sums, and what links report
    /// with each decision ([`crate::RouteDecision`]).
    #[must_use]
    pub fn breakdown(&self, candidate: &Candidate, all: &[Candidate]) -> Vec<CriterionScore> {
        self.criteria
            .iter()
            .map(|criterion| CriterionScore {
                criterion: criterion.to_string(),
                weight: criterion.weight(),
                score: criterion.score(candidate, all),
            })
            .collect()
    }

    /// The weighted total of a [`Self::breakdown`].
    #[must_use]
    pub fn total(breakdown: &[CriterionScore]) -> f64 {
        breakdown.iter().map(|part| part.weight * part.score).sum()
    }

    /// Whether a candidate scoring `candidate` is better enough than the
    /// current route's `current` to replace it (once it has been for
    /// [`Self::settle`]).
    #[must_use]
    pub fn beats(&self, candidate: f64, current: f64) -> bool {
        candidate > current && candidate >= current * (1.0 + self.min_improvement)
    }
}

/// Overrides of a [`RoutePolicy`]'s timing and its [`MeterSettings`].
///
/// Each field left `None` keeps the policy's own value: what an application
/// reads from its configuration to tune links without restating the rest.
///
/// [`Self::default`] overrides nothing, so `apply` returns the policy as it
/// was. The criteria are not overridable here (a custom criterion is a
/// closure); set [`RoutePolicy::criteria`] in code.
///
/// # Configuration
///
/// With the `serde` feature it (de)serializes from any format serde reads,
/// every field optional. Durations are whole milliseconds, under the field's
/// name with `_ms` appended (`interval_ms`, `settle_ms`, ...); other fields
/// keep their names. Unknown fields are refused, so a misspelled override
/// is an error rather than silently ignored. In TOML:
///
/// ```toml
/// interval_ms = 250
/// settle_ms = 250
/// plateau_intervals = 3
/// throttle_hold_ms = 5000
/// ```
///
/// # Example
///
/// ```
/// use std::time::Duration;
///
/// use switchy_connect::policy::{RoutePolicy, RoutePolicyOverrides};
///
/// let overrides = RoutePolicyOverrides {
///     interval: Some(Duration::from_millis(250)),
///     plateau_intervals: Some(3),
///     ..RoutePolicyOverrides::default()
/// };
/// let policy = overrides.apply(RoutePolicy::default());
/// assert_eq!(policy.interval, Duration::from_millis(250));
/// assert_eq!(policy.meter.plateau_intervals, 3);
/// // Everything else is the default's.
/// assert_eq!(policy.settle, RoutePolicy::default().settle);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default, deny_unknown_fields))]
pub struct RoutePolicyOverrides {
    /// [`RoutePolicy::interval`] (`interval_ms`).
    #[cfg_attr(
        feature = "serde",
        serde(
            rename = "interval_ms",
            with = "crate::serde_millis",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub interval: Option<Duration>,
    /// [`RoutePolicy::settle`] (`settle_ms`).
    #[cfg_attr(
        feature = "serde",
        serde(
            rename = "settle_ms",
            with = "crate::serde_millis",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub settle: Option<Duration>,
    /// [`RoutePolicy::min_improvement`].
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub min_improvement: Option<f64>,
    /// [`RoutePolicy::drain`] (`drain_ms`): a limit on how long a replaced
    /// route keeps its streams. Overrides can only set a limit; a policy
    /// whose replaced routes keep their streams however long they last is
    /// set in code (`drain: None`).
    #[cfg_attr(
        feature = "serde",
        serde(
            rename = "drain_ms",
            with = "crate::serde_millis",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub drain: Option<Duration>,
    /// [`RoutePolicy::reconnect_window`] (`reconnect_window_ms`).
    #[cfg_attr(
        feature = "serde",
        serde(
            rename = "reconnect_window_ms",
            with = "crate::serde_millis",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub reconnect_window: Option<Duration>,
    /// [`MeterSettings::plateau_intervals`]. The span is shortened to fit
    /// it, unless [`Self::plateau_span`] sets one.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub plateau_intervals: Option<usize>,
    /// [`MeterSettings::plateau_span`].
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub plateau_span: Option<usize>,
    /// [`MeterSettings::plateau_band`].
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub plateau_band: Option<f64>,
    /// [`MeterSettings::rtt_rise`].
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub rtt_rise: Option<f64>,
    /// [`MeterSettings::min_queue_delay`] (`min_queue_delay_ms`).
    #[cfg_attr(
        feature = "serde",
        serde(
            rename = "min_queue_delay_ms",
            with = "crate::serde_millis",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub min_queue_delay: Option<Duration>,
    /// [`MeterSettings::min_waiting_rate`], in bytes per second.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub min_waiting_rate: Option<u64>,
    /// [`MeterSettings::throttle_hold`] (`throttle_hold_ms`). The longest
    /// hold is raised to it when shorter, unless
    /// [`Self::max_throttle_hold`] sets one.
    #[cfg_attr(
        feature = "serde",
        serde(
            rename = "throttle_hold_ms",
            with = "crate::serde_millis",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub throttle_hold: Option<Duration>,
    /// [`MeterSettings::max_throttle_hold`] (`max_throttle_hold_ms`).
    #[cfg_attr(
        feature = "serde",
        serde(
            rename = "max_throttle_hold_ms",
            with = "crate::serde_millis",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub max_throttle_hold: Option<Duration>,
}

impl RoutePolicyOverrides {
    /// Whether it overrides nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `policy` with these overrides. Values out of range are kept as given;
    /// the link measures by [`MeterSettings::sanitized`] settings.
    #[must_use]
    pub fn apply(&self, mut policy: RoutePolicy) -> RoutePolicy {
        if let Some(interval) = self.interval {
            policy.interval = interval;
        }
        if let Some(settle) = self.settle {
            policy.settle = settle;
        }
        if let Some(min_improvement) = self.min_improvement {
            policy.min_improvement = min_improvement;
        }
        if let Some(drain) = self.drain {
            policy.drain = Some(drain);
        }
        if let Some(window) = self.reconnect_window {
            policy.reconnect_window = window;
        }
        policy.meter = self.apply_meter(policy.meter);
        policy
    }

    /// `meter` with these overrides of its settings (the policy's own
    /// overrides, [`Self::interval`] and the rest, do not apply to it).
    #[must_use]
    pub fn apply_meter(&self, mut meter: MeterSettings) -> MeterSettings {
        if let Some(intervals) = self.plateau_intervals {
            meter.plateau_intervals = intervals;
            meter.plateau_span = meter.plateau_span.min(intervals);
        }
        if let Some(span) = self.plateau_span {
            meter.plateau_span = span;
        }
        if let Some(band) = self.plateau_band {
            meter.plateau_band = band;
        }
        if let Some(rise) = self.rtt_rise {
            meter.rtt_rise = rise;
        }
        if let Some(delay) = self.min_queue_delay {
            meter.min_queue_delay = delay;
        }
        if let Some(rate) = self.min_waiting_rate {
            meter.min_waiting_rate = rate;
        }
        if let Some(hold) = self.throttle_hold {
            meter.throttle_hold = hold;
            meter.max_throttle_hold = meter.max_throttle_hold.max(hold);
        }
        if let Some(max) = self.max_throttle_hold {
            meter.max_throttle_hold = max;
        }
        meter
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use switchy_p2p::{RouteInfo, RouteKind};

    use super::*;

    fn candidate(backend: &str, kind: RouteKind, rtt_ms: Option<u64>) -> Candidate {
        Candidate {
            backend: backend.to_string(),
            route: RouteInfo {
                kind,
                remote: String::new(),
                rtt: rtt_ms.map(Duration::from_millis),
                selected: true,
                stats: None,
                details: switchy_p2p::Details::new(),
            },
            throughput: None,
            throttled: false,
        }
    }

    fn relayed(url: &str) -> RouteKind {
        RouteKind::Relayed {
            relay: url.to_string(),
        }
    }

    #[test_log::test]
    fn direct_beats_relayed_and_other_sits_between() {
        let criterion = Criterion::Direct { weight: 1.0 };
        let direct = candidate("a", RouteKind::Direct, None);
        let relay = candidate("a", relayed("https://r"), None);
        let other = candidate(
            "a",
            RouteKind::Other {
                kind: "lan".to_string(),
            },
            None,
        );
        let all = [direct.clone(), relay.clone(), other.clone()];
        assert!((criterion.score(&direct, &all) - 1.0).abs() < f64::EPSILON);
        assert!(criterion.score(&relay, &all).abs() < f64::EPSILON);
        assert!((criterion.score(&other, &all) - 0.5).abs() < f64::EPSILON);
    }

    #[test_log::test]
    fn prefer_orders_by_backend_and_relay_url() {
        let criterion = Criterion::Prefer {
            order: vec![
                "tcp".to_string(),
                "https://r2".to_string(),
                "p2p".to_string(),
            ],
            weight: 1.0,
        };
        let tcp = candidate("tcp", RouteKind::Direct, None);
        let via_r2 = candidate("p2p", relayed("https://r2"), None);
        let p2p = candidate("p2p", RouteKind::Direct, None);
        let unknown = candidate("ws", RouteKind::Direct, None);
        let all = [tcp, via_r2, p2p, unknown];
        let scores: Vec<f64> = all.iter().map(|c| criterion.score(c, &all)).collect();
        assert!(scores[0] > scores[1] && scores[1] > scores[2] && scores[2] > scores[3]);
        assert!(scores[3].abs() < f64::EPSILON);
    }

    #[test_log::test]
    fn latency_and_throughput_are_relative_to_the_best() {
        let fast = candidate("a", RouteKind::Direct, Some(10));
        let slow = candidate("b", RouteKind::Direct, Some(40));
        let unknown = candidate("c", RouteKind::Direct, None);
        let all = [fast.clone(), slow.clone(), unknown.clone()];
        let latency = Criterion::Latency { weight: 1.0 };
        assert!((latency.score(&fast, &all) - 1.0).abs() < f64::EPSILON);
        assert!((latency.score(&slow, &all) - 0.25).abs() < f64::EPSILON);
        assert!((latency.score(&unknown, &all) - UNKNOWN_SCORE).abs() < f64::EPSILON);

        let mut wide = fast;
        wide.throughput = Some(1000);
        let mut narrow = slow;
        narrow.throughput = Some(250);
        let all = [wide.clone(), narrow.clone()];
        let throughput = Criterion::Throughput { weight: 1.0 };
        assert!((throughput.score(&wide, &all) - 1.0).abs() < f64::EPSILON);
        assert!((throughput.score(&narrow, &all) - 0.25).abs() < f64::EPSILON);
    }

    #[test_log::test]
    fn default_policy_avoids_throttled_then_prefers_direct() {
        let policy = RoutePolicy::default();
        let mut direct = candidate("a", RouteKind::Direct, Some(50));
        let relay = candidate("b", relayed("https://r"), Some(10));
        let all = [direct.clone(), relay.clone()];
        assert!(policy.score(&direct, &all) > policy.score(&relay, &all));
        direct.throttled = true;
        let all = [direct.clone(), relay.clone()];
        assert!(policy.score(&relay, &all) > policy.score(&direct, &all));
    }

    #[test_log::test]
    fn custom_scores_are_clamped_and_beats_needs_the_margin() {
        let criterion = Criterion::Custom {
            name: "wild".to_string(),
            score: Arc::new(|_| 7.0),
            weight: 2.0,
        };
        let any = candidate("a", RouteKind::Direct, None);
        assert!((criterion.score(&any, &[]) - 1.0).abs() < f64::EPSILON);

        let policy = RoutePolicy::default();
        assert!(!policy.beats(1.1, 1.0));
        assert!(policy.beats(1.2, 1.0));
        assert!(policy.beats(0.1, 0.0));
        assert!(!policy.beats(0.0, 0.0));
    }
}
