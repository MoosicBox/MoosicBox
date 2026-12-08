//! The conformance suite: what every [`Endpoint`] implementation must do,
//! as async test functions generic over the backend.
//!
//! A backend's tests implement [`Harness`] (two endpoints that can reach each
//! other) and call each test function, or [`run_all`], on their runtime. Each
//! function panics, with a message saying what went wrong, when the backend
//! does not conform. Waits are bounded by [`TIMEOUT`] (on the runtime's
//! clock, simulated or real).
//!
//! The suite also checks what backends let callers observe (see
//! [`crate::observe`]): dials and incoming connections, refusals, closes and
//! paths are recorded as they happen, kept in the history, and seen by live
//! readers.
//!
//! ```rust,ignore
//! struct Pair;
//!
//! #[async_trait::async_trait]
//! impl switchy_p2p::conformance::Harness for Pair {
//!     type Endpoint = MyEndpoint;
//!     async fn pair(&self) -> (MyEndpoint, MyEndpoint) { /* bind two */ }
//! }
//!
//! #[test]
//! fn conforms() {
//!     runtime.block_on(switchy_p2p::conformance::run_all(&Pair));
//! }
//! ```

use std::time::Duration;

use async_trait::async_trait;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::addr::PeerAddr;
use crate::endpoint::{
    Connection, DialOptions, Endpoint, Incoming, RecvStream, SendStream, TransportLimits,
};
use crate::error::{CloseReason, ConnectStage, DatagramError, StreamError};
use crate::identity::SecretKey;
use crate::observe::{ConnectionEvent, EndpointEvent, Observed, Observer};
use crate::route::RouteInfo;

/// The protocol the suite's endpoints accept.
pub const PROTOCOL: &[u8] = b"switchy-p2p/conformance/1";

/// The longest any one step of a test may take.
pub const TIMEOUT: Duration = Duration::from_secs(120);

/// Makes endpoints for the suite.
#[async_trait]
pub trait Harness: Send + Sync {
    /// The backend's endpoint.
    type Endpoint: Endpoint;

    /// Two fresh endpoints, each able to reach the other by its
    /// [`Endpoint::addr`]. They may accept no protocols yet: tests set them.
    async fn pair(&self) -> (Self::Endpoint, Self::Endpoint);
}

type Conn<H> = <<H as Harness>::Endpoint as Endpoint>::Connection;

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    switchy_async::time::timeout(TIMEOUT, future)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

fn pattern(seed: u8, len: usize) -> Vec<u8> {
    #[allow(clippy::cast_possible_truncation)] // a repeating byte pattern
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

/// Two endpoints, the second accepting [`PROTOCOL`], and a connection
/// between them: the dialer's end, then the acceptor's.
///
/// # Panics
///
/// * If the endpoints do not connect
pub async fn connected<H: Harness>(harness: &H) -> (H::Endpoint, H::Endpoint, Conn<H>, Conn<H>) {
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let acceptor = b.clone();
    let accept = switchy_async::task::spawn(async move {
        let incoming = acceptor.accept().await.expect("an incoming connection");
        incoming.accept().await
    });
    let dialed = within(
        "connect",
        a.connect(&b.addr(), PROTOCOL, &TransportLimits::default()),
    )
    .await
    .expect("connect");
    let accepted = within("accept", accept)
        .await
        .expect("accept task")
        .expect("accept");
    (a, b, dialed, accepted)
}

/// A dial for an accepted protocol connects, and each side sees the other's
/// proven identity and the protocol.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn connect_and_accept<H: Harness>(harness: &H) {
    let (a, b, dialed, accepted) = connected(harness).await;
    assert_eq!(dialed.remote_id(), b.id(), "the dialer sees the acceptor");
    assert_eq!(accepted.remote_id(), a.id(), "the acceptor sees the dialer");
    assert_eq!(dialed.protocol(), PROTOCOL);
    assert_eq!(accepted.protocol(), PROTOCOL);
    assert_eq!(dialed.close_reason(), None);
    assert_eq!(accepted.close_reason(), None);
}

/// A dial for a protocol the peer does not accept fails with
/// [`NO_APPLICATION_PROTOCOL`](crate::NO_APPLICATION_PROTOCOL).
///
/// # Panics
///
/// * If the backend does not conform
pub async fn wrong_protocol_is_refused<H: Harness>(harness: &H) {
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let acceptor = b.clone();
    // Accepting keeps the acceptor's side running, for backends that need it.
    let accept = switchy_async::task::spawn(async move {
        while let Some(incoming) = acceptor.accept().await {
            let _ = incoming.accept().await;
        }
    });
    let Err(error) = within(
        "connect for a wrong protocol",
        a.connect(&b.addr(), b"no-such-protocol", &TransportLimits::default()),
    )
    .await
    else {
        panic!("a dial for an unaccepted protocol connected");
    };
    assert!(
        error.is_no_application_protocol(),
        "expected NO_APPLICATION_PROTOCOL, got {error:?}"
    );
    assert_eq!(error.stage, ConnectStage::Handshake);
    b.close().await;
    within("the acceptor to stop", accept)
        .await
        .expect("accept task");
}

