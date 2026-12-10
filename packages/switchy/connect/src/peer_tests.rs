//! What a link's two sides tell each other beyond the version 1 control
//! messages: the dialer's decisions and each side's throttle evidence, and
//! that a peer from before them (which names no capabilities) is never sent
//! either and still works with this side both ways.

use std::time::{Duration, SystemTime};

use pretty_assertions::assert_eq;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_async::time::{Instant, timeout};
use switchy_p2p::Observed;

use crate::link::{Link, LinkEvent, THROTTLE_HOLD};
use crate::link_tests::{Host, connect, pair, round_trip, until};
use crate::observe::{
    DecisionOutcome, RouteDecision, SwitchReason, ThrottleEvidence, ThrottleSource,
};
use crate::policy::{MeterSettings, RoutePolicy};
use crate::test_backend::{Clock, FakeNet, RouteSpec};

/// Every capability.
const ALL: u32 = crate::link::wire_capabilities_for_tests();

fn events<E: Clone>(observed: &[Observed<E>]) -> Vec<E> {
    observed.iter().map(|record| record.event.clone()).collect()
}

/// `decision` as the wire carries it: no time, durations in microseconds.
fn on_the_wire(mut decision: RouteDecision) -> RouteDecision {
    let micros = |duration: Duration| {
        Duration::from_micros(u64::try_from(duration.as_micros()).unwrap_or(u64::MAX))
    };
    decision.at = SystemTime::UNIX_EPOCH;
    if let DecisionOutcome::Settling { remaining } = &mut decision.outcome {
        *remaining = micros(*remaining);
    }
    for candidate in &mut decision.candidates {
        candidate.rtt = candidate.rtt.map(micros);
    }
    decision
}

/// The decisions `link` recorded as its own.
fn decided(link: &Link) -> Vec<RouteDecision> {
    events(&link.observer().history())
        .into_iter()
        .filter_map(|event| match event {
            LinkEvent::Decided { decision } => Some(on_the_wire(decision)),
            _ => None,
        })
        .collect()
}

/// The decisions `link` recorded as its peer's.
fn peer_decided(link: &Link) -> Vec<RouteDecision> {
    events(&link.observer().history())
        .into_iter()
        .filter_map(|event| match event {
            LinkEvent::PeerDecided { decision } => Some(on_the_wire(decision)),
            _ => None,
        })
        .collect()
}

fn is_better_switch(decision: &RouteDecision) -> bool {
    decision.outcome
        == DecisionOutcome::Switch {
            reason: SwitchReason::Better,
        }
}

/// A link whose dialer (naming `dialer` capabilities) starts on a relayed
/// route and switches to a direct one that joins later, accepted by a side
/// naming `acceptor`: once both sides moved.
async fn relay_then_direct(dialer: u32, acceptor: u32) -> (Host, Host, Link, Link) {
    let net = FakeNet::new();
    let policy = RoutePolicy {
        settle: Duration::from_secs(2),
        ..RoutePolicy::default()
    };
    let routes = [
        ("relay", RouteSpec::relayed(30)),
        ("direct", RouteSpec::direct(30)),
    ];
    let a = Host::new(&net, "a", &routes, policy.clone());
    let b = Host::new(&net, "b", &routes, policy);
    a.connector.set_capabilities_for_tests(dialer);
    b.connector.set_capabilities_for_tests(acceptor);
    a.backend("direct").set_delay(Duration::from_millis(200));
    let (link, accepted) = connect(&a, &b).await;
    let on = |link: &Link, backend: &str| {
        link.routes()
            .iter()
            .any(|route| route.current && route.backend == backend)
    };
    until(Duration::from_secs(10), || {
        on(&link, "direct") && on(&accepted, "direct")
    })
    .await;
    round_trip(&link, &accepted, b"after the switch").await;
    round_trip(&accepted, &link, b"and back").await;
    (a, b, link, accepted)
}

