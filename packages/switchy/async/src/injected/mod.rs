//! The injected backend: tasks, blocking jobs, timers and the clock delegated to an executor
//! installed at run time.
//!
//! For an image with no runtime of its own that is handed one when it is loaded: a plugin built
//! as a dynamic library, say, whose host runs the only runtime in the process. Such an image
//! cannot use the host's Tokio (a dynamic library has its own copy of Tokio's statics) and must
//! not start a runtime of its own. With the `injected` feature (and neither `simulator` nor
//! `tokio`, which take precedence: see the crate's build script), `switchy_async::task`,
//! `switchy_async::time` and everything built on them run on whatever [`Executor`] the image's
//! loader passes to [`install`], once, before any task is spawned:
//!
//! * [`Executor::spawn`] runs a [`Task`]: it polls it, and polls it again after each wake of the
//!   waker it polled it with, until it completes. `switchy_async` keeps everything else of the
//!   task on its side: its output and `JoinHandle`, aborts (an aborted task completes at its
//!   next poll, so the executor needs no abort of its own), panics (caught: a task's poll never
//!   unwinds into the executor) and [`task::try_id`].
//! * [`Executor::spawn_blocking`] runs a [`BlockingJob`] where blocking is allowed.
//! * [`Executor::now`] is the clock of [`time::Instant`], and [`Executor::timer`] makes the
//!   [`Timer`]s behind `sleep`, `timeout` and `interval`.
//!
//! Dropping a task or blocking job without finishing it (a host shutting down, or refusing new
//! work) is allowed: its `JoinHandle` reports it cancelled.
//!
//! The trait is object-safe, so a loader holding a host's function table (a `#[repr(C)]`
//! vtable of `extern "C"` functions, say) implements it once over that table and installs it as
//! a `&'static dyn Executor`: a dynamic library's tasks cross to its host as whatever the host's
//! table takes, while `switchy_async` and every crate on it stay unaware of the boundary.
//!
//! Everything else needs no executor: `sync`, `util`, `select!`, `join!`, `try_join!` and
//! `task::yield_now` only use wakers, and so work on any executor. `io` has the traits, their
//! helpers, the in-memory utilities and the standard streams (their reads and writes are blocking
//! jobs). There are no sockets, processes or signals of this backend's own: with `native` also
//! enabled (as a crate's floor), `switchy_async::net`, `process` and `signal` are the native
//! runtime's, which fail outside a native runtime ("there is no reactor running"); without it they
//! are absent. `switchy_async::runtime`'s `Runtime` starts nothing: its `block_on` polls a
//! future on the calling thread (parking it between wakes), for tests and synchronous entry points
//! in images that may block their thread.
//!
//! Calling into the backend (spawning, setting a timer, reading the clock) before [`install`]
//! panics with a message naming it, and building a runtime fails with it.
//!
//! The backend is chosen when `switchy_async` is built, by the features enabled on it over the
//! whole build: an image's `injected` loses to `tokio` or `simulator` enabled by anything else in
//! the same build, and wins over `native` (a host on `native` linking a crate that enables
//! `injected` is switched to it). [`install`] returns [`InstallError::NotSelected`] where it lost,
//! so a loader finds out before the image's first task goes to a runtime that is not there.

use std::{
    cell::Cell,
    fmt,
    future::Future,
    pin::Pin,
    sync::OnceLock,
    task::{Context, Poll},
};

#[cfg(switchy_injected)]
pub mod runtime;
#[cfg(switchy_injected)]
pub mod task;

#[cfg(all(switchy_injected, feature = "io"))]
#[path = "../native/blocking_io.rs"]
// Also the native backend's module when `native` is built: one source, compiled against each
// backend's `task` (that is the point, not a mistake).
#[allow(clippy::duplicate_mod)]
mod blocking_io;
#[cfg(all(switchy_injected, feature = "io"))]
pub mod io;
/// The OS's sockets (the native backend's): they need a native runtime, so here they only
/// compile (for code an image links but never runs).
#[cfg(all(switchy_injected, feature = "net", switchy_native_built))]
pub use crate::native::net;
/// The OS's processes (the native backend's), for code an image links but never runs.
#[cfg(all(switchy_injected, feature = "process", switchy_native_built))]
pub use crate::native::process;
/// The OS's signals (the native backend's), for code an image links but never runs.
#[cfg(all(switchy_injected, feature = "signal", switchy_native_built))]
pub use crate::native::signal;
#[cfg(all(switchy_injected, feature = "sync"))]
pub use crate::shared::sync;
#[cfg(all(switchy_injected, feature = "time"))]
pub mod time;
// Channels' timed receives sleep on it without the `time` feature too.
#[cfg(all(switchy_injected, not(feature = "time")))]
#[allow(dead_code, unreachable_pub, unused_imports)]
pub(crate) mod time;
#[cfg(all(switchy_injected, feature = "util"))]
pub use crate::shared::util;

