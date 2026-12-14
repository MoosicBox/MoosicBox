//! `switchy-share-relay`: a public relay for links to apps on machines that
//! dial it.
//!
//! ```sh
//! switchy-share-relay --domain share.example.com \
//!     --tls-cert wildcard.pem --tls-key wildcard-key.pem --http 0.0.0.0:443
//! ```
//!
//! It prints its endpoint id and the address hosts dial; point `*.<domain>`
//! (DNS) at it, and open the QUIC port (UDP) and the HTTP(S) port (TCP).
//! Hosts publish with `switchy_connect`'s default `PublishConfig`. It logs
//! per `RUST_LOG` and stops on Ctrl-C.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use switchy_connect::publish::PublishConfig;
use switchy_p2p::iroh::{IrohConfig, IrohEndpoint, RelayMode};
use switchy_p2p::{Endpoint as _, EndpointConfig};
use switchy_share_relay::front::{DefaultSite, load_tls};
use switchy_share_relay::server::{BLOCKLIST_INTERVAL, Server};
use switchy_share_relay::{PublicBase, ShareRelay, host_transport_limits, load_or_create_key};
use tracing_subscriber::EnvFilter;

/// A public relay for links to apps on machines that dial it.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// The links' domain: a slug's link is `https://<slug>.<domain>/`.
    #[arg(long)]
    domain: String,
    /// Where the public front listens (HTTP, and HTTPS with a certificate).
    #[arg(long, default_value = "0.0.0.0:8080")]
    http: SocketAddr,
    /// Where hosts dial the relay (QUIC, UDP).
    #[arg(long, default_value = "0.0.0.0:4433")]
    quic: SocketAddr,
    /// The links' scheme: `https`, or `http` for a relay without TLS
    /// anywhere.
    #[arg(long, default_value = "https")]
    public_scheme: String,
    /// The links' port (default: the scheme's).
    #[arg(long)]
    public_port: Option<u16>,
    /// Where the relay keeps its key.
    #[arg(long, default_value = "switchy-share-relay.key")]
    key_file: PathBuf,
    /// A PEM certificate chain for `*.<domain>`: serve HTTPS directly.
    #[arg(long, requires = "tls_key")]
    tls_cert: Option<PathBuf>,
    /// The certificate's PEM private key.
    #[arg(long, requires = "tls_cert")]
    tls_key: Option<PathBuf>,
    /// Where to report abuse, shown on the relay's index page.
    #[arg(long)]
    contact: Option<String>,
    /// A file of blocked hosts' keys, one per line (`#` comments), read
    /// again every 30 seconds.
    #[arg(long)]
    blocked: Option<PathBuf>,
    /// Use n0's iroh relays (for hosts whose UDP doesn't reach this one);
    /// otherwise direct paths only.
    #[arg(long)]
    iroh_relays: bool,
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let key = load_or_create_key(&cli.key_file)?;
    let config = PublishConfig::new();
    let mut base = EndpointConfig::new(key).with_protocols(vec![config.protocol.clone()]);
    base.limits = host_transport_limits();
    let mut iroh = IrohConfig::new(base).with_bind_addr(cli.quic);
    if !cli.iroh_relays {
        iroh = iroh.with_relay(RelayMode::Disabled);
    }
    let endpoint = IrohEndpoint::bind(&iroh).await?;
    let listener = switchy_tcp::TcpListener::bind(cli.http.to_string()).await?;
    let mut links = PublicBase::new(cli.public_scheme, cli.domain);
    if let Some(port) = cli.public_port {
        links = links.with_port(port);
    }
    let relay = ShareRelay::new(links.clone(), config);
    let mut server = Server::new(
        relay,
        Arc::new(DefaultSite {
            contact: cli.contact,
        }),
    );
    if let (Some(cert), Some(key)) = (&cli.tls_cert, &cli.tls_key) {
        server = server.with_tls(load_tls(cert, key)?);
    }
    if let Some(path) = cli.blocked {
        server = server.with_blocklist(path, BLOCKLIST_INTERVAL);
    }
    let running = server.start(endpoint, listener)?;
    let hints: Vec<String> = running
        .endpoint()
        .addr()
        .hints
        .iter()
        .map(ToString::to_string)
        .collect();
    println!("relay id: {}", running.endpoint().id());
    println!("hosts dial it at: {}", hints.join(", "));
    println!("links: {}", links.url("<slug>"));
    tokio::signal::ctrl_c().await?;
    running.stop().await;
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("switchy-share-relay: {error}");
            ExitCode::FAILURE
        }
    }
}
