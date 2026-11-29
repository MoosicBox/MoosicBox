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
pub use crate::shared::task::{YieldNow, yield_now};
pub use crate::shared::task_local::{AccessError, LocalKey, TaskLocalFuture};

/// A task's identifier, unique in this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(pub(crate) u64);

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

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

/// A set of tasks joined in the order they finish. Dropping it aborts them.
pub struct JoinSet<T> {
    handles: Vec<JoinHandle<T>>,
}

impl<T> fmt::Debug for JoinSet<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinSet")
            .field("len", &self.handles.len())
            .finish()
    }
}

impl<T> Default for JoinSet<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> JoinSet<T> {
    /// An empty set.
    #[must_use]
    pub fn new() -> Self {
        Self {
            handles: Vec::new(),
        }
    }

    /// How many tasks the set holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.handles.len()
    }

    /// Whether the set holds no task.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }

    /// Aborts every task (they stay in the set until joined).
    pub fn abort_all(&mut self) {
        for handle in &self.handles {
            handle.abort();
        }
    }

    /// Removes every task from the set without aborting it.
    pub fn detach_all(&mut self) {
        self.handles.clear();
    }

    /// Polls for the next finished task's output.
    pub fn poll_join_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<T, JoinError>>> {
        if self.handles.is_empty() {
            return Poll::Ready(None);
        }
        for i in 0..self.handles.len() {
            if let Poll::Ready(result) = Pin::new(&mut self.handles[i]).poll(cx) {
                self.handles.swap_remove(i);
                return Poll::Ready(Some(result));
            }
        }
        Poll::Pending
    }

    /// Waits for the next task to finish; `None` once the set is empty.
    pub async fn join_next(&mut self) -> Option<Result<T, JoinError>> {
        std::future::poll_fn(|cx| self.poll_join_next(cx)).await
    }

    /// The output of a task that has finished, if any, without waiting.
    pub fn try_join_next(&mut self) -> Option<Result<T, JoinError>> {
        let i = self.handles.iter().position(JoinHandle::is_finished)?;
        let mut handle = self.handles.swap_remove(i);
        let mut cx = Context::from_waker(std::task::Waker::noop());
        match Pin::new(&mut handle).poll(&mut cx) {
            Poll::Ready(result) => Some(result),
            Poll::Pending => None,
        }
    }

    /// Aborts every task and waits for them all to finish.
    pub async fn shutdown(&mut self) {
        self.abort_all();
        while self.join_next().await.is_some() {}
    }

    /// Waits for every task, returning their outputs in the order they finished.
    ///
    /// # Panics
    ///
    /// * Resumes a task's panic
    pub async fn join_all(mut self) -> Vec<T> {
        let mut outputs = Vec::with_capacity(self.len());
        while let Some(result) = self.join_next().await {
            match result {
                Ok(output) => outputs.push(output),
                Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
                Err(error) => panic!("{error}"),
            }
        }
        outputs
    }
}

impl<T: Send + 'static> JoinSet<T> {
    /// Spawns `future` into the set.
    ///
    /// # Panics
    ///
    /// * Outside a runtime
    pub fn spawn<F>(&mut self, future: F) -> AbortHandle
    where
        F: Future<Output = T> + Send + 'static,
    {
        let handle = spawn(future);
        let abort = handle.abort_handle();
        self.handles.push(handle);
        abort
    }

    /// Spawns `future` into the set, on `handle`'s runtime.
    pub fn spawn_on<F>(&mut self, future: F, handle: &super::runtime::Handle) -> AbortHandle
    where
        F: Future<Output = T> + Send + 'static,
    {
        let join = handle.spawn(future);
        let abort = join.abort_handle();
        self.handles.push(join);
        abort
    }

    /// Runs `f` on the blocking pool, into the set.
    ///
    /// # Panics
    ///
    /// * Outside a runtime
    pub fn spawn_blocking<F>(&mut self, f: F) -> AbortHandle
    where
        F: FnOnce() -> T + Send + 'static,
    {
        let handle = spawn_blocking(f);
        let abort = handle.abort_handle();
        self.handles.push(handle);
        abort
    }
}

impl<T> Drop for JoinSet<T> {
    fn drop(&mut self) {
        self.abort_all();
    }
}

impl<T: Send + 'static, F> Extend<F> for JoinSet<T>
where
    F: Future<Output = T> + Send + 'static,
{
    fn extend<I: IntoIterator<Item = F>>(&mut self, iter: I) {
        for future in iter {
            self.spawn(future);
        }
    }
}

impl<T: Send + 'static, F> FromIterator<F> for JoinSet<T>
where
    F: Future<Output = T> + Send + 'static,
{
    fn from_iter<I: IntoIterator<Item = F>>(iter: I) -> Self {
        let mut set = Self::new();
        set.extend(iter);
        set
    }
}
