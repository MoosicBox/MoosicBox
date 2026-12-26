//! What only simulated sockets do: a network with faults between them.
#![cfg(feature = "simulator")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    collections::BTreeSet,
    future::Future,
    io::ErrorKind,
    pin::pin,
    task::{Poll, Waker},
    time::Duration,
};

use pretty_assertions::assert_eq;
use switchy_async::time::timeout;
use switchy_network::{LinkPolicy, in_node};
use switchy_simulation::Context;
use switchy_udp::UdpSocket;

/// Longer than any datagram travels here.
const QUIET: Duration = Duration::from_secs(5);

fn run<T>(seed: u64, scenario: impl Future<Output = T>) -> T {
    switchy_simulation::with_context(Context::new(seed), || {
        switchy_simulation::begin_run();
        switchy_time::simulator::set_step_multiplier(1);
        let mut scenario = pin!(scenario);
        // The clock moves a step whenever the scenario waits.
        for _ in 0..1_000_000 {
            let mut cx = std::task::Context::from_waker(Waker::noop());
            if let Poll::Ready(result) = scenario.as_mut().poll(&mut cx) {
                return result;
            }
            let _ = switchy_time::simulator::next_step();
        }
        panic!("the scenario never ended");
    })
}

async fn bind(node: &str, address: &str) -> UdpSocket {
    in_node(node, UdpSocket::bind(address)).await.unwrap()
}

/// What arrives until nothing does for a while.
async fn arriving(socket: &UdpSocket) -> Vec<u8> {
    let mut seen = Vec::new();
    let mut buffer = [0; 8];
    while let Ok(received) = timeout(QUIET, socket.recv_from(&mut buffer)).await {
        received.unwrap();
        seen.push(buffer[0]);
    }
    seen
}

#[test]
fn hosts_reach_each_other_by_name_and_address() {
    run(1, async {
        let server = bind("server", "0.0.0.0:53").await;
        let client = bind("client", "0.0.0.0:0").await;
        client.send_to(b"question", "server:53").await.unwrap();
        let mut buffer = [0; 16];
        let (_, from) = server.recv_from(&mut buffer).await.unwrap();
        assert_eq!(from.ip(), switchy_network::address_of("client"));
        server.send_to(b"answer", from).await.unwrap();
        let (length, from) = client.recv_from(&mut buffer).await.unwrap();
        assert_eq!(&buffer[..length], b"answer");
        assert_eq!(from.ip(), switchy_network::address_of("server"));
        assert_eq!(
            client.send_to(b"", "nobody:53").await.unwrap_err().kind(),
            ErrorKind::NotFound
        );
    });
}

#[test]
fn hosts_reach_each_other_over_ipv6() {
    run(1, async {
        let server = bind("server", "[::]:53").await;
        let client = bind("client", "[::]:0").await;
        // To learn the address of the server's name.
        server.connect("[fd00::1]:1").await.unwrap();
        let address = server.local_addr().unwrap();
        drop(server);
        let server = bind("server", &address.to_string()).await;
        client.send_to(b"hi", address).await.unwrap();
        let (_, from) = server.recv_from(&mut [0; 8]).await.unwrap();
        server.send_to(b"hi", from).await.unwrap();
        assert_eq!(client.recv_from(&mut [0; 8]).await.unwrap().1, address);
    });
}

#[test]
fn loopback_stays_on_its_host() {
    run(1, async {
        let there = bind("a", "127.0.0.1:7").await;
        let here = bind("b", "127.0.0.1:7").await;
        let sender = bind("b", "0.0.0.0:0").await;
        sender.send_to(&[1], "127.0.0.1:7").await.unwrap();
        // Nor is a loopback socket reached at its host's address.
        sender.send_to(&[2], "a:7").await.unwrap();
        assert_eq!(arriving(&here).await, [1]);
        assert_eq!(arriving(&there).await, []);
        assert!(here.send_to(&[3], "a:7").await.is_err());
        let foreign = (switchy_network::address_of("a"), 9);
        let error = in_node("b", UdpSocket::bind(foreign)).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AddrNotAvailable);
    });
}

#[test]
fn a_partition_loses_datagrams_and_healing_does_not_bring_them_back() {
    run(1, async {
        let server = bind("server", "0.0.0.0:53").await;
        let client = bind("client", "0.0.0.0:0").await;
        client.connect("server:53").await.unwrap();
        switchy_network::partition(["client"], ["server"]);
        client.send(&[1]).await.unwrap();
        switchy_network::heal();
        client.send(&[2]).await.unwrap();
        assert_eq!(arriving(&server).await, [2]);
    });
}

#[test]
fn nobody_answers_across_a_partition_that_the_port_is_closed() {
    run(1, async {
        let _known = switchy_network::address_of("server");
        let client = bind("client", "0.0.0.0:0").await;
        client.connect("server:53").await.unwrap();
        switchy_network::partition_one_way(["server"], ["client"]);
        client.send(&[1]).await.unwrap();
        client.send(&[2]).await.unwrap();
        switchy_network::heal();
        client.send(&[3]).await.unwrap();
        assert_eq!(
            client.send(&[4]).await.unwrap_err().kind(),
            ErrorKind::ConnectionRefused
        );
    });
}

#[test]
fn a_crashed_host_loses_its_sockets() {
    run(1, async {
        let server = bind("server", "0.0.0.0:53").await;
        let client = bind("client", "0.0.0.0:0").await;
        switchy_network::node_down("server");
        assert!(server.recv_from(&mut [0; 8]).await.is_err());
        client.send_to(&[1], "server:53").await.unwrap();
        switchy_network::node_up("server");
        // The dead process's socket holds nothing.
        let again = bind("server", "0.0.0.0:53").await;
        assert!(server.send_to(&[2], "client:1").await.is_err());
        client.send_to(&[3], "server:53").await.unwrap();
        assert_eq!(arriving(&again).await, [3]);
    });
}

#[test]
fn a_poor_link_loses_repeats_and_reorders_as_its_seed_says() {
    let sent: Vec<u8> = (0..60).collect();
    let received = |seed| {
        run(seed, async {
            switchy_network::set_default_policy(
                LinkPolicy::reliable()
                    .with_latency(Duration::from_millis(1), Duration::from_millis(400))
                    .with_loss(0.2)
                    .with_duplicate(0.2)
                    .with_reorder(true),
            );
            let server = bind("server", "0.0.0.0:53").await;
            let client = bind("client", "0.0.0.0:0").await;
            for number in &sent {
                client.send_to(&[*number], "server:53").await.unwrap();
            }
            arriving(&server).await
        })
    };
    let first = received(7);
    assert_eq!(first, received(7));
    assert_ne!(first, received(8));
    assert!(!first.is_sorted(), "none was overtaken: {first:?}");
    assert!(sent.iter().any(|x| !first.contains(x)), "none was lost");
    assert!(
        first.len() > first.iter().collect::<BTreeSet<_>>().len(),
        "none came twice"
    );
}
