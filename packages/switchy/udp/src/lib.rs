//! UDP sockets, natively or in a simulation.
//!
//! See the crate's README for what the simulator models.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "simulator")]
pub mod simulator;

#[cfg(feature = "simulator")]
pub use simulator::{ToSocketAddrs, UdpSocket};
#[cfg(all(feature = "net", not(feature = "simulator")))]
pub use switchy_async::net::{ToSocketAddrs, UdpSocket};
