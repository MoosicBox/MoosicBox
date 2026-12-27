//! The iroh backend against the `switchy_p2p` contract: connect and accept,
//! streams, close codes and reasons, reset, stopped, refusal before the
//! handshake, protocols, datagrams, routes and, with local relay servers
//! (`test-utils`), relayed routes and fallback relays.

use std::time::Duration;

use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::test_utils::{bind_local, bind_local_pair, local_addr};
use super::*;
use crate::error::{ConnectStage, StreamError};
use crate::identity::SecretKey;
use crate::route::RouteKind;

const ALPN: &[u8] = b"test/iroh/1";

#[track_caller]
fn within<F: std::future::Future>(future: F) -> impl std::future::Future<Output = F::Output> {
    let caller = std::panic::Location::caller();
    async move {
        switchy_async::tokio::time::timeout(Duration::from_secs(20), future)
            .await
            .unwrap_or_else(|_| panic!("iroh step at {caller} timed out"))
    }
}

async fn read_to_end(recv: &mut IrohRecvStream) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    recv.read_to_end(&mut out).await?;
    Ok(out)
}

// One scenario walked in order over one pair of endpoints, as bmux's QUIC
// contract test: each step builds on the connection the previous ones left.
#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_endpoint_contract_holds_over_direct_paths() {
    let server = bind_local(vec![ALPN.to_vec()]).await.unwrap();
    let client = bind_local(Vec::new()).await.unwrap();
    assert_ne!(server.id(), client.id());
    assert!(
        server
            .bound_sockets()
            .iter()
            .all(|addr| addr.ip().is_loopback())
    );
    let server_status = server.status();
    assert_eq!(server_status.addr.id, server.id());
    assert!(server_status.relays.is_empty(), "{server_status:?}");

    // Connect, accept, and a stream both ways.
    let accepting = {
        let server = server.clone();
        switchy_async::tokio::task::spawn(async move {
            let incoming = server.accept().await.expect("an incoming connection");
            assert!(matches!(incoming.remote(), IncomingAddr::Direct(_)));
            let connection = incoming.accept().await.unwrap();
            let (mut send, mut recv) = connection.accept_bi().await.unwrap();
            let mut hello = [0; 5];
            recv.read_exact(&mut hello).await.unwrap();
            send.write_all(&hello).await.unwrap();
            send.finish().unwrap();
            let rest = read_to_end(&mut recv).await.unwrap();
            (connection, rest)
        })
    };
    let connection =
        within(client.connect(&local_addr(&server), ALPN, &TransportLimits::default()))
            .await
            .unwrap();
    assert_eq!(connection.protocol(), ALPN);
    assert_eq!(connection.remote_id(), server.id());
    assert!(connection.close_reason().is_none());
    let (mut send, mut recv) = within(connection.open_bi()).await.unwrap();
    send.write_all(b"hello").await.unwrap();
    let mut echo = [0; 5];
    within(recv.read_exact(&mut echo)).await.unwrap();
    assert_eq!(&echo, b"hello");
    let large = vec![7_u8; 300_000];
    send.write_all(&large).await.unwrap();
    send.finish().unwrap();
    assert_eq!(within(read_to_end(&mut recv)).await.unwrap(), b"");
    let (accepted, rest) = within(accepting).await.unwrap();
    assert_eq!(rest, large);
    assert_eq!(accepted.remote_id(), client.id());
    assert_ne!(connection.stable_id(), 0);

    // One direct, selected route, with its counters.
    let routes = connection.routes();
    assert_eq!(routes.len(), 1, "{routes:?}");
    let route = &routes[0];
    assert_eq!(route.kind, RouteKind::Direct);
    assert_eq!(
        route.remote,
        local_addr(&server).direct().next().unwrap().to_string()
    );
    assert!(route.selected);
    assert!(route.rtt.is_some());
    let stats = route.stats.expect("iroh measures paths");
    assert!(stats.bytes_sent > 300_000, "{stats:?}");
    assert!(stats.bytes_received > 0, "{stats:?}");
    assert!(stats.congestion_window.is_some_and(|cwnd| cwnd > 0));
    assert!(stats.lost.is_some());

    // Datagrams both ways.
    let limit = connection.max_datagram_size().expect("datagrams are on");
    connection.send_datagram(b"ping".to_vec()).unwrap();
    assert_eq!(within(accepted.read_datagram()).await.unwrap(), b"ping");
    accepted.send_datagram(b"pong".to_vec()).unwrap();
    assert_eq!(within(connection.read_datagram()).await.unwrap(), b"pong");
    assert_eq!(
        connection.send_datagram(vec![0; limit + 1]),
        Err(DatagramError::TooLarge {
            size: limit + 1,
            limit
        })
    );

    // Reset: the reader learns the stream was abandoned.
    let (mut send, _recv) = within(connection.open_bi()).await.unwrap();
    send.write_all(b"x").await.unwrap();
    let (_, mut peer_recv) = within(accepted.accept_bi()).await.unwrap();
    send.reset(7).unwrap();
    let error = within(read_to_end(&mut peer_recv)).await.unwrap_err();
    assert!(error.to_string().contains('7'), "{error}");

    // Stopped: the writer learns the peer stopped reading, with its code.
    let (mut send, _recv) = within(connection.open_bi()).await.unwrap();
    send.write_all(b"y").await.unwrap();
    let (_peer_send, mut peer_recv) = within(accepted.accept_bi()).await.unwrap();
    peer_recv.stop(9).unwrap();
    assert_eq!(within(send.stopped()).await, Ok(Some(9)));

    // Close: the peer reads the application code and reason.
    accepted.close(403, b"device revoked");
    let reason = within(connection.closed()).await;
    assert_eq!(
        reason,
        CloseReason::ApplicationClosed {
            code: 403,
            reason: b"device revoked".to_vec()
        }
    );
    assert_eq!(connection.close_reason(), Some(reason.clone()));
    assert_eq!(
        connection.send_datagram(b"late".to_vec()),
        Err(DatagramError::Closed(reason))
    );
    assert!(
        within(connection.open_bi()).await.is_err(),
        "no streams on a closed connection"
    );
    assert_eq!(accepted.close_reason(), Some(CloseReason::LocallyClosed));

    // Refusal before the handshake costs the dialer its connect.
    let refusing = {
        let server = server.clone();
        switchy_async::tokio::task::spawn(async move {
            server.accept().await.expect("incoming").refuse();
        })
    };
    let refused = within(client.connect(&local_addr(&server), ALPN, &TransportLimits::default()))
        .await
        .unwrap_err();
    assert_eq!(refused.stage, ConnectStage::Handshake, "{refused}");
    within(refusing).await.unwrap();

    // A protocol the server does not accept fails the handshake, as TLS's
    // `no_application_protocol`, on both sides.
    let failing = {
        let server = server.clone();
        switchy_async::tokio::task::spawn(async move {
            server.accept().await.expect("incoming").accept().await
        })
    };
    let unsupported = within(client.connect(
        &local_addr(&server),
        b"test/other",
        &TransportLimits::default(),
    ))
    .await
    .unwrap_err();
    assert!(unsupported.is_no_application_protocol(), "{unsupported:?}");
    assert_eq!(unsupported.stage, ConnectStage::Handshake);
    assert!(
        within(failing).await.unwrap().is_err(),
        "the server's side fails too"
    );
    // Accepting it after `set_protocols` works.
    server
        .set_protocols(vec![ALPN.to_vec(), b"test/other".to_vec()])
        .unwrap();
    let accepting = {
        let server = server.clone();
        switchy_async::tokio::task::spawn(async move {
            server.accept().await.unwrap().accept().await.unwrap()
        })
    };
    let other = within(client.connect(
        &local_addr(&server),
        b"test/other",
        &TransportLimits::default(),
    ))
    .await
    .unwrap();
    assert_eq!(other.protocol(), b"test/other");
    let other_side = within(accepting).await.unwrap();
    other.close(0, b"done");
    assert_eq!(
        within(other_side.closed()).await.application_code(),
        Some(0)
    );

    // Without relays the endpoint never reports online.
    assert!(
        switchy_async::tokio::time::timeout(Duration::from_millis(200), client.online())
            .await
            .is_err()
    );

    client.close().await;
    assert!(client.is_closed());
    assert!(within(client.accept()).await.is_none(), "closed");
    assert!(client.set_protocols(Vec::new()).is_err());
    let dial = within(client.connect(&local_addr(&server), ALPN, &TransportLimits::default()))
        .await
        .unwrap_err();
    assert_eq!(dial.stage, ConnectStage::Dial, "{dial}");
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limits_apply_to_dialed_and_accepted_connections() {
    let mut config = test_utils::local_config(vec![ALPN.to_vec()]);
    config.base.limits.max_idle_timeout = Some(Duration::from_millis(300));
    let server = IrohEndpoint::bind(&config).await.unwrap();
    let client = bind_local(Vec::new()).await.unwrap();
    let accepting = {
        let server = server.clone();
        switchy_async::tokio::task::spawn(async move {
            server.accept().await.unwrap().accept().await.unwrap()
        })
    };
    let limits = TransportLimits {
        max_idle_timeout: Some(Duration::from_millis(300)),
        max_concurrent_bidi_streams: Some(4),
        max_concurrent_uni_streams: None,
        receive_window: Some(1 << 20),
        stream_receive_window: Some(1 << 18),
    };
    let connection = within(client.connect(&local_addr(&server), ALPN, &limits))
        .await
        .unwrap();
    let accepted = within(accepting).await.unwrap();
    // Each side reports the stream credit it grants: the dial's, and the
    // accepting endpoint's (unset here).
    assert_eq!(connection.incoming_stream_limit(), Some(4));
    assert_eq!(accepted.incoming_stream_limit(), None);
    // Silent past both sides' idle timeouts: iroh keeps connections alive
    // only while they are used.
    let reason = within(connection.closed()).await;
    assert!(
        matches!(reason, CloseReason::TimedOut | CloseReason::Other { .. }),
        "{reason:?}"
    );
    client.close().await;
    server.close().await;
}