/// Runs an image's tasks, blocking jobs and timers: what its loader installs with [`install`].
///
/// Implementations must be thread-safe: tasks spawn, and timers are made, from any thread the
/// executor (or the image) runs code on.
pub trait Executor: Send + Sync {
    /// Runs `task` to completion: polls it with [`Task::poll`] (or as a `Future`), and again
    /// after each wake of the waker it was last polled with, until it returns
    /// `Poll::Ready(())`. Polls must not overlap (the task is owned, so they cannot).
    ///
    /// Dropping the task instead (refusing it, or at shutdown) cancels it: its `JoinHandle`
    /// reports it cancelled.
    fn spawn(&self, task: Task);

    /// Runs `job` once, on a thread where blocking is allowed. Dropping it without running it
    /// cancels it.
    fn spawn_blocking(&self, job: BlockingJob);

    /// The current time on the executor's monotonic clock: `time::Instant::now`. Timers fire by
    /// it (a host with a paused clock pauses the image's too).
    fn now(&self) -> std::time::Instant;

    /// A timer that fires at `deadline` on the executor's clock. Dropping it cancels it.
    fn timer(&self, deadline: std::time::Instant) -> Box<dyn Timer>;
}

/// One timer of an [`Executor`]: what `time::Sleep` polls.
pub trait Timer: Send + Sync {
    /// `Poll::Ready(())` once the deadline has passed; otherwise `Poll::Pending`, waking the
    /// waker of `cx` (the last one passed) when it passes.
    fn poll_elapsed(&mut self, cx: &mut Context<'_>) -> Poll<()>;

    /// Moves the deadline to `deadline`: the timer is pending again until then (or fires at
    /// once if it has passed).
    fn reset(&mut self, deadline: std::time::Instant);
}

/// A spawned task, for an [`Executor`] to poll until it completes.
///
/// Its poll never unwinds: a panic of the task's future is caught and reported to its
/// `JoinHandle`. It is `Unpin` and `Send`, so an executor may move it between polls and
/// threads.
#[must_use = "a task does nothing unless polled; dropping it cancels it"]
pub struct Task {
    id: u64,
    future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
}

impl Task {
    // Only `task::spawn` makes tasks; without the backend selected there is nothing to spawn.
    #[cfg_attr(not(switchy_injected), allow(dead_code))]
    pub(crate) fn new(id: u64, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> Self {
        Self { id, future }
    }

    /// The task's id (as its `JoinHandle::id` reports it).
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Polls the task: `Poll::Ready(())` once it has completed (its output, panic or
    /// cancellation is with its `JoinHandle`); poll it again after `cx`'s waker is woken.
    pub fn poll(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        struct Restore(Option<u64>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CURRENT_TASK.with(|current| current.set(self.0));
            }
        }
        let _restore = Restore(CURRENT_TASK.with(|current| current.replace(Some(self.id))));
        self.future.as_mut().poll(cx)
    }
}

impl Future for Task {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        Self::poll(self.get_mut(), cx)
    }
}

impl fmt::Debug for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Task")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A `spawn_blocking` closure, for an [`Executor`] to run once where blocking is allowed.
///
/// Running it never unwinds: a panic is caught and reported to its `JoinHandle`.
#[must_use = "a job does nothing unless run; dropping it cancels it"]
pub struct BlockingJob {
    run: Box<dyn FnOnce() + Send + 'static>,
}

impl BlockingJob {
    // Only `task::spawn_blocking` makes jobs.
    #[cfg_attr(not(switchy_injected), allow(dead_code))]
    pub(crate) fn new(run: Box<dyn FnOnce() + Send + 'static>) -> Self {
        Self { run }
    }

