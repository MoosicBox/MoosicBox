//! Links over the in-memory backend of [`crate::test_backend`], on the
//! simulator's clock.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use switchy_async::io::{AsyncReadExt, AsyncWriteExt};
use switchy_async::task::spawn;
use switchy_async::time::{Instant, sleep, timeout};
use switchy_p2p::{CloseReason, RouteKind, SecretKey};

use switchy_p2p::TransportLimits;

use crate::backend::{Backend, Channel};
use crate::link::{
    Connector, ConnectorConfig, Link, LinkEvent, MAX_PENDING_LINKS, RECONNECT_WINDOW,
    REDIAL_INTERVAL, ROUTE_RETIRED, link_protocol,
};
use crate::policy::{Criterion, RoutePolicy};
use crate::test_backend::{Clock, FakeBackend, FakeNet, RouteSpec};

pub const PROTOCOL: &[u8] = b"test/1";

pub struct Host {
    pub connector: Connector,
    backends: BTreeMap<String, Arc<FakeBackend>>,
}

impl Host {
    pub fn new(
        net: &Arc<FakeNet>,
        name: &str,
        backends: &[(&str, RouteSpec)],
        policy: RoutePolicy,
    ) -> Self {
        Self::with_secret(net, name, SecretKey::generate(), backends, policy)
    }

    /// A host with identity `secret`; it takes the place of an earlier one
    /// of its `name` on the backends it has.
    fn with_secret(
        net: &Arc<FakeNet>,
        name: &str,
        secret: SecretKey,
        backends: &[(&str, RouteSpec)],
        policy: RoutePolicy,
    ) -> Self {
        let fakes: BTreeMap<String, Arc<FakeBackend>> = backends
            .iter()
            .map(|(backend, spec)| {
                (
                    (*backend).to_string(),
                    FakeBackend::new(net, backend, name, secret.public(), spec.clone()),
                )
            })
            .collect();
        let connector = Connector::new(
            ConnectorConfig {
                secret,
                protocols: vec![PROTOCOL.to_vec()],
                policy,
            },
            fakes
                .values()
                .map(|backend| backend.clone() as Arc<dyn Backend>)
                .collect(),
        );
        Self {
            connector,
            backends: fakes,
        }
    }

    pub fn backend(&self, name: &str) -> &Arc<FakeBackend> {
        &self.backends[name]
    }
}

/// Two hosts with the same backends; `dialer_delays` slows the dialer's.
pub fn pair(
    backends: &[(&str, RouteSpec)],
    policy: &RoutePolicy,
    dialer_delays: &[(&str, u64)],
) -> (Host, Host) {
    let net = FakeNet::new();
    let a = Host::new(&net, "a", backends, policy.clone());
    let b = Host::new(&net, "b", backends, policy.clone());
    for (backend, delay) in dialer_delays {
        a.backend(backend).set_delay(Duration::from_millis(*delay));
    }
    (a, b)
}

pub async fn connect(a: &Host, b: &Host) -> (Link, Link) {
    let link = a
        .connector
        .connect(&b.connector.addr(), PROTOCOL)
        .await
        .expect("connect");
    let accepted = timeout(Duration::from_secs(5), b.connector.accept())
        .await
        .expect("accept in time")
        .expect("a link");
    (link, accepted)
}

/// Open a stream on `from`, send `message`, and read it back echoed by `to`.
pub async fn round_trip(from: &Link, to: &Link, message: &[u8]) {
    let (mut send, mut recv) = from.open_bi().await.expect("open");
    send.write_all(message).await.expect("write");
    send.finish().expect("finish");
    let (mut peer_send, mut peer_recv) = timeout(Duration::from_secs(5), to.accept_bi())
        .await
        .expect("accept in time")
        .expect("accept");
    let mut received = Vec::new();
    peer_recv
        .read_to_end(&mut received)
        .await
        .expect("peer read");
    assert_eq!(received, message);
    peer_send.write_all(&received).await.expect("echo");
    peer_send.finish().expect("finish echo");
    let mut echoed = Vec::new();
    recv.read_to_end(&mut echoed).await.expect("read echo");
    assert_eq!(echoed, message);
}

