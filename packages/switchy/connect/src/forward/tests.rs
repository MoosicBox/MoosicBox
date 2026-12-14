//! Forwarding: the bytes on the wire, an acceptor's answers, and nodes
//! forwarding over links on the simulated network (TCP-like streams and
//! datagrams, refusals, busy links, the fallback, a relay dying under a
//! forward), tunnels and counters.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, duplex};
use switchy_async::sync::{Mutex, mpsc};
use switchy_async::task::spawn;
use switchy_async::time::timeout;
use switchy_p2p::PeerAddr;
use switchy_p2p::simulator::{SimRelay, simulate};

use super::*;
use crate::cross_backend_tests::{current, until};
use crate::homes_tests::two_homes;
use crate::node::{Node, NodeBuilder};
use crate::node_tests::node;
use crate::pool::Dial;
use crate::test_backend::Clock;

/// How long a test waits for something that should happen.
const GUARD: Duration = Duration::from_secs(60);

// ---- The wire -------------------------------------------------------------------
//
// These bytes are what applications already speak, captured from one that
// shipped them before this module existed: they must never change.

#[test]
fn a_request_is_its_version_its_length_and_its_target() {
    let config = ForwardConfig::new();
    assert_eq!(
        config.encode_request(b"echo").unwrap(),
        [1, 0, 4, b'e', b'c', b'h', b'o']
    );
    assert_eq!(
        config.encode_request("é".as_bytes()).unwrap(),
        [1, 0, 2, 0xc3, 0xa9]
    );
    let longest = config.encode_request(&[b'x'; MAX_TARGET]).unwrap();
    assert_eq!(&longest[..3], [1, 1, 0]);
    assert_eq!(longest.len(), 3 + MAX_TARGET);
    for invalid in [&b""[..], &[b'x'; MAX_TARGET + 1]] {
        let error = config.encode_request(invalid).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "forward target must be 1..=256 bytes");
    }
    // Text targets must be UTF-8; others may be any bytes.
    assert!(config.encode_request(&[0xff]).is_ok());
    let text = ForwardConfig::new().with_text_targets(true);
    assert_eq!(
        text.encode_request(&[0xff]).unwrap_err().to_string(),
        "forward target is not UTF-8"
    );
    // Another version, for an application that speaks another.
    assert_eq!(
        ForwardConfig::new()
            .with_version(7)
            .encode_request(b"a")
            .unwrap(),
        [7, 0, 1, b'a']
    );
}

#[test]
fn refusals_are_their_code_and_reason() {
    assert_eq!(Refusal::NotFound.encode(), [1, 0, 0]);
    assert_eq!(Refusal::Forbidden.encode(), [2, 0, 0]);
    assert_eq!(Refusal::Unavailable(String::new()).encode(), [3, 0, 0]);
    assert_eq!(
        Refusal::Unavailable("down".to_owned()).encode(),
        [3, 0, 4, b'd', b'o', b'w', b'n']
    );
    assert_eq!(Refusal::Busy.encode(), [4, 0, 0]);
    assert_eq!(
        Refusal::other(18, "tea").unwrap().encode(),
        [18, 0, 3, b't', b'e', b'a']
    );
    // A reason is cut to MAX_REASON bytes on a character boundary.
    let long = Refusal::Unavailable("é".repeat(200)).encode();
    assert_eq!(&long[..3], [3, 1, 0]);
    assert_eq!(long.len(), 3 + MAX_REASON);
    assert_eq!(truncate("aé", 2), "a");
    // Codes the protocol uses are no application's.
    for code in 0..=OPEN_DATAGRAMS {
        assert_eq!(Refusal::other(code, ""), None);
    }
    for refusal in [
        Refusal::NotFound,
        Refusal::Forbidden,
        Refusal::Unavailable("connection refused".to_owned()),
        Refusal::Busy,
        Refusal::other(200, "nope").unwrap(),
    ] {
        let reason = refusal.reason().to_owned();
        assert_eq!(Refusal::from_wire(refusal.code(), reason), Some(refusal));
    }
    assert_eq!(Refusal::from_wire(OPEN, String::new()), None);
    assert_eq!(Refusal::from_wire(OPEN_DATAGRAMS, String::new()), None);
}

