#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Structured logging: leveled events and spans with typed fields, and (with `fmt`) the
//! filters, subscriber and text sinks that write them.
//!
//! ```
//! let user = "ada";
//! switchy_log::info!(%user, attempts = 3, "signed in after {} tries", 3);
//!
//! let span = switchy_log::debug_span!("request", id = 7, status = switchy_log::field::Empty);
//! let _entered = span.enter();
//! switchy_log::warn!("slow");
//! span.record("status", 200);
//! ```
//!
//! A call site costs one relaxed load when its level is above every subscriber's maximum,
//! and one more (its cached interest) when the subscriber decided it never wants it.
//!
//! Features:
//!
//! * `fmt`: [`Filter`](filter::Filter) (`target=level` directive strings), the
//!   [`Registry`](registry::Registry) subscriber that fans records out to layers, and the
//!   text layer [`fmt::FmtLayer`].
//! * `log`: the `log` crate's records reach the subscriber ([`log_bridge::LogBridge`]), and
//!   without a subscriber this crate's events reach the `log` crate's logger.
//! * `tracing`: the `tracing` crate's events and spans reach the subscriber
//!   ([`tracing_bridge::TracingBridge`]).

pub mod dispatch;
pub mod field;
mod level;
mod macros;
mod metadata;
pub mod span;

#[cfg(feature = "fmt")]
pub mod filter;
#[cfg(feature = "fmt")]
pub mod fmt;
#[cfg(feature = "fmt")]
pub mod registry;

#[cfg(feature = "log")]
pub mod log_bridge;
#[cfg(feature = "tracing")]
pub mod tracing_bridge;

pub use dispatch::{
    Event, Parent, SetGlobalDefaultError, Subscriber, level_enabled, max_level, set_global_default,
    with_default,
};
pub use level::{Level, LevelFilter, ParseLevelError, ParseLevelFilterError};
pub use metadata::{Callsite, Interest, Kind, Metadata};
pub use span::{Entered, Instrument, Instrumented, Span, SpanData};