/// A dial for an identity the peer does not have fails.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn wrong_peer_id_is_refused<H: Harness>(harness: &H) {
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let acceptor = b.clone();
    let accept = switchy_async::task::spawn(async move {
        let mut accepted = 0;
        while let Some(incoming) = acceptor.accept().await {
            if incoming.accept().await.is_ok() {
                accepted += 1;
            }
        }
        accepted
    });
    let impostor = PeerAddr {
        id: SecretKey::generate().public(),
        hints: b.addr().hints,
    };
    let result = within(
        "connect to the wrong identity",
        a.connect(&impostor, PROTOCOL, &TransportLimits::default()),
    )
    .await;
    assert!(
        result.is_err(),
        "connected to {:?} at another peer's address",
        impostor.id
    );
    b.close().await;
    let accepted = within("the acceptor to stop", accept)
        .await
        .expect("accept task");
    assert_eq!(
        accepted, 0,
        "the acceptor accepted a dial for another identity"
    );
}

/// A stream carries bytes both ways; finishing ends the peer's
/// `read_to_end`, and writing after finishing fails.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn bidirectional_round_trip<H: Harness>(harness: &H) {
    let (_a, _b, dialed, accepted) = connected(harness).await;
    let server = switchy_async::task::spawn(async move {
        let (mut send, mut recv) = accepted.accept_bi().await.expect("accept_bi");
        let mut request = vec![];
        recv.read_to_end(&mut request).await.expect("read request");
        assert_eq!(request, b"hello");
        send.write_all(b"world").await.expect("write response");
        send.finish().expect("finish response");
        send.stopped().await.expect("response delivered");
        accepted
    });
    let (mut send, mut recv) = within("open_bi", dialed.open_bi()).await.expect("open_bi");
    send.write_all(b"hello").await.expect("write request");
    send.finish().expect("finish request");
    assert!(send.finish().is_err(), "finishing twice succeeded");
    assert!(
        send.write_all(b"more").await.is_err(),
        "writing after finishing succeeded"
    );
    let mut response = vec![];
    within("read response", recv.read_to_end(&mut response))
        .await
        .expect("read response");
    assert_eq!(response, b"world");
    assert_eq!(
        within("stopped", send.stopped()).await,
        Ok(None),
        "a fully read stream reports no stop code"
    );
    within("server", server).await.expect("server task");
}

/// Several megabytes cross a stream in each direction at once, intact.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn large_transfer<H: Harness>(harness: &H) {
    const SIZE: usize = 4 * 1024 * 1024;
    let (_a, _b, dialed, accepted) = connected(harness).await;
    let server = switchy_async::task::spawn(async move {
        let (mut send, mut recv) = accepted.accept_bi().await.expect("accept_bi");
        let writer = switchy_async::task::spawn(async move {
            send.write_all(&pattern(2, SIZE))
                .await
                .expect("server write");
            send.finish().expect("server finish");
            send.stopped().await.expect("server data delivered");
        });
        let mut received = vec![];
        recv.read_to_end(&mut received).await.expect("server read");
        assert!(
            received == pattern(1, SIZE),
            "the server got corrupted data"
        );
        writer.await.expect("server writer");
        accepted
    });
    let (mut send, mut recv) = within("open_bi", dialed.open_bi()).await.expect("open_bi");
    let writer = switchy_async::task::spawn(async move {
        send.write_all(&pattern(1, SIZE))
            .await
            .expect("client write");
        send.finish().expect("client finish");
        send.stopped().await.expect("client data delivered");
    });
    let mut received = vec![];
    within("read", recv.read_to_end(&mut received))
        .await
        .expect("client read");
    assert_eq!(received.len(), SIZE);
    assert!(
        received == pattern(2, SIZE),
        "the client got corrupted data"
    );
    within("client writer", writer)
        .await
        .expect("client writer");
    within("server", server).await.expect("server task");
}

/// Many streams at once each carry their own bytes, echoed back.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn many_concurrent_streams<H: Harness>(harness: &H) {
    const STREAMS: u8 = 32;
    const SIZE: usize = 64 * 1024;
    let (_a, _b, dialed, accepted) = connected(harness).await;
    let server = switchy_async::task::spawn(async move {
        let mut echoes = vec![];
        for _ in 0..STREAMS {
            let (mut send, mut recv) = accepted.accept_bi().await.expect("accept_bi");
            echoes.push(switchy_async::task::spawn(async move {
                let mut data = vec![];
                recv.read_to_end(&mut data).await.expect("server read");
                send.write_all(&data).await.expect("server write");
                send.finish().expect("server finish");
                let _ = send.stopped().await;
            }));
        }
        for echo in echoes {
            echo.await.expect("echo task");
        }
        accepted
    });
    let mut clients = vec![];
    for index in 0..STREAMS {
        let (mut send, mut recv) = within("open_bi", dialed.open_bi()).await.expect("open_bi");
        clients.push(switchy_async::task::spawn(async move {
            let data = pattern(index, SIZE + usize::from(index));
            let writer = async {
                send.write_all(&data).await.expect("client write");
                send.finish().expect("client finish");
            };
            let mut echoed = vec![];
            let reader = recv.read_to_end(&mut echoed);
            let ((), read) = futures_join(writer, reader).await;
            read.expect("client read");
            assert!(echoed == data, "stream {index} echoed other bytes");
        }));
    }
    for client in clients {
        within("a stream's echo", client)
            .await
            .expect("client task");
    }
    within("server", server).await.expect("server task");
}

