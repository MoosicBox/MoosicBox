//! The native runtime and its handle.

use std::{fmt, future::Future, sync::Arc, time::Duration};

use crate::{Error, GenericRuntime, RuntimeFlavor};

use super::{
    scheduler::{Config, CurrentGuard, Shared},
    task::JoinHandle,
};

pub use crate::Builder;

/// A native runtime: its scheduler, driver and blocking pool. Dropping it shuts it down: its
/// workers stop, unfinished tasks are dropped, and it waits for its blocking threads.
pub struct Runtime {
    pub(crate) shared: Arc<Shared>,
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime")
            .field("id", &self.shared.id)
            .field("flavor", &self.shared.config.flavor)
            .finish()
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    /// A current-thread runtime with default settings.
    ///
    /// # Panics
    ///
    /// * If the OS refuses the runtime's poller
    #[must_use]
    pub fn new() -> Self {
        build_runtime(&Builder::new()).expect("Failed to build native runtime")
    }

    /// A handle to this runtime.
    #[must_use]
    pub fn handle(&self) -> Handle {
        Handle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Spawns `future` on this runtime.
    pub fn spawn<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        self.handle().spawn(future)
    }

    /// Spawns `future` on this runtime (`name` is logged at trace level).
    pub fn spawn_with_name<T: Send + 'static>(
        &self,
        name: &str,
        future: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        self.handle().spawn_with_name(name, future)
    }

    /// Runs `f` on this runtime's blocking pool.
    pub fn spawn_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        self.handle().spawn_blocking(f)
    }

    /// Runs `f` on this runtime's blocking pool (`name` is logged at trace level).
    pub fn spawn_blocking_with_name<T: Send + 'static>(
        &self,
        name: &str,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        self.handle().spawn_blocking_with_name(name, f)
    }

    /// Makes this runtime current on this thread until the guard drops.
    #[must_use]
    pub fn enter(&self) -> EnterGuard<'_> {
        EnterGuard {
            _guard: CurrentGuard::enter(Arc::clone(&self.shared)),
            _runtime: std::marker::PhantomData,
        }
    }

    /// Shuts down, waiting at most `timeout` for blocking threads.
    pub fn shutdown_timeout(self, timeout: Duration) {
        self.shared.shutdown(Some(timeout));
    }

    /// Shuts down without waiting for blocking threads. A poll of a task that is in progress is
    /// waited for.
    pub fn shutdown_background(self) {
        self.shared.shutdown(Some(Duration::ZERO));
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.shared.shutdown(None);
    }
}

impl GenericRuntime for Runtime {
    fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.shared.block_on(future)
    }

    fn wait(self) -> Result<(), Error> {
        drop(self);
        Ok(())
    }
}

/// Makes a runtime current on this thread until dropped ([`Handle::enter`]).
pub struct EnterGuard<'a> {
    _guard: CurrentGuard,
    _runtime: std::marker::PhantomData<&'a Handle>,
}

impl fmt::Debug for EnterGuard<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnterGuard").finish()
    }
}

/// No runtime is current on the calling thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TryCurrentError {
    _private: (),
}

impl TryCurrentError {
    /// Whether no runtime is current (always: the runtime cannot be shut down here).
    #[must_use]
    pub const fn is_missing_context(&self) -> bool {
        true
    }

    /// Whether the current runtime is shutting down (never reported).
    #[must_use]
    pub const fn is_thread_local_destroyed(&self) -> bool {
        false
    }
}

impl fmt::Display for TryCurrentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "there is no reactor running, must be called from the context of a native runtime",
        )
    }
}

impl std::error::Error for TryCurrentError {}

/// A handle to a native runtime: spawns on it and enters it from any thread.
#[derive(Clone)]
pub struct Handle {
    pub(crate) shared: Arc<Shared>,
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handle")
            .field("id", &self.shared.id)
            .finish()
    }
}

impl Handle {
    /// The runtime current on this thread.
    ///
    /// # Panics
    ///
    /// * If no runtime is current
    #[must_use]
    pub fn current() -> Self {
        Self::try_current().expect(
            "there is no reactor running, must be called from the context of a native runtime",
        )
    }

