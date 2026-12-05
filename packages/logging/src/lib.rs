//! Logging utilities and macros for `MoosicBox` services.
//!
//! This crate provides optional integration with `free_log_client` for structured
//! logging initialization, as well as convenience macros and re-exports for
//! runtime log emission.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![doc = include_str!("../README.md")]

#[cfg(feature = "free_log")]
mod free_log;

#[cfg(feature = "free_log")]
pub use free_log::*;

#[cfg(feature = "console-subscriber")]
pub mod console;

#[cfg(feature = "console-subscriber")]
pub use console::{console_subscriber_layer, tokio_console_enabled};

#[cfg(feature = "otel")]
pub mod otel;

#[cfg(feature = "otel")]
pub use otel::{OtelConfig, OtelGuard, OtelLayers, otel_layers, otel_layers_from_env};

#[cfg(feature = "macros")]
mod macros;

#[cfg(feature = "macros")]
pub use macros::*;
