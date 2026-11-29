//! Time utilities for the Tokio runtime.
//!
//! This module re-exports Tokio's time utilities including sleep, intervals, and timeouts.

pub use tokio::time::{
    Duration, Instant, Interval, MissedTickBehavior, Sleep, Timeout, error, error::Elapsed,
    interval, interval_at, sleep, sleep_until, timeout, timeout_at,
};

/// Paused-clock control (`switchy_async`'s `test-util` feature).
#[cfg(feature = "test-util")]
pub use tokio::time::{advance, pause, resume};
