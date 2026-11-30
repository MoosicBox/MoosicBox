//! The native backend: switchy's own executor, driver and I/O, with no Tokio.
//!
//! See `docs/native-runtime-contract.md` for what it provides and how.

mod blocking;
mod driver;
#[cfg(all(unix, any(feature = "net", feature = "process")))]
mod io_source;
mod scheduler;
mod sys;

pub mod runtime;
pub mod task;

#[cfg(feature = "io")]
pub mod io;
#[cfg(feature = "net")]
pub mod net;
#[cfg(all(feature = "process", unix))]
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
