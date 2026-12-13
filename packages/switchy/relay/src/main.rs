//! `switchy-relay`: an iroh relay server from a TOML file in iroh-relay's
//! format.
//!
//! ```sh
//! switchy-relay --config relay.toml
//! switchy-relay --dev   # plain HTTP on [::]:3340, for local development
//! ```
//!
//! Like iroh-relay, it reads `IROH_RELAY_ACCESS_TOKEN` (replacing a
//! `shared_token` access list with that one token) and
//! `IROH_RELAY_ACME_URL` (an ACME directory instead of Let's Encrypt's),
//! and logs per `RUST_LOG`. It stops gracefully on Ctrl-C or SIGTERM.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::net::{Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use switchy_relay::{Access, Relay, RelayConfig};
use tracing_subscriber::EnvFilter;

/// The HTTP port of `--dev` without a configured address.
const DEV_HTTP_PORT: u16 = 3340;

/// An iroh relay server.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// A TOML configuration in iroh-relay's format; without one, iroh-relay's
    /// defaults (plain HTTP on `[::]:80`, metrics on `[::]:9090`).
    #[arg(long, short, visible_alias = "config-path")]
    config: Option<PathBuf>,
    /// Local development: plain HTTP even with a `tls` section (its
    /// certificate then serves QUIC address discovery only), on
    /// `[::]:3340` unless `http_bind_addr` says otherwise.
    #[arg(long)]
    dev: bool,
}

/// The configuration `cli` and the environment describe.
fn configuration(cli: &Cli) -> Result<RelayConfig, switchy_relay::Error> {
    let mut config = match &cli.config {
        Some(path) => RelayConfig::load(path)?,
        None => RelayConfig::default(),
    };
    if let Ok(token) = std::env::var("IROH_RELAY_ACCESS_TOKEN")
        && matches!(config.access, Access::SharedToken(_))
    {
        config.access = Access::SharedToken(vec![token]);
    }
    if let (Ok(url), Some(tls)) = (std::env::var("IROH_RELAY_ACME_URL"), config.tls.as_mut()) {
        tls.acme_directory_url = Some(url);
    }
    if cli.dev {
        if let Some(tls) = config.tls.as_mut() {
            tls.dangerous_http_only = true;
        }
        if config.http_bind_addr.is_none() {
            config.http_bind_addr = Some(SocketAddr::from((Ipv6Addr::UNSPECIFIED, DEV_HTTP_PORT)));
        }
    }
    Ok(config)
}

/// Until Ctrl-C (or, on Unix, SIGTERM).
async fn stop_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("a SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn run(cli: Cli) -> Result<(), switchy_relay::Error> {
    let mut relay = Relay::spawn(configuration(&cli)?).await?;
    eprintln!(
        "switchy-relay: {} (http {}, https {}, quic {}, metrics {})",
        relay.url().unwrap_or("not relaying"),
        shown(relay.http_addr()),
        shown(relay.https_addr()),
        shown(relay.quic_addr()),
        shown(relay.metrics_addr()),
    );
    tokio::select! {
        biased;
        () = stop_signal() => relay.shutdown().await,
        stopped = relay.stopped() => stopped,
    }
}

fn shown(addr: Option<SocketAddr>) -> String {
    addr.map_or_else(|| "off".into(), |addr| addr.to_string())
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::from_default_env())
        .init();
    // iroh-relay's own TLS clients (ACME) use the process default.
    let _ = rustls::crypto::ring::default_provider().install_default();

    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("switchy-relay: {error}");
            ExitCode::FAILURE
        }
    }
}