/// The next event on `link` within `within`.
async fn event_within(link: &Link, within: Duration) -> Option<LinkEvent> {
    timeout(within, link.next_event())
        .await
        .ok()
        .and_then(Result::ok)
}

/// The next switch on `link` within `within`, skipping other events.
async fn switch_within(link: &Link, within: Duration) -> Option<(Option<String>, String)> {
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if let LinkEvent::Switched { from, to, .. } = event_within(link, left).await? {
            return Some((from.map(|route| route.backend), to.backend));
        }
    }
}

/// Wait until `check` holds, polling each 50ms, for at most `within`.
pub async fn until(within: Duration, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + within;
    while !check() {
        assert!(
            Instant::now() < deadline,
            "condition not met within {within:?}"
        );
        sleep(Duration::from_millis(50)).await;
    }
}

fn current_backend(link: &Link) -> Option<String> {
    link.routes()
        .into_iter()
        .find(|route| route.current)
        .map(|route| route.backend)
}

fn latency_only() -> RoutePolicy {
    RoutePolicy {
        criteria: vec![Criterion::Latency { weight: 1.0 }],
        ..RoutePolicy::default()
    }
}

#[test_log::test(switchy_async::test)]
async fn connect_and_round_trip_both_ways() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let (link, accepted) = connect(&a, &b).await;
    assert_eq!(link.peer(), b.connector.id());
    assert_eq!(accepted.peer(), a.connector.id());
    assert_eq!(accepted.protocol(), PROTOCOL);
    round_trip(&link, &accepted, b"hello").await;
    round_trip(&accepted, &link, b"and back").await;
    assert_eq!(link.routes().len(), 1);
    assert!(link.routes()[0].current);
}

#[test_log::test(switchy_async::test)]
async fn connecting_with_no_reachable_backend_fails() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    a.backend("direct").set_fail_dials(true);
    let error = a
        .connector
        .connect(&b.connector.addr(), PROTOCOL)
        .await
        .expect_err("no route");
    assert!(error.message.contains("unreachable"), "{error}");

    let error = a
        .connector
        .connect(&b.connector.addr(), b"other/1")
        .await
        .expect_err("dials fail first");
    assert!(error.message.contains("unreachable"), "{error}");
    a.backend("direct").set_fail_dials(false);
    let error = a
        .connector
        .connect(&b.connector.addr(), b"other/1")
        .await
        .expect_err("unknown protocol");
    assert!(error.is_no_application_protocol(), "{error:?}");
}

#[test_log::test(switchy_async::test)]
async fn the_acceptor_gets_one_link_for_two_channels() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[
            ("relay", RouteSpec::relayed(30)),
            ("direct", RouteSpec::direct(20)),
        ],
        &RoutePolicy::default(),
        &[("direct", 100)],
    );
    let (link, accepted) = connect(&a, &b).await;
    until(Duration::from_secs(5), || {
        link.routes().len() == 2 && accepted.routes().len() == 2
    })
    .await;
    assert!(
        timeout(Duration::from_secs(5), b.connector.accept())
            .await
            .is_err(),
        "the second channel joined the link instead of making a new one"
    );
    round_trip(&link, &accepted, b"still one link").await;
}

