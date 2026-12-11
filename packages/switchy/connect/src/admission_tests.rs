//! Admission of inbound channels, over the in-memory backend of
//! [`crate::test_backend`], on the simulator's clock.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::time::timeout;
use switchy_p2p::CloseReason;

use crate::admission::{Admitted, PeerInfo, Refusal};
use crate::link_tests::{PROTOCOL, connect, pair, round_trip, until};
use crate::policy::RoutePolicy;
use crate::test_backend::{Clock, RouteSpec};

/// Sets a flag when dropped.
struct Release(Arc<AtomicBool>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// A refused peer's dial fails with the refusal's code and reason, and no
/// link reaches the accepting side.
#[test_log::test(switchy_async::test)]
async fn a_refused_peer_reads_the_code_and_reason() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("one", RouteSpec::direct(10))],
        &RoutePolicy::default(),
        &[],
    );
    b.connector
        .set_admission(|_: &PeerInfo| -> Result<Admitted, Refusal> {
            Err(Refusal::new(0x42, "not on the list"))
        });
    let error = a
        .connector
        .connect(&b.connector.addr(), PROTOCOL)
        .await
        .expect_err("refused");
    assert_eq!(
        error.closed,
        Some(CloseReason::ApplicationClosed {
            code: 0x42,
            reason: b"not on the list".to_vec(),
        })
    );
    assert_eq!(
        Refusal::of(&error),
        Some(Refusal::new(0x42, "not on the list"))
    );
    assert!(
        timeout(Duration::from_secs(2), b.connector.accept())
            .await
            .is_err(),
        "a refused channel started a link"
    );
}

/// The admission sees each channel's peer, protocol and backend, and
/// whether it starts its link or joins one; the link keeps what the first
/// channel was granted, and each channel's hold lives as long as it does.
#[test_log::test(switchy_async::test)]
async fn admission_sees_every_channel_and_holds_while_it_lives() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[
            ("one", RouteSpec::direct(10)),
            ("two", RouteSpec::relayed(30)),
        ],
        &RoutePolicy::default(),
        &[("two", 100)],
    );
    let seen: Arc<Mutex<Vec<PeerInfo>>> = Arc::default();
    let released = Arc::new(AtomicBool::new(false));
    {
        let (seen, released) = (Arc::clone(&seen), Arc::clone(&released));
        b.connector.set_admission(move |peer: &PeerInfo| {
            seen.lock().unwrap().push(peer.clone());
            let admitted = Admitted::new().with_grant(format!("granted {}", peer.backend));
            Ok(if peer.backend == "two" {
                admitted.holding(Release(Arc::clone(&released)))
            } else {
                admitted
            })
        });
    }
    let (link, accepted) = connect(&a, &b).await;
    until(Duration::from_secs(5), || accepted.routes().len() == 2).await;
    round_trip(&link, &accepted, b"admitted").await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].peer, a.connector.id());
    assert_eq!(seen[0].protocol, PROTOCOL);
    assert_eq!(seen[0].backend, "one");
    assert_eq!(seen[0].joins, None);
    assert_eq!(seen[1].backend, "two");
    assert_eq!(seen[1].joins, Some(accepted.stable_id()));
    assert!(seen.iter().all(|peer| peer.credential.is_none()));
    let grant = accepted.grant().expect("a grant");
    assert_eq!(
        grant.get::<String>().map(String::as_str),
        Some("granted one")
    );
    assert!(link.grant().is_none(), "the dialing side has no grant");
    assert!(!released.load(Ordering::Acquire));
    a.backend("two").routes()[0].fail();
    until(Duration::from_secs(5), || released.load(Ordering::Acquire)).await;
}

#[cfg(feature = "resume")]
mod resume {
    use std::io;
    use std::time::Duration;

    use pretty_assertions::assert_eq;
    use switchy_async::time::timeout;

    use crate::admission::{Admitted, PeerInfo};
    use crate::link_tests::{connect, pair};
    use crate::policy::RoutePolicy;
    use crate::resume::{KindId, ResumeConfig, StreamKind};
    use crate::test_backend::{Clock, RouteSpec};

    const SESSION: KindId = 0;
    const FORWARD: KindId = 1;

    /// What an admission allows a link applies before the link answers
    /// any resumable stream: a kind it turns off is never offered, and a
    /// kind's lower limit holds from the first stream.
    #[test_log::test(switchy_async::test)]
    async fn an_admitted_links_limits_apply_before_any_stream() {
        let _clock = Clock::drive();
        let (a, b) = pair(
            &[("one", RouteSpec::direct(10))],
            &RoutePolicy::default(),
            &[],
        );
        let config = ResumeConfig::default().with_kinds(vec![
            StreamKind::new(SESSION, "session").with_accept(Some(8)),
            StreamKind::new(FORWARD, "forward").with_accept(Some(8)),
        ]);
        a.connector.set_resume(config.clone());
        b.connector.set_resume(config);
        b.connector.set_admission(|_: &PeerInfo| {
            Ok(Admitted::new()
                .with_accept_limit(SESSION, Some(1))
                .with_accept_limit(FORWARD, None))
        });
        let (link, accepted) = connect(&a, &b).await;
        // Answering starts here, with the admission's limits already set.
        accepted.serve_resumable();
        assert!(!link.peer_accepts(FORWARD).await.unwrap());
        let refused = link.open_resumable(FORWARD).await.expect_err("no forwards");
        assert_eq!(refused.kind(), io::ErrorKind::Unsupported);
        let _first = link.open_resumable(SESSION).await.unwrap();
        let (kind, _taken) = timeout(Duration::from_secs(5), accepted.accept_resumable())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kind, SESSION);
        let busy = link
            .open_resumable(SESSION)
            .await
            .expect_err("past the limit");
        assert_eq!(busy.kind(), io::ErrorKind::ConnectionRefused);
    }
}