    /// The runtime current on this thread, if any.
    ///
    /// # Errors
    ///
    /// * [`TryCurrentError`] if no runtime is current
    pub fn try_current() -> Result<Self, TryCurrentError> {
        super::scheduler::current()
            .map(|shared| Self { shared })
            .ok_or(TryCurrentError { _private: () })
    }

    /// Runs `future` to completion on this thread (see [`Runtime`]'s `block_on`).
    ///
    /// # Panics
    ///
    /// * If called on a thread already driving a runtime (outside `task::block_in_place`)
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.shared.block_on(future)
    }

    /// Spawns `future` on the runtime.
    pub fn spawn<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        JoinHandle::spawn(&self.shared, future)
    }

    /// Spawns `future` (`name` is logged at trace level).
    pub fn spawn_with_name<T: Send + 'static>(
        &self,
        name: &str,
        future: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        if switchy_log::enabled!(switchy_log::Level::TRACE) {
            switchy_log::trace!("spawn start: {name}");
            let name = name.to_owned();
            return self.spawn(async move {
                let output = future.await;
                switchy_log::trace!("spawn finished: {name}");
                output
            });
        }
        self.spawn(future)
    }

    /// Runs `f` on the blocking pool.
    pub fn spawn_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        JoinHandle::spawn_blocking(&self.shared, f)
    }

    /// Runs `f` on the blocking pool (`name` is logged at trace level).
    pub fn spawn_blocking_with_name<T: Send + 'static>(
        &self,
        name: &str,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        if switchy_log::enabled!(switchy_log::Level::TRACE) {
            switchy_log::trace!("spawn_blocking start: {name}");
            let name = name.to_owned();
            return self.spawn_blocking(move || {
                let output = f();
                switchy_log::trace!("spawn_blocking finished: {name}");
                output
            });
        }
        self.spawn_blocking(f)
    }

    /// Makes the runtime current on this thread until the guard drops.
    #[must_use]
    pub fn enter(&self) -> EnterGuard<'_> {
        EnterGuard {
            _guard: CurrentGuard::enter(Arc::clone(&self.shared)),
            _runtime: std::marker::PhantomData,
        }
    }

    /// How the runtime runs its tasks.
    #[must_use]
    pub fn runtime_flavor(&self) -> RuntimeFlavor {
        self.shared.config.flavor
    }

    /// How many times the runtime's threads have parked (for tests that check an idle runtime
    /// stays parked instead of spinning).
    #[doc(hidden)]
    #[must_use]
    pub fn park_count(&self) -> u64 {
        self.shared.parks.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// An identifier of the runtime, unique in this process.
    #[must_use]
    pub fn id(&self) -> usize {
        self.shared.id
    }
}

/// Builds a native runtime from `builder`.
///
/// # Errors
///
/// * If the OS refuses the poller or a worker thread
pub(crate) fn build_runtime(builder: &Builder) -> Result<Runtime, Error> {
    #[cfg(feature = "rt-multi-thread")]
    let workers = builder
        .worker_threads
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from));
    #[cfg(not(feature = "rt-multi-thread"))]
    let workers = 1;
    #[cfg(feature = "rt-multi-thread")]
    let max_blocking_threads = builder.max_blocking_threads.map_or(512, usize::from);
    #[cfg(not(feature = "rt-multi-thread"))]
    let max_blocking_threads = 512;
    let config = Config {
        flavor: builder.flavor,
        workers,
        thread_name: builder
            .thread_name
            .clone()
            .unwrap_or_else(|| "switchy-runtime-worker".to_owned()),
        stack_size: builder.thread_stack_size,
        max_blocking_threads,
    };
    let paused = builder.start_paused;
    assert!(
        !paused || builder.flavor == RuntimeFlavor::CurrentThread,
        "start_paused is only supported on a current-thread runtime"
    );
    Ok(Runtime {
        shared: Shared::new(config, paused)?,
    })
}