// The contract has no unidirectional streams, so neither side may make the
// other buffer any: with default limits as with set ones, a peer gets no
// credit to open one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peers_may_open_no_unidirectional_streams() {
    let server = bind_local(vec![ALPN.to_vec()]).await.unwrap();
    let client = bind_local(Vec::new()).await.unwrap();
    let accepting = {
        let server = server.clone();
        switchy_async::tokio::task::spawn(async move {
            server.accept().await.unwrap().accept().await.unwrap()
        })
    };
    let connection =
        within(client.connect(&local_addr(&server), ALPN, &TransportLimits::default()))
            .await
            .unwrap();
    let accepted = within(accepting).await.unwrap();
    // A bidirectional stream works, so the handshake's limits have arrived.
    let (mut send, _recv) = within(connection.open_bi()).await.unwrap();
    send.write_all(b"x").await.unwrap();
    let _ = within(accepted.accept_bi()).await.unwrap();
    for (side, other) in [(&connection, &accepted), (&accepted, &connection)] {
        let open = switchy_async::tokio::time::timeout(
            Duration::from_millis(300),
            side.as_iroh().open_uni(),
        )
        .await;
        assert!(open.is_err(), "a unidirectional stream opened");
        assert!(other.close_reason().is_none());
    }
    client.close().await;
    server.close().await;
}

