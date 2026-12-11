//! Resumable streams over links of the in-memory backend
//! ([`crate::test_backend`]), on the simulator's clock: routes failing and
//! throttling under them, kinds, budgets and reports.

use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _, split};
use switchy_async::task::spawn;
use switchy_async::time::{sleep, timeout};

use crate::link_tests::{Host, connect, pair, until};
use crate::policy::RoutePolicy;
use crate::resume::{Accepts, KindId, ResumeConfig, StreamKind};
use crate::test_backend::{Clock, RouteSpec};
use crate::{Link, LinkEvent};

const SESSION: KindId = 0;
const FORWARD: KindId = 1;
const GUARD: Duration = Duration::from_secs(60);

fn config() -> ResumeConfig {
    ResumeConfig::default().with_kinds(vec![
        StreamKind::new(SESSION, "session").with_accept(Some(4)),
        StreamKind::new(FORWARD, "forward")
            .with_window(1024 * 1024)
            .with_accept(Some(2)),
    ])
}

fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| {
            let byte = u8::try_from(index % 251).unwrap();
            byte.wrapping_mul(31).wrapping_add(seed)
        })
        .collect()
}

/// Two hosts whose connectors run `config`, linked over `backends`.
async fn linked(
    backends: &[(&str, RouteSpec)],
    delays: &[(&str, u64)],
    config: &ResumeConfig,
) -> (Host, Host, Link, Link) {
    let (a, b) = pair(backends, &RoutePolicy::default(), delays);
    a.connector.set_resume(config.clone());
    b.connector.set_resume(config.clone());
    let (link, accepted) = connect(&a, &b).await;
    until(Duration::from_secs(5), || {
        link.routes().len() == backends.len() && accepted.routes().len() == backends.len()
    })
    .await;
    (a, b, link, accepted)
}

fn current_backend(link: &Link) -> Option<String> {
    link.routes()
        .into_iter()
        .find(|route| route.current)
        .map(|route| route.backend)
}

/// The current route fails mid-transfer, both ways: the link fails over and
/// the stream resumes on the other route, every byte once and in order.
#[test_log::test(switchy_async::test)]
async fn a_resumable_stream_survives_its_route_failing() {
    let _clock = Clock::drive();
    let (a, _b, link, accepted) = linked(
        &[
            ("one", RouteSpec::direct(20)),
            ("two", RouteSpec::relayed(40)),
        ],
        &[("two", 100)],
        &config(),
    )
    .await;
    assert_eq!(current_backend(&link).as_deref(), Some("one"));
    accepted.serve_resumable();
    let client = link.open_resumable(SESSION).await.unwrap();
    let (kind, host) = timeout(GUARD, accepted.accept_resumable())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kind, SESSION);
    let up = pattern(6 * 1024 * 1024, 1);
    let down = pattern(5 * 1024 * 1024 + 3, 2);
    let (mut client_read, mut client_write) = split(client);
    let (mut host_read, mut host_write) = split(host);
    let one = a.backend("one").routes()[0].clone();
    let writer_up = {
        let up = up.clone();
        spawn(async move {
            client_write.write_all(&up).await.unwrap();
            client_write.shutdown().await.unwrap();
        })
    };
    let writer_down = {
        let down = down.clone();
        spawn(async move {
            host_write.write_all(&down).await.unwrap();
            host_write.shutdown().await.unwrap();
        })
    };
    let reader_down = spawn(async move {
        let mut out = Vec::new();
        client_read.read_to_end(&mut out).await.unwrap();
        out
    });
    // The host reads a third of the way, then the route dies.
    let mut at_host = vec![0; up.len() / 3];
    host_read.read_exact(&mut at_host).await.unwrap();
    one.fail();
    host_read.read_to_end(&mut at_host).await.unwrap();
    let at_client = timeout(GUARD, reader_down).await.unwrap().unwrap();
    writer_up.await.unwrap();
    writer_down.await.unwrap();
    assert_eq!(at_host.len(), up.len());
    assert!(
        at_host.iter().eq(&up),
        "the host read other bytes than were written"
    );
    assert!(
        at_client == down,
        "the client read other bytes than were written"
    );
    assert_eq!(current_backend(&link).as_deref(), Some("two"));
    let report = link.resumable_report();
    assert_eq!(report.kinds[0].bytes_sent, up.len() as u64);
    assert_eq!(report.kinds[0].bytes_received, down.len() as u64);
}

