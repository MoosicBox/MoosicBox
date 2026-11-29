//! The native backend: switchy's own executor, driver and I/O, with no Tokio.
//!
//! See `docs/native-runtime-contract.md` for what it provides and how.

/// The error of an I/O object created outside a runtime.
#[cfg(any(feature = "net", feature = "process"))]
pub(crate) fn no_runtime() -> std::io::Error {
    std::io::Error::other(
        "there is no reactor running, must be called from the context of a native runtime",
    )
}

mod blocking;
#[cfg(feature = "io")]
mod blocking_io;
mod driver;
#[cfg(all(unix, any(feature = "net", feature = "process")))]
mod io_source;
mod scheduler;
mod sys;
#[cfg(all(windows, feature = "net"))]
mod windows_io;

pub mod runtime;
pub mod task;

#[cfg(feature = "io")]
pub mod io;
#[cfg(feature = "net")]
pub mod net;
#[cfg(all(feature = "process", unix))]
pub mod process;
#[cfg(all(feature = "process", windows))]
#[path = "process_windows.rs"]
pub mod process;
#[cfg(feature = "signal")]
pub mod signal;
#[cfg(feature = "sync")]
pub use crate::shared::sync;
#[cfg(feature = "time")]
pub mod time;
// The driver notes paused clocks through it; its timers are unused without `time`.
#[cfg(not(feature = "time"))]
#[allow(dead_code)]
pub(crate) mod time;
#[cfg(feature = "util")]
pub use crate::shared::util;