#[test_log::test(switchy_async::test)]
async fn a_better_route_takes_over_after_settling() {
    let _clock = Clock::drive();
    let policy = RoutePolicy::default();
    let (a, b) = pair(
        &[
            ("relay", RouteSpec::relayed(20)),
            ("direct", RouteSpec::direct(20)),
        ],
        &policy,
        &[("direct", 500)],
    );
    let start = Instant::now();
    let (link, accepted) = connect(&a, &b).await;
    assert_eq!(current_backend(&link).as_deref(), Some("relay"));
    until(Duration::from_secs(2), || link.routes().len() == 2).await;

    // Better from about 0.5s, so not before it has been better for `settle`.
    assert!(
        switch_within(&link, policy.settle).await.is_none(),
        "switched before settling"
    );
    let switched = switch_within(&link, Duration::from_secs(5))
        .await
        .expect("a switch");
    assert_eq!(switched, (Some("relay".to_string()), "direct".to_string()));
    assert!(start.elapsed() >= policy.settle);
    assert_eq!(current_backend(&link).as_deref(), Some("direct"));
    let switched = switch_within(&accepted, Duration::from_secs(2))
        .await
        .expect("the acceptor follows");
    assert_eq!(switched.1, "direct");

    // Nothing was open on the relay, so it drains and closes at once.
    until(Duration::from_secs(5), || {
        a.backend("relay").live_routes().is_empty()
    })
    .await;
    round_trip(&link, &accepted, b"over direct").await;
    assert_eq!(
        a.backend("direct").routes()[0].opened(0),
        2,
        "the control stream and ours"
    );
}

#[test_log::test(switchy_async::test)]
async fn short_blips_do_not_cause_a_switch() {
    let _clock = Clock::drive();
    let policy = latency_only();
    let (a, b) = pair(
        &[
            ("one", RouteSpec::direct(50)),
            ("two", RouteSpec::direct(50)),
        ],
        &policy,
        &[("two", 100)],
    );
    let (link, _accepted) = connect(&a, &b).await;
    assert_eq!(current_backend(&link).as_deref(), Some("one"));
    until(Duration::from_secs(2), || link.routes().len() == 2).await;
    let two = a.backend("two").routes()[0].clone();

    for _ in 0..3 {
        two.set_rtt(Duration::from_millis(10));
        sleep(policy.settle / 2).await;
        two.set_rtt(Duration::from_millis(50));
        sleep(policy.settle).await;
    }
    assert!(
        switch_within(&link, Duration::ZERO).await.is_none(),
        "a blip shorter than settle switched routes"
    );

    two.set_rtt(Duration::from_millis(10));
    let switched = switch_within(&link, policy.settle + policy.interval * 3)
        .await
        .expect("a lasting improvement switches");
    assert_eq!(switched.1, "two");
}

