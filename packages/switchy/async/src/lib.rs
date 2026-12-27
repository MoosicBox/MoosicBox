//! A runtime-agnostic async abstraction layer that provides a unified interface for different async runtimes.
//!
//! This crate provides a common API that can work with either Tokio or a simulator runtime,
//! allowing you to write async code once and run it in different contexts (production, testing, simulation).
//!
//! # Features
//!
//! * **Runtime abstraction**: Switch between Tokio and simulator runtimes using feature flags
//! * **Common API**: Unified interface for spawning tasks, running futures, and managing concurrency
//! * **Simulation support**: Deterministic testing with the simulator backend
//! * **Re-exported macros**: Convenient access to `select!`, `join!`, `try_join!` and testing macros
//!
//! # Backends
//!
//! The enabled features select one backend, in this order of precedence (see `build.rs`):
//!
//! 1. `simulator`: the deterministic simulator.
//! 2. `tokio`: Tokio.
//! 3. `injected`: no runtime of its own; tasks, blocking jobs, timers and the clock go to an
//!    executor installed at run time (`injected::install`), for an image such as a plugin loaded
//!    as a dynamic library. See the `injected` module (with the `injected` feature).
//! 4. `native`: switchy's own runtime.
//!
//! An image enabling `injected` uses it even when a dependency enables `native` (crates enable it
//! as their floor). Tokio hosts and simulations that also link it keep Tokio or the simulator, but
//! a host on `native` does not: one that links a crate enabling `injected`, or is built in the same
//! cargo invocation as one (features unify over one build of this crate), runs on the injected
//! backend with no executor installed, and its `Builder::build` fails saying so.
//!
//! # Examples
//!
//! Creating and using a runtime:
//!
//! ```rust
//! use switchy_async::{Builder, GenericRuntime};
//!
//! # fn main() -> Result<(), switchy_async::Error> {
//! # #[cfg(feature = "_any_backend")]
//! # {
//! let runtime = Builder::new().build()?;
//!
//! let result = runtime.block_on(async {
//!     // Your async code here
//!     42
//! });
//!
//! assert_eq!(result, 42);
//! runtime.wait()?;
//! # }
//! # Ok(())
//! # }
//! ```
//!
//! Spawning tasks:
//!
//! ```rust,no_run
//! use switchy_async::{Builder, GenericRuntime};
//! # #[cfg(feature = "_any_backend")]
//! use switchy_async::task;
//!
//! # fn main() -> Result<(), switchy_async::Error> {
//! # #[cfg(feature = "_any_backend")]
//! # {
//! let runtime = Builder::new().build()?;
//!
//! runtime.block_on(async {
//!     let handle = task::spawn(async {
//!         // Background task
//!         "result"
//!     });
//!
//!     let result = handle.await.unwrap();
//!     assert_eq!(result, "result");
//! });
//!
//! runtime.wait()?;
//! # }
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    cell::RefCell,
    sync::{LazyLock, atomic::AtomicU64},
};

#[cfg(any(feature = "owned-driver", test))]
pub mod owned;

pub mod future;
pub mod socket;
pub mod stream;

#[cfg(feature = "futures")]
pub use futures;
#[cfg(feature = "macros")]
pub use switchy_async_macros::{inject_yields, inject_yields_mod};

#[cfg(all(feature = "macros", switchy_owned))]
#[doc(hidden)]
pub use switchy_async_macros::select_internal;

#[cfg(all(feature = "macros", switchy_owned))]
#[doc(hidden)]
pub use switchy_async_macros::join_internal;

#[cfg(all(feature = "macros", switchy_owned))]
#[doc(hidden)]
pub use switchy_async_macros::try_join_internal;

#[cfg(all(feature = "macros", feature = "simulator"))]
#[doc(hidden)]
pub use switchy_async_macros::test_internal;

#[cfg(all(feature = "macros", feature = "simulator"))]
#[doc(hidden)]
pub use switchy_async_macros::internal_test;

