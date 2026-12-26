use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use pretty_assertions::assert_eq;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_network::{Instant, LinkPolicy};

use super::*;
use crate::conformance::{self, Harness, PROTOCOL};
use crate::{CloseReason, EndpointConfig, RouteKind, SecretKey};

/// What `observer` still holds, without numbers and times.
fn events<E: Clone + Send + 'static>(observer: &Observer<E>) -> Vec<E> {
    observer
        .history()
        .into_iter()
        .map(|observed| observed.event)
        .collect()
}

/// The paths a connection recorded selecting: (from, to, after).
fn selections(connection: &SimConnection) -> Vec<(Option<RouteKind>, RouteKind, Duration)> {
    events(&connection.observer())
        .into_iter()
        .filter_map(|event| match event {
            ConnectionEvent::PathSelected { from, to, after } => {
                Some((from.map(|x| x.kind), to.kind, after))
            }
            _ => None,
        })
        .collect()
}

/// The kinds of the paths a connection recorded opening.
fn opened(connection: &SimConnection) -> Vec<RouteKind> {
    events(&connection.observer())
        .into_iter()
        .filter_map(|event| match event {
            ConnectionEvent::PathOpened { path } => Some(path.kind),
            _ => None,
        })
        .collect()
}

fn config(node: &str) -> SimEndpointConfig {
    SimEndpointConfig::new(
        node,
        EndpointConfig::new(SecretKey::generate()).with_protocols(vec![PROTOCOL.to_vec()]),
    )
}

/// Two endpoints on nodes "a" and "b" that reach each other directly.
#[derive(Default)]
struct DirectPair;

#[async_trait]
impl Harness for DirectPair {
    type Endpoint = SimEndpoint;

    async fn pair(&self) -> (SimEndpoint, SimEndpoint) {
        let a = SimEndpoint::bind(config("a").with_datagrams(true)).unwrap();
        let b = SimEndpoint::bind(config("b")).unwrap();
        b.set_protocols(vec![]).unwrap();
        (a, b)
    }
}

/// Two endpoints partitioned from each other, both registered with a relay
/// (with some latency and loss on every link).
#[derive(Default)]
struct RelayedPair {
    relay: Mutex<Option<SimRelay>>,
}

#[async_trait]
impl Harness for RelayedPair {
    type Endpoint = SimEndpoint;

    async fn pair(&self) -> (SimEndpoint, SimEndpoint) {
        switchy_network::set_default_policy(
            LinkPolicy::reliable()
                .with_latency(Duration::from_millis(2), Duration::from_millis(10))
                .with_loss(0.01),
        );
        // An earlier pair's relay leaves its port to this one's.
        let earlier = self.relay.lock().unwrap().take();
        drop(earlier);
        *self.relay.lock().unwrap() = Some(SimRelay::spawn("relay", None).unwrap());
        switchy_network::partition(["a"], ["b"]);
        let a = SimEndpoint::bind(config("a").with_relay("relay")).unwrap();
        let b = SimEndpoint::bind(config("b").with_relay("relay")).unwrap();
        a.online().await;
        b.online().await;
        (a, b)
    }
}

/// A lossy, duplicating, reordering network.
#[derive(Default)]
struct LossyPair;

#[async_trait]
impl Harness for LossyPair {
    type Endpoint = SimEndpoint;

    async fn pair(&self) -> (SimEndpoint, SimEndpoint) {
        switchy_network::set_default_policy(lossy());
        DirectPair.pair().await
    }
}

fn lossy() -> LinkPolicy {
    LinkPolicy::reliable()
        .with_latency(Duration::from_millis(1), Duration::from_millis(30))
        .with_loss(0.05)
        .with_duplicate(0.05)
        .with_reorder(true)
}

macro_rules! conformance_tests {
    ($module:ident, $harness:ty, [$($test:ident),* $(,)?]) => {
        mod $module {
            use super::*;

            $(
                #[test_log::test]
                fn $test() {
                    simulate(11, || async {
                        conformance::$test(&<$harness>::default()).await;
                    });
                }
            )*
        }
    };
}

conformance_tests!(
    direct,
    DirectPair,
    [
        connect_and_accept,
        wrong_protocol_is_refused,
        wrong_peer_id_is_refused,
        bidirectional_round_trip,
        large_transfer,
        many_concurrent_streams,
        reset_and_stop_codes,
        stopped_outlives_its_stream,
        close_reaches_the_peer,
        endpoint_close_ends_accept,
        routes_are_reported,
        datagrams,
        dial_and_accept_are_observable,
        refused_protocol_is_observable,
        close_is_observable,
        routes_are_observable,
        history_outlives_the_connection,
        subscribe_and_replay,
        abandoned_dial_and_accept_are_observable,
        refusal_reason_is_observable,
        dial_tags_are_observable,
    ]
);

conformance_tests!(
    relayed,
    RelayedPair,
    [
        connect_and_accept,
        wrong_protocol_is_refused,
        wrong_peer_id_is_refused,
        bidirectional_round_trip,
        large_transfer,
        many_concurrent_streams,
        reset_and_stop_codes,
        stopped_outlives_its_stream,
        close_reaches_the_peer,
        endpoint_close_ends_accept,
        routes_are_reported,
        datagrams,
        dial_and_accept_are_observable,
        refused_protocol_is_observable,
        close_is_observable,
        routes_are_observable,
        history_outlives_the_connection,
        subscribe_and_replay,
        abandoned_dial_and_accept_are_observable,
        refusal_reason_is_observable,
        dial_tags_are_observable,
    ]
);