#[test]
fn refusals_read_as_text() {
    assert_eq!(Refusal::NotFound.to_string(), "no such target on the host");
    assert_eq!(
        Refusal::Forbidden.to_string(),
        "this device may not reach that target"
    );
    assert_eq!(
        Refusal::Unavailable(String::new()).to_string(),
        "the target is unavailable"
    );
    assert_eq!(
        Refusal::Unavailable("down".to_owned()).to_string(),
        "the target is unavailable: down"
    );
    assert_eq!(
        Refusal::Busy.to_string(),
        "the host is forwarding too many streams; try again"
    );
    assert_eq!(
        Refusal::other(18, "tea").unwrap().to_string(),
        "the host refused the target (code 18): tea"
    );
    // A peer's reason can't write escapes to a terminal.
    assert_eq!(
        Refusal::Unavailable("it's \u{1b}]52;c;x\u{7}\u{202e}".to_owned()).to_string(),
        "the target is unavailable: it's \\u{1b}]52;c;x\\u{7}\\u{202e}"
    );
}

#[test]
fn datagrams_are_framed_by_their_length() {
    assert_eq!(encode_datagram(b"abc").unwrap(), [0, 3, b'a', b'b', b'c']);
    assert_eq!(encode_datagram(b"").unwrap(), [0, 0]);
    assert_eq!(
        &encode_datagram(&vec![7; MAX_DATAGRAM]).unwrap()[..2],
        [0xff, 0xff]
    );
    assert_eq!(encode_datagram(&vec![0; MAX_DATAGRAM + 1]), None);
}

#[test_log::test(switchy_async::test)]
async fn framed_datagrams_read_back_until_the_stream_ends() {
    let frames: &[u8] = &[0, 3, b'a', b'b', b'c', 0, 0, 0, 1, b'z'];
    let mut reader = frames;
    assert_eq!(read_datagram(&mut reader).await.unwrap().unwrap(), b"abc");
    assert_eq!(read_datagram(&mut reader).await.unwrap().unwrap(), b"");
    assert_eq!(read_datagram(&mut reader).await.unwrap().unwrap(), b"z");
    assert_eq!(read_datagram(&mut reader).await.unwrap(), None);
    let mut cut: &[u8] = &[0, 3, b'a'];
    assert!(read_datagram(&mut cut).await.is_err());
}

// ---- Services ---------------------------------------------------------------------

/// Echo what `stream` reads back to it, then finish.
async fn echo(stream: DuplexStream) {
    let (mut read, mut write) = switchy_async::io::split(stream);
    let _ = switchy_async::io::copy(&mut read, &mut write).await;
    let _ = write.shutdown().await;
}

/// A datagram service answering each datagram with it, reversed.
struct Reverser {
    replies: mpsc::UnboundedSender<Vec<u8>>,
    pending: Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
}

impl Reverser {
    fn new() -> Self {
        let (replies, pending) = mpsc::unbounded_channel();
        Self {
            replies,
            pending: Mutex::new(pending),
        }
    }
}

#[async_trait]
impl DatagramSocket for Reverser {
    async fn send(&self, datagram: &[u8]) -> io::Result<()> {
        let mut reply = datagram.to_vec();
        reply.reverse();
        self.replies
            .send(reply)
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }

    async fn recv(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let reply = self
            .pending
            .lock()
            .await
            .recv()
            .await
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
        buffer[..reply.len()].copy_from_slice(&reply);
        Ok(reply.len())
    }
}

/// `echo` echoes, `udp` reverses datagrams, `secret` is forbidden, `down`
/// unavailable, `teapot` refused with an application's own code, `who`
/// answers with the requester's route and credential, and anything else
/// does not exist.
struct Services;