#[cfg(all(feature = "macros", feature = "simulator"))]
pub use switchy_async_macros::test;

// Not on the injected backend: it has no runtime of its own for a test to run on.
#[cfg(all(feature = "macros", any(switchy_tokio, switchy_native)))]
pub use switchy_async_macros::tokio_test_wrapper as test;

// Main macro re-exports
#[cfg(all(feature = "macros", feature = "simulator"))]
#[doc(hidden)]
pub use switchy_async_macros::main_internal;

#[cfg(all(feature = "macros", feature = "simulator"))]
#[doc(hidden)]
pub use switchy_async_macros::internal_main;

#[cfg(all(feature = "macros", feature = "simulator"))]
pub use switchy_async_macros::main;

#[cfg(all(feature = "macros", any(switchy_tokio, switchy_native)))]
pub use switchy_async_macros::tokio_main_wrapper as main;

/// For tokio runtime - re-export tokio::select! as select_internal
#[cfg(all(feature = "macros", feature = "tokio", not(switchy_owned)))]
#[macro_export]
#[doc(hidden)]
macro_rules! select_internal {
    ($($tokens:tt)*) => {
        $crate::__private::tokio::select! { $($tokens)* }
    };
}

/// For tokio runtime - re-export tokio::join! as join_internal
#[cfg(all(feature = "macros", feature = "tokio", not(switchy_owned)))]
#[macro_export]
#[doc(hidden)]
macro_rules! join_internal {
    ($($tokens:tt)*) => {
        $crate::__private::tokio::join! { $($tokens)* }
    };
}

/// For tokio runtime - re-export tokio::try_join! as try_join_internal
#[cfg(all(feature = "macros", feature = "tokio", not(switchy_owned)))]
#[macro_export]
#[doc(hidden)]
macro_rules! try_join_internal {
    ($($tokens:tt)*) => {
        $crate::__private::tokio::try_join! { $($tokens)* }
    };
}

/// For tokio runtime - re-export `tokio::test` as `test_internal`
#[cfg(all(feature = "macros", feature = "tokio", not(switchy_owned)))]
pub use crate::tokio::test as test_internal;

/// For tokio runtime - re-export `tokio::main` as `main_internal`
#[cfg(all(feature = "macros", feature = "tokio", not(switchy_owned)))]
pub use crate::tokio::main as main_internal;

/// Tokio runtime implementation.
///
/// This module provides the Tokio-based async runtime implementation, including
/// task spawning, runtime management, and I/O utilities.
#[cfg(all(feature = "sync", any(feature = "_any_backend", switchy_injected)))]
mod bounded;

#[cfg(feature = "tokio")]
pub mod tokio;

/// Private module for internal re-exports.
///
/// This module is not part of the public API and may change at any time.
/// It exists to allow macros to reference tokio through a stable path.
#[cfg(feature = "tokio")]
#[doc(hidden)]
pub mod __private {
    pub use tokio;
}

/// Simulator runtime implementation.
///
/// This module provides a deterministic simulator runtime for testing async code
/// with controlled time advancement and reproducible behavior.
#[cfg(feature = "simulator")]
pub mod simulator;

/// What the native and simulator backends share (I/O, sync primitives, cancellation).
// Poll functions take `&mut Context` by convention even where they only clone its waker; lock
// guards here are scoped to the critical sections the wakes must follow (dropping one earlier
// would reorder wakes); readiness and event structs are bit sets spelled as bools.
#[allow(
    clippy::needless_pass_by_ref_mut,
    clippy::significant_drop_tightening,
    clippy::significant_drop_in_scrutinee,
    clippy::struct_excessive_bools
)]
#[cfg(any(switchy_owned, switchy_sync_only))]
pub(crate) mod shared;

/// Synchronization primitives, with no backend selected: those that only need wakers.
#[cfg(switchy_sync_only)]
pub use shared::sync;

// The injected backend (its docs are its own): present with the `injected` feature, for
// `install`; the selected backend only where neither `simulator` nor `tokio` is enabled.
#[cfg(feature = "injected")]
pub mod injected;

