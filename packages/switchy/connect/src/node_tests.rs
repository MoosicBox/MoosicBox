//! Nodes on the simulated network: two peers homed on two relays link up,
//! the link and its resumable streams survive a relay dying, an admission
//! refuses a peer, concurrent dials share one, and a node accepts the
//! channels another component hands it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::time::timeout;
use switchy_p2p::simulator::{SimRelay, relay_url, simulate};
use switchy_p2p::{Endpoint as _, Incoming as _, PeerAddr, SecretKey};

use crate::admission::{Admitted, PeerInfo, Refusal};
use crate::backend::Channel;
use crate::cross_backend_tests::{PROTOCOL, current, round_trip, until};
use crate::fed::FedBackend;
use crate::homes::{Home, Homes};
use crate::homes_tests::{homed_endpoint, two_homes};
use crate::node::{Node, NodeBuilder};
use crate::p2p::P2pSession;
use crate::pool::{DialRefusal, PoolError};
#[cfg(feature = "resume")]
use crate::resume::{DEFAULT_KIND, ResumeConfig, ResumeOverrides};
#[cfg(feature = "resume")]
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// A node for `secret` homed as `homes` says, one simulated endpoint per
/// home on node `{prefix}-{index}`, serving [`PROTOCOL`], made by
/// `configure` from there.
pub async fn node(
    prefix: &str,
    secret: SecretKey,
    homes: Homes,
    configure: impl FnOnce(NodeBuilder) -> NodeBuilder,
) -> Node {
    let builder =
        Node::builder(secret.clone())
            .protocol(PROTOCOL)
            .dial_timeout(Duration::from_secs(20))
            .bind_homes(homes, |index, home| {
                let (node, home, secret) =
                    (format!("{prefix}-{index}"), home.clone(), secret.clone());
                async move {
                    Ok::<_, std::convert::Infallible>(homed_endpoint(&node, &secret, &home).await)
                }
            })
            .await
            .unwrap_or_else(|never| match never {});
    configure(builder).build()
}

/// Counts the links a node follows.
fn counting(followed: &Arc<AtomicUsize>) -> impl FnOnce(NodeBuilder) -> NodeBuilder {
    let followed = Arc::clone(followed);
    move |builder| {
        builder.follow_links(move |_| {
            followed.fetch_add(1, Ordering::SeqCst);
            async {}
        })
    }
}

