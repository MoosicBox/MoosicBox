//! Link pools over the in-memory backend of [`crate::test_backend`], on the
//! simulator's clock.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::time::{sleep, timeout};

use crate::admission::{Admitted, PeerInfo, Refusal};
use crate::link_tests::{Host, PROTOCOL, pair};
use crate::policy::RoutePolicy;
use crate::pool::{Dial, DialRefusal, LinkPool, PoolError};
use crate::test_backend::{Clock, RouteSpec};

const KEY: &str = "b";

type Heard = Arc<Mutex<Vec<(&'static str, DialRefusal)>>>;

fn dial(to: &Host) -> Dial {
    Dial::new(to.connector.addr(), PROTOCOL).with_timeout(Duration::from_secs(10))
}

/// A fallback that records what it hears.
fn recording() -> (
    Heard,
    impl Fn(&&'static str, &DialRefusal) + Send + Sync + 'static,
) {
    let heard = Heard::default();
    let fallback = {
        let heard = Arc::clone(&heard);
        move |key: &&'static str, refusal: &DialRefusal| {
            heard.lock().unwrap().push((*key, refusal.clone()));
        }
    };
    (heard, fallback)
}

/// Callers asking for one key while it is being dialed share the dial: one
/// channel, one link on both sides.
#[test_log::test(switchy_async::test)]
async fn concurrent_callers_share_one_dial() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("one", RouteSpec::direct(10))],
        &RoutePolicy::default(),
        &[("one", 200)],
    );
    let pool = Arc::new(LinkPool::new(a.connector.clone()));
    let callers: Vec<_> = (0..4)
        .map(|_| {
            let (pool, dial) = (Arc::clone(&pool), dial(&b));
            switchy_async::task::spawn(async move { pool.link(KEY, dial).await })
        })
        .collect();
    let mut ids = Vec::new();
    for caller in callers {
        ids.push(caller.await.unwrap().expect("a link").stable_id());
    }
    assert!(ids.windows(2).all(|pair| pair[0] == pair[1]), "{ids:?}");
    assert_eq!(a.backend("one").routes().len(), 1, "one channel dialed");
    assert_eq!(pool.live_links(), 1);
    let _accepted = timeout(Duration::from_secs(5), b.connector.accept())
        .await
        .unwrap()
        .unwrap();
    assert!(
        timeout(Duration::from_secs(1), b.connector.accept())
            .await
            .is_err(),
        "a second link reached the peer"
    );
}

/// A closed link is dropped from the pool, and the next caller gets a new
/// one; a forgotten one is dialed again too, and closing the pool closes
/// what it holds.
#[test_log::test(switchy_async::test)]
async fn closed_links_are_evicted_and_redialed() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("one", RouteSpec::direct(10))],
        &RoutePolicy::default(),
        &[],
    );
    let pool = LinkPool::new(a.connector.clone());
    let first = pool.link(KEY, dial(&b)).await.unwrap();
    assert_eq!(
        pool.existing(&KEY).map(|link| link.stable_id()),
        Some(first.stable_id())
    );
    assert_eq!(
        pool.link(KEY, dial(&b)).await.unwrap().stable_id(),
        first.stable_id(),
        "a live link is reused"
    );
    first.close(7, b"done");
    assert!(pool.existing(&KEY).is_none());
    assert_eq!(pool.live_links(), 0);
    let second = pool.link(KEY, dial(&b)).await.unwrap();
    assert_ne!(second.stable_id(), first.stable_id());
    // Forgetting an older link leaves the newer one cached.
    pool.forget(&KEY, &first);
    assert_eq!(
        pool.existing(&KEY).map(|link| link.stable_id()),
        Some(second.stable_id())
    );
    pool.forget(&KEY, &second);
    let third = pool.link(KEY, dial(&b)).await.unwrap();
    assert_ne!(third.stable_id(), second.stable_id());
    pool.close(9, b"released").await;
    assert!(third.close_reason().is_some());
    assert_eq!(
        pool.link(KEY, dial(&b)).await.unwrap_err(),
        PoolError::Closed
    );
}