/// The native backend: switchy's own executor, driver and I/O.
// See `shared` for these lints.
#[allow(
    clippy::needless_pass_by_ref_mut,
    clippy::significant_drop_tightening,
    clippy::significant_drop_in_scrutinee,
    clippy::struct_excessive_bools
)]
// Under the simulator (or the injected backend) only its sockets, processes and signals are used
// (the simulator has signals of its own).
#[cfg_attr(
    any(feature = "simulator", switchy_injected),
    allow(dead_code, unused_imports)
)]
#[cfg(switchy_native_built)]
pub mod native;

// The owned `select!` codegen calls these on every backend: `switchy::unsync::select!` always
// uses it, the Tokio backend included.

/// `select!`'s pattern check for a branch: gives the closure a signature for any borrow of the
/// branch future's output (a closure passed here, not bound first, gets one).
#[cfg(feature = "macros")]
#[doc(hidden)]
pub const fn __private_select_check<F, C>(_future: &std::pin::Pin<&mut F>, check: C) -> C
where
    F: std::future::Future + ?Sized,
    C: FnMut(&F::Output) -> bool,
{
    check
}

/// The branch a non-biased `select!` polls first, among `branches`: under the simulator, drawn
/// from the run's seeded generator (so which ready branch wins replays by seed); otherwise from a
/// per-thread generator, as Tokio's.
#[cfg(feature = "macros")]
#[doc(hidden)]
#[must_use]
pub fn __private_select_start(branches: usize) -> usize {
    #[cfg(feature = "simulator")]
    {
        simulator::select_start(branches)
    }
    #[cfg(not(feature = "simulator"))]
    {
        use std::cell::Cell;
        thread_local! {
            static STATE: Cell<u64> = const { Cell::new(0x9E37_79B9_7F4A_7C15) };
        }
        if branches <= 1 {
            return 0;
        }
        // xorshift64*: cheap, and only fairness depends on it.
        let next = STATE.with(|state| {
            let mut x = state.get();
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            state.set(x);
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        });
        usize::try_from(next % (branches as u64)).unwrap_or(0)
    }
}

/// Waits on multiple concurrent futures, returning when the first one completes (as
/// `tokio::select!`: `biased;`, `, if` preconditions, refutable patterns and `else`).
#[cfg(all(feature = "macros", switchy_owned))]
#[macro_export]
macro_rules! select {
    ($($tokens:tt)*) => {
        $crate::select_internal! {
            @path = $crate;
            $($tokens)*
        }
    };
}

/// Waits for every future, returning all outputs.
#[cfg(all(feature = "macros", switchy_owned))]
#[macro_export]
macro_rules! join {
    ($($tokens:tt)*) => {
        $crate::join_internal! {
            @path = $crate;
            $($tokens)*
        }
    };
}

/// Waits for every future, returning early with the first error.
#[cfg(all(feature = "macros", switchy_owned))]
#[macro_export]
macro_rules! try_join {
    ($($tokens:tt)*) => {
        $crate::try_join_internal! {
            @path = $crate;
            $($tokens)*
        }
    };
}

/// Declares task-local keys (Tokio's `task_local!` with the Tokio backend).
#[cfg(switchy_tokio)]
#[macro_export]
macro_rules! task_local {
    ($($tokens:tt)*) => {
        $crate::__private::tokio::task_local! { $($tokens)* }
    };
}

/// Pins values on the stack, shadowing their names (as `tokio::pin!`).
#[macro_export]
macro_rules! pin {
    ($($x:ident),* $(,)?) => { $(
        #[allow(unused_mut)]
        let mut $x = ::core::pin::pin!($x);
    )* };
}

// Process-wide, so started elsewhere when perturbed (see `switchy_simulation::counter_start`).
static THREAD_ID_COUNTER: LazyLock<AtomicU64> = LazyLock::new(|| {
    #[cfg(feature = "simulator")]
    let start = switchy_simulation::counter_start();
    #[cfg(not(feature = "simulator"))]
    let start = 1;
    AtomicU64::new(start)
});

