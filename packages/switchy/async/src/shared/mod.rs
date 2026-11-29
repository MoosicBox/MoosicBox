//! What the native and simulator backends share: the I/O traits and utilities, the
//! synchronization primitives and the cancellation token, none of which needs Tokio.

pub(crate) mod faults;
#[cfg(feature = "io")]
pub mod io;
#[cfg(feature = "sync")]
pub mod sync;
pub(crate) mod task;
pub(crate) mod task_local;
#[cfg(feature = "util")]
pub mod util;
#[cfg(any(feature = "sync", feature = "util"))]
pub(crate) mod waiters;