conformance_tests!(
    lossy_network,
    LossyPair,
    [
        connect_and_accept,
        wrong_protocol_is_refused,
        bidirectional_round_trip,
        large_transfer,
        many_concurrent_streams,
        reset_and_stop_codes,
        stopped_outlives_its_stream,
        close_reaches_the_peer,
        routes_are_reported,
        datagrams,
        dial_and_accept_are_observable,
        refused_protocol_is_observable,
        close_is_observable,
        routes_are_observable,
        history_outlives_the_connection,
        subscribe_and_replay,
        abandoned_dial_and_accept_are_observable,
        refusal_reason_is_observable,
        dial_tags_are_observable,
    ]
);

#[test_log::test]
fn the_whole_suite_runs_in_one_simulation() {
    simulate(3, || async {
        conformance::run_all(&DirectPair).await;
    });
}

fn selected(connection: &SimConnection) -> RouteKind {
    connection
        .routes()
        .into_iter()
        .find(|route| route.selected)
        .expect("a selected route")
        .kind
}

/// The `i`th byte of a transfer.
fn byte(i: usize) -> u8 {
    u8::try_from(i % 251).unwrap_or_default()
}

/// Send `size` bytes from `from` to `to` on a new stream, returning how
/// long it took (simulated) once `to` read them all.
async fn transfer(from: &SimConnection, to: &SimConnection, size: usize) -> Duration {
    let start = Instant::now();
    let (mut send, _recv) = from.open_bi().await.unwrap();
    let writer = switchy_async::task::spawn(async move {
        let data: Vec<u8> = (0..size).map(byte).collect();
        send.write_all(&data).await.unwrap();
        send.finish().unwrap();
        send.stopped().await.unwrap();
    });
    let (_send, mut recv) = to.accept_bi().await.unwrap();
    let mut received = vec![];
    recv.read_to_end(&mut received).await.unwrap();
    assert_eq!(received.len(), size);
    assert!(
        received.iter().enumerate().all(|(i, x)| *x == byte(i)),
        "corrupted transfer"
    );
    writer.await.unwrap();
    start.elapsed()
}

#[test_log::test]
fn a_lossy_link_still_delivers_everything() {
    simulate(5, || async {
        switchy_network::set_default_policy(
            LinkPolicy::reliable()
                .with_latency(Duration::from_millis(5), Duration::from_millis(20))
                .with_loss(0.1)
                .with_duplicate(0.05)
                .with_reorder(true),
        );
        let (_a, _b, dialed, accepted) = conformance::connected(&DirectPair).await;
        transfer(&dialed, &accepted, 1024 * 1024).await;
        transfer(&accepted, &dialed, 1024 * 1024).await;
        let stats = switchy_network::stats();
        assert!(stats.dropped_loss > 0, "{stats:?}");
        let lost: u64 = dialed
            .routes()
            .iter()
            .chain(accepted.routes().iter())
            .filter_map(|route| route.stats.and_then(|x| x.lost))
            .sum();
        assert!(lost > 0, "nothing was retransmitted");
    });
}

#[test_log::test]
fn a_partition_stalls_a_transfer_until_it_heals() {
    simulate(6, || async {
        let (_a, _b, dialed, accepted) = conformance::connected(&DirectPair).await;
        let (mut send, _recv) = dialed.open_bi().await.unwrap();
        send.write_all(b"before").await.unwrap();
        let (_send, mut recv) = accepted.accept_bi().await.unwrap();
        let mut buf = [0; 6];
        recv.read_exact(&mut buf).await.unwrap();

        switchy_network::partition(["a"], ["b"]);
        send.write_all(b"during").await.unwrap();
        let read = switchy_async::task::spawn(async move {
            let mut buf = [0; 6];
            recv.read_exact(&mut buf).await.map(|_| buf)
        });
        switchy_async::time::sleep(Duration::from_secs(3)).await;
        assert!(!read.is_finished(), "data crossed a partition");
        assert_eq!(dialed.close_reason(), None);

        switchy_network::heal();
        let start = Instant::now();
        assert_eq!(&read.await.unwrap().unwrap(), b"during");
        assert!(start.elapsed() <= Duration::from_secs(3), "slow recovery");
        assert_eq!(dialed.close_reason(), None);
        assert_eq!(accepted.close_reason(), None);
    });
}

#[test_log::test]
fn a_silent_peer_times_out() {
    simulate(7, || async {
        let a = SimEndpoint::bind(config("a")).unwrap();
        let b = SimEndpoint::bind(config("b")).unwrap();
        let acceptor = b.clone();
        let accept = switchy_async::task::spawn(async move {
            acceptor.accept().await.unwrap().accept().await.unwrap()
        });
        let limits = TransportLimits {
            max_idle_timeout: Some(Duration::from_secs(2)),
            ..TransportLimits::default()
        };
        let dialed = a.connect(&b.addr(), PROTOCOL, &limits).await.unwrap();
        let accepted = accept.await.unwrap();
        switchy_network::partition(["a"], ["b"]);
        let start = Instant::now();
        assert_eq!(dialed.closed().await, CloseReason::TimedOut);
        assert_eq!(accepted.closed().await, CloseReason::TimedOut);
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_secs(1) && elapsed <= Duration::from_secs(3),
            "timed out after {elapsed:?}"
        );
    });
}

async fn relayed_endpoints(rate_limit: Option<u64>) -> (SimRelay, SimEndpoint, SimEndpoint) {
    let relay = SimRelay::spawn("relay", rate_limit).unwrap();
    let a = SimEndpoint::bind(config("a").with_relay("relay")).unwrap();
    let b = SimEndpoint::bind(config("b").with_relay("relay")).unwrap();
    a.online().await;
    b.online().await;
    assert!(b.status().relays[0].connected);
    (relay, a, b)
}

async fn connect(a: &SimEndpoint, b: &SimEndpoint) -> (SimConnection, SimConnection) {
    let acceptor = b.clone();
    let accept = switchy_async::task::spawn(async move {
        acceptor.accept().await.unwrap().accept().await.unwrap()
    });
    let dialed = a
        .connect(&b.addr(), PROTOCOL, &TransportLimits::default())
        .await
        .unwrap();
    (dialed, accept.await.unwrap())
}