thread_local! {
    static THREAD_ID: RefCell<u64> = RefCell::new(THREAD_ID_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
}

/// Returns a unique identifier for the current thread.
///
/// Each thread is assigned a monotonically increasing identifier starting from 1.
/// The same thread will always return the same ID.
#[must_use]
pub fn thread_id() -> u64 {
    THREAD_ID.with_borrow(|x| *x)
}

/// How a runtime runs its tasks; see each backend's `Handle::runtime_flavor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeFlavor {
    /// One thread runs every task; blocking it in place is not possible.
    CurrentThread,
    /// Tasks may block in place (`task::block_in_place`) and drive other futures with
    /// `Handle::block_on` meanwhile.
    MultiThread,
}

/// Errors that can occur when using the async runtime.
#[derive(Debug, switchy_error_derive::Error)]
pub enum Error {
    /// An I/O error occurred.
    #[error(transparent)]
    IO(#[from] std::io::Error),
    /// A task failed to join.
    #[cfg(any(feature = "_any_backend", switchy_injected))]
    #[error(transparent)]
    Join(#[from] task::JoinError),
}

impl From<Error> for std::io::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::IO(error) => error,
            #[cfg(any(feature = "_any_backend", switchy_injected))]
            Error::Join(error) => Self::other(error.to_string()),
        }
    }
}

/// A trait for generic async runtime operations.
///
/// This trait provides a common interface for different async runtime implementations
/// (tokio, simulator, etc.) to execute futures and wait for completion.
pub trait GenericRuntime {
    /// Runs a future to completion on the runtime.
    ///
    /// This blocks the current thread until the future completes.
    fn block_on<F: Future>(&self, future: F) -> F::Output;

    /// Waits for the runtime to finish all pending tasks.
    ///
    /// # Errors
    ///
    /// * If the `GenericRuntime` fails to join
    fn wait(self) -> Result<(), Error>;
}

/// Builder for configuring and creating async runtimes.
///
/// This builder allows you to customize runtime parameters before creating a runtime instance.
/// Use [`Builder::new`] to create a builder with default settings, then call configuration
/// methods like `Builder::max_blocking_threads` (with `rt-multi-thread`) to customize the runtime
/// behavior.
pub struct Builder {
    /// Maximum number of blocking threads (only available with `rt-multi-thread` feature).
    #[cfg(feature = "rt-multi-thread")]
    pub max_blocking_threads: Option<u16>,
    /// How the runtime runs its tasks (the simulator ignores it).
    pub flavor: RuntimeFlavor,
    /// Worker threads of a multi-thread runtime.
    #[cfg(feature = "rt-multi-thread")]
    pub worker_threads: Option<usize>,
    /// The name of the runtime's threads (native backend).
    pub thread_name: Option<String>,
    /// The stack size of the runtime's worker threads (native backend).
    pub thread_stack_size: Option<usize>,
    /// Start with the clock paused (native backend, current-thread runtimes).
    pub start_paused: bool,
}

impl Default for Builder {
    fn default() -> Self {
        Self::new()
    }
}

