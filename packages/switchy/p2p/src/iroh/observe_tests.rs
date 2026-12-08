//! The iroh backend records what happens to its endpoints and connections:
//! dials and incoming connections with matching attempts and connection ids,
//! paths opening, being selected and closing, relays connecting, refusing
//! and falling back, and every event kept in history after the fact.

use std::time::Duration;

use pretty_assertions::assert_eq;

use super::test_utils::{bind_local, local_addr};
use super::*;
use crate::observe::{Detail, Events, Observed};
use crate::route::RouteKind;

const ALPN: &[u8] = b"test/iroh-observe/1";

#[track_caller]
fn within<F: std::future::Future>(future: F) -> impl std::future::Future<Output = F::Output> {
    let caller = std::panic::Location::caller();
    async move {
        switchy_async::tokio::time::timeout(Duration::from_secs(20), future)
            .await
            .unwrap_or_else(|_| panic!("iroh step at {caller} timed out"))
    }
}

/// The events of `history`, without their stamps.
fn events<E: Clone>(history: &[Observed<E>]) -> Vec<E> {
    history
        .iter()
        .map(|observed| observed.event.clone())
        .collect()
}

/// The first event from `events` that `matches` picks out.
async fn first<E: Clone + Send + 'static, T>(
    events: &mut Events<E>,
    mut matches: impl FnMut(&E) -> Option<T>,
) -> T {
    within(async {
        loop {
            let observed = events
                .next()
                .await
                .expect("recording stopped before the event")
                .expect("no events missed");
            if let Some(found) = matches(&observed.event) {
                return found;
            }
        }
    })
    .await
}

fn has_detail(details: &Details, name: &str) -> bool {
    details.contains_key(name)
}

