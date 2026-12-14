//! A public relay for links to apps on machines that dial it: ngrok-style
//! sharing, from your own code.
//!
//! A host behind NAT or a firewall dials the relay and publishes apps on
//! its connection (`switchy_connect`'s `publish` feature,
//! [`switchy_connect::publish::Publisher`]); the relay answers each publish
//! with a link, `https://<slug>.<domain>/`. Anyone who opens the link
//! reaches the relay's public port, which routes the request by its host
//! name to the host's connection, opens a stream to the slug there, and
//! relays bytes both ways. The host decides on every stream whether the
//! slug still reaches anything, so expiry and revocation stop new visits
//! at once; streams already joined end when the host's resolver joined
//! them with a stop signal
//! ([`switchy_connect::forward::Destination::stream_until`]).
//!
//! * [`ShareRelay`] is the core: it serves hosts' connections
//!   ([`ShareRelay::serve_host`], or [`accept_hosts`] on an endpoint),
//!   checks every publish (the slug's token binds the host's key and a
//!   secret it keeps; names, secrets, a per-host quota and a blocklist),
//!   bounds hosts' connections ([`HostLimits`]),
//!   answers with links written by a [`PublicBase`], and opens visitors'
//!   streams by slug ([`ShareRelay::open`]).
//! * With the `front` feature, `front::Front` is the public HTTP(S)
//!   front: visitors' connections routed by host name, one port serving
//!   HTTP and HTTPS, within `front::FrontLimits`, each visit knowing where
//!   its visitor came from (`front::Visit::peer`). What is the
//!   application's goes through its
//!   `front::Site`: screening requests (a notice before a link's first
//!   page, say), wrapping responses (scoping cookies), and the text of its
//!   pages.
//! * With the `server` feature, `server::Server` runs a whole relay:
//!   hosts accepted on any `switchy_p2p` endpoint, visitors on any listener,
//!   a blocklist file read again every 30 seconds, every task on the
//!   application's spawner.
//! * [`load_or_create_key`] keeps the relay's key in a file, so the address
//!   hosts are configured with survives restarts; [`parse_blocked`] and
//!   [`read_blocklist`] read blocklists.
//!
//! The relay terminates the visitors' HTTPS (it needs a certificate for
//! `*.<domain>`), so it sees the traffic it carries, as any HTTPS proxy
//! does.
//!
//! ```rust,no_run
//! # #[cfg(feature = "server")]
//! # async fn run(
//! #     endpoint: switchy_p2p::iroh::IrohEndpoint,
//! #     listener: switchy_tcp::TcpListener,
//! # ) -> std::io::Result<()> {
//! use std::sync::Arc;
//! use std::time::Duration;
//! use switchy_connect::publish::PublishConfig;
//! use switchy_share_relay::front::{DefaultSite, load_tls};
//! use switchy_share_relay::server::Server;
//! use switchy_share_relay::{PublicBase, ShareRelay};
//!
//! let relay = ShareRelay::new(PublicBase::new("https", "share.example.com"), PublishConfig::new());
//! let site = DefaultSite {
//!     contact: Some("abuse@example.com".to_owned()),
//! };
//! let running = Server::new(relay, Arc::new(site))
//!     .with_tls(load_tls("wildcard.pem".as_ref(), "wildcard-key.pem".as_ref())?)
//!     .with_blocklist("blocked.txt", Duration::from_secs(30))
//!     .start(endpoint, listener)?;
//! # running.stop().await;
//! # Ok(())
//! # }
//! ```
//!
//! # Runtime
//!
//! Tasks and timers go through `switchy_async`, on whichever runtime the
//! build selects there; the `bin` feature's binary runs on Tokio over an
//! iroh endpoint.
//!
//! # Features
//!
//! * `front`: the public HTTP(S) front (`switchy_share_relay::front`).
//! * `server`: a whole relay (`switchy_share_relay::server`).
//! * `bin`: the `switchy-share-relay` binary.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod files;
#[cfg(feature = "front")]
pub mod front;
mod links;
mod relay;
#[cfg(feature = "server")]
pub mod server;

pub use self::files::{load_or_create_key, parse_blocked, read_blocklist};
pub use self::links::PublicBase;
pub use self::relay::{
    DEFAULT_CONTROL_BURST, DEFAULT_CONTROL_PER_SECOND, DEFAULT_CONTROL_TIMEOUT,
    DEFAULT_HOST_HANDSHAKE_TIMEOUT, DEFAULT_MAX_HOSTS, DEFAULT_MAX_HOSTS_PER_IP, HostLimits,
    PublishRefusal, ShareRelay, accept_hosts, host_transport_limits,
};
