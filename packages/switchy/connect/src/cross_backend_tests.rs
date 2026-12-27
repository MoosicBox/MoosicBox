//! Links over real backends in one simulation: the `switchy_p2p` simulator
//! endpoint (through [`P2pBackend`]), TCP pipes upgraded by
//! [`crate::upgrade`], and both at once.

use std::sync::Arc;
use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_async::time::{Instant, sleep, timeout};
use switchy_p2p::simulator::{SimEndpoint, SimEndpointConfig, SimRelay, simulate};
use switchy_p2p::{Endpoint as _, EndpointConfig, RouteKind, SecretKey};

use crate::backend::Backend;
use crate::link::{Connector, ConnectorConfig, Link, LinkRoute};
use crate::p2p::P2pBackend;
use crate::policy::RoutePolicy;

pub const PROTOCOL: &[u8] = b"cross/1";

/// A host's connector, made from `backends` sharing `secret`.
pub fn connector(
    secret: SecretKey,
    policy: RoutePolicy,
    backends: Vec<Arc<dyn Backend>>,
) -> Connector {
    Connector::new(
        ConnectorConfig {
            secret,
            protocols: vec![PROTOCOL.to_vec()],
            policy,
        },
        backends,
    )
}

/// A simulated `switchy_p2p` endpoint on `node`, registered with `relay`.
pub async fn sim_endpoint(node: &str, secret: &SecretKey, relay: Option<&str>) -> SimEndpoint {
    let endpoint = EndpointConfig::new(secret.clone()).with_protocols(vec![PROTOCOL.to_vec()]);
    let mut config = SimEndpointConfig::new(node, endpoint).with_datagrams(true);
    if let Some(relay) = relay {
        config = config.with_relay(relay);
    }
    let endpoint = SimEndpoint::bind(config).expect("bind the simulated endpoint");
    if relay.is_some() {
        endpoint.online().await;
    }
    endpoint
}

pub fn p2p_backend(endpoint: SimEndpoint) -> Arc<dyn Backend> {
    Arc::new(P2pBackend::new(endpoint))
}

pub async fn connect(a: &Connector, b: &Connector) -> (Link, Link) {
    let link = timeout(Duration::from_secs(20), a.connect(&b.addr(), PROTOCOL))
        .await
        .expect("connect in time")
        .expect("connect");
    let accepted = timeout(Duration::from_secs(20), b.accept())
        .await
        .expect("accept in time")
        .expect("a link");
    assert_eq!(link.peer(), b.id());
    assert_eq!(accepted.peer(), a.id());
    (link, accepted)
}