/// The acceptor records every decision the dialer recorded, as the
/// dialer's (the first route, the challenger settling, the switch with its
/// from, to and reason), with each candidate's score by criterion exactly
/// as the dialer scored them; and keeps the latest in its report.
#[test_log::test(switchy_async::test)]
async fn the_acceptor_records_the_decisions_its_peer_acts_on() {
    let _clock = Clock::drive();
    let (_a, _b, link, accepted) = relay_then_direct(ALL, ALL).await;
    until(Duration::from_secs(5), || {
        peer_decided(&accepted).iter().any(is_better_switch)
    })
    .await;
    let ours = decided(&link);
    let theirs = peer_decided(&accepted);
    let through_switch = |decisions: &[RouteDecision]| {
        let end = decisions
            .iter()
            .position(is_better_switch)
            .expect("the switch");
        decisions[..=end].to_vec()
    };
    let ours = through_switch(&ours);
    assert_eq!(through_switch(&theirs), ours);
    assert!(
        matches!(
            ours.iter()
                .map(|decision| &decision.outcome)
                .collect::<Vec<_>>()
                .as_slice(),
            [
                DecisionOutcome::Switch {
                    reason: SwitchReason::First
                },
                DecisionOutcome::Settling { .. },
                DecisionOutcome::Switch {
                    reason: SwitchReason::Better
                },
            ]
        ),
        "{ours:#?}"
    );

    // The switch: from the relay to the direct route, every candidate
    // scored by every criterion of the policy.
    let switch = ours.last().expect("the switch");
    // (The relayed route may be retired by now: its id is the
    // candidate's.)
    let id = |backend: &str| {
        switch
            .candidates
            .iter()
            .find(|candidate| candidate.backend == backend)
            .map(|candidate| candidate.route)
    };
    assert_eq!(
        accepted
            .routes()
            .iter()
            .find(|route| route.current)
            .map(|route| route.id),
        id("direct")
    );
    assert_eq!(switch.chosen, id("direct"));
    assert_eq!(switch.current, id("relay"));
    assert_eq!(switch.candidates.len(), 2);
    for candidate in &switch.candidates {
        let criteria: Vec<&str> = candidate
            .breakdown
            .iter()
            .map(|part| part.criterion.as_str())
            .collect();
        assert_eq!(
            criteria,
            ["avoid_throttled", "direct", "latency", "throughput"]
        );
    }

    // The report keeps the latest; the dialer, which leads, has none.
    let report = accepted.report();
    let latest = report.peer_decision.clone().expect("the peer's decision");
    assert_eq!(
        Some(on_the_wire(latest)),
        peer_decided(&accepted).last().cloned()
    );
    assert_eq!(link.report().peer_decision, None);
    assert_eq!(peer_decided(&link), Vec::new());
    // The acceptor's own decision for the same switch only says the peer
    // moved it.
    assert!(
        decided(&accepted).iter().any(|decision| decision.outcome
            == DecisionOutcome::Switch {
                reason: SwitchReason::Peer
            }),
        "{report:#?}"
    );
}

/// A peer that names no capabilities (as a side from before them) is
/// never sent a decision, whichever side it is, and the link works and
/// switches as before: a dialer from before sends none, and this side
/// dialing one that is from before sends it none (it would record them
/// if it got any).
#[test_log::test(switchy_async::test)]
async fn a_peer_from_before_decisions_is_never_sent_one() {
    let _clock = Clock::drive();
    for (dialer, acceptor) in [(ALL, 0), (0, ALL), (0, 0)] {
        let (_a, _b, link, accepted) = relay_then_direct(dialer, acceptor).await;
        // Well past the switch and the decisions after it.
        switchy_async::time::sleep(Duration::from_secs(3)).await;
        assert!(
            decided(&link).iter().any(is_better_switch),
            "{dialer} -> {acceptor}"
        );
        assert_eq!(
            accepted.report().peer_decision,
            None,
            "{dialer} -> {acceptor}"
        );
        assert_eq!(
            peer_decided(&accepted),
            Vec::new(),
            "{dialer} -> {acceptor}: {:#?}",
            accepted.observer().history()
        );
    }
}