/// Run two futures concurrently on the current task.
async fn futures_join<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    let mut a_out = None;
    let mut b_out = None;
    std::future::poll_fn(|cx| {
        if a_out.is_none()
            && let std::task::Poll::Ready(out) = a.as_mut().poll(cx)
        {
            a_out = Some(out);
        }
        if b_out.is_none()
            && let std::task::Poll::Ready(out) = b.as_mut().poll(cx)
        {
            b_out = Some(out);
        }
        if a_out.is_some() && b_out.is_some() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    (
        a_out.unwrap_or_else(|| unreachable!()),
        b_out.unwrap_or_else(|| unreachable!()),
    )
}

/// `stopped` returns a future that owns what it needs.
///
/// Taken before any write, it resolves after another task wrote, finished
/// and dropped the stream; taken while the stream is held, it sees the
/// peer's stop code.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn stopped_outlives_its_stream<H: Harness>(harness: &H) {
    const SIZE: usize = 256 * 1024;
    let (_a, _b, dialed, accepted) = connected(harness).await;

    let (mut send, _recv) = within("open_bi", dialed.open_bi()).await.expect("open_bi");
    let stopped = send.stopped();
    let writer = switchy_async::task::spawn(async move {
        send.write_all(&pattern(3, SIZE)).await.expect("write");
        send.finish().expect("finish");
    });
    let (_peer_send, mut peer_recv) = within("accept_bi", accepted.accept_bi())
        .await
        .expect("accept_bi");
    let mut received = vec![];
    within("read", peer_recv.read_to_end(&mut received))
        .await
        .expect("read");
    assert!(
        received == pattern(3, SIZE),
        "the reader got corrupted data"
    );
    within("writer", writer).await.expect("writer task");
    assert_eq!(
        within("stopped after the stream was dropped", stopped).await,
        Ok(None),
        "a stopped future taken before writing did not see the stream read"
    );

    let (mut send, _recv) = within("open_bi", dialed.open_bi()).await.expect("open_bi");
    send.write_all(b"z").await.expect("write");
    let stopped = send.stopped();
    let (_peer_send, mut peer_recv) = within("accept_bi", accepted.accept_bi())
        .await
        .expect("accept_bi");
    let mut first = [0; 1];
    within("read", peer_recv.read_exact(&mut first))
        .await
        .expect("read the first byte");
    peer_recv.stop(11).expect("stop");
    assert_eq!(
        within("stopped while the stream is held", stopped).await,
        Ok(Some(11)),
        "a detached stopped future did not report the peer's code"
    );
    drop(send);
}

/// A reset's code reaches the peer's reader; a stop's code reaches the
/// peer's writer and its `stopped`.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn reset_and_stop_codes<H: Harness>(harness: &H) {
    let (_a, _b, dialed, accepted) = connected(harness).await;

    // Reset: the reader sees the code.
    let (mut send, _recv) = within("open_bi", dialed.open_bi()).await.expect("open_bi");
    send.write_all(b"x").await.expect("write");
    let (_peer_send, mut peer_recv) = within("accept_bi", accepted.accept_bi())
        .await
        .expect("accept_bi");
    let mut first = [0; 1];
    within("read", peer_recv.read_exact(&mut first))
        .await
        .expect("read the first byte");
    send.reset(42).expect("reset");
    let again = send.reset(43).expect_err("resetting twice succeeded");
    assert_eq!(
        (StreamError::of(&again), again.kind()),
        (
            Some(&StreamError::ClosedStream),
            std::io::ErrorKind::NotConnected
        ),
        "resetting twice failed with {again:?}"
    );
    let mut rest = vec![];
    let error = within("read after reset", peer_recv.read_to_end(&mut rest))
        .await
        .expect_err("read past a reset");
    assert_eq!(
        StreamError::of(&error),
        Some(&StreamError::Reset { code: 42 }),
        "the reader saw {error:?}"
    );
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::ConnectionReset,
        "a reset's kind"
    );

    // Stop: the writer sees the code.
    let (mut send, _recv) = within("open_bi", dialed.open_bi()).await.expect("open_bi");
    send.write_all(b"y").await.expect("write");
    let (_peer_send, mut peer_recv) = within("accept_bi", accepted.accept_bi())
        .await
        .expect("accept_bi");
    within("read", peer_recv.read_exact(&mut first))
        .await
        .expect("read the first byte");
    peer_recv.stop(7).expect("stop");
    assert!(peer_recv.stop(8).is_err(), "stopping twice succeeded");
    assert_eq!(
        within("stopped", send.stopped()).await,
        Ok(Some(7)),
        "stopped() did not report the peer's code"
    );
    let chunk = [0_u8; 1024];
    let error = within("writes to fail after a stop", async {
        loop {
            if let Err(e) = send.write_all(&chunk).await {
                break e;
            }
        }
    })
    .await;
    assert_eq!(
        StreamError::of(&error),
        Some(&StreamError::Stopped { code: 7 }),
        "the writer saw {error:?}"
    );
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::ConnectionReset,
        "a stop's kind"
    );
}

/// Closing a connection with a code and reason reaches the peer.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn close_reaches_the_peer<H: Harness>(harness: &H) {
    let (_a, _b, dialed, accepted) = connected(harness).await;
    let clone = dialed.clone();
    assert_eq!(clone.stable_id(), dialed.stable_id());
    clone.close(99, b"bye");
    let expected = CloseReason::ApplicationClosed {
        code: 99,
        reason: b"bye".to_vec(),
    };
    assert_eq!(within("closed", accepted.closed()).await, expected);
    assert_eq!(accepted.close_reason(), Some(expected));
    assert_eq!(dialed.close_reason(), Some(CloseReason::LocallyClosed));
    assert!(
        within("open_bi on a closed connection", accepted.open_bi())
            .await
            .is_err(),
        "opened a stream on a closed connection"
    );
}