/// Open a stream on `from`, send `message`, and read it back echoed by `to`.
pub async fn round_trip(from: &Link, to: &Link, message: &[u8]) {
    let (mut send, mut recv) = from.open_bi().await.expect("open");
    send.write_all(message).await.expect("write");
    send.finish().expect("finish");
    let (mut peer_send, mut peer_recv) = timeout(Duration::from_secs(20), to.accept_bi())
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

pub fn current(link: &Link) -> LinkRoute {
    link.routes()
        .into_iter()
        .find(|route| route.current)
        .expect("a current route")
}

/// Wait until `check` holds, polling each 50ms, for at most `within`.
pub async fn until(what: &str, within: Duration, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + within;
    while !check() {
        assert!(Instant::now() < deadline, "{what}: not within {within:?}");
        sleep(Duration::from_millis(50)).await;
    }
}

/// The `i`th byte of a transfer.
fn byte(i: usize) -> u8 {
    u8::try_from(i % 251).unwrap_or_default()
}

fn data(range: std::ops::Range<usize>) -> Vec<u8> {
    range.map(byte).collect()
}

/// A stream opened on `link` and accepted on `peer`, with `first` bytes
/// already through it.
struct OpenStream {
    send: crate::BoxSendStream,
    recv: crate::BoxRecvStream,
    peer_send: crate::BoxSendStream,
    peer_recv: crate::BoxRecvStream,
    sent: usize,
}

impl OpenStream {
    async fn open(link: &Link, peer: &Link, first: usize) -> Self {
        let (mut send, recv) = link.open_bi().await.expect("open");
        send.write_all(&data(0..first)).await.expect("write");
        let (peer_send, mut peer_recv) = timeout(Duration::from_secs(20), peer.accept_bi())
            .await
            .expect("accept in time")
            .expect("accept");
        let mut received = vec![0; first];
        peer_recv
            .read_exact(&mut received)
            .await
            .expect("peer read");
        assert_eq!(received, data(0..first));
        Self {
            send,
            recv,
            peer_send,
            peer_recv,
            sent: first,
        }
    }

    /// Send `more` bytes, finish, and check the peer gets the rest intact
    /// and echoes the whole stream back (writing and reading at once, so
    /// flow control never stalls either side).
    async fn finish(self, more: usize) {
        let Self {
            mut send,
            mut recv,
            mut peer_send,
            mut peer_recv,
            sent: already,
        } = self;
        let total = already + more;
        let writer = switchy_async::task::spawn(async move {
            send.write_all(&data(already..total))
                .await
                .expect("write the rest");
            send.finish().expect("finish");
        });
        let peer = switchy_async::task::spawn(async move {
            let mut rest = Vec::new();
            peer_recv
                .read_to_end(&mut rest)
                .await
                .expect("peer reads the rest");
            assert!(rest == data(already..total), "the stream was corrupted");
            peer_send.write_all(&data(0..total)).await.expect("echo");
            peer_send.finish().expect("finish the echo");
        });
        let mut echoed = Vec::new();
        timeout(Duration::from_secs(60), recv.read_to_end(&mut echoed))
            .await
            .expect("the echo in time")
            .expect("read the echo");
        assert!(echoed == data(0..total), "the echo was corrupted");
        writer.await.expect("the writer");
        peer.await.expect("the peer");
    }
}

#[test_log::test]
fn a_p2p_link_moves_from_the_relay_to_direct_and_keeps_its_stream() {
    simulate(31, || async {
        let _relay = SimRelay::spawn("relay", None).expect("spawn the relay");
        switchy_network::partition(["a"], ["b"]);
        let (a_secret, b_secret) = (SecretKey::generate(), SecretKey::generate());
        let a_endpoint = sim_endpoint("a", &a_secret, Some("relay")).await;
        let b_endpoint = sim_endpoint("b", &b_secret, Some("relay")).await;
        let a = connector(
            a_secret,
            RoutePolicy::default(),
            vec![p2p_backend(a_endpoint)],
        );
        let b = connector(
            b_secret,
            RoutePolicy::default(),
            vec![p2p_backend(b_endpoint)],
        );

        let (link, accepted) = connect(&a, &b).await;
        assert_eq!(current(&link).backend, "p2p");
        assert!(
            current(&link).route.kind.is_relayed(),
            "{:?}",
            link.routes()
        );
        round_trip(&link, &accepted, b"over the relay").await;
        round_trip(&accepted, &link, b"and back").await;

        let stream = OpenStream::open(&link, &accepted, 64 * 1024).await;
        switchy_network::heal();
        until(
            "the link reports a direct route",
            Duration::from_secs(10),
            || {
                current(&link).route.kind == RouteKind::Direct
                    && current(&accepted).route.kind == RouteKind::Direct
            },
        )
        .await;
        stream.finish(256 * 1024).await;
        round_trip(&link, &accepted, b"direct").await;
        assert_eq!(link.routes().len(), 1, "{:?}", link.routes());
        // The route reports every path of its connection, the direct one
        // among them.
        assert!(
            current(&link)
                .paths
                .iter()
                .any(|path| path.kind == RouteKind::Direct),
            "{:?}",
            current(&link)
        );
    });
}

/// A simulated host on `node`, reached directly.
async fn host(node: &str, secret: SecretKey) -> Connector {
    let endpoint = sim_endpoint(node, &secret, None).await;
    connector(secret, RoutePolicy::default(), vec![p2p_backend(endpoint)])
}

/// A host that crashed and started again does not have its links any more. The
/// link closes soon after the host answers again, so that its users dial a new
/// one.
#[test_log::test]
fn a_link_closes_once_its_restarted_peer_answers() {
    simulate(32, || async {
        let secret = SecretKey::generate();
        let a = host("a", SecretKey::generate()).await;
        let b = host("b", secret.clone()).await;
        let (link, accepted) = connect(&a, &b).await;
        round_trip(&link, &accepted, b"before").await;

        switchy_network::node_down("b");
        drop((accepted, b));
        switchy_network::node_up("b");
        let b = host("b", secret).await;
        until("the route is gone", Duration::from_secs(60), || {
            link.routes().is_empty()
        })
        .await;
        timeout(Duration::from_secs(5), link.closed())
            .await
            .expect("the link closes once the peer answers");

        let (link, accepted) = connect(&a, &b).await;
        round_trip(&link, &accepted, b"after").await;
    });
}

/// A simulated endpoint whose first incoming connection never finishes its
/// handshake (a peer that sent its first packet and went silent).
#[derive(Clone)]
struct StallFirst {
    inner: SimEndpoint,
    stalled: Arc<std::sync::atomic::AtomicBool>,
}

struct StallIncoming {
    inner: switchy_p2p::simulator::SimIncoming,
    stall: bool,
}

#[async_trait::async_trait]
impl switchy_p2p::Incoming for StallIncoming {
    type Connection = switchy_p2p::simulator::SimConnection;

    fn remote(&self) -> switchy_p2p::IncomingAddr {
        self.inner.remote()
    }

    async fn accept(self) -> Result<Self::Connection, switchy_p2p::ConnectError> {
        if self.stall {
            std::future::pending::<()>().await;
        }
        self.inner.accept().await
    }

    fn refuse(self) {
        self.inner.refuse();
    }

    fn refuse_with(self, reason: &str) {
        self.inner.refuse_with(reason);
    }

    fn ignore(self) {
        self.inner.ignore();
    }
}

#[async_trait::async_trait]
impl switchy_p2p::Endpoint for StallFirst {
    type Connection = switchy_p2p::simulator::SimConnection;
    type Incoming = StallIncoming;

    fn id(&self) -> switchy_p2p::PeerId {
        self.inner.id()
    }

    fn addr(&self) -> switchy_p2p::PeerAddr {
        self.inner.addr()
    }

    fn status(&self) -> switchy_p2p::EndpointStatus {
        self.inner.status()
    }

    fn observer(&self) -> switchy_p2p::Observer<switchy_p2p::EndpointEvent> {
        self.inner.observer()
    }

    fn set_protocols(&self, protocols: Vec<Vec<u8>>) -> std::io::Result<()> {
        self.inner.set_protocols(protocols)
    }

    async fn online(&self) {
        self.inner.online().await;
    }

    async fn connect_with(
        &self,
        addr: &switchy_p2p::PeerAddr,
        protocol: &[u8],
        limits: &switchy_p2p::TransportLimits,
        options: switchy_p2p::DialOptions,
    ) -> Result<Self::Connection, switchy_p2p::ConnectError> {
        self.inner
            .connect_with(addr, protocol, limits, options)
            .await
    }

    async fn accept(&self) -> Option<StallIncoming> {
        let inner = self.inner.accept().await?;
        let stall = !self.stalled.swap(true, std::sync::atomic::Ordering::AcqRel);
        Some(StallIncoming { inner, stall })
    }

    async fn close(&self) {
        self.inner.close().await;
    }

    fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }
}

