//! What connectors and links record ([`crate::observe`]): that the events
//! fire, the reports match what happened, and observing never slows a link.

use std::collections::BTreeMap;
use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_async::time::timeout;
use switchy_p2p::{ConnectionEvent, Missed, Observed, RouteKind, SecretKey, TransportLimits};

use crate::link::{Link, LinkEvent};
use crate::link_tests::{Host, PROTOCOL, connect, round_trip, until};
use crate::observe::{ConnectorEvent, DecisionOutcome, Security, SwitchReason};
use crate::policy::RoutePolicy;
use crate::test_backend::{Clock, FakeNet, RouteSpec};

/// The events `observed` holds.
fn events<E: Clone>(observed: &[Observed<E>]) -> Vec<E> {
    observed.iter().map(|record| record.event.clone()).collect()
}

/// A connector event without its timings, to compare.
fn untimed(event: ConnectorEvent) -> ConnectorEvent {
    match event {
        ConnectorEvent::DialConnected {
            attempt,
            backend,
            route,
            security,
            ..
        } => ConnectorEvent::DialConnected {
            attempt,
            backend,
            route,
            security,
            elapsed: Duration::ZERO,
        },
        ConnectorEvent::DialFailed {
            attempt,
            backend,
            error,
            ..
        } => ConnectorEvent::DialFailed {
            attempt,
            backend,
            error,
            elapsed: Duration::ZERO,
        },
        ConnectorEvent::ConnectFinished {
            attempt,
            redial,
            link,
            error,
            ..
        } => ConnectorEvent::ConnectFinished {
            attempt,
            redial,
            link,
            error,
            elapsed: Duration::ZERO,
        },
        other => other,
    }
}

