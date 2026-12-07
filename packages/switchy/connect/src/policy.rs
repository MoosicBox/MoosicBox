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

use switchy_p2p::RouteInfo;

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
    /// it is closed.
    pub drain: Duration,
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
            drain: Duration::from_secs(120),
        }
    }
}