#[test_log::test]
fn a_stalled_inbound_handshake_holds_up_nobody_else() {
    simulate(36, || async {
        let secrets: Vec<SecretKey> = (0..3).map(|_| SecretKey::generate()).collect();
        let host = StallFirst {
            inner: sim_endpoint("host", &secrets[0], None).await,
            stalled: Arc::default(),
        };
        let host = connector(
            secrets[0].clone(),
            RoutePolicy::default(),
            vec![Arc::new(P2pBackend::new(host))],
        );
        let silent = connector(
            secrets[1].clone(),
            RoutePolicy::default(),
            vec![p2p_backend(sim_endpoint("silent", &secrets[1], None).await)],
        );
        let other = connector(
            secrets[2].clone(),
            RoutePolicy::default(),
            vec![p2p_backend(sim_endpoint("other", &secrets[2], None).await)],
        );
        let host_addr = host.addr();
        // The first peer's handshake stalls on the host...
        let stalled = {
            let (silent, host_addr) = (silent.clone(), host_addr.clone());
            switchy_async::task::spawn(async move { silent.connect(&host_addr, PROTOCOL).await })
        };
        sleep(Duration::from_secs(1)).await;
        // ...and another still links within a second.
        let link = timeout(Duration::from_secs(2), other.connect(&host_addr, PROTOCOL))
            .await
            .expect("not held up by the stalled handshake")
            .expect("a link");
        let accepted = timeout(Duration::from_secs(2), host.accept())
            .await
            .expect("accept in time")
            .expect("a link");
        assert_eq!(accepted.peer(), other.id());
        round_trip(&link, &accepted, b"past the stall").await;
        stalled.abort();
    });
}

