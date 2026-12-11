//! `switchy_connect` on the injected backend: the Noise upgrade and multiplexed session over an
//! in-memory pipe, and a connector's link over in-memory pipe backends, every task and timer on
//! the test executor, the dialer telling the acceptor its decisions over the link included.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    collections::BTreeMap,
    future::Future,
    io,
    sync::{Arc, Mutex as StdMutex, PoisonError, atomic::Ordering},
    time::Duration,
};

use async_trait::async_trait;
use switchy_async::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    sync::{Mutex, mpsc},
    time::timeout,
};
use switchy_async_injected_tests::{TestExecutor, install, selected};
use switchy_connect::{
    Backend, Channel, Connector, ConnectorConfig, DecisionOutcome, DialContext, Link, LinkEvent,
    MeterSettings, PipeSecurity, RouteDecision, RoutePolicy, SwitchReason, testing::pipe_pair,
    upgrade,
};
use switchy_p2p::{
    AddrHint, ConnectError, PeerAddr, PeerId, RouteInfo, RouteKind, SecretKey, TransportLimits,
};

const PROTOCOL: &[u8] = b"test/1";
const SCHEME: &str = "memory";
const WITHIN: Duration = Duration::from_secs(10);

fn run<F: Future>(future: F) -> Option<(F::Output, &'static TestExecutor)> {
    if !selected() {
        return None;
    }
    let executor = install();
    let runtime = switchy_async::Builder::new().build().expect("runtime");
    Some((runtime.block_on(future), executor))
}

fn route(remote: &str) -> RouteInfo {
    RouteInfo {
        kind: RouteKind::Other {
            kind: SCHEME.into(),
        },
        remote: remote.into(),
        rtt: None,
        selected: true,
        stats: None,
        details: switchy_p2p::Details::new(),
    }
}

/// Deterministic, position-dependent bytes.
fn pattern(length: usize) -> Vec<u8> {
    (0..length)
        .map(|index| {
            #[allow(clippy::cast_possible_truncation)] // Wrapping is the point.
            let byte = (index as u32).wrapping_mul(2_654_435_761).rotate_left(7) as u8;
            byte
        })
        .collect()
}

#[test]
fn noise_upgrade_and_mux_session_over_a_pipe() {
    let Some((output, executor)) = run(async {
        let polls = install().counters.polls.load(Ordering::SeqCst);
        let dialer_key = SecretKey::generate();
        let acceptor_key = SecretKey::generate();
        let (a, b) = pipe_pair();
        let protocols = vec![PROTOCOL.to_vec()];
        let (dialer, acceptor) = switchy_async::join!(
            upgrade::dial(
                Box::new(a),
                PipeSecurity::NONE,
                route("b"),
                &dialer_key,
                acceptor_key.public(),
                PROTOCOL,
            ),
            upgrade::accept(
                Box::new(b),
                PipeSecurity::NONE,
                route("a"),
                &acceptor_key,
                &protocols,
            ),
        );
        let dialer = dialer.expect("dialer upgraded");
        let acceptor = acceptor.expect("acceptor upgraded");
        assert_eq!(acceptor.peer(), dialer_key.public());
        assert_eq!(dialer.peer(), acceptor_key.public());
        assert_eq!(acceptor.protocol(), PROTOCOL);

        // A large message both ways, so the mux's flow control and its tasks do real work.
        let data = pattern(512 * 1024);
        let echo = switchy_async::task::spawn(async move {
            let (mut send, mut recv) = acceptor.accept_bi().await.expect("accepted");
            let mut received = Vec::new();
            recv.read_to_end(&mut received).await.expect("read");
            send.write_all(&received).await.expect("echo");
            send.finish().expect("finish echo");
            // Keep the session open until the dialer has read the echo.
            let _ = acceptor.closed().await;
        });
        let (mut send, mut recv) = dialer.open_bi().await.expect("opened");
        send.write_all(&data).await.expect("write");
        send.finish().expect("finish");
        let mut echoed = Vec::new();
        timeout(WITHIN, recv.read_to_end(&mut echoed))
            .await
            .expect("echo in time")
            .expect("read echo");
        dialer.close(0, b"done");
        timeout(WITHIN, echo)
            .await
            .expect("peer closes in time")
            .expect("joined");
        (echoed == data, polls)
    }) else {
        return;
    };
    let (echoed, polls) = output;
    assert!(echoed);
    assert!(executor.counters.polls.load(Ordering::SeqCst) > polls);
}

/// The in-memory hosts pipe backends dial, by name.
#[derive(Default)]
struct Net {
    listeners: StdMutex<BTreeMap<String, mpsc::Sender<Channel>>>,
}

/// A backend handing out in-memory pipes (the connector upgrades and multiplexes them).
struct PipeBackend {
    host: String,
    net: Arc<Net>,
    incoming: Mutex<mpsc::Receiver<Channel>>,
}

