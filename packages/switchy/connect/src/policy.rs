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
