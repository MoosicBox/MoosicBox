//! Spawning and joining tasks on the native runtime.

// Not `const` where Tokio's are not: code written for either backend must compile on both
// (and would be told to make its own functions `const` on this one only).
#![allow(clippy::missing_const_for_fn)]

use std::{
    fmt,
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

pub use super::scheduler::JoinError;
use super::scheduler::{JoinState, Shared, Task};
pub use crate::shared::join::Id;
pub use crate::shared::task::{YieldNow, yield_now};
pub use crate::shared::task_local::{AccessError, LocalKey, TaskLocalFuture};

enum Source {
    Task(Arc<Task>),
    /// A `spawn_blocking` closure, cancelled if aborted before it starts.
    Blocking(Arc<AtomicBool>),
}

impl Source {
    fn abort(&self) {
        match self {
            Self::Task(task) => task.abort(),
            Self::Blocking(aborted) => aborted.store(true, Ordering::SeqCst),
        }
    }
}

impl Clone for Source {
    fn clone(&self) -> Self {
        match self {
            Self::Task(task) => Self::Task(Arc::clone(task)),
            Self::Blocking(aborted) => Self::Blocking(Arc::clone(aborted)),
        }
    }
}

/// Awaits a spawned task's output. Dropping it detaches the task.
pub struct JoinHandle<T> {
    source: Source,
    join: Arc<JoinState<T>>,
    id: u64,
}

impl<T> fmt::Debug for JoinHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinHandle")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl<T> Unpin for JoinHandle<T> {}

impl<T: Send + 'static> JoinHandle<T> {
    pub(crate) fn spawn<F>(shared: &Arc<Shared>, future: F) -> Self
    where
        F: Future<Output = T> + Send + 'static,
    {
        let (task, join) = shared.spawn(future);
        let id = task.id;
        Self {
            source: Source::Task(task),
            join,
            id,
        }
    }

    pub(crate) fn spawn_blocking<F>(shared: &Arc<Shared>, f: F) -> Self
    where
        F: FnOnce() -> T + Send + 'static,
    {
        /// Reports cancellation if the job is dropped without running (pool shut down).
        struct Guard<T>(Arc<JoinState<T>>, u64);
        impl<T> Drop for Guard<T> {
            fn drop(&mut self) {
                self.0.finish(Err(JoinError::cancelled(self.1)));
            }
        }
        let join = Arc::new(JoinState::new_blocking());
        let aborted = Arc::new(AtomicBool::new(false));
        let id = super::scheduler::next_task_id();
        let job = {
            let guard = Guard(Arc::clone(&join), id);
            let aborted = Arc::clone(&aborted);
            let runtime = Arc::downgrade(shared);
            Box::new(move || {
                if aborted.load(Ordering::SeqCst) {
                    return;
                }
                // As Tokio's blocking threads, the closure runs with its runtime current.
                let _current = runtime.upgrade().map(super::scheduler::CurrentGuard::enter);
                let result = catch_unwind(AssertUnwindSafe(f));
                guard
                    .0
                    .finish(result.map_err(|payload| JoinError::panic(id, payload)));
            })
        };
        shared.blocking.spawn(job);
        Self {
            source: Source::Blocking(aborted),
            join,
            id,
        }
    }
}

impl<T> JoinHandle<T> {
    /// Requests the task's cancellation: its future is dropped at its next scheduling, and the
    /// join reports [`JoinError::is_cancelled`]. A finished task keeps its output; a blocking
    /// closure is only cancelled before it starts.
    pub fn abort(&self) {
        self.source.abort();
    }

    /// Whether the task has finished (completed, panicked or been cancelled).
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.join.is_finished()
    }

    /// A handle that can abort the task without joining it.
    #[must_use]
    pub fn abort_handle(&self) -> AbortHandle {
        AbortHandle {
            source: self.source.clone(),
            finished: Arc::clone(&self.join.finished),
            id: self.id,
        }
    }

    /// The task's id.
    #[must_use]
    pub fn id(&self) -> Id {
        Id(self.id)
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = Result<T, JoinError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.join.poll_output(cx)
    }
}

/// Aborts a task without the right to join it. Dropping it does nothing.
#[derive(Clone)]
pub struct AbortHandle {
    source: Source,
    finished: Arc<AtomicBool>,
    id: u64,
}

impl fmt::Debug for AbortHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AbortHandle")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl AbortHandle {
    /// Requests the task's cancellation (see [`JoinHandle::abort`]).
    pub fn abort(&self) {
        self.source.abort();
    }

    /// Whether the task has finished.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// The task's id.
    #[must_use]
    pub fn id(&self) -> Id {
        Id(self.id)
    }
}

fn current_shared() -> Arc<Shared> {
    super::scheduler::current()
        .expect("there is no reactor running, must be called from the context of a native runtime")
}

/// Spawns `future` on the current runtime.
///
/// # Panics
///
/// * Outside a runtime
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    JoinHandle::spawn(&current_shared(), future)
}

/// Runs `f` on the current runtime's blocking pool.
///
/// # Panics
///
/// * Outside a runtime
pub fn spawn_blocking<F, R>(f: F) -> JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    JoinHandle::spawn_blocking(&current_shared(), f)
}

/// Runs blocking `f` on this worker thread while another worker takes over its tasks. Outside a
/// runtime it simply runs `f`.
///
/// # Panics
///
/// * On a thread driving a current-thread runtime
pub fn block_in_place<F: FnOnce() -> R, R>(f: F) -> R {
    super::scheduler::block_in_place(f)
}

/// A seeded yield point. Only the simulator yields; here it is ready at once.
#[must_use = "futures do nothing unless awaited"]
pub fn maybe_yield() -> std::future::Ready<()> {
    std::future::ready(())
}

/// Awaits `future` and returns its output. Only the simulator yields after it; here it is
/// `future` itself.
#[must_use = "futures do nothing unless awaited"]
pub fn yield_after<F: IntoFuture>(future: F) -> F::IntoFuture {
    future.into_future()
}

/// The id of the task being polled, if any.
#[must_use]
pub fn try_id() -> Option<Id> {
    None
}

/// [`JoinSet`]: the native and injected backends share it.
#[path = "../shared/join_set.rs"]
mod join_set;

pub use join_set::JoinSet;