#[test_log::test(switchy_async::test)]
async fn an_open_stream_finishes_on_its_route_across_a_switch() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[
            ("relay", RouteSpec::relayed(20)),
            ("direct", RouteSpec::direct(20)),
        ],
        &RoutePolicy::default(),
        &[("direct", 500)],
    );
    let (link, accepted) = connect(&a, &b).await;
    let (route, mut send, mut recv) = link.open_bi_routed().await.unwrap();
    send.write_all(b"before").await.unwrap();
    let (peer_route, mut peer_send, mut peer_recv) = accepted.accept_bi_routed().await.unwrap();
    assert_eq!(route, peer_route, "both sides name the route alike");
    let mut buffer = [0; 6];
    peer_recv.read_exact(&mut buffer).await.unwrap();
    assert_eq!(&buffer, b"before");

    let switched = switch_within(&link, Duration::from_secs(10))
        .await
        .expect("a switch");
    assert_eq!(switched.1, "direct");
    // Consumers with long-lived streams learn which route to leave.
    match event_within(&link, Duration::from_secs(1)).await {
        Some(LinkEvent::RouteDraining { route: draining }) => {
            assert_eq!(draining.id, route);
            assert_eq!(draining.backend, "relay");
            assert!(draining.draining);
        }
        other => panic!("expected the relay to drain, got {other:?}"),
    }
    let peer_draining = loop {
        match event_within(&accepted, Duration::from_secs(5)).await {
            Some(LinkEvent::RouteDraining { route }) => break route,
            Some(_) => {}
            None => panic!("the acceptor saw no route draining"),
        }
    };
    assert_eq!(peer_draining.id, route);
    sleep(Duration::from_secs(2)).await;
    let relay = a.backend("relay").routes()[0].clone();
    assert!(
        !relay.is_closed(),
        "the relay drains while a stream is open"
    );
    let draining: Vec<_> = link
        .routes()
        .into_iter()
        .filter(|route| route.draining)
        .collect();
    assert_eq!(draining.len(), 1);
    assert_eq!(draining[0].backend, "relay");

    // The old stream still works both ways, on the relay.
    send.write_all(b"after!").await.unwrap();
    peer_recv.read_exact(&mut buffer).await.unwrap();
    assert_eq!(&buffer, b"after!");
    peer_send.write_all(b"reply!").await.unwrap();
    recv.read_exact(&mut buffer).await.unwrap();
    assert_eq!(&buffer, b"reply!");

    // New streams take the direct route.
    round_trip(&link, &accepted, b"new").await;
    assert_eq!(
        relay.opened(0),
        2,
        "only the control stream and the old one"
    );

    send.finish().unwrap();
    peer_send.finish().unwrap();
    drop((send, recv, peer_send, peer_recv));
    match event_within(&link, Duration::from_secs(5))
        .await
        .expect("the relay closes")
    {
        LinkEvent::RouteClosed { route, .. } => assert_eq!(route.backend, "relay"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(relay.is_closed());
    round_trip(&link, &accepted, b"after drain").await;
}

#[test_log::test(switchy_async::test)]
async fn a_throttled_route_is_abandoned() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[
            ("fast", RouteSpec::direct(20)),
            ("spare", RouteSpec::direct(30)),
        ],
        &RoutePolicy::default(),
        &[("spare", 100)],
    );
    let (link, accepted) = connect(&a, &b).await;
    assert_eq!(current_backend(&link).as_deref(), Some("fast"));
    until(Duration::from_secs(2), || link.routes().len() == 2).await;
    sleep(Duration::from_secs(5)).await;
    assert!(
        switch_within(&link, Duration::ZERO).await.is_none(),
        "no reason to switch yet"
    );

    // The current route gets rate limited while queueing delay builds.
    let fast = a.backend("fast").routes()[0].clone();
    fast.set_cap(Some(100_000));
    fast.set_rtt(Duration::from_millis(120));
    let (mut send, _recv) = link.open_bi().await.unwrap();
    let writer = spawn(async move {
        let chunk = vec![7; 16 * 1024];
        while send.write_all(&chunk).await.is_ok() {}
    });
    let (_peer_send, mut peer_recv) = accepted.accept_bi().await.unwrap();
    let reader = spawn(async move {
        let mut buffer = vec![0; 64 * 1024];
        while peer_recv.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
    });

    let switched = switch_within(&link, Duration::from_secs(15))
        .await
        .expect("leaves the throttled route");
    assert_eq!(switched, (Some("fast".to_string()), "spare".to_string()));
    let fast_report = link
        .routes()
        .into_iter()
        .find(|route| route.backend == "fast")
        .expect("still draining its stream");
    assert!(fast_report.throttled);
    assert!(
        fast_report
            .throughput
            .is_some_and(|throughput| (80_000..=120_000).contains(&throughput)),
        "{fast_report:?}"
    );
    writer.abort();
    reader.abort();
}

