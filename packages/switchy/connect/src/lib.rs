//! Connect to hosts by identity, over whatever reaches them.
//!
//! `switchy_connect` gives one interface for reaching another host, whether
//! the way there is a hole-punched peer-to-peer path, a relay, a LAN socket,
//! or a networking stack that does not exist yet:
//!
//! * A host is its public key ([`switchy_p2p::PeerId`]); addresses are hints.
//! * [`backend::Backend`]s are the ways of reaching hosts. The least a backend
//!   provides is an ordered byte pipe; this crate supplies identity proof,
//!   encryption and stream multiplexing over it. Backends with their own
//!   (QUIC-like ones, any `switchy_p2p` endpoint) pass them through.
//! * A [`link::Link`] is one logical connection to a peer. It carries
//!   independent streams (and datagrams when the route does), scores the
//!   routes it could use by a [`policy::RoutePolicy`], and moves to a better
//!   one make-before-break, without breaking the streams already open.
//! * With the `resume` feature, [`Link::open_resumable`] and
//!   [`Link::accept_resumable`] hand out streams that outlive their route:
//!   they follow the link to its new route and resume on another when
//!   theirs fails, without a byte lost or repeated, each of an
//!   application-defined kind with its own window and limits, within a
//!   link-wide byte budget and the routes' stream credit (see `resume`).
//! * An [`admission::Admission`] decides which peers may join the links a
//!   connector accepts, refusing a channel with a close code and reason,
//!   and setting an admitted link's limits before it answers any stream.
//! * [`homes::Homes`] bind one endpoint per set of relays (each a backend
//!   dialing through its own), so a link to a peer known at several relays
//!   has a route through each and survives one going down; a plain dial
//!   retries once through a standby home ([`homes::Homes::dial_with_retry`]).
//! * A [`relays::RelayPolicy`] chooses an application's relays (n0's with
//!   its own as a standby, n0's, its own, custom ones with standbys, or
//!   none) from code or configuration, and [`relays::Relays`] turns it,
//!   with the application's own relays, into the homes to bind
//!   ([`node::NodeBuilder::bind_relays`]).
//! * A [`pool::LinkPool`] keeps one live link per application-chosen key:
//!   concurrent callers share one dial, closed links are dialed again, and
//!   a peer refusing the protocol (or the dial) is reported to a fallback.
//! * [`policy::RoutePolicyOverrides`] (and, with `resume`,
//!   `resume::ResumeOverrides`) override only the knobs an application's
//!   configuration names; with `serde`, they read from any format serde
//!   reads.
//! * A [`node::Node`] wires all of that from one [`node::NodeBuilder`]:
//!   identity, homes and other backends, policy, resumable streams,
//!   admission, protocols, the pool's settings and a task following each
//!   link, keeping the connector, pool and homes it runs reachable.
//! * With the `forward` feature, `forward` carries byte streams and
//!   datagrams to targets a peer names (over links' resumable streams, or
//!   a plain stream the application's fallback opens), answered by the
//!   accepting side's resolver, with loopback tunnels and per-forward
//!   counters; `Node::forward` and `NodeBuilder::forwarding` wire it.
//! * With the `publish` feature, `publish` lets a host behind NAT publish
//!   named targets on a public relay it dials: the relay gives each a link
//!   (`https://<slug>.<domain>/`), and answers visitors' streams as
//!   forwards the host resolves (`publish::Publisher`; the relay's side is
//!   the `switchy_share_relay` crate).
//! * A [`fed::FedBackend`] is a backend that never dials, fed the channels
//!   another component accepted (a listener that owns its endpoint).
//! * Routes, decisions, link events, throttle evidence and connector and
//!   resumable stream reports have text forms for logs and status output
//!   (`Display`); with the `switchy_log` feature, `logging::LinkLog` logs a
//!   link's events as structured records under the caller's target.
//!
//! See the crate's README for a tour, and `examples/two_nodes.rs` for two
//! nodes linked through two relays, one of which dies.
//!
//! # Runtimes
//!
//! Connectors, links and [`P2pBackend`] spawn tasks and set timers through
//! `switchy_async`, so they run on whichever runtime the build selects
//! there: the simulator over Tokio, Tokio over `switchy_async`'s own native
//! runtime. With no feature of this crate (or of anything else in the build)
//! selecting one, that is the **native** runtime, and a connect must run
//! inside it: called from a Tokio runtime instead, its first spawn panics
//! (no native runtime is running).
//!
//! * no feature: `switchy_async`'s native runtime, unless something else in
//!   the build enables `switchy_async/tokio` or `switchy_async/simulator`.
//! * `tokio`: Tokio. Enable it when driving connectors from a Tokio
//!   runtime.
//! * `tcp`: Tokio as well (`TcpBackend`'s sockets are Tokio's). So does a
//!   `switchy_p2p` iroh endpoint (its `iroh` feature).
//! * `simulator`: the switchy simulator, for simulations only (it also makes
//!   keys and nonces come from the simulation's seed).
//!
//! An image with no runtime of its own (a plugin loaded as a dynamic library)
//! enables `switchy_async/injected` and installs its host's executor with
//! `switchy_async::injected::install`: connectors, links, the Noise upgrade
//! and the multiplexer only spawn tasks, set timers and read the clock, all of
//! which that backend delegates to the executor (`switchy_time`'s wall clock
//! needs no runtime). Only `TcpBackend` (the `tcp` feature) needs sockets.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod admission;
pub mod backend;
mod describe;
pub mod fed;
#[cfg(feature = "forward")]
pub mod forward;
pub mod homes;
pub mod link;
#[cfg(feature = "switchy_log")]
pub mod logging;
mod mux;
pub mod node;
pub mod observe;
pub mod p2p;
pub mod policy;
pub mod pool;
#[cfg(feature = "publish")]
pub mod publish;
mod record;
pub mod relays;
#[cfg(feature = "resume")]
pub mod resume;
#[cfg(feature = "serde")]
mod serde_millis;
mod status;
#[cfg(feature = "tcp")]
pub mod tcp;
#[cfg(any(test, feature = "test-utils"))]
pub mod testing;
pub mod upgrade;

