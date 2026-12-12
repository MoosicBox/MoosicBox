//! The text routes, decisions, throttle evidence and connector reports show
//! as on a status page.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use pretty_assertions::assert_eq;
use switchy_p2p::{Details, PeerAddr, RelayStatus, RouteInfo, RouteKind, SecretKey};

use crate::link::LinkRoute;
use crate::observe::{
    BackendCounters, BackendReport, ConnectorCounters, ConnectorReport, CriterionScore,
    DecisionOutcome, RouteDecision, RouteReport, ScoredRoute, Security, SwitchReason,
    ThrottleEvidence, ThrottleSource, TrafficCounts,
};

fn relayed(url: &str) -> RouteKind {
    RouteKind::Relayed {
        relay: url.to_owned(),
    }
}

fn route(id: u32, backend: &str, kind: RouteKind, remote: &str) -> RouteReport {
    let info = RouteInfo {
        kind,
        remote: remote.to_owned(),
        rtt: None,
        selected: true,
        stats: None,
        details: Details::new(),
    };
    RouteReport {
        route: LinkRoute {
            id,
            backend: backend.to_owned(),
            route: info.clone(),
            paths: vec![info],
            current: false,
            draining: false,
            throughput: None,
            throttled: false,
        },
        security: Security::Native { description: None },
        joined_at: SystemTime::UNIX_EPOCH,
        attempt: None,
        traffic: TrafficCounts::default(),
        throttle: None,
        details: Details::new(),
        path_history: Vec::new(),
    }
}

#[test_log::test]
fn routes_show_their_kind_measurements_and_state() {
    let mut relay = route(
        1,
        "n0",
        relayed("https://n0.example/"),
        "https://n0.example/",
    );
    relay.route.route.rtt = Some(Duration::from_millis(41));
    relay.route.throughput = Some(120_000);
    relay.route.draining = true;
    relay.route.throttled = true;
    assert_eq!(
        relay.to_string(),
        "#1 n0: relay https://n0.example/, rtt 41ms, 120 kB/s [draining] [throttled]"
    );
    let mut direct = route(2, "lan", RouteKind::Direct, "192.0.2.7:7443");
    direct.route.current = true;
    direct.route.throughput = Some(1_500_000);
    assert_eq!(
        direct.to_string(),
        "#2 lan: direct (192.0.2.7:7443), 1.5 MB/s [current]"
    );
    let other = route(
        3,
        "pipes",
        RouteKind::Other {
            kind: "unix".to_owned(),
        },
        "",
    );
    assert_eq!(other.to_string(), "#3 pipes: unix");
}

/// Names a peer chose reach the text with their control characters
/// replaced, so they cannot drive the reader's terminal or break a line.
#[test_log::test]
fn routes_replace_control_characters() {
    let evil = route(
        2,
        "evil\u{1b}]0;owned\u{7}",
        relayed("https://r\u{1b}[2J.example/"),
        "line\nbreak",
    );
    assert_eq!(
        evil.to_string(),
        "#2 evil\u{fffd}]0;owned\u{fffd}: relay https://r\u{fffd}[2J.example/ (line\u{fffd}break)"
    );
}

fn throttled_route() -> RouteReport {
    let mut report = route(
        1,
        "custom",
        relayed("http://127.0.0.1:1/"),
        "http://127.0.0.1:1/",
    );
    report.throttle = Some(ThrottleEvidence {
        source: ThrottleSource::Local,
        rates: vec![16_000, 16_100, 15_900],
        rtt: Some(Duration::from_millis(400)),
        min_rtt: Some(Duration::from_millis(2)),
        hold: Duration::from_secs(5),
        strikes: 1,
    });
    report
}

#[test_log::test]
fn throttled_routes_show_their_evidence() {
    let report = throttled_route();
    assert_eq!(
        report.throttled().map(|line| line.to_string()).as_deref(),
        Some(
            "Throttled #1 custom (caught by this side): rates 16000/16100/15900 B/s, rtt 400ms over a minimum 2ms, held 5s, 1 strike(s)"
        )
    );
    // The peer's report from before evidence: its throughput, nothing else.
    let peer = ThrottleEvidence {
        source: ThrottleSource::Peer,
        rates: vec![20_000],
        rtt: None,
        min_rtt: None,
        hold: Duration::ZERO,
        strikes: 0,
    };
    assert_eq!(
        peer.to_string(),
        "rates 20000 B/s, rtt 0ms over a minimum 0ms, held 0s, 0 strike(s)"
    );
    assert!(route(2, "n0", RouteKind::Direct, "").throttled().is_none());
}

fn scored(route: u32, backend: &str, kind: RouteKind, total: f64, score: f64) -> ScoredRoute {
    ScoredRoute {
        route,
        backend: backend.to_owned(),
        kind,
        rtt: None,
        throughput: None,
        throttled: false,
        total,
        breakdown: vec![CriterionScore {
            criterion: "avoid_throttled".to_owned(),
            weight: 4.0,
            score,
        }],
    }
}