/// A connection past the backend's handshake limit is refused, and the
/// endpoint records why: the backlog, not the application.
#[test_log::test]
fn a_busy_backend_records_why_it_refused() {
    simulate(38, || async {
        let secrets: Vec<SecretKey> = (0..3).map(|_| SecretKey::generate()).collect();
        let endpoint = StallFirst {
            inner: sim_endpoint("host", &secrets[0], None).await,
            stalled: Arc::default(),
        };
        let observer = endpoint.observer();
        let host = connector(
            secrets[0].clone(),
            RoutePolicy::default(),
            vec![Arc::new(P2pBackend::new(endpoint).with_admission(
                None,
                1,
                Duration::from_secs(600),
            ))],
        );
        let silent = connector(
            secrets[1].clone(),
            RoutePolicy::default(),
            vec![p2p_backend(sim_endpoint("silent", &secrets[1], None).await)],
        );
        let other = connector(
            secrets[2].clone(),
            RoutePolicy::default(),
            vec![p2p_backend(sim_endpoint("other", &secrets[2], None).await)],
        );
        let host_addr = host.addr();
        // The first peer's handshake stalls, holding the only slot...
        let stalled = {
            let (silent, host_addr) = (silent.clone(), host_addr.clone());
            switchy_async::task::spawn(async move { silent.connect(&host_addr, PROTOCOL).await })
        };
        sleep(Duration::from_secs(1)).await;
        // ...so the next is refused.
        let refused = timeout(Duration::from_secs(10), other.connect(&host_addr, PROTOCOL))
            .await
            .expect("refused in time");
        assert!(refused.is_err(), "connected past the limit");
        let reasons: Vec<String> = observer
            .history()
            .into_iter()
            .filter_map(|record| match record.event {
                switchy_p2p::EndpointEvent::IncomingRefused { reason, .. } => Some(reason),
                _ => None,
            })
            .collect();
        assert!(
            reasons.contains(&"busy: 1 handshakes running".to_string()),
            "{reasons:?}"
        );
        stalled.abort();
    });
}

#[cfg(feature = "tcp")]
pub mod tcp {
    use std::net::SocketAddr;

    use async_trait::async_trait;
    use switchy_network::LinkPolicy;
    use switchy_p2p::{AddrHint, ConnectError, PeerAddr, TransportLimits};

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::backend::Channel;
    use crate::link::{LinkEvent, REDIAL_INTERVAL};
    use crate::policy::Criterion;
    use crate::tcp::TcpBackend;