    /// Runs the job on the calling thread (blocking it until the closure returns).
    pub fn run(self) {
        (self.run)();
    }
}

impl fmt::Debug for BlockingJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlockingJob").finish_non_exhaustive()
    }
}

/// Why [`install`] did not install an executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallError {
    /// This build does not run on the injected backend: `tokio` or `simulator` is enabled on
    /// `switchy_async` too (by any package of the build), and takes precedence. The image's tasks
    /// would go to that backend's runtime, which an image with no runtime of its own does not
    /// have (a dynamic library's copy of Tokio has none running). Find what enables it with
    /// `cargo tree -e features -i switchy_async`, and build the image without it.
    NotSelected,
    /// An executor was installed before: an image has one executor for its lifetime (it stays
    /// installed).
    AlreadyInstalled,
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotSelected => {
                "switchy_async's injected backend is not selected in this build (`tokio` or \
                 `simulator` is enabled too, and takes precedence)"
            }
            Self::AlreadyInstalled => {
                "an executor is already installed for switchy_async's injected backend"
            }
        })
    }
}

impl std::error::Error for InstallError {}

/// What calling into the backend before [`install`] panics (or fails) with.
#[cfg(switchy_injected)]
const NOT_INSTALLED: &str = "switchy_async's injected backend has no executor: call \
    `switchy_async::injected::install` before spawning tasks, setting timers, reading the clock \
    or building a runtime (a host meaning to run its own runtime is on this backend because a \
    crate in its build enables `switchy_async/injected`, which takes precedence over `native`)";

static EXECUTOR: OnceLock<&'static dyn Executor> = OnceLock::new();

thread_local! {
    /// The id of the task being polled on this thread, for `task::try_id`.
    static CURRENT_TASK: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Installs the executor every task, blocking job, timer and clock read of this image goes to.
///
/// Call it once, when the image is loaded and before anything spawns or sleeps, and treat an
/// error as fatal to loading the image: where the backend is not selected, the image's tasks
/// would go to a runtime it does not have.
///
/// # Errors
///
/// * [`InstallError::NotSelected`] if this build does not run on the injected backend (`tokio`
///   or `simulator` is enabled too: see [`is_selected`]); nothing is installed
/// * [`InstallError::AlreadyInstalled`] if an executor was installed before (it stays installed)
pub fn install(executor: &'static dyn Executor) -> Result<(), InstallError> {
    if !is_selected() {
        return Err(InstallError::NotSelected);
    }
    EXECUTOR
        .set(executor)
        .map_err(|_| InstallError::AlreadyInstalled)
}

/// The installed executor, if [`install`] was called.
#[must_use]
pub fn installed() -> Option<&'static dyn Executor> {
    EXECUTOR.get().copied()
}

/// Whether this build runs `switchy_async` on the injected backend: `injected` is enabled and
/// neither `simulator` nor `tokio` is.
#[must_use]
pub const fn is_selected() -> bool {
    cfg!(switchy_injected)
}

/// The installed executor.
///
/// # Panics
///
/// * If none is installed
#[cfg(switchy_injected)]
pub(crate) fn executor() -> &'static dyn Executor {
    installed().expect(NOT_INSTALLED)
}

/// The id of the task being polled on this thread, if any.
#[cfg(switchy_injected)]
pub(crate) fn current_task() -> Option<u64> {
    CURRENT_TASK.with(Cell::get)
}

#[cfg(all(test, not(switchy_injected)))]
mod tests {
    use super::*;

    struct Unused;

    impl Executor for Unused {
        fn spawn(&self, _task: Task) {
            unreachable!("never installed")
        }

        fn spawn_blocking(&self, _job: BlockingJob) {
            unreachable!("never installed")
        }

        fn now(&self) -> std::time::Instant {
            unreachable!("never installed")
        }

        fn timer(&self, _deadline: std::time::Instant) -> Box<dyn Timer> {
            unreachable!("never installed")
        }
    }

    /// Where `tokio` or `simulator` won, a loader's install fails, rather than letting the
    /// image's tasks go to a runtime it does not have.
    #[test]
    fn install_fails_where_the_backend_is_not_selected() {
        assert!(!is_selected());
        assert_eq!(install(&Unused), Err(InstallError::NotSelected));
        assert!(installed().is_none());
    }
}