#[async_trait]
impl Resolver for Services {
    async fn resolve(&self, requester: &Requester, target: &[u8]) -> Result<Destination, Refusal> {
        match target {
            b"echo" => {
                let (near, far) = duplex(64 * 1024);
                drop(spawn(echo(far)));
                Ok(Destination::stream(near))
            }
            b"udp" => Ok(Destination::datagrams(Reverser::new())),
            b"secret" => Err(Refusal::Forbidden),
            b"down" => Err(Refusal::Unavailable("down".to_owned())),
            b"teapot" => Err(Refusal::other(18, "short and stout").unwrap()),
            b"who" => {
                let credential = requester
                    .credential()
                    .and_then(|credential| credential.get::<&'static str>().copied())
                    .unwrap_or("nobody");
                let answer = format!("{} {credential}", requester.route());
                let (near, mut far) = duplex(1024);
                drop(spawn(async move {
                    let _ = far.write_all(answer.as_bytes()).await;
                    let _ = far.shutdown().await;
                }));
                Ok(Destination::stream(near))
            }
            _ => Err(Refusal::NotFound),
        }
    }
}

fn services(streams: usize) -> Forwarding {
    Forwarding::new(
        Services,
        ForwardConfig::new(),
        ForwardLimits::new().with_streams(streams),
    )
}

/// What `forwarding` writes back for `request` (after which the requester
/// finishes its side).
async fn acceptor_bytes(forwarding: &Forwarding, request: &[u8]) -> (Vec<u8>, bool) {
    let (near, mut far) = duplex(64 * 1024);
    let requester = Requester::new(ForwardRoute::Plain);
    let served = forwarding.serve(near, &requester);
    let client = async {
        // A busy acceptor answers without reading the request.
        let _ = far.write_all(request).await;
        let _ = far.shutdown().await;
        let mut answer = Vec::new();
        far.read_to_end(&mut answer).await.unwrap();
        answer
    };
    let (served, answer) = switchy_async::join!(served, client);
    (answer, matches!(served, Err(ServeError::Request(_))))
}

#[test_log::test(switchy_async::test)]
async fn an_acceptor_writes_each_answer() {
    let forwarding = services(1);
    let request = |name: &str| {
        let mut request = vec![1, 0, u8::try_from(name.len()).unwrap()];
        request.extend_from_slice(name.as_bytes());
        request
    };
    let mut joined = request("echo");
    joined.extend_from_slice(b"hello");
    assert_eq!(
        acceptor_bytes(&forwarding, &joined).await,
        ([&[OPEN][..], b"hello"].concat(), false)
    );
    for (name, answer) in [
        ("nothing", vec![1, 0, 0]),
        ("secret", vec![2, 0, 0]),
        ("down", vec![3, 0, 4, b'd', b'o', b'w', b'n']),
    ] {
        assert_eq!(
            acceptor_bytes(&forwarding, &request(name)).await,
            (answer, false)
        );
    }
    let (teapot, _) = acceptor_bytes(&forwarding, &request("teapot")).await;
    assert_eq!(&teapot[..3], [18, 0, 15]);
    // A request it cannot read ends the stream unanswered.
    for unreadable in [
        &[2, 0, 4, b'e', b'c', b'h', b'o'][..],
        &[1, 0, 0],
        &[1, 1, 1],
        &[1, 0, 4, b'e'],
    ] {
        assert_eq!(
            acceptor_bytes(&forwarding, unreadable).await,
            (Vec::new(), true),
            "{unreadable:?}"
        );
    }
    // Text targets refuse other bytes as unreadable.
    let text = Forwarding::new(
        Services,
        ForwardConfig::new().with_text_targets(true),
        ForwardLimits::new(),
    );
    assert_eq!(
        acceptor_bytes(&text, &[1, 0, 1, 0xff]).await,
        (Vec::new(), true)
    );
    // Without a permit: busy, before the request is read.
    let none = services(0);
    assert_eq!(
        acceptor_bytes(&none, &request("echo")).await,
        (vec![4, 0, 0], false)
    );
    let report = forwarding.report();
    assert_eq!((report.opened, report.refused, report.busy), (1, 4, 0));
    assert_eq!(none.report().busy, 1);
}

#[test_log::test(switchy_async::test)]
async fn a_requester_reads_every_answer() {
    let config = ForwardConfig::new();
    let cases: Vec<(&[u8], Result<bool, Refusal>)> = vec![
        (&[0], Ok(false)),
        (&[5], Ok(true)),
        (&[1, 0, 0], Err(Refusal::NotFound)),
        (&[2, 0, 0], Err(Refusal::Forbidden)),
        (
            &[3, 0, 4, b'd', b'o', b'w', b'n'],
            Err(Refusal::Unavailable("down".to_owned())),
        ),
        (&[4, 0, 0], Err(Refusal::Busy)),
        (
            &[3, 0, 2, 0xff, b'x'],
            Err(Refusal::Unavailable("\u{fffd}x".to_owned())),
        ),
        (&[9, 0, 1, b'x'], Err(Refusal::other(9, "x").unwrap())),
    ];
    for (answer, expected) in cases {
        let (near, mut far) = duplex(1024);
        far.write_all(answer).await.unwrap();
        far.shutdown().await.unwrap();
        let outcome = request(near, b"echo", &config)
            .await
            .unwrap()
            .map(|forwarded| forwarded.datagrams);
        assert_eq!(outcome, expected, "{answer:?}");
        let mut written = Vec::new();
        far.read_to_end(&mut written).await.unwrap();
        assert_eq!(written, [1, 0, 4, b'e', b'c', b'h', b'o']);
    }
    let mut too_long = vec![3];
    too_long.extend_from_slice(&257_u16.to_be_bytes());
    too_long.extend(std::iter::repeat_n(b'x', 257));
    let (near, mut far) = duplex(1024);
    far.write_all(&too_long).await.unwrap();
    let error = request(near, b"echo", &config).await.unwrap_err();
    assert_eq!(error.to_string(), "forward refusal reason is too long");
}

#[test_log::test(switchy_async::test)]
async fn a_requester_gives_up_on_a_silent_acceptor() {
    let _clock = Clock::drive();
    let config = ForwardConfig::new().with_answer_timeout(Duration::from_secs(3));
    let (near, _far) = duplex(1024);
    let error = request(near, b"echo", &config).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(
        error.to_string(),
        "the host did not answer the forward request in time"
    );
}

#[test_log::test(switchy_async::test)]
async fn an_acceptor_gives_up_on_a_silent_requester() {
    let _clock = Clock::drive();
    let forwarding = Forwarding::new(
        Services,
        ForwardConfig::new().with_request_timeout(Duration::from_secs(2)),
        ForwardLimits::new(),
    );
    let (near, _far) = duplex(1024);
    let error = forwarding
        .serve(near, &Requester::new(ForwardRoute::Plain))
        .await
        .unwrap_err();
    assert!(matches!(&error, ServeError::Request(_)));
    assert_eq!(error.to_string(), "forward request timed out");
}

// ---- Nodes ------------------------------------------------------------------------

/// A node that serves forwards with [`Services`] (up to `per_link` on one
/// link) and answers every other stream by echoing it, until it closes.
async fn host(prefix: &str, per_link: Option<usize>) -> Arc<Node> {
    let node = Arc::new(
        node(
            prefix,
            switchy_p2p::SecretKey::generate(),
            two_homes(),
            |builder| {
                builder.forwarding(
                    Services,
                    ForwardLimits::new()
                        .with_per_link(per_link)
                        .with_streams(16),
                )
            },
        )
        .await,
    );
    let serving = Arc::clone(&node);
    drop(spawn(async move {
        while let Some(link) = serving.accept().await {
            let serving = Arc::clone(&serving);
            drop(spawn(async move {
                while let Some((_, stream)) = serving.accept_stream(&link).await {
                    drop(spawn(echo(stream)));
                }
            }));
        }
    }));
    node
}

/// A plain forward stream to `host`, served by its forwarding on an
/// in-memory pipe (what a plain forward connection's stream would be).
struct PipeFallback {
    host: Forwarding,
    opened: Arc<AtomicUsize>,
}

#[async_trait]
impl ForwardFallback<switchy_p2p::PeerId> for PipeFallback {
    async fn open(
        &self,
        _key: &switchy_p2p::PeerId,
        _reason: &FallbackReason,
    ) -> io::Result<Box<dyn ByteStream>> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        let (near, far) = duplex(64 * 1024);
        let host = self.host.clone();
        drop(spawn(async move {
            let requester = Requester::new(ForwardRoute::Plain)
                .with_credential(crate::admission::Credential::new("plain peer"));
            let _ = host.serve(far, &requester).await;
        }));
        Ok(Box::new(near))
    }
}

