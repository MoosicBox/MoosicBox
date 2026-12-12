//! Homes on the simulated network: a link has a route through each relay
//! both peers are homed on and keeps going when one relay dies, and a plain
//! dial retries once through a standby home.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::time::timeout;
use switchy_p2p::simulator::{
    RelayAccess, SimConnection, SimEndpoint, SimEndpointConfig, SimRelay, relay_node, relay_url,
    simulate,
};
use switchy_p2p::{
    AddrHint, Connection as _, Endpoint as _, EndpointConfig, Incoming as _, PeerAddr, RelayHints,
    SecretKey, TransportLimits,
};

use crate::backend::Backend;
use crate::cross_backend_tests::{PROTOCOL, connector, current, round_trip, until};
use crate::homes::{Home, Homes, RetryError};
use crate::policy::{Criterion, RoutePolicy};

/// Two homes, each on one simulated relay.
pub fn two_homes() -> Homes {
    Homes::new([
        Home::new("one", [relay_url("relay-one")]),
        Home::new("two", [relay_url("relay-two")]),
    ])
}

/// A simulated endpoint for `secret` on `node`, homed on `home`'s relays,
/// online on them.
pub async fn homed_endpoint(node: &str, secret: &SecretKey, home: &Home) -> SimEndpoint {
    let endpoint = EndpointConfig::new(secret.clone()).with_protocols(vec![PROTOCOL.to_vec()]);
    let config = home
        .relays
        .iter()
        .filter_map(|url| relay_node(url))
        .fold(SimEndpointConfig::new(node, endpoint), |config, relay| {
            config.with_relay(relay)
        });
    let endpoint = SimEndpoint::bind(config).expect("bind the simulated endpoint");
    endpoint.online().await;
    endpoint
}

/// `homes`' backends for `secret`, one endpoint per home on node
/// `{prefix}-{index}`.
async fn homed_backends(prefix: &str, secret: &SecretKey, homes: &Homes) -> Vec<Arc<dyn Backend>> {
    homes
        .bind(|index, home| {
            let (node, home) = (format!("{prefix}-{index}"), home.clone());
            async move {
                Ok::<_, std::convert::Infallible>(homed_endpoint(&node, secret, &home).await)
            }
        })
        .await
        .unwrap_or_else(|never| match never {})
        .into_iter()
        .map(|backend| Arc::new(backend) as Arc<dyn Backend>)
        .collect()
}

#[test]
fn a_home_without_relays_dials_every_relay_the_others_do_not_claim() {
    let homes = Homes::new([
        Home::new("lookup", Vec::<String>::new()),
        Home::new("own", ["https://own.example/"]),
    ]);
    assert_eq!(
        homes.hints("lookup"),
        RelayHints::Except(vec!["https://own.example/".to_owned()])
    );
    assert_eq!(
        homes.hints("own"),
        RelayHints::Only(vec!["https://own.example/".to_owned()])
    );
    assert_eq!(homes.hints("elsewhere"), RelayHints::All);
}

#[test_log::test]
fn a_homes_backend_is_named_after_it_and_dials_its_relays() {
    simulate(40, || async {
        let _relay = SimRelay::spawn("relay-two", None).expect("spawn relay two");
        let homes = two_homes();
        let endpoint = homed_endpoint("a", &SecretKey::generate(), &homes.standby()[0]).await;
        let backend = homes.backend("two", endpoint);
        assert_eq!(backend.name(), "two");
        assert_eq!(backend.relay_hints(), &homes.hints("two"));
        // Only the other home's relay: nothing this backend dials.
        let elsewhere =
            PeerAddr::new(SecretKey::generate().public()).with_relay(relay_url("relay-one"));
        assert!(!backend.can_reach(&elsewhere));
        assert!(backend.can_reach(&elsewhere.with_relay(relay_url("relay-two"))));
    });
}

#[test]
fn addresses_name_every_homes_relay_once() {
    let peer = SecretKey::generate().public();
    let addr = PeerAddr::new(peer).with_relay("https://saved.example");
    let addr = Homes::new([
        Home::new("a", ["https://saved.example/", "https://a.example"]),
        Home::new("b", ["https://a.example/", "https://b.example"]),
    ])
    .addr(addr);
    assert_eq!(
        addr.relays().collect::<Vec<_>>(),
        [
            "https://saved.example",
            "https://a.example",
            "https://b.example"
        ]
    );
}

