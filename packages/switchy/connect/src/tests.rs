//! Tests of the pipe upgrade, the multiplexer and the TCP backend.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use pretty_assertions::{assert_eq, assert_ne};
use switchy_async::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use switchy_p2p::{
    CloseReason, ConnectError, ConnectStage, PeerId, RouteInfo, RouteKind, SecretKey, StreamError,
};

use crate::backend::{Pipe, PipeSecurity, Session};
use crate::testing::{MemoryPipe, pipe_pair};
use crate::upgrade::{self, UpgradeConfig};

const PROTOCOL: &[u8] = b"test/1";
const NOISE: PipeSecurity = PipeSecurity::NONE;
const ENCRYPTED: PipeSecurity = PipeSecurity::bound([7; 32]);
/// Encrypted, says the backend, but with nothing to bind identities to.
const UNBOUND: PipeSecurity = PipeSecurity {
    encrypted: true,
    channel_binding: None,
};

fn dialer_key() -> SecretKey {
    SecretKey::from_bytes(&[1; 32])
}

fn acceptor_key() -> SecretKey {
    SecretKey::from_bytes(&[2; 32])
}

fn route() -> RouteInfo {
    RouteInfo {
        kind: RouteKind::Other {
            kind: "memory".into(),
        },
        remote: "memory".into(),
        rtt: None,
        selected: true,
        stats: None,
        details: switchy_p2p::Details::new(),
    }
}

fn protocols() -> Vec<Vec<u8>> {
    vec![b"other/1".to_vec(), PROTOCOL.to_vec()]
}

/// Upgrade both ends of `pipes` concurrently.
async fn upgrade_pair(
    dialer: Box<dyn Pipe>,
    acceptor: Box<dyn Pipe>,
    security: PipeSecurity,
    expected: PeerId,
    protocol: &[u8],
    config: &UpgradeConfig,
) -> (
    Result<Box<dyn Session>, ConnectError>,
    Result<Box<dyn Session>, ConnectError>,
) {
    let dialer_secret = dialer_key();
    let acceptor_secret = acceptor_key();
    let protocols = protocols();
    let dial = upgrade::dial_with(
        dialer,
        security,
        route(),
        &dialer_secret,
        expected,
        protocol,
        config,
    );
    let accept = upgrade::accept_with(
        acceptor,
        security,
        route(),
        &acceptor_secret,
        &protocols,
        config,
    );
    switchy_async::join!(dial, accept)
}

async fn sessions(
    security: PipeSecurity,
    config: &UpgradeConfig,
) -> (Arc<dyn Session>, Arc<dyn Session>) {
    let (a, b) = pipe_pair();
    let (dialer, acceptor) = upgrade_pair(
        Box::new(a),
        Box::new(b),
        security,
        acceptor_key().public(),
        PROTOCOL,
        config,
    )
    .await;
    (Arc::from(dialer.unwrap()), Arc::from(acceptor.unwrap()))
}

/// Deterministic, position-dependent bytes.
fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| {
            #[allow(clippy::cast_possible_truncation)] // Wrapping is the point.
            let byte = (index as u32).wrapping_mul(2_654_435_761).rotate_left(7) as u8;
            byte ^ seed
        })
        .collect()
}