/// The current route is throttled under a stream that keeps sending: the
/// link leaves it, and the stream moves with it without losing or
/// repeating a byte.
#[test_log::test(switchy_async::test)]
async fn a_resumable_stream_follows_its_link_off_a_throttled_route() {
    let _clock = Clock::drive();
    let (a, _b, link, accepted) = linked(
        &[
            ("fast", RouteSpec::direct(20)),
            ("spare", RouteSpec::direct(30)),
        ],
        &[("spare", 100)],
        &config(),
    )
    .await;
    assert_eq!(current_backend(&link).as_deref(), Some("fast"));
    sleep(Duration::from_secs(5)).await;
    let fast = a.backend("fast").routes()[0].clone();
    fast.set_cap(Some(100_000));
    fast.set_rtt(Duration::from_millis(120));

    accepted.serve_resumable();
    let client = link.open_resumable(SESSION).await.unwrap();
    let (_, host) = timeout(GUARD, accepted.accept_resumable())
        .await
        .unwrap()
        .unwrap();
    let (_client_read, mut client_write) = split(client);
    let (mut host_read, _host_write) = split(host);
    let sent = pattern(64 * 1024 * 1024, 7);
    let writer = {
        let sent = sent.clone();
        spawn(async move {
            for chunk in sent.chunks(16 * 1024) {
                if client_write.write_all(chunk).await.is_err() {
                    return;
                }
            }
        })
    };
    // Read until the link left the throttled route, and a while after.
    let mut read = Vec::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut switched_at = None;
    timeout(GUARD, async {
        loop {
            let count = host_read.read(&mut buffer).await.unwrap();
            assert!(count > 0, "the stream ended");
            read.extend_from_slice(&buffer[..count]);
            if switched_at.is_none() && current_backend(&link).as_deref() == Some("spare") {
                switched_at = Some(read.len());
            }
            if switched_at.is_some_and(|at| read.len() > at + 4 * 1024 * 1024) {
                return;
            }
        }
    })
    .await
    .expect("the link leaves the throttled route and the stream follows");
    writer.abort();
    assert!(
        read[..] == sent[..read.len()],
        "the bytes read are not the bytes written, in order"
    );
    let spare = a.backend("spare").routes()[0].clone();
    assert!(
        spare.opened(0) >= 2,
        "the stream's carrier moved to the spare route"
    );
    assert!(
        link.routes()
            .iter()
            .any(|route| route.backend == "fast" && route.throttled),
        "the fast route was caught throttling"
    );
}

/// Kinds over a link: the accepting side lists what it takes (as changed
/// per link), the dialer asks once, and a kind the peer does not take is
/// refused; the reports count each kind's streams.
#[test_log::test(switchy_async::test)]
async fn kinds_limits_and_reports_over_a_link() {
    let _clock = Clock::drive();
    let (_a, _b, link, accepted) =
        linked(&[("direct", RouteSpec::direct(20))], &[], &config()).await;
    accepted.set_accept_limit(FORWARD, None);
    let serving = {
        let accepted = accepted.clone();
        spawn(async move {
            while let Some((kind, mut stream)) = accepted.accept_resumable().await {
                stream.write_all(&[kind]).await.unwrap();
                // Held open until the test ends.
                drop(spawn(async move {
                    let mut rest = Vec::new();
                    let _ = stream.read_to_end(&mut rest).await;
                    std::future::pending::<()>().await;
                }));
            }
        })
    };
    assert_eq!(
        link.accepted_kinds().await.unwrap(),
        Accepts::Kinds(vec![SESSION])
    );
    assert!(link.peer_accepts(SESSION).await.unwrap());
    assert!(!link.peer_accepts(FORWARD).await.unwrap());
    let refused = link.open_resumable(FORWARD).await.unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported);
    let mut sessions = Vec::new();
    for _ in 0..4 {
        let mut stream = link.open_resumable(SESSION).await.unwrap();
        let mut kind = [0];
        stream.read_exact(&mut kind).await.unwrap();
        assert_eq!(kind, [SESSION]);
        sessions.push(stream);
        assert!(!sessions.is_empty());
    }
    let busy = link.open_resumable(SESSION).await.unwrap_err();
    assert_eq!(busy.kind(), std::io::ErrorKind::ConnectionRefused);
    let report = link.report().resumable.expect("the link's streams");
    assert_eq!(report.kinds.len(), 2);
    assert_eq!(
        (report.kinds[0].kind.as_str(), report.kinds[0].open),
        ("session", 4)
    );
    assert_eq!(report.kinds[1].opened, 0);
    let host_report = accepted.report().resumable.expect("the acceptor's streams");
    assert_eq!(host_report.kinds[0].opened, 4);
    assert_eq!(host_report.kinds[0].bytes_sent, 4);
    #[cfg(feature = "serde")]
    {
        let json = serde_json::to_value(link.report()).unwrap();
        assert_eq!(json["resumable"]["kinds"][0]["open"], 4);
        assert_eq!(json["resumable"]["budget"], crate::resume::LINK_BUDGET);
    }
    // A link of connectors without a resume configuration that never used
    // resumable streams reports none.
    let (c, d) = pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    let (plain, plain_accepted) = connect(&c, &d).await;
    assert!(plain.report().resumable.is_none());
    assert!(plain_accepted.report().resumable.is_none());
    serving.abort();
}