async fn client(prefix: &str, configure: impl FnOnce(NodeBuilder) -> NodeBuilder) -> Node {
    node(
        prefix,
        switchy_p2p::SecretKey::generate(),
        two_homes(),
        |builder| configure(builder.forward_config(ForwardConfig::new())),
    )
    .await
}

fn relays() -> [SimRelay; 2] {
    [
        SimRelay::spawn("relay-one", None).expect("spawn relay one"),
        SimRelay::spawn("relay-two", None).expect("spawn relay two"),
    ]
}

/// Write `message`, finish, and read what comes back to the end.
async fn round_trip(stream: &mut ForwardStream, message: &[u8]) -> Vec<u8> {
    stream.write_all(message).await.unwrap();
    stream.shutdown().await.unwrap();
    let mut echoed = Vec::new();
    timeout(GUARD, stream.read_to_end(&mut echoed))
        .await
        .expect("echoed in time")
        .unwrap();
    echoed
}

#[test_log::test]
fn a_forward_carries_bytes_both_ways_over_a_link() {
    simulate(61, || async {
        let _relays = relays();
        let host = host("h", Some(4)).await;
        let client = client("c", |builder| builder).await;
        for round in 0..3 {
            let mut forwarded = client
                .forward_to(PeerAddr::new(host.id()), b"echo")
                .await
                .expect("forwarded");
            assert!(!forwarded.datagrams);
            assert_eq!(forwarded.route(), ForwardRoute::Link);
            let message = format!("hello {round}");
            assert_eq!(
                round_trip(&mut forwarded.stream, message.as_bytes()).await,
                message.as_bytes()
            );
        }
        // Other streams of the link still reach the application.
        let link = client.connect(PeerAddr::new(host.id())).await.unwrap();
        let mut stream = link
            .open_resumable(crate::resume::DEFAULT_KIND)
            .await
            .unwrap();
        stream.write_all(b"plain").await.unwrap();
        let mut echoed = [0; 5];
        stream.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"plain");
        // The acceptor knows who asked: the link's peer, over the link.
        let mut who = client
            .forward_to(PeerAddr::new(host.id()), b"who")
            .await
            .unwrap();
        let mut answer = String::new();
        who.stream.read_to_string(&mut answer).await.unwrap();
        assert_eq!(answer, "link nobody");
        client.close(0, b"done").await;
        host.close(0, b"done").await;
    });
}

