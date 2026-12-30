//! Transport-agnostic ("sans-IO") QUIC, version 1 (RFC 9000, 9001 and 9002).
//!
//! Everything here turns datagrams into events and requests into datagrams. Nothing opens a
//! socket, reads a clock, draws a random number or spawns a task: whoever drives it passes
//! those in, so the same code serves real networks and simulated ones.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![forbid(unsafe_code)]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod buffer;
mod connection;
pub mod crypto;
pub mod endpoint;
pub mod error;
mod frame;
pub mod packet;
mod params;
#[cfg(feature = "plain")]
pub mod plain;
mod ranges;
mod recovery;
mod streams;
#[cfg(feature = "tls")]
pub mod tls;
mod varint;

pub use frame::Direction;
pub use streams::{ReadError, StreamEvent, WriteError};