fn decision(outcome: DecisionOutcome, candidates: Vec<ScoredRoute>) -> RouteDecision {
    RouteDecision {
        at: SystemTime::UNIX_EPOCH,
        candidates,
        current: Some(1),
        best: Some(2),
        chosen: Some(2),
        outcome,
    }
}

#[test_log::test]
fn decisions_show_the_outcome_and_in_full_each_candidate() {
    let mut best = scored(2, "relay", relayed("https://b.example/"), 5.5, 1.0);
    best.rtt = Some(Duration::from_millis(30));
    let mut worst = scored(1, "n0", RouteKind::Direct, 1.25, 0.0);
    worst.throughput = Some(20_000);
    worst.throttled = true;
    let switched = decision(
        DecisionOutcome::Switch {
            reason: SwitchReason::Throttled,
        },
        vec![best, worst],
    );
    assert_eq!(switched.to_string(), "switch (throttled) from #1 to #2");
    assert_eq!(
        format!("{switched:#}"),
        "switch (throttled) from #1 to #2\n  \
         #2 relay: relay https://b.example/, rtt 30ms, score 5.50 (avoid_throttled 1.00x4)\n  \
         #1 n0: direct, 20 kB/s [throttled], score 1.25 (avoid_throttled 0.00x4)"
    );
    let mut kept = decision(DecisionOutcome::Keep, Vec::new());
    assert_eq!(format!("{kept:#}"), "keep #2");
    kept.outcome = DecisionOutcome::NotBetterEnough { improvement: 0.04 };
    assert_eq!(kept.to_string(), "keep #2: the best is only 4% better");
    kept.outcome = DecisionOutcome::Settling {
        remaining: Duration::from_millis(1_500),
    };
    assert_eq!(
        kept.to_string(),
        "keep #2: the best must keep winning 1500ms more"
    );
    kept.chosen = None;
    kept.outcome = DecisionOutcome::Keep;
    assert_eq!(kept.to_string(), "keep none");
}

#[test_log::test]
fn candidates_replace_control_characters() {
    let mut evil = scored(
        2,
        "evil\u{1b}]0;owned\u{7}",
        relayed("https://r\u{1b}[2J.example/"),
        1.0,
        1.0,
    );
    evil.breakdown[0].criterion = "x\u{9b}31m".to_owned();
    evil.breakdown[0].weight = 1.0;
    assert_eq!(
        evil.to_string(),
        "#2 evil\u{fffd}]0;owned\u{fffd}: relay https://r\u{fffd}[2J.example/, score 1.00 (x\u{fffd}31m 1.00x1)"
    );
}

fn backend(name: &str, relays: Vec<RelayStatus>) -> BackendReport {
    BackendReport {
        name: name.to_owned(),
        hints: Vec::new(),
        relays,
        details: Details::new(),
        history: Vec::new(),
    }
}

fn relay(url: &str, home: bool, connected: bool) -> RelayStatus {
    RelayStatus {
        url: url.to_owned(),
        home,
        connected,
        latency: None,
        preferred: false,
        refused: None,
    }
}

#[test_log::test]
fn connectors_show_each_backend_and_their_switches() {
    let secret = SecretKey::generate();
    let mut counters = ConnectorCounters::default();
    counters.backends.insert(
        "one".to_owned(),
        BackendCounters {
            dials: 3,
            dials_connected: 2,
            dials_failed: 1,
            inbound: 4,
            throttled: 1,
            went_direct: 1,
            ..BackendCounters::default()
        },
    );
    counters.switches = BTreeMap::from([
        (SwitchReason::First, 2),
        (SwitchReason::Throttled, 1),
        (SwitchReason::Failover, 1),
    ]);
    let report = ConnectorReport {
        id: secret.public(),
        addr: PeerAddr::new(secret.public()),
        started_at: SystemTime::UNIX_EPOCH,
        backends: vec![
            backend(
                "one",
                vec![
                    relay("https://a.example/", true, true),
                    relay("https://b.example/", false, false),
                ],
            ),
            backend("t\u{1b}wo", Vec::new()),
        ],
        links: Vec::new(),
        counters,
        history: Vec::new(),
    };
    assert_eq!(
        report.to_string(),
        "one: relays https://a.example/ (home), https://b.example/ (not connected); dials 3 (2 connected, 1 failed), inbound 4, throttled 1, went direct 1\n\
         t\u{fffd}wo: relays none; dials 0 (0 connected, 0 failed), inbound 0, throttled 0, went direct 0\n\
         Switches: failover 1, first 2, throttled 1"
    );
    let empty = ConnectorReport {
        backends: Vec::new(),
        counters: ConnectorCounters::default(),
        ..report
    };
    assert_eq!(empty.to_string(), "");
}
