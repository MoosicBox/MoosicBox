//! Host an iroh relay server from your own code.
//!
//! `switchy_p2p`'s iroh endpoints, and the `switchy_connect` nodes over
//! them, reach each other through relays until they find a direct path
//! (or for as long as they cannot). This crate runs such a relay inside
//! any application, or as the `switchy-relay` binary: iroh-relay's own
//! server, at the version iroh's clients speak, behind a typed
//! configuration.
//!
//! * [`RelayConfig`] says what the relay serves and where: HTTP and HTTPS
//!   listeners, TLS from files, from memory, reloaded, or from Let's
//!   Encrypt ([`TlsConfig`]), QUIC address discovery (iroh's successor to
//!   STUN), rate [`Limits`], a Prometheus metrics endpoint, and which
//!   endpoints it admits ([`Access`]: everyone, lists of endpoint ids,
//!   shared tokens, or an application's own [`AccessPolicy`]). Its
//!   defaults are iroh-relay's, and with the `toml` feature it reads
//!   iroh-relay's TOML files ([`RelayConfig::from_toml`]).
//! * [`Relay::spawn`] starts one on the current Tokio runtime and returns a
//!   [`RelayHandle`]: its URL and bound addresses, its health endpoints'
//!   URLs, its counters ([`Metrics`]), and a graceful
//!   [`RelayHandle::shutdown`].
//! * [`Relay::local`] starts one on loopback over plain HTTP, for tests and
//!   examples (iroh accepts `http://` relay URLs, so no certificate needs
//!   trusting); [`Relay::local_tls`] serves HTTPS and QUIC address
//!   discovery with a self-signed certificate for clients that can trust
//!   it ([`RelayHandle::certificate`]).
//!
//! ```rust,no_run
//! # async fn run() -> Result<(), switchy_relay::Error> {
//! use switchy_relay::{Access, Relay, RelayConfig, TlsConfig};
//!
//! // A public relay with Let's Encrypt certificates and QUIC address
//! // discovery, open to everyone.
//! let relay = Relay::spawn(
//!     RelayConfig::new()
//!         .with_tls(TlsConfig::lets_encrypt(
//!             ["relay.example.com"],
//!             "ops@example.com",
//!             "/var/lib/relay/certs",
//!         ))
//!         .with_quic_addr_discovery(true)
//!         .with_access(Access::Everyone),
//! )
//! .await?;
//! # relay.shutdown().await
//! # }
//! ```
//!
//! # Health endpoints
//!
//! iroh-relay always serves these; [`RelayHandle`] gives their URLs:
//!
//! * `/ping` (200) and `/healthz` (200, a JSON status) on the relay's
//!   listener (HTTPS with TLS, else HTTP);
//! * `/generate_204` (204, iroh's captive portal check) on the plain HTTP
//!   listener.
//!
//! # Runtime
//!
//! iroh-relay runs on Tokio: start relays inside a Tokio runtime.
//!
//! # Features
//!
//! * `serde`: `Serialize`/`Deserialize` for the configuration (in
//!   iroh-relay's TOML shape) and [`Metrics`].
//! * `toml`: [`RelayConfig::from_toml`], [`RelayConfig::to_toml`] and
//!   [`RelayConfig::load`].
//! * `bin`: the `switchy-relay` binary, a drop-in for iroh-relay's.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod access;
mod cert;
mod config;
mod server;

use std::path::PathBuf;

pub use self::access::{Access, AccessPolicy, Client, Decision};
pub use self::cert::Certificate;
pub use self::config::{
    CertMode, ClientLimits, DEFAULT_HTTP_PORT, DEFAULT_HTTPS_PORT, DEFAULT_METRICS_PORT,
    DEFAULT_QUIC_PORT, Limits, RateLimit, RelayConfig, TlsConfig,
};
pub use self::server::{CERT_RELOAD_INTERVAL, Metrics, Relay, RelayHandle};
/// iroh-relay itself, for [`RelayHandle::as_iroh`].
pub use iroh_relay;
/// The DER certificate type [`Certificate`] is made of.
pub use rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// Why a relay could not be configured, started or stopped.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The configuration is inconsistent.
    #[error("invalid relay configuration: {0}")]
    Config(String),
    /// A file could not be read.
    #[error("failed to read {}: {source}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: std::io::Error,
    },
    /// A certificate or key could not be used.
    #[error("TLS: {0}")]
    Tls(String),
    /// A TOML configuration could not be read.
    #[cfg(feature = "toml")]
    #[error("invalid relay configuration file: {0}")]
    Toml(#[from] toml::de::Error),
    /// The server could not start (a socket could not be bound, say).
    #[error("failed to start the relay: {0}")]
    Spawn(#[source] iroh_relay::server::SpawnError),
    /// The server failed while running or stopping.
    #[error("the relay failed: {0}")]
    Server(String),
}