    /// A [`TcpBackend`] whose sockets belong to simulated network `node`,
    /// so its links can be slowed and partitioned apart from the other
    /// backends' (simulated TCP takes its node from the code that binds or
    /// connects).
    pub struct NodeTcp {
        node: String,
        inner: TcpBackend,
    }

    impl NodeTcp {
        pub async fn bind(node: &str) -> Arc<dyn Backend> {
            let addr: SocketAddr = "127.0.0.1:0".parse().expect("an address");
            let inner = switchy_network::in_node(node, TcpBackend::bind(addr))
                .await
                .expect("bind TCP");
            Arc::new(Self {
                node: node.to_string(),
                inner,
            })
        }
    }

    #[async_trait]
    impl Backend for NodeTcp {
        fn name(&self) -> &str {
            self.inner.name()
        }

        fn can_reach(&self, addr: &PeerAddr) -> bool {
            self.inner.can_reach(addr)
        }

        fn local_hints(&self) -> Vec<AddrHint> {
            self.inner.local_hints()
        }

        fn reachability(&self, addr: &PeerAddr) -> Result<Vec<AddrHint>, String> {
            self.inner.reachability(addr)
        }

        fn observer(&self) -> Option<switchy_p2p::Observer<switchy_p2p::EndpointEvent>> {
            self.inner.observer()
        }

        fn report(&self) -> crate::observe::BackendReport {
            self.inner.report()
        }

        async fn dial(
            &self,
            addr: &PeerAddr,
            protocol: &[u8],
            limits: &TransportLimits,
            context: &crate::DialContext,
        ) -> Result<Channel, ConnectError> {
            switchy_network::in_node(
                self.node.clone(),
                self.inner.dial(addr, protocol, limits, context),
            )
            .await
        }

        async fn accept(&self) -> Option<Channel> {
            self.inner.accept().await
        }

        fn set_protocols(&self, protocols: &[Vec<u8>]) -> std::io::Result<()> {
            self.inner.set_protocols(protocols)
        }

        async fn close(&self) {
            self.inner.close().await;
        }
    }

    #[test_log::test]
    fn a_tcp_link_carries_streams_and_datagrams() {
        simulate(32, || async {
            let (a_secret, b_secret) = (SecretKey::generate(), SecretKey::generate());
            let a = connector(
                a_secret,
                RoutePolicy::default(),
                vec![NodeTcp::bind("a-tcp").await],
            );
            let b = connector(
                b_secret,
                RoutePolicy::default(),
                vec![NodeTcp::bind("b-tcp").await],
            );
            let (link, accepted) = connect(&a, &b).await;
            assert_eq!(current(&link).backend, "tcp");
            assert_eq!(current(&link).route.kind, RouteKind::Direct);
            round_trip(&link, &accepted, b"over tcp").await;
            round_trip(&accepted, &link, b"and back").await;

            // Several streams at once, each echoed on its own.
            let echo = {
                let accepted = accepted.clone();
                switchy_async::task::spawn(async move {
                    while let Ok((mut send, mut recv)) = accepted.accept_bi().await {
                        switchy_async::task::spawn(async move {
                            let mut message = Vec::new();
                            recv.read_to_end(&mut message).await.expect("read");
                            send.write_all(&message).await.expect("echo");
                            send.finish().expect("finish the echo");
                        });
                    }
                })
            };
            let tasks: Vec<_> = (0..16_usize)
                .map(|i| {
                    let link = link.clone();
                    switchy_async::task::spawn(async move {
                        let message = data(i..i + 1000 * i);
                        let (mut send, mut recv) = link.open_bi().await.expect("open");
                        send.write_all(&message).await.expect("write");
                        send.finish().expect("finish");
                        let mut echoed = Vec::new();
                        recv.read_to_end(&mut echoed).await.expect("read the echo");
                        assert!(echoed == message, "stream {i} was corrupted");
                    })
                })
                .collect();
            for (i, task) in tasks.into_iter().enumerate() {
                timeout(Duration::from_secs(20), task)
                    .await
                    .unwrap_or_else(|_| panic!("stream {i} timed out"))
                    .expect("a stream round trip");
            }
            echo.abort();
            OpenStream::open(&link, &accepted, 1024)
                .await
                .finish(512 * 1024)
                .await;

            link.send_datagram(b"datagram".to_vec())
                .expect("send a datagram");
            let datagram = timeout(Duration::from_secs(5), accepted.read_datagram())
                .await
                .expect("a datagram in time")
                .expect("a datagram");
            assert_eq!(datagram, b"datagram");

            link.close(7, b"done");
            let reason = timeout(Duration::from_secs(5), accepted.closed())
                .await
                .expect("the peer sees the close");
            assert!(
                matches!(
                    reason,
                    switchy_p2p::CloseReason::ApplicationClosed { code: 7, .. }
                ),
                "{reason:?}"
            );
        });
    }