async fn echo_once(session: Arc<dyn Session>) {
    let (mut send, mut recv) = session.accept_bi().await.unwrap();
    let mut data = Vec::new();
    recv.read_to_end(&mut data).await.unwrap();
    send.write_all(&data).await.unwrap();
    send.finish().unwrap();
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
    for _ in 0..500 {
        if condition() {
            return;
        }
        switchy_async::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition never held");
}

#[switchy_async::test]
async fn a_stream_round_trips_and_both_sides_know_each_other() {
    for security in [NOISE, ENCRYPTED] {
        let (dialer, acceptor) = sessions(security, &UpgradeConfig::default()).await;
        assert_eq!(dialer.peer(), acceptor_key().public());
        assert_eq!(acceptor.peer(), dialer_key().public());
        assert_eq!(dialer.protocol(), PROTOCOL);
        assert_eq!(acceptor.protocol(), PROTOCOL);

        let echo = switchy_async::task::spawn(echo_once(acceptor.clone()));
        let (mut send, mut recv) = dialer.open_bi().await.unwrap();
        send.write_all(b"hello").await.unwrap();
        send.finish().unwrap();
        let mut reply = Vec::new();
        recv.read_to_end(&mut reply).await.unwrap();
        assert_eq!(reply, b"hello");
        echo.await.unwrap();
        // The peer read to the end.
        assert_eq!(send.stopped().await, Ok(None));
    }
}

#[switchy_async::test]
async fn many_streams_flow_while_one_reader_stalls() {
    let config = UpgradeConfig {
        stream_window: 32 * 1024,
        connection_window: 256 * 1024,
        ..UpgradeConfig::default()
    };
    let (dialer, acceptor) = sessions(NOISE, &config).await;

    // A stream whose reader does not read: its writer fills the window and waits.
    let (mut stalled_send, _stalled_recv) = dialer.open_bi().await.unwrap();
    let stalled_data = pattern(200 * 1024, 9);
    let expected = stalled_data.clone();
    let stalled_writer = switchy_async::task::spawn(async move {
        stalled_send.write_all(&stalled_data).await.unwrap();
        stalled_send.finish().unwrap();
        stalled_send
    });
    let (_stalled_reply, mut stalled_recv) = acceptor.accept_bi().await.unwrap();

    let mut echoes = Vec::new();
    for _ in 0..16 {
        echoes.push(switchy_async::task::spawn(echo_once(acceptor.clone())));
    }
    let mut clients = Vec::new();
    for index in 0..16_u8 {
        let dialer = dialer.clone();
        clients.push(switchy_async::task::spawn(async move {
            let data = pattern(48 * 1024, index);
            let (mut send, mut recv) = dialer.open_bi().await.unwrap();
            let write = async {
                send.write_all(&data).await.unwrap();
                send.finish().unwrap();
            };
            let mut reply = Vec::new();
            let read = recv.read_to_end(&mut reply);
            let ((), read) = switchy_async::join!(write, read);
            read.unwrap();
            assert_eq!(reply, data);
        }));
    }
    for client in clients {
        client.await.unwrap();
    }
    for echo in echoes {
        echo.await.unwrap();
    }
    assert!(
        !stalled_writer.is_finished(),
        "the stalled stream finished unread"
    );

    // Reading the stalled stream lets its writer finish.
    let mut received = Vec::new();
    stalled_recv.read_to_end(&mut received).await.unwrap();
    assert_eq!(received, expected);
    let stalled_send = stalled_writer.await.unwrap();
    assert_eq!(stalled_send.stopped().await, Ok(None));
}

#[switchy_async::test]
async fn a_large_transfer_arrives_intact_both_ways() {
    let (dialer, acceptor) = sessions(NOISE, &UpgradeConfig::default()).await;
    let outbound = pattern(6 * 1024 * 1024 + 17, 1);
    let inbound = pattern(3 * 1024 * 1024 + 5, 2);

    let acceptor_side = {
        let inbound = inbound.clone();
        switchy_async::task::spawn(async move {
            let (mut send, mut recv) = acceptor.accept_bi().await.unwrap();
            let write = async {
                send.write_all(&inbound).await.unwrap();
                send.finish().unwrap();
            };
            let mut received = Vec::new();
            let ((), read) = switchy_async::join!(write, recv.read_to_end(&mut received));
            read.unwrap();
            (received, acceptor)
        })
    };
    let (mut send, mut recv) = dialer.open_bi().await.unwrap();
    let write = async {
        send.write_all(&outbound).await.unwrap();
        send.finish().unwrap();
    };
    let mut received = Vec::new();
    let ((), read) = switchy_async::join!(write, recv.read_to_end(&mut received));
    read.unwrap();
    assert!(received == inbound, "inbound data differs");
    let (at_acceptor, _acceptor) = acceptor_side.await.unwrap();
    assert!(at_acceptor == outbound, "outbound data differs");

    let stats = dialer.routes()[0].stats.unwrap();
    assert!(stats.bytes_sent > outbound.len() as u64);
    assert!(stats.bytes_received > inbound.len() as u64);
}

#[switchy_async::test]
async fn a_peer_with_another_identity_is_rejected() {
    for security in [NOISE, ENCRYPTED] {
        let (a, b) = pipe_pair();
        let impostor_expected = SecretKey::from_bytes(&[3; 32]).public();
        let (dialer, acceptor) = upgrade_pair(
            Box::new(a),
            Box::new(b),
            security,
            impostor_expected,
            PROTOCOL,
            &UpgradeConfig::default(),
        )
        .await;
        let error = dialer.err().expect("dialing the wrong peer succeeded");
        assert_eq!(error.stage, ConnectStage::Handshake);
        assert!(error.message.contains("not"), "{error}");
        assert!(acceptor.is_err(), "the acceptor kept a session with nobody");
    }
}

#[switchy_async::test]
async fn an_unknown_protocol_is_refused() {
    for security in [NOISE, ENCRYPTED] {
        let (a, b) = pipe_pair();
        let (dialer, acceptor) = upgrade_pair(
            Box::new(a),
            Box::new(b),
            security,
            acceptor_key().public(),
            b"nobody-speaks-this",
            &UpgradeConfig::default(),
        )
        .await;
        let error = dialer.err().expect("an unknown protocol was accepted");
        assert!(error.is_no_application_protocol(), "{error:?}");
        assert!(acceptor.is_err());
    }
}

/// Flips one byte the wrapped pipe writes, at `at`.
struct Tamper {
    inner: MemoryPipe,
    written: usize,
    at: usize,
}

impl AsyncRead for Tamper {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Tamper {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut bytes = buf.to_vec();
        let start = self.written;
        if (start..start + bytes.len()).contains(&self.at) {
            bytes[self.at - start] ^= 0x40;
        }
        let result = Pin::new(&mut self.inner).poll_write(cx, &bytes);
        if let Poll::Ready(Ok(written)) = result {
            self.written += written;
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[switchy_async::test]
async fn tampered_ciphertext_is_detected_not_delivered() {
    let (a, b) = pipe_pair();
    let tampered = Tamper {
        inner: a,
        written: 0,
        at: 20_000,
    };
    let (dialer, acceptor) = upgrade_pair(
        Box::new(tampered),
        Box::new(b),
        NOISE,
        acceptor_key().public(),
        PROTOCOL,
        &UpgradeConfig::default(),
    )
    .await;
    let (dialer, acceptor) = (dialer.unwrap(), acceptor.unwrap());
    let data = pattern(100_000, 4);
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    // The first kilobyte arrives intact (the flip is further on)...
    send.write_all(&data[..1000]).await.unwrap();
    let (_reply, mut recv) = acceptor.accept_bi().await.unwrap();
    let mut first = vec![0; 1000];
    recv.read_exact(&mut first).await.unwrap();
    assert_eq!(first, data[..1000]);
    // ...the rest crosses it. The write may fail once the session closes;
    // what matters is what the reader gets.
    let _ = send.write_all(&data[1000..]).await;

    let mut received = first;
    let mut chunk = [0; 4096];
    let error = loop {
        match recv.read(&mut chunk).await {
            Ok(0) => panic!("the stream ended cleanly past tampering"),
            Ok(read) => received.extend_from_slice(&chunk[..read]),
            Err(error) => break error,
        }
    };
    assert_ne!(error.kind(), io::ErrorKind::UnexpectedEof, "{error}");
    assert!(received.len() < data.len());
    assert!(
        received == data[..received.len()],
        "tampered bytes were delivered"
    );
    assert!(
        matches!(acceptor.closed().await, CloseReason::TransportError { .. }),
        "{:?}",
        acceptor.close_reason()
    );
    assert!(
        matches!(dialer.closed().await, CloseReason::ConnectionClosed { .. }),
        "{:?}",
        dialer.close_reason()
    );
}

/// Records every byte the wrapped pipe writes.
struct Tap {
    inner: MemoryPipe,
    seen: Arc<Mutex<Vec<u8>>>,
}

impl AsyncRead for Tap {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Tap {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(written)) = result {
            self.seen.lock().unwrap().extend_from_slice(&buf[..written]);
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn tapped_transfer(security: PipeSecurity, marker: &[u8]) -> Vec<u8> {
    let (a, b) = pipe_pair();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let tap = Tap {
        inner: a,
        seen: seen.clone(),
    };
    let (dialer, acceptor) = upgrade_pair(
        Box::new(tap),
        Box::new(b),
        security,
        acceptor_key().public(),
        PROTOCOL,
        &UpgradeConfig::default(),
    )
    .await;
    let (dialer, acceptor) = (dialer.unwrap(), acceptor.unwrap());
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    send.write_all(marker).await.unwrap();
    send.finish().unwrap();
    let (_reply, mut recv) = acceptor.accept_bi().await.unwrap();
    let mut received = Vec::new();
    recv.read_to_end(&mut received).await.unwrap();
    assert_eq!(received, marker);
    let seen = seen.lock().unwrap();
    seen.clone()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[switchy_async::test]
async fn an_encrypted_pipe_skips_noise_but_still_proves_identity() {
    let marker = b"plaintext-marker-0123456789";
    // On an encrypted, bound pipe, the connector adds no encryption of its
    // own...
    let seen = tapped_transfer(ENCRYPTED, marker).await;
    assert!(contains(&seen, marker));
    // ...but without a channel binding it trusts no pipe's encryption.
    let seen = tapped_transfer(UNBOUND, marker).await;
    assert!(!contains(&seen, marker));
    // ...and on a plain one, nothing of the payload shows.
    let seen = tapped_transfer(NOISE, marker).await;
    assert!(!contains(&seen, marker));
    assert!(
        !contains(&seen, PROTOCOL),
        "the protocol name went in the clear"
    );
    // Identity is proven either way (see the wrong-identity test); and a
    // signature from another key is refused here too.
    let (a, b) = pipe_pair();
    let (dialer, _acceptor) = upgrade_pair(
        Box::new(a),
        Box::new(b),
        ENCRYPTED,
        dialer_key().public(),
        PROTOCOL,
        &UpgradeConfig::default(),
    )
    .await;
    assert!(dialer.is_err());
}

/// A party in the middle holding one encrypted pipe to each side (where
/// the pipes' encryption ends at it, as at a relay terminating TLS) relays
/// the identity handshake unchanged: the two pipes' channel bindings differ,
/// so the proofs from one do not verify on the other and both sides refuse.
#[switchy_async::test]
async fn relayed_proofs_fail_across_pipes_with_different_bindings() {
    let (dialer_end, relay_left) = pipe_pair();
    let (relay_right, acceptor_end) = pipe_pair();
    // The relay forwards bytes both ways, unchanged.
    let relay = switchy_async::task::spawn(async move {
        let (mut left_read, mut left_write) = switchy_async::io::split(relay_left);
        let (mut right_read, mut right_write) = switchy_async::io::split(relay_right);
        // Each direction ends the other pipe when its own ends, so a side
        // that gives up ends the other's handshake at once.
        let forward = async {
            let _ = switchy_async::io::copy(&mut left_read, &mut right_write).await;
            let _ = right_write.shutdown().await;
        };
        let back = async {
            let _ = switchy_async::io::copy(&mut right_read, &mut left_write).await;
            let _ = left_write.shutdown().await;
        };
        switchy_async::join!(forward, back);
    });
    let dialer_secret = dialer_key();
    let acceptor_secret = acceptor_key();
    let accepted = protocols();
    let config = UpgradeConfig {
        handshake_timeout: Duration::from_secs(5),
        ..UpgradeConfig::default()
    };
    let dial = upgrade::dial_with(
        Box::new(dialer_end),
        PipeSecurity::bound([1; 32]),
        route(),
        &dialer_secret,
        acceptor_secret.public(),
        PROTOCOL,
        &config,
    );
    let accept = upgrade::accept_with(
        Box::new(acceptor_end),
        PipeSecurity::bound([2; 32]),
        route(),
        &acceptor_secret,
        &accepted,
        &config,
    );
    let (dialed, accepted) = switchy_async::join!(dial, accept);
    assert!(dialed.is_err(), "the dialer accepted relayed proofs");
    assert!(accepted.is_err(), "the acceptor accepted relayed proofs");
    relay.abort();
}

/// `stopped` is detached from its stream: taken before writing, it resolves
/// once the peer read everything, after the stream was moved away, finished
/// and dropped.
#[switchy_async::test]
async fn stopped_outlives_its_stream() {
    let (dialer, acceptor) = sessions(NOISE, &UpgradeConfig::default()).await;
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    let stopped = send.stopped();
    let writer = switchy_async::task::spawn(async move {
        send.write_all(&pattern(100_000, 5)).await.unwrap();
        send.finish().unwrap();
    });
    let (_peer_send, mut peer_recv) = acceptor.accept_bi().await.unwrap();
    let mut received = Vec::new();
    peer_recv.read_to_end(&mut received).await.unwrap();
    assert_eq!(received.len(), 100_000);
    assert_eq!(received, pattern(100_000, 5));
    writer.await.unwrap();
    assert_eq!(stopped.await, Ok(None));
}

/// A stream limit meant as "unlimited" must not overflow the check of how
/// far a peer's stream ids may skip ahead.
#[switchy_async::test]
async fn an_unbounded_stream_limit_does_not_overflow() {
    let config = UpgradeConfig {
        max_incoming_streams: u32::MAX,
        ..UpgradeConfig::default()
    };
    let (dialer, acceptor) = sessions(NOISE, &config).await;
    let echo = switchy_async::task::spawn(echo_once(acceptor.clone()));
    let (mut send, mut recv) = dialer.open_bi().await.unwrap();
    send.write_all(b"unbounded").await.unwrap();
    send.finish().unwrap();
    let mut echoed = Vec::new();
    recv.read_to_end(&mut echoed).await.unwrap();
    assert_eq!(echoed, b"unbounded");
    echo.await.unwrap();
    assert!(dialer.close_reason().is_none());
    assert!(acceptor.close_reason().is_none());
}

/// Transport limits map onto the session's windows without growing them:
/// the connection window is `receive_window`, the stream window
/// `stream_receive_window`, never above the connection's.
#[test]
fn transport_limits_set_the_session_windows() {
    let limits = switchy_p2p::TransportLimits {
        receive_window: Some(1 << 20),
        stream_receive_window: Some(1 << 22),
        ..switchy_p2p::TransportLimits::default()
    };
    let config = UpgradeConfig::default().with_limits(&limits);
    assert_eq!(config.connection_window, 1 << 20);
    assert_eq!(config.stream_window, 1 << 20);
    let limits = switchy_p2p::TransportLimits {
        stream_receive_window: Some(64 * 1024),
        ..switchy_p2p::TransportLimits::default()
    };
    let config = UpgradeConfig::default().with_limits(&limits);
    assert_eq!(config.stream_window, 64 * 1024);
    assert_eq!(
        config.connection_window,
        UpgradeConfig::default().connection_window
    );
}

#[switchy_async::test]
async fn finish_reset_stop_and_stopped_behave_as_documented() {
    let (dialer, acceptor) = sessions(NOISE, &UpgradeConfig::default()).await;

    // finish: the peer reads to the end; stopped() reports it read everything.
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    send.write_all(b"done").await.unwrap();
    send.finish().unwrap();
    assert_closed_stream(&send.finish().unwrap_err(), "finished twice");
    assert_closed_stream(&send.reset(1).unwrap_err(), "reset after finish");
    assert_closed_stream(
        &send.write_all(b"more").await.unwrap_err(),
        "wrote after finish",
    );
    let (_peer_send, mut peer_recv) = acceptor.accept_bi().await.unwrap();
    let mut data = Vec::new();
    peer_recv.read_to_end(&mut data).await.unwrap();
    assert_eq!(data, b"done");
    assert_eq!(send.stopped().await, Ok(None));
    assert_closed_stream(&peer_recv.stop(3).unwrap_err(), "stopped a finished stream");

    // reset: the peer's reads fail with the code.
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    send.write_all(b"partial").await.unwrap();
    send.reset(7).unwrap();
    assert_closed_stream(&send.reset(7).unwrap_err(), "reset twice");
    assert_closed_stream(&send.finish().unwrap_err(), "finished after reset");
    let (_peer_send, mut peer_recv) = acceptor.accept_bi().await.unwrap();
    let mut buffer = Vec::new();
    let error = peer_recv.read_to_end(&mut buffer).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    assert_eq!(
        StreamError::of(&error),
        Some(&StreamError::Reset { code: 7 })
    );

    // stop: the writer learns the code; its writes fail.
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    send.write_all(b"unwanted").await.unwrap();
    let (_peer_send, mut peer_recv) = acceptor.accept_bi().await.unwrap();
    peer_recv.stop(9).unwrap();
    assert_closed_stream(&peer_recv.stop(9).unwrap_err(), "stopped twice");
    let mut byte = [0];
    assert_closed_stream(
        &peer_recv.read(&mut byte).await.unwrap_err(),
        "read after stop",
    );
    assert_eq!(send.stopped().await, Ok(Some(9)));
    let error = send.write_all(b"more").await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    assert_eq!(
        StreamError::of(&error),
        Some(&StreamError::Stopped { code: 9 })
    );

    // Dropping a stream unread stops it with code 0.
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    send.write_all(b"ignored").await.unwrap();
    let (_peer_send, peer_recv) = acceptor.accept_bi().await.unwrap();
    drop(peer_recv);
    assert_eq!(send.stopped().await, Ok(Some(0)));

    // A stream the acceptor opens works the same way back.
    let (mut send, _recv) = acceptor.open_bi().await.unwrap();
    send.write_all(b"from the acceptor").await.unwrap();
    send.finish().unwrap();
    let (_peer_send, mut peer_recv) = dialer.accept_bi().await.unwrap();
    let mut data = Vec::new();
    peer_recv.read_to_end(&mut data).await.unwrap();
    assert_eq!(data, b"from the acceptor");
}

#[switchy_async::test]
async fn a_close_reaches_the_peer_with_its_code_and_reason() {
    let (dialer, acceptor) = sessions(ENCRYPTED, &UpgradeConfig::default()).await;
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    send.write_all(b"before").await.unwrap();
    let (_peer_send, mut peer_recv) = acceptor.accept_bi().await.unwrap();
    let mut before = [0; 6];
    peer_recv.read_exact(&mut before).await.unwrap();

    dialer.close(42, b"bye");
    assert_eq!(dialer.close_reason(), Some(CloseReason::LocallyClosed));
    assert_eq!(
        acceptor.closed().await,
        CloseReason::ApplicationClosed {
            code: 42,
            reason: b"bye".to_vec()
        }
    );
    assert_eq!(dialer.closed().await, CloseReason::LocallyClosed);
    assert!(dialer.open_bi().await.is_err());
    assert!(acceptor.accept_bi().await.is_err());
    let error = send.write_all(b"after").await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
    assert_eq!(
        StreamError::of(&error),
        Some(&StreamError::ConnectionLost(CloseReason::LocallyClosed))
    );
    let error = peer_recv.read(&mut before).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
    assert_eq!(
        StreamError::of(&error),
        Some(&StreamError::ConnectionLost(
            CloseReason::ApplicationClosed {
                code: 42,
                reason: b"bye".to_vec()
            }
        ))
    );
    assert!(send.stopped().await.is_err());
}

/// The kind of a stream this side already finished, reset or stopped, as
/// on a p2p stream (see `switchy_p2p::StreamError::io_kind`).
#[track_caller]
fn assert_closed_stream(error: &io::Error, what: &str) {
    assert_eq!(
        (error.kind(), StreamError::of(error)),
        (
            io::ErrorKind::NotConnected,
            Some(&StreamError::ClosedStream)
        ),
        "{what}: {error:?}"
    );
}

// It waits on the clock.
#[switchy_async::test(real_time)]
async fn dropping_every_handle_closes_the_session() {
    let (dialer, acceptor) = sessions(NOISE, &UpgradeConfig::default()).await;
    let (send, recv) = dialer.open_bi().await.unwrap();
    drop(dialer);
    // A stream keeps the session open...
    switchy_async::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(acceptor.close_reason(), None);
    // ...until it goes too.
    drop((send, recv));
    assert_eq!(
        acceptor.closed().await,
        CloseReason::ApplicationClosed {
            code: 0,
            reason: Vec::new()
        }
    );
}

/// A pipe that can be cut: reads end, writes fail.
struct Severable {
    inner: MemoryPipe,
    cut: Arc<AtomicBool>,
}

impl AsyncRead for Severable {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.cut.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Severable {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.cut.load(Ordering::SeqCst) {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[switchy_async::test]
async fn a_pipe_ending_without_a_close_resets_the_session() {
    let (a, b) = pipe_pair();
    let cut = Arc::new(AtomicBool::new(false));
    let (dialer, acceptor) = upgrade_pair(
        Box::new(a),
        Box::new(Severable {
            inner: b,
            cut: cut.clone(),
        }),
        NOISE,
        acceptor_key().public(),
        PROTOCOL,
        &UpgradeConfig::default(),
    )
    .await;
    let (dialer, acceptor) = (dialer.unwrap(), acceptor.unwrap());
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    send.write_all(b"x").await.unwrap();
    let peer_halves = acceptor.accept_bi().await.unwrap();
    cut.store(true, Ordering::SeqCst);
    // The acceptor's side is cut: its next ping write fails, and its pipe
    // end drops, which the dialer sees as the pipe ending.
    let _ = acceptor.send_datagram(b"ping".to_vec());
    assert!(
        matches!(
            acceptor.closed().await,
            CloseReason::TransportError { .. } | CloseReason::Reset
        ),
        "{:?}",
        acceptor.close_reason()
    );
    drop((acceptor, peer_halves));
    assert_eq!(dialer.closed().await, CloseReason::Reset);
}

// It waits on the clock.
#[switchy_async::test(real_time)]
async fn a_silent_peer_times_out() {
    let config = UpgradeConfig {
        idle_timeout: Some(Duration::from_millis(300)),
        keepalive_interval: None,
        ..UpgradeConfig::default()
    };
    let (dialer, acceptor) = sessions(NOISE, &config).await;
    // Whichever side times out first ends the pipe, which the other may see
    // before its own timeout.
    let reasons = [dialer.closed().await, acceptor.closed().await];
    assert!(reasons.contains(&CloseReason::TimedOut), "{reasons:?}");
    assert!(
        reasons
            .iter()
            .all(|reason| matches!(reason, CloseReason::TimedOut | CloseReason::Reset)),
        "{reasons:?}"
    );

    // With keepalives, an idle session stays up.
    let config = UpgradeConfig {
        idle_timeout: Some(Duration::from_millis(300)),
        keepalive_interval: Some(Duration::from_millis(50)),
        ..UpgradeConfig::default()
    };
    let (dialer, acceptor) = sessions(NOISE, &config).await;
    switchy_async::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(dialer.close_reason(), None);
    assert_eq!(acceptor.close_reason(), None);
}

// It waits on the clock.
#[switchy_async::test(real_time)]
async fn the_handshake_times_out_against_a_silent_peer() {
    let config = UpgradeConfig {
        handshake_timeout: Duration::from_millis(200),
        ..UpgradeConfig::default()
    };
    let (a, _silent) = pipe_pair();
    let error = upgrade::dial_with(
        Box::new(a),
        NOISE,
        route(),
        &dialer_key(),
        acceptor_key().public(),
        PROTOCOL,
        &config,
    )
    .await
    .err()
    .expect("a silent peer completed a handshake");
    assert_eq!(error.closed, Some(CloseReason::TimedOut));

    // A peer that sends the prelude and then nothing times out too.
    let (a, mut half_open) = pipe_pair();
    half_open.write_all(b"SWCN\x01\x00").await.unwrap();
    let error = upgrade::accept_with(
        Box::new(a),
        NOISE,
        route(),
        &acceptor_key(),
        &protocols(),
        &config,
    )
    .await
    .err()
    .expect("a silent peer completed a handshake");
    assert_eq!(error.closed, Some(CloseReason::TimedOut));
}

#[switchy_async::test]
async fn an_oversized_handshake_record_is_refused_at_once() {
    for security in [(NOISE, 0_u8), (ENCRYPTED, 1)] {
        let (a, mut hostile) = pipe_pair();
        hostile
            .write_all(&[b'S', b'W', b'C', b'N', 1, security.1, 0xff, 0xff])
            .await
            .unwrap();
        let error = upgrade::accept(
            Box::new(a),
            security.0,
            route(),
            &acceptor_key(),
            &protocols(),
        )
        .await
        .err()
        .expect("an oversized record was accepted");
        assert!(error.message.contains("exceeds"), "{error}");
    }
}

#[switchy_async::test]
async fn another_handshake_version_is_a_version_mismatch() {
    let (a, mut other) = pipe_pair();
    other.write_all(b"SWCN\x09\x00").await.unwrap();
    let error = upgrade::accept(Box::new(a), NOISE, route(), &acceptor_key(), &protocols())
        .await
        .err()
        .expect("another version was accepted");
    assert_eq!(error.closed, Some(CloseReason::VersionMismatch));

    let (a, mut other) = pipe_pair();
    other.write_all(b"HTTP/1.1 200 OK\r\n").await.unwrap();
    assert!(
        upgrade::accept(Box::new(a), NOISE, route(), &acceptor_key(), &protocols())
            .await
            .is_err()
    );
}

#[switchy_async::test]
async fn datagrams_carry_messages_up_to_the_limit() {
    let (dialer, acceptor) = sessions(NOISE, &UpgradeConfig::default()).await;
    let limit = dialer.max_datagram_size().unwrap();
    assert_eq!(limit, upgrade::MAX_DATAGRAM);
    dialer.send_datagram(b"one".to_vec()).unwrap();
    dialer.send_datagram(pattern(limit, 3)).unwrap();
    assert_eq!(acceptor.read_datagram().await.unwrap(), b"one");
    assert_eq!(acceptor.read_datagram().await.unwrap(), pattern(limit, 3));
    assert!(matches!(
        dialer.send_datagram(vec![0; limit + 1]),
        Err(switchy_p2p::DatagramError::TooLarge { .. })
    ));
    dialer.close(1, b"");
    assert!(matches!(
        dialer.send_datagram(b"late".to_vec()),
        Err(switchy_p2p::DatagramError::Closed(_))
    ));
    assert!(acceptor.read_datagram().await.is_err());
}

// It waits on the clock.
#[switchy_async::test(real_time)]
async fn routes_report_the_route_given_with_measured_rtt_and_counters() {
    let (dialer, _acceptor) = sessions(NOISE, &UpgradeConfig::default()).await;
    wait_until(|| dialer.routes()[0].rtt.is_some()).await;
    let routes = dialer.routes();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].kind, route().kind);
    assert_eq!(routes[0].remote, "memory");
    let stats = routes[0].stats.unwrap();
    assert!(stats.bytes_sent > 0 && stats.bytes_received > 0);
}

// It waits on the clock.
#[switchy_async::test(real_time)]
async fn streams_over_the_peer_limit_are_refused_not_fatal() {
    let config = UpgradeConfig {
        max_incoming_streams: 2,
        ..UpgradeConfig::default()
    };
    let (dialer, acceptor) = sessions(NOISE, &config).await;
    let (mut first, _first_recv) = dialer.open_bi().await.unwrap();
    first.write_all(b"in").await.unwrap();
    let _first_peer = acceptor.accept_bi().await.unwrap();
    let (mut second, second_recv) = dialer.open_bi().await.unwrap();
    second.write_all(b"in").await.unwrap();
    let second_peer = acceptor.accept_bi().await.unwrap();
    let (mut send, mut recv) = dialer.open_bi().await.unwrap();
    send.write_all(b"over").await.unwrap();
    let mut buffer = Vec::new();
    let error = recv.read_to_end(&mut buffer).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    assert_eq!(send.stopped().await, Ok(Some(crate::mux::STREAM_REFUSED)));
    assert_eq!(dialer.close_reason(), None);
    // Releasing one makes room.
    drop((second, second_recv, second_peer));
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    let accept = switchy_async::task::spawn({
        let acceptor = acceptor.clone();
        async move {
            let (_send, mut recv) = acceptor.accept_bi().await.unwrap();
            let mut data = Vec::new();
            recv.read_to_end(&mut data).await.unwrap();
            counter.fetch_add(data.len(), Ordering::SeqCst);
        }
    });
    switchy_async::time::sleep(Duration::from_millis(50)).await;
    let (mut send, _recv) = dialer.open_bi().await.unwrap();
    send.write_all(b"room").await.unwrap();
    send.finish().unwrap();
    accept.await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 4);
}

#[cfg(feature = "tcp")]
mod tcp {
    use std::net::{Ipv4Addr, SocketAddr};

    use pretty_assertions::assert_eq;
    use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use switchy_p2p::{AddrHint, PeerAddr, RouteKind};

    use super::{PROTOCOL, acceptor_key, dialer_key, pattern, protocols};
    use crate::backend::{Backend, Channel};
    use crate::tcp::TcpBackend;
    use crate::upgrade;

    fn localhost() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
    }

    #[switchy_async::test]
    async fn a_session_over_tcp_carries_streams() {
        let listening = TcpBackend::bind(localhost()).await.unwrap();
        let dialing = TcpBackend::bind(localhost()).await.unwrap();
        assert_eq!(listening.name(), "tcp");
        let hints = listening.local_hints();
        assert_eq!(hints, vec![AddrHint::Direct(listening.local_addr())]);
        let mut addr = PeerAddr::new(acceptor_key().public());
        assert!(!dialing.can_reach(&addr));
        for hint in hints {
            addr = addr.with_hint(hint);
        }
        assert!(dialing.can_reach(&addr));

        let accept = async {
            let Some(Channel::Pipe {
                pipe,
                security,
                route,
            }) = listening.accept().await
            else {
                panic!("expected an inbound pipe");
            };
            upgrade::accept(pipe, security, route, &acceptor_key(), &protocols())
                .await
                .unwrap()
        };
        let dial = async {
            let Channel::Pipe {
                pipe,
                security,
                route,
            } = dialing
                .dial(
                    &addr,
                    PROTOCOL,
                    &switchy_p2p::TransportLimits::default(),
                    &crate::DialContext::new(),
                )
                .await
                .unwrap()
            else {
                panic!("expected a pipe");
            };
            assert!(!security.encrypted);
            assert_eq!(route.kind, RouteKind::Direct);
            assert_eq!(route.remote, listening.local_addr().to_string());
            upgrade::dial(
                pipe,
                security,
                route,
                &dialer_key(),
                acceptor_key().public(),
                PROTOCOL,
            )
            .await
            .unwrap()
        };
        let (acceptor, dialer) = switchy_async::join!(accept, dial);
        assert_eq!(acceptor.peer(), dialer_key().public());

        let data = pattern(2 * 1024 * 1024, 5);
        let (mut send, mut recv) = dialer.open_bi().await.unwrap();
        let echo = async {
            let (mut send, mut recv) = acceptor.accept_bi().await.unwrap();
            let mut received = Vec::new();
            recv.read_to_end(&mut received).await.unwrap();
            send.write_all(&received).await.unwrap();
            send.finish().unwrap();
        };
        let write = async {
            send.write_all(&data).await.unwrap();
            send.finish().unwrap();
            let mut reply = Vec::new();
            recv.read_to_end(&mut reply).await.unwrap();
            reply
        };
        let ((), reply) = switchy_async::join!(echo, write);
        assert!(reply == data, "the echo differs");
        assert_eq!(dialer.routes()[0].kind, RouteKind::Direct);

        // A dial to nowhere fails at the dial stage.
        let nowhere = PeerAddr::new(acceptor_key().public());
        let error = dialing
            .dial(
                &nowhere,
                PROTOCOL,
                &switchy_p2p::TransportLimits::default(),
                &crate::DialContext::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.stage, switchy_p2p::ConnectStage::Dial);

        dialer.close(0, b"");
        listening.close().await;
        assert!(listening.accept().await.is_none());
        assert!(listening.set_protocols(&[]).is_err());
    }
}

/// A multiplexer (as the acceptor) over a plain pipe, and the raw other end.
fn raw_mux(config: &UpgradeConfig) -> (crate::mux::MuxSession, MemoryPipe) {
    let (a, b) = pipe_pair();
    let (reader, writer) = crate::record::split(Box::new(a));
    let session = crate::mux::start(
        crate::record::RecordReader::new(reader),
        crate::record::RecordWriter::new(writer),
        false,
        dialer_key().public(),
        PROTOCOL.to_vec(),
        route(),
        crate::observe::Security::Native { description: None },
        config,
    );
    (session, b)
}

fn raw_record(frame: &[u8]) -> Vec<u8> {
    let mut record = u16::try_from(frame.len()).unwrap().to_be_bytes().to_vec();
    record.extend_from_slice(frame);
    record
}

#[switchy_async::test]
async fn data_past_the_window_aborts_the_session() {
    let config = UpgradeConfig {
        stream_window: 1024,
        ..UpgradeConfig::default()
    };
    let (session, mut raw) = raw_mux(&config);
    // DATA on stream 1 (the dialer's first), past its 1 KiB window.
    let mut frame = vec![0, 0, 0, 0, 1, 0];
    frame.extend_from_slice(&[7; 2000]);
    raw.write_all(&raw_record(&frame)).await.unwrap();
    assert_eq!(
        session.closed().await,
        CloseReason::TransportError {
            code: crate::mux::FLOW_CONTROL_ERROR,
            reason: "data past stream 1's window".into()
        }
    );
    // The peer is told why: an ABORT frame after the settings and the ping.
    let mut seen = Vec::new();
    raw.read_to_end(&mut seen).await.unwrap();
    assert!(contains(&seen, b"data past stream 1's window"));
}

#[switchy_async::test]
async fn an_oversized_record_aborts_the_session() {
    let (session, mut raw) = raw_mux(&UpgradeConfig::default());
    raw.write_all(&[0xff, 0xff]).await.unwrap();
    let reason = session.closed().await;
    assert!(
        matches!(
            &reason,
            CloseReason::TransportError { code, reason }
                if *code == crate::mux::TRANSPORT_FAILURE && reason.contains("exceeds")
        ),
        "{reason:?}"
    );
}

#[switchy_async::test]
async fn a_malformed_frame_is_a_protocol_violation() {
    let (session, mut raw) = raw_mux(&UpgradeConfig::default());
    raw.write_all(&raw_record(&[200, 1, 2])).await.unwrap();
    assert!(matches!(
        session.closed().await,
        CloseReason::TransportError {
            code: crate::mux::PROTOCOL_VIOLATION,
            ..
        }
    ));
}