/// Two nodes homed on the same two relays: the link has a route through
/// each, keeps going when the current route's relay dies, and both nodes
/// follow their side of it.
#[test_log::test]
fn nodes_link_through_every_home_and_survive_a_relay_dying() {
    simulate(51, || async {
        let _relays = [
            SimRelay::spawn("relay-one", None).expect("spawn relay one"),
            SimRelay::spawn("relay-two", None).expect("spawn relay two"),
        ];
        switchy_network::partition(["a-0", "a-1"], ["b-0", "b-1"]);
        let (a_followed, b_followed) =
            (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let a = node(
            "a",
            SecretKey::generate(),
            two_homes(),
            counting(&a_followed),
        )
        .await;
        let b = node(
            "b",
            SecretKey::generate(),
            two_homes(),
            counting(&b_followed),
        )
        .await;
        assert_eq!(a.homes(), &two_homes());

        // The peer is found at the homes' relays: its id is enough.
        let link = a.connect(PeerAddr::new(b.id())).await.expect("connect");
        let accepted = timeout(Duration::from_secs(20), b.accept())
            .await
            .expect("accept in time")
            .expect("a link");
        until("a route through each home", Duration::from_secs(30), || {
            let mut backends: Vec<String> = link
                .routes()
                .into_iter()
                .map(|route| route.backend)
                .collect();
            backends.sort();
            backends == ["one", "two"]
        })
        .await;
        until("both sides follow the link", Duration::from_secs(5), || {
            a_followed.load(Ordering::SeqCst) == 1 && b_followed.load(Ordering::SeqCst) == 1
        })
        .await;

        let dying = current(&link).backend;
        let (relay, survivor) = if dying == "one" {
            ("relay-one", "two")
        } else {
            ("relay-two", "one")
        };
        switchy_network::node_down(relay);
        until(
            "the link moves to the surviving home",
            Duration::from_secs(90),
            || current(&link).backend == survivor,
        )
        .await;
        assert_eq!(link.close_reason(), None);
        round_trip(&link, &accepted, b"over the survivor").await;
        // The pool still hands out the same link.
        let again = a
            .connect(PeerAddr::new(b.id()))
            .await
            .expect("the pooled link");
        assert_eq!(again.stable_id(), link.stable_id());
        assert_eq!(a_followed.load(Ordering::SeqCst), 1);

        a.close(0, b"done").await;
        b.close(0, b"done").await;
    });
}

/// A resumable stream opened before a relay dies carries on over the
/// surviving home, without a byte lost or repeated.
#[cfg(feature = "resume")]
#[test_log::test]
fn resumable_streams_carry_on_when_a_relay_dies() {
    simulate(52, || async {
        let _relays = [
            SimRelay::spawn("relay-one", None).expect("spawn relay one"),
            SimRelay::spawn("relay-two", None).expect("spawn relay two"),
        ];
        switchy_network::partition(["a-0", "a-1"], ["b-0", "b-1"]);
        let resume = |builder: NodeBuilder| {
            builder
                .resume(ResumeConfig::default())
                .resume_overrides(ResumeOverrides {
                    resume_window: Some(Duration::from_secs(120)),
                    ..ResumeOverrides::default()
                })
        };
        let a = node("a", SecretKey::generate(), two_homes(), resume).await;
        let b = node("b", SecretKey::generate(), two_homes(), resume).await;
        assert_eq!(
            a.connector().resume_config().resume_window,
            Duration::from_secs(120)
        );

        let link = a.connect(PeerAddr::new(b.id())).await.expect("connect");
        let accepted = b.accept().await.expect("a link");
        until("a route through each home", Duration::from_secs(30), || {
            link.routes().len() == 2
        })
        .await;

        // The accepting side takes streams while it waits for one.
        let serving = switchy_async::task::spawn({
            let accepted = accepted.clone();
            async move { accepted.accept_resumable().await }
        });
        let mut stream = link.open_resumable(DEFAULT_KIND).await.expect("open");
        stream.write_all(b"before ").await.expect("write");
        let (kind, mut served) = timeout(Duration::from_secs(20), serving)
            .await
            .expect("accept in time")
            .expect("the accepting task")
            .expect("a stream");
        assert_eq!(kind, DEFAULT_KIND);
        let mut first = [0; 7];
        served.read_exact(&mut first).await.expect("read");
        assert_eq!(&first, b"before ");

        let dying = current(&link).backend;
        let relay = if dying == "one" {
            "relay-one"
        } else {
            "relay-two"
        };
        switchy_network::node_down(relay);
        stream.write_all(b"and after").await.expect("write after");
        stream.shutdown().await.expect("finish");
        let mut rest = Vec::new();
        timeout(Duration::from_secs(120), served.read_to_end(&mut rest))
            .await
            .expect("the stream resumes in time")
            .expect("read the rest");
        assert_eq!(rest, b"and after");
        assert_ne!(current(&link).backend, dying, "the link moved");
        served.write_all(b"echo").await.expect("answer");
        served.shutdown().await.expect("finish the answer");
        let mut answer = Vec::new();
        stream
            .read_to_end(&mut answer)
            .await
            .expect("read the answer");
        assert_eq!(answer, b"echo");
    });
}

/// A node whose admission refuses the peer: the dial fails with its code
/// and reason, and the dialing node's fallback hears of it.
#[test_log::test]
fn an_admission_refuses_a_peer() {
    simulate(53, || async {
        let _relay = SimRelay::spawn("relay-one", None).expect("spawn the relay");
        let homes = || Homes::new([Home::new("one", [relay_url("relay-one")])]);
        let refusals = Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = Arc::clone(&refusals);
        let a = node("a", SecretKey::generate(), homes(), move |builder| {
            builder.fallback(move |peer: &switchy_p2p::PeerId, refusal: &DialRefusal| {
                heard.lock().unwrap().push((*peer, refusal.clone()));
            })
        })
        .await;
        let b = node("b", SecretKey::generate(), homes(), |builder| {
            builder.admission(|_: &PeerInfo| -> Result<Admitted, Refusal> {
                Err(Refusal::new(7, "not you"))
            })
        })
        .await;

        let error = a.connect(PeerAddr::new(b.id())).await.expect_err("refused");
        assert_eq!(error.refusal(), Some(Refusal::new(7, "not you")), "{error}");
        assert_eq!(
            *refusals.lock().unwrap(),
            [(b.id(), DialRefusal::Refused(Refusal::new(7, "not you")))]
        );
        assert_eq!(a.pool().live_links(), 0);
    });
}

/// Callers connecting to one peer at once share one dial and one link.
#[test_log::test]
fn concurrent_connects_share_one_dial() {
    simulate(54, || async {
        let _relay = SimRelay::spawn("relay-one", None).expect("spawn the relay");
        let homes = || Homes::new([Home::new("one", [relay_url("relay-one")])]);
        let a = Arc::new(node("a", SecretKey::generate(), homes(), |builder| builder).await);
        let b = node("b", SecretKey::generate(), homes(), |builder| builder).await;
        let peer = PeerAddr::new(b.id());

        let dials: Vec<_> = (0..3)
            .map(|_| {
                let (a, peer) = (Arc::clone(&a), peer.clone());
                switchy_async::task::spawn(async move { a.connect(peer).await })
            })
            .collect();
        let mut links = Vec::new();
        for dial in dials {
            links.push(dial.await.expect("the dial's task").expect("a link"));
        }
        assert!(
            links
                .iter()
                .all(|link| link.stable_id() == links[0].stable_id())
        );
        assert_eq!(a.report().counters.connects, 1);
        assert_eq!(a.pool().live_links(), 1);
        drop(b.accept().await.expect("one link"));
    });
}

/// A node without a protocol has nothing to connect for.
#[test_log::test]
fn a_node_without_a_protocol_cannot_connect() {
    simulate(55, || async {
        let a = Node::builder(SecretKey::generate()).build();
        let error = a
            .connect(PeerAddr::new(SecretKey::generate().public()))
            .await
            .expect_err("no protocol");
        assert!(matches!(error, PoolError::Connect(_)), "{error}");
    });
}

/// A listener that owns its endpoint hands the node the connections meant
/// for links: the node accepts them as links, reports the endpoint as its
/// backend, and refuses more once it is closed.
#[test_log::test]
fn a_node_accepts_the_channels_a_listener_hands_it() {
    simulate(56, || async {
        let _relay = SimRelay::spawn("relay-one", None).expect("spawn the relay");
        let homes = || Homes::new([Home::new("one", [relay_url("relay-one")])]);
        let a = node("a", SecretKey::generate(), homes(), |builder| builder).await;

        let secret = SecretKey::generate();
        let endpoint =
            homed_endpoint("b-0", &secret, &homes().iter().next().cloned().unwrap()).await;
        // The listener serves the link protocol on its own endpoint.
        endpoint
            .set_protocols(vec![crate::link::link_protocol(PROTOCOL)])
            .expect("set the protocols");
        let (backend, feed) = FedBackend::over("one", endpoint.clone());
        let b = Node::builder(secret)
            .protocol(PROTOCOL)
            .backend(backend)
            .build();
        let listening = feed.clone();
        drop(switchy_async::task::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                if let Ok(connection) = incoming.accept().await {
                    let channel = Channel::Session(Box::new(P2pSession::new(connection)));
                    if listening.offer(channel).is_err() {
                        return;
                    }
                }
            }
        }));

        let link = a.connect(PeerAddr::new(b.id())).await.expect("connect");
        let accepted = timeout(Duration::from_secs(20), b.accept())
            .await
            .expect("accept in time")
            .expect("a link");
        round_trip(&link, &accepted, b"handed over").await;
        let report = b.report();
        assert_eq!(report.backends.len(), 1);
        assert_eq!(report.backends[0].name, "one");
        assert!(report.backends[0].details.contains_key("bound"));
        assert_eq!(report.counters.backends["one"].inbound, 1);

        b.close(0, b"done").await;
        assert!(feed.is_closed());
    });
}