    /// Hosts "a" and "b", each with a simulated p2p endpoint and a TCP
    /// backend on node "<host>-tcp"; links prefer TCP while latencies are
    /// close.
    async fn dual_hosts() -> (Connector, Connector) {
        let policy = RoutePolicy {
            criteria: vec![
                Criterion::Latency { weight: 4.0 },
                Criterion::Prefer {
                    order: vec!["tcp".to_string()],
                    weight: 1.0,
                },
            ],
            settle: Duration::from_secs(1),
            ..RoutePolicy::default()
        };
        let (a_secret, b_secret) = (SecretKey::generate(), SecretKey::generate());
        let a_endpoint = sim_endpoint("a", &a_secret, None).await;
        let b_endpoint = sim_endpoint("b", &b_secret, None).await;
        let a = connector(
            a_secret,
            policy.clone(),
            vec![p2p_backend(a_endpoint), NodeTcp::bind("a-tcp").await],
        );
        let b = connector(
            b_secret,
            policy,
            vec![p2p_backend(b_endpoint), NodeTcp::bind("b-tcp").await],
        );
        (a, b)
    }

    /// Wait until `link` uses tcp with p2p standing by. A route the link
    /// moves away from is retired once drained, so if the link started on
    /// p2p, p2p comes back with the periodic redial.
    async fn on_tcp_with_p2p_standing_by(link: &Link, accepted: &Link) {
        until("the link settles on tcp", Duration::from_secs(20), || {
            current(link).backend == "tcp" && current(accepted).backend == "tcp"
        })
        .await;
        let standing_by = |link: &Link| {
            link.routes()
                .iter()
                .any(|route| route.backend == "p2p" && !route.current && !route.draining)
        };
        until(
            "p2p stands by",
            REDIAL_INTERVAL + Duration::from_secs(10),
            || standing_by(link) && standing_by(accepted),
        )
        .await;
    }

    /// The backends of the switches `link` reported so far.
    fn switches(link: &Link) -> Vec<String> {
        let mut switches = Vec::new();
        while let Some(event) = link.next_event().now_or_never() {
            if let Ok(LinkEvent::Switched { to, .. }) = event {
                switches.push(to.backend);
            }
        }
        switches
    }

    trait NowOrNever: Future + Sized {
        fn now_or_never(self) -> Option<Self::Output> {
            let mut future = std::pin::pin!(self);
            let waker = std::task::Waker::noop();
            match future
                .as_mut()
                .poll(&mut std::task::Context::from_waker(waker))
            {
                std::task::Poll::Ready(output) => Some(output),
                std::task::Poll::Pending => None,
            }
        }
    }

    impl<F: Future> NowOrNever for F {}