#[cfg(test)]
mod admission_tests;
#[cfg(test)]
mod cross_backend_tests;
#[cfg(test)]
mod describe_tests;
#[cfg(test)]
mod homes_tests;
#[cfg(test)]
mod link_tests;
#[cfg(test)]
mod node_tests;
#[cfg(test)]
mod observe_tests;
#[cfg(test)]
mod overrides_tests;
#[cfg(test)]
mod peer_tests;
#[cfg(test)]
mod pool_tests;
#[cfg(test)]
mod relays_tests;
#[cfg(all(test, feature = "resume"))]
mod resume_link_tests;
#[cfg(test)]
mod status_tests;
#[cfg(test)]
mod test_backend;
#[cfg(test)]
mod tests;

pub use admission::{Admission, Admitted, Credential, PeerInfo, Refusal};
pub use backend::{
    Backend, BoxRecvStream, BoxSendStream, Channel, DialContext, Pipe, PipeSecurity, Session,
};
pub use fed::{FedBackend, Feed};
pub use link::{Connector, ConnectorConfig, Link, LinkEvent, LinkRoute};
pub use node::{Node, NodeBuilder};
pub use observe::{
    BackendCounters, BackendReport, ConnectorCounters, ConnectorEvent, ConnectorReport,
    CriterionScore, DecisionOutcome, LinkReport, ResumableKindReport, ResumableReport,
    RouteDecision, RouteReport, ScoredRoute, Security, SwitchReason, ThrottleEvidence,
    ThrottleSource, ThrottledRoute, TrafficCounts,
};
pub use p2p::P2pBackend;
pub use policy::{Candidate, Criterion, MeterSettings, RoutePolicy, RoutePolicyOverrides};
pub use pool::{Dial, LinkPool, PoolError};
pub use relays::{AddressLookup, RelayConfig, RelayPolicy, Relays};
#[cfg(feature = "tcp")]
pub use tcp::TcpBackend;
pub use upgrade::UpgradeConfig;