// The uni-stream limit is credit given to the peer: a dial's limits let the
// accepting side open that many, the bound limits let the dialer open that
// many, and an unset limit stays zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_unidirectional_stream_limit_gives_the_peer_that_credit() {
    let mut config = test_utils::local_config(vec![ALPN.to_vec()]);
    config.base.limits.max_concurrent_uni_streams = Some(2);
    let server = IrohEndpoint::bind(&config).await.unwrap();
    let client = bind_local(Vec::new()).await.unwrap();
    let accepting = {
        let server = server.clone();
        switchy_async::tokio::task::spawn(async move {
            server.accept().await.unwrap().accept().await.unwrap()
        })
    };
    let limits = TransportLimits {
        max_concurrent_uni_streams: Some(1),
        ..TransportLimits::default()
    };
    let connection = within(client.connect(&local_addr(&server), ALPN, &limits))
        .await
        .unwrap();
    let accepted = within(accepting).await.unwrap();
    // A bidirectional stream works, so the handshake's limits have arrived.
    let (mut send, _recv) = within(connection.open_bi()).await.unwrap();
    send.write_all(b"x").await.unwrap();
    let _ = within(accepted.accept_bi()).await.unwrap();

    // The dialer opens the server's two, and no third.
    for _ in 0..2 {
        let mut uni = within(connection.as_iroh().open_uni()).await.unwrap();
        uni.write_all(b"u").await.unwrap();
    }
    let third = switchy_async::tokio::time::timeout(
        Duration::from_millis(300),
        connection.as_iroh().open_uni(),
    )
    .await;
    assert!(third.is_err(), "a third unidirectional stream opened");
    // The server opens the dial's one, and no second.
    let mut uni = within(accepted.as_iroh().open_uni()).await.unwrap();
    uni.write_all(b"u").await.unwrap();
    let second = switchy_async::tokio::time::timeout(
        Duration::from_millis(300),
        accepted.as_iroh().open_uni(),
    )
    .await;
    assert!(second.is_err(), "a second unidirectional stream opened");
    client.close().await;
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_errors_carry_the_io_kind_of_their_stream_error() {
    let (server, client) = bind_local_pair(vec![ALPN.to_vec()]).await.unwrap();
    let accepting = {
        let server = server.clone();
        switchy_async::tokio::task::spawn(async move {
            server.accept().await.unwrap().accept().await.unwrap()
        })
    };
    let connection =
        within(client.connect(&local_addr(&server), ALPN, &TransportLimits::default()))
            .await
            .unwrap();
    let accepted = within(accepting).await.unwrap();

    // The peer resets what it sends: the reader sees ConnectionReset.
    let (mut send, _recv) = within(connection.open_bi()).await.unwrap();
    send.write_all(b"x").await.unwrap();
    let (_peer_send, mut peer_recv) = within(accepted.accept_bi()).await.unwrap();
    let mut byte = [0; 1];
    within(peer_recv.read_exact(&mut byte)).await.unwrap();
    send.reset(7).unwrap();
    let error = within(read_to_end(&mut peer_recv)).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    assert_eq!(
        StreamError::of(&error),
        Some(&StreamError::Reset { code: 7 })
    );

    // Finishing twice: NotConnected.
    let (mut send, _recv) = within(connection.open_bi()).await.unwrap();
    send.finish().unwrap();
    let error = send.finish().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotConnected);
    assert_eq!(StreamError::of(&error), Some(&StreamError::ClosedStream));

    // The connection closes under a reader: NotConnected.
    let (mut send, mut recv) = within(connection.open_bi()).await.unwrap();
    send.write_all(b"x").await.unwrap();
    let _ = within(accepted.accept_bi()).await.unwrap();
    accepted.close(3, b"bye");
    let error = within(read_to_end(&mut recv)).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotConnected);
    assert!(matches!(
        StreamError::of(&error),
        Some(StreamError::ConnectionLost(_))
    ));
    client.close().await;
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check_fails_a_configuration_as_bind_would() {
    let good = test_utils::local_config(Vec::new());
    good.check().unwrap();
    for relay in [
        RelayMode::Custom {
            urls: vec!["not a url".to_owned()],
        },
        RelayMode::Fallback {
            urls: vec!["https://relay.example./".to_owned(), "::".to_owned()],
        },
    ] {
        let config = good.clone().with_relay(relay);
        let checked = config.check().unwrap_err();
        assert_eq!(checked.kind(), std::io::ErrorKind::InvalidInput);
        let bound = IrohEndpoint::bind(&config).await.unwrap_err();
        assert_eq!(bound.kind(), checked.kind());
        assert_eq!(bound.to_string(), checked.to_string());
    }
    let relays = good.clone().with_relay(RelayMode::Custom {
        urls: vec!["https://relay.example./".to_owned()],
    });
    relays.check().unwrap();
}

