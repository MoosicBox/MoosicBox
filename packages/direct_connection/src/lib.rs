//! Direct connections between the `MoosicBox` app and a server, encrypted end to end.
//!
//! The two find each other by their public keys ([`PeerId`]) over a `switchy_connect`
//! [`Backend`], such as a simulated or an [`iroh`] endpoint, and keep one link between them that
//! moves from route to route without breaking what runs over it.
//!
//! * [`DirectServer`] lets the devices a server knows reach its HTTP service.
//! * [`DirectClient`] gives the app an address on its own machine that stands for the server.
//!
//! Each connection to that address is a byte stream of its own over the link, so HTTP requests
//! and `WebSocket`s work as they do on a home network.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod client;
#[cfg(feature = "iroh")]
pub mod iroh;
pub mod pairing;
mod server;

pub use client::{DirectClient, DirectConnection, OpenError};
pub use server::DirectServer;
pub use switchy_connect::Backend;
pub use switchy_p2p::{PeerAddr, PeerId, SecretKey};

/// The protocol of links between app and server, with its version. A server refuses the versions
/// it doesn't take, and can take several while devices are updated.
const PROTOCOL: &[u8] = b"moosicbox/1";

/// The name of the server's HTTP service on a link.
const HTTP_TARGET: &[u8] = b"http";

/// The code a server refuses unknown devices with, and ends the links of removed ones with.
const UNKNOWN_DEVICE: u64 = 1;