    #[test_log::test]
    fn a_slowed_backend_hands_new_streams_to_the_other_and_keeps_open_ones() {
        simulate(33, || async {
            let (a, b) = dual_hosts().await;
            let (link, accepted) = connect(&a, &b).await;
            on_tcp_with_p2p_standing_by(&link, &accepted).await;
            round_trip(&link, &accepted, b"over tcp").await;
            let _ = switches(&link);

            let stream = OpenStream::open(&link, &accepted, 32 * 1024).await;
            switchy_network::set_link_policy_symmetric(
                "a-tcp",
                "b-tcp",
                LinkPolicy::reliable()
                    .with_latency(Duration::from_millis(150), Duration::from_millis(150)),
            );
            until("the link moves to p2p", Duration::from_secs(30), || {
                current(&link).backend == "p2p" && current(&accepted).backend == "p2p"
            })
            .await;
            assert_eq!(switches(&link), ["p2p"]);
            // New streams go over p2p, while the stream opened on tcp still
            // finishes there.
            round_trip(&link, &accepted, b"over p2p").await;
            assert!(
                link.routes()
                    .iter()
                    .any(|route| route.backend == "tcp" && route.draining),
                "{:?}",
                link.routes()
            );
            stream.finish(128 * 1024).await;
            until(
                "the drained tcp route closes",
                Duration::from_secs(30),
                || link.routes().iter().all(|route| route.backend != "tcp"),
            )
            .await;
            round_trip(&accepted, &link, b"still up").await;
        });
    }

    #[test_log::test]
    fn a_failed_backend_fails_over_to_the_other_without_closing_the_link() {
        simulate(34, || async {
            let (a, b) = dual_hosts().await;
            let (link, accepted) = connect(&a, &b).await;
            on_tcp_with_p2p_standing_by(&link, &accepted).await;
            round_trip(&link, &accepted, b"over tcp").await;

            // Streams on a route that dies die with it; the link itself
            // stays up and carries new streams on the remaining route.
            switchy_network::partition(["a-tcp"], ["b-tcp"]);
            until(
                "the link fails over to p2p",
                Duration::from_secs(90),
                || current(&link).backend == "p2p" && current(&accepted).backend == "p2p",
            )
            .await;
            assert!(link.closed().now_or_never().is_none(), "the link closed");
            assert!(
                accepted.closed().now_or_never().is_none(),
                "the peer's link closed"
            );
            round_trip(&link, &accepted, b"over p2p").await;
            let stream = OpenStream::open(&accepted, &link, 4096).await;
            switchy_network::heal();
            stream.finish(64 * 1024).await;
        });
    }

    /// Both routes die; when the network comes back the dialer redials both
    /// backends, and both answer, tcp first. The later channel must join the
    /// link (as a standby, or closed as redundant with `ROUTE_RETIRED`), not
    /// be dropped: a dropped channel closes with code 0, which the peer takes
    /// as the whole link closing.
    #[test_log::test]
    fn every_channel_a_reconnect_brings_up_joins_the_link() {
        simulate(35, || async {
            let (a, b) = dual_hosts().await;
            let (link, accepted) = connect(&a, &b).await;
            on_tcp_with_p2p_standing_by(&link, &accepted).await;
            // p2p's handshakes take longer, so its redial answers after tcp's.
            switchy_network::set_link_policy_symmetric(
                "a",
                "b",
                LinkPolicy::reliable()
                    .with_latency(Duration::from_millis(100), Duration::from_millis(100)),
            );
            switchy_network::partition(["a", "a-tcp"], ["b", "b-tcp"]);
            until("both routes are lost", Duration::from_secs(120), || {
                link.routes().is_empty()
            })
            .await;
            switchy_network::heal();
            until("the link is back", Duration::from_secs(30), || {
                link.routes().iter().any(|route| route.current)
            })
            .await;
            // Well past the later channel's handshake.
            sleep(Duration::from_secs(10)).await;
            assert!(link.closed().now_or_never().is_none(), "the link closed");
            assert!(
                accepted.closed().now_or_never().is_none(),
                "the peer closed the link"
            );
            assert!(
                link.routes().iter().any(|route| route.backend == "p2p"),
                "p2p's channel did not join: {:?}",
                link.routes()
            );
            round_trip(&link, &accepted, b"after the outage").await;
            round_trip(&accepted, &link, b"both ways").await;
        });
    }
}