/// The accepting side keeps a link's streams within the credit its routes
/// report, less the streams the link needs itself.
#[test_log::test(switchy_async::test)]
async fn streams_stay_within_the_routes_stream_credit() {
    let _clock = Clock::drive();
    let limited = RouteSpec {
        stream_limit: Some(8),
        ..RouteSpec::direct(20)
    };
    let config = config().with_kind(StreamKind::new(SESSION, "session").with_accept(Some(20)));
    assert!(config.fits(8).is_err());
    let (_a, _b, link, accepted) = linked(&[("direct", limited)], &[], &config).await;
    let serving = {
        let accepted = accepted.clone();
        spawn(async move {
            while let Some((_, mut stream)) = accepted.accept_resumable().await {
                // Each ends once the client finished writing.
                drop(spawn(async move {
                    let mut rest = Vec::new();
                    let _ = stream.read_to_end(&mut rest).await;
                }));
            }
        })
    };
    // A credit of 8 leaves 5 after the default reserve (2 + 8 / 8).
    let mut streams = Vec::new();
    for _ in 0..5 {
        streams.push(link.open_resumable(SESSION).await.unwrap());
    }
    let busy = link.open_resumable(SESSION).await.unwrap_err();
    assert_eq!(busy.kind(), std::io::ErrorKind::ConnectionRefused);
    // One ends on both sides: its slot is free again.
    drop(streams.pop());
    until(Duration::from_secs(10), || {
        accepted.resumable_report().kinds[0].open == 4
    })
    .await;
    streams.push(link.open_resumable(SESSION).await.unwrap());
    serving.abort();
}

/// A peer from before kinds takes the default kind only: it closes the
/// question unanswered, and the dialer reads that as "default only" while
/// the route the question went on is still up.
#[test_log::test(switchy_async::test)]
async fn a_peer_from_before_kinds_takes_the_default_kind_only() {
    let _clock = Clock::drive();
    // The old peer's connector knows nothing of resumable streams.
    let (a, b) = pair(
        &[("direct", RouteSpec::direct(20))],
        &RoutePolicy::default(),
        &[],
    );
    a.connector.set_resume(config());
    let (link, accepted) = connect(&a, &b).await;
    let old = spawn(async move {
        while let Ok((_send, mut recv)) = accepted.accept_bi().await {
            let mut header = [0; 29];
            let _ = recv.read_exact(&mut header).await;
            // Not a new stream or a resume: closed unanswered.
        }
    });
    assert!(matches!(
        link.accepted_kinds().await.unwrap(),
        Accepts::Unanswered { .. }
    ));
    assert!(!link.peer_accepts(FORWARD).await.unwrap());
    assert!(link.peer_accepts(SESSION).await.unwrap());
    old.abort();
}

/// Streams fail once their link closes for good, instead of waiting out the
/// resume window.
#[test_log::test(switchy_async::test)]
async fn resumable_streams_end_with_their_link() {
    let _clock = Clock::drive();
    let (_a, _b, link, accepted) =
        linked(&[("direct", RouteSpec::direct(20))], &[], &config()).await;
    accepted.serve_resumable();
    let mut client = link.open_resumable(SESSION).await.unwrap();
    let (_, mut host) = accepted.accept_resumable().await.unwrap();
    client.write_all(b"x").await.unwrap();
    let mut byte = [0];
    host.read_exact(&mut byte).await.unwrap();
    link.close(0, b"done");
    let mut rest = Vec::new();
    let read = timeout(Duration::from_secs(5), client.read_to_end(&mut rest))
        .await
        .expect("the stream ends with its link");
    assert!(read.is_err() || rest.is_empty());
    assert!(
        timeout(Duration::from_secs(5), accepted.accept_resumable())
            .await
            .expect("accepting ends with the link")
            .is_none()
    );
    // The events still reach the application: the resume layer does not
    // take them.
    assert!(matches!(
        link.observer().history().last().map(|event| &event.event),
        Some(LinkEvent::Closed { .. })
    ));
}