impl Builder {
    /// Creates a new runtime builder with default settings.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "rt-multi-thread")]
            max_blocking_threads: None,
            flavor: RuntimeFlavor::CurrentThread,
            #[cfg(feature = "rt-multi-thread")]
            worker_threads: None,
            thread_name: None,
            thread_stack_size: None,
            start_paused: false,
        }
    }

    /// A builder for a current-thread runtime (as `tokio::runtime::Builder`).
    #[must_use]
    pub const fn new_current_thread() -> Self {
        Self::new()
    }

    /// A builder for a multi-thread runtime (as `tokio::runtime::Builder`).
    #[cfg(feature = "rt-multi-thread")]
    #[must_use]
    pub const fn new_multi_thread() -> Self {
        let mut builder = Self::new();
        builder.flavor = RuntimeFlavor::MultiThread;
        builder
    }

    /// Every driver is always enabled; kept for Tokio's builder API.
    pub const fn enable_all(&mut self) -> &mut Self {
        self
    }

    /// Every driver is always enabled; kept for Tokio's builder API.
    pub const fn enable_io(&mut self) -> &mut Self {
        self
    }

    /// Every driver is always enabled; kept for Tokio's builder API.
    pub const fn enable_time(&mut self) -> &mut Self {
        self
    }

    /// Names the runtime's threads.
    pub fn thread_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.thread_name = Some(name.into());
        self
    }

    /// Sets the stack size of the runtime's worker threads.
    pub const fn thread_stack_size(&mut self, size: usize) -> &mut Self {
        self.thread_stack_size = Some(size);
        self
    }

    /// Starts the runtime with its clock paused (native backend, current-thread runtimes).
    pub const fn start_paused(&mut self, paused: bool) -> &mut Self {
        self.start_paused = paused;
        self
    }

    /// How the runtime runs its tasks (a multi-thread runtime needs `rt-multi-thread`; the
    /// simulator ignores it).
    pub const fn flavor(&mut self, flavor: RuntimeFlavor) -> &mut Self {
        self.flavor = flavor;
        self
    }

    /// Worker threads of a multi-thread runtime.
    #[cfg(feature = "rt-multi-thread")]
    pub const fn worker_threads(&mut self, threads: usize) -> &mut Self {
        self.worker_threads = Some(threads);
        self
    }

    /// Sets the maximum number of blocking threads for the runtime.
    ///
    /// This is only available when the `rt-multi-thread` feature is enabled.
    #[cfg(feature = "rt-multi-thread")]
    pub fn max_blocking_threads<T: Into<Option<u16>>>(
        &mut self,
        max_blocking_threads: T,
    ) -> &mut Self {
        self.max_blocking_threads = max_blocking_threads.into();
        self
    }
}

#[allow(unused)]
macro_rules! impl_async {
    ($module:ident $(,)?) => {
        pub use $module::task;

        pub use $module::runtime;

        #[cfg(feature = "io")]
        pub use $module::io;
        #[cfg(all(feature = "net", any(switchy_tokio, switchy_native_built)))]
        pub use $module::net;
        // The injected backend has the native runtime's when `native` is built, else none. The
        // simulator always has its own, so code using them compiles whoever enables it.
        #[cfg(all(feature = "process", any(not(switchy_injected), switchy_native_built)))]
        pub use $module::process;
        // The simulator has its own; the injected backend the native runtime's, if built.
        #[cfg(all(
            feature = "signal",
            any(feature = "simulator", switchy_tokio, switchy_native_built)
        ))]
        pub use $module::signal;
        #[cfg(feature = "sync")]
        pub use $module::sync;
        #[cfg(feature = "time")]
        pub use $module::time;
        #[cfg(feature = "util")]
        pub use $module::util;

        #[cfg(all(feature = "macros", not(switchy_owned)))]
        pub use $module::select;

        #[cfg(all(feature = "macros", not(switchy_owned)))]
        pub use $module::join;

        #[cfg(all(feature = "macros", not(switchy_owned)))]
        pub use $module::try_join;

        impl $module::runtime::Runtime {
            /// Runs a future to completion on the runtime.
            ///
            /// This blocks the current thread until the future completes.
            pub fn block_on<F: Future>(&self, f: F) -> F::Output {
                <Self as GenericRuntime>::block_on(self, f)
            }

            /// Waits for the runtime to finish all pending tasks.
            ///
            /// # Errors
            ///
            /// * If the `Runtime` fails to join
            pub fn wait(self) -> Result<(), Error> {
                <Self as GenericRuntime>::wait(self)
            }
        }

        impl Builder {
            /// Builds a new async runtime from the configured builder.
            ///
            /// # Errors
            ///
            /// * If the underlying `Runtime` fails to build
            pub fn build(&self) -> Result<$module::runtime::Runtime, Error> {
                $module::runtime::build_runtime(self)
            }
        }
    };
}

