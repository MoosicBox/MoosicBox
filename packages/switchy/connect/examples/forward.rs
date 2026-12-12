//! Forwarding: one node reaches services another names, over their link.
//!
//! Bob serves forwards with a resolver that knows two targets: `echo` (a
//! byte stream that answers with what it reads) and `reverse` (datagrams,
//! each answered reversed). Alice forwards to both over the link between
//! them, is refused a target Bob does not have, loses the relay under her
//! byte stream without losing a byte, and prints both sides' counters.
//!
//! Like `two_nodes`, it runs on the switchy simulator, in this process:
//!
//! ```sh
//! cargo run -p switchy_connect --example forward --features forward
//! ```
//!
//! A real resolver connects a TCP or UDP socket for each target; a peer
//! without links (or without room on its link for another forward) is
//! reached by the node's `ForwardFallback` on a plain stream instead.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::convert::Infallible;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, duplex};
use switchy_async::sync::{Mutex, mpsc};
use switchy_async::task::spawn;
use switchy_async::time::sleep;
use switchy_connect::forward::{
    DatagramSocket, Destination, ForwardConfig, ForwardError, ForwardLimits, Refusal, Requester,
    Resolver, encode_datagram, read_datagram,
};
use switchy_connect::homes::{Home, Homes};
use switchy_connect::node::{Node, NodeBuilder};
use switchy_p2p::simulator::{
    SimEndpoint, SimEndpointConfig, SimRelay, relay_node, relay_url, simulate,
};
use switchy_p2p::{Endpoint as _, EndpointConfig, PeerAddr, SecretKey};

const PROTOCOL: &[u8] = b"example/1";

fn homes() -> Homes {
    Homes::new([
        Home::new("east", [relay_url("relay-east")]),
        Home::new("west", [relay_url("relay-west")]),
    ])
}

/// A node on simulated machines `{name}-0` and `{name}-1`, one per home,
/// configured by `configure`.
async fn node(
    name: &str,
    secret: SecretKey,
    configure: impl FnOnce(NodeBuilder) -> NodeBuilder,
) -> Node {
    let builder = Node::builder(secret.clone())
        .protocol(PROTOCOL)
        .dial_timeout(Duration::from_secs(20))
        .bind_homes(homes(), |index, home| {
            let machine = format!("{name}-{index}");
            let relays: Vec<String> = home
                .relays
                .iter()
                .filter_map(|url| relay_node(url).map(str::to_owned))
                .collect();
            let secret = secret.clone();
            async move {
                let config = relays.into_iter().fold(
                    SimEndpointConfig::new(machine, EndpointConfig::new(secret)),
                    SimEndpointConfig::with_relay,
                );
                let endpoint = SimEndpoint::bind(config).expect("bind a simulated endpoint");
                endpoint.online().await;
                Ok::<_, Infallible>(endpoint)
            }
        })
        .await
        .unwrap_or_else(|never| match never {});
    configure(builder).build()
}

/// An in-memory echo service, standing in for a TCP connection.
fn echo_service() -> DuplexStream {
    let (near, far) = duplex(64 * 1024);
    drop(spawn(async move {
        let (mut read, mut write) = switchy_async::io::split(far);
        let _ = switchy_async::io::copy(&mut read, &mut write).await;
        let _ = write.shutdown().await;
    }));
    near
}

/// An in-memory datagram service answering each datagram reversed,
/// standing in for a connected UDP socket.
struct Reverse {
    replies: mpsc::UnboundedSender<Vec<u8>>,
    pending: Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
}