#[test_log::test]
fn a_partitioned_direct_route_falls_back_to_the_relay() {
    simulate(8, || async {
        let (relay, a, b) = relayed_endpoints(None).await;
        switchy_network::partition(["a"], ["b"]);
        let (dialed, accepted) = connect(&a, &b).await;
        let relayed = RouteKind::Relayed { relay: relay.url() };
        assert_eq!(selected(&dialed), relayed);
        assert_eq!(selected(&accepted), relayed);
        transfer(&dialed, &accepted, 256 * 1024).await;
        assert!(relay.stats().forwarded_bytes > 256 * 1024);
    });
}

#[test_log::test]
fn a_relayed_connection_upgrades_to_direct_after_the_partition_heals() {
    simulate(9, || async {
        let (relay, a, b) = relayed_endpoints(None).await;
        switchy_network::partition(["a"], ["b"]);
        let (dialed, accepted) = connect(&a, &b).await;
        assert!(selected(&dialed).is_relayed());

        switchy_network::heal();
        switchy_async::time::sleep(PROBE_INTERVAL * 3).await;
        assert_eq!(selected(&dialed), RouteKind::Direct);
        assert_eq!(selected(&accepted), RouteKind::Direct);
        let forwarded = relay.stats().forwarded_bytes;
        transfer(&dialed, &accepted, 256 * 1024).await;
        assert!(
            relay.stats().forwarded_bytes < forwarded + 16 * 1024,
            "the transfer went through the relay"
        );
        let routes = dialed.routes();
        assert_eq!(routes.len(), 2, "{routes:?}");
        assert_eq!(routes.iter().filter(|x| x.selected).count(), 1);
    });
}

#[test_log::test]
fn a_direct_connection_moves_to_the_relay_when_partitioned_mid_transfer() {
    simulate(10, || async {
        let (_relay, a, b) = relayed_endpoints(None).await;
        let (dialed, accepted) = connect(&a, &b).await;
        switchy_async::time::sleep(PROBE_INTERVAL * 3).await;
        assert_eq!(selected(&dialed), RouteKind::Direct);

        let from = dialed.clone();
        let to = accepted.clone();
        let transfer =
            switchy_async::task::spawn(async move { transfer(&from, &to, 2 * 1024 * 1024).await });
        switchy_async::time::sleep(Duration::from_millis(5)).await;
        switchy_network::partition(["a"], ["b"]);
        transfer.await.unwrap();
        assert!(selected(&dialed).is_relayed());
        assert!(selected(&accepted).is_relayed());
        assert_eq!(dialed.close_reason(), None);
    });
}

/// The throttled relay's rate, in bytes per second.
const RATE: u64 = 100_000;
/// The bytes a throttled transfer sends.
const SIZE: usize = 500_000;

#[test_log::test]
fn a_throttled_relay_caps_throughput() {
    let unthrottled = simulate(12, || async {
        let (_relay, a, b) = relayed_endpoints(None).await;
        switchy_network::partition(["a"], ["b"]);
        let (dialed, accepted) = connect(&a, &b).await;
        transfer(&dialed, &accepted, SIZE).await
    });
    let throttled = simulate(12, || async {
        let (relay, a, b) = relayed_endpoints(Some(RATE)).await;
        switchy_network::partition(["a"], ["b"]);
        let (dialed, accepted) = connect(&a, &b).await;
        let elapsed = transfer(&dialed, &accepted, SIZE).await;
        log::info!("throttled relay: {:?}", relay.stats());
        elapsed
    });
    log::info!("unthrottled {unthrottled:?}, throttled {throttled:?}");
    #[allow(clippy::cast_precision_loss)] // small numbers
    let floor = Duration::from_secs_f64(SIZE as f64 / RATE as f64 * 0.95);
    assert!(throttled >= floor, "{throttled:?} beat the rate limit");
    assert!(
        throttled <= floor * 4,
        "{throttled:?}: the throttled transfer barely progressed"
    );
    assert!(
        unthrottled * 4 < throttled,
        "{unthrottled:?} vs {throttled:?}"
    );
}

/// A sender loading a throttled relay past its limit queues behind it: its
/// round trip rises by the queue's delay, its excess is dropped, and its
/// peer's traffic the other way (limited on its own, as a real relay limits
/// each client) still goes through at once. On every seed.
#[test_log::test]
fn a_throttled_relay_queues_each_senders_excess_on_its_own() {
    for seed in 0..8 {
        simulate(seed, || async move {
            let (relay, a, b) = relayed_endpoints(Some(RATE)).await;
            switchy_network::partition(["a"], ["b"]);
            let (dialed, accepted) = connect(&a, &b).await;
            let rtt = |connection: &SimConnection| {
                connection
                    .routes()
                    .into_iter()
                    .find(|route| route.selected)
                    .and_then(|route| route.rtt)
                    .expect("an rtt")
            };
            transfer(&dialed, &accepted, 1024).await;
            let unloaded = rtt(&dialed);

            let (from, to) = (dialed.clone(), accepted.clone());
            let bulk = switchy_async::task::spawn(async move {
                transfer(&from, &to, 4 * SIZE).await;
            });
            switchy_async::time::sleep(Duration::from_secs(3)).await;
            let loaded = rtt(&dialed);
            assert!(
                loaded >= unloaded * 4 && loaded >= Duration::from_millis(100),
                "seed {seed}: {unloaded:?} unloaded, {loaded:?} loaded"
            );
            // The other way, a small transfer is not starved by the bulk
            // one's queue.
            let elapsed = transfer(&accepted, &dialed, 16 * 1024).await;
            assert!(
                elapsed < Duration::from_secs(2),
                "seed {seed}: the reverse transfer took {elapsed:?}"
            );
            bulk.abort();
            assert_eq!(dialed.close_reason(), None, "seed {seed}");
            assert!(relay.stats().dropped_rate > 0, "seed {seed}");
        });
    }
}