#[test_log::test]
fn a_forward_carries_datagrams_with_their_boundaries() {
    simulate(62, || async {
        let _relays = relays();
        let host = host("h", Some(4)).await;
        let client = client("c", |builder| builder).await;
        let forwarded = client
            .forward_to(PeerAddr::new(host.id()), b"udp")
            .await
            .expect("forwarded");
        assert!(forwarded.datagrams);
        let mut stream = forwarded.stream;
        // Two datagrams written at once arrive as two, each answered.
        let mut frames = encode_datagram(b"abc").unwrap();
        frames.extend(encode_datagram(b"hello").unwrap());
        stream.write_all(&frames).await.unwrap();
        for expected in [&b"cba"[..], b"olleh"] {
            let reply = timeout(GUARD, read_datagram(&mut stream))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply.as_deref(), Some(expected));
        }
        // Finishing our side ends the exchange; the acceptor finishes its own.
        stream.shutdown().await.unwrap();
        let end = timeout(GUARD, read_datagram(&mut stream))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(end, None);
        client.close(0, b"done").await;
        host.close(0, b"done").await;
    });
}

#[test_log::test]
fn refusals_come_back_as_answers_and_leave_the_link_usable() {
    simulate(63, || async {
        let _relays = relays();
        let host = host("h", Some(4)).await;
        let client = client("c", |builder| builder).await;
        let addr = PeerAddr::new(host.id());
        let refused = |target: &'static [u8]| {
            let (client, addr) = (&client, addr.clone());
            async move {
                match client.forward_to(addr, target).await {
                    Err(ForwardError::Refused(refusal)) => refusal,
                    other => panic!("{target:?} was not refused: {other:?}"),
                }
            }
        };
        assert_eq!(refused(b"missing").await, Refusal::NotFound);
        assert_eq!(refused(b"secret").await, Refusal::Forbidden);
        assert_eq!(
            refused(b"down").await,
            Refusal::Unavailable("down".to_owned())
        );
        assert_eq!(
            refused(b"teapot").await,
            Refusal::other(18, "short and stout").unwrap()
        );
        // An invalid target never reaches the acceptor.
        assert!(matches!(
            client.forward_to(addr.clone(), b"").await,
            Err(ForwardError::InvalidTarget(_))
        ));
        let mut forwarded = client.forward_to(addr, b"echo").await.unwrap();
        assert_eq!(round_trip(&mut forwarded.stream, b"still").await, b"still");
        let report = host.forwarding().unwrap().report();
        assert_eq!((report.opened, report.refused), (1, 4));
        client.close(0, b"done").await;
        host.close(0, b"done").await;
    });
}

