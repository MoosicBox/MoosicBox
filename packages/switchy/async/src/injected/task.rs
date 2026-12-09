//! Spawning and joining tasks on the installed executor.
//!
//! A spawned future is wrapped in a cell the executor polls as a [`super::Task`]: the cell keeps
//! the output for the [`JoinHandle`], catches panics, and completes at its next poll once
//! aborted (dropping the future there), so executors only poll and wake.

// Not `const` where Tokio's are not: code written for either backend must compile on both
// (and would be told to make its own functions `const` on this one only).
#![allow(clippy::missing_const_for_fn)]

use std::{
    fmt,
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll, Waker},
};

use super::{BlockingJob, Task, executor};
use crate::shared::join::JoinState;
pub use crate::shared::join::{Id, JoinError};
pub use crate::shared::task::{YieldNow, yield_now};
pub use crate::shared::task_local::{AccessError, LocalKey, TaskLocalFuture};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

static NEXT_TASK_ID: AtomicU64 = AtomicU64::new(1);

fn next_task_id() -> u64 {
    NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed)
}

/// What a task's handles share with the task: whether it was aborted, and the waker that polls
/// it (so an abort gets it polled, and completed).
#[derive(Default)]
struct Control {
    aborted: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Control {
    fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
        let waker = lock(&self.waker).take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    fn register(&self, waker: &Waker) {
        let mut slot = lock(&self.waker);
        match &mut *slot {
            Some(current) if current.will_wake(waker) => {}
            slot => *slot = Some(waker.clone()),
        }
    }
}

/// The future an executor polls for one spawned future.
struct TaskCell<F: Future> {
    future: Option<F>,
    join: Arc<JoinState<F::Output>>,
    control: Arc<Control>,
    id: u64,
}

impl<F: Future> TaskCell<F> {
    /// Drops the future (catching a panic of its drop) and completes the join with `error`.
    fn fail(&mut self, error: JoinError) {
        let future = self.future.take();
        let _ = catch_unwind(AssertUnwindSafe(move || drop(future)));
        self.join.finish(Err(error));
    }
}

impl<F: Future> Future for TaskCell<F> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        // SAFETY: `future` is structurally pinned: it is only ever dropped in place (set to
        // `None`), never moved; the other fields are not pinned.
        let this = unsafe { self.get_unchecked_mut() };
        if this.future.is_none() {
            return Poll::Ready(());
        }
        // Registered before the abort check: an abort after it wakes this waker.
        this.control.register(cx.waker());
        if this.control.is_aborted() {
            this.fail(JoinError::cancelled(this.id));
            return Poll::Ready(());
        }
        let future = this.future.as_mut().expect("checked above");
        // SAFETY: see above.
        let future = unsafe { Pin::new_unchecked(future) };
        match catch_unwind(AssertUnwindSafe(|| future.poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(output)) => {
                this.future = None;
                this.join.complete(Ok(output));
                Poll::Ready(())
            }
            Err(payload) => {
                let id = this.id;
                this.fail(JoinError::panic(id, payload));
                Poll::Ready(())
            }
        }
    }
}

impl<F: Future> Drop for TaskCell<F> {
    fn drop(&mut self) {
        // Dropped by the executor before completing: refused, or shut down.
        if self.future.is_some() {
            self.fail(JoinError::cancelled(self.id));
        }
    }
}

#[derive(Clone)]
enum Source {
    Task(Arc<Control>),
    /// A `spawn_blocking` closure, cancelled if aborted before it starts.
    Blocking(Arc<AtomicBool>),
}

impl Source {
    fn abort(&self) {
        match self {
            Self::Task(control) => control.abort(),
            Self::Blocking(aborted) => aborted.store(true, Ordering::SeqCst),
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

impl<T> JoinHandle<T> {
    /// Requests the task's cancellation: its future is dropped at its next poll (the executor is
    /// woken for it), and the join reports [`JoinError::is_cancelled`]. A finished task keeps
    /// its output; a blocking closure is only cancelled before it starts.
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

/// Spawns `future` on the installed executor.
///
/// # Panics
///
/// * If no executor is installed (see [`super::install`])
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let executor = executor();
    let id = next_task_id();
    let join = Arc::new(JoinState::new());
    let control = Arc::new(Control::default());
    let cell = TaskCell {
        future: Some(future),
        join: Arc::clone(&join),
        control: Arc::clone(&control),
        id,
    };
    executor.spawn(Task::new(id, Box::pin(cell)));
    JoinHandle {
        source: Source::Task(control),
        join,
        id,
    }
}

/// Runs `f` where the installed executor allows blocking.
///
/// # Panics
///
/// * If no executor is installed (see [`super::install`])
pub fn spawn_blocking<F, R>(f: F) -> JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    /// Reports cancellation if the job is dropped without running (refused, or shut down).
    struct Guard<T>(Arc<JoinState<T>>, u64);
    impl<T> Drop for Guard<T> {
        fn drop(&mut self) {
            self.0.finish(Err(JoinError::cancelled(self.1)));
        }
    }
    let executor = executor();
    let id = next_task_id();
    let join = Arc::new(JoinState::new_blocking());
    let aborted = Arc::new(AtomicBool::new(false));
    let job = {
        let guard = Guard(Arc::clone(&join), id);
        let aborted = Arc::clone(&aborted);
        Box::new(move || {
            if aborted.load(Ordering::SeqCst) {
                return;
            }
            let result = catch_unwind(AssertUnwindSafe(f));
            guard
                .0
                .finish(result.map_err(|payload| JoinError::panic(id, payload)));
        })
    };
    executor.spawn_blocking(BlockingJob::new(job));
    JoinHandle {
        source: Source::Blocking(aborted),
        join,
        id,
    }
}

/// Runs blocking `f` in place: the executor is the image's host's, so whether the calling thread
/// may block is the host's to say (prefer [`spawn_blocking`]).
pub fn block_in_place<F: FnOnce() -> R, R>(f: F) -> R {
    f()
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

/// The id of the task being polled on this thread, if any.
#[must_use]
pub fn try_id() -> Option<Id> {
    super::current_task().map(Id)
}

/// [`JoinSet`]: the native and injected backends share it.
#[path = "../shared/join_set.rs"]
// Also the native backend's when `native` is built: one source over each backend's handles.
#[allow(clippy::duplicate_mod)]
mod join_set;

pub use join_set::JoinSet;
