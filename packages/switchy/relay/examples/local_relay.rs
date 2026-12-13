//! Two `switchy_connect` nodes linked through a relay this process hosts.
//!
//! A relay starts on loopback ([`Relay::local`]); Alice and Bob are iroh
//! nodes homed on it alone (no public relays, no address lookup). Alice
//! dials Bob by his id only: her node finds him at the relay, and the link
//! starts there (iroh moves it to a direct path when it finds one, here
//! on loopback). Bob echoes a stream; the relay's counters show the
//! traffic it carried.
//!
//! ```sh
//! cargo run -p switchy_relay --example local_relay
//! ```
//!
//! A deployed relay is the same [`Relay::spawn`] with a public
//! `RelayConfig` (TLS, QUIC address discovery, limits), or the
//! `switchy-relay` binary with a TOML file; nodes home on its public URL.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::time::Duration;

use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_connect::homes::{Home, Homes};
use switchy_connect::node::Node;
use switchy_p2p::{PeerAddr, SecretKey};
use switchy_relay::Relay;

const PROTOCOL: &[u8] = b"local-relay-example/1";

/// A node homed on `relay` alone.
async fn node(relay: &str) -> Node {
    Node::builder(SecretKey::generate())
        .protocol(PROTOCOL)
        .dial_timeout(Duration::from_secs(20))
        .bind_iroh_homes(Homes::new([Home::new("local", [relay])]))
        .await
        .expect("bind an iroh endpoint")
        .build()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let relay = Relay::local().await?;
    let url = relay.url().expect("a relaying relay").to_owned();
    println!("relay at {url}");

    let alice = node(&url).await;
    let bob = node(&url).await;

    // Bob echoes every stream of the links peers open to him.
    let bob_id = bob.id();
    let echo = tokio::spawn(async move {
        let link = bob.accept().await.expect("a link from alice");
        let (mut send, mut recv) = link.accept_bi().await.expect("a stream");
        let mut buffer = Vec::new();
        recv.read_to_end(&mut buffer).await.expect("read");
        send.write_all(&buffer).await.expect("write");
        send.finish().expect("finish");
        // Keep the link (and node) until alice has read the echo.
        link.closed().await;
        bob.close(0, b"done").await;
    });

    // Bob's id is enough: alice dials him at her home relay.
    let link = alice.connect(PeerAddr::new(bob_id)).await?;
    println!("alice's link to bob:");
    for route in &link.report().routes {
        println!("    {route}");
    }

    let (mut send, mut recv) = link.open_bi().await?;
    send.write_all(b"hello through my own relay").await?;
    send.finish()?;
    let mut echoed = Vec::new();
    recv.read_to_end(&mut echoed).await?;
    println!("echoed: {}", String::from_utf8_lossy(&echoed));

    alice.close(0, b"done").await;
    echo.await?;
    let metrics = relay.metrics();
    println!(
        "the relay admitted {} connections and relayed {} packets ({} bytes)",
        metrics.accepts, metrics.send_packets_sent, metrics.bytes_sent
    );
    relay.shutdown().await?;
    Ok(())
}