#[cfg(feature = "simulator")]
impl_async!(simulator);

/// The runtime [`net`]'s sockets run on: its `runtime`, tasks and timers.
///
/// These are the selected backend's, except where the native sockets are built beside another
/// backend (the simulator, or the injected backend): those sockets need a native runtime, so
/// these are the native runtime's, and code driving the sockets (a client's deadlines, a
/// connection's driver task) waits on the runtime that polls them rather than on a backend that
/// never runs beside it.
#[cfg(all(feature = "net", any(switchy_tokio, switchy_native_built)))]
pub mod net_runtime {
    #[cfg(all(switchy_native_built, not(switchy_native)))]
    pub use crate::native::runtime;
    #[cfg(all(switchy_native_built, not(switchy_native)))]
    pub use crate::native::task;
    #[cfg(all(feature = "time", switchy_native_built, not(switchy_native)))]
    pub use crate::native::time;
    #[cfg(not(all(switchy_native_built, not(switchy_native))))]
    pub use crate::runtime;
    #[cfg(not(all(switchy_native_built, not(switchy_native))))]
    pub use crate::task;
    #[cfg(all(feature = "time", not(all(switchy_native_built, not(switchy_native)))))]
    pub use crate::time;

    /// Builds a runtime of this module with the settings of `builder`.
    /// [`Builder::build`](crate::Builder::build) builds one of the selected backend, which may be
    /// another one.
    ///
    /// # Errors
    ///
    /// * If the underlying `Runtime` fails to build
    pub fn build(builder: &crate::Builder) -> Result<runtime::Runtime, crate::Error> {
        runtime::build_runtime(builder)
    }
}

#[cfg(switchy_native)]
impl_async!(native);

#[cfg(switchy_injected)]
impl_async!(injected);

#[cfg(switchy_tokio)]
impl_async!(tokio);

// Note: test macro is defined above via macro_rules!

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex},
        thread,
    };

    use super::thread_id;

    #[cfg(feature = "_any_backend")]
    use super::{Builder, Error};

    #[test_log::test]
    fn thread_id_is_unique_across_threads() {
        let ids = Arc::new(Mutex::new(Vec::new()));

        let mut handles = vec![];
        for _ in 0..10 {
            let ids_clone = Arc::clone(&ids);
            handles.push(thread::spawn(move || {
                let id = thread_id();
                ids_clone.lock().unwrap().push(id);
            }));
        }

        for handle in handles {
            handle.join().unwrap();
        }

        let (sorted_len, ids_len) = {
            let ids = ids.lock().unwrap();
            let mut sorted = ids.clone();
            sorted.sort_unstable();
            sorted.dedup();
            (sorted.len(), ids.len())
        };

        // All thread IDs should be unique
        assert_eq!(sorted_len, ids_len);
    }

    #[test_log::test]
    fn thread_id_is_consistent_within_thread() {
        let id1 = thread_id();
        let id2 = thread_id();
        let id3 = thread_id();

        // Same thread should always return same ID
        assert_eq!(id1, id2);
        assert_eq!(id2, id3);
    }

    #[test_log::test]
    fn thread_id_is_monotonically_increasing() {
        let main_id = thread_id();

        let spawned_id = thread::spawn(thread_id).join().unwrap();

        // Spawned thread should have a higher ID (allocated after main thread)
        assert!(spawned_id > main_id);
    }

    #[cfg(feature = "_any_backend")]
    #[test_log::test]
    fn error_from_io_error() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "test error");
        let err: Error = io_err.into();
        assert!(matches!(err, Error::IO(_)));
    }

    #[cfg(feature = "_any_backend")]
    #[test_log::test]
    fn builder_default_is_same_as_new() {
        let builder1 = Builder::default();
        let builder2 = Builder::new();

        #[cfg(feature = "rt-multi-thread")]
        assert_eq!(builder1.max_blocking_threads, builder2.max_blocking_threads);

        // Both should be able to build successfully
        let _runtime1 = builder1.build().unwrap();
        let _runtime2 = builder2.build().unwrap();
    }

    #[cfg(all(feature = "_any_backend", feature = "rt-multi-thread"))]
    #[test_log::test]
    fn builder_max_blocking_threads_configuration() {
        let mut builder = Builder::new();

        // Test setting with u16
        builder.max_blocking_threads(4);
        assert_eq!(builder.max_blocking_threads, Some(4));

        // Test setting with Option<u16>
        builder.max_blocking_threads(Some(8));
        assert_eq!(builder.max_blocking_threads, Some(8));

        // Test setting with None
        builder.max_blocking_threads(None);
        assert_eq!(builder.max_blocking_threads, None);
    }
}

