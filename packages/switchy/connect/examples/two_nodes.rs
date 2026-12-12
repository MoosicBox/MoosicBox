//! Two nodes, two relays, one resumable stream, and a relay that dies.
//!
//! Each node is homed on both relays (one endpoint per relay), so the link
//! between them has a route through each. A resumable stream is opened on
//! it, the relay under its current route is taken down, and the stream
//! carries on over the other relay without a byte lost or repeated.
//!
//! It runs on the switchy simulator (a simulated network, relays and clock,
//! all in this process, deterministic for a seed), so it needs no network:
//!
//! ```sh
//! cargo run -p switchy_connect --example two_nodes --features resume
//! ```
//!
//! On a real network, the same builder binds iroh endpoints instead
//! (`NodeBuilder::bind_iroh_homes`, the `iroh` feature), or takes any
//! other backend (`NodeBuilder::backend`).

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::convert::Infallible;
use std::time::Duration;

use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_async::time::sleep;
use switchy_connect::homes::{Home, Homes};
use switchy_connect::node::Node;
use switchy_connect::resume::DEFAULT_KIND;
use switchy_connect::{Link, LinkEvent};
use switchy_p2p::simulator::{
    SimEndpoint, SimEndpointConfig, SimRelay, relay_node, relay_url, simulate,
};
use switchy_p2p::{Endpoint as _, EndpointConfig, PeerAddr, SecretKey};

const PROTOCOL: &[u8] = b"example/1";

/// Both nodes' homes: one relay each.
fn homes() -> Homes {
    Homes::new([
        Home::new("east", [relay_url("relay-east")]),
        Home::new("west", [relay_url("relay-west")]),
    ])
}

/// A node on simulated machines `{name}-0` and `{name}-1`, one per home.
async fn node(name: &str, secret: SecretKey) -> Node {
    Node::builder(secret.clone())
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
        .unwrap_or_else(|never| match never {})
        .build()
}

/// The backend new streams on `link` go to.
fn current(link: &Link) -> Option<String> {
    link.current_route().map(|route| route.backend)
}

/// Every route of `link`, as a status page shows them.
fn print_routes(link: &Link) {
    for route in &link.report().routes {
        println!("    {route}");
    }
}

fn main() {
    simulate(1, || async {
        let _relays = [
            SimRelay::spawn("relay-east", None).expect("spawn relay-east"),
            SimRelay::spawn("relay-west", None).expect("spawn relay-west"),
        ];
        // The nodes reach each other through the relays only.
        switchy_network::partition(["alice-0", "alice-1"], ["bob-0", "bob-1"]);

        let alice = node("alice", SecretKey::generate()).await;
        let bob = node("bob", SecretKey::generate()).await;

        // Bob echoes every resumable stream of the link alice opens.
        let bob_id = bob.id();
        drop(switchy_async::task::spawn(async move {
            let Some(link) = bob.accept().await else {
                return;
            };
            while let Some((_, mut stream)) = link.accept_resumable().await {
                drop(switchy_async::task::spawn(async move {
                    let mut buffer = [0; 1024];
                    while let Ok(read) = stream.read(&mut buffer).await {
                        if read == 0 || stream.write_all(&buffer[..read]).await.is_err() {
                            break;
                        }
                    }
                }));
            }
        }));

        // Bob's id is enough: alice dials him at both homes' relays.
        let link = alice.connect(PeerAddr::new(bob_id)).await.expect("a link");
        while link.routes().len() < 2 {
            sleep(Duration::from_millis(50)).await;
        }
        println!("alice's link to bob:");
        print_routes(&link);

        let mut stream = link.open_resumable(DEFAULT_KIND).await.expect("a stream");
        let mut echo = [0; 6];
        stream.write_all(b"hello ").await.expect("write");
        stream.read_exact(&mut echo).await.expect("read");
        println!("echoed: {}", String::from_utf8_lossy(&echo));

        let dying = current(&link).expect("a current route");
        let relay = if dying == "east" {
            "relay-east"
        } else {
            "relay-west"
        };
        println!("taking {relay} down");
        let mut events = link.observer().subscribe();
        switchy_network::node_down(relay);
        while let Some(Ok(observed)) = events.next().await {
            if let LinkEvent::Switched { .. } = observed.event {
                println!("{}", observed.event);
                break;
            }
        }
        print_routes(&link);

        let mut echo = [0; 5];
        stream.write_all(b"world").await.expect("write after");
        stream.read_exact(&mut echo).await.expect("read after");
        println!(
            "echoed, on the same stream: {}",
            String::from_utf8_lossy(&echo)
        );
        println!("alice's homes:");
        for line in alice.report().to_string().lines() {
            println!("    {line}");
        }
        alice.close(0, b"done").await;
    });
}
