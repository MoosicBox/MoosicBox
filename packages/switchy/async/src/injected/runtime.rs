//! The injected backend's runtime and handle: views of the installed executor, which start
//! nothing.
//!
//! Spawning through them is [`super::task::spawn`]. `block_on` polls a future on the calling
//! thread, parking it between wakes (the future's spawned tasks run on the executor): for tests
//! and synchronous entry points of images whose threads may block. Never call it on a thread of
//! the host's executor.

// Not `const` where the other backends' are not: code written for any backend must compile on all
// (and would be told to make its own functions `const` on this one only).
#![allow(clippy::missing_const_for_fn)]

use std::{
    fmt,
    future::Future,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    time::Duration,
};

use crate::{Error, GenericRuntime};

use super::task::JoinHandle;

pub use crate::Builder;

/// The installed executor, as a runtime. Building or dropping it does nothing to the executor.
#[derive(Debug, Default)]
pub struct Runtime {
    _private: (),
}

impl Runtime {
    /// A view of the installed executor.
    #[must_use]
    pub fn new() -> Self {
        Self { _private: () }
    }

    /// A handle to the installed executor.
    #[must_use]
    pub fn handle(&self) -> Handle {
        Handle { _private: () }
    }

    /// Spawns `future` on the installed executor.
    ///
    /// # Panics
    ///
    /// * If no executor is installed
    pub fn spawn<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        super::task::spawn(future)
    }

    /// Runs `f` where the installed executor allows blocking.
    ///
    /// # Panics
    ///
    /// * If no executor is installed
    pub fn spawn_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        super::task::spawn_blocking(f)
    }

    /// Does nothing: the installed executor serves every thread.
    #[must_use]
    pub fn enter(&self) -> EnterGuard<'_> {
        EnterGuard {
            _runtime: std::marker::PhantomData,
        }
    }

    /// Does nothing: the executor is its installer's to shut down.
    pub fn shutdown_timeout(self, _timeout: Duration) {}

    /// Does nothing: the executor is its installer's to shut down.
    pub fn shutdown_background(self) {}
}

impl GenericRuntime for Runtime {
    fn block_on<F: Future>(&self, future: F) -> F::Output {
        block_on(future)
    }

    fn wait(self) -> Result<(), Error> {
        Ok(())
    }
}

/// Returned by `enter`; holds nothing ([`Handle::enter`]).
pub struct EnterGuard<'a> {
    _runtime: std::marker::PhantomData<&'a Handle>,
}

impl fmt::Debug for EnterGuard<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnterGuard").finish()
    }
}

/// No executor is installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TryCurrentError {
    _private: (),
}

impl TryCurrentError {
    /// Whether no executor is installed (always).
    #[must_use]
    pub const fn is_missing_context(&self) -> bool {
        true
    }

    /// Whether the runtime is shutting down (never reported).
    #[must_use]
    pub const fn is_thread_local_destroyed(&self) -> bool {
        false
    }
}

impl fmt::Display for TryCurrentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "switchy_async's injected backend has no executor: call \
             `switchy_async::injected::install` first",
        )
    }
}

impl std::error::Error for TryCurrentError {}

/// A handle to the installed executor, the same from every thread.
#[derive(Debug, Clone)]
pub struct Handle {
    _private: (),
}

impl Handle {
    /// The installed executor.
    ///
    /// # Panics
    ///
    /// * If no executor is installed
    #[must_use]
    pub fn current() -> Self {
        Self::try_current().unwrap_or_else(|error| panic!("{error}"))
    }

    /// The installed executor, if any.
    ///
    /// # Errors
    ///
    /// * [`TryCurrentError`] if no executor is installed
    pub fn try_current() -> Result<Self, TryCurrentError> {
        super::installed()
            .map(|_| Self { _private: () })
            .ok_or(TryCurrentError { _private: () })
    }

    /// Runs `future` to completion on this thread, parking it between wakes.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        block_on(future)
    }

    /// Spawns `future` on the installed executor.
    ///
    /// # Panics
    ///
    /// * If no executor is installed
    pub fn spawn<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        super::task::spawn(future)
    }

    /// Runs `f` where the installed executor allows blocking.
    ///
    /// # Panics
    ///
    /// * If no executor is installed
    pub fn spawn_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        super::task::spawn_blocking(f)
    }

    /// Does nothing: the installed executor serves every thread.
    #[must_use]
    pub fn enter(&self) -> EnterGuard<'_> {
        EnterGuard {
            _runtime: std::marker::PhantomData,
        }
    }
}

/// Builds a view of the installed executor (the builder's settings are the host's to choose).
///
/// # Errors
///
/// * No executor is installed. An image on this backend is handed one by its loader
///   ([`super::install`]) before it runs anything; a host that meant to start its own runtime
///   lands here when it is on `native` and a crate it links (or one built in the same cargo
///   invocation) enables `injected`, which takes precedence over `native`
pub(crate) fn build_runtime(_builder: &Builder) -> Result<Runtime, Error> {
    if super::installed().is_none() {
        return Err(Error::IO(std::io::Error::other(super::NOT_INSTALLED)));
    }
    Ok(Runtime::new())
}

/// Wakes a thread parked in [`block_on`].
struct Unparker {
    woken: AtomicBool,
    thread: std::thread::Thread,
}

impl Wake for Unparker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::SeqCst);
        self.thread.unpark();
    }
}

/// Polls `future` to completion on the calling thread, parking it until its waker is woken.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let unparker = Arc::new(Unparker {
        woken: AtomicBool::new(false),
        thread: std::thread::current(),
    });
    let waker = Waker::from(Arc::clone(&unparker));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        while !unparker.woken.swap(false, Ordering::SeqCst) {
            // simulation-safe: the injected backend never runs in a simulation (the simulator
            // takes precedence over it); a blocked caller parks until its waker unparks it.
            std::thread::park();
        }
    }
}