#[test_log::test(switchy_async::test)]
async fn losing_the_current_route_fails_over_at_once() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[
            ("one", RouteSpec::direct(20)),
            ("two", RouteSpec::relayed(40)),
        ],
        &RoutePolicy::default(),
        &[("two", 100)],
    );
    let (link, accepted) = connect(&a, &b).await;
    until(Duration::from_secs(2), || {
        link.routes().len() == 2 && accepted.routes().len() == 2
    })
    .await;
    a.backend("one").routes()[0].fail();

    let LinkEvent::RouteClosed { route, reason } = event_within(&link, Duration::from_millis(100))
        .await
        .expect("route closed")
    else {
        panic!("expected the route to close first");
    };
    assert_eq!(route.backend, "one");
    assert_eq!(reason, CloseReason::TimedOut);
    let switched = switch_within(&link, Duration::from_millis(100))
        .await
        .expect("fails over without settling");
    assert_eq!(switched, (Some("one".to_string()), "two".to_string()));
    round_trip(&link, &accepted, b"via two").await;
    round_trip(&accepted, &link, b"and back via two").await;
}

#[test_log::test(switchy_async::test)]
async fn a_lost_link_redials() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("one", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let (link, accepted) = connect(&a, &b).await;
    a.backend("one").routes()[0].fail();
    let switched = switch_within(&link, Duration::from_secs(5))
        .await
        .expect("a new route");
    assert_eq!(switched, (None, "one".to_string()));
    assert_eq!(a.backend("one").live_routes().len(), 1);
    round_trip(&link, &accepted, b"back").await;
}

#[test_log::test(switchy_async::test)]
async fn the_link_closes_when_nothing_comes_back() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("one", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let (link, accepted) = connect(&a, &b).await;
    a.backend("one").set_fail_dials(true);
    let start = Instant::now();
    a.backend("one").routes()[0].fail();

    let reason = timeout(RECONNECT_WINDOW * 2, link.closed())
        .await
        .expect("closes in bounded time");
    assert_eq!(reason, CloseReason::TimedOut);
    assert!(start.elapsed() >= RECONNECT_WINDOW);
    let mut events = Vec::new();
    while let Ok(event) = link.next_event().await {
        events.push(event);
    }
    assert!(
        matches!(events.first(), Some(LinkEvent::RouteClosed { .. })),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(LinkEvent::Closed { .. })),
        "{events:?}"
    );
    assert!(link.open_bi().await.is_err());
    timeout(RECONNECT_WINDOW * 2, accepted.closed())
        .await
        .expect("the acceptor gives up too");
}

/// A peer that was restarted does not have the link any more: the link closes
/// when the first redial hears so, not after the reconnect window, and what
/// waits on it can dial a new one.
#[test_log::test(switchy_async::test)]
async fn a_link_the_restarted_peer_does_not_have_closes_at_once() {
    let _clock = Clock::drive();
    let net = FakeNet::new();
    let backends = [("one", RouteSpec::direct(20))];
    let policy = RoutePolicy::default();
    let secret = SecretKey::generate();
    let a = Host::new(&net, "a", &backends, policy.clone());
    let b = Host::with_secret(&net, "b", secret.clone(), &backends, policy.clone());
    let (link, _accepted) = connect(&a, &b).await;

    let restarted = Host::with_secret(&net, "b", secret, &backends, policy);
    a.backend("one").routes()[0].fail();
    let waiting = timeout(Duration::from_secs(2), link.open_bi())
        .await
        .expect("a stream does not wait for a link that is gone");
    assert!(waiting.is_err());
    assert_eq!(
        timeout(Duration::from_secs(1), link.closed())
            .await
            .expect("closes at once"),
        CloseReason::TimedOut
    );

    let (link, accepted) = connect(&a, &restarted).await;
    round_trip(&link, &accepted, b"a new link").await;
}

