//! Text for people reading a status page: routes, route decisions,
//! throttle evidence and connector reports, one line per thing.
//!
//! These are the forms a tool prints for its users (a `status` or `doctor`
//! command); the log forms are in `describe`. Names a peer chose (backend
//! names, relay URLs, remote addresses, criteria) may reach these texts
//! from the peer's own decisions, so every control character in them (C0,
//! DEL and C1, escape sequences included) is replaced with U+FFFD: a peer
//! cannot drive the reader's terminal, and a line never breaks in two.

use std::fmt::{self, Write as _};
use std::time::Duration;

use switchy_p2p::RouteKind;

use crate::observe::{
    BackendCounters, ConnectorReport, DecisionOutcome, RouteDecision, RouteReport, ScoredRoute,
    SwitchReason, ThrottleEvidence, ThrottleSource,
};

/// Write `text` with every control character replaced with U+FFFD.
fn write_printable(formatter: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    for character in text.chars() {
        formatter.write_char(if character.is_control() {
            '\u{fffd}'
        } else {
            character
        })?;
    }
    Ok(())
}

/// Whole milliseconds of `duration`.
const fn millis(duration: Duration) -> u128 {
    duration.as_millis()
}

/// `direct`, `relay <url>`, or another kind's own name.
fn kind_text(kind: &RouteKind) -> String {
    match kind {
        RouteKind::Direct => "direct".to_owned(),
        RouteKind::Relayed { relay } => format!("relay {relay}"),
        RouteKind::Other { kind } => kind.clone(),
        _ => "unknown".to_owned(),
    }
}

/// `, 120 kB/s` or `, 1.5 MB/s` for a throughput, nothing without one.
fn rate(bytes_per_second: Option<u64>) -> String {
    bytes_per_second.map_or_else(String::new, |rate| {
        if rate >= 1_000_000 {
            format!(
                ", {:.1} MB/s",
                f64::from(u32::try_from(rate / 1_000).unwrap_or(u32::MAX)) / 1_000.0
            )
        } else {
            format!(", {} kB/s", rate / 1_000)
        }
    })
}

/// `#3`, or `none`.
fn route_id(id: Option<u32>) -> String {
    id.map_or_else(|| "none".to_owned(), |id| format!("#{id}"))
}

/// `first`, `better`, `failover`, `throttled` or `peer`: its serialized
/// name.
impl fmt::Display for SwitchReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::First => "first",
            Self::Better => "better",
            Self::Failover => "failover",
            Self::Throttled => "throttled",
            Self::Peer => "peer",
        })
    }
}

/// `this side` or `the peer`: who caught a route throttling.
impl fmt::Display for ThrottleSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Local => "this side",
            Self::Peer => "the peer",
        })
    }
}

/// One line for a route of a link: its id, backend, kind, the remote end
/// when the kind does not already name it, its round-trip time and
/// throughput when measured, and its state:
/// `#1 relays: relay https://relay.example/, rtt 41ms, 120 kB/s [current]`
/// (then ` [draining]` and ` [throttled]` as they apply).
impl fmt::Display for RouteReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let route = &self.route;
        let mut line = format!(
            "#{} {}: {}",
            route.id,
            route.backend,
            kind_text(&route.route.kind)
        );
        let remote = &route.route.remote;
        if !remote.is_empty() && !line.ends_with(remote.as_str()) {
            let _ = write!(line, " ({remote})");
        }
        if let Some(rtt) = route.route.rtt {
            let _ = write!(line, ", rtt {}ms", millis(rtt));
        }
        line.push_str(&rate(route.throughput));
        for (on, label) in [
            (route.current, " [current]"),
            (route.draining, " [draining]"),
            (route.throttled, " [throttled]"),
        ] {
            if on {
                line.push_str(label);
            }
        }
        write_printable(formatter, &line)
    }
}

impl RouteReport {
    /// Its throttle evidence as a line, while it counts as throttled (see
    /// [`ThrottledRoute`]).
    #[must_use]
    pub fn throttled(&self) -> Option<ThrottledRoute<'_>> {
        self.throttle.as_ref().map(|evidence| ThrottledRoute {
            route: self,
            evidence,
        })
    }
}

/// A throttled route's evidence, from [`RouteReport::throttled`]:
/// `Throttled #1 relays (caught by this side): rates 16000/16100/15900
/// B/s, rtt 400ms over a minimum 2ms, held 5s, 1 strike(s)`.
#[derive(Clone, Copy, Debug)]
pub struct ThrottledRoute<'a> {
    route: &'a RouteReport,
    evidence: &'a ThrottleEvidence,
}

impl fmt::Display for ThrottledRoute<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Throttled ")?;
        write!(formatter, "#{} ", self.route.route.id)?;
        write_printable(formatter, &self.route.route.backend)?;
        write!(
            formatter,
            " (caught by {}): {}",
            self.evidence.source, self.evidence
        )
    }
}