/// The operating system's processes, whatever the backend.
///
/// Tokio's or the native runtime's; under a simulation that also builds the native runtime, the
/// native runtime's, for code it links but never runs (the simulator's own `process` is
/// simulated).
#[cfg(all(feature = "process", any(switchy_tokio, switchy_native_built)))]
pub mod os {
    #[cfg(switchy_tokio)]
    pub use crate::tokio::process;

    #[cfg(not(switchy_tokio))]
    pub use crate::native::process;
}

/// Implements the selected backend's I/O traits for a newtype over Tokio I/O.
///
/// `AsyncRead`, `AsyncWrite` and `AsyncSeek`, for newtype `$ty` whose field `.0` implements
/// Tokio's; with the Tokio backend selected (where the traits are Tokio's already) it expands
/// to nothing. For crates whose types wrap Tokio I/O (`switchy_fs`'s Tokio files), so they work
/// on every backend.
#[cfg(all(feature = "tokio", feature = "io", switchy_owned))]
#[macro_export]
macro_rules! impl_backend_io_for_tokio_newtype {
    ($ty:ty) => {
        impl $crate::io::AsyncRead for $ty {
            fn poll_read(
                mut self: ::std::pin::Pin<&mut Self>,
                cx: &mut ::std::task::Context<'_>,
                buf: &mut $crate::io::ReadBuf<'_>,
            ) -> ::std::task::Poll<::std::io::Result<()>> {
                $crate::tokio_compat::poll_read(::std::pin::Pin::new(&mut self.0), cx, buf)
            }
        }

        impl $crate::io::AsyncWrite for $ty {
            fn poll_write(
                mut self: ::std::pin::Pin<&mut Self>,
                cx: &mut ::std::task::Context<'_>,
                buf: &[u8],
            ) -> ::std::task::Poll<::std::io::Result<usize>> {
                $crate::__private::tokio::io::AsyncWrite::poll_write(
                    ::std::pin::Pin::new(&mut self.0),
                    cx,
                    buf,
                )
            }

            fn poll_flush(
                mut self: ::std::pin::Pin<&mut Self>,
                cx: &mut ::std::task::Context<'_>,
            ) -> ::std::task::Poll<::std::io::Result<()>> {
                $crate::__private::tokio::io::AsyncWrite::poll_flush(
                    ::std::pin::Pin::new(&mut self.0),
                    cx,
                )
            }

            fn poll_shutdown(
                mut self: ::std::pin::Pin<&mut Self>,
                cx: &mut ::std::task::Context<'_>,
            ) -> ::std::task::Poll<::std::io::Result<()>> {
                $crate::__private::tokio::io::AsyncWrite::poll_shutdown(
                    ::std::pin::Pin::new(&mut self.0),
                    cx,
                )
            }
        }

        impl $crate::io::AsyncSeek for $ty {
            fn start_seek(
                mut self: ::std::pin::Pin<&mut Self>,
                position: ::std::io::SeekFrom,
            ) -> ::std::io::Result<()> {
                $crate::__private::tokio::io::AsyncSeek::start_seek(
                    ::std::pin::Pin::new(&mut self.0),
                    position,
                )
            }

            fn poll_complete(
                mut self: ::std::pin::Pin<&mut Self>,
                cx: &mut ::std::task::Context<'_>,
            ) -> ::std::task::Poll<::std::io::Result<u64>> {
                $crate::__private::tokio::io::AsyncSeek::poll_complete(
                    ::std::pin::Pin::new(&mut self.0),
                    cx,
                )
            }
        }
    };
}

