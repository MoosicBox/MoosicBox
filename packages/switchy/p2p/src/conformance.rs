//! The conformance suite: what every [`Endpoint`] implementation must do,
//! as async test functions generic over the backend.
//!
//! A backend's tests implement [`Harness`] (two endpoints that can reach each
//! other) and call each test function, or [`run_all`], on their runtime. Each
//! function panics, with a message saying what went wrong, when the backend
//! does not conform. Waits are bounded by [`TIMEOUT`] (on the runtime's
//! clock, simulated or real).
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
use crate::endpoint::{Connection, Endpoint, Incoming, RecvStream, SendStream, TransportLimits};
use crate::error::{CloseReason, ConnectStage, DatagramError, StreamError};
use crate::identity::SecretKey;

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
    assert!(send.reset(43).is_err(), "resetting twice succeeded");
    let mut rest = vec![];
    let error = within("read after reset", peer_recv.read_to_end(&mut rest))
        .await
        .expect_err("read past a reset");
    assert_eq!(
        StreamError::of(&error),
        Some(&StreamError::Reset { code: 42 }),
        "the reader saw {error:?}"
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
}