/// The close reason alone says it too (a QUIC close discards an answer that did
/// not arrive, and older acceptors close at once), but no other reason does: a
/// peer that is busy may take the link back later.
#[test_log::test(switchy_async::test)]
async fn a_close_tells_an_unknown_link_from_a_passing_refusal() {
    let _clock = Clock::drive();
    for (reason, gone) in [(&b"link refused"[..], true), (b"busy", false)] {
        let net = FakeNet::new();
        let spec = RouteSpec::direct(20);
        let backends = [("one", spec.clone())];
        let policy = RoutePolicy::default();
        let secret = SecretKey::generate();
        let a = Host::new(&net, "a", &backends, policy.clone());
        let b = Host::with_secret(&net, "b", secret.clone(), &backends, policy);
        let (link, _accepted) = connect(&a, &b).await;

        let refusing = FakeBackend::new(&net, "one", "b", secret.public(), spec);
        refusing
            .set_protocols(&[link_protocol(PROTOCOL)])
            .expect("set the protocols");
        let refuse = spawn(async move {
            while let Some(Channel::Session(session)) = refusing.accept().await {
                session.close(ROUTE_RETIRED, reason);
            }
        });
        a.backend("one").routes()[0].fail();
        let closed = timeout(RECONNECT_WINDOW / 2, link.closed()).await.is_ok();
        assert_eq!(closed, gone, "{}", String::from_utf8_lossy(reason));
        assert!(a.backend("one").routes().len() > 1, "it was never asked");
        refuse.abort();
    }
}

/// The same answer leaves a link alone that still has a route (it came from
/// another process with the peer's identity, say).
#[test_log::test(switchy_async::test)]
async fn a_link_with_a_route_outlives_an_answer_that_it_is_unknown() {
    let _clock = Clock::drive();
    let net = FakeNet::new();
    let (one, two) = (
        ("one", RouteSpec::direct(20)),
        ("two", RouteSpec::direct(40)),
    );
    let policy = RoutePolicy::default();
    let secret = SecretKey::generate();
    let a = Host::new(&net, "a", &[one.clone(), two.clone()], policy.clone());
    let b = Host::with_secret(
        &net,
        "b",
        secret.clone(),
        &[one, two.clone()],
        policy.clone(),
    );
    let (link, accepted) = connect(&a, &b).await;
    sleep(Duration::from_secs(2)).await;
    assert_eq!(a.backend("two").live_routes().len(), 1);

    let other = Host::with_secret(&net, "b", secret, &[two], policy);
    let dialed = a.backend("two").routes().len();
    a.backend("two").routes()[0].fail();
    sleep(REDIAL_INTERVAL * 3).await;
    assert!(
        a.backend("two").routes().len() > dialed,
        "the other process was never asked"
    );
    assert!(link.close_reason().is_none());
    round_trip(&link, &accepted, b"still there").await;
    drop(other);
}

/// Only the link's own peer can say that it is gone: another host answering
/// at its address cannot.
#[test_log::test(switchy_async::test)]
async fn another_host_cannot_say_that_a_link_is_gone() {
    let _clock = Clock::drive();
    let net = FakeNet::new();
    let backends = [("one", RouteSpec::direct(20))];
    let policy = RoutePolicy::default();
    let a = Host::new(&net, "a", &backends, policy.clone());
    let b = Host::new(&net, "b", &backends, policy.clone());
    let (link, _accepted) = connect(&a, &b).await;

    let _other = Host::new(&net, "b", &backends, policy);
    a.backend("one").routes()[0].fail();
    assert!(
        timeout(RECONNECT_WINDOW / 2, link.closed()).await.is_err(),
        "another host's answer closed the link"
    );
    assert!(a.backend("one").routes().len() > 1, "it was never asked");
}

#[test_log::test(switchy_async::test)]
async fn closing_a_link_closes_the_peer_side() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("one", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let (link, accepted) = connect(&a, &b).await;
    link.close(7, b"bye");
    let reason = timeout(Duration::from_secs(1), accepted.closed())
        .await
        .expect("closes at once");
    assert_eq!(
        reason,
        CloseReason::ApplicationClosed {
            code: 7,
            reason: b"bye".to_vec()
        }
    );
    assert_eq!(link.closed().await, CloseReason::LocallyClosed);
}