#[test]
fn routes_are_preferred_in_home_order_once_there_are_two() {
    assert!(
        Homes::new([Home::new("only", ["https://a.example"])])
            .prefer(1.0)
            .is_none()
    );
    let Some(Criterion::Prefer { order, weight }) = two_homes().prefer(0.5) else {
        panic!("a preference");
    };
    assert_eq!(order, ["one", "two"]);
    assert!((weight - 0.5).abs() < f64::EPSILON);
}

#[test]
fn a_retry_goes_through_a_standby_relay_the_address_does_not_name() {
    let peer = SecretKey::generate().public();
    let direct = AddrHint::Direct(([127, 0, 0, 1], 1).into());
    let addr = PeerAddr::new(peer)
        .with_hint(direct.clone())
        .with_relay(relay_url("relay-one"));
    let retry = two_homes().retry(&addr).expect("a retry");
    assert_eq!(retry.home, "two");
    assert_eq!(retry.relay, relay_url("relay-two"));
    assert_eq!(
        retry.addr.hints,
        [direct, AddrHint::Relay(relay_url("relay-two"))]
    );

    // The standby's relay is the address's own: nothing else to try.
    let at_standby = PeerAddr::new(peer).with_relay(relay_url("relay-two"));
    assert_eq!(two_homes().retry(&at_standby), None);
    // Nor with a single home.
    let single = Homes::new([Home::new("one", [relay_url("relay-one")])]);
    assert_eq!(single.retry(&addr), None);
}

/// A peer homed on two relays, dialed by a peer homed on the same two: the
/// link has a route through each, and when the current route's relay dies
/// the link moves to the other and keeps carrying streams.
#[test_log::test]
fn a_link_has_a_route_per_shared_relay_and_survives_one_dying() {
    simulate(41, || async {
        let _relays = [
            SimRelay::spawn("relay-one", None).expect("spawn relay one"),
            SimRelay::spawn("relay-two", None).expect("spawn relay two"),
        ];
        // The peers reach each other through the relays only.
        switchy_network::partition(["a-0", "a-1"], ["b-0", "b-1"]);
        let homes = two_homes();
        let (a_secret, b_secret) = (SecretKey::generate(), SecretKey::generate());
        let a_backends = homed_backends("a", &a_secret, &homes).await;
        let b_backends = homed_backends("b", &b_secret, &homes).await;
        let policy = || {
            let mut policy = RoutePolicy::default();
            policy.criteria.extend(homes.prefer(1.0));
            policy
        };
        let a = connector(a_secret, policy(), a_backends);
        let b = connector(b_secret, policy(), b_backends);

        let addr = homes.addr(PeerAddr::new(b.id()));
        let link = timeout(Duration::from_secs(20), a.connect(&addr, PROTOCOL))
            .await
            .expect("connect in time")
            .expect("connect");
        let accepted = timeout(Duration::from_secs(20), b.accept())
            .await
            .expect("accept in time")
            .expect("a link");
        until(
            "a route through each relay",
            Duration::from_secs(30),
            || {
                let mut backends: Vec<String> = link
                    .routes()
                    .into_iter()
                    .map(|route| route.backend)
                    .collect();
                backends.sort();
                backends == ["one", "two"]
            },
        )
        .await;
        for route in link.routes() {
            assert!(route.route.kind.is_relayed(), "{route:?}");
        }
        round_trip(&link, &accepted, b"over both relays").await;

        let dying = current(&link).backend;
        let (dying_relay, survivor) = if dying == "one" {
            ("relay-one", "two")
        } else {
            ("relay-two", "one")
        };
        switchy_network::node_down(dying_relay);
        until(
            "the link moves to the surviving relay",
            Duration::from_secs(90),
            || current(&link).backend == survivor,
        )
        .await;
        assert_eq!(link.close_reason(), None, "the link closed");
        assert_eq!(accepted.close_reason(), None, "the peer's link closed");
        round_trip(&link, &accepted, b"over the survivor").await;
        round_trip(&accepted, &link, b"and back").await;
    });
}

/// A peer homed on two relays, `relay-one` its primary: one endpoint per
/// home, each accepting connections until the test ends.
async fn listening_peer(secret: &SecretKey) -> Vec<switchy_async::task::JoinHandle<()>> {
    let mut accepting = Vec::new();
    for (index, home) in two_homes().iter().enumerate() {
        let endpoint = homed_endpoint(&format!("b-{index}"), secret, home).await;
        accepting.push(switchy_async::task::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                if let Ok(connection) = incoming.accept().await {
                    switchy_async::task::spawn(async move {
                        connection.closed().await;
                    });
                }
            }
        }));
    }
    accepting
}