#[switchy_async::test]
async fn an_endpoint_says_whether_it_asks_the_router_for_a_port() {
    for (port_mapping, says) in [(true, "enabled"), (false, "disabled")] {
        let config = test_utils::local_config(Vec::new()).with_port_mapping(port_mapping);
        let endpoint = IrohEndpoint::bind(&config).await.unwrap();

        assert_eq!(
            endpoint.details().get("portmapper"),
            Some(&Detail::from(says))
        );
        endpoint.close().await;
    }
}

#[test]
fn address_lookup_follows_the_relays_unless_set() {
    let config = test_utils::local_config(Vec::new());
    let urls = vec!["https://relay.example./".to_owned()];
    for (relay, implied) in [
        (RelayMode::Default, true),
        (RelayMode::Fallback { urls: urls.clone() }, true),
        (RelayMode::Custom { urls }, false),
        (RelayMode::Disabled, false),
    ] {
        let config = config.clone().with_relay(relay);
        assert_eq!(config.looks_up(), implied);
        assert!(config.clone().with_lookup(true).looks_up());
        assert!(!config.clone().with_lookup(false).looks_up());
        config.with_lookup(!implied).check().unwrap();
    }
}

#[test]
fn keys_convert_to_and_from_irohs() {
    let secret = SecretKey::from_bytes(&[3; 32]);
    let id = secret.public();
    let iroh_secret = ::iroh::SecretKey::from(&secret);
    assert_eq!(iroh_secret.to_bytes(), secret.to_bytes());
    let key: ::iroh::EndpointId = ::iroh::PublicKey::try_from(id).unwrap();
    assert_eq!(key, iroh_secret.public());
    assert_eq!(PeerId::from(key), id);
    assert_eq!(PeerId::from(&iroh_secret.public()), id);
    assert_eq!(::iroh::PublicKey::try_from(&id).unwrap(), key);
    assert_eq!(
        SecretKey::from(iroh_secret.clone()).to_bytes(),
        secret.to_bytes()
    );
    assert_eq!(SecretKey::from(&iroh_secret).public(), id);
    assert_eq!(::iroh::SecretKey::from(secret).public(), key);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_hints_are_dialable_before_a_home_relay_is_chosen() {
    let without = bind_local(Vec::new()).await.unwrap();
    assert!(without.can_dial(&AddrHint::Direct(SocketAddr::from(([127, 0, 0, 1], 1)))));
    assert!(!without.can_dial(&AddrHint::Relay("https://relay.example./".into())));
    assert!(!without.can_look_up());
    without.close().await;

    // A relay nobody can reach: the endpoint never gets a home relay, but a
    // hint naming any relay is still one it can dial through.
    let config = test_utils::local_config(Vec::new()).with_relay(RelayMode::Custom {
        urls: vec!["https://relay.example./".into()],
    });
    let with = IrohEndpoint::bind(&config).await.unwrap();
    assert!(with.addr().relays().next().is_none(), "{:?}", with.addr());
    assert!(with.can_dial(&AddrHint::Relay("https://other-relay.example./".into())));
    assert!(!with.can_look_up());
    with.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pair_of_local_endpoints_dial_each_other() {
    let (left, right) = bind_local_pair(vec![ALPN.to_vec()]).await.unwrap();
    for (dialer, listener) in [(&left, &right), (&right, &left)] {
        let accepting = {
            let listener = listener.clone();
            switchy_async::tokio::task::spawn(async move {
                listener.accept().await.unwrap().accept().await.unwrap()
            })
        };
        let connection =
            within(dialer.connect(&local_addr(listener), ALPN, &TransportLimits::default()))
                .await
                .unwrap();
        let accepted = within(accepting).await.unwrap();
        assert_eq!(accepted.remote_id(), dialer.id());
        assert_eq!(connection.remote_id(), listener.id());
        connection.close(0, b"done");
    }
    // A bad relay hint fails the dial before any packet.
    let bad = local_addr(&right).with_hint(AddrHint::Relay("not a url".to_owned()));
    let error = within(left.connect(&bad, ALPN, &TransportLimits::default()))
        .await
        .unwrap_err();
    assert_eq!(error.stage, ConnectStage::Dial);
    left.close().await;
    right.close().await;
}

#[test]
fn addresses_round_trip_through_iroh() {
    let id = SecretKey::generate().public();
    let addr = PeerAddr::new(id)
        .with_hint(AddrHint::Direct("127.0.0.1:4433".parse().unwrap()))
        .with_hint(AddrHint::Relay("https://relay.example/".to_owned()))
        .with_hint(AddrHint::Other {
            scheme: "bluetooth".to_owned(),
            value: "aa:bb".to_owned(),
        });
    let iroh = convert::endpoint_addr(&addr).unwrap();
    assert_eq!(iroh.id.as_bytes(), id.as_bytes());
    let back = convert::peer_addr(&iroh);
    assert_eq!(back.id, id);
    assert_eq!(
        back.direct().collect::<Vec<_>>(),
        ["127.0.0.1:4433".parse().unwrap()]
    );
    assert_eq!(
        back.relays().collect::<Vec<_>>(),
        ["https://relay.example/"]
    );
    assert_eq!(back.hints.len(), 2, "foreign hints are not iroh's");
    assert_eq!(convert::varint(u64::MAX), ::iroh::endpoint::VarInt::MAX);
    let secret = SecretKey::generate();
    assert_eq!(
        convert::secret_key(&secret).public().as_bytes(),
        secret.public().as_bytes()
    );
}

#[tokio::test]
async fn a_bad_relay_url_fails_the_bind() {
    for relay in [
        RelayMode::Custom {
            urls: vec!["no url".to_owned()],
        },
        RelayMode::Fallback {
            urls: vec!["no url".to_owned()],
        },
    ] {
        let config = test_utils::local_config(Vec::new()).with_relay(relay);
        let error = IrohEndpoint::bind(&config).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
    }
}

#[cfg(feature = "iroh-test-relay")]
mod relayed {
    use std::time::Duration;

    use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::super::test_utils::{LocalRelay, local_config, local_relay};
    use super::super::*;
    use super::{ALPN, within};
    use crate::route::RouteKind;

    fn custom(urls: &[&str]) -> RelayMode {
        RelayMode::Custom {
            urls: urls.iter().map(|url| (*url).to_owned()).collect(),
        }
    }

    async fn home(endpoint: &IrohEndpoint) -> Vec<String> {
        within(endpoint.online()).await;
        endpoint
            .home_relays()
            .into_iter()
            .filter(|relay| relay.connected)
            .map(|relay| relay.url)
            .collect()
    }

    /// An endpoint whose own relays are `own`, watched with `fallback`
    /// joining after `after` without one.
    async fn watched(own: &[&str], fallback: &LocalRelay, after: Duration) -> IrohEndpoint {
        let mut config = local_config(vec![ALPN.to_vec()]).with_relay(custom(own));
        config.fallback_after = after;
        let fallback = convert::relay_urls(&[fallback.url().to_owned()]).unwrap();
        IrohEndpoint::bind_with_fallback(&config, fallback)
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn relayed_and_direct_routes_are_reported_with_their_counters() {
        let relay = local_relay(None).await.unwrap();
        let config = || local_config(vec![ALPN.to_vec()]).with_relay(custom(&[relay.url()]));
        let server = IrohEndpoint::bind(&config()).await.unwrap();
        let client = IrohEndpoint::bind(&config()).await.unwrap();
        assert_eq!(home(&server).await, [relay.url()]);
        let status = server.status();
        assert_eq!(status.addr.relays().collect::<Vec<_>>(), [relay.url()]);
        let entry = status
            .relays
            .iter()
            .find(|entry| entry.url == relay.url())
            .expect("its home relay");
        assert!(entry.home && entry.connected && entry.refused.is_none());
        let watch = server.watch_home_relays();
        assert_eq!(
            watch
                .current()
                .iter()
                .map(|relay| &relay.url)
                .collect::<Vec<_>>(),
            [relay.url()]
        );

        // Only the relay is known to the dialer: the connection starts there.
        let accepting = {
            let server = server.clone();
            switchy_async::tokio::task::spawn(async move {
                let incoming = server.accept().await.unwrap();
                let remote = incoming.remote();
                (remote, incoming.accept().await.unwrap())
            })
        };
        let target = PeerAddr::new(server.id()).with_hint(AddrHint::Relay(relay.url().to_owned()));
        let connection = within(client.connect(&target, ALPN, &TransportLimits::default()))
            .await
            .unwrap();
        let (remote, accepted) = within(accepting).await.unwrap();
        assert_eq!(remote, IncomingAddr::Relayed { peer: client.id() });
        let routes = connection.routes();
        let relayed = routes
            .iter()
            .find(|route| route.kind.is_relayed())
            .unwrap_or_else(|| panic!("a relayed route: {routes:?}"));
        assert_eq!(
            relayed.kind,
            RouteKind::Relayed {
                relay: relay.url().to_owned()
            }
        );
        assert_eq!(relayed.remote, relay.url());

        // Traffic, while the endpoints find their direct path (loopback).
        let echo = switchy_async::tokio::task::spawn(async move {
            while let Ok((mut send, mut recv)) = accepted.accept_bi().await {
                let mut data = Vec::new();
                recv.read_to_end(&mut data).await.unwrap();
                send.write_all(&data).await.unwrap();
                send.finish().unwrap();
            }
        });
        let direct = within(async {
            loop {
                let (mut send, mut recv) = connection.open_bi().await.unwrap();
                send.write_all(&[1; 10_000]).await.unwrap();
                send.finish().unwrap();
                let mut back = Vec::new();
                recv.read_to_end(&mut back).await.unwrap();
                assert_eq!(back.len(), 10_000);
                let routes = connection.routes();
                if let Some(direct) = routes
                    .iter()
                    .find(|route| route.kind == RouteKind::Direct && route.selected)
                {
                    break (direct.clone(), routes);
                }
                switchy_async::tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        let (direct, routes) = direct;
        assert!(direct.rtt.is_some());
        assert!(
            routes.iter().filter(|route| route.selected).count() == 1,
            "{routes:?}"
        );
        // Every route counts its own traffic: the relayed one carried the
        // handshake at least.
        for route in &routes {
            let counters = route.stats.expect("iroh measures paths");
            assert!(
                counters.bytes_sent > 0 && counters.bytes_received > 0,
                "{route:?}"
            );
        }

        connection.close(0, b"done");
        echo.await.unwrap();
        client.close().await;
        server.close().await;
        relay.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refusing_relay_is_dropped_for_the_fallback() {
        let refusing = local_relay(Some("over the limit")).await.unwrap();
        let fallback = local_relay(None).await.unwrap();
        // Refused: no waiting, however long the wait for an unreachable one.
        let endpoint = watched(&[refusing.url()], &fallback, Duration::from_secs(600)).await;
        assert_eq!(home(&endpoint).await, [fallback.url()]);
        // Gone from its relays (removing it finds nothing), and its status
        // still says why.
        assert!(!endpoint.remove_relay(refusing.url()).await.unwrap());
        let status = endpoint.status();
        let entry = status
            .relays
            .iter()
            .find(|entry| entry.url == refusing.url())
            .unwrap_or_else(|| panic!("the refusing relay: {status:?}"));
        assert_eq!(entry.refused.as_deref(), Some("over the limit"));
        assert!(!entry.home);
        endpoint.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unreachable_relays_get_a_while_then_the_fallback_joins() {
        let fallback = local_relay(None).await.unwrap();
        // Nothing listens there.
        let dead = "http://127.0.0.1:9";
        let endpoint = watched(&[dead], &fallback, Duration::from_secs(1)).await;
        assert_eq!(home(&endpoint).await, [fallback.url()]);
        // Kept: it may come back.
        assert!(endpoint.remove_relay(dead).await.unwrap());
        endpoint.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_serving_relay_keeps_the_fallback_out() {
        let own = local_relay(None).await.unwrap();
        let fallback = local_relay(None).await.unwrap();
        // Longer than an endpoint takes to find its first home relay.
        let after = Duration::from_secs(5);
        let endpoint = watched(&[own.url()], &fallback, after).await;
        assert_eq!(home(&endpoint).await, [own.url()]);
        switchy_async::tokio::time::sleep(after + Duration::from_secs(1)).await;
        assert!(!endpoint.remove_relay(fallback.url()).await.unwrap());
        endpoint.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn relays_are_added_and_removed_at_runtime() {
        let first = local_relay(None).await.unwrap();
        let second = local_relay(None).await.unwrap();
        let endpoint =
            IrohEndpoint::bind(&local_config(Vec::new()).with_relay(custom(&[first.url()])))
                .await
                .unwrap();
        assert_eq!(home(&endpoint).await, [first.url()]);
        let mut watch = endpoint.watch_home_relays();
        assert!(!endpoint.insert_relay(second.url()).await.unwrap());
        assert!(endpoint.insert_relay(second.url()).await.unwrap());
        assert!(endpoint.remove_relay(first.url()).await.unwrap());
        // Its home moves to the one left.
        within(async {
            loop {
                let relays = watch.changed().await.expect("the endpoint lives");
                if relays
                    .iter()
                    .any(|relay| relay.url == second.url() && relay.connected)
                {
                    break;
                }
            }
        })
        .await;
        assert!(endpoint.insert_relay("no url").await.is_err());
        endpoint.close().await;
        assert!(endpoint.insert_relay(second.url()).await.is_err());
    }
}
