//! Text for people: routes, decisions, link events and resumable stream
//! reports as log lines and status output show them.
//!
//! Names a peer chose (its backends' names, the relay URLs and remote
//! addresses of its routes) reach these texts with their control characters
//! escaped (`escape_debug`), so a peer cannot drive the reader's terminal.

use std::fmt;

use crate::link::{LinkEvent, LinkRoute};
use crate::observe::{DecisionOutcome, ResumableKindReport, ResumableReport, RouteDecision};
use switchy_p2p::RouteKind;

/// `direct`, `relay`, or `other` (any other kind): a route kind's label.
const fn kind_label(kind: &RouteKind) -> &'static str {
    match kind {
        RouteKind::Direct => "direct",
        RouteKind::Relayed { .. } => "relay",
        _ => "other",
    }
}

impl LinkRoute {
    /// How it reaches the peer, in a word: `direct`, `relay` or `other`
    /// (a route that is neither, such as a LAN socket; its [`Display`]
    /// names it).
    ///
    /// [`Display`]: fmt::Display
    #[must_use]
    pub const fn kind_label(&self) -> &'static str {
        kind_label(&self.route.kind)
    }
}

/// `backend kind remote`, as logs name a route: `relays relay
/// https://relay.example/`, `lan direct 192.0.2.7:7443`, or for a route of
/// another kind, that kind's name in the middle. The alternate form
/// (`{:#}`) adds its round-trip time and state: ` rtt 41ms`, then
/// ` (current)`, ` (draining)` and ` (throttled)` as they apply.
impl fmt::Display for LinkRoute {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ", self.backend.escape_debug())?;
        if let RouteKind::Other { kind } = &self.route.kind {
            write!(formatter, "{}", kind.escape_debug())?;
        } else {
            formatter.write_str(self.kind_label())?;
        }
        write!(formatter, " {}", self.route.remote.escape_debug())?;
        if formatter.alternate() {
            if let Some(rtt) = self.route.rtt {
                write!(formatter, " rtt {}ms", rtt.as_millis())?;
            }
            for (on, label) in [
                (self.current, " (current)"),
                (self.draining, " (draining)"),
                (self.throttled, " (throttled)"),
            ] {
                if on {
                    formatter.write_str(label)?;
                }
            }
        }
        Ok(())
    }
}

/// A [`RouteDecision`]'s candidates with their scores, from
/// [`RouteDecision::scores`].
#[derive(Clone, Copy, Debug)]
pub struct DecisionScores<'a>(&'a RouteDecision);

/// `backend#route=total` of each candidate, best first, separated by
/// spaces, each total to three decimals: `relays#2=5.500 lan#1=1.250`.
impl fmt::Display for DecisionScores<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, candidate) in self.0.candidates.iter().enumerate() {
            if index > 0 {
                formatter.write_str(" ")?;
            }
            write!(
                formatter,
                "{}#{}={:.3}",
                candidate.backend.escape_debug(),
                candidate.route,
                candidate.total
            )?;
        }
        Ok(())
    }
}

impl RouteDecision {
    /// Its candidates' scores, for a log line (see [`DecisionScores`]).
    #[must_use]
    pub const fn scores(&self) -> DecisionScores<'_> {
        DecisionScores(self)
    }
}

/// `kind 3 open (5 opened), 120 B sent, 4500 B received`. The alternate
/// form (`{:#}`) adds `, 4096 B unacknowledged, 1 held back`.
impl fmt::Display for ResumableKindReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} {} open ({} opened), {} B sent, {} B received",
            self.kind, self.open, self.opened, self.bytes_sent, self.bytes_received
        )?;
        if formatter.alternate() {
            write!(
                formatter,
                ", {} B unacknowledged, {} held back",
                self.buffered, self.held_back
            )?;
        }
        Ok(())
    }
}

/// Each kind ([`ResumableKindReport`]'s form, the alternate one too), then
/// the bytes held unacknowledged of the link budget, separated by `; `:
/// `session 3 open (3 opened), 120 B sent, 4500 B received; 4096 B
/// unacknowledged of 8388608 B`.
impl fmt::Display for ResumableReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for kind in &self.kinds {
            if formatter.alternate() {
                write!(formatter, "{kind:#}; ")?;
            } else {
                write!(formatter, "{kind}; ")?;
            }
        }
        write!(
            formatter,
            "{} B unacknowledged of {} B",
            self.buffered, self.budget
        )
    }
}

/// A field's value in [`LinkEvent`]'s description: logs record numbers
/// and booleans as such, and the rest as text.
pub enum FieldValue {
    Number(u64),
    Bool(bool),
    Text(String),
}

impl fmt::Display for FieldValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(number) => write!(formatter, "{number}"),
            Self::Bool(value) => write!(formatter, "{value}"),
            Self::Text(text) => formatter.write_str(text),
        }
    }
}