/// Dial `addr` from `endpoint`, giving up after five seconds.
async fn dial(endpoint: &SimEndpoint, addr: &PeerAddr) -> Result<SimConnection, String> {
    match timeout(
        Duration::from_secs(5),
        endpoint.connect(addr, PROTOCOL, &TransportLimits::default()),
    )
    .await
    {
        Ok(Ok(connection)) => Ok(connection),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("timed out".to_owned()),
    }
}

/// The dialing side of the retry tests: homed on `relay-one` only, with
/// the address of `peer` at its primary relay.
async fn dialer(peer: &SecretKey) -> (SimEndpoint, PeerAddr) {
    let home = Home::new("one", [relay_url("relay-one")]);
    let endpoint = homed_endpoint("a", &SecretKey::generate(), &home).await;
    let addr = PeerAddr::new(peer.public()).with_relay(relay_url("relay-one"));
    (endpoint, addr)
}

/// The primary relay refuses the dialer: the dial fails over that route
/// and succeeds through the standby home's relay, where the peer is homed
/// too.
#[test_log::test]
fn a_dial_retries_once_through_the_standby_relay() {
    simulate(42, || async {
        let relays = [
            SimRelay::spawn("relay-one", None).expect("spawn relay one"),
            SimRelay::spawn("relay-two", None).expect("spawn relay two"),
        ];
        switchy_network::partition(["a"], ["b-0", "b-1"]);
        let peer = SecretKey::generate();
        let _accepting = listening_peer(&peer).await;
        let (endpoint, addr) = dialer(&peer).await;
        relays[0].set_access(RelayAccess::Only {
            peers: [peer.public()].into(),
            reason: "the dialer is not served".to_owned(),
        });

        let attempts = AtomicUsize::new(0);
        let dialed = two_homes()
            .dial_with_retry(
                &addr,
                |first: &String, retry| {
                    assert_ne!(first.as_str(), "");
                    assert_eq!(retry.home, "two");
                    true
                },
                |addr| {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    let endpoint = &endpoint;
                    async move { dial(endpoint, &addr).await }
                },
            )
            .await
            .expect("the retry reaches the peer");
        assert_eq!(dialed.value.remote_id(), peer.public());
        let retried = dialed.retried.expect("a retry");
        assert_eq!(retried.retry.home, "two");
        assert_eq!(retried.retry.relay, relay_url("relay-two"));
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
    });
}

/// Both relays fail: the dial is retried once, not again.
#[test_log::test]
fn a_dial_is_retried_once_and_no_more() {
    simulate(43, || async {
        let relays = [
            SimRelay::spawn("relay-one", None).expect("spawn relay one"),
            SimRelay::spawn("relay-two", None).expect("spawn relay two"),
        ];
        switchy_network::partition(["a"], ["b-0", "b-1"]);
        let peer = SecretKey::generate();
        let _accepting = listening_peer(&peer).await;
        let (endpoint, addr) = dialer(&peer).await;
        for relay in &relays {
            relay.set_access(RelayAccess::Only {
                peers: [peer.public()].into(),
                reason: "the dialer is not served".to_owned(),
            });
        }

        let attempts = AtomicUsize::new(0);
        let failed = two_homes()
            .dial_with_retry(
                &addr,
                |_: &String, _| true,
                |addr| {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    let endpoint = &endpoint;
                    async move { dial(endpoint, &addr).await }
                },
            )
            .await
            .expect_err("no relay reaches the peer");
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
        let RetryError::Retried { retried, .. } = failed else {
            panic!("not retried: {failed}");
        };
        assert_eq!(retried.retry.home, "two");
    });
}

/// A failure that was not the route's (the peer refused) is not retried.
#[test_log::test]
fn a_refusal_is_not_retried() {
    simulate(44, || async {
        let attempts = AtomicUsize::new(0);
        let addr = PeerAddr::new(SecretKey::generate().public()).with_relay(relay_url("relay-one"));
        let failed = two_homes()
            .dial_with_retry(
                &addr,
                |error: &&str, _| *error != "refused",
                |_| {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    std::future::ready(Err::<(), _>("refused"))
                },
            )
            .await
            .expect_err("refused");
        assert_eq!(failed, RetryError::NotRetried("refused"));
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
    });
}