/// The plateau's rates, the round trip over its lowest, how long the route
/// stays throttled and how often it was caught: `rates 16000/16100/15900
/// B/s, rtt 400ms over a minimum 2ms, held 5s, 1 strike(s)` (a round trip
/// not measured shows as 0ms).
impl fmt::Display for ThrottleEvidence {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("rates ")?;
        for (index, rate) in self.rates.iter().enumerate() {
            if index > 0 {
                formatter.write_str("/")?;
            }
            write!(formatter, "{rate}")?;
        }
        write!(
            formatter,
            " B/s, rtt {}ms over a minimum {}ms, held {}s, {} strike(s)",
            self.rtt.map_or(0, millis),
            self.min_rtt.map_or(0, millis),
            self.hold.as_secs(),
            self.strikes
        )
    }
}

/// One line for a candidate of a route decision: its route, backend and
/// kind, its round-trip time and throughput when measured, whether it is
/// throttled, and its total score with each criterion's score and weight:
/// `#2 relays: relay https://relay.example/, rtt 30ms, score 5.50
/// (avoid_throttled 1.00x4)`.
impl fmt::Display for ScoredRoute {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut line = format!(
            "#{} {}: {}",
            self.route,
            self.backend,
            kind_text(&self.kind)
        );
        if let Some(rtt) = self.rtt {
            let _ = write!(line, ", rtt {}ms", millis(rtt));
        }
        line.push_str(&rate(self.throughput));
        if self.throttled {
            line.push_str(" [throttled]");
        }
        let _ = write!(line, ", score {:.2} (", self.total);
        for (index, part) in self.breakdown.iter().enumerate() {
            if index > 0 {
                line.push_str(", ");
            }
            let _ = write!(line, "{} {:.2}x{}", part.criterion, part.score, part.weight);
        }
        line.push(')');
        write_printable(formatter, &line)
    }
}

/// What the decision concluded: `keep #2`, `switch (throttled) from #1 to
/// #2`, `keep #2: the best is only 4% better` or `keep #2: the best must
/// keep winning 1500ms more`. The alternate form (`{:#}`) adds every
/// candidate, best first, on a line of its own indented by two spaces
/// ([`ScoredRoute`]'s form).
impl fmt::Display for RouteDecision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let chosen = route_id(self.chosen);
        match &self.outcome {
            DecisionOutcome::Switch { reason } => write!(
                formatter,
                "switch ({reason}) from {} to {chosen}",
                route_id(self.current)
            ),
            DecisionOutcome::Keep => write!(formatter, "keep {chosen}"),
            DecisionOutcome::NotBetterEnough { improvement } => write!(
                formatter,
                "keep {chosen}: the best is only {:.0}% better",
                improvement * 100.0
            ),
            DecisionOutcome::Settling { remaining } => write!(
                formatter,
                "keep {chosen}: the best must keep winning {}ms more",
                millis(*remaining)
            ),
        }?;
        if formatter.alternate() {
            for candidate in &self.candidates {
                write!(formatter, "\n  {candidate}")?;
            }
        }
        Ok(())
    }
}

/// One line per backend: its name, relays (each with ` (home)` when it is
/// one and ` (not connected)` when it is not connected; `none` without
/// any) and counters; then, once the connector has switched routes, its
/// switches by reason, in the alphabetical order of their names:
///
/// ```text
/// relays: relays https://relay.example/ (home); dials 2 (1 connected, 1 failed), inbound 0, throttled 0, went direct 1
/// Switches: failover 1, first 2
/// ```
///
/// Lines are separated by `\n`, with none after the last; a connector
/// without backends or switches shows as nothing.
impl fmt::Display for ConnectorReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        let mut line = |formatter: &mut fmt::Formatter<'_>| {
            if first {
                first = false;
                Ok(())
            } else {
                formatter.write_str("\n")
            }
        };
        let none = BackendCounters::default();
        for backend in &self.backends {
            line(formatter)?;
            let counters = self.counters.backends.get(&backend.name).unwrap_or(&none);
            let relays: Vec<String> = backend
                .relays
                .iter()
                .map(|relay| {
                    format!(
                        "{}{}{}",
                        relay.url,
                        if relay.home { " (home)" } else { "" },
                        if relay.connected {
                            ""
                        } else {
                            " (not connected)"
                        }
                    )
                })
                .collect();
            write_printable(formatter, &backend.name)?;
            formatter.write_str(": relays ")?;
            if relays.is_empty() {
                formatter.write_str("none")?;
            } else {
                write_printable(formatter, &relays.join(", "))?;
            }
            write!(
                formatter,
                "; dials {} ({} connected, {} failed), inbound {}, throttled {}, went direct {}",
                counters.dials,
                counters.dials_connected,
                counters.dials_failed,
                counters.inbound,
                counters.throttled,
                counters.went_direct
            )?;
        }
        if !self.counters.switches.is_empty() {
            line(formatter)?;
            let mut switches: Vec<(String, u64)> = self
                .counters
                .switches
                .iter()
                .map(|(reason, count)| (reason.to_string(), *count))
                .collect();
            switches.sort();
            formatter.write_str("Switches: ")?;
            for (index, (reason, count)) in switches.iter().enumerate() {
                if index > 0 {
                    formatter.write_str(", ")?;
                }
                write!(formatter, "{reason} {count}")?;
            }
        }
        Ok(())
    }
}
