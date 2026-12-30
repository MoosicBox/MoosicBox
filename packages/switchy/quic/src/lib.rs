//! QUIC (RFC 9000): endpoints, connections and streams over `switchy_udp`.
//!
//! The protocol is our own, `switchy_quic_wire`, or that of `quinn-proto` or `noq-proto`
//! ([`Backend`]). In a simulation, the same protocol runs over the simulated network without
//! encryption.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![forbid(unsafe_code)]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(any(feature = "noq", feature = "quinn"))]
mod adapter;
#[cfg(feature = "test-utils")]
pub mod conformance;
pub mod core;
mod driver;
mod endpoint;
mod error;
#[cfg(feature = "noq")]
mod noq;
mod ours;
#[cfg(feature = "quinn")]
mod quinn;

pub use core::{Closed, Config, Stats};
pub use endpoint::{
    Backend, Connection, Endpoint, EndpointConfig, RecvStream, SendStream, connect,
};
pub use error::{Error, StreamError};

/// The time by the clock of the timers, whatever else is in the build.
fn now() -> std::time::Instant {
    switchy_async::time::Instant::now().into_std()
}

/// The error for connecting from an endpoint that was not set up for it.
const NO_CLIENT: &str = "the endpoint has no TLS configuration for connecting";

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