#[test_log::test]
fn a_node_crash_closes_its_connections() {
    simulate(13, || async {
        let (a, b, dialed, accepted) = conformance::connected(&DirectPair).await;
        switchy_network::node_down("b");
        assert_eq!(dialed.closed().await, CloseReason::Reset);
        assert!(matches!(
            accepted.closed().await,
            CloseReason::TransportError { .. }
        ));
        switchy_async::time::sleep(Duration::from_millis(10)).await;
        assert!(b.is_closed());
        assert!(!a.is_closed());

        // Restarted, the node binds a new endpoint and is reachable again.
        switchy_network::node_up("b");
        let b = SimEndpoint::bind(config("b")).unwrap();
        let (dialed, accepted) = connect(&a, &b).await;
        transfer(&dialed, &accepted, 1024).await;
    });
}

#[test_log::test]
fn refusing_an_incoming_connection_fails_the_dial() {
    simulate(14, || async {
        let a = SimEndpoint::bind(config("a")).unwrap();
        let b = SimEndpoint::bind(config("b")).unwrap();
        let acceptor = b.clone();
        let refuse = switchy_async::task::spawn(async move {
            let incoming = acceptor.accept().await.unwrap();
            assert!(matches!(incoming.remote(), IncomingAddr::Direct(_)));
            incoming.refuse();
        });
        let error = a
            .connect(&b.addr(), PROTOCOL, &TransportLimits::default())
            .await
            .unwrap_err();
        assert_eq!(
            error.closed,
            Some(CloseReason::ConnectionClosed {
                code: conn::CONNECTION_REFUSED,
                reason: b"refused".to_vec()
            })
        );
        refuse.await.unwrap();
    });
}

#[test_log::test]
fn a_stream_limit_holds_extra_opens_until_streams_finish() {
    simulate(15, || async {
        let a = SimEndpoint::bind(config("a")).unwrap();
        let mut b_config = config("b");
        b_config.endpoint.limits.max_concurrent_bidi_streams = Some(2);
        let b = SimEndpoint::bind(b_config).unwrap();
        let (dialed, accepted) = connect(&a, &b).await;
        // The accepting side reports the credit it grants.
        assert_eq!(accepted.incoming_stream_limit(), Some(2));
        let (mut first, _r1) = dialed.open_bi().await.unwrap();
        let (_second, _r2) = dialed.open_bi().await.unwrap();
        let third = {
            let dialed = dialed.clone();
            switchy_async::task::spawn(async move { dialed.open_bi().await.map(|_| ()) })
        };
        switchy_async::time::sleep(Duration::from_millis(100)).await;
        assert!(!third.is_finished(), "opened past the peer's stream limit");

        first.write_all(b"x").await.unwrap();
        first.finish().unwrap();
        let (mut send, mut recv) = accepted.accept_bi().await.unwrap();
        let mut data = vec![];
        recv.read_to_end(&mut data).await.unwrap();
        send.finish().unwrap();
        drop((send, recv));
        third.await.unwrap().unwrap();
    });
}

/// What a scenario observed, for comparing runs.
fn scenario_trace(seed: u64) -> Vec<String> {
    simulate(seed, || async {
        switchy_network::set_default_policy(lossy());
        let (relay, a, b) = relayed_endpoints(Some(400_000)).await;
        let mut trace = vec![];
        let start = Instant::now();
        switchy_network::partition(["a"], ["b"]);
        let (dialed, accepted) = connect(&a, &b).await;
        trace.push(format!(
            "{:?} connected over {:?}",
            start.elapsed(),
            selected(&dialed)
        ));
        let elapsed = transfer(&dialed, &accepted, 200_000).await;
        trace.push(format!("relayed transfer took {elapsed:?}"));
        switchy_network::heal();
        switchy_async::time::sleep(PROBE_INTERVAL * 3).await;
        trace.push(format!("after heal: {:?}", selected(&dialed)));
        let elapsed = transfer(&accepted, &dialed, 200_000).await;
        trace.push(format!("direct transfer took {elapsed:?}"));
        trace.push(format!("{:?}", dialed.routes()));
        trace.push(format!("{:?}", accepted.routes()));
        trace.push(format!("{:?}", relay.stats()));
        trace.push(format!("{:?}", switchy_network::stats()));
        trace
    })
}

#[test_log::test]
fn the_same_seed_replays_the_same_run() {
    let first = scenario_trace(21);
    assert_eq!(first, scenario_trace(21));
    assert_ne!(first, scenario_trace(22));
}

#[test_log::test]
fn an_endpoint_records_its_relay_coming_and_going() {
    simulate(30, || async {
        let relay = SimRelay::spawn("relay", None).unwrap();
        let a = SimEndpoint::bind(config("a").with_relay("relay")).unwrap();
        a.online().await;
        let url = relay.url();
        let history = events(&a.observer());
        assert_eq!(
            history[0],
            EndpointEvent::Bound {
                addrs: vec!["0.0.0.0:4433".parse().unwrap()]
            }
        );
        assert_eq!(history[1], EndpointEvent::AddrChanged { addr: a.addr() });
        assert!(
            matches!(
                &history[2],
                EndpointEvent::RelayConnected { url: connected, latency: Some(latency) }
                    if *connected == url && *latency > Duration::ZERO
            ),
            "{history:#?}"
        );
        assert_eq!(
            history[3],
            EndpointEvent::HomeRelayChanged {
                from: None,
                to: Some(url.clone())
            }
        );
        assert!(a.status().relays[0].home);
        let details = a.details();
        assert_eq!(details["node"], Detail::from("a"));
        assert_eq!(details["home_relay"], Detail::from(url.as_str()));

        switchy_network::node_down("relay");
        switchy_async::time::sleep(REGISTER_EXPIRY + Duration::from_secs(1)).await;
        let history = events(&a.observer());
        assert!(
            history.ends_with(&[
                EndpointEvent::RelayDisconnected {
                    url: url.clone(),
                    reason: Some(format!("no answer for {REGISTER_EXPIRY:?}")),
                },
                EndpointEvent::HomeRelayChanged {
                    from: Some(url.clone()),
                    to: None
                },
            ]),
            "{history:#?}"
        );
        let status = a.status();
        assert!(!status.relays[0].home && !status.relays[0].connected);

        a.close().await;
        assert_eq!(events(&a.observer()).last(), Some(&EndpointEvent::Closed));
        assert!(a.observer().is_closed());
    });
}