/// Closing an endpoint ends its `accept` and marks it closed.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn endpoint_close_ends_accept<H: Harness>(harness: &H) {
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let acceptor = b.clone();
    let accept = switchy_async::task::spawn(async move { acceptor.accept().await.is_none() });
    assert!(!b.is_closed());
    b.close().await;
    assert!(b.is_closed());
    assert!(
        within("accept to end", accept).await.expect("accept task"),
        "accept returned a connection after close"
    );
    assert!(within("accept after close", b.accept()).await.is_none());
    let result = within(
        "connect to a closed endpoint",
        a.connect(&b.addr(), PROTOCOL, &TransportLimits::default()),
    )
    .await;
    assert!(result.is_err(), "connected to a closed endpoint");
}

/// Both ends report at least one route, exactly one selected, and count
/// what crossed it.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn routes_are_reported<H: Harness>(harness: &H) {
    let (_a, _b, dialed, accepted) = connected(harness).await;
    let (mut send, mut recv) = within("open_bi", dialed.open_bi()).await.expect("open_bi");
    send.write_all(b"ping").await.expect("write");
    send.finish().expect("finish");
    let (mut peer_send, mut peer_recv) = within("accept_bi", accepted.accept_bi())
        .await
        .expect("accept_bi");
    let mut data = vec![];
    within("read", peer_recv.read_to_end(&mut data))
        .await
        .expect("read");
    peer_send.finish().expect("finish");
    within("read", recv.read_to_end(&mut data))
        .await
        .expect("read");
    for (side, connection) in [("dialer", &dialed), ("acceptor", &accepted)] {
        let routes = connection.routes();
        assert!(!routes.is_empty(), "the {side} reports no route");
        assert_eq!(
            routes.iter().filter(|route| route.selected).count(),
            1,
            "the {side} must select exactly one route: {routes:?}"
        );
        if let Some(stats) = routes.iter().find(|x| x.selected).and_then(|x| x.stats) {
            assert!(
                stats.bytes_sent > 0 && stats.bytes_received > 0,
                "the {side}'s route counted nothing: {stats:?}"
            );
        }
    }
}

/// Datagrams cross when the connection carries them, and are refused past
/// the size limit (or entirely when it carries none).
///
/// # Panics
///
/// * If the backend does not conform
pub async fn datagrams<H: Harness>(harness: &H) {
    let (_a, _b, dialed, accepted) = connected(harness).await;
    let Some(limit) = dialed.max_datagram_size() else {
        assert_eq!(
            dialed.send_datagram(b"x".to_vec()),
            Err(DatagramError::Unsupported)
        );
        return;
    };
    let reader = accepted.clone();
    let read = switchy_async::task::spawn(async move { reader.read_datagram().await });
    let payload = pattern(5, limit.min(512));
    // Datagrams are unreliable: send until one arrives.
    for _ in 0..50 {
        dialed
            .send_datagram(payload.clone())
            .expect("send a datagram");
        switchy_async::time::sleep(Duration::from_millis(100)).await;
        if read.is_finished() {
            break;
        }
    }
    let received = within("a datagram", read)
        .await
        .expect("datagram task")
        .expect("read a datagram");
    assert_eq!(received, payload);
    // The limit may have grown meanwhile (path MTU discovery): use today's.
    let limit = dialed
        .max_datagram_size()
        .expect("datagrams are still supported");
    assert!(
        matches!(
            dialed.send_datagram(vec![0; limit + 1]),
            Err(DatagramError::TooLarge { .. })
        ),
        "a datagram past the limit was accepted"
    );
    dialed.close(0, b"");
    assert!(
        matches!(
            dialed.send_datagram(b"late".to_vec()),
            Err(DatagramError::Closed(_))
        ),
        "a datagram was accepted after close"
    );
}

/// The first event `matches` picks from what `observer` still holds and
/// then from what it records, waiting for it: its number and what `matches`
/// made of it.
async fn observed<E, T>(
    what: &str,
    source: &Observer<E>,
    mut matches: impl FnMut(&E) -> Option<T>,
) -> (u64, T)
where
    E: Clone + Send + std::fmt::Debug + 'static,
{
    within(what, async {
        let mut events = source.replay();
        loop {
            match events.next().await {
                Some(Ok(observed)) => {
                    if let Some(found) = matches(&observed.event) {
                        return (observed.seq, found);
                    }
                }
                Some(Err(_missed)) => {}
                None => panic!(
                    "the observer stopped recording before {what}: {:#?}",
                    source.history()
                ),
            }
        }
    })
    .await
}

/// Whether `path` is the route `route` (same kind, same remote end).
fn same_route(path: &RouteInfo, route: &RouteInfo) -> bool {
    path.kind == route.kind && path.remote == route.remote
}

/// A history numbered without gaps, oldest first, its uptimes never going
/// back.
fn assert_well_formed<E: std::fmt::Debug>(what: &str, history: &[Observed<E>]) {
    for pair in history.windows(2) {
        assert_eq!(
            pair[1].seq,
            pair[0].seq + 1,
            "{what}: the history skips or repeats events: {pair:#?}"
        );
        assert!(
            pair[1].uptime >= pair[0].uptime,
            "{what}: the history goes back in time: {pair:#?}"
        );
    }
}

