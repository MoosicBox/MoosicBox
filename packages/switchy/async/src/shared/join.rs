//! What a spawned task leaves behind for its joiner, shared by the native and injected
//! backends: its id, the error of a task that did not complete, and the slot its output is
//! handed through.

use std::{
    any::Any,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A task's identifier, unique among the tasks of this copy of `switchy_async`.
///
/// That is the process on the native backend. On the injected backend each image (the host and
/// each dynamic library linking its own copy) numbers its tasks from 1, so ids from different
/// images in one process can be equal: tell them apart by image as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(pub(crate) u64);

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Why a task did not produce its output.
pub struct JoinError {
    repr: Repr,
    id: u64,
}

enum Repr {
    Cancelled,
    Panic(Mutex<Box<dyn Any + Send + 'static>>),
}

impl JoinError {
    #[must_use]
    pub const fn cancelled(id: u64) -> Self {
        Self {
            repr: Repr::Cancelled,
            id,
        }
    }

    #[must_use]
    pub fn panic(id: u64, payload: Box<dyn Any + Send + 'static>) -> Self {
        Self {
            repr: Repr::Panic(Mutex::new(payload)),
            id,
        }
    }

    /// Whether the task was cancelled (aborted, or dropped at shutdown).
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.repr, Repr::Cancelled)
    }

    /// Whether the task panicked.
    #[must_use]
    pub const fn is_panic(&self) -> bool {
        matches!(self.repr, Repr::Panic(_))
    }

    /// The panic payload.
    ///
    /// # Panics
    ///
    /// * If the task did not panic
    #[must_use]
    pub fn into_panic(self) -> Box<dyn Any + Send + 'static> {
        self.try_into_panic()
            .expect("`JoinError` reason is not a panic.")
    }

    /// The panic payload, or the error back if the task did not panic.
    ///
    /// # Errors
    ///
    /// * The error itself if it is not a panic
    pub fn try_into_panic(self) -> Result<Box<dyn Any + Send + 'static>, Self> {
        match self.repr {
            Repr::Panic(payload) => {
                Ok(payload.into_inner().unwrap_or_else(PoisonError::into_inner))
            }
            Repr::Cancelled => Err(self),
        }
    }

    /// The id of the task.
    #[must_use]
    pub const fn id(&self) -> Id {
        Id(self.id)
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> Option<&str> {
    payload
        .downcast_ref::<&'static str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            Repr::Cancelled => write!(f, "task {} was cancelled", self.id),
            Repr::Panic(payload) => {
                let payload = lock(payload);
                match panic_message(&**payload) {
                    Some(message) => {
                        write!(f, "task {} panicked with message {message:?}", self.id)
                    }
                    None => write!(f, "task {} panicked", self.id),
                }
            }
        }
    }
}

impl fmt::Debug for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            Repr::Cancelled => write!(f, "JoinError::Cancelled({})", self.id),
            Repr::Panic(payload) => {
                let payload = lock(payload);
                match panic_message(&**payload) {
                    Some(message) => write!(f, "JoinError::Panic({}, {message:?}, ...)", self.id),
                    None => write!(f, "JoinError::Panic({}, ...)", self.id),
                }
            }
        }
    }
}

impl std::error::Error for JoinError {}

impl From<JoinError> for std::io::Error {
    fn from(error: JoinError) -> Self {
        Self::other(error.to_string())
    }
}

/// Where a task's output goes, and who waits for it.
pub struct JoinState<T> {
    output: Mutex<Option<Result<T, JoinError>>>,
    waker: Mutex<Option<Waker>>,
    pub finished: Arc<AtomicBool>,
}

impl<T> JoinState<T> {
    pub fn new_blocking() -> Self {
        Self::new()
    }

    /// Completes the join (a blocking closure's result).
    pub fn finish(&self, result: Result<T, JoinError>) {
        if !self.is_finished() {
            self.complete(result);
        }
    }

    pub fn new() -> Self {
        Self {
            output: Mutex::new(None),
            waker: Mutex::new(None),
            finished: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Completes the join (a task's output, or why it has none).
    pub fn complete(&self, result: Result<T, JoinError>) {
        *lock(&self.output) = Some(result);
        self.finished.store(true, Ordering::Release);
        let waker = lock(&self.waker).take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub fn poll_output(&self, cx: &mut Context<'_>) -> Poll<Result<T, JoinError>> {
        if self.is_finished() {
            if let Some(output) = lock(&self.output).take() {
                return Poll::Ready(output);
            }
            // Taken by an earlier poll: a JoinHandle polled after completion.
            return Poll::Pending;
        }
        *lock(&self.waker) = Some(cx.waker().clone());
        if self.is_finished()
            && let Some(output) = lock(&self.output).take()
        {
            return Poll::Ready(output);
        }
        Poll::Pending
    }
}
