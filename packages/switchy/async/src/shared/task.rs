//! Task plumbing both owned executors share: `yield_now`, the one-shot slot a task's output is
//! handed through, abort registrations and a scoped thread-local.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

#[cfg(feature = "simulator")]
pub use executor::*;

/// Yields once to the executor: the task is woken at once and polled again after the tasks
/// already queued.
#[must_use = "futures do nothing unless awaited"]
pub const fn yield_now() -> YieldNow {
    YieldNow { yielded: false }
}

/// The future [`yield_now`] returns.
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct YieldNow {
    yielded: bool,
}

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            return Poll::Ready(());
        }
        self.yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// The simulator executor's plumbing.
#[cfg(feature = "simulator")]
mod executor {
    use std::{
        cell::Cell,
        future::Future,
        marker::PhantomData,
        pin::Pin,
        sync::{
            Arc, Mutex, MutexGuard, PoisonError,
            atomic::{AtomicBool, Ordering},
        },
        task::{Context, Poll, Waker},
        thread::LocalKey,
    };

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    struct Slot<T> {
        value: Option<T>,
        waker: Option<Waker>,
        sender_gone: bool,
        receiver_gone: bool,
    }

    /// Creates a one-shot slot: the sender puts one value, the receiver awaits it (or learns the
    /// sender went away without one). A put wakes the waiting receiver, as does dropping the
    /// sender.
    pub fn slot<T>() -> (SlotSender<T>, SlotReceiver<T>) {
        let slot = Arc::new(Mutex::new(Slot {
            value: None,
            waker: None,
            sender_gone: false,
            receiver_gone: false,
        }));
        (
            SlotSender {
                slot: Arc::clone(&slot),
            },
            SlotReceiver { slot },
        )
    }

    /// The sending half of [`slot`].
    pub struct SlotSender<T> {
        slot: Arc<Mutex<Slot<T>>>,
    }

    impl<T> SlotSender<T> {
        /// Puts `value`; returns it if the receiver is gone.
        pub fn send(self, value: T) -> Result<(), T> {
            let mut slot = lock(&self.slot);
            if slot.receiver_gone {
                return Err(value);
            }
            slot.value = Some(value);
            drop(slot);
            // Dropping `self` wakes the receiver.
            Ok(())
        }
    }

    impl<T> Drop for SlotSender<T> {
        fn drop(&mut self) {
            let mut slot = lock(&self.slot);
            slot.sender_gone = true;
            let waker = slot.waker.take();
            drop(slot);
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    /// The sender went away without a value.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Canceled;

    /// The receiving half of [`slot`].
    pub struct SlotReceiver<T> {
        slot: Arc<Mutex<Slot<T>>>,
    }

    impl<T> Future for SlotReceiver<T> {
        type Output = Result<T, Canceled>;

        // As `futures::channel::oneshot`: the value is taken once the sender is gone (its drop is
        // what wakes the receiver), so a receiver polled between the put and the drop waits for the
        // wake.
        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let mut slot = lock(&self.slot);
            if !slot.sender_gone {
                match &mut slot.waker {
                    Some(waker) if waker.will_wake(cx.waker()) => {}
                    waker => *waker = Some(cx.waker().clone()),
                }
                return Poll::Pending;
            }
            Poll::Ready(slot.value.take().ok_or(Canceled))
        }
    }

    impl<T> Drop for SlotReceiver<T> {
        fn drop(&mut self) {
            let mut slot = lock(&self.slot);
            slot.receiver_gone = true;
            // The waiting task's waker goes with the receiver, as in `futures`.
            let waker = slot.waker.take();
            drop(slot);
            drop(waker);
        }
    }

    struct AbortInner {
        aborted: AtomicBool,
        waker: Mutex<Option<Waker>>,
    }

    /// Aborts the [`Abortable`] future registered with it.
    #[derive(Clone)]
    pub struct AbortHandle {
        inner: Arc<AbortInner>,
    }

    impl std::fmt::Debug for AbortHandle {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("AbortHandle")
                .field("aborted", &self.inner.aborted.load(Ordering::SeqCst))
                .finish()
        }
    }

    /// What [`Abortable::new`] takes to be abortable by its [`AbortHandle`].
    pub struct AbortRegistration {
        inner: Arc<AbortInner>,
    }

    impl AbortHandle {
        /// A handle and the registration to give the future.
        pub fn new_pair() -> (Self, AbortRegistration) {
            let inner = Arc::new(AbortInner {
                aborted: AtomicBool::new(false),
                waker: Mutex::new(None),
            });
            (
                Self {
                    inner: Arc::clone(&inner),
                },
                AbortRegistration { inner },
            )
        }