#[test_log::test(switchy_async::test)]
async fn prefer_outranks_direct_when_weighted_so() {
    let _clock = Clock::drive();
    let policy = RoutePolicy {
        criteria: vec![
            Criterion::Prefer {
                order: vec!["tunnel".to_string()],
                weight: 2.0,
            },
            Criterion::Direct { weight: 1.0 },
        ],
        ..RoutePolicy::default()
    };
    let tunnel = RouteSpec {
        kind: RouteKind::Relayed {
            relay: "https://tunnel.test".to_string(),
        },
        ..RouteSpec::direct(20)
    };
    let (a, b) = pair(
        &[("direct", RouteSpec::direct(20)), ("tunnel", tunnel)],
        &policy,
        &[("tunnel", 100)],
    );
    let (link, _accepted) = connect(&a, &b).await;
    assert_eq!(current_backend(&link).as_deref(), Some("direct"));
    let switched = switch_within(&link, Duration::from_secs(10))
        .await
        .expect("a switch");
    assert_eq!(switched.1, "tunnel");

    // And with Direct weighted above Prefer, the direct route stays.
    let policy = RoutePolicy {
        criteria: vec![
            Criterion::Prefer {
                order: vec!["tunnel".to_string()],
                weight: 1.0,
            },
            Criterion::Direct { weight: 2.0 },
        ],
        ..RoutePolicy::default()
    };
    let tunnel = RouteSpec {
        kind: RouteKind::Relayed {
            relay: "https://tunnel.test".to_string(),
        },
        ..RouteSpec::direct(20)
    };
    let (a, b) = pair(
        &[("direct", RouteSpec::direct(20)), ("tunnel", tunnel)],
        &policy,
        &[("tunnel", 100)],
    );
    let (link, _accepted) = connect(&a, &b).await;
    assert!(
        switch_within(&link, Duration::from_secs(10))
            .await
            .is_none()
    );
    assert_eq!(current_backend(&link).as_deref(), Some("direct"));
}

#[test_log::test(switchy_async::test)]
async fn datagrams_go_on_the_current_route() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[
            ("one", RouteSpec::direct(20)),
            ("two", RouteSpec::relayed(40)),
        ],
        &RoutePolicy::default(),
        &[("two", 100)],
    );
    let (link, accepted) = connect(&a, &b).await;
    until(Duration::from_secs(2), || {
        link.routes().len() == 2 && accepted.routes().len() == 2
    })
    .await;
    assert_eq!(link.max_datagram_size(), Some(1200));
    link.send_datagram(b"one".to_vec()).unwrap();
    assert_eq!(accepted.read_datagram().await.unwrap(), b"one");
    let one = a.backend("one").routes()[0].clone();
    let two = a.backend("two").routes()[0].clone();
    assert_eq!((one.datagrams_sent(0), two.datagrams_sent(0)), (1, 0));

    one.fail();
    switch_within(&link, Duration::from_secs(1))
        .await
        .expect("failover");
    link.send_datagram(b"two".to_vec()).unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), accepted.read_datagram())
            .await
            .unwrap()
            .unwrap(),
        b"two"
    );
    assert_eq!(two.datagrams_sent(0), 1);

    // The acceptor answers on its current route (it followed the failover).
    accepted.send_datagram(b"back".to_vec()).unwrap();
    let back = link.read_datagram().await;
    assert_eq!(
        back,
        Ok(b"back".to_vec()),
        "{:?} {:?}",
        link.routes(),
        accepted.routes()
    );
    assert_eq!(two.datagrams_sent(1), 1);
}

#[test_log::test(switchy_async::test)]
async fn the_connector_reports_every_backend_and_closes_everything() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[
            ("one", RouteSpec::direct(20)),
            ("two", RouteSpec::relayed(40)),
        ],
        &RoutePolicy::default(),
        &[],
    );
    assert_eq!(a.connector.addr().hints.len(), 2);
    let (link, accepted) = connect(&a, &b).await;
    a.connector.close().await;
    assert_eq!(link.closed().await, CloseReason::LocallyClosed);
    timeout(Duration::from_secs(1), accepted.closed())
        .await
        .expect("the peer sees the close");
    assert!(a.connector.accept().await.is_none());
}

