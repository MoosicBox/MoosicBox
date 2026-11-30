//! Time utilities with support for both standard system time and simulated time.
//!
//! This crate provides a unified interface for getting the current time, with the ability to
//! switch between real system time and simulated time for testing purposes. When the `simulator`
//! feature is enabled, time can be controlled programmatically for deterministic testing.
//!
//! # Monotonic intervals
//!
//! Use [`Instant::now`] and [`Instant::elapsed`] for backend-aware intervals and
//! [`Instant::remaining`] for deadlines. The legacy [`instant_now`] API returns
//! a standard-library instant: calling `.elapsed()` on that value reads the
//! real clock even when simulation is enabled.
//!
//! # Features
//!
//! * `std` - Enables standard library time functions
//! * `simulator` - Enables time simulation capabilities for testing
//! * `chrono` - Adds support for `chrono` `DateTime` types
//!
//! # Calendar
//!
//! [`calendar`] turns those times into UTC dates and RFC 3339 timestamps, with every feature
//! set: it is arithmetic, and reads no clock.
//!
//! # Examples
//!
//! ```rust
//! # #[cfg(any(feature = "simulator", feature = "std"))]
//! # {
//! use switchy_time::now;
//! use std::time::SystemTime;
//!
//! let current_time = now();
//! # let _ = current_time; // Suppress unused variable warning
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

/// Trace logging through `log` when the `log` feature is enabled; compiled out otherwise.
#[allow(unused_macros)]
macro_rules! trace {
    ($($arg:tt)*) => {{
        #[cfg(feature = "log")]
        ::log::trace!($($arg)*);
        #[cfg(not(feature = "log"))]
        if false {
            let _ = ::core::format_args!($($arg)*);
        }
    }};
}
#[allow(unused_imports)]
pub(crate) use trace;

pub mod calendar;

#[cfg(any(feature = "std", feature = "simulator"))]
mod instant;
#[cfg(any(feature = "std", feature = "simulator"))]
pub use instant::Instant;

#[cfg(feature = "std")]
pub mod standard;

#[cfg(feature = "simulator")]
pub mod simulator;

#[allow(unused)]
macro_rules! impl_time {
    ($module:ident $(,)?) => {
        pub use $module::{instant_now, now};

        #[cfg(feature = "chrono")]
        pub use $module::{datetime_local_now, datetime_utc_now};
    };
}

#[cfg(feature = "simulator")]
impl_time!(simulator);

#[cfg(all(not(feature = "simulator"), feature = "std"))]
impl_time!(standard);
