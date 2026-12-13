//! A share link, end to end, on loopback: a relay, a host publishing a
//! local HTTP app through it, and a visitor fetching the app by its link.
//!
//! The relay accepts hosts on an iroh endpoint and visitors on a TCP port.
//! The host dials the relay, publishes `hello`, and answers the relay's
//! streams with its resolver, which joins the slug to the app's TCP port.
//! The visitor asks the relay's port for `<slug>.share.localhost` (as a
//! browser would, `*.localhost` resolving to loopback) and gets the app's
//! page. Withdrawn, the link answers 404.
//!
//! ```sh
//! cargo run -p switchy_share_relay --example share --features server
//! ```
//!
//! A deployed relay is the same [`Server`] on a public iroh endpoint and
//! port 443 with a wildcard certificate (`Server::with_tls`), or the
//! `switchy-share-relay` binary; hosts dial its endpoint id and address.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use switchy_connect::forward::{
    Destination, ForwardLimits, Forwarding, Refusal, Requester, Resolver,
};
use switchy_connect::publish::{PublishConfig, Publisher, generate_secret};
use switchy_p2p::iroh::IrohEndpoint;
use switchy_p2p::iroh::test_utils::{local_addr, local_config};
use switchy_share_relay::front::DefaultSite;
use switchy_share_relay::server::Server;
use switchy_share_relay::{PublicBase, ShareRelay};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// A tiny HTTP app on loopback answering every request with `body`.
async fn app(body: &'static str) -> std::io::Result<SocketAddr> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0; 1];
                while !head.ends_with(b"\r\n\r\n") && socket.read_exact(&mut byte).await.is_ok() {
                    head.push(byte[0]);
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    Ok(address)
}

/// The host's side: the one slug it published reaches the app.
struct App {
    slug: std::sync::Mutex<Option<String>>,
    address: SocketAddr,
}

#[async_trait]
impl Resolver for App {
    async fn resolve(&self, _requester: &Requester, target: &[u8]) -> Result<Destination, Refusal> {
        let link = self.slug.lock().unwrap().clone();
        if link.as_deref().map(str::as_bytes) != Some(target) {
            return Err(Refusal::NotFound);
        }
        tokio::net::TcpStream::connect(self.address)
            .await
            .map(Destination::stream)
            .map_err(|error| Refusal::Unavailable(error.to_string()))
    }
}

/// `GET /` for `host` through the relay's port at `front`.
async fn visit(front: SocketAddr, host: &str) -> std::io::Result<String> {
    let mut stream = tokio::net::TcpStream::connect(front).await?;
    stream
        .write_all(
            format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    Ok(response)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = PublishConfig::new();

    // The relay: hosts dial its iroh endpoint, visitors its TCP port.
    let endpoint = IrohEndpoint::bind(&local_config(vec![config.protocol.clone()])).await?;
    let relay_addr = local_addr(&endpoint);
    let listener = switchy_tcp::TcpListener::bind("127.0.0.1:0").await?;
    let front = listener.local_addr()?;
    let links = PublicBase::new("http", "share.localhost").with_port(front.port());
    let relay = ShareRelay::new(links.clone(), config.clone());
    let running = Server::new(relay, Arc::new(DefaultSite::default())).start(endpoint, listener)?;
    println!("relay {} at {front}", relay_addr.id.fmt_short());

    // The host: dials the relay, publishes, and answers visitors.
    let resolver = Arc::new(App {
        slug: std::sync::Mutex::new(None),
        address: app("hello through a share link").await?,
    });
    let host = IrohEndpoint::bind(&local_config(Vec::new())).await?;
    let publisher = Arc::new(
        Publisher::connect(&host, &relay_addr, config.clone(), Duration::from_secs(10)).await?,
    );
    let link = publisher
        .publish("hello", &generate_secret()?)
        .await?
        .map_err(|reason| format!("the relay refused: {reason}"))?;
    println!("published {}", link.url);
    *resolver.slug.lock().unwrap() = Some(link.slug.clone());
    let forwarding = Forwarding::shared(resolver, config.forward.clone(), ForwardLimits::new());
    let serving = Arc::clone(&publisher);
    let served = tokio::spawn(async move { serving.serve(&forwarding).await });

    // A visitor, by the link's host name.
    let name = links.host_name(&link.slug);
    let response = visit(front, &name).await?;
    println!(
        "visited {name}:\n{}",
        response.lines().last().unwrap_or_default()
    );

    // Withdrawn, the link is gone.
    publisher.withdraw(&link.slug).await?;
    let gone = visit(front, &name).await?;
    println!(
        "after withdrawing: {}",
        gone.lines().next().unwrap_or_default()
    );

    publisher.close();
    served.await?;
    running.stop().await;
    Ok(())
}