#[test_log::test(switchy_async::test)]
async fn links_report_their_ids_and_why_they_closed() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let (first, _accepted) = connect(&a, &b).await;
    let (second, _accepted_second) = connect(&a, &b).await;
    assert_ne!(first.stable_id(), second.stable_id());
    assert_eq!(first.stable_id(), first.clone().stable_id());
    assert_eq!(first.close_reason(), None);
    first.close(9, b"bye");
    assert_eq!(first.close_reason(), Some(CloseReason::LocallyClosed));
    assert_eq!(second.close_reason(), None);
}

#[test_log::test(switchy_async::test)]
async fn links_use_their_own_protocol_names_and_raw_ones_pass_through() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let (link, accepted) = connect(&a, &b).await;
    assert_eq!(link.protocol(), PROTOCOL);
    assert_eq!(accepted.protocol(), PROTOCOL);
    // A peer without links dialing the bare protocol is refused, as by an
    // endpoint that does not speak it, so it can fall back.
    let backend = a.backend("direct");
    let bare = backend
        .dial(
            &b.connector.addr(),
            PROTOCOL,
            &TransportLimits::default(),
            &crate::DialContext::new(),
        )
        .await
        .unwrap_err();
    assert!(bare.is_no_application_protocol(), "{bare}");

    // A raw protocol is handed over as it is.
    b.connector.set_raw_protocols(vec![b"raw/1".to_vec()]);
    let Channel::Session(raw) = backend
        .dial(
            &b.connector.addr(),
            b"raw/1",
            &TransportLimits::default(),
            &crate::DialContext::new(),
        )
        .await
        .unwrap()
    else {
        panic!("a fake backend dials sessions");
    };
    let accepted_raw = timeout(Duration::from_secs(5), b.connector.accept_raw())
        .await
        .expect("a raw session in time")
        .expect("a raw session");
    assert_eq!(accepted_raw.protocol(), b"raw/1");
    assert_eq!(accepted_raw.peer(), a.connector.id());
    drop(raw);

    // Protocols change at runtime: a link for a protocol no longer accepted
    // fails, one newly accepted works.
    b.connector.set_protocols(vec![b"test/2".to_vec()]);
    assert_eq!(b.connector.protocols(), vec![b"test/2".to_vec()]);
    let refused = a
        .connector
        .connect(&b.connector.addr(), PROTOCOL)
        .await
        .unwrap_err();
    assert!(refused.is_no_application_protocol(), "{refused}");
    let link = a
        .connector
        .connect(&b.connector.addr(), b"test/2")
        .await
        .expect("a link for the new protocol");
    assert_eq!(link.protocol(), b"test/2");
}

#[test_log::test(switchy_async::test)]
async fn new_links_beyond_the_backlog_are_refused_as_busy() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let mut links = Vec::new();
    for _ in 0..MAX_PENDING_LINKS {
        links.push(
            a.connector
                .connect(&b.connector.addr(), PROTOCOL)
                .await
                .expect("a link within the backlog"),
        );
    }
    assert_eq!(links.len(), MAX_PENDING_LINKS);
    let busy = a
        .connector
        .connect(&b.connector.addr(), PROTOCOL)
        .await
        .unwrap_err();
    assert!(busy.to_string().contains("too many"), "{busy}");
    // The acceptor recorded why.
    until(Duration::from_secs(1), || {
        b.connector.observer().history().iter().any(|record| {
            matches!(
                &record.event,
                crate::ConnectorEvent::InboundFailed { reason, .. } if reason.starts_with("busy")
            )
        })
    })
    .await;
    // Taking one makes room.
    let _taken = b.connector.accept().await.expect("a waiting link");
    a.connector
        .connect(&b.connector.addr(), PROTOCOL)
        .await
        .expect("a link once there is room");
}