#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dials_and_incoming_connections_are_recorded_with_matching_attempts() {
    let server = bind_local(vec![ALPN.to_vec()]).await.unwrap();
    let client = bind_local(Vec::new()).await.unwrap();
    let target = local_addr(&server);

    // One accepted connection.
    let accepting = {
        let server = server.clone();
        switchy_async::tokio::task::spawn(async move {
            server.accept().await.unwrap().accept().await.unwrap()
        })
    };
    let connection = within(client.connect(&target, ALPN, &TransportLimits::default()))
        .await
        .unwrap();
    let accepted = within(accepting).await.unwrap();

    // One refused and one ignored before the handshake.
    for answer in ["refused by the application", "ignored by the application"] {
        let answering = {
            let server = server.clone();
            switchy_async::tokio::task::spawn(async move {
                let incoming = server.accept().await.unwrap();
                if answer.starts_with("refused") {
                    incoming.refuse();
                } else {
                    incoming.ignore();
                }
            })
        };
        let limits = TransportLimits {
            max_idle_timeout: Some(Duration::from_millis(500)),
            ..TransportLimits::default()
        };
        assert!(
            within(client.connect(&target, ALPN, &limits))
                .await
                .is_err()
        );
        within(answering).await.unwrap();
    }

    // The dialer: bound, then each dial started and ended under one attempt.
    let history = events(&client.observer().history());
    assert_eq!(
        history.first(),
        Some(&EndpointEvent::Bound {
            addrs: client.bound_sockets()
        })
    );
    let dials: Vec<_> = history
        .iter()
        .filter_map(|event| match event {
            EndpointEvent::DialStarted {
                attempt,
                tag,
                peer,
                protocol,
                hints,
            } => {
                assert_eq!(*tag, None);
                assert_eq!(*peer, server.id());
                assert_eq!(protocol, ALPN);
                assert_eq!(hints, &target.hints);
                Some(("started", *attempt))
            }
            EndpointEvent::DialSucceeded {
                attempt,
                tag,
                connection: id,
                route,
                elapsed,
            } => {
                assert_eq!(*tag, None);
                assert_eq!(*id, connection.stable_id());
                let route = route.as_ref().expect("the route it connected over");
                assert_eq!(route.kind, RouteKind::Direct);
                assert!(route.selected);
                assert!(has_detail(&route.details, "path_id"), "{route:?}");
                assert!(*elapsed > Duration::ZERO);
                Some(("succeeded", *attempt))
            }
            EndpointEvent::DialFailed { attempt, error, .. } => {
                assert_eq!(error.stage, crate::error::ConnectStage::Handshake);
                Some(("failed", *attempt))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        dials,
        [
            ("started", 0),
            ("succeeded", 0),
            ("started", 1),
            ("failed", 1),
            ("started", 2),
            ("failed", 2),
        ]
    );

    // The listener: each incoming connection started and ended under one
    // attempt, the accepted one naming the connection and the dialer.
    let history = events(&server.observer().history());
    let incoming: Vec<_> = history
        .iter()
        .filter_map(|event| match event {
            EndpointEvent::IncomingStarted { attempt, from } => {
                assert!(matches!(from, IncomingAddr::Direct(_)), "{from:?}");
                Some((*attempt, "started".to_owned()))
            }
            EndpointEvent::IncomingAccepted {
                attempt,
                connection: id,
                peer,
                protocol,
                ..
            } => {
                assert_eq!(*id, accepted.stable_id());
                assert_eq!(*peer, client.id());
                assert_eq!(protocol, ALPN);
                Some((*attempt, "accepted".to_owned()))
            }
            EndpointEvent::IncomingRefused { attempt, reason } => Some((*attempt, reason.clone())),
            EndpointEvent::IncomingFailed { attempt, error, .. } => {
                Some((*attempt, format!("failed: {error}")))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        incoming,
        [
            (0, "started".to_owned()),
            (0, "accepted".to_owned()),
            (1, "started".to_owned()),
            (1, "refused by the application".to_owned()),
            (2, "started".to_owned()),
            (2, "ignored by the application".to_owned()),
        ]
    );

    // Each side's connection: its direct path opened and selected.
    for side in [&connection, &accepted] {
        let history = events(&side.observer().history());
        let opened = history
            .iter()
            .find_map(|event| match event {
                ConnectionEvent::PathOpened { path } => Some(path.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("a path opened: {history:?}"));
        assert_eq!(opened.kind, RouteKind::Direct);
        let (from, to) = history
            .iter()
            .find_map(|event| match event {
                ConnectionEvent::PathSelected { from, to, .. } => Some((from.clone(), to.clone())),
                _ => None,
            })
            .unwrap_or_else(|| panic!("a path selected: {history:?}"));
        assert_eq!(from, None);
        assert_eq!(to.kind, RouteKind::Direct);
        assert_eq!(to.details.get("path_id"), opened.details.get("path_id"));
    }

    // Details: the endpoint's, the connection's, and each path's.
    let details = client.details();
    assert_eq!(details.get("relay_mode"), Some(&Detail::from("disabled")));
    assert_eq!(
        details.get("bound_sockets"),
        Some(&Detail::List(
            client
                .bound_sockets()
                .into_iter()
                .map(Detail::Addr)
                .collect()
        ))
    );
    assert_eq!(details.get("attempts"), Some(&Detail::Count(3)));
    assert!(has_detail(&details, "metrics"), "{details:?}");
    let details = connection.details();
    for name in [
        "handshake",
        "alpn",
        "side",
        "congestion_controller",
        "path_count",
        "selected_path",
        "rtt",
        "current_mtu",
        "congestion",
        "max_datagram_size",
        "sent_packets",
        "frames_sent",
    ] {
        assert!(has_detail(&details, name), "{name}: {details:?}");
    }
    assert_eq!(details.get("side"), Some(&Detail::from("client")));
    assert_eq!(
        accepted.details().get("side"),
        Some(&Detail::from("server"))
    );
    assert_eq!(details.get("path_count"), Some(&Detail::Count(1)));
    for route in connection.routes() {
        for name in ["path_id", "remote_addr", "local_addr", "current_mtu"] {
            assert!(has_detail(&route.details, name), "{name}: {route:?}");
        }
    }

    // Closing: each side records why, and its paths closing first.
    let mut closing = connection.observer().replay();
    accepted.close(7, b"bye");
    let reason = first(&mut closing, |event| match event {
        ConnectionEvent::Closed { reason } => Some(reason.clone()),
        _ => None,
    })
    .await;
    assert_eq!(
        reason,
        CloseReason::ApplicationClosed {
            code: 7,
            reason: b"bye".to_vec()
        }
    );
    let history = events(&connection.observer().history());
    assert!(
        history
            .iter()
            .any(|event| matches!(event, ConnectionEvent::PathClosed { .. })),
        "{history:?}"
    );
    within(async {
        while !accepted.observer().is_closed() {
            switchy_async::tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(
        accepted.observer().history().last().map(|last| &last.event),
        Some(&ConnectionEvent::Closed {
            reason: CloseReason::LocallyClosed
        })
    );

    // History outlives the endpoint's close: a reader arriving afterwards
    // still sees every event, ending with the close.
    client.close().await;
    server.close().await;
    let observer = client.observer();
    assert!(observer.is_closed());
    let history = observer.history();
    assert_eq!(
        history.last().map(|last| &last.event),
        Some(&EndpointEvent::Closed)
    );
    assert_eq!(
        history
            .iter()
            .map(|observed| observed.seq)
            .collect::<Vec<_>>(),
        (0..history.len() as u64).collect::<Vec<_>>(),
        "numbered with no gaps"
    );
    let mut replay = observer.replay();
    let mut replayed = Vec::new();
    while let Some(next) = within(replay.next()).await {
        replayed.push(next.unwrap());
    }
    assert_eq!(replayed, history);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dial_that_finds_no_route_is_recorded_as_failed() {
    let client = bind_local(Vec::new()).await.unwrap();
    let nobody = crate::identity::SecretKey::generate().public();
    let error = within(client.connect(&PeerAddr::new(nobody), ALPN, &TransportLimits::default()))
        .await
        .unwrap_err();
    let history = events(&client.observer().history());
    assert!(
        history.contains(&EndpointEvent::DialStarted {
            attempt: 0,
            tag: None,
            peer: nobody,
            protocol: ALPN.to_vec(),
            hints: Vec::new(),
        }),
        "{history:?}"
    );
    assert!(
        history.iter().any(|event| matches!(
            event,
            EndpointEvent::DialFailed { attempt: 0, error: recorded, .. } if *recorded == error
        )),
        "{history:?}"
    );
    client.close().await;
}

#[cfg(feature = "serde")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recorded_events_round_trip_through_serde() {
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
    let _accepted = within(accepting).await.unwrap();
    let history = client.observer().history();
    assert!(
        history
            .iter()
            .any(|observed| matches!(observed.event, EndpointEvent::DialSucceeded { .. })),
        "{history:?}"
    );
    let json = serde_json::to_string(&history).unwrap();
    let back: Vec<Observed<EndpointEvent>> = serde_json::from_str(&json).unwrap();
    assert_eq!(back, history);
    let note = EndpointEvent::Note {
        message: "network report".to_owned(),
        details: client.details(),
    };
    let json = serde_json::to_string(&note).unwrap();
    assert_eq!(serde_json::from_str::<EndpointEvent>(&json).unwrap(), note);
    let paths = connection.observer().history();
    let json = serde_json::to_string(&paths).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<Observed<ConnectionEvent>>>(&json).unwrap(),
        paths
    );
    client.close().await;
    server.close().await;
}

#[cfg(feature = "iroh-test-relay")]
mod relayed {
    use std::time::Duration;

    use pretty_assertions::assert_eq;
    use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::super::test_utils::{LocalRelay, local_config, local_relay};
    use super::super::*;
    use super::{ALPN, events, first, within};
    use crate::route::RouteKind;

    fn custom(urls: &[&str]) -> RelayMode {
        RelayMode::Custom {
            urls: urls.iter().map(|url| (*url).to_owned()).collect(),
        }
    }

    async fn watched(own: &[&str], fallback: &LocalRelay, after: Duration) -> IrohEndpoint {
        let mut config = local_config(vec![ALPN.to_vec()]).with_relay(custom(own));
        config.fallback_after = after;
        let fallback = convert::relay_urls(&[fallback.url().to_owned()]).unwrap();
        IrohEndpoint::bind_with_fallback(&config, fallback)
            .await
            .unwrap()
    }

    // The dialer knows only the server's relay, so the connection starts
    // there; on loopback the endpoints then find their direct path, and the
    // connection moves to it: a hole punch, recorded as the selected path
    // going from relayed to direct.
    #[allow(clippy::too_many_lines)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_relayed_connection_going_direct_is_recorded() {
        let relay = local_relay(None).await.unwrap();
        let config = || local_config(vec![ALPN.to_vec()]).with_relay(custom(&[relay.url()]));
        let server = IrohEndpoint::bind(&config()).await.unwrap();
        let client = IrohEndpoint::bind(&config()).await.unwrap();
        within(server.online()).await;

        // The server's relay connected, became its home and joined its
        // address.
        let mut events_of_server = server.observer().replay();
        let url = relay.url().to_owned();
        first(&mut events_of_server, |event| match event {
            EndpointEvent::RelayConnected { url: connected, .. } if *connected == url => Some(()),
            _ => None,
        })
        .await;
        let history = events(&server.observer().history());
        assert!(
            history.contains(&EndpointEvent::HomeRelayChanged {
                from: None,
                to: Some(url.clone()),
            }),
            "{history:?}"
        );
        let mut events_of_server = server.observer().replay();
        first(&mut events_of_server, |event| match event {
            EndpointEvent::AddrChanged { addr } if addr.relays().any(|relay| relay == url) => {
                Some(())
            }
            _ => None,
        })
        .await;
        let details = server.details();
        assert_eq!(
            details.get("relay_map"),
            Some(&Detail::List(vec![Detail::Text(url.clone())]))
        );
        assert_eq!(
            details.get("home_relays"),
            Some(&Detail::List(vec![Detail::Text(url.clone())]))
        );

        let accepting = {
            let server = server.clone();
            switchy_async::tokio::task::spawn(async move {
                server.accept().await.unwrap().accept().await.unwrap()
            })
        };
        let target = PeerAddr::new(server.id()).with_hint(AddrHint::Relay(url.clone()));
        let connection = within(client.connect(&target, ALPN, &TransportLimits::default()))
            .await
            .unwrap();
        let accepted = within(accepting).await.unwrap();
        let dialed = events(&client.observer().history())
            .into_iter()
            .find_map(|event| match event {
                EndpointEvent::DialSucceeded { route, .. } => Some(route),
                _ => None,
            })
            .expect("the dial succeeded");
        let dialed = dialed.expect("the route it connected over");
        assert_eq!(dialed.kind, RouteKind::Relayed { relay: url.clone() });

        // Traffic, while the endpoints find their direct path.
        let echo = switchy_async::tokio::task::spawn(async move {
            // Until the dialer closes, whenever in a stream that comes.
            while let Ok((mut send, mut recv)) = accepted.accept_bi().await {
                let mut data = Vec::new();
                if recv.read_to_end(&mut data).await.is_err()
                    || send.write_all(&data).await.is_err()
                    || send.finish().is_err()
                {
                    return;
                }
            }
        });
        let mut paths = connection.observer().replay();
        let traffic = {
            let connection = connection.clone();
            switchy_async::tokio::task::spawn(async move {
                loop {
                    let Ok((mut send, mut recv)) = connection.open_bi().await else {
                        return;
                    };
                    if send.write_all(&[1; 10_000]).await.is_err() || send.finish().is_err() {
                        return;
                    }
                    let mut back = Vec::new();
                    if recv.read_to_end(&mut back).await.is_err() {
                        return;
                    }
                    switchy_async::tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
        };
        let first_selected = first(&mut paths, |event| match event {
            ConnectionEvent::PathSelected { from, to, .. } => Some((from.clone(), to.clone())),
            _ => None,
        })
        .await;
        assert_eq!(first_selected.0, None);
        assert_eq!(
            first_selected.1.kind,
            RouteKind::Relayed { relay: url.clone() }
        );
        let (from, to, after) = first(&mut paths, |event| match event {
            ConnectionEvent::PathSelected { from, to, after } => {
                Some((from.clone(), to.clone(), *after))
            }
            _ => None,
        })
        .await;
        assert_eq!(
            from.map(|from| from.kind),
            Some(RouteKind::Relayed { relay: url.clone() })
        );
        assert_eq!(to.kind, RouteKind::Direct);
        assert!(after > Duration::ZERO);
        // Both kinds of path opened before (or as) they were selected.
        let history = events(&connection.observer().history());
        let opened: Vec<_> = history
            .iter()
            .filter_map(|event| match event {
                ConnectionEvent::PathOpened { path } => Some(path.kind.clone()),
                _ => None,
            })
            .collect();
        assert!(
            opened.contains(&RouteKind::Relayed { relay: url.clone() })
                && opened.contains(&RouteKind::Direct),
            "{history:?}"
        );

        connection.close(0, b"done");
        traffic.await.unwrap();
        echo.await.unwrap();
        client.close().await;
        server.close().await;
        relay.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refusal_and_the_fallback_it_causes_are_recorded_with_reasons() {
        let refusing = local_relay(Some("over the limit")).await.unwrap();
        let fallback = local_relay(None).await.unwrap();
        let endpoint = watched(&[refusing.url()], &fallback, Duration::from_secs(600)).await;
        let mut replay = endpoint.observer().replay();
        first(&mut replay, |event| match event {
            EndpointEvent::RelayConnected { url, .. } if url == fallback.url() => Some(()),
            _ => None,
        })
        .await;
        let history = events(&endpoint.observer().history());
        let position = |wanted: &dyn Fn(&EndpointEvent) -> bool| {
            history
                .iter()
                .position(wanted)
                .unwrap_or_else(|| panic!("an expected event: {history:?}"))
        };
        let refused = position(&|event| {
            *event
                == EndpointEvent::RelayRefused {
                    url: refusing.url().to_owned(),
                    reason: "over the limit".to_owned(),
                }
        });
        let removed = position(&|event| match event {
            EndpointEvent::RelaysRemoved { urls, reason } => {
                urls == &[refusing.url().to_owned()] && reason.contains("over the limit")
            }
            _ => false,
        });
        let added = position(&|event| match event {
            EndpointEvent::RelaysAdded { urls, reason } => {
                urls == &[fallback.url().to_owned()]
                    && reason.contains("refused the endpoint: over the limit")
            }
            _ => false,
        });
        assert!(refused < removed && refused < added, "{history:?}");
        // Recorded once, however often iroh retries the refusing relay.
        assert_eq!(
            history
                .iter()
                .filter(|event| matches!(event, EndpointEvent::RelayRefused { .. }))
                .count(),
            1,
            "{history:?}"
        );
        let details = endpoint.details();
        assert_eq!(details.get("relay_mode"), Some(&Detail::from("custom")));
        assert_eq!(
            details.get("relay_map"),
            Some(&Detail::List(vec![Detail::Text(fallback.url().to_owned())]))
        );
        assert_eq!(
            details
                .get("relays_refused")
                .and_then(|refused| match refused {
                    Detail::Map(map) => map.get(refusing.url()).cloned(),
                    _ => None,
                }),
            Some(Detail::from("over the limit"))
        );
        endpoint.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fallback_after_the_grace_period_says_so() {
        let fallback = local_relay(None).await.unwrap();
        let endpoint = watched(&["http://127.0.0.1:9"], &fallback, Duration::from_secs(1)).await;
        let mut replay = endpoint.observer().replay();
        let reason = first(&mut replay, |event| match event {
            EndpointEvent::RelaysAdded { urls, reason } if urls == &[fallback.url().to_owned()] => {
                Some(reason.clone())
            }
            _ => None,
        })
        .await;
        assert!(
            reason.contains("no home relay connected within 1s"),
            "{reason}"
        );
        endpoint.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn relays_the_application_adds_and_removes_are_recorded() {
        let first_relay = local_relay(None).await.unwrap();
        let second = local_relay(None).await.unwrap();
        let endpoint =
            IrohEndpoint::bind(&local_config(Vec::new()).with_relay(custom(&[first_relay.url()])))
                .await
                .unwrap();
        within(endpoint.online()).await;
        assert!(!endpoint.insert_relay(second.url()).await.unwrap());
        // Replacing a relay's configuration adds nothing.
        assert!(endpoint.insert_relay(second.url()).await.unwrap());
        assert!(endpoint.remove_relay(first_relay.url()).await.unwrap());
        let mut replay = endpoint.observer().replay();
        // Its home moves to the one left, and the first's connection ends.
        let (from, to) = first(&mut replay, |event| match event {
            EndpointEvent::HomeRelayChanged {
                from: Some(from),
                to,
            } => Some((from.clone(), to.clone())),
            _ => None,
        })
        .await;
        assert_eq!(from, first_relay.url());
        assert_eq!(to.as_deref(), Some(second.url()));
        let history = events(&endpoint.observer().history());
        let relays: Vec<_> = history
            .iter()
            .filter_map(|event| match event {
                EndpointEvent::RelaysAdded { urls, reason } => {
                    Some(("added", urls.clone(), reason.clone()))
                }
                EndpointEvent::RelaysRemoved { urls, reason } => {
                    Some(("removed", urls.clone(), reason.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            relays,
            [
                (
                    "added",
                    vec![second.url().to_owned()],
                    "added by the application".to_owned()
                ),
                (
                    "removed",
                    vec![first_relay.url().to_owned()],
                    "removed by the application".to_owned()
                ),
            ]
        );
        let mut replay = endpoint.observer().replay();
        first(&mut replay, |event| match event {
            EndpointEvent::RelayDisconnected { url, .. } if url == first_relay.url() => Some(()),
            _ => None,
        })
        .await;
        endpoint.close().await;
    }
}
