//! What the native and simulator backends share: the I/O traits and utilities, the
//! synchronization primitives and the cancellation token, none of which needs Tokio.

#[cfg(any(feature = "sync", feature = "util"))]
pub mod faults;
#[cfg(feature = "io")]
pub mod io;
#[cfg(any(switchy_native_built, switchy_injected))]
pub mod join;
#[cfg(feature = "sync")]
pub mod sync;
pub mod task;
pub mod task_local;
#[cfg(feature = "util")]
pub mod util;
#[cfg(any(feature = "sync", feature = "util"))]
pub mod waiters;