#[test_log::test]
fn a_refusing_relay_is_observable() {
    simulate(31, || async {
        let picky = SimRelay::spawn_with(
            "picky",
            SimRelayConfig::new().with_access(RelayAccess::Nobody {
                reason: "members only".into(),
            }),
        )
        .unwrap();
        let open = SimRelay::spawn("open", None).unwrap();
        let a = SimEndpoint::bind(config("a").with_relay("picky").with_relay("open")).unwrap();
        a.online().await;
        switchy_async::time::sleep(REGISTER_REFRESH * 2).await;

        let history = events(&a.observer());
        let refusals: Vec<_> = history
            .iter()
            .filter(|event| matches!(event, EndpointEvent::RelayRefused { .. }))
            .collect();
        assert_eq!(
            refusals,
            vec![&EndpointEvent::RelayRefused {
                url: picky.url(),
                reason: "members only".into()
            }],
            "refusals are recorded once, however often the relay repeats them"
        );
        assert!(history.contains(&EndpointEvent::HomeRelayChanged {
            from: None,
            to: Some(open.url())
        }));
        let addr = a.addr();
        assert!(
            !addr.hints.contains(&AddrHint::Relay(picky.url())),
            "{addr:?}"
        );
        assert!(
            addr.hints.contains(&AddrHint::Relay(open.url())),
            "{addr:?}"
        );
        assert!(history.contains(&EndpointEvent::AddrChanged { addr }));
        let status = a.status();
        assert_eq!(status.relays[0].refused.as_deref(), Some("members only"));
        assert!(!status.relays[0].home && !status.relays[0].connected);
        assert!(status.relays[1].home && status.relays[1].connected);
        assert!(picky.stats().refused >= 2, "{:?}", picky.stats());
        assert_eq!(picky.details()["access"], Detail::from("nobody"));
        assert_eq!(open.details()["registered"], Detail::Count(1));

        // Admitted again, the relay becomes home once more.
        picky.set_access(RelayAccess::Open);
        switchy_async::time::sleep(REGISTER_REFRESH * 2).await;
        let history = events(&a.observer());
        assert!(
            history.contains(&EndpointEvent::HomeRelayChanged {
                from: Some(open.url()),
                to: Some(picky.url())
            }),
            "{history:#?}"
        );
        assert!(a.addr().hints.contains(&AddrHint::Relay(picky.url())));
        assert_eq!(a.status().relays[0].refused, None);
    });
}

#[test_log::test]
fn a_hole_punch_is_recorded_as_a_switch_from_relayed_to_direct() {
    simulate(32, || async {
        let (relay, a, b) = relayed_endpoints(None).await;
        switchy_network::partition(["a"], ["b"]);
        let (dialed, accepted) = connect(&a, &b).await;
        let connected = Instant::now();
        switchy_async::time::sleep(Duration::from_secs(1)).await;
        let relayed = RouteKind::Relayed { relay: relay.url() };
        assert_eq!(opened(&dialed), vec![relayed.clone()]);

        switchy_network::heal();
        let healed = connected.elapsed();
        switchy_async::time::sleep(PROBE_INTERVAL * 3).await;
        for (side, connection) in [("dialer", &dialed), ("acceptor", &accepted)] {
            let selections = selections(connection);
            let [first, punched] = selections.as_slice() else {
                panic!("the {side} selected {selections:?}");
            };
            assert_eq!(first, &(None, relayed.clone(), Duration::ZERO), "{side}");
            assert_eq!(punched.0, Some(relayed.clone()), "{side}");
            assert_eq!(punched.1, RouteKind::Direct, "{side}");
            assert!(
                punched.2 >= healed && punched.2 <= connected.elapsed() + Duration::from_secs(1),
                "the {side} went direct {:?} after connecting, healed at {healed:?}",
                punched.2
            );
            assert!(opened(connection).contains(&RouteKind::Direct), "{side}");
        }
        assert_eq!(selected(&dialed), RouteKind::Direct);
    });
}

#[test_log::test]
fn a_relay_only_connection_opens_only_relayed_paths() {
    simulate(33, || async {
        let (relay, a, b) = relayed_endpoints(None).await;
        switchy_network::partition(["a"], ["b"]);
        let (dialed, accepted) = connect(&a, &b).await;
        transfer(&dialed, &accepted, 64 * 1024).await;
        switchy_async::time::sleep(PROBE_INTERVAL * 4).await;
        let relayed = RouteKind::Relayed { relay: relay.url() };
        for connection in [&dialed, &accepted] {
            assert_eq!(opened(connection), vec![relayed.clone()]);
            assert_eq!(
                selections(connection),
                vec![(None, relayed.clone(), Duration::ZERO)]
            );
        }
        let routes = dialed.routes();
        let route = routes.iter().find(|x| x.selected).unwrap();
        assert_eq!(route.details["node"], Detail::from("relay"));
        assert_eq!(route.details["alive"], Detail::Flag(true));
        assert!(route.details.contains_key("last_heard_ago"), "{route:?}");
    });
}

