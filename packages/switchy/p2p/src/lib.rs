//! Peer-to-peer connections between identities.
//!
//! A peer is its Ed25519 public key ([`PeerId`]); addresses ([`PeerAddr`])
//! are only hints for finding it. Every backend implements the same
//! contract ([`Endpoint`], [`Incoming`], [`Connection`], [`SendStream`],
//! [`RecvStream`]): dial a peer by identity for an application protocol,
//! prove both identities in the handshake, then carry any number of
//! reliable, ordered bidirectional streams (and optionally unreliable
//! datagrams) over whichever route reaches the peer, direct or relayed,
//! reported as [`RouteInfo`]s.
//!
//! # Runtimes
//!
//! The core (identities, addresses, routes, errors, the endpoint contract
//! and [`observe`]) needs no particular async runtime. It depends on
//! `switchy_async` with its `native` backend only as the floor: a build
//! where anything enables `switchy_async/tokio` or `switchy_async/simulator`
//! runs on that instead, so the consumer selects the runtime. The stream
//! traits are `switchy_async::io`'s, whichever backend that is.
//!
//! * no backend feature: any runtime; `switchy_async`'s native one unless
//!   the build selects Tokio or the simulator, or enables
//!   `switchy_async/injected` (an image with no runtime of its own, running
//!   on the executor its host installs).
//! * `iroh`: Tokio (the feature enables `switchy_async/tokio`).
//! * `simulator`: the switchy simulator (enables `switchy_async/simulator`).
//! * `test-utils`: the conformance suite runs on whichever runtime is
//!   selected (for iroh, Tokio).
//!
//! # Features
//!
//! * `simulator`: `simulator`, a backend over the deterministic
//!   simulated network of switchy simulations (`switchy_network`), with
//!   relays, partitions, loss and crashes, for testing code built on this
//!   contract. It is not a default feature, and production builds must not
//!   enable it: it turns on `switchy_random/simulator`, which makes every
//!   key and nonce in the build come from the simulation's seeded generator.
//! * `serde`: `Serialize`/`Deserialize` for [`PeerId`] (text in
//!   human-readable formats, 32 bytes otherwise, as iroh's keys) and
//!   [`SecretKey`].
//! * `test-utils`: `conformance`, the test suite every backend passes,
//!   generic over any [`Endpoint`].
//! * `iroh`: `iroh`, the iroh peer-to-peer backend (runs on Tokio), with
//!   conversions between [`PeerId`]/[`SecretKey`] and iroh's keys.
//! * `iroh-test-relay`: local iroh relay servers for tests.
//!
//! # Example
//!
//! ```rust
//! # #[cfg(feature = "simulator")]
//! # {
//! use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
//! use switchy_p2p::simulator::{SimEndpoint, SimEndpointConfig, simulate};
//! use switchy_p2p::{
//!     Connection as _, Endpoint as _, EndpointConfig, Incoming as _, SecretKey, SendStream as _,
//!     TransportLimits,
//! };
//!
//! let echoed = simulate(1, || async {
//!     let config = |node: &str| {
//!         let endpoint =
//!             EndpointConfig::new(SecretKey::generate()).with_protocols(vec![b"echo".to_vec()]);
//!         SimEndpointConfig::new(node, endpoint)
//!     };
//!     let alice = SimEndpoint::bind(config("alice")).unwrap();
//!     let bob = SimEndpoint::bind(config("bob")).unwrap();
//!     let bob_addr = bob.addr();
//!
//!     switchy_async::task::spawn(async move {
//!         let connection = bob.accept().await.unwrap().accept().await.unwrap();
//!         let (mut send, mut recv) = connection.accept_bi().await.unwrap();
//!         let mut message = vec![];
//!         recv.read_to_end(&mut message).await.unwrap();
//!         send.write_all(&message).await.unwrap();
//!         send.finish().unwrap();
//!         connection.closed().await;
//!     });
//!
//!     let connection = alice
//!         .connect(&bob_addr, b"echo", &TransportLimits::default())
//!         .await
//!         .unwrap();
//!     let (mut send, mut recv) = connection.open_bi().await.unwrap();
//!     send.write_all(b"hi").await.unwrap();
//!     send.finish().unwrap();
//!     let mut echoed = vec![];
//!     recv.read_to_end(&mut echoed).await.unwrap();
//!     echoed
//! });
//! assert_eq!(echoed, b"hi");
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "simulator")]
pub mod simulator;

#[cfg(any(test, feature = "test-utils"))]
pub mod conformance;

pub mod addr;
pub mod endpoint;
pub mod error;
pub mod identity;
#[cfg(feature = "iroh")]
pub mod iroh;
pub mod observe;
pub mod route;

pub use addr::{AddrHint, IncomingAddr, PeerAddr, RelayHints, same_relay};
pub use endpoint::{
    Connection, DialOptions, Endpoint, EndpointConfig, EndpointStatus, Incoming, RecvStream,
    SendStream, Stopped, TransportLimits,
};
pub use error::{
    CloseReason, ConnectError, ConnectStage, DatagramError, NO_APPLICATION_PROTOCOL, StreamError,
};
pub use identity::{KeyError, PeerId, SecretKey, Signature};
pub use observe::{
    ConnectionEvent, Detail, Details, EndpointEvent, Events, Missed, Observed, Observer, Recorder,
};
pub use route::{RelayStatus, RouteInfo, RouteKind, RouteStats};