impl PipeBackend {
    fn new(net: &Arc<Net>, host: &str) -> Arc<Self> {
        let (tx, rx) = mpsc::unbounded();
        net.listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host.to_owned(), tx);
        Arc::new(Self {
            host: host.to_owned(),
            net: Arc::clone(net),
            incoming: Mutex::new(rx),
        })
    }
}

#[async_trait]
impl Backend for PipeBackend {
    fn name(&self) -> &'static str {
        "pipe"
    }

    fn can_reach(&self, addr: &PeerAddr) -> bool {
        addr.hints
            .iter()
            .any(|hint| matches!(hint, AddrHint::Other { scheme, .. } if scheme == SCHEME))
    }

    fn local_hints(&self) -> Vec<AddrHint> {
        vec![AddrHint::Other {
            scheme: SCHEME.to_owned(),
            value: self.host.clone(),
        }]
    }

    async fn dial(
        &self,
        addr: &PeerAddr,
        _protocol: &[u8],
        _limits: &TransportLimits,
        _context: &DialContext,
    ) -> Result<Channel, ConnectError> {
        let host = addr
            .hints
            .iter()
            .find_map(|hint| match hint {
                AddrHint::Other { scheme, value } if scheme == SCHEME => Some(value.clone()),
                _ => None,
            })
            .ok_or_else(|| ConnectError::dial("pipe: unreachable"))?;
        let listener = self
            .net
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&host)
            .cloned()
            .ok_or_else(|| ConnectError::dial("pipe: no such host"))?;
        let (ours, theirs) = pipe_pair();
        listener
            .send(Channel::Pipe {
                pipe: Box::new(theirs),
                security: PipeSecurity::NONE,
                route: route(&self.host),
            })
            .map_err(|_| ConnectError::dial("pipe: host closed"))?;
        Ok(Channel::Pipe {
            pipe: Box::new(ours),
            security: PipeSecurity::NONE,
            route: route(&host),
        })
    }

    async fn accept(&self) -> Option<Channel> {
        self.incoming.lock().await.recv_async().await.ok()
    }

    fn set_protocols(&self, _protocols: &[Vec<u8>]) -> io::Result<()> {
        Ok(())
    }

    async fn close(&self) {
        self.net
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.host);
    }
}

fn connector(net: &Arc<Net>, host: &str) -> Connector {
    connector_with(net, host, RoutePolicy::default())
}

fn connector_with(net: &Arc<Net>, host: &str, policy: RoutePolicy) -> Connector {
    Connector::new(
        ConnectorConfig {
            secret: SecretKey::generate(),
            protocols: vec![PROTOCOL.to_vec()],
            policy,
        },
        vec![PipeBackend::new(net, host) as Arc<dyn Backend>],
    )
}

/// Opens a stream on `from`, sends `message`, and reads it back echoed by `to`.
async fn round_trip(from: &Link, to: &Link, message: &[u8]) {
    let (mut send, mut recv) = from.open_bi().await.expect("open");
    send.write_all(message).await.expect("write");
    send.finish().expect("finish");
    let (mut peer_send, mut peer_recv) = timeout(WITHIN, to.accept_bi())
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
    timeout(WITHIN, recv.read_to_end(&mut echoed))
        .await
        .expect("echo in time")
        .expect("read echo");
    assert_eq!(echoed, message);
}

#[test]
fn a_link_over_pipe_backends_carries_streams_both_ways() {
    let Some((output, executor)) = run(async {
        let timers = install().counters.timers.load(Ordering::SeqCst);
        let net = Arc::new(Net::default());
        let a = connector(&net, "a");
        let b = connector(&net, "b");
        let link = timeout(WITHIN, a.connect(&b.addr(), PROTOCOL))
            .await
            .expect("connect in time")
            .expect("connect");
        let accepted = timeout(WITHIN, b.accept())
            .await
            .expect("accept in time")
            .expect("a link");
        let peers: (PeerId, PeerId) = (link.peer(), accepted.peer());
        assert_eq!(peers, (b.id(), a.id()));
        assert_eq!(accepted.protocol(), PROTOCOL);

        round_trip(&link, &accepted, b"hello").await;
        round_trip(&accepted, &link, &pattern(256 * 1024)).await;
        let routes = link.routes();
        assert_eq!(routes.len(), 1);
        assert!(routes[0].current);
        assert_eq!(routes[0].backend, "pipe");

        link.close(0, b"done");
        let _ = timeout(WITHIN, accepted.closed())
            .await
            .expect("the peer sees the close in time");
        a.close().await;
        b.close().await;
        timers
    }) else {
        return;
    };
    // The link measures and keeps its route alive on the executor's timers.
    assert!(executor.counters.timers.load(Ordering::SeqCst) > output);
}