#[test_log::test]
fn a_silent_path_is_recorded_closed_and_left() {
    simulate(34, || async {
        let (_relay, a, b) = relayed_endpoints(None).await;
        let (dialed, _accepted) = connect(&a, &b).await;
        switchy_async::time::sleep(PROBE_INTERVAL * 3).await;
        assert_eq!(selected(&dialed), RouteKind::Direct);
        switchy_network::partition(["a"], ["b"]);
        switchy_async::time::sleep(PATH_ALIVE * 2).await;
        let history = events(&dialed.observer());
        assert!(
            history.iter().any(|event| matches!(
                event,
                ConnectionEvent::PathClosed { path, reason: Some(_) }
                    if path.kind == RouteKind::Direct
            )),
            "{history:#?}"
        );
        assert!(
            history.iter().any(|event| matches!(
                event,
                ConnectionEvent::PathSelected { from: Some(from), to, after }
                    if from.kind == RouteKind::Direct
                        && to.kind.is_relayed()
                        && *after > PROBE_INTERVAL * 3
            )),
            "{history:#?}"
        );
        assert!(selected(&dialed).is_relayed());
    });
}

#[test_log::test]
fn a_crash_is_recorded_as_a_reset_on_the_peer() {
    simulate(35, || async {
        let (a, b, dialed, accepted) = conformance::connected(&DirectPair).await;
        switchy_network::node_down("b");
        assert_eq!(dialed.closed().await, CloseReason::Reset);
        assert_eq!(
            events(&dialed.observer()).last(),
            Some(&ConnectionEvent::Closed {
                reason: CloseReason::Reset
            })
        );
        assert!(dialed.observer().is_closed());
        accepted.closed().await;
        assert!(matches!(
            events(&accepted.observer()).last(),
            Some(ConnectionEvent::Closed {
                reason: CloseReason::TransportError { .. }
            })
        ));
        switchy_async::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(events(&b.observer()).last(), Some(&EndpointEvent::Closed));
        assert!(!a.observer().is_closed());
    });
}

#[test_log::test]
fn refusing_and_ignoring_are_recorded() {
    simulate(36, || async {
        let a = SimEndpoint::bind(config("a")).unwrap();
        let b = SimEndpoint::bind(config("b")).unwrap();
        let acceptor = b.clone();
        let refuse = switchy_async::task::spawn(async move {
            acceptor.accept().await.unwrap().refuse();
            acceptor.accept().await.unwrap().ignore();
        });
        let limits = TransportLimits {
            max_idle_timeout: Some(Duration::from_secs(1)),
            ..TransportLimits::default()
        };
        a.connect(&b.addr(), PROTOCOL, &limits).await.unwrap_err();
        a.connect(&b.addr(), PROTOCOL, &limits).await.unwrap_err();
        refuse.await.unwrap();
        let reasons: Vec<_> = events(&b.observer())
            .into_iter()
            .filter_map(|event| match event {
                EndpointEvent::IncomingRefused { attempt, reason } => Some((attempt, reason)),
                _ => None,
            })
            .collect();
        assert_eq!(
            reasons,
            vec![
                (0, "refused by the application".to_owned()),
                (1, "ignored by the application".to_owned())
            ]
        );
        let failures: Vec<_> = events(&a.observer())
            .into_iter()
            .filter_map(|event| match event {
                EndpointEvent::DialFailed { attempt, error, .. } => Some((attempt, error.stage)),
                _ => None,
            })
            .collect();
        // Refused, the dial hears so; ignored, it times out.
        assert_eq!(
            failures,
            vec![
                (0, crate::ConnectStage::Handshake),
                (1, crate::ConnectStage::Dial)
            ]
        );
    });
}

#[test_log::test]
fn a_dial_without_a_route_is_recorded() {
    simulate(37, || async {
        let a = SimEndpoint::bind(config("a")).unwrap();
        let nowhere = PeerAddr::new(SecretKey::generate().public());
        a.connect(&nowhere, PROTOCOL, &TransportLimits::default())
            .await
            .unwrap_err();
        let history = events(&a.observer());
        assert!(
            matches!(
                history.as_slice(),
                [
                    EndpointEvent::Bound { .. },
                    EndpointEvent::AddrChanged { .. },
                    EndpointEvent::DialStarted { attempt: 0, .. },
                    EndpointEvent::DialFailed {
                        attempt: 0,
                        elapsed: Duration::ZERO,
                        ..
                    },
                ]
            ),
            "{history:#?}"
        );
    });
}

#[test_log::test]
fn connections_report_their_transport() {
    simulate(38, || async {
        let (_a, _b, dialed, accepted) = conformance::connected(&DirectPair).await;
        transfer(&dialed, &accepted, 256 * 1024).await;
        let details = dialed.details();
        for name in [
            "srtt",
            "rttvar",
            "rto",
            "cwnd",
            "in_flight",
            "retransmissions",
            "streams",
            "streams_opened",
            "handshake",
            "selected_path",
        ] {
            assert!(details.contains_key(name), "no {name} in {details:#?}");
        }
        assert_eq!(details["role"], Detail::from("dialer"));
        assert_eq!(details["phase"], Detail::from("established"));
        assert_eq!(details["streams_opened"], Detail::Count(1));
        assert_eq!(accepted.details()["streams_accepted"], Detail::Count(1));
        assert_eq!(accepted.details()["role"], Detail::from("acceptor"));
    });
}