/// A peer that does not take the protocol ends the dial as unsupported,
/// the fallback hears it, and the pool answers so without dialing while it
/// remembers.
#[test_log::test(switchy_async::test)]
async fn an_unsupported_protocol_reaches_the_fallback_and_is_remembered() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("one", RouteSpec::direct(10))],
        &RoutePolicy::default(),
        &[],
    );
    let (heard, fallback) = recording();
    let pool = LinkPool::new(a.connector.clone())
        .with_unsupported_memory(Duration::from_secs(60))
        .with_fallback(fallback);
    let other = Dial::new(b.connector.addr(), b"other/1".to_vec());
    let error = pool.link(KEY, other.clone()).await.unwrap_err();
    assert!(
        matches!(&error, PoolError::Unsupported(Some(error)) if error.is_no_application_protocol()),
        "{error:?}"
    );
    assert_eq!(
        *heard.lock().unwrap(),
        vec![(KEY, DialRefusal::Unsupported)]
    );
    assert!(pool.is_unsupported(&KEY));
    let dials = a.connector.counters();
    assert_eq!(
        pool.link(KEY, other.clone()).await.unwrap_err(),
        PoolError::Unsupported(None)
    );
    assert_eq!(a.connector.counters(), dials, "no dial while remembered");
    sleep(Duration::from_secs(61)).await;
    assert!(!pool.is_unsupported(&KEY));
    assert!(matches!(
        pool.link(KEY, other).await.unwrap_err(),
        PoolError::Unsupported(Some(_))
    ));
    assert_eq!(heard.lock().unwrap().len(), 2);
}

/// A peer whose admission refuses the dial fails it with the refusal, and
/// the fallback hears the code and reason.
#[test_log::test(switchy_async::test)]
async fn a_refusal_reaches_the_fallback_with_its_code() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("one", RouteSpec::direct(10))],
        &RoutePolicy::default(),
        &[],
    );
    b.connector
        .set_admission(|_: &PeerInfo| -> Result<Admitted, Refusal> {
            Err(Refusal::new(0x51, "revoked"))
        });
    let (heard, fallback) = recording();
    let pool = LinkPool::new(a.connector.clone()).with_fallback(fallback);
    let error = pool.link(KEY, dial(&b)).await.unwrap_err();
    assert_eq!(error.refusal(), Some(Refusal::new(0x51, "revoked")));
    assert_eq!(
        *heard.lock().unwrap(),
        vec![(KEY, DialRefusal::Refused(Refusal::new(0x51, "revoked")))]
    );
    assert!(!pool.is_unsupported(&KEY));
}

/// A dial past its timeout fails as timed out.
#[test_log::test(switchy_async::test)]
async fn a_slow_dial_times_out() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[("one", RouteSpec::direct(10))],
        &RoutePolicy::default(),
        &[("one", 5_000)],
    );
    let pool = LinkPool::new(a.connector.clone());
    let slow = dial(&b).with_timeout(Duration::from_secs(1));
    assert_eq!(
        pool.link(KEY, slow).await.unwrap_err(),
        PoolError::TimedOut(Duration::from_secs(1))
    );
    assert!(pool.existing(&KEY).is_none());
}

/// A refusal of the protocol on one route ends the dial at once, though
/// another route's dial is still under way.
#[test_log::test(switchy_async::test)]
async fn a_refusal_on_one_route_ends_the_dial() {
    let _clock = Clock::drive();
    let (a, b) = pair(
        &[
            ("one", RouteSpec::direct(10)),
            ("two", RouteSpec::relayed(30)),
        ],
        &RoutePolicy::default(),
        &[("two", 600_000)],
    );
    let pool = LinkPool::new(a.connector.clone());
    let started = switchy_async::time::Instant::now();
    let error = pool
        .link(KEY, Dial::new(b.connector.addr(), b"other/1".to_vec()))
        .await
        .unwrap_err();
    assert!(error.is_unsupported(), "{error:?}");
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "the dial waited for the slow route"
    );
}