/// A dial is recorded from start to success on the dialer (one attempt
/// number, the connection's stable id), and the incoming connection from
/// start to acceptance on the acceptor.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn dial_and_accept_are_observable<H: Harness>(harness: &H) {
    let (a, b, dialed, accepted) = connected(harness).await;
    let (b_id, a_id) = (b.id(), a.id());
    let (started, attempt) = observed("DialStarted", &a.observer(), |event| match event {
        EndpointEvent::DialStarted {
            attempt,
            peer,
            protocol,
            ..
        } if *peer == b_id && protocol == PROTOCOL => Some(*attempt),
        _ => None,
    })
    .await;
    let (succeeded, (connection, elapsed)) =
        observed("DialSucceeded", &a.observer(), |event| match event {
            EndpointEvent::DialSucceeded {
                attempt: number,
                connection,
                elapsed,
                ..
            } if *number == attempt => Some((*connection, *elapsed)),
            _ => None,
        })
        .await;
    assert!(started < succeeded, "the dial succeeded before it started");
    assert_eq!(
        connection,
        dialed.stable_id(),
        "DialSucceeded names another connection"
    );
    assert!(elapsed <= TIMEOUT, "the dial took {elapsed:?}");
    let history = a.observer().history();
    assert_well_formed("the dialer", &history);
    assert!(
        !history.iter().any(|observed| matches!(
            &observed.event,
            EndpointEvent::DialFailed { attempt: number, .. } if *number == attempt
        )),
        "the dial that succeeded also failed: {history:#?}"
    );

    let (accepted_seq, (attempt, peer, protocol)) =
        observed("IncomingAccepted", &b.observer(), |event| match event {
            EndpointEvent::IncomingAccepted {
                attempt,
                connection,
                peer,
                protocol,
                ..
            } if *connection == accepted.stable_id() => Some((*attempt, *peer, protocol.clone())),
            _ => None,
        })
        .await;
    assert_eq!(peer, a_id, "IncomingAccepted names another peer");
    assert_eq!(protocol, PROTOCOL);
    let (started_seq, ()) = observed("IncomingStarted", &b.observer(), |event| match event {
        EndpointEvent::IncomingStarted {
            attempt: number, ..
        } if *number == attempt => Some(()),
        _ => None,
    })
    .await;
    assert!(
        started_seq < accepted_seq,
        "the incoming connection was accepted before it started"
    );
    assert_well_formed("the acceptor", &b.observer().history());
}

/// A dial for a protocol the peer does not accept is recorded as failed on
/// the dialer, and as refused or failed on the acceptor.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn refused_protocol_is_observable<H: Harness>(harness: &H) {
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let acceptor = b.clone();
    let accept = switchy_async::task::spawn(async move {
        while let Some(incoming) = acceptor.accept().await {
            let _ = incoming.accept().await;
        }
    });
    let result = within(
        "connect for a wrong protocol",
        a.connect(&b.addr(), b"no-such-protocol", &TransportLimits::default()),
    )
    .await;
    assert!(
        result.is_err(),
        "a dial for an unaccepted protocol connected"
    );
    let (_, attempt) = observed("DialStarted", &a.observer(), |event| match event {
        EndpointEvent::DialStarted {
            attempt, protocol, ..
        } if protocol == b"no-such-protocol" => Some(*attempt),
        _ => None,
    })
    .await;
    let (_, error) = observed("DialFailed", &a.observer(), |event| match event {
        EndpointEvent::DialFailed {
            attempt: number,
            error,
            ..
        } if *number == attempt => Some(error.clone()),
        _ => None,
    })
    .await;
    assert!(
        error.is_no_application_protocol(),
        "DialFailed records {error:?}, not NO_APPLICATION_PROTOCOL"
    );
    let (ended, attempt) = observed(
        "IncomingRefused or IncomingFailed",
        &b.observer(),
        |event| match event {
            EndpointEvent::IncomingRefused { attempt, .. }
            | EndpointEvent::IncomingFailed { attempt, .. } => Some(*attempt),
            _ => None,
        },
    )
    .await;
    let (started, ()) = observed("IncomingStarted", &b.observer(), |event| match event {
        EndpointEvent::IncomingStarted {
            attempt: number, ..
        } if *number == attempt => Some(()),
        _ => None,
    })
    .await;
    assert!(started < ended, "the refusal was recorded before its start");
    let history = b.observer().history();
    assert!(
        !history
            .iter()
            .any(|observed| matches!(observed.event, EndpointEvent::IncomingAccepted { .. })),
        "a refused dial was recorded as accepted: {history:#?}"
    );
    b.close().await;
    within("the acceptor to stop", accept)
        .await
        .expect("accept task");
}

/// A closed connection records `Closed` with its reason on both sides, and
/// a closed endpoint records `Closed`.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn close_is_observable<H: Harness>(harness: &H) {
    let (a, _b, dialed, accepted) = connected(harness).await;
    dialed.close(99, b"bye");
    let expected = CloseReason::ApplicationClosed {
        code: 99,
        reason: b"bye".to_vec(),
    };
    let (_, reason) = observed(
        "the acceptor's Closed",
        &accepted.observer(),
        |event| match event {
            ConnectionEvent::Closed { reason } => Some(reason.clone()),
            _ => None,
        },
    )
    .await;
    assert_eq!(reason, expected, "the acceptor recorded another reason");
    let (_, reason) = observed(
        "the dialer's Closed",
        &dialed.observer(),
        |event| match event {
            ConnectionEvent::Closed { reason } => Some(reason.clone()),
            _ => None,
        },
    )
    .await;
    assert_eq!(
        reason,
        CloseReason::LocallyClosed,
        "the dialer recorded another reason"
    );
    a.close().await;
    observed("the endpoint's Closed", &a.observer(), |event| {
        matches!(event, EndpointEvent::Closed).then_some(())
    })
    .await;
}