/// Every event a scenario's endpoints and connections recorded, with
/// their numbers and uptimes but not their wall-clock times.
fn observed_trace(seed: u64) -> Vec<String> {
    fn lines<E: Clone + Send + std::fmt::Debug + 'static>(
        who: &str,
        observer: &Observer<E>,
    ) -> Vec<String> {
        observer
            .history()
            .iter()
            .map(|x| format!("{who} #{} +{:?} {:?}", x.seq, x.uptime, x.event))
            .collect()
    }
    simulate(seed, || async {
        switchy_network::set_default_policy(lossy());
        let (_relay, a, b) = relayed_endpoints(None).await;
        switchy_network::partition(["a"], ["b"]);
        let (dialed, accepted) = connect(&a, &b).await;
        transfer(&dialed, &accepted, 100_000).await;
        switchy_network::heal();
        switchy_async::time::sleep(PROBE_INTERVAL * 3).await;
        transfer(&accepted, &dialed, 100_000).await;
        dialed.close(3, b"done");
        accepted.closed().await;
        a.close().await;
        b.close().await;
        let mut trace = lines("a", &a.observer());
        trace.extend(lines("b", &b.observer()));
        trace.extend(lines("dialed", &dialed.observer()));
        trace.extend(lines("accepted", &accepted.observer()));
        trace
    })
}

#[test_log::test]
fn the_same_seed_records_the_same_events() {
    let first = observed_trace(41);
    assert!(
        first.iter().any(|line| line.contains("PathSelected")),
        "{first:#?}"
    );
    assert_eq!(first, observed_trace(41));
    assert_ne!(first, observed_trace(42));
}

/// Whether a connection opens from `a` to `b`, and by what kind of route.
async fn route_between(a: &SimEndpoint, b: &SimEndpoint) -> RouteKind {
    let (dialed, accepted) = connect(a, b).await;
    transfer(&dialed, &accepted, 1024).await;
    selected(&dialed)
}

#[test_log::test]
fn a_machine_has_several_endpoints_each_on_its_own_port() {
    simulate(40, || async {
        let any = "0.0.0.0:0".parse().unwrap();
        let first = SimEndpoint::bind(config("a").with_bind_addr(any)).unwrap();
        let second = SimEndpoint::bind(config("a").with_bind_addr(any)).unwrap();
        let other = SimEndpoint::bind(config("b")).unwrap();
        assert_ne!(first.addr().hints, second.addr().hints);
        let ip = switchy_network::address_of("a");
        for endpoint in [&first, &second] {
            assert_eq!(
                endpoint.addr().direct().collect::<Vec<_>>(),
                [SocketAddr::new(
                    ip.into(),
                    endpoint.status().bound[0].port()
                )]
            );
        }

        assert_eq!(route_between(&other, &first).await, RouteKind::Direct);
        assert_eq!(route_between(&other, &second).await, RouteKind::Direct);
        assert_eq!(route_between(&first, &second).await, RouteKind::Direct);
    });
}

/// A dial that reaches two endpoints of one identity connects to one of them; the
/// other giving up its half of the handshake is nothing to that connection.
#[test_log::test]
fn another_endpoint_of_the_peer_giving_up_leaves_the_connection() {
    simulate(40, || async {
        let secret = SecretKey::generate();
        let bind = || {
            let endpoint =
                EndpointConfig::new(secret.clone()).with_protocols(vec![PROTOCOL.to_vec()]);
            SimEndpoint::bind(
                SimEndpointConfig::new("b", endpoint).with_bind_addr("0.0.0.0:0".parse().unwrap()),
            )
            .unwrap()
        };
        let homes = [bind(), bind()];
        let a = SimEndpoint::bind(config("a")).unwrap();
        let mut addr = homes[0].addr();
        addr.hints.extend(homes[1].addr().hints);

        let from = a.clone();
        let dial = switchy_async::task::spawn(async move {
            from.connect(&addr, PROTOCOL, &TransportLimits::default())
                .await
                .unwrap()
        });
        // Both hear the dial, and answer it.
        let mut accepted = vec![];
        for home in &homes {
            let incoming = home.accept().await.unwrap();
            accepted.push(
                switchy_async::time::timeout(Duration::from_secs(5), incoming.accept()).await,
            );
        }
        let dialed = dial.await.unwrap();
        // One got the connection. The other gave up on it, and said so.
        let mut connected = accepted.into_iter().filter_map(|x| x.ok()?.ok());
        let served = connected.next().unwrap();
        assert!(connected.next().is_none());
        switchy_async::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(dialed.close_reason(), None);
        transfer(&dialed, &served, 1024).await;
    });
}

#[test_log::test]
fn a_port_is_free_again_once_its_endpoint_closes() {
    simulate(41, || async {
        let first = SimEndpoint::bind(config("a")).unwrap();
        assert!(matches!(
            SimEndpoint::bind(config("a")),
            Err(BindError::Socket {
                kind: io::ErrorKind::AddrInUse,
                ..
            })
        ));
        first.close().await;
        let second = SimEndpoint::bind(config("a")).unwrap();
        drop(second);
        SimEndpoint::bind(config("a")).unwrap();

        switchy_network::node_down("b");
        assert_eq!(
            SimEndpoint::bind(config("b")).unwrap_err(),
            BindError::NodeDown("b".into())
        );
    });
}

#[test_log::test]
fn a_loopback_endpoint_is_reached_on_its_machine_or_through_a_relay() {
    simulate(42, || async {
        let _relay = SimRelay::spawn("relay", None).unwrap();
        let loopback = "127.0.0.1:0".parse().unwrap();
        let local = |node| {
            SimEndpoint::bind(config(node).with_bind_addr(loopback).with_relay("relay")).unwrap()
        };
        let (a, neighbour, b) = (local("a"), local("a"), local("b"));
        for endpoint in [&a, &neighbour, &b] {
            endpoint.online().await;
        }
        assert_eq!(route_between(&a, &neighbour).await, RouteKind::Direct);
        assert_eq!(
            route_between(&a, &b).await,
            RouteKind::Relayed {
                relay: relay_url("relay")
            }
        );
    });
}