#[test_log::test(switchy_async::test)]
async fn a_connect_records_each_backend_dialed_failed_and_skipped() {
    let _clock = Clock::drive();
    let net = FakeNet::new();
    let policy = RoutePolicy::default();
    // "lan" is only on a: b's address has no hint it dials.
    let a = Host::new(
        &net,
        "a",
        &[
            ("ok", RouteSpec::direct(20)),
            ("broken", RouteSpec::direct(10)),
            ("lan", RouteSpec::direct(1)),
        ],
        policy.clone(),
    );
    let b = Host::new(
        &net,
        "b",
        &[
            ("ok", RouteSpec::direct(20)),
            ("broken", RouteSpec::direct(10)),
        ],
        policy,
    );
    a.backend("broken").set_fail_dials(true);
    let addr = b.connector.addr();
    let (link, accepted) = connect(&a, &b).await;
    round_trip(&link, &accepted, b"hello").await;
    // The connect finishes with the first channel up: the broken dial, in a
    // task of its own, may end after it. Wait for its event itself (a
    // dial's failure is counted before its event is stored).
    until(Duration::from_secs(5), || {
        events(&a.connector.observer().history())
            .iter()
            .any(|event| matches!(event, ConnectorEvent::DialFailed { backend, .. } if backend == "broken"))
    })
    .await;

    let history = events(&a.connector.observer().history());
    let attempt = match history.first() {
        Some(ConnectorEvent::ConnectStarted {
            attempt,
            link: None,
            addr: started,
            protocol,
        }) => {
            assert_eq!(started, &addr);
            assert_eq!(protocol, PROTOCOL);
            *attempt
        }
        other => panic!("{other:?}"),
    };
    let of_attempt: Vec<ConnectorEvent> = history
        .into_iter()
        .filter(|event| match event {
            ConnectorEvent::BackendSkipped { attempt: n, .. }
            | ConnectorEvent::DialStarted { attempt: n, .. }
            | ConnectorEvent::DialConnected { attempt: n, .. }
            | ConnectorEvent::DialFailed { attempt: n, .. }
            | ConnectorEvent::ConnectFinished { attempt: n, .. } => *n == attempt,
            _ => false,
        })
        .map(untimed)
        .collect();
    let skipped = of_attempt
        .iter()
        .find_map(|event| match event {
            ConnectorEvent::BackendSkipped {
                backend, reason, ..
            } => Some((backend.clone(), reason.clone())),
            _ => None,
        })
        .expect("lan was skipped");
    assert_eq!(skipped.0, "lan");
    // The reason names the hints it was given.
    assert!(
        skipped.1.contains("fake-ok:b") && skipped.1.contains("fake-broken:b"),
        "{}",
        skipped.1
    );
    let dialed: Vec<&str> = of_attempt
        .iter()
        .filter_map(|event| match event {
            ConnectorEvent::DialStarted { backend, hints, .. } => {
                assert_eq!(hints, &addr.hints);
                Some(backend.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(dialed, ["broken", "ok"]);
    assert!(
        of_attempt.contains(&ConnectorEvent::DialFailed {
            attempt,
            backend: "broken".to_string(),
            error: switchy_p2p::ConnectError::dial("broken: unreachable"),
            elapsed: Duration::ZERO,
        }),
        "{of_attempt:#?}"
    );
    assert!(
        of_attempt.iter().any(|event| matches!(
            event,
            ConnectorEvent::DialConnected { backend, security: Security::Native { description: None }, route, .. }
                if backend == "ok" && route.kind == RouteKind::Direct
        )),
        "{of_attempt:#?}"
    );
    // The connect's end, after the dial that made it (other dials may end
    // later).
    let finished = ConnectorEvent::ConnectFinished {
        attempt,
        redial: None,
        link: Some(link.stable_id()),
        error: None,
        elapsed: Duration::ZERO,
    };
    let connected = of_attempt
        .iter()
        .position(|event| matches!(event, ConnectorEvent::DialConnected { .. }));
    let finished_at = of_attempt.iter().position(|event| *event == finished);
    assert!(
        connected.is_some() && finished_at > connected,
        "{of_attempt:#?}"
    );
    let opened = ConnectorEvent::LinkOpened {
        link: link.stable_id(),
        peer: b.connector.id(),
        protocol: PROTOCOL.to_vec(),
        dialer: true,
    };
    assert!(events(&a.connector.observer().history()).contains(&opened));

    let counters = a.connector.counters();
    assert_eq!((counters.connects, counters.connects_failed), (1, 0));
    assert_eq!(counters.links_opened, 1);
    let ok = &counters.backends["ok"];
    assert_eq!((ok.dials, ok.dials_connected, ok.dials_failed), (1, 1, 0));
    assert_eq!(ok.routes, BTreeMap::from([("direct".to_string(), 1)]));
    let broken = &counters.backends["broken"];
    assert_eq!(
        (broken.dials, broken.dials_connected, broken.dials_failed),
        (1, 0, 1)
    );
    assert_eq!(counters.backends["lan"].skipped, 1);
    // The bytes of live routes count.
    assert_eq!(ok.bytes_sent, 5);
    assert_eq!(ok.bytes_received, 5);

    // The accepting side counts the channel it accepted.
    let b_counters = b.connector.counters();
    assert_eq!(b_counters.backends["ok"].inbound, 1);
    assert_eq!(b_counters.links_opened, 1);
    assert!(
        events(&b.connector.observer().history())
            .iter()
            .any(|event| matches!(
                event,
                ConnectorEvent::InboundAccepted { backend, peer, .. }
                    if backend == "ok" && *peer == a.connector.id()
            ))
    );

    // A connect nothing can reach fails, saying why each was skipped.
    let nowhere = switchy_p2p::PeerAddr::new(SecretKey::generate().public());
    let error = a
        .connector
        .connect(&nowhere, PROTOCOL)
        .await
        .expect_err("nothing reaches it");
    let tail = events(&a.connector.observer().history());
    let tail = &tail[tail.len() - 5..];
    assert!(
        matches!(
            tail,
            [
                ConnectorEvent::ConnectStarted { .. },
                ConnectorEvent::BackendSkipped { .. },
                ConnectorEvent::BackendSkipped { .. },
                ConnectorEvent::BackendSkipped { .. },
                ConnectorEvent::ConnectFinished { link: None, error: Some(finished), .. },
            ] if *finished == error
        ),
        "{tail:#?}"
    );
    assert_eq!(a.connector.counters().connects_failed, 1);

    // Closing records the links closing.
    link.close(0, b"done");
    let closed = ConnectorEvent::LinkClosed {
        link: link.stable_id(),
        reason: switchy_p2p::CloseReason::LocallyClosed,
    };
    assert!(events(&a.connector.observer().history()).contains(&closed));
    assert_eq!(a.connector.counters().links_closed, 1);
}

/// A link's periodic redial of a backend that cannot reach the peer is
/// counted as a redial, not as a connect (nor a failed one), every time,
/// while the history keeps the first failure and summarizes the repeats.
#[test_log::test(switchy_async::test)]
async fn redials_are_counted_apart_from_connects() {
    let _clock = Clock::drive();
    let (a, b) = crate::link_tests::pair(
        &[
            ("ok", RouteSpec::direct(20)),
            ("broken", RouteSpec::direct(10)),
        ],
        &RoutePolicy::default(),
        &[],
    );
    a.backend("broken").set_fail_dials(true);
    let (link, _accepted) = connect(&a, &b).await;
    crate::link_tests::until(crate::link::REDIAL_INTERVAL * 3, || {
        a.connector.counters().redials_failed >= 2
    })
    .await;
    let counters = a.connector.counters();
    assert_eq!((counters.connects, counters.connects_failed), (1, 0));
    assert!(counters.redials >= counters.redials_failed, "{counters:#?}");
    let broken = &counters.backends["broken"];
    assert_eq!(broken.dials, broken.dials_failed, "{counters:#?}");
    assert!(broken.dials >= 3, "{counters:#?}");
    let history = events(&a.connector.observer().history());
    let redials: Vec<u64> = history
        .iter()
        .filter_map(|event| match event {
            ConnectorEvent::ConnectStarted {
                attempt,
                link: Some(id),
                ..
            } if *id == link.stable_id() => Some(*attempt),
            _ => None,
        })
        .collect();
    assert_eq!(redials.len(), 1, "{history:#?}");
    // The failed redial says which link it was for.
    assert!(
        history.iter().any(|event| matches!(
            event,
            ConnectorEvent::ConnectFinished { attempt, redial: Some(id), link: None, error: Some(_), .. }
                if *id == link.stable_id() && redials.contains(attempt)
        )),
        "{history:#?}"
    );
    // The redials that failed the same way after it are summarized.
    let repeats = history
        .iter()
        .filter_map(|event| match event {
            ConnectorEvent::RedialsRepeated {
                link: id,
                like,
                repeats,
                ..
            } if *id == link.stable_id() && *like == redials[0] => Some(*repeats),
            _ => None,
        })
        .max();
    assert_eq!(
        repeats,
        Some(counters.redials_failed - 1),
        "{counters:#?} {history:#?}"
    );
}

#[test_log::test(switchy_async::test)]
async fn a_link_records_routes_decisions_and_switches() {
    let _clock = Clock::drive();
    let net = FakeNet::new();
    let policy = RoutePolicy {
        settle: Duration::from_secs(2),
        ..RoutePolicy::default()
    };
    let a = Host::new(
        &net,
        "a",
        &[
            ("relay", RouteSpec::relayed(30)),
            ("direct", RouteSpec::direct(30)),
        ],
        policy.clone(),
    );
    let b = Host::new(
        &net,
        "b",
        &[
            ("relay", RouteSpec::relayed(30)),
            ("direct", RouteSpec::direct(30)),
        ],
        policy,
    );
    // The relayed route comes up first; the direct one joins later.
    a.backend("direct").set_delay(Duration::from_millis(200));
    let (link, accepted) = connect(&a, &b).await;
    let switched = timeout(Duration::from_secs(10), link.next_event())
        .await
        .expect("a switch in time")
        .expect("an event");
    let LinkEvent::Switched { from, to, reason } = switched else {
        panic!("{switched:?}");
    };
    assert_eq!(from.map(|route| route.backend).as_deref(), Some("relay"));
    assert_eq!(to.backend, "direct");
    assert_eq!(reason, SwitchReason::Better);
    // next_event has the actionable events only.
    assert!(matches!(
        link.next_event().await,
        Ok(LinkEvent::RouteDraining { .. })
    ));

    let history = events(&link.observer().history());
    let added: Vec<(String, bool)> = history
        .iter()
        .filter_map(|event| match event {
            LinkEvent::RouteAdded { route, standby } => Some((route.backend.clone(), *standby)),
            _ => None,
        })
        .collect();
    assert_eq!(
        added,
        [("relay".to_string(), false), ("direct".to_string(), true)]
    );
    let decisions: Vec<&DecisionOutcome> = history
        .iter()
        .filter_map(|event| match event {
            LinkEvent::Decided { decision } => Some(&decision.outcome),
            _ => None,
        })
        .collect();
    // The first route, the direct one settling, then the switch: one
    // decision each, not one per interval.
    assert!(
        matches!(
            decisions.as_slice(),
            [
                DecisionOutcome::Switch {
                    reason: SwitchReason::First
                },
                DecisionOutcome::Settling { .. },
                DecisionOutcome::Switch {
                    reason: SwitchReason::Better
                },
                ..
            ]
        ),
        "{decisions:#?}"
    );
    let switch = history
        .iter()
        .find_map(|event| match event {
            LinkEvent::Decided { decision }
                if decision.outcome
                    == (DecisionOutcome::Switch {
                        reason: SwitchReason::Better,
                    }) =>
            {
                Some(decision.clone())
            }
            _ => None,
        })
        .expect("the switch's decision");
    // Each candidate's score by criterion, best first; the totals are the
    // weighted sums the link chose by.
    assert_eq!(switch.best, Some(switch.candidates[0].route));
    assert_eq!(switch.chosen, Some(to.id));
    assert_eq!(switch.candidates[0].backend, "direct");
    assert_eq!(switch.candidates[1].backend, "relay");
    let direct_criterion = |backend: usize| {
        switch.candidates[backend]
            .breakdown
            .iter()
            .find(|part| part.criterion == "direct")
            .map(|part| (part.weight, part.score))
    };
    assert_eq!(direct_criterion(0), Some((2.0, 1.0)));
    assert_eq!(direct_criterion(1), Some((2.0, 0.0)));
    for candidate in &switch.candidates {
        assert!((candidate.total - RoutePolicy::total(&candidate.breakdown)).abs() < 1e-9);
    }
    assert_eq!(
        link.report().decision.map(|decision| decision.best),
        Some(Some(switch.candidates[0].route))
    );
    assert_eq!(
        link.report().switches,
        BTreeMap::from([(SwitchReason::Better, 1)])
    );
    // The acceptor followed its peer.
    crate::link_tests::until(Duration::from_secs(5), || {
        accepted.report().switches.contains_key(&SwitchReason::Peer)
    })
    .await;
    assert_eq!(
        a.connector.counters().switches,
        BTreeMap::from([(SwitchReason::Better, 1)])
    );
    // Its decision names the route its peer moved it to.
    let followed = events(&accepted.observer().history());
    let (decision, moved_to) = followed
        .windows(2)
        .find_map(|pair| match pair {
            [
                LinkEvent::Decided { decision },
                LinkEvent::Switched {
                    to,
                    reason: SwitchReason::Peer,
                    ..
                },
            ] => Some((decision.clone(), to.id)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the acceptor's switch and its decision: {followed:#?}"));
    assert_eq!(decision.chosen, Some(moved_to), "{decision:#?}");
    assert_eq!(
        accepted
            .report()
            .decision
            .and_then(|decision| decision.chosen),
        Some(moved_to)
    );
}

/// A failover with only a draining route left falls back to it, and its
/// decision scores the draining routes it chose from and names the route.
#[test_log::test(switchy_async::test)]
async fn a_failover_to_a_draining_route_decides_for_it() {
    let _clock = Clock::drive();
    let policy = RoutePolicy {
        settle: Duration::from_secs(2),
        ..RoutePolicy::default()
    };
    let (a, b) = crate::link_tests::pair(
        &[
            ("relay", RouteSpec::relayed(30)),
            ("direct", RouteSpec::direct(30)),
        ],
        &policy,
        &[("direct", 200)],
    );
    let (link, accepted) = connect(&a, &b).await;
    // A stream left open keeps the relayed route draining once it is left.
    let (mut send, _recv) = link.open_bi().await.expect("open");
    send.write_all(b"held").await.expect("write");
    let _held = timeout(Duration::from_secs(5), accepted.accept_bi())
        .await
        .expect("accept in time")
        .expect("accept");
    let relay = link.routes()[0].id;
    let LinkEvent::Switched { to, .. } = timeout(Duration::from_secs(10), link.next_event())
        .await
        .expect("a switch in time")
        .expect("an event")
    else {
        panic!("a switch first");
    };
    assert_eq!(to.backend, "direct");
    for route in a.backend("direct").live_routes() {
        route.fail();
    }
    let switched = loop {
        if let LinkEvent::Switched { to, reason, .. } =
            timeout(Duration::from_secs(10), link.next_event())
                .await
                .expect("an event in time")
                .expect("an event")
        {
            break (to, reason);
        }
    };
    assert_eq!(switched.0.id, relay, "{switched:#?}");
    assert_eq!(switched.1, SwitchReason::Failover);
    let decision = link.report().decision.expect("a decision");
    assert_eq!(
        decision.outcome,
        DecisionOutcome::Switch {
            reason: SwitchReason::Failover
        }
    );
    assert_eq!(decision.chosen, Some(relay), "{decision:#?}");
    assert_eq!(decision.best, Some(relay), "{decision:#?}");
    assert_eq!(
        decision
            .candidates
            .iter()
            .map(|candidate| candidate.route)
            .collect::<Vec<_>>(),
        [relay]
    );
}

#[test_log::test(switchy_async::test)]
async fn reports_count_what_went_over_each_route() {
    let _clock = Clock::drive();
    let (a, b) = crate::link_tests::pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let (link, accepted) = connect(&a, &b).await;
    round_trip(&link, &accepted, &[1; 1000]).await;
    round_trip(&accepted, &link, &[2; 300]).await;
    link.send_datagram(vec![3; 10]).expect("a datagram");
    let _ = timeout(Duration::from_secs(1), accepted.read_datagram())
        .await
        .expect("the datagram in time");

    let report = link.report();
    assert_eq!(report.routes.len(), 1);
    let route = &report.routes[0];
    assert!(route.route.current);
    assert_eq!(route.security, Security::Native { description: None });
    let traffic = route.traffic;
    assert_eq!(traffic.bytes_sent, 1300);
    assert_eq!(traffic.bytes_received, 1300);
    assert_eq!(traffic.streams_opened, 1);
    assert_eq!(traffic.streams_accepted, 1);
    assert_eq!(traffic.datagrams_sent, 1);
    assert_eq!(report.traffic, traffic);
    let peer = accepted.report();
    assert_eq!(peer.traffic.datagrams_received, 1);
    assert_eq!(peer.traffic.bytes_sent, 1300);
    assert!(!peer.dialer);
    assert_eq!(peer.id, accepted.stable_id());

    // Bytes of routes that are gone still count.
    link.close(0, b"done");
    let counters = a.connector.counters();
    assert_eq!(counters.backends["direct"].bytes_sent, 1300);
    assert_eq!(
        link.report().closed,
        Some(switchy_p2p::CloseReason::LocallyClosed)
    );
    assert!(matches!(
        events(&link.observer().history()).last(),
        Some(LinkEvent::Closed { .. })
    ));
    assert!(link.observer().is_closed());
}

#[test_log::test(switchy_async::test)]
async fn a_slow_reader_misses_events_and_slows_nothing() {
    let _clock = Clock::drive();
    let (a, b) = crate::link_tests::pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let observer = a.connector.observer();
    let mut stalled = observer.subscribe();
    let mut links = Vec::new();
    // Each connect records at least five events: well past the history.
    for _ in 0..60 {
        links.push(
            timeout(
                Duration::from_secs(1),
                a.connector.connect(&b.connector.addr(), PROTOCOL),
            )
            .await
            .expect("not held up by the reader")
            .expect("a link"),
        );
    }
    let accepted = timeout(Duration::from_secs(1), b.connector.accept())
        .await
        .expect("accept in time")
        .expect("a link");
    round_trip(&links[0], &accepted, b"still fast").await;
    assert_eq!(
        observer.history().len(),
        switchy_p2p::observe::DEFAULT_HISTORY
    );
    let Some(Err(Missed { count })) = stalled.try_next() else {
        panic!("the reader missed events");
    };
    let first = stalled
        .try_next()
        .expect("events held")
        .expect("after what it missed");
    assert_eq!(first.seq, count);
    assert_eq!(first.seq, observer.history()[0].seq);
}

#[test_log::test(switchy_async::test)]
async fn refused_inbound_channels_are_recorded() {
    let _clock = Clock::drive();
    let (a, b) = crate::link_tests::pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    // A channel for a link the acceptor does not have.
    let backend = a.backend("direct");
    let crate::backend::Channel::Session(session) = crate::backend::Backend::dial(
        backend.as_ref(),
        &b.connector.addr(),
        &crate::link::link_protocol(PROTOCOL),
        &TransportLimits::default(),
        &crate::DialContext::new(),
    )
    .await
    .expect("a channel") else {
        panic!("a fake backend dials sessions");
    };
    let (mut send, _recv) = session.open_bi().await.expect("a control stream");
    crate::link::wire_hello_for_tests(&mut send, false).await;
    crate::link_tests::until(Duration::from_secs(5), || {
        events(&b.connector.observer().history())
            .iter()
            .any(|event| {
                matches!(
                    event,
                    ConnectorEvent::InboundFailed { backend, reason, .. }
                        if backend == "direct" && reason.contains("unknown link")
                )
            })
    })
    .await;
    assert_eq!(b.connector.counters().backends["direct"].inbound_failed, 1);
}

/// A channel that comes up but does not join its link is recorded, on
/// both sides: one for a route id the link already has, and one whose link
/// closed while it was dialed.
#[test_log::test(switchy_async::test)]
async fn channels_that_do_not_join_their_link_are_recorded() {
    let _clock = Clock::drive();
    let (a, b) = crate::link_tests::pair(
        &[
            ("direct", RouteSpec::direct(20)),
            ("slow", RouteSpec::direct(20)),
        ],
        &RoutePolicy::default(),
        &[("slow", 30_000)],
    );
    let (link, accepted) = connect(&a, &b).await;
    // A second channel naming the route id the link has.
    let taken = accepted.routes()[0].id;
    let crate::backend::Channel::Session(session) = crate::backend::Backend::dial(
        a.backend("direct").as_ref(),
        &b.connector.addr(),
        &crate::link::link_protocol(PROTOCOL),
        &TransportLimits::default(),
        &crate::DialContext::new(),
    )
    .await
    .expect("a channel") else {
        panic!("a fake backend dials sessions");
    };
    let (mut send, _recv) = session.open_bi().await.expect("a control stream");
    crate::link::wire_hello_to_for_tests(&mut send, link.wire_id_for_tests(), taken, false).await;
    let refused = |event: &ConnectorEvent| {
        matches!(
            event,
            ConnectorEvent::RouteRefused { link: id, backend, route, reason }
                if *id == accepted.stable_id()
                    && backend == "direct"
                    && *route == taken
                    && *reason == format!("the link already has route {taken}")
        )
    };
    crate::link_tests::until(Duration::from_secs(5), || {
        events(&b.connector.observer().history())
            .iter()
            .any(refused)
    })
    .await;
    assert!(
        events(&accepted.observer().history())
            .iter()
            .any(|event| matches!(
                event,
                LinkEvent::RouteRefused { backend, route, .. }
                    if backend == "direct" && *route == taken
            )),
        "{:#?}",
        accepted.observer().history()
    );
    let counters = b.connector.counters();
    assert_eq!(counters.backends["direct"].inbound, 2, "{counters:#?}");
    assert_eq!(
        counters.backends["direct"].routes_refused, 1,
        "{counters:#?}"
    );

    // The dialer closes the link while "slow" is still dialing: its channel
    // comes up for a closed link.
    assert_eq!(a.connector.counters().backends["slow"].dials_connected, 0);
    link.close(0, b"done");
    crate::link_tests::until(Duration::from_secs(60), || {
        events(&a.connector.observer().history())
            .iter()
            .any(|event| {
                matches!(
                    event,
                    ConnectorEvent::RouteRefused { link: id, backend, reason, .. }
                        if *id == link.stable_id() && backend == "slow" && reason == "the link closed"
                )
            })
    })
    .await;
    let counters = a.connector.counters();
    assert_eq!(
        counters.backends["slow"].dials_connected, 1,
        "{counters:#?}"
    );
    assert_eq!(counters.backends["slow"].routes_refused, 1, "{counters:#?}");
}

/// A link closing aborts its periodic redial in flight: the dial and the
/// redial are recorded as cancelled, so every start has an end.
#[test_log::test(switchy_async::test)]
async fn a_redial_cancelled_by_its_link_closing_is_recorded() {
    let _clock = Clock::drive();
    let (a, b) = crate::link_tests::pair(
        &[
            ("ok", RouteSpec::direct(20)),
            ("slow", RouteSpec::direct(20)),
        ],
        &RoutePolicy::default(),
        // Longer than the test: every dial of "slow" is in flight until it
        // is cancelled.
        &[("slow", 3_600_000)],
    );
    let (link, _accepted) = connect(&a, &b).await;
    crate::link_tests::until(crate::link::REDIAL_INTERVAL * 2, || {
        a.connector.counters().redials == 1
    })
    .await;
    let redial = events(&a.connector.observer().history())
        .iter()
        .find_map(|event| match event {
            ConnectorEvent::ConnectStarted {
                attempt,
                link: Some(_),
                ..
            } => Some(*attempt),
            _ => None,
        })
        .expect("the redial started");
    link.close(0, b"done");
    // The aborted redial's future is dropped as the runtime gets to it.
    // Wait for its events themselves: a redial's are counted as they happen
    // and stored when it ends.
    crate::link_tests::until(Duration::from_secs(5), || {
        events(&a.connector.observer().history()).iter().any(|event| {
            matches!(
                event,
                ConnectorEvent::ConnectFinished { attempt, redial: Some(_), .. } if *attempt == redial
            )
        })
    })
    .await;
    let history = events(&a.connector.observer().history());
    assert!(
        history.iter().any(|event| matches!(
            event,
            ConnectorEvent::DialFailed { attempt, backend, error, .. }
                if *attempt == redial && backend == "slow" && error.to_string().contains("cancelled")
        )),
        "{history:#?}"
    );
    assert!(
        history.iter().any(|event| matches!(
            event,
            ConnectorEvent::ConnectFinished { attempt, redial: Some(id), link: None, error: Some(_), .. }
                if *attempt == redial && *id == link.stable_id()
        )),
        "{history:#?}"
    );
    let counters = a.connector.counters();
    assert_eq!(counters.redials_failed, 1, "{counters:#?}");
    // Only the connect's own dial of "slow" is still in flight.
    let slow = &counters.backends["slow"];
    assert_eq!(slow.dials, slow.dials_failed + 1, "{counters:#?}");
}

/// A throttle only the peer measures (it does the sending) is recorded on
/// this side too, as the peer's, before the switch it causes: the event, the
/// counter, the route's report.
#[test_log::test(switchy_async::test)]
async fn a_throttle_the_peer_reports_is_recorded_before_the_switch() {
    let _clock = Clock::drive();
    let (a, b) = crate::link_tests::pair(
        &[
            ("fast", RouteSpec::direct(20)),
            ("spare", RouteSpec::direct(30)),
        ],
        &RoutePolicy::default(),
        &[("spare", 100)],
    );
    let (link, accepted) = connect(&a, &b).await;
    crate::link_tests::until(Duration::from_secs(2), || {
        link.routes().len() == 2 && accepted.routes().len() == 2
    })
    .await;
    let fast = link.routes()[0].clone();
    assert_eq!(fast.backend, "fast");
    let route = a.backend("fast").routes()[0].clone();
    route.set_cap(Some(100_000));
    route.set_rtt(Duration::from_millis(120));
    // The acceptor sends; the dialer only reads.
    let (mut send, _recv) = accepted.open_bi().await.expect("open");
    let writer = switchy_async::task::spawn(async move {
        let chunk = vec![7; 16 * 1024];
        while send.write_all(&chunk).await.is_ok() {}
    });
    let (_send, mut recv) = link.accept_bi().await.expect("accept");
    let reader = switchy_async::task::spawn(async move {
        let mut buffer = vec![0; 64 * 1024];
        while recv.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
    });
    let switched = loop {
        if let LinkEvent::Switched { from, reason, .. } =
            timeout(Duration::from_secs(30), link.next_event())
                .await
                .expect("a switch in time")
                .expect("an event")
        {
            break (from, reason);
        }
    };
    assert_eq!(switched.0.map(|from| from.id), Some(fast.id));
    assert_eq!(switched.1, SwitchReason::Throttled);
    let history = events(&link.observer().history());
    let throttled = history
        .iter()
        .position(|event| matches!(event, LinkEvent::Throttled { route, .. } if *route == fast.id))
        .unwrap_or_else(|| panic!("the throttle was recorded: {history:#?}"));
    let switch = history
        .iter()
        .position(|event| matches!(event, LinkEvent::Switched { .. }))
        .expect("the switch");
    assert!(throttled < switch, "{history:#?}");
    let LinkEvent::Throttled { evidence, .. } = &history[throttled] else {
        unreachable!();
    };
    // The acceptor's own evidence, which it sent with its catch.
    assert_eq!(evidence.source, crate::observe::ThrottleSource::Peer);
    assert_eq!(evidence.hold, crate::link::THROTTLE_HOLD);
    assert_eq!(evidence.strikes, 1);
    assert_eq!(evidence.rates.len(), crate::link::PLATEAU_INTERVALS);
    assert!(evidence.rtt.is_some() && evidence.min_rtt.is_some());
    // The acceptor caught it itself.
    assert!(
        events(&accepted.observer().history())
            .iter()
            .any(|event| matches!(
                event,
                LinkEvent::Throttled { evidence, .. }
                    if evidence.source == crate::observe::ThrottleSource::Local
            )),
        "{:#?}",
        accepted.observer().history()
    );
    assert_eq!(a.connector.counters().backends["fast"].throttled, 1);
    let report = link.report();
    let fast_report = report
        .routes
        .iter()
        .find(|route| route.route.id == fast.id)
        .expect("the throttled route, draining");
    assert_eq!(
        fast_report
            .throttle
            .as_ref()
            .map(|evidence| evidence.source),
        Some(crate::observe::ThrottleSource::Peer),
        "{fast_report:#?}"
    );
    writer.abort();
    reader.abort();
}

/// A chatty backend's own events reach the live observer and its own
/// history, but never push the connector's own events out of its report.
#[test_log::test(switchy_async::test)]
async fn a_chatty_backend_does_not_crowd_out_the_connectors_events() {
    let _clock = Clock::drive();
    let (a, b) = crate::link_tests::pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let mut live = a.connector.observer().subscribe();
    let (link, _accepted) = connect(&a, &b).await;
    let backend = a.backend("direct");
    let note = |n: u64| switchy_p2p::EndpointEvent::Note {
        message: format!("note {n}"),
        details: switchy_p2p::Details::new(),
    };
    let notes = switchy_p2p::observe::DEFAULT_HISTORY as u64 * 2;
    for n in 0..notes {
        backend.record(note(n));
    }
    let last = note(notes - 1);
    crate::link_tests::until(Duration::from_secs(5), || {
        a.connector
            .observer()
            .history()
            .last()
            .map(|record| &record.event)
            == Some(&ConnectorEvent::Backend {
                backend: "direct".to_string(),
                event: last.clone(),
            })
    })
    .await;
    // The live observer had them.
    let mut forwarded = 0;
    while let Some(next) = live.try_next() {
        if let Ok(record) = next
            && matches!(record.event, ConnectorEvent::Backend { .. })
        {
            forwarded += 1;
        }
    }
    assert!(forwarded > 0);
    // The report keeps the connector's own events, the connect's first.
    let report = a.connector.report();
    let own = events(&report.history);
    assert!(
        matches!(own.first(), Some(ConnectorEvent::ConnectStarted { .. })),
        "{own:#?}"
    );
    assert!(
        own.contains(&ConnectorEvent::LinkOpened {
            link: link.stable_id(),
            peer: b.connector.id(),
            protocol: PROTOCOL.to_vec(),
            dialer: true,
        }),
        "{own:#?}"
    );
    assert!(
        !own.iter()
            .any(|event| matches!(event, ConnectorEvent::Backend { .. })),
        "{own:#?}"
    );
    // The backend's own history has them.
    let direct = report
        .backends
        .iter()
        .find(|backend| backend.name == "direct")
        .expect("the backend's report");
    assert_eq!(
        direct.history.last().map(|record| &record.event),
        Some(&last)
    );
}

/// Bytes are counted as they move: a connector's and a link's byte counts
/// never go down while routes come and go, and bytes of a route that is
/// gone still count.
#[test_log::test(switchy_async::test)]
async fn byte_counts_never_go_down_as_routes_come_and_go() {
    let _clock = Clock::drive();
    let policy = RoutePolicy {
        settle: Duration::from_secs(2),
        ..RoutePolicy::default()
    };
    let (a, b) = crate::link_tests::pair(
        &[
            ("relay", RouteSpec::relayed(30)),
            ("direct", RouteSpec::direct(30)),
        ],
        &policy,
        &[("direct", 200)],
    );
    let (link, accepted) = connect(&a, &b).await;
    // A stream on the relayed route keeps moving bytes through the switch.
    let (mut send, mut recv) = link.open_bi().await.expect("open");
    let mut written = 0_u64;
    let (mut peer_send, mut peer_recv) = {
        send.write_all(&[1; 100]).await.expect("write");
        written += 100;
        timeout(Duration::from_secs(5), accepted.accept_bi())
            .await
            .expect("accept in time")
            .expect("accept")
    };
    let mut last = (0, 0);
    let mut check = |link: &Link, a: &crate::Connector| {
        let sent = a.counters().backends["relay"].bytes_sent;
        let link_sent = link.report().traffic.bytes_sent;
        assert!(
            sent >= last.0 && link_sent >= last.1,
            "went down: {last:?} -> {sent}, {link_sent}"
        );
        last = (sent, link_sent);
    };
    let mut switched = false;
    for _ in 0..200 {
        send.write_all(&[2; 100]).await.expect("write");
        written += 100;
        let mut buffer = [0; 100];
        peer_recv.read_exact(&mut buffer).await.expect("read");
        check(&link, &a.connector);
        if !switched
            && link
                .routes()
                .first()
                .is_some_and(|route| route.backend == "direct")
        {
            switched = true;
        }
        switchy_async::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(switched, "the link moved to the direct route");
    send.finish().expect("finish");
    let mut rest = Vec::new();
    peer_recv
        .read_to_end(&mut rest)
        .await
        .expect("read the rest");
    peer_send.finish().expect("finish");
    let _ = recv.read_to_end(&mut Vec::new()).await;
    drop((send, recv, peer_send, peer_recv));
    // The relayed route drains and retires; its bytes still count.
    crate::link_tests::until(Duration::from_secs(10), || {
        check(&link, &a.connector);
        link.routes().iter().all(|route| route.backend != "relay")
    })
    .await;
    assert_eq!(a.connector.counters().backends["relay"].bytes_sent, written);
    assert_eq!(link.report().traffic.bytes_sent, written);
    assert_eq!(
        b.connector.counters().backends["relay"].bytes_received,
        written
    );
}

/// The links' events and reports over real backends, in a simulation.
mod simulated {
    use pretty_assertions::assert_eq;
    #[cfg(feature = "tcp")]
    use switchy_network::LinkPolicy;
    #[cfg(feature = "tcp")]
    use switchy_p2p::EndpointEvent;
    use switchy_p2p::simulator::{SimRelay, simulate};

    use super::*;
    use crate::cross_backend_tests::{
        connect, connector, current, p2p_backend, round_trip, sim_endpoint, until,
    };
    #[cfg(feature = "tcp")]
    use crate::policy::Criterion;

    /// An inbound handshake the [`crate::p2p::P2pBackend`] gives up on (past
    /// its timeout) is recorded by the endpoint as failed, after it started.
    #[test_log::test]
    fn an_inbound_handshake_past_its_timeout_is_recorded() {
        simulate(37, || async {
            // The handshake takes longer than no time at all.
            let latency = Duration::from_millis(5);
            switchy_network::set_default_policy(
                switchy_network::LinkPolicy::reliable().with_latency(latency, latency),
            );
            let secrets: Vec<SecretKey> = (0..2).map(|_| SecretKey::generate()).collect();
            let endpoint = sim_endpoint("host", &secrets[0], None).await;
            let observer = switchy_p2p::Endpoint::observer(&endpoint);
            let host = connector(
                secrets[0].clone(),
                RoutePolicy::default(),
                vec![std::sync::Arc::new(
                    crate::p2p::P2pBackend::new(endpoint).with_admission(
                        None,
                        crate::p2p::MAX_PENDING_HANDSHAKES,
                        Duration::ZERO,
                    ),
                )],
            );
            let peer = connector(
                secrets[1].clone(),
                RoutePolicy::default(),
                vec![p2p_backend(sim_endpoint("peer", &secrets[1], None).await)],
            );
            let dial = {
                let (peer, addr) = (peer.clone(), host.addr());
                switchy_async::task::spawn(async move {
                    let _ = peer
                        .connect(&addr, crate::cross_backend_tests::PROTOCOL)
                        .await;
                })
            };
            let failed = || {
                observer
                    .history()
                    .into_iter()
                    .find_map(|record| match record.event {
                        switchy_p2p::EndpointEvent::IncomingFailed { attempt, .. } => {
                            Some((record.seq, attempt))
                        }
                        _ => None,
                    })
            };
            until("the handshake is given up", Duration::from_secs(20), || {
                failed().is_some()
            })
            .await;
            let (failed_seq, attempt) = failed().expect("the failure");
            let history = observer.history();
            assert!(
                history.iter().any(|record| record.seq < failed_seq
                    && matches!(
                        record.event,
                        switchy_p2p::EndpointEvent::IncomingStarted { attempt: started, .. }
                            if started == attempt
                    )),
                "{history:#?}"
            );
            assert!(
                !history.iter().any(|record| matches!(
                    record.event,
                    switchy_p2p::EndpointEvent::IncomingAccepted { .. }
                )),
                "{history:#?}"
            );
            dial.abort();
        });
    }

    /// Wait for a link event matching `check` in `link`'s history.
    #[cfg(feature = "tcp")]
    async fn until_event(
        link: &Link,
        what: &str,
        check: impl Fn(&LinkEvent) -> bool + Send + Sync,
    ) -> LinkEvent {
        let deadline = switchy_time::Instant::now() + Duration::from_secs(60);
        loop {
            let history = link.observer().history();
            if let Some(found) = history.iter().find(|record| check(&record.event)) {
                return found.event.clone();
            }
            assert!(
                switchy_time::Instant::now() < deadline,
                "{what}: not within 60s; the link recorded {:#?}",
                events(&history)
            );
            switchy_async::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn punched(link: &Link) -> bool {
        link.observer().history().iter().any(|record| {
            matches!(
                &record.event,
                LinkEvent::Path {
                    event: ConnectionEvent::PathSelected { from: Some(from), to, .. },
                    ..
                } if from.kind.is_relayed() && to.kind == RouteKind::Direct
            )
        })
    }

    #[test_log::test]
    fn a_hole_punch_shows_on_the_link_and_in_the_counters() {
        simulate(41, || async {
            let _relay = SimRelay::spawn("relay", None).expect("spawn the relay");
            switchy_network::partition(["a"], ["b"]);
            let (a_secret, b_secret) = (SecretKey::generate(), SecretKey::generate());
            let a = connector(
                a_secret.clone(),
                RoutePolicy::default(),
                vec![p2p_backend(
                    sim_endpoint("a", &a_secret, Some("relay")).await,
                )],
            );
            let b = connector(
                b_secret.clone(),
                RoutePolicy::default(),
                vec![p2p_backend(
                    sim_endpoint("b", &b_secret, Some("relay")).await,
                )],
            );
            let (link, accepted) = connect(&a, &b).await;
            assert!(current(&link).route.kind.is_relayed());
            round_trip(&link, &accepted, b"over the relay").await;
            switchy_network::heal();
            until(
                "the link sees the hole punch",
                Duration::from_secs(20),
                || punched(&link) && punched(&accepted),
            )
            .await;
            until("the route reports direct", Duration::from_secs(5), || {
                current(&link).route.kind == RouteKind::Direct
            })
            .await;

            let report = link.report();
            let route = &report.routes[0];
            assert_eq!(route.route.route.kind, RouteKind::Direct);
            assert_eq!(route.security, Security::Native { description: None });
            assert!(
                route.path_history.iter().any(|record| matches!(
                    &record.event,
                    ConnectionEvent::PathSelected { to, .. } if to.kind == RouteKind::Direct
                )),
                "{:#?}",
                route.path_history
            );
            for (connector, inbound) in [(&a, 0), (&b, 1)] {
                let counters = connector.counters();
                let p2p = &counters.backends["p2p"];
                assert_eq!(p2p.went_direct, 1, "{counters:#?}");
                assert_eq!(p2p.routes, BTreeMap::from([("relayed".to_string(), 1)]));
                assert_eq!(p2p.inbound, inbound);
            }
            // The backend reports its relay.
            let backend = &a.report().backends[0];
            assert_eq!(backend.name, "p2p");
            assert_eq!(backend.relays.len(), 1);
            assert!(backend.relays[0].connected);
        });
    }

    /// Hosts "a" and "b": a p2p endpoint each reaching the other only
    /// through a relay limited to 200 kB/s, and TCP on "<host>-tcp", slow
    /// at first so the relayed route comes up first. Links prefer p2p unless
    /// it is throttled.
    #[cfg(feature = "tcp")]
    async fn throttling_hosts() -> (SimRelay, crate::Connector, crate::Connector) {
        let relay = SimRelay::spawn("relay", Some(200_000)).expect("spawn the relay");
        switchy_network::partition(["a"], ["b"]);
        // TCP is slow at first, so the relayed route comes up first.
        switchy_network::set_link_policy_symmetric(
            "a-tcp",
            "b-tcp",
            LinkPolicy::reliable()
                .with_latency(Duration::from_millis(300), Duration::from_millis(300)),
        );
        let policy = RoutePolicy {
            criteria: vec![
                Criterion::AvoidThrottled { weight: 4.0 },
                Criterion::Prefer {
                    order: vec!["p2p".to_string()],
                    weight: 1.0,
                },
            ],
            settle: Duration::from_secs(1),
            ..RoutePolicy::default()
        };
        let (a_secret, b_secret) = (SecretKey::generate(), SecretKey::generate());
        let a = connector(
            a_secret.clone(),
            policy.clone(),
            vec![
                p2p_backend(sim_endpoint("a", &a_secret, Some("relay")).await),
                crate::cross_backend_tests::tcp::NodeTcp::bind("a-tcp").await,
            ],
        );
        let b = connector(
            b_secret.clone(),
            policy,
            vec![
                p2p_backend(sim_endpoint("b", &b_secret, Some("relay")).await),
                crate::cross_backend_tests::tcp::NodeTcp::bind("b-tcp").await,
            ],
        );
        (relay, a, b)
    }

    /// The scores of `backend`'s candidate in `decision` for avoiding
    /// throttled routes: whether it was throttled, and the criterion's
    /// weight and score.
    #[cfg(feature = "tcp")]
    fn avoid_throttled(
        decision: &crate::RouteDecision,
        backend: &str,
    ) -> (bool, Option<(f64, f64)>) {
        let candidate = decision
            .candidates
            .iter()
            .find(|candidate| candidate.backend == backend)
            .expect("a candidate");
        (
            candidate.throttled,
            candidate
                .breakdown
                .iter()
                .find(|part| part.criterion == "avoid_throttled")
                .map(|part| (part.weight, part.score)),
        )
    }

    /// Whether `evidence` is a plateau with the round-trip time risen, as
    /// the meter judges them.
    #[cfg(feature = "tcp")]
    fn is_plateau(evidence: &crate::ThrottleEvidence) -> bool {
        crate::link::is_plateau(&evidence.rates)
            && matches!(
                (evidence.rtt, evidence.min_rtt),
                (Some(rtt), Some(min)) if crate::link::is_queueing(rtt, min)
            )
    }

    /// A relayed route loaded past its relay's limit is caught and left,
    /// whatever the seed: four tests of sixteen seeds each, so they run side
    /// by side.
    #[cfg(feature = "tcp")]
    mod a_throttled_relay_is_caught_and_left_for_the_other_backend {
        #[test_log::test]
        fn seeds_0_to_15() {
            super::on_every_seed(0..16, super::throttled_relay_scenario);
        }

        #[test_log::test]
        fn seeds_16_to_31() {
            super::on_every_seed(16..32, super::throttled_relay_scenario);
        }

        #[test_log::test]
        fn seeds_32_to_47() {
            super::on_every_seed(32..48, super::throttled_relay_scenario);
        }

        #[test_log::test]
        fn seeds_48_to_63() {
            super::on_every_seed(48..64, super::throttled_relay_scenario);
        }
    }

    /// A relayed route that is slow (a long round trip each way) but not
    /// rate limited is never called throttled under load, whatever the
    /// seed: its round trip stays near its lowest.
    #[cfg(feature = "tcp")]
    #[test_log::test]
    fn a_slow_unthrottled_relay_is_not_caught() {
        on_every_seed(0..16, slow_relay_scenario);
    }

    /// A relayed route behind a rate-limited relay but carrying less than
    /// the limit (now and then a small exchange) is never called
    /// throttled, whatever the seed.
    #[cfg(feature = "tcp")]
    #[test_log::test]
    fn a_lightly_used_throttling_relay_is_not_caught() {
        on_every_seed(0..16, idle_relay_scenario);
    }

    /// Write to `link` as fast as it takes and read on `accepted` as fast as
    /// it arrives, until the returned tasks are aborted.
    #[cfg(feature = "tcp")]
    async fn load(
        link: &Link,
        accepted: &Link,
    ) -> (
        switchy_async::task::JoinHandle<()>,
        switchy_async::task::JoinHandle<()>,
    ) {
        let (mut send, _recv) = link.open_bi().await.expect("open");
        let writer = switchy_async::task::spawn(async move {
            use switchy_async::io::AsyncWriteExt as _;
            let chunk = vec![7; 16 * 1024];
            while send.write_all(&chunk).await.is_ok() {}
        });
        let (_peer_send, mut peer_recv) = accepted.accept_bi().await.expect("accept");
        let reader = switchy_async::task::spawn(async move {
            use switchy_async::io::AsyncReadExt as _;
            let mut buffer = vec![0; 64 * 1024];
            while peer_recv.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
        });
        (writer, reader)
    }

    /// Assert neither `link` nor `accepted` caught a throttle, and neither
    /// connector counted one.
    #[cfg(feature = "tcp")]
    fn assert_never_throttled(
        links: [&Link; 2],
        connectors: [&crate::Connector; 2],
        backend: &str,
    ) {
        for link in links {
            let history = events(&link.observer().history());
            assert!(
                !history
                    .iter()
                    .any(|event| matches!(event, LinkEvent::Throttled { .. })),
                "{history:#?}"
            );
            assert!(link.routes().iter().all(|route| !route.throttled));
        }
        for connector in connectors {
            assert_eq!(connector.counters().backends[backend].throttled, 0);
        }
    }

    #[cfg(feature = "tcp")]
    fn slow_relay_scenario(seed: u64) {
        simulate(seed, || async {
            let relay = SimRelay::spawn("relay", None).expect("spawn the relay");
            switchy_network::partition(["a"], ["b"]);
            for host in ["a", "b"] {
                switchy_network::set_link_policy_symmetric(
                    host,
                    "relay",
                    LinkPolicy::reliable()
                        .with_latency(Duration::from_millis(100), Duration::from_millis(120)),
                );
            }
            let policy = RoutePolicy {
                criteria: vec![Criterion::AvoidThrottled { weight: 4.0 }],
                ..RoutePolicy::default()
            };
            let (a_secret, b_secret) = (SecretKey::generate(), SecretKey::generate());
            let a = connector(
                a_secret.clone(),
                policy.clone(),
                vec![p2p_backend(
                    sim_endpoint("a", &a_secret, Some("relay")).await,
                )],
            );
            let b = connector(
                b_secret.clone(),
                policy,
                vec![p2p_backend(
                    sim_endpoint("b", &b_secret, Some("relay")).await,
                )],
            );
            let (link, accepted) = connect(&a, &b).await;
            assert!(current(&link).route.kind.is_relayed());

            let (writer, reader) = load(&link, &accepted).await;
            switchy_async::time::sleep(Duration::from_secs(12)).await;
            // The load was measured (there was demand), and moved more than
            // a throttled relay would let through.
            let route = current(&link);
            assert!(
                route.throughput.is_some_and(|rate| rate > 400_000),
                "{route:#?}"
            );
            assert_never_throttled([&link, &accepted], [&a, &b], "p2p");
            assert_eq!(relay.stats().dropped_rate, 0);
            writer.abort();
            reader.abort();
        });
    }

    #[cfg(feature = "tcp")]
    fn idle_relay_scenario(seed: u64) {
        simulate(seed, || async {
            let (relay, a, b) = throttling_hosts().await;
            let (link, accepted) = connect(&a, &b).await;
            assert_eq!(current(&link).backend, "p2p");
            for _ in 0..15 {
                round_trip(&link, &accepted, &[3; 4096]).await;
                switchy_async::time::sleep(Duration::from_secs(1)).await;
            }
            assert_eq!(current(&link).backend, "p2p");
            assert_never_throttled([&link, &accepted], [&a, &b], "p2p");
            assert_eq!(relay.stats().dropped_rate, 0);
        });
    }

    /// Run `scenario` in a simulation seeded with each of `seeds` (each a
    /// fresh network, clock and random streams, so packet timings, keys and
    /// task order differ), and fail naming every seed it failed on.
    #[cfg(feature = "tcp")]
    fn on_every_seed(seeds: std::ops::Range<u64>, scenario: fn(u64)) {
        let mut failed = vec![];
        for seed in seeds {
            if let Err(panic) = std::panic::catch_unwind(|| scenario(seed)) {
                let message = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|x| (*x).to_string()))
                    .unwrap_or_default();
                failed.push((seed, message));
            }
        }
        assert!(
            failed.is_empty(),
            "failed on seeds {:?}; the first: {}",
            failed.iter().map(|(seed, _)| seed).collect::<Vec<_>>(),
            failed.first().map_or("", |(_, message)| message.as_str())
        );
    }

    #[cfg(feature = "tcp")]
    fn throttled_relay_scenario(seed: u64) {
        simulate(seed, || async {
            let (_relay, a, b) = throttling_hosts().await;
            let (link, accepted) = connect(&a, &b).await;
            assert_eq!(current(&link).backend, "p2p");
            switchy_network::set_link_policy_symmetric("a-tcp", "b-tcp", LinkPolicy::reliable());
            until("tcp stands by", Duration::from_secs(20), || {
                link.routes().len() == 2
            })
            .await;
            let p2p_route = current(&link).id;

            // Load the relayed route until the relay's limit shows.
            let (writer, reader) = load(&link, &accepted).await;

            let throttled = until_event(&link, "the relayed route is caught", |event| {
                matches!(event, LinkEvent::Throttled { .. })
            })
            .await;
            let LinkEvent::Throttled { route, evidence } = throttled else {
                unreachable!();
            };
            assert_eq!(route, p2p_route);
            assert!(is_plateau(&evidence), "{evidence:?}");
            assert_eq!(evidence.strikes, 1);

            let switched = until_event(&link, "the link leaves the relay", |event| {
                matches!(event, LinkEvent::Switched { .. })
            })
            .await;
            let LinkEvent::Switched { from, to, reason } = switched else {
                unreachable!();
            };
            assert_eq!(reason, SwitchReason::Throttled);
            assert_eq!(from.map(|route| route.id), Some(p2p_route));
            assert_eq!(to.backend, "tcp");
            let decision = link
                .observer()
                .history()
                .into_iter()
                .find_map(|record| match record.event {
                    LinkEvent::Decided { decision }
                        if decision.outcome
                            == (DecisionOutcome::Switch {
                                reason: SwitchReason::Throttled,
                            }) =>
                    {
                        Some(decision)
                    }
                    _ => None,
                })
                .expect("the switch's decision");
            assert_eq!(avoid_throttled(&decision, "p2p"), (true, Some((4.0, 0.0))));
            assert_eq!(avoid_throttled(&decision, "tcp"), (false, Some((4.0, 1.0))));
            assert_eq!(decision.current, Some(p2p_route));

            let report = link.report();
            let relayed = report
                .routes
                .iter()
                .find(|route| route.route.id == p2p_route)
                .expect("the relayed route drains");
            assert!(relayed.throttle.is_some(), "{relayed:#?}");
            let counters = a.counters();
            assert_eq!(counters.backends["p2p"].throttled, 1);
            assert_eq!(counters.switches[&SwitchReason::Throttled], 1);
            writer.abort();
            reader.abort();
        });
    }

    /// The first switch `link` recorded with `reason` after `after` (a
    /// sequence number), with the sequence number it was recorded at.
    #[cfg(feature = "tcp")]
    fn switch_after(link: &Link, after: u64, reason: &SwitchReason) -> Option<(u64, LinkEvent)> {
        link.observer().history().into_iter().find_map(|record| {
            (record.seq > after
                && matches!(&record.event, LinkEvent::Switched { reason: r, .. } if r == reason))
            .then_some((record.seq, record.event))
        })
    }

    /// One link over p2p (simulated, relayed at first) and tcp, told
    /// through its connector's and its own events and reports: each
    /// backend's dial, the relay caught throttling, the decision to leave
    /// it with each criterion's score, the switch to tcp, the hole punch
    /// that takes p2p direct, and the switch back once the throttle's hold
    /// runs out; then the counters that sum it up.
    #[cfg(feature = "tcp")]
    #[test_log::test]
    fn a_link_tells_the_whole_story_of_a_throttled_relay_and_a_hole_punch() {
        whole_story(44);
    }

    #[cfg(feature = "tcp")]
    #[allow(clippy::too_many_lines)] // One story, told in order.
    fn whole_story(rng_seed: u64) {
        simulate(rng_seed, || async {
            let (_relay, a, b) = throttling_hosts().await;
            let (link, accepted) = connect(&a, &b).await;
            assert_eq!(current(&link).backend, "p2p");
            assert!(current(&link).route.kind.is_relayed());
            let p2p_route = current(&link).id;
            switchy_network::set_link_policy_symmetric("a-tcp", "b-tcp", LinkPolicy::reliable());
            until("tcp stands by", Duration::from_secs(20), || {
                link.routes().len() == 2
            })
            .await;

            // Each backend's dial, under the connect (or redial) it was part of.
            let history = events(&a.observer().history());
            for backend in ["p2p", "tcp"] {
                let (attempt, hints) = history
                    .iter()
                    .find_map(|event| match event {
                        ConnectorEvent::DialStarted {
                            attempt,
                            backend: dialed,
                            hints,
                        } if dialed == backend => Some((*attempt, hints.clone())),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("{backend} dialed: {history:#?}"));
                assert!(!hints.is_empty(), "{backend} was given hints");
                assert!(
                    history.iter().any(|event| matches!(
                        event,
                        ConnectorEvent::DialConnected { attempt: a, backend: dialed, .. }
                            if *a == attempt && dialed == backend
                    )),
                    "{backend} connected under attempt {attempt}: {history:#?}"
                );
                assert!(
                    history.iter().any(|event| matches!(
                        event,
                        ConnectorEvent::ConnectFinished { attempt: a, link: Some(id), error: None, .. }
                            if *a == attempt && *id == link.stable_id()
                    )),
                    "attempt {attempt} joined the link: {history:#?}"
                );
            }

            // Load the relayed route until the relay's limit shows.
            let (mut send, _recv) = link.open_bi().await.expect("open");
            let writer = switchy_async::task::spawn(async move {
                use switchy_async::io::AsyncWriteExt as _;
                let chunk = vec![7; 16 * 1024];
                while send.write_all(&chunk).await.is_ok() {}
            });
            let (_peer_send, mut peer_recv) = accepted.accept_bi().await.expect("accept");
            let reader = switchy_async::task::spawn(async move {
                use switchy_async::io::AsyncReadExt as _;
                let mut buffer = vec![0; 64 * 1024];
                while peer_recv.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
            });

            let LinkEvent::Throttled { route, evidence } =
                until_event(&link, "the relayed route is caught", |event| {
                    matches!(event, LinkEvent::Throttled { .. })
                })
                .await
            else {
                unreachable!();
            };
            assert_eq!(route, p2p_route);
            assert!(is_plateau(&evidence), "{evidence:?}");

            let mut away = None;
            until("the link leaves the relay", Duration::from_secs(60), || {
                away = switch_after(&link, 0, &SwitchReason::Throttled);
                away.is_some()
            })
            .await;
            let Some((away_seq, LinkEvent::Switched { from, to, .. })) = away else {
                unreachable!();
            };
            assert_eq!(from.map(|route| route.id), Some(p2p_route));
            assert_eq!(to.backend, "tcp");
            writer.abort();
            reader.abort();
            // New streams go over tcp now.
            round_trip(&link, &accepted, &[9; 4000]).await;
            let decision = link
                .observer()
                .history()
                .into_iter()
                .rev()
                .filter(|record| record.seq < away_seq)
                .find_map(|record| match record.event {
                    LinkEvent::Decided { decision } => Some(decision),
                    _ => None,
                })
                .expect("the switch's decision");
            assert_eq!(
                decision.outcome,
                DecisionOutcome::Switch {
                    reason: SwitchReason::Throttled
                }
            );
            assert_eq!(decision.current, Some(p2p_route));
            assert_eq!(decision.best, Some(to.id));
            for candidate in &decision.candidates {
                let criteria: Vec<&str> = candidate
                    .breakdown
                    .iter()
                    .map(|part| part.criterion.as_str())
                    .collect();
                assert_eq!(criteria, ["avoid_throttled", "prefer"], "{candidate:?}");
            }
            assert_eq!(avoid_throttled(&decision, "p2p"), (true, Some((4.0, 0.0))));
            assert_eq!(avoid_throttled(&decision, "tcp"), (false, Some((4.0, 1.0))));

            // The partition heals: p2p punches through to a direct path, and
            // the link hears it from its route's connection.
            switchy_network::heal();
            let LinkEvent::Path { route, event } =
                until_event(&link, "the hole punch reaches the link", |event| {
                    matches!(
                        event,
                        LinkEvent::Path {
                            event: ConnectionEvent::PathSelected { from: Some(from), to, .. },
                            ..
                        } if from.kind.is_relayed() && to.kind == RouteKind::Direct
                    )
                })
                .await
            else {
                unreachable!();
            };
            assert_eq!(route, p2p_route);
            let ConnectionEvent::PathSelected { after, .. } = event else {
                unreachable!();
            };
            assert!(after > Duration::ZERO, "{after:?}");

            // The link left the relayed route to drain and redialed p2p,
            // which now reaches the peer directly: a new route, better than
            // tcp by the policy's preference.
            let mut back = None;
            until("the link returns to p2p", Duration::from_secs(60), || {
                back = switch_after(&link, away_seq, &SwitchReason::Better);
                back.is_some()
            })
            .await;
            let Some((_, LinkEvent::Switched { from, to, .. })) = back else {
                unreachable!();
            };
            assert_eq!(from.map(|route| route.backend), Some("tcp".to_string()));
            assert_eq!(to.backend, "p2p");
            assert_eq!(to.route.kind, RouteKind::Direct);
            assert_ne!(to.id, p2p_route);
            // And the relayed route's throttle hold runs out in time.
            until_event(
                &link,
                "the throttle's hold runs out",
                |event| matches!(event, LinkEvent::Unthrottled { route, .. } if *route == p2p_route),
            )
            .await;

            // The reports say the same.
            let report = link.report();
            let direct = report
                .routes
                .iter()
                .find(|route| route.route.id == to.id)
                .expect("the direct p2p route");
            assert!(direct.route.current);
            assert_eq!(direct.route.route.kind, RouteKind::Direct);
            assert_eq!(direct.security, Security::Native { description: None });
            assert!(
                direct.path_history.iter().any(|record| matches!(
                    &record.event,
                    ConnectionEvent::PathSelected { to, .. } if to.kind == RouteKind::Direct
                )),
                "{:#?}",
                direct.path_history
            );
            assert_eq!(report.switches[&SwitchReason::Throttled], 1);
            assert!(report.switches[&SwitchReason::Better] >= 1);
            assert_eq!(
                report
                    .decision
                    .as_ref()
                    .and_then(|decision| decision.current),
                Some(to.id)
            );
            assert!(report.traffic.bytes_sent > 0, "{report:#?}");

            let counters = a.counters();
            assert_eq!(counters.connects_failed, 0, "{counters:#?}");
            assert_eq!(counters.links_opened, 1, "{counters:#?}");
            assert_eq!(counters.switches[&SwitchReason::Throttled], 1);
            for name in ["p2p", "tcp"] {
                let backend = &counters.backends[name];
                assert!(backend.dials >= 1, "{name}: {counters:#?}");
                assert!(backend.dials_connected >= 1, "{name}: {counters:#?}");
                assert!(backend.bytes_sent > 0, "{name}: {counters:#?}");
            }
            let p2p = &counters.backends["p2p"];
            assert_eq!(p2p.throttled, 1, "{counters:#?}");
            assert_eq!(p2p.went_direct, 1, "{counters:#?}");
            assert_eq!(p2p.routes.get("relayed"), Some(&1), "{counters:#?}");
            assert_eq!(p2p.routes.get("direct"), Some(&1), "{counters:#?}");
            assert_eq!(counters.backends["tcp"].throttled, 0);
        });
    }

    /// `connector`'s report of its one `link` over tcp and p2p, after 4000
    /// bytes each way.
    #[cfg(feature = "tcp")]
    fn check_report(connector: &crate::Connector, link: &Link) {
        let report = connector.report();
        assert_eq!(report.id, connector.id());
        assert_eq!(report.links.len(), 1);
        let link_report = &report.links[0];
        assert_eq!(link_report.id, link.stable_id());
        let security: BTreeMap<String, Security> = link_report
            .routes
            .iter()
            .map(|route| (route.route.backend.clone(), route.security.clone()))
            .collect();
        assert!(
            matches!(
                &security["tcp"],
                Security::Noise { protocol, .. }
                    if protocol == crate::upgrade::NOISE_PARAMS
            ),
            "{security:?}"
        );
        assert_eq!(security["p2p"], Security::Native { description: None });
        assert_eq!(link_report.traffic.bytes_sent, 4000);
        assert_eq!(link_report.traffic.bytes_received, 4000);
        let tcp = link_report
            .routes
            .iter()
            .find(|route| route.route.backend == "tcp")
            .expect("the tcp route");
        // The multiplexer's own details, and its path's.
        for name in [
            "stream_window",
            "frames_sent",
            "pings_sent",
            "keepalive_interval",
        ] {
            assert!(tcp.details.contains_key(name), "{name}: {:?}", tcp.details);
        }
        assert!(tcp.route.route.details.contains_key("remote"));
        assert!(matches!(
            tcp.path_history.first().map(|record| &record.event),
            Some(ConnectionEvent::PathOpened { .. })
        ));
        // The tcp backend's own events reach the connector's observer, not
        // its report's history (they are in the backend's).
        let tcp_backend = report
            .backends
            .iter()
            .find(|backend| backend.name == "tcp")
            .expect("the tcp backend");
        assert!(matches!(
            tcp_backend.history.first().map(|record| &record.event),
            Some(EndpointEvent::Bound { .. })
        ));
        assert!(connector.observer().history().iter().any(|record| matches!(
            &record.event,
            ConnectorEvent::Backend { backend, event: EndpointEvent::Bound { .. } }
                if backend == "tcp"
        )));
        assert!(
            !report
                .history
                .iter()
                .any(|record| matches!(record.event, ConnectorEvent::Backend { .. }))
        );
    }

    /// Every dial in `connector`'s history joins its backend's own record of
    /// it exactly: the backend's dial events tagged with the connector's
    /// attempt, the connection the backend made being the route's, and each
    /// dialed route of `link` naming its attempt.
    #[cfg(feature = "tcp")]
    fn check_dials_join(connector: &crate::Connector, link: &Link) {
        let report = connector.report();
        let own = events(&report.history);
        let link_report = &report.links[0];
        assert_eq!(link_report.id, link.stable_id());
        for backend in &report.backends {
            let name = backend.name.as_str();
            let theirs = events(&backend.history);
            let started: Vec<u64> = own
                .iter()
                .filter_map(|event| match event {
                    ConnectorEvent::DialStarted {
                        attempt, backend, ..
                    } if backend == name => Some(*attempt),
                    _ => None,
                })
                .collect();
            assert!(!started.is_empty(), "{name}: {own:#?}");
            let tagged: Vec<u64> = theirs
                .iter()
                .filter_map(|event| match event {
                    EndpointEvent::DialStarted { tag, .. } => {
                        Some(tag.expect("a connector's dial is tagged"))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(tagged, started, "{name}: {theirs:#?}");
            let connected: Vec<u64> = own
                .iter()
                .filter_map(|event| match event {
                    ConnectorEvent::DialConnected {
                        attempt, backend, ..
                    } if backend == name => Some(*attempt),
                    _ => None,
                })
                .collect();
            let succeeded: Vec<u64> = theirs
                .iter()
                .filter_map(|event| match event {
                    EndpointEvent::DialSucceeded { tag, .. } => *tag,
                    _ => None,
                })
                .collect();
            assert_eq!(succeeded, connected, "{name}: {theirs:#?}");
            let route = link_report
                .routes
                .iter()
                .find(|route| route.route.backend == name)
                .expect("a route per backend");
            let attempt = route.attempt.expect("a dialed route names its attempt");
            assert!(connected.contains(&attempt), "{name}: {route:#?}");
        }
    }

    /// `report` as JSON, with its fields, tags and counts, and back.
    #[cfg(all(feature = "tcp", feature = "serde"))]
    fn check_json(report: &crate::ConnectorReport) {
        let json = serde_json::to_value(report).expect("serializes");
        for field in [
            "id",
            "addr",
            "started_at",
            "backends",
            "links",
            "counters",
            "history",
        ] {
            assert!(json.get(field).is_some(), "{field}");
        }
        let route = &json["links"][0]["routes"][0];
        assert!(route["security"]["kind"].is_string(), "{route}");
        assert!(route["traffic"]["bytes_sent"].is_u64(), "{route}");
        assert!(route["attempt"].is_u64(), "{route}");
        assert_eq!(json["links"][0]["traffic"]["bytes_sent"], 4000);
        assert_eq!(json["counters"]["connects"], 1);
        assert!(
            json["history"].as_array().is_some_and(|history| history
                .iter()
                .any(|record| record["event"]["type"] == "dial_connected")),
            "{}",
            json["history"]
        );
        let back: crate::ConnectorReport = serde_json::from_value(json).expect("deserializes");
        assert_eq!(&back, report);
    }

    #[cfg(feature = "tcp")]
    #[test_log::test]
    fn reports_show_how_each_route_is_secured_and_what_went_over_it() {
        simulate(43, || async {
            let (a_secret, b_secret) = (SecretKey::generate(), SecretKey::generate());
            let a = connector(
                a_secret.clone(),
                RoutePolicy::default(),
                vec![
                    crate::cross_backend_tests::tcp::NodeTcp::bind("a-tcp").await,
                    p2p_backend(sim_endpoint("a", &a_secret, None).await),
                ],
            );
            let b = connector(
                b_secret.clone(),
                RoutePolicy::default(),
                vec![
                    crate::cross_backend_tests::tcp::NodeTcp::bind("b-tcp").await,
                    p2p_backend(sim_endpoint("b", &b_secret, None).await),
                ],
            );
            let (link, accepted) = connect(&a, &b).await;
            until("both routes join", Duration::from_secs(20), || {
                link.routes().len() == 2 && accepted.routes().len() == 2
            })
            .await;
            round_trip(&link, &accepted, &[5; 4000]).await;

            check_report(&a, &link);
            check_report(&b, &accepted);
            check_dials_join(&a, &link);
            assert!(
                b.report().links[0]
                    .routes
                    .iter()
                    .all(|route| route.attempt.is_none()),
                "accepted routes were dialed by no attempt of this side"
            );
            let dialed = events(&a.report().backends[0].history);
            assert!(
                dialed
                    .iter()
                    .any(|event| matches!(event, EndpointEvent::DialSucceeded { .. })),
                "{dialed:#?}"
            );
            let accepted_events = events(&b.report().backends[0].history);
            assert!(
                accepted_events
                    .iter()
                    .any(|event| matches!(event, EndpointEvent::IncomingStarted { .. })),
                "{accepted_events:#?}"
            );

            #[cfg(feature = "serde")]
            check_json(&a.report());

            // A pipe whose upgrade fails is recorded by the acceptor.
            let tcp_addr = a.addr();
            let raw = crate::cross_backend_tests::tcp::NodeTcp::bind("c-tcp").await;
            let _ = raw
                .dial(
                    &tcp_addr,
                    b"x",
                    &TransportLimits::default(),
                    &crate::DialContext::new(),
                )
                .await
                .expect("a pipe");
            until(
                "the failed upgrade is recorded",
                Duration::from_secs(20),
                || a.counters().backends["tcp"].inbound_failed == 1,
            )
            .await;
            a.close().await;
            assert!(a.observer().is_closed());
            assert!(events(&a.observer().history()).iter().any(|event| matches!(
                event,
                ConnectorEvent::Backend { backend, event: EndpointEvent::Closed } if backend == "tcp"
            )));
        });
    }
}