/// Load the route `fast` of a link between `a` and `b` (the acceptor
/// sends, the dialer reads) after capping it and raising its round trip,
/// and return how long after the load started the acceptor caught the
/// throttle, and the dialer's record of it (the peer's).
async fn peer_caught_throttle(
    a: &Host,
    link: &Link,
    accepted: &Link,
) -> (Duration, ThrottleEvidence) {
    until(Duration::from_secs(2), || {
        link.routes().len() == 2 && accepted.routes().len() == 2
    })
    .await;
    let fast = link.routes()[0].clone();
    assert_eq!(fast.backend, "fast");
    let route = a.backend("fast").routes()[0].clone();
    route.set_cap(Some(100_000));
    route.set_rtt(Duration::from_millis(120));
    let (mut send, _recv) = accepted.open_bi().await.expect("open");
    let started = Instant::now();
    let writer = switchy_async::task::spawn(async move {
        let chunk = vec![7; 16 * 1024];
        while send.write_all(&chunk).await.is_ok() {}
    });
    let (_send, mut recv) = link.accept_bi().await.expect("accept");
    let reader = switchy_async::task::spawn(async move {
        let mut buffer = vec![0; 64 * 1024];
        while recv.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
    });
    let mut caught = None;
    let evidence = timeout(Duration::from_secs(30), async {
        loop {
            if caught.is_none()
                && events(&accepted.observer().history()).iter().any(|event| {
                    matches!(event, LinkEvent::Throttled { evidence, .. } if evidence.source == ThrottleSource::Local)
                })
            {
                caught = Some(started.elapsed());
            }
            let peer = events(&link.observer().history())
                .into_iter()
                .find_map(|event| match event {
                    LinkEvent::Throttled { route, evidence }
                        if route == fast.id && evidence.source == ThrottleSource::Peer =>
                    {
                        Some(evidence)
                    }
                    _ => None,
                });
            if let Some(evidence) = peer {
                break evidence;
            }
            switchy_async::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the peer's throttle in time");
    writer.abort();
    reader.abort();
    (caught.expect("the acceptor caught it"), evidence)
}

fn throttle_pair(policy: &RoutePolicy) -> (Host, Host) {
    pair(
        &[
            ("fast", RouteSpec::direct(20)),
            ("spare", RouteSpec::direct(30)),
        ],
        policy,
        &[("spare", 100)],
    )
}

/// A side from before evidence reports only that the route is throttled:
/// the dialer records it with what it has (the hold and strikes unknown),
/// as it always did.
#[test_log::test(switchy_async::test)]
async fn a_peer_from_before_evidence_reports_only_the_throttle() {
    let _clock = Clock::drive();
    for (dialer, acceptor) in [(ALL, 0), (0, ALL)] {
        let (a, b) = throttle_pair(&RoutePolicy::default());
        a.connector.set_capabilities_for_tests(dialer);
        b.connector.set_capabilities_for_tests(acceptor);
        let (link, accepted) = connect(&a, &b).await;
        let (_, evidence) = peer_caught_throttle(&a, &link, &accepted).await;
        assert_eq!(evidence.hold, Duration::ZERO, "{dialer} -> {acceptor}");
        assert_eq!(evidence.strikes, 0, "{dialer} -> {acceptor}");
        assert!(
            evidence.rates.len() <= 1,
            "{dialer} -> {acceptor}: {evidence:?}"
        );
    }
}

/// With a short window (readings a quarter second apart, a plateau of
/// three), a throttled route is caught within a couple of seconds of
/// load, where the defaults take three to four; and the peer's evidence says the
/// configured hold.
#[test_log::test(switchy_async::test)]
async fn a_short_meter_window_catches_a_throttle_within_seconds() {
    let _clock = Clock::drive();
    let fast = RoutePolicy {
        interval: Duration::from_millis(250),
        meter: MeterSettings {
            plateau_intervals: 3,
            throttle_hold: Duration::from_secs(5),
            ..MeterSettings::default()
        },
        ..RoutePolicy::default()
    };
    let (a, b) = throttle_pair(&fast);
    let (link, accepted) = connect(&a, &b).await;
    let (caught, evidence) = peer_caught_throttle(&a, &link, &accepted).await;
    assert!(caught <= Duration::from_secs(2), "caught after {caught:?}");
    assert_eq!(evidence.hold, Duration::from_secs(5));
    assert_eq!(evidence.rates.len(), 3);
    assert_eq!(evidence.strikes, 1);

    let (a, b) = throttle_pair(&RoutePolicy::default());
    let (link, accepted) = connect(&a, &b).await;
    let (slow, evidence) = peer_caught_throttle(&a, &link, &accepted).await;
    // Four readings a second apart: the first may cover only part of a
    // second of load.
    assert!(slow > Duration::from_secs(3), "caught after {slow:?}");
    assert!(slow > caught);
    assert_eq!(evidence.hold, THROTTLE_HOLD);
}

/// A route the link left because it was throttled is kept, once drained, as a standby still
/// throttled, rather than retired: retired, it would be redialed and come back measured afresh,
/// and the link would return to the relay it just left.
#[test_log::test(switchy_async::test)]
async fn a_route_left_throttled_stays_throttled_once_drained() {
    let _clock = Clock::drive();
    let policy = RoutePolicy {
        interval: Duration::from_millis(250),
        meter: MeterSettings {
            plateau_intervals: 3,
            throttle_hold: Duration::from_mins(10),
            ..MeterSettings::default()
        },
        ..RoutePolicy::default()
    };
    let (a, b) = throttle_pair(&policy);
    let (link, accepted) = connect(&a, &b).await;
    let _ = peer_caught_throttle(&a, &link, &accepted).await;
    until(Duration::from_secs(30), || {
        let routes = link.routes();
        routes
            .iter()
            .any(|route| route.backend == "spare" && route.current)
            && routes
                .iter()
                .any(|route| route.backend == "fast" && !route.draining && route.throttled)
    })
    .await;
    // Well past its drain: it stays, still throttled, and is not chosen again.
    switchy_async::time::sleep(Duration::from_secs(10)).await;
    let routes = link.routes();
    assert!(
        routes
            .iter()
            .any(|route| route.backend == "fast" && route.throttled && !route.current),
        "{routes:#?}"
    );
    assert_eq!(
        routes
            .iter()
            .filter(|route| route.backend == "fast")
            .count(),
        1
    );
}