#[test_log::test]
fn an_acceptor_out_of_permits_answers_busy() {
    simulate(64, || async {
        let _relays = relays();
        let host = Arc::new(
            node(
                "h",
                switchy_p2p::SecretKey::generate(),
                two_homes(),
                |builder| {
                    builder.forwarding(
                        Services,
                        ForwardLimits::new().with_streams(1).with_per_link(Some(4)),
                    )
                },
            )
            .await,
        );
        let serving = Arc::clone(&host);
        drop(spawn(async move {
            while let Some(link) = serving.accept().await {
                let serving = Arc::clone(&serving);
                drop(spawn(async move {
                    while serving.accept_stream(&link).await.is_some() {}
                }));
            }
        }));
        let client = client("c", |builder| builder).await;
        let addr = PeerAddr::new(host.id());
        let held = client.forward_to(addr.clone(), b"echo").await.unwrap();
        assert!(matches!(
            client.forward_to(addr.clone(), b"echo").await,
            Err(ForwardError::Refused(Refusal::Busy))
        ));
        drop(held);
        until("the permit comes back", GUARD, || {
            host.forwarding().unwrap().report().open == 0
        })
        .await;
        assert!(client.forward_to(addr, b"echo").await.is_ok());
        client.close(0, b"done").await;
        host.close(0, b"done").await;
    });
}

#[test_log::test]
fn forwards_a_link_has_no_room_for_go_to_the_fallback() {
    simulate(65, || async {
        let _relays = relays();
        let host = host("h", Some(1)).await;
        let opened = Arc::new(AtomicUsize::new(0));
        let fallback = PipeFallback {
            host: host.forwarding().unwrap().clone(),
            opened: Arc::clone(&opened),
        };
        let client = client("c", |builder| builder.forward_fallback(fallback)).await;
        let addr = PeerAddr::new(host.id());
        let first = client.forward_to(addr.clone(), b"echo").await.unwrap();
        assert_eq!(first.route(), ForwardRoute::Link);
        // The link takes one forward at once: the next goes the other way.
        let mut second = client.forward_to(addr.clone(), b"echo").await.unwrap();
        assert_eq!(second.route(), ForwardRoute::Plain);
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        assert_eq!(round_trip(&mut second.stream, b"plain").await, b"plain");
        // Without a fallback, the reason comes back.
        let alone = node(
            "d",
            switchy_p2p::SecretKey::generate(),
            two_homes(),
            |builder| builder.forward_config(ForwardConfig::new()),
        )
        .await;
        let held = alone.forward_to(addr.clone(), b"echo").await;
        // The host's link to `alone` is a link of its own, with room.
        assert!(held.is_ok());
        assert!(matches!(
            alone.forward_to(addr, b"echo").await,
            Err(ForwardError::NoFallback(FallbackReason::Busy(_)))
        ));
        drop(first);
        alone.close(0, b"done").await;
        client.close(0, b"done").await;
        host.close(0, b"done").await;
    });
}

#[test_log::test]
fn a_peer_that_takes_no_forwards_is_reached_by_the_fallback() {
    simulate(66, || async {
        let _relays = relays();
        // A peer that does not serve forwards on its links at all...
        let host = Arc::new(
            node(
                "h",
                switchy_p2p::SecretKey::generate(),
                two_homes(),
                |builder| builder,
            )
            .await,
        );
        let serving = Arc::clone(&host);
        drop(spawn(async move {
            while let Some(link) = serving.accept().await {
                let serving = Arc::clone(&serving);
                drop(spawn(async move {
                    while serving.accept_stream(&link).await.is_some() {}
                }));
            }
        }));
        // ...but forwards on its plain connections.
        let opened = Arc::new(AtomicUsize::new(0));
        let plain = services(4);
        let fallback = PipeFallback {
            host: plain.clone(),
            opened: Arc::clone(&opened),
        };
        let client = client("c", |builder| builder.forward_fallback(fallback)).await;
        let mut forwarded = client
            .forward_to(PeerAddr::new(host.id()), b"echo")
            .await
            .unwrap();
        assert_eq!(forwarded.route(), ForwardRoute::Plain);
        assert_eq!(round_trip(&mut forwarded.stream, b"hi").await, b"hi");
        let mut who = client
            .forward_to(PeerAddr::new(host.id()), b"who")
            .await
            .unwrap();
        let mut answer = String::new();
        who.stream.read_to_string(&mut answer).await.unwrap();
        assert_eq!(answer, "plain plain peer");
        assert_eq!(opened.load(Ordering::SeqCst), 2);
        let over_link = client
            .forward_over_link(
                host.id(),
                Dial::new(
                    PeerAddr::new(host.id()),
                    crate::cross_backend_tests::PROTOCOL,
                ),
                b"echo",
            )
            .await
            .unwrap();
        assert!(matches!(
            over_link,
            LinkForward::Elsewhere(FallbackReason::NotTaken)
        ));
        client.close(0, b"done").await;
        host.close(0, b"done").await;
    });
}