        /// Aborts the future: it completes with `Err(Aborted)` at its next poll, and its task is
        /// woken for that poll.
        pub fn abort(&self) {
            self.inner.aborted.store(true, Ordering::SeqCst);
            let waker = lock(&self.inner.waker).take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    /// The future was aborted.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Aborted;

    /// A future that its [`AbortHandle`] can abort.
    pub struct Abortable<F> {
        future: F,
        inner: Arc<AbortInner>,
    }

    impl<F> Abortable<F> {
        pub fn new(future: F, registration: AbortRegistration) -> Self {
            Self {
                future,
                inner: registration.inner,
            }
        }
    }

    impl<F: Future> Future for Abortable<F> {
        type Output = Result<F::Output, Aborted>;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            // SAFETY: `future` is structurally pinned: it is never moved out of `self`, and
            // `Abortable` has no `Drop` that could move it.
            let this = unsafe { self.get_unchecked_mut() };
            if this.inner.aborted.load(Ordering::SeqCst) {
                return Poll::Ready(Err(Aborted));
            }
            // SAFETY: see above.
            let future = unsafe { Pin::new_unchecked(&mut this.future) };
            if let Poll::Ready(output) = future.poll(cx) {
                return Poll::Ready(Ok(output));
            }
            *lock(&this.inner.waker) = Some(cx.waker().clone());
            // An abort between the poll and the registration found no waker to wake.
            if this.inner.aborted.load(Ordering::SeqCst) {
                return Poll::Ready(Err(Aborted));
            }
            Poll::Pending
        }
    }

    /// A thread-local that holds a reference only for the duration of [`ScopedKey::set`].
    pub struct ScopedKey<T: 'static> {
        #[doc(hidden)]
        pub inner: &'static LocalKey<Cell<*const ()>>,
        #[doc(hidden)]
        pub _marker: PhantomData<T>,
    }

    // SAFETY: the key only gives each thread its own slot; references never cross threads.
    unsafe impl<T> Sync for ScopedKey<T> {}

    /// Declares a [`ScopedKey`].
    #[macro_export]
    #[doc(hidden)]
    macro_rules! __switchy_scoped_thread_local {
    ($(#[$attr:meta])* $vis:vis static $name:ident: $ty:ty) => {
        $(#[$attr])*
        $vis static $name: $crate::shared::task::ScopedKey<$ty> = {
            ::std::thread_local! {
                static FOO: ::std::cell::Cell<*const ()> =
                    const { ::std::cell::Cell::new(::std::ptr::null()) };
            }
            $crate::shared::task::ScopedKey {
                inner: &FOO,
                _marker: ::std::marker::PhantomData,
            }
        };
    };
}

    pub use __switchy_scoped_thread_local as scoped_thread_local;

    impl<T> ScopedKey<T> {
        /// Runs `f` with `value` set as this thread's value; the previous value is restored after,
        /// even on unwind.
        pub fn set<R>(&'static self, value: &T, f: impl FnOnce() -> R) -> R {
            struct Reset {
                key: &'static LocalKey<Cell<*const ()>>,
                previous: *const (),
            }
            impl Drop for Reset {
                fn drop(&mut self) {
                    self.key.with(|cell| cell.set(self.previous));
                }
            }
            let previous = self
                .inner
                .with(|cell| cell.replace(std::ptr::from_ref(value).cast()));
            let _reset = Reset {
                key: self.inner,
                previous,
            };
            f()
        }

        /// Runs `f` with this thread's value.
        ///
        /// # Panics
        ///
        /// * If no value is set
        pub fn with<R>(&'static self, f: impl FnOnce(&T) -> R) -> R {
            let pointer = self.inner.with(Cell::get);
            assert!(
                !pointer.is_null(),
                "cannot access a scoped thread local variable without calling `set` first"
            );
            // SAFETY: `set` stores a reference that outlives its closure and restores the previous
            // value before returning, so a non-null pointer is a live `&T`.
            f(unsafe { &*pointer.cast::<T>() })
        }

        /// Whether a value is set on this thread.
        pub fn is_set(&'static self) -> bool {
            !self.inner.with(Cell::get).is_null()
        }
    }
}

#[cfg(all(test, feature = "simulator"))]
mod tests {
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    use super::*;

    #[test]
    fn slot_delivers_or_cancels() {
        let mut cx = Context::from_waker(Waker::noop());
        let (tx, rx) = slot::<u8>();
        let mut rx = pin!(rx);
        assert!(rx.as_mut().poll(&mut cx).is_pending());
        tx.send(3).unwrap();
        assert_eq!(rx.as_mut().poll(&mut cx), Poll::Ready(Ok(3)));
        let (tx, rx) = slot::<u8>();
        drop(tx);
        assert_eq!(pin!(rx).poll(&mut cx), Poll::Ready(Err(Canceled)));
    }

    #[test]
    fn abort_completes_the_future() {
        let mut cx = Context::from_waker(Waker::noop());
        let (handle, registration) = AbortHandle::new_pair();
        let mut future = pin!(Abortable::new(std::future::pending::<()>(), registration));
        assert!(future.as_mut().poll(&mut cx).is_pending());
        handle.abort();
        assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(Err(Aborted)));
    }

    scoped_thread_local!(static KEY: u32);

    #[test]
    fn scoped_key_is_set_only_inside() {
        assert!(!KEY.is_set());
        KEY.set(&5, || {
            assert_eq!(KEY.with(|v| *v), 5);
            KEY.set(&6, || assert_eq!(KEY.with(|v| *v), 6));
            assert_eq!(KEY.with(|v| *v), 5);
        });
        assert!(!KEY.is_set());
    }
}
