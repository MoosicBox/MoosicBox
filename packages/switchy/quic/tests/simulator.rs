//! What only a simulation shows: our own protocol on a network with faults, the same each time.
#![cfg(all(feature = "simulator", feature = "test-utils"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod common;

use std::{
    future::{Future, poll_fn},
    task::Poll,
    time::Duration,
};

use pretty_assertions::assert_eq;
use switchy_async::{
    Builder,
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    task::spawn,
};
use switchy_network::{LinkPolicy, in_node};
use switchy_quic::{Closed, Connection, Endpoint, Error, Stats, conformance::NAME, connect};
use switchy_simulation::Context;
use switchy_time::Instant;

fn run<T>(seed: u64, scenario: impl Future<Output = T>) -> T {
    switchy_simulation::with_context(Context::new(seed), || {
        switchy_simulation::begin_run();
        switchy_time::simulator::set_step_multiplier(1);
        let runtime = Builder::new().enable_all().build().unwrap();
        runtime.block_on(async {
            // The clock moves a step whenever everything had its turn.
            let clock = spawn(poll_fn(|cx| {
                let _ = switchy_time::simulator::next_step();
                cx.waker().wake_by_ref();
                Poll::<()>::Pending
            }));
            let result = scenario.await;
            clock.abort();
            result
        })
    })
}

/// A client's connection to a server on another host that answers each stream with twice what
/// comes on it.
async fn connected() -> (Endpoint, Result<Connection, Error>) {
    let (client, server) = common::configs();
    let endpoint = in_node("server", Endpoint::bind(([0; 4], 443).into(), &server)).await;
    let endpoint = endpoint.unwrap();
    let accepting = endpoint.clone();
    spawn(async move {
        while let Some(connection) = accepting.accept().await {
            spawn(async move {
                while let Ok((mut send, mut receive)) = connection.accept_bi().await {
                    spawn(async move {
                        let mut all = Vec::new();
                        if receive.read_to_end(&mut all).await.is_ok() {
                            let _ = send.write_all(&all).await;
                            let _ = send.write_all(&all).await;
                        }
                    });
                }
            });
        }
    });
    let address = (switchy_network::address_of("server"), 443).into();
    let connection = in_node("client", connect(address, NAME, &client)).await;
    (endpoint, connection)
}

async fn ask(connection: &Connection, bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let (mut send, mut receive) = connection.open_bi().await?;
    send.write_all(bytes).await?;
    send.finish()?;
    let mut all = Vec::new();
    receive.read_to_end(&mut all).await?;
    Ok(all)
}

/// How long an exchange over such a link takes, and what was measured.
fn exchange(seed: u64, policy: LinkPolicy) -> (Duration, Stats) {
    run(seed, async {
        switchy_network::set_default_policy(policy);
        let start = Instant::now();
        let (endpoint, connection) = connected().await;
        let connection = connection.unwrap();
        let question: Vec<u8> = (0..100_000_u32).map(|at| at.to_be_bytes()[3]).collect();
        let answer = ask(&connection, &question).await.unwrap();
        assert!(answer == [&question[..], &question[..]].concat());
        let (took, stats) = (start.elapsed(), connection.stats().unwrap());
        endpoint.close(0, b"");
        (took, stats)
    })
}

#[test]
fn a_poor_link_delivers_everything_the_same_way_each_time() {
    let poor = LinkPolicy::reliable()
        .with_latency(Duration::from_millis(20), Duration::from_millis(60))
        .with_loss(0.1)
        .with_duplicate(0.1)
        .with_reorder(true);
    for seed in 0..5 {
        let first = exchange(seed, poor);
        assert_eq!(first, exchange(seed, poor));
        assert!(first.1.lost > 0, "{:?}", first.1);
    }
    assert_ne!(exchange(1, poor), exchange(2, poor));
}

#[test]
fn a_good_link_takes_the_round_trips_it_has_to() {
    let latency = Duration::from_millis(50);
    let (took, stats) = exchange(1, LinkPolicy::reliable().with_latency(latency, latency));
    // One to connect, four for a window that starts small to let it all through and back.
    assert!((500..1200).contains(&took.as_millis()), "{took:?}");
    assert!((100..110).contains(&stats.rtt.as_millis()), "{stats:?}");
    assert_eq!(stats.lost, 0);
}

#[test]
fn a_partition_ends_connections_and_connecting() {
    run(1, async {
        let (endpoint, connection) = connected().await;
        let connection = connection.unwrap();
        assert_eq!(ask(&connection, b"hi").await.unwrap(), b"hihi");
        switchy_network::partition(["client"], ["server"]);
        let start = Instant::now();
        let error = ask(&connection, b"hi").await.unwrap_err();
        assert_eq!(
            connection.close_reason(),
            Some(Error::Closed(Closed::TimedOut)),
            "{error}"
        );
        assert!(
            (29..=32).contains(&start.elapsed().as_secs()),
            "{:?}",
            start.elapsed()
        );
        endpoint.close(0, b"");
        let (again, connection) = {
            let (client, _) = common::configs();
            let address = (switchy_network::address_of("server"), 443).into();
            (
                Instant::now(),
                in_node("client", connect(address, NAME, &client)).await,
            )
        };
        assert_eq!(connection.err(), Some(Error::Closed(Closed::TimedOut)));
        assert!(
            (9..=11).contains(&again.elapsed().as_secs()),
            "{:?}",
            again.elapsed()
        );
    });
}