#[test_log::test]
fn a_forward_survives_its_relay_dying() {
    simulate(67, || async {
        let _relays = relays();
        switchy_network::partition(["h-0", "h-1"], ["c-0", "c-1"]);
        let host = host("h", Some(4)).await;
        let client = client("c", |builder| builder).await;
        let addr = PeerAddr::new(host.id());
        let mut forwarded = client.forward_to(addr.clone(), b"echo").await.unwrap();
        forwarded.stream.write_all(b"before ").await.unwrap();
        let mut echoed = [0; 7];
        timeout(GUARD, forwarded.stream.read_exact(&mut echoed))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&echoed, b"before ");
        let link = client.connect(addr).await.unwrap();
        until("a route through each home", GUARD, || {
            link.routes().len() == 2
        })
        .await;
        let dying = current(&link).backend;
        switchy_network::node_down(if dying == "one" {
            "relay-one"
        } else {
            "relay-two"
        });
        // The forward follows the link to the surviving relay.
        assert_eq!(round_trip(&mut forwarded.stream, b"after").await, b"after");
        assert_eq!(link.close_reason(), None);
        client.close(0, b"done").await;
        host.close(0, b"done").await;
    });
}

#[test_log::test]
fn forwards_are_counted_on_both_sides() {
    simulate(68, || async {
        let _relays = relays();
        let host = host("h", Some(4)).await;
        let client = client("c", |builder| builder).await;
        let addr = PeerAddr::new(host.id());
        let mut forwarded = client.forward_to(addr.clone(), b"echo").await.unwrap();
        forwarded.stream.write_all(b"12345").await.unwrap();
        let mut echoed = [0; 5];
        forwarded.stream.read_exact(&mut echoed).await.unwrap();
        let mine = forwarded.report();
        assert_eq!(
            (mine.target.as_str(), mine.bytes_sent, mine.bytes_received),
            ("echo", 5, 5)
        );
        assert_eq!(mine.to_string(), "echo over link: sent 5 B, received 5 B");
        let _ = client.forward_to(addr, b"secret").await;
        let report = client.forward_report();
        assert_eq!((report.open, report.opened, report.refused), (1, 1, 1));
        assert_eq!(
            report.to_string(),
            "forwards: 1 open, 1 opened, 1 refused (0 busy); sent 5 B, received 5 B\n  \
             echo over link: sent 5 B, received 5 B"
        );
        until("the host counted the bytes", GUARD, || {
            host.forwarding().unwrap().report().bytes_received == 5
        })
        .await;
        let theirs = host.forwarding().unwrap().report();
        assert_eq!(theirs.forwards[0].bytes_sent, 5);
        assert_eq!(theirs.forwards[0].route, ForwardRoute::Link);
        drop(forwarded);
        until("the forward ended", GUARD, || {
            client.forward_report().open == 0
        })
        .await;
        client.close(0, b"done").await;
        host.close(0, b"done").await;
    });
}