#[async_trait]
impl DatagramSocket for Reverse {
    async fn send(&self, datagram: &[u8]) -> io::Result<()> {
        let reply = datagram.iter().rev().copied().collect();
        self.replies
            .send(reply)
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    async fn recv(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let reply = self
            .pending
            .lock()
            .await
            .recv()
            .await
            .ok_or(io::ErrorKind::BrokenPipe)?;
        buffer[..reply.len()].copy_from_slice(&reply);
        Ok(reply.len())
    }
}

/// What Bob's targets mean.
struct Services;

#[async_trait]
impl Resolver for Services {
    async fn resolve(&self, requester: &Requester, target: &[u8]) -> Result<Destination, Refusal> {
        println!(
            "bob: {} asks for {} over the {}",
            requester
                .peer()
                .map_or_else(String::new, |peer| peer.fmt_short()),
            String::from_utf8_lossy(target),
            requester.route(),
        );
        match target {
            b"echo" => Ok(Destination::stream(echo_service())),
            b"reverse" => {
                let (replies, pending) = mpsc::unbounded_channel();
                Ok(Destination::datagrams(Reverse {
                    replies,
                    pending: Mutex::new(pending),
                }))
            }
            _ => Err(Refusal::NotFound),
        }
    }
}

fn main() {
    simulate(1, || async {
        let _relays = [
            SimRelay::spawn("relay-east", None).expect("spawn relay-east"),
            SimRelay::spawn("relay-west", None).expect("spawn relay-west"),
        ];
        switchy_network::partition(["alice-0", "alice-1"], ["bob-0", "bob-1"]);

        let bob = Arc::new(
            node("bob", SecretKey::generate(), |builder| {
                builder.forwarding(Services, ForwardLimits::new())
            })
            .await,
        );
        let alice = node("alice", SecretKey::generate(), |builder| {
            builder.forward_config(ForwardConfig::new())
        })
        .await;

        // Bob serves every link's forwards; other streams would come out of
        // `accept_stream`.
        let serving = Arc::clone(&bob);
        drop(spawn(async move {
            while let Some(link) = serving.accept().await {
                let serving = Arc::clone(&serving);
                drop(spawn(async move {
                    while serving.accept_stream(&link).await.is_some() {}
                }));
            }
        }));
        let bob_addr = PeerAddr::new(bob.id());

        let mut echo = alice
            .forward_to(bob_addr.clone(), b"echo")
            .await
            .expect("forward to echo");
        let mut reply = [0; 6];
        echo.stream.write_all(b"hello ").await.expect("write");
        echo.stream.read_exact(&mut reply).await.expect("read");
        println!("alice: echo said {:?}", String::from_utf8_lossy(&reply));

        let reverse = alice
            .forward_to(bob_addr.clone(), b"reverse")
            .await
            .expect("forward to reverse");
        let mut datagrams = reverse.stream;
        datagrams
            .write_all(&encode_datagram(b"stressed").expect("a datagram"))
            .await
            .expect("send a datagram");
        let answer = read_datagram(&mut datagrams)
            .await
            .expect("read a datagram")
            .expect("a datagram");
        println!("alice: reverse said {:?}", String::from_utf8_lossy(&answer));

        match alice.forward_to(bob_addr.clone(), b"printer").await {
            Err(ForwardError::Refused(refusal)) => println!("alice: printer refused: {refusal}"),
            other => println!("alice: printer: {other:?}"),
        }

        // The relay under the link dies; the forward follows the link.
        let link = alice.connect(bob_addr).await.expect("the link");
        while link.routes().len() < 2 {
            sleep(Duration::from_millis(50)).await;
        }
        let dying = link.current_route().expect("a route").backend;
        let relay = if dying == "east" {
            "relay-east"
        } else {
            "relay-west"
        };
        println!("taking {relay} down");
        switchy_network::node_down(relay);
        let mut reply = [0; 5];
        echo.stream.write_all(b"world").await.expect("write after");
        echo.stream
            .read_exact(&mut reply)
            .await
            .expect("read after");
        println!(
            "alice: echo said {:?}, on the same forward",
            String::from_utf8_lossy(&reply)
        );

        println!("alice's {}", alice.forward_report());
        if let Some(forwarding) = bob.forwarding() {
            println!("bob's {}", forwarding.report());
        }
        alice.close(0, b"done").await;
        bob.close(0, b"done").await;
    });
}