/// Each side's selected route was recorded opening, and being selected.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn routes_are_observable<H: Harness>(harness: &H) {
    let (_a, _b, dialed, accepted) = connected(harness).await;
    let (mut send, mut recv) = within("open_bi", dialed.open_bi()).await.expect("open_bi");
    send.write_all(b"ping").await.expect("write");
    send.finish().expect("finish");
    let (mut peer_send, mut peer_recv) = within("accept_bi", accepted.accept_bi())
        .await
        .expect("accept_bi");
    let mut data = vec![];
    within("read", peer_recv.read_to_end(&mut data))
        .await
        .expect("read");
    peer_send.finish().expect("finish");
    within("read", recv.read_to_end(&mut data))
        .await
        .expect("read");
    for (side, connection) in [("dialer", &dialed), ("acceptor", &accepted)] {
        let routes = connection.routes();
        let selected: Vec<_> = routes.iter().filter(|route| route.selected).collect();
        assert_eq!(
            selected.len(),
            1,
            "the {side} must select exactly one route: {routes:?}"
        );
        let selected = selected[0];
        let observer = connection.observer();
        observed(
            &format!("the {side}'s PathOpened for {}", selected.remote),
            &observer,
            |event| match event {
                ConnectionEvent::PathOpened { path } if same_route(path, selected) => Some(()),
                _ => None,
            },
        )
        .await;
        let (_, after) = observed(
            &format!("the {side}'s PathSelected for {}", selected.remote),
            &observer,
            |event| match event {
                ConnectionEvent::PathSelected { to, after, .. } if same_route(to, selected) => {
                    Some(*after)
                }
                _ => None,
            },
        )
        .await;
        assert!(
            after <= TIMEOUT,
            "the {side} selected its route after {after:?}"
        );
        assert_well_formed(&format!("the {side}'s connection"), &observer.history());
    }
}

/// What was recorded stays in the history after the connections and
/// endpoints are gone.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn history_outlives_the_connection<H: Harness>(harness: &H) {
    let (a, b, dialed, accepted) = connected(harness).await;
    let (a_events, b_events) = (a.observer(), b.observer());
    let (dialed_events, accepted_events) = (dialed.observer(), accepted.observer());
    let (dialed_id, accepted_id) = (dialed.stable_id(), accepted.stable_id());
    dialed.close(1, b"done");
    within("the acceptor's close", accepted.closed()).await;
    drop((dialed, accepted));
    a.close().await;
    b.close().await;
    drop((a, b));

    let has = |history: &[Observed<EndpointEvent>], wanted: &dyn Fn(&EndpointEvent) -> bool| {
        history.iter().any(|observed| wanted(&observed.event))
    };
    let history = a_events.history();
    assert!(
        has(&history, &|event| matches!(
            event,
            EndpointEvent::DialSucceeded { connection, .. } if *connection == dialed_id
        )),
        "the dialer's history lost the dial: {history:#?}"
    );
    assert!(
        has(&history, &|event| matches!(event, EndpointEvent::Closed)),
        "the dialer's history lost its close: {history:#?}"
    );
    let history = b_events.history();
    assert!(
        has(&history, &|event| matches!(
            event,
            EndpointEvent::IncomingAccepted { connection, .. } if *connection == accepted_id
        )),
        "the acceptor's history lost the incoming connection: {history:#?}"
    );
    for (side, events) in [("dialer", &dialed_events), ("acceptor", &accepted_events)] {
        let history = events.history();
        assert!(
            history
                .iter()
                .any(|observed| matches!(observed.event, ConnectionEvent::PathOpened { .. })),
            "the {side}'s connection history lost its paths: {history:#?}"
        );
        assert!(
            history
                .iter()
                .any(|observed| matches!(observed.event, ConnectionEvent::Closed { .. })),
            "the {side}'s connection history lost its close: {history:#?}"
        );
    }
}