/// An event's fields, by name, in order.
pub type Fields = Vec<(&'static str, FieldValue)>;

fn text(value: impl fmt::Display) -> FieldValue {
    FieldValue::Text(value.to_string())
}

fn debug(value: impl fmt::Debug) -> FieldValue {
    FieldValue::Text(format!("{value:?}"))
}

impl LinkEvent {
    /// Its name: its serialized `type` (`switched`, `route_added`, ...).
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Switched { .. } => "switched",
            Self::RouteDraining { .. } => "route_draining",
            Self::RouteClosed { .. } => "route_closed",
            Self::Closed { .. } => "closed",
            Self::RouteRefused { .. } => "route_refused",
            Self::RouteAdded { .. } => "route_added",
            Self::Decided { .. } => "decided",
            Self::PeerDecided { .. } => "peer_decided",
            Self::Throttled { .. } => "throttled",
            Self::Unthrottled { .. } => "unthrottled",
            Self::Path { .. } => "path",
            Self::Reconnecting { .. } => "reconnecting",
        }
    }

    /// How important it is to log:
    ///
    /// * info: what changes the link's routes or explains a change:
    ///   switches, routes closed or refused, throttling and its end, the
    ///   link closing, and the peer's decisions that switched.
    /// * debug: routes added, this side's decisions and the peer's that
    ///   kept the route.
    /// * trace: routes draining (a switch, logged already), paths under a
    ///   route changing, and redial rounds.
    #[must_use]
    pub const fn log_level(&self) -> log::Level {
        match self {
            Self::Switched { .. }
            | Self::RouteClosed { .. }
            | Self::RouteRefused { .. }
            | Self::Throttled { .. }
            | Self::Unthrottled { .. }
            | Self::Closed { .. } => log::Level::Info,
            Self::PeerDecided { decision }
                if matches!(decision.outcome, DecisionOutcome::Switch { .. }) =>
            {
                log::Level::Info
            }
            Self::RouteAdded { .. } | Self::Decided { .. } | Self::PeerDecided { .. } => {
                log::Level::Debug
            }
            Self::RouteDraining { .. } | Self::Path { .. } | Self::Reconnecting { .. } => {
                log::Level::Trace
            }
        }
    }

    /// Its fields as its [`Display`](fmt::Display) form and logs show them.
    pub(crate) fn fields(&self) -> Fields {
        let route = |route: &LinkRoute| text(route);
        match self {
            Self::Switched { from, to, reason } => vec![
                ("from", from.as_ref().map_or_else(|| text("none"), route)),
                ("to", route(to)),
                ("reason", debug(reason)),
            ],
            Self::RouteDraining { route: draining } => vec![("route", route(draining))],
            Self::RouteAdded {
                route: added,
                standby,
            } => vec![
                ("route", route(added)),
                ("standby", FieldValue::Bool(*standby)),
            ],
            Self::RouteClosed {
                route: closed,
                reason,
            } => vec![("route", route(closed)), ("reason", text(reason))],
            Self::RouteRefused {
                backend, reason, ..
            } => vec![("backend", text(backend)), ("reason", text(reason))],
            Self::Throttled { route, evidence } => vec![
                ("route", FieldValue::Number(u64::from(*route))),
                ("evidence", debug(evidence)),
            ],
            Self::Unthrottled { route, source } => vec![
                ("route", FieldValue::Number(u64::from(*route))),
                ("source", debug(source)),
            ],
            Self::PeerDecided { decision }
                if matches!(decision.outcome, DecisionOutcome::Switch { .. }) =>
            {
                vec![
                    ("outcome", debug(&decision.outcome)),
                    ("from", debug(decision.current)),
                    ("to", debug(decision.chosen)),
                    ("scores", text(decision.scores())),
                ]
            }
            Self::Decided { decision } | Self::PeerDecided { decision } => vec![
                ("outcome", debug(&decision.outcome)),
                ("chosen", debug(decision.chosen)),
                ("scores", text(decision.scores())),
            ],
            Self::Closed { reason } => vec![("reason", text(reason))],
            Self::Path { route, event } => vec![
                ("route", FieldValue::Number(u64::from(*route))),
                ("event", debug(event)),
            ],
            Self::Reconnecting { attempt } => vec![("attempt", FieldValue::Number(*attempt))],
        }
    }
}

/// Its [`name`](LinkEvent::name), then each field as `name=value`, as its
/// log line has them: `switched from=none to=relays relay
/// https://relay.example/ reason=First`. Routes are their
/// [`LinkRoute`] `Display` form, decisions their outcome, the route chosen
/// and [`RouteDecision::scores`]; other values their `Display` (reasons
/// for closing) or `Debug` form.
impl fmt::Display for LinkEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())?;
        for (name, value) in self.fields() {
            write!(formatter, " {name}={value}")?;
        }
        Ok(())
    }
}
