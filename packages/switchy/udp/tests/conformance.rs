//! UDP sockets behave the same on every backend: the operating system's, and the run's in
//! simulation.
#![cfg(any(feature = "native", feature = "tokio", feature = "simulator"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{future::Future, io::ErrorKind, net::SocketAddr, time::Duration};

use pretty_assertions::assert_eq;
use switchy_async::{Builder, task, time::timeout};
use switchy_udp::UdpSocket;

/// Longer than anything here takes.
const LIMIT: Duration = Duration::from_secs(30);

fn run(scenario: impl Future<Output = ()>) {
    let runtime = Builder::new().enable_all().build().unwrap();
    runtime.block_on(async { timeout(LIMIT, scenario).await.expect("in time") });
}

/// The loopback address of each family the machine has.
fn loopbacks() -> impl Iterator<Item = SocketAddr> {
    ["127.0.0.1:0", "[::1]:0"]
        .map(|address| address.parse::<SocketAddr>().unwrap())
        .into_iter()
        .filter(|address| {
            address.is_ipv4()
                || cfg!(feature = "simulator")
                || std::net::UdpSocket::bind(address).is_ok()
        })
}

#[test]
fn a_datagram_arrives_whole_with_its_sender() {
    run(async {
        for address in loopbacks() {
            let one = UdpSocket::bind(address).await.unwrap();
            let other = UdpSocket::bind(address).await.unwrap();
            let there = other.local_addr().unwrap();
            assert_ne!(there.port(), 0);
            assert_eq!(one.send_to(b"ping", there).await.unwrap(), 4);
            assert_eq!(one.send_to(b"", there).await.unwrap(), 0);
            let mut buffer = [0; 16];
            let (length, from) = other.recv_from(&mut buffer).await.unwrap();
            assert_eq!(&buffer[..length], b"ping");
            assert_eq!(from, one.local_addr().unwrap());
            let (length, _) = other.recv_from(&mut buffer).await.unwrap();
            assert_eq!(length, 0, "an empty datagram is one too");
        }
    });
}

#[test]
fn a_connected_socket_hears_only_its_peer() {
    run(async {
        for address in loopbacks() {
            let one = UdpSocket::bind(address).await.unwrap();
            let peer = UdpSocket::bind(address).await.unwrap();
            let stranger = UdpSocket::bind(address).await.unwrap();
            assert!(one.peer_addr().is_err());
            assert!(one.send(b"to whom?").await.is_err());
            one.connect(peer.local_addr().unwrap()).await.unwrap();
            assert_eq!(one.peer_addr().unwrap(), peer.local_addr().unwrap());

            let here = one.local_addr().unwrap();
            stranger.send_to(b"psst", here).await.unwrap();
            peer.send_to(b"hello", here).await.unwrap();
            let mut buffer = [0; 16];
            let length = one.recv(&mut buffer).await.unwrap();
            assert_eq!(&buffer[..length], b"hello");
        }
    });
}

#[test]
fn a_socket_on_every_address_is_reached_over_loopback() {
    run(async {
        let every = UdpSocket::bind("0.0.0.0:0").await.unwrap();
        let port = every.local_addr().unwrap().port();
        let one = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        one.send_to(b"hi", ("127.0.0.1", port)).await.unwrap();
        let mut buffer = [0; 16];
        let (_, from) = every.recv_from(&mut buffer).await.unwrap();
        assert_eq!(from, one.local_addr().unwrap());
        every.send_to(b"back", from).await.unwrap();
        let (_, from) = one.recv_from(&mut buffer).await.unwrap();
        assert_eq!(from, SocketAddr::from(([127, 0, 0, 1], port)));

        // Connected, it has the address its peer sees.
        every.connect(one.local_addr().unwrap()).await.unwrap();
        assert_eq!(
            every.local_addr().unwrap(),
            SocketAddr::from(([127, 0, 0, 1], port))
        );
    });
}

#[test]
fn a_port_in_use_is_refused_until_it_is_free() {
    run(async {
        let first = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = first.local_addr().unwrap();
        assert_eq!(
            UdpSocket::bind(address).await.unwrap_err().kind(),
            ErrorKind::AddrInUse
        );
        // The next address is tried.
        let any = SocketAddr::from(([127, 0, 0, 1], 0));
        let second = UdpSocket::bind(&[address, any][..]).await.unwrap();
        assert_ne!(second.local_addr().unwrap(), address);
        drop(first);
        UdpSocket::bind(address).await.unwrap();
    });
}

#[test]
fn nothing_waiting_would_block() {
    run(async {
        let one = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut buffer = [0; 16];
        assert_eq!(
            one.try_recv_from(&mut buffer).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        let here = one.local_addr().unwrap();
        one.send_to(b"me", here).await.unwrap();
        one.readable().await.unwrap();
        assert_eq!(one.try_recv_from(&mut buffer).unwrap(), (2, here));
    });
}

#[test]
fn a_waiting_receive_is_woken() {
    run(async {
        let one = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let other = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let there = other.local_addr().unwrap();
        let waiting = task::spawn(async move {
            let mut buffer = [0; 16];
            other.recv_from(&mut buffer).await.unwrap().0
        });
        task::yield_now().await;
        one.send_to(b"wake", there).await.unwrap();
        assert_eq!(waiting.await.unwrap(), 4);
    });
}

/// Windows fails the receive instead (`WSAEMSGSIZE`); the simulator does as Unix.
#[cfg(any(unix, feature = "simulator"))]
#[test]
fn a_datagram_longer_than_the_buffer_is_cut() {
    run(async {
        let one = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let here = one.local_addr().unwrap();
        one.send_to(b"12345678", here).await.unwrap();
        one.send_to(b"next", here).await.unwrap();
        let mut buffer = [0; 4];
        assert_eq!(one.recv_from(&mut buffer).await.unwrap().0, 4);
        assert_eq!(&buffer, b"1234");
        assert_eq!(one.recv_from(&mut buffer).await.unwrap().0, 4);
        assert_eq!(&buffer, b"next");
    });
}

#[test]
fn a_connected_socket_learns_that_nobody_listens() {
    run(async {
        let one = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let gone = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        one.connect(gone.local_addr().unwrap()).await.unwrap();
        drop(gone);
        one.send(b"anyone?").await.unwrap();
        let error = one.recv(&mut [0; 16]).await.unwrap_err();
        assert!(
            // The second is Windows'.
            [ErrorKind::ConnectionRefused, ErrorKind::ConnectionReset].contains(&error.kind()),
            "{error:?}"
        );
    });
}

#[test]
fn what_cannot_be_sent_is_an_error() {
    run(async {
        let one = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let here = one.local_addr().unwrap();
        assert!(one.send_to(&vec![0; 65_508], here).await.is_err());
        assert!(one.send_to(b"family", "[::1]:9").await.is_err());
        assert!(UdpSocket::bind("no address").await.is_err());
        assert!(UdpSocket::bind(&[][..]).await.is_err());
    });
}