/// A subscription sees events as they happen and only from when it was
/// taken; a replay sees what was recorded before it.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn subscribe_and_replay<H: Harness>(harness: &H) {
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let acceptor = b.clone();
    let accept = switchy_async::task::spawn(async move {
        let mut connections = vec![];
        while let Some(incoming) = acceptor.accept().await {
            if let Ok(connection) = incoming.accept().await {
                connections.push(connection);
            }
        }
        connections.len()
    });
    let dialer = a.observer();
    let mut live = dialer.subscribe();
    let first = within(
        "connect",
        a.connect(&b.addr(), PROTOCOL, &TransportLimits::default()),
    )
    .await
    .expect("connect");
    let (started, succeeded) = within("the live DialStarted and DialSucceeded", async {
        let mut started = None;
        loop {
            let observed = match live.next().await {
                Some(Ok(observed)) => observed,
                Some(Err(_missed)) => continue,
                None => panic!("the observer stopped recording"),
            };
            match observed.event {
                EndpointEvent::DialStarted { attempt, .. } => {
                    started = Some((attempt, observed.seq));
                }
                EndpointEvent::DialSucceeded {
                    attempt,
                    connection,
                    ..
                } if connection == first.stable_id() => {
                    let started = started.expect("DialSucceeded came before DialStarted");
                    assert_eq!(started.0, attempt, "the live events are of two dials");
                    break (started, observed.seq);
                }
                _ => {}
            }
        }
    })
    .await;

    let mut late = dialer.subscribe();
    while let Some(next) = late.try_next() {
        let observed = next.expect("a fresh subscription missed events");
        assert!(
            observed.seq > succeeded,
            "a subscription saw an event from before it was taken: {observed:?}"
        );
    }
    let mut replayed = dialer.replay();
    let mut seen = vec![];
    while let Some(next) = replayed.try_next() {
        let observed = next.expect("a replay missed events");
        seen.push(observed.seq);
    }
    assert!(
        seen.contains(&started.1) && seen.contains(&succeeded),
        "a replay did not see the dial: {seen:?} of {:#?}",
        dialer.history()
    );

    let second = within(
        "connect again",
        a.connect(&b.addr(), PROTOCOL, &TransportLimits::default()),
    )
    .await
    .expect("connect again");
    within("the second dial, live", async {
        loop {
            match late.next().await {
                Some(Ok(observed)) => {
                    if let EndpointEvent::DialSucceeded { connection, .. } = observed.event
                        && connection == second.stable_id()
                    {
                        break;
                    }
                }
                Some(Err(_missed)) => {}
                None => panic!("the observer stopped recording"),
            }
        }
    })
    .await;
    drop((first, second));
    b.close().await;
    within("the acceptor to stop", accept)
        .await
        .expect("accept task");
}

/// Poll `future` once, then drop it, as a caller giving up on it at once
/// would: whether it had finished.
async fn poll_once_then_drop<F: Future>(future: F) -> bool {
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_ready())).await
}

/// A dial, and an incoming connection's handshake, whose futures are
/// dropped before they finish (a caller's timeout) are recorded as failed:
/// every start has an end in the events.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn abandoned_dial_and_accept_are_observable<H: Harness>(harness: &H) {
    // A dial the peer never answers (it does not accept), given up at once.
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let b_id = b.id();
    let finished =
        poll_once_then_drop(a.connect(&b.addr(), PROTOCOL, &TransportLimits::default())).await;
    assert!(!finished, "a dial finished in one poll");
    let (started, attempt) = observed("DialStarted", &a.observer(), |event| match event {
        EndpointEvent::DialStarted { attempt, peer, .. } if *peer == b_id => Some(*attempt),
        _ => None,
    })
    .await;
    let (failed, ()) = observed("DialFailed", &a.observer(), |event| match event {
        EndpointEvent::DialFailed {
            attempt: number, ..
        } if *number == attempt => Some(()),
        _ => None,
    })
    .await;
    assert!(started < failed, "the dial failed before it started");
    let history = a.observer().history();
    assert_well_formed("the dialer", &history);
    a.close().await;
    b.close().await;

    // An incoming connection whose handshake is given up at once.
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let dialer = a.clone();
    let b_addr = b.addr();
    let dial = switchy_async::task::spawn(async move {
        let _ = dialer
            .connect(&b_addr, PROTOCOL, &TransportLimits::default())
            .await;
    });
    let incoming = within("an incoming connection", b.accept())
        .await
        .expect("an incoming connection");
    let finished = poll_once_then_drop(incoming.accept()).await;
    assert!(!finished, "an incoming handshake finished in one poll");
    // (A lossy network may have brought earlier incoming connections, which
    // the endpoint refused on its own.)
    let (failed, attempt) = observed("IncomingFailed", &b.observer(), |event| match event {
        EndpointEvent::IncomingFailed { attempt, .. } => Some(*attempt),
        _ => None,
    })
    .await;
    let (started, ()) = observed("IncomingStarted", &b.observer(), |event| match event {
        EndpointEvent::IncomingStarted {
            attempt: number, ..
        } if *number == attempt => Some(()),
        _ => None,
    })
    .await;
    assert!(started < failed, "the handshake failed before it started");
    let history = b.observer().history();
    assert!(
        !history
            .iter()
            .any(|observed| matches!(observed.event, EndpointEvent::IncomingAccepted { .. })),
        "an abandoned handshake was recorded as accepted: {history:#?}"
    );
    dial.abort();
    a.close().await;
    b.close().await;
}

/// An incoming connection refused with a reason is recorded as refused
/// with that reason, and the dial fails.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn refusal_reason_is_observable<H: Harness>(harness: &H) {
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let acceptor = b.clone();
    let refuse = switchy_async::task::spawn(async move {
        let incoming = acceptor.accept().await.expect("an incoming connection");
        incoming.refuse_with("busy: a conformance test");
    });
    let result = within(
        "a refused connect",
        a.connect(&b.addr(), PROTOCOL, &TransportLimits::default()),
    )
    .await;
    assert!(result.is_err(), "a refused dial connected");
    within("the refusal", refuse).await.expect("refuse task");
    let (refused, (attempt, reason)) =
        observed("IncomingRefused", &b.observer(), |event| match event {
            EndpointEvent::IncomingRefused { attempt, reason } => Some((*attempt, reason.clone())),
            _ => None,
        })
        .await;
    assert_eq!(reason, "busy: a conformance test");
    let (started, ()) = observed("IncomingStarted", &b.observer(), |event| match event {
        EndpointEvent::IncomingStarted {
            attempt: number, ..
        } if *number == attempt => Some(()),
        _ => None,
    })
    .await;
    assert!(
        started < refused,
        "the refusal was recorded before its start"
    );
    a.close().await;
    b.close().await;
}