/// Resumable streams on the injected backend: their tasks, timers and
/// carriers all run on the test executor.
#[test]
fn resumable_streams_cross_a_link_both_ways() {
    let Some((output, executor)) = run(async {
        let spawned = install().counters.spawned.load(Ordering::SeqCst);
        let net = Arc::new(Net::default());
        let config = switchy_connect::resume::ResumeConfig::default();
        let a = connector(&net, "a").with_resume(config.clone());
        let b = connector(&net, "b").with_resume(config);
        let link = timeout(WITHIN, a.connect(&b.addr(), PROTOCOL))
            .await
            .expect("connect in time")
            .expect("connect");
        let accepted = timeout(WITHIN, b.accept())
            .await
            .expect("accept in time")
            .expect("a link");
        accepted.serve_resumable();
        let mut client = timeout(
            WITHIN,
            link.open_resumable(switchy_connect::resume::DEFAULT_KIND),
        )
        .await
        .expect("open in time")
        .expect("open");
        let (kind, mut host) = timeout(WITHIN, accepted.accept_resumable())
            .await
            .expect("accept in time")
            .expect("a stream");
        assert_eq!(kind, switchy_connect::resume::DEFAULT_KIND);
        let up = pattern(300 * 1024);
        client.write_all(&up).await.expect("write");
        client.shutdown().await.expect("finish");
        let mut received = Vec::new();
        timeout(WITHIN, host.read_to_end(&mut received))
            .await
            .expect("read in time")
            .expect("read");
        assert_eq!(received.len(), up.len());
        assert!(received == up, "the host read other bytes");
        host.write_all(b"done").await.expect("reply");
        host.shutdown().await.expect("finish reply");
        let mut reply = Vec::new();
        timeout(WITHIN, client.read_to_end(&mut reply))
            .await
            .expect("reply in time")
            .expect("read reply");
        assert_eq!(reply, b"done");
        let report = link.resumable_report();
        assert_eq!(report.kinds[0].bytes_sent, up.len() as u64);
        link.close(0, b"done");
        a.close().await;
        b.close().await;
        spawned
    }) else {
        return;
    };
    // Each stream's task and its carriers' tasks ran on the executor.
    assert!(executor.counters.spawned.load(Ordering::SeqCst) > output + 4);
}

/// The decisions `link` recorded as its own, or (`peer`) as its peer's.
fn decisions(link: &Link, peer: bool) -> Vec<RouteDecision> {
    link.observer()
        .history()
        .into_iter()
        .filter_map(|record| match record.event {
            LinkEvent::Decided { decision } if !peer => Some(decision),
            LinkEvent::PeerDecided { decision } if peer => Some(decision),
            _ => None,
        })
        .collect()
}

fn is_first(decision: &RouteDecision) -> bool {
    decision.outcome
        == DecisionOutcome::Switch {
            reason: SwitchReason::First,
        }
}

/// The dialer's decisions reach the acceptor (its decision frames, the link's newer wire), on a
/// link whose policy samples fast and tunes the throttle meter, every task and timer on the test
/// executor.
#[test]
fn the_acceptor_hears_the_dialers_decisions_with_a_tuned_meter() {
    let Some((output, executor)) = run(async {
        let ticks = install().counters.timers.load(Ordering::SeqCst);
        let policy = RoutePolicy {
            interval: Duration::from_millis(100),
            meter: MeterSettings {
                plateau_intervals: 3,
                plateau_span: 2,
                throttle_hold: Duration::from_secs(5),
                ..MeterSettings::default()
            },
            ..RoutePolicy::default()
        };
        let net = Arc::new(Net::default());
        let a = connector_with(&net, "a", policy.clone());
        let b = connector_with(&net, "b", policy);
        let link = timeout(WITHIN, a.connect(&b.addr(), PROTOCOL))
            .await
            .expect("connect in time")
            .expect("connect");
        let accepted = timeout(WITHIN, b.accept())
            .await
            .expect("accept in time")
            .expect("a link");
        round_trip(&link, &accepted, &pattern(64 * 1024)).await;
        round_trip(&accepted, &link, b"back").await;

        timeout(WITHIN, async {
            while !decisions(&accepted, true).iter().any(is_first)
                || accepted.report().peer_decision.is_none()
            {
                switchy_async::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the dialer's decisions reach the acceptor in time");

        let ours = decisions(&link, false);
        let theirs = decisions(&accepted, true);
        let first = |decisions: &[RouteDecision]| {
            decisions
                .iter()
                .find(|decision| is_first(decision))
                .map(|decision| (decision.chosen, decision.candidates.len()))
        };
        let firsts = (first(&ours), first(&theirs));

        link.close(0, b"done");
        let _ = timeout(WITHIN, accepted.closed())
            .await
            .expect("the peer sees the close in time");
        a.close().await;
        b.close().await;
        (firsts, ticks)
    }) else {
        return;
    };
    let ((ours, theirs), ticks) = output;
    assert!(ours.is_some(), "the dialer decided its first route");
    assert_eq!(theirs, ours);
    assert!(executor.counters.timers.load(Ordering::SeqCst) > ticks);
}
