//! Task-local storage (as `tokio::task_local!`): a value set for the duration of a future's
//! polls, wherever the executor polls it.

use std::{
    cell::RefCell,
    fmt,
    future::Future,
    pin::Pin,
    task::{Context, Poll},
    thread::LocalKey as StdLocalKey,
};

/// Declares task-local keys.
#[macro_export]
macro_rules! task_local {
    () => {};
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty; $($rest:tt)*) => {
        $crate::__task_local_inner!($(#[$attr])* $vis $name, $t);
        $crate::task_local!($($rest)*);
    };
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty) => {
        $crate::__task_local_inner!($(#[$attr])* $vis $name, $t);
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __task_local_inner {
    ($(#[$attr:meta])* $vis:vis $name:ident, $t:ty) => {
        $(#[$attr])*
        $vis static $name: $crate::task::LocalKey<$t> = {
            ::std::thread_local! {
                static __KEY: ::std::cell::RefCell<::std::option::Option<$t>> =
                    const { ::std::cell::RefCell::new(::std::option::Option::None) };
            }
            $crate::task::LocalKey { inner: __KEY }
        };
    };
}

/// A task-local key ([`task_local!`]).
pub struct LocalKey<T: 'static> {
    #[doc(hidden)]
    pub inner: StdLocalKey<RefCell<Option<T>>>,
}

impl<T: 'static> fmt::Debug for LocalKey<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("LocalKey { .. }")
    }
}

/// The key was read outside a scope that set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessError;

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("task-local value not set")
    }
}

impl std::error::Error for AccessError {}

impl<T: 'static> LocalKey<T> {
    /// Runs `future` with this key set to `value` during each of its polls.
    pub const fn scope<F: Future>(&'static self, value: T, future: F) -> TaskLocalFuture<T, F> {
        TaskLocalFuture {
            key: self,
            slot: Some(value),
            future: Some(future),
        }
    }

    /// Runs `f` with this key set to `value`.
    pub fn sync_scope<F: FnOnce() -> R, R>(&'static self, value: T, f: F) -> R {
        let mut slot = Some(value);
        self.with_swapped(&mut slot, f)
    }

    fn with_swapped<R>(&'static self, slot: &mut Option<T>, f: impl FnOnce() -> R) -> R {
        struct Restore<'a, T: 'static> {
            key: &'static StdLocalKey<RefCell<Option<T>>>,
            slot: &'a mut Option<T>,
        }
        impl<T: 'static> Drop for Restore<'_, T> {
            fn drop(&mut self) {
                self.key
                    .with(|cell| std::mem::swap(&mut *cell.borrow_mut(), self.slot));
            }
        }
        self.inner
            .with(|cell| std::mem::swap(&mut *cell.borrow_mut(), slot));
        let _restore = Restore {
            key: &self.inner,
            slot,
        };
        f()
    }

    /// Runs `f` with the current value.
    ///
    /// # Panics
    ///
    /// * Outside a scope that set the key
    pub fn with<F: FnOnce(&T) -> R, R>(&'static self, f: F) -> R {
        self.try_with(f).expect("task-local value not set")
    }

    /// Runs `f` with the current value, if set.
    ///
    /// # Errors
    ///
    /// * [`AccessError`] outside a scope that set the key
    pub fn try_with<F: FnOnce(&T) -> R, R>(&'static self, f: F) -> Result<R, AccessError> {
        self.inner.with(|cell| {
            let value = cell.borrow();
            value.as_ref().map(f).ok_or(AccessError)
        })
    }
}

impl<T: Clone + 'static> LocalKey<T> {
    /// A clone of the current value.
    ///
    /// # Panics
    ///
    /// * Outside a scope that set the key
    pub fn get(&'static self) -> T {
        self.with(Clone::clone)
    }
}

/// The future [`LocalKey::scope`] returns.
pub struct TaskLocalFuture<T: 'static, F> {
    key: &'static LocalKey<T>,
    slot: Option<T>,
    future: Option<F>,
}

impl<T: 'static, F> fmt::Debug for TaskLocalFuture<T, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskLocalFuture").finish_non_exhaustive()
    }
}

impl<T: 'static, F: Future> Future for TaskLocalFuture<T, F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        // SAFETY: `future` is structurally pinned: never moved out (only dropped in place, by
        // `Drop` or by setting it to `None` here); `slot` and `key` are never pinned.
        let this = unsafe { self.get_unchecked_mut() };
        let key = this.key;
        let future = &mut this.future;
        let poll = key.with_swapped(&mut this.slot, || {
            let future = future.as_mut().expect("polled after completion");
            // SAFETY: see above.
            unsafe { Pin::new_unchecked(future) }.poll(cx)
        });
        if poll.is_ready() {
            // Drop the inner future with the value set, as Tokio does.
            key.with_swapped(&mut this.slot, || {
                *future = None;
            });
        }
        poll
    }
}

impl<T: 'static, F> Drop for TaskLocalFuture<T, F> {
    fn drop(&mut self) {
        if self.future.is_some() {
            let key = self.key;
            let future = &mut self.future;
            key.with_swapped(&mut self.slot, || *future = None);
        }
    }
}