/// See the other definition: with the Tokio backend selected the traits are Tokio's already.
#[cfg(all(feature = "tokio", feature = "io", not(switchy_owned)))]
#[macro_export]
macro_rules! impl_backend_io_for_tokio_newtype {
    ($ty:ty) => {};
}

/// Bridges between Tokio's I/O traits and the selected backend's, for code that keeps Tokio
/// I/O types (HTTP stacks) while switchy's own runtime drives everything else.
///
/// With the Tokio backend selected both sides are Tokio's and these simply forward.
#[cfg(all(feature = "tokio", feature = "io"))]
pub mod tokio_compat {
    use std::{
        io,
        pin::Pin,
        task::{Context, Poll},
    };

    #[cfg(switchy_owned)]
    use std::task::ready;

    /// Polls Tokio reader `reader` into the selected backend's `ReadBuf`.
    ///
    /// # Errors
    ///
    /// * The reader's I/O error
    pub fn poll_read<R: ::tokio::io::AsyncRead + ?Sized>(
        reader: Pin<&mut R>,
        cx: &mut Context<'_>,
        buf: &mut crate::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        #[cfg(not(switchy_owned))]
        {
            reader.poll_read(cx, buf)
        }
        #[cfg(switchy_owned)]
        {
            let unfilled = buf.initialize_unfilled();
            let mut tokio_buf = ::tokio::io::ReadBuf::new(unfilled);
            ready!(reader.poll_read(cx, &mut tokio_buf))?;
            let n = tokio_buf.filled().len();
            buf.advance(n);
            Poll::Ready(Ok(()))
        }
    }

    /// Polls the selected backend's reader `reader` into Tokio's `ReadBuf`.
    ///
    /// # Errors
    ///
    /// * The reader's I/O error
    pub fn poll_read_into_tokio<R: crate::io::AsyncRead + ?Sized>(
        reader: Pin<&mut R>,
        cx: &mut Context<'_>,
        buf: &mut ::tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        #[cfg(not(switchy_owned))]
        {
            reader.poll_read(cx, buf)
        }
        #[cfg(switchy_owned)]
        {
            let unfilled = buf.initialize_unfilled();
            let mut owned = crate::io::ReadBuf::new(unfilled);
            ready!(reader.poll_read(cx, &mut owned))?;
            let n = owned.filled().len();
            buf.advance(n);
            Poll::Ready(Ok(()))
        }
    }

    /// An I/O object with both the selected backend's traits and Tokio's: wraps a value having
    /// either set and forwards the other set to it.
    #[derive(Debug)]
    pub struct Compat<T>(pub T);

    #[cfg(switchy_owned)]
    mod bridge {
        use std::{
            io,
            pin::Pin,
            task::{Context, Poll},
        };

        use super::Compat;

        impl<T: ::tokio::io::AsyncRead + Unpin> crate::io::AsyncRead for Compat<T> {
            fn poll_read(
                self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &mut crate::io::ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                super::poll_read(Pin::new(&mut self.get_mut().0), cx, buf)
            }
        }

        impl<T: ::tokio::io::AsyncWrite + Unpin> crate::io::AsyncWrite for Compat<T> {
            fn poll_write(
                self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<io::Result<usize>> {
                ::tokio::io::AsyncWrite::poll_write(Pin::new(&mut self.get_mut().0), cx, buf)
            }

            fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                ::tokio::io::AsyncWrite::poll_flush(Pin::new(&mut self.get_mut().0), cx)
            }

            fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                ::tokio::io::AsyncWrite::poll_shutdown(Pin::new(&mut self.get_mut().0), cx)
            }
        }
    }
}