#[test_log::test]
fn an_endpoint_that_dials_no_relays_ignores_relay_hints() {
    simulate(43, || async {
        let _relay = SimRelay::spawn("relay", None).unwrap();
        let b = SimEndpoint::bind(config("b").with_relay("relay")).unwrap();
        b.online().await;
        let mut alone = config("a");
        alone.dials_relays = false;
        let a = SimEndpoint::bind(alone).unwrap();
        let hint = AddrHint::Relay(relay_url("relay"));
        assert!(!a.can_dial(&hint) && b.can_dial(&hint));
        let through_relay = PeerAddr::new(b.id()).with_hint(hint);
        let error = a
            .connect(&through_relay, PROTOCOL, &TransportLimits::default())
            .await
            .unwrap_err();
        assert_eq!(error.stage, crate::ConnectStage::Dial);
    });
}

/// The relays an endpoint's address names.
fn relays_of(endpoint: &SimEndpoint) -> Vec<String> {
    endpoint.addr().relays().map(ToOwned::to_owned).collect()
}

#[test_log::test]
fn fallback_relays_join_once_its_own_are_silent() {
    simulate(44, || async {
        let _spare = SimRelay::spawn("spare", None).unwrap();
        let a = SimEndpoint::bind(config("a").with_relay("own").with_fallback("spare")).unwrap();
        switchy_async::time::sleep(DEFAULT_FALLBACK_AFTER.saturating_sub(Duration::from_secs(1)))
            .await;
        assert_eq!(relays_of(&a), [relay_url("own")]);
        a.online().await;
        assert_eq!(a.status().relays[1].url, relay_url("spare"));
        assert!(a.status().relays[1].home);
        assert_eq!(
            events(&a.observer())
                .iter()
                .filter(|event| matches!(event, EndpointEvent::RelaysAdded { .. }))
                .collect::<Vec<_>>(),
            [&EndpointEvent::RelaysAdded {
                urls: vec![relay_url("spare")],
                reason: "fallback relays joined: no home relay connected within 30s".into(),
            }]
        );

        // Its own relay, back, is its home again.
        let _own = SimRelay::spawn("own", None).unwrap();
        switchy_async::time::sleep(REGISTER_REFRESH).await;
        assert!(a.status().relays[0].home);
    });
}

#[test_log::test]
fn a_refusing_relay_gives_way_to_the_fallback_ones_at_once() {
    simulate(45, || async {
        let nobody = RelayAccess::Nobody {
            reason: "over quota".into(),
        };
        let _own = SimRelay::spawn_with("own", SimRelayConfig::new().with_access(nobody)).unwrap();
        let _spare = SimRelay::spawn("spare", None).unwrap();
        let started = Instant::now();
        let a = SimEndpoint::bind(config("a").with_relay("own").with_fallback("spare")).unwrap();
        a.online().await;
        assert!(started.elapsed() < DEFAULT_FALLBACK_AFTER);
        assert_eq!(relays_of(&a), [relay_url("spare")]);
        let history = events(&a.observer());
        let removed = history
            .iter()
            .position(|event| matches!(event, EndpointEvent::RelaysRemoved { .. }));
        let added = history
            .iter()
            .position(|event| matches!(event, EndpointEvent::RelaysAdded { .. }));
        assert!(removed.is_some() && removed < added, "{history:#?}");
    });
}

#[test]
fn relay_urls_name_nodes() {
    assert_eq!(relay_node(&relay_url("relay")), Some("relay"));
    assert_eq!(relay_node("https://relay.example"), Some("relay.example"));
    for other in [
        "",
        "relay",
        "https://",
        "http://relay/",
        "https://relay:444/",
        "https://relay/x",
    ] {
        assert_eq!(relay_node(other), None, "{other}");
    }
}

#[test_log::test]
fn code_binds_on_the_machine_it_runs_on() {
    simulate(46, || async {
        let endpoint =
            switchy_network::in_node("a", async { SimEndpoint::bind(here()).unwrap() }).await;
        assert_eq!(endpoint.node(), "a");
        let b = SimEndpoint::bind(config("b")).unwrap();
        assert_eq!(route_between(&b, &endpoint).await, RouteKind::Direct);
    });
}

fn here() -> SimEndpointConfig {
    SimEndpointConfig::here(
        EndpointConfig::new(SecretKey::generate()).with_protocols(vec![PROTOCOL.to_vec()]),
    )
}

/// How often the timers of `endpoint` ran.
fn ticks(endpoint: &SimEndpoint) -> u64 {
    endpoint.shared().run(|state| state.ticks)
}

#[test_log::test]
fn an_idle_endpoint_runs_its_timers_only_when_one_is_due() {
    simulate(2, || async {
        let [a, b] = ["a", "b"].map(|node| SimEndpoint::bind(config(node)).unwrap());
        switchy_async::time::sleep(Duration::from_secs(1)).await;
        let idle = ticks(&a);
        switchy_async::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(ticks(&a), idle, "an endpoint without connections or relays");

        // Connected: a few for each probe of the path and its answer.
        let (_near, _far) = connect(&a, &b).await;
        switchy_async::time::sleep(Duration::from_secs(1)).await;
        let before = ticks(&a);
        switchy_async::time::sleep(Duration::from_secs(10)).await;
        let ran = ticks(&a) - before;
        assert!((20..=200).contains(&ran), "ran {ran} times in 10 seconds");
    });
}

#[test_log::test]
fn an_idle_connection_ends_as_soon_as_its_peer_crashes() {
    simulate(2, || async {
        let [a, b] = ["a", "b"].map(|node| SimEndpoint::bind(config(node)).unwrap());
        let (near, _far) = connect(&a, &b).await;
        switchy_async::time::sleep(Duration::from_millis(100)).await;
        let crashed = Instant::now();
        switchy_network::node_down("b");
        assert_eq!(near.closed().await, CloseReason::Reset);
        assert!(crashed.elapsed() <= Duration::from_millis(5));
    });
}