/// A dial's tag ([`DialOptions::tag`]) is recorded on its `DialStarted` and
/// on how it ended (`DialSucceeded`, `DialFailed`, abandoned too), and a
/// dial without one records none.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn dial_tags_are_observable<H: Harness>(harness: &H) {
    fn started(tag: Option<u64>) -> impl FnMut(&EndpointEvent) -> Option<u64> {
        move |event| match event {
            EndpointEvent::DialStarted {
                attempt, tag: got, ..
            } if *got == tag => Some(*attempt),
            _ => None,
        }
    }
    fn ended(attempt: u64) -> impl FnMut(&EndpointEvent) -> Option<(bool, Option<u64>)> {
        move |event| match event {
            EndpointEvent::DialSucceeded {
                attempt: number,
                tag,
                ..
            } if *number == attempt => Some((true, *tag)),
            EndpointEvent::DialFailed {
                attempt: number,
                tag,
                ..
            } if *number == attempt => Some((false, *tag)),
            _ => None,
        }
    }

    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let acceptor = b.clone();
    let accept = switchy_async::task::spawn(async move {
        while let Some(incoming) = acceptor.accept().await {
            let _ = incoming.accept().await;
        }
    });
    let limits = TransportLimits::default();
    let tagged = within(
        "a tagged connect",
        a.connect_with(&b.addr(), PROTOCOL, &limits, DialOptions::new().with_tag(7)),
    )
    .await
    .expect("a tagged connect");
    let refused = within(
        "a tagged connect for a wrong protocol",
        a.connect_with(
            &b.addr(),
            b"no-such-protocol",
            &limits,
            DialOptions::new().with_tag(8),
        ),
    )
    .await;
    assert!(
        refused.is_err(),
        "a dial for an unaccepted protocol connected"
    );
    let plain = within("a plain connect", a.connect(&b.addr(), PROTOCOL, &limits))
        .await
        .expect("a plain connect");

    for (tag, succeeded) in [(Some(7), true), (Some(8), false), (None, true)] {
        let (_, attempt) =
            observed("a DialStarted with the tag", &a.observer(), started(tag)).await;
        let (_, end) = observed("how the dial ended", &a.observer(), ended(attempt)).await;
        assert_eq!(
            end,
            (succeeded, tag),
            "dial {attempt} (tag {tag:?}) ended as (succeeded, tag) {end:?}: {:#?}",
            a.observer().history()
        );
    }
    tagged.close(0, b"done");
    plain.close(0, b"done");
    a.close().await;
    b.close().await;
    let _ = within("the acceptor", accept).await;

    // A tagged dial the peer never answers, given up at once.
    let (a, b) = harness.pair().await;
    b.set_protocols(vec![PROTOCOL.to_vec()])
        .expect("set protocols");
    let finished = poll_once_then_drop(a.connect_with(
        &b.addr(),
        PROTOCOL,
        &limits,
        DialOptions::new().with_tag(9),
    ))
    .await;
    assert!(!finished, "a dial finished in one poll");
    let (_, attempt) = observed("the abandoned DialStarted", &a.observer(), started(Some(9))).await;
    let (_, end) = observed("the abandoned dial's end", &a.observer(), ended(attempt)).await;
    assert_eq!(end, (false, Some(9)), "the abandoned dial ended as {end:?}");
    a.close().await;
    b.close().await;
}

/// Every test of the suite, in turn, each on a fresh pair.
///
/// # Panics
///
/// * If the backend does not conform
pub async fn run_all<H: Harness>(harness: &H) {
    connect_and_accept(harness).await;
    wrong_protocol_is_refused(harness).await;
    wrong_peer_id_is_refused(harness).await;
    bidirectional_round_trip(harness).await;
    large_transfer(harness).await;
    many_concurrent_streams(harness).await;
    reset_and_stop_codes(harness).await;
    stopped_outlives_its_stream(harness).await;
    close_reaches_the_peer(harness).await;
    endpoint_close_ends_accept(harness).await;
    routes_are_reported(harness).await;
    datagrams(harness).await;
    dial_and_accept_are_observable(harness).await;
    refused_protocol_is_observable(harness).await;
    close_is_observable(harness).await;
    routes_are_observable(harness).await;
    history_outlives_the_connection(harness).await;
    subscribe_and_replay(harness).await;
    abandoned_dial_and_accept_are_observable(harness).await;
    refusal_reason_is_observable(harness).await;
    dial_tags_are_observable(harness).await;
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use crate::observe::{Missed, Recorder};

    #[test_log::test(switchy_async::test)]
    async fn a_reader_behind_a_tiny_recorder_learns_what_it_missed() {
        let recorder = Recorder::new(2);
        let observer = recorder.observer();
        let mut slow = observer.subscribe();
        let mut replayed = observer.replay();
        for event in 0..5_u32 {
            recorder.record(event);
        }
        recorder.close();
        for events in [&mut slow, &mut replayed] {
            let mut got = vec![];
            while let Some(next) = events.next().await {
                got.push(next.map(|observed| observed.event));
            }
            assert_eq!(got, vec![Err(Missed { count: 3 }), Ok(3), Ok(4)]);
        }
        assert_eq!(
            observer
                .history()
                .iter()
                .map(|observed| (observed.seq, observed.event))
                .collect::<Vec<_>>(),
            vec![(3, 3), (4, 4)]
        );
        let mut late = observer.replay();
        assert_eq!(
            late.try_next().map(|next| next.map(|x| x.event)),
            Some(Ok(3))
        );
    }
}