#[test]
fn reports_read_as_text() {
    let forward = ForwardReport {
        target: "api\u{1b}[2J".to_owned(),
        route: ForwardRoute::Plain,
        datagrams: true,
        bytes_sent: 1_500,
        bytes_received: 2_345_678,
    };
    assert_eq!(
        forward.to_string(),
        "api\u{fffd}[2J over plain (datagrams): sent 1.5 kB, received 2.3 MB"
    );
    let report = ForwardingReport {
        open: 1,
        opened: 7,
        refused: 3,
        busy: 2,
        bytes_sent: 999,
        bytes_received: 3_100_000_000,
        forwards: vec![forward],
    };
    assert_eq!(
        report.to_string(),
        "forwards: 1 open, 7 opened, 3 refused (2 busy); sent 999 B, received 3.1 GB\n  \
         api\u{fffd}[2J over plain (datagrams): sent 1.5 kB, received 2.3 MB"
    );
}

// ---- Tunnels ----------------------------------------------------------------------

/// A listener over in-memory pipes: [`Self::connect`] is a local program
/// connecting to it.
struct PipeListener {
    incoming: Mutex<mpsc::UnboundedReceiver<DuplexStream>>,
    connect: mpsc::UnboundedSender<DuplexStream>,
}

impl PipeListener {
    fn new() -> Self {
        let (connect, incoming) = mpsc::unbounded_channel();
        Self {
            incoming: Mutex::new(incoming),
            connect,
        }
    }

    fn connector(&self) -> impl Fn() -> DuplexStream + use<> {
        let connect = self.connect.clone();
        move || {
            let (near, far) = duplex(64 * 1024);
            let _ = connect.send(far);
            near
        }
    }
}

#[async_trait]
impl tunnel::Listener for PipeListener {
    type Stream = DuplexStream;

    async fn accept(&self) -> io::Result<DuplexStream> {
        self.incoming
            .lock()
            .await
            .recv()
            .await
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))
    }

    fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        Ok(([127, 0, 0, 1], 4000).into())
    }
}

#[test_log::test(switchy_async::test)]
async fn an_offer_relays_the_connection_with_the_token() {
    let listener = PipeListener::new();
    let connect = listener.connector();
    let (stream, mut far) = duplex(1024);
    let (offer, relay) = tunnel::offer(listener, stream, Duration::from_secs(5)).unwrap();
    assert_eq!(offer.address, ([127, 0, 0, 1], 4000).into());
    let relay = spawn(relay);
    // A stranger without the token gets nothing.
    let mut stranger = connect();
    stranger.write_all(&[0; tunnel::TOKEN_LEN]).await.unwrap();
    let mut buffer = [0; 1];
    assert_eq!(stranger.read(&mut buffer).await.unwrap(), 0);

    let mut client = connect();
    client.write_all(&offer.token).await.unwrap();
    client.write_all(b"ping").await.unwrap();
    let mut got = [0; 4];
    far.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"ping");
    far.write_all(b"pong").await.unwrap();
    client.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"pong");
    drop(client);
    drop(far);
    relay.await.unwrap().unwrap();
}

#[test_log::test(switchy_async::test)]
async fn an_unused_offer_closes() {
    let _clock = Clock::drive();
    let listener = PipeListener::new();
    let (stream, _far) = duplex(1024);
    let (_, relay) = tunnel::offer(listener, stream, Duration::from_millis(100)).unwrap();
    let error = relay.await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

#[test_log::test]
fn a_tunnel_forwards_each_local_connection() {
    simulate(69, || async {
        let _relays = relays();
        let host = host("h", Some(4)).await;
        let client = Arc::new(client("c", |builder| builder).await);
        let listener = PipeListener::new();
        let connect = listener.connector();
        let (addr, opener) = (PeerAddr::new(host.id()), Arc::clone(&client));
        let tunnel = spawn(tunnel::serve(
            listener,
            move || {
                let (client, addr) = (Arc::clone(&opener), addr.clone());
                async move {
                    match client.forward_to(addr, b"echo").await {
                        Ok(forwarded) => Ok(Ok(forwarded)),
                        Err(ForwardError::Refused(refusal)) => Ok(Err(refusal)),
                        Err(error) => Err(io::Error::other(error.to_string())),
                    }
                }
            },
            None,
        ));
        for round in 0..3 {
            let mut local = connect();
            let message = format!("local {round}");
            local.write_all(message.as_bytes()).await.unwrap();
            local.shutdown().await.unwrap();
            let mut echoed = String::new();
            timeout(GUARD, local.read_to_string(&mut echoed))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(echoed, message);
        }
        assert_eq!(client.forward_report().opened, 3);
        tunnel.abort();
        client.close(0, b"done").await;
        host.close(0, b"done").await;
    });
}
