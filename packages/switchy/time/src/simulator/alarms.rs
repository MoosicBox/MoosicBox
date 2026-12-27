//! Wakers to wake as the simulated clock reaches a time.
//!
//! A future waiting for a time has no one to wake it, as nothing happens in a simulation when
//! the clock moves. It wakes itself instead, and so is polled again and again until the time
//! comes. An executor that knows when the clock moves can do better: it polls tasks in the
//! scope of its [`Alarms`], where [`wake_in`] keeps the waker, and wakes those due with
//! [`Alarms::ring`].

use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    task::Waker,
    time::{Duration, Instant},
};

thread_local! {
    /// The alarms of the executor polling on this thread: of the call stack, not of the run.
    static CURRENT: RefCell<Option<Arc<Alarms>>> = const { RefCell::new(None) };
}

/// The alarms of one executor.
#[derive(Debug, Default)]
pub struct Alarms(Mutex<BTreeMap<Instant, Vec<Waker>>>);

impl Alarms {
    /// Run `f`, whose [`wake_in`]s these alarms keep.
    pub fn scope<R>(self: &Arc<Self>, f: impl FnOnce() -> R) -> R {
        within(Some(Arc::clone(self)), f)
    }

    /// Wake every waker whose time has come, earliest first.
    pub fn ring(&self) {
        let now = super::instant_now();
        loop {
            let due = {
                let mut alarms = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                match alarms.first_entry() {
                    Some(first) if *first.key() <= now => first.remove(),
                    _ => return,
                }
            };
            due.into_iter().for_each(Waker::wake);
        }
    }

    /// When the earliest waker is due.
    #[must_use]
    pub fn next(&self) -> Option<Instant> {
        let alarms = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        alarms.first_key_value().map(|(at, _)| *at)
    }

    /// Forget every waker.
    pub fn clear(&self) {
        // Dropped once unlocked: a waker may hold the last of a task.
        let forgotten = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        drop(forgotten);
    }

    fn set(&self, at: Instant, waker: &Waker) {
        let mut alarms = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let wakers = alarms.entry(at).or_default();
        if !wakers.iter().any(|held| held.will_wake(waker)) {
            wakers.push(waker.clone());
        }
        drop(alarms);
    }
}

fn within<R>(alarms: Option<Arc<Alarms>>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<Alarms>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            drop(CURRENT.replace(self.0.take()));
        }
    }
    let _restore = Restore(CURRENT.replace(alarms));
    f()
}

/// Run `f` outside any [`Alarms`]: for an executor without any, polled within one that has.
pub fn without_alarms<R>(f: impl FnOnce() -> R) -> R {
    within(None, f)
}

/// Whether the executor polling this thread's task keeps alarms.
#[must_use]
pub fn has_alarms() -> bool {
    CURRENT.with_borrow(Option::is_some) && !super::is_real_time()
}

/// Have `waker` woken `wait` from now on the simulated clock: then, by an executor that keeps
/// [`Alarms`], or else at once, to look at the clock again. It may be woken early.
pub fn wake_in(wait: Duration, waker: &Waker) {
    let alarms = if super::is_real_time() {
        None
    } else {
        CURRENT.with_borrow(Clone::clone)
    };
    match alarms {
        // A time past the clock's last never comes.
        Some(alarms) => {
            if let Some(at) = super::instant_now().checked_add(wait) {
                alarms.set(at, waker);
            }
        }
        None => waker.wake_by_ref(),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        task::Wake,
    };

    use super::*;

    #[derive(Default)]
    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_waker_is_woken_once_as_its_time_comes() {
        crate::simulator::set_step_multiplier(1);
        let woken = Arc::new(Count::default());
        let (waker, count) = (Waker::from(Arc::clone(&woken)), || {
            woken.0.load(Ordering::SeqCst)
        });
        let alarms = Arc::new(Alarms::default());
        alarms.scope(|| {
            assert!(has_alarms());
            // Asked twice, as a task polled again for another reason does.
            wake_in(Duration::from_millis(2), &waker);
            wake_in(Duration::from_millis(2), &waker);
            wake_in(Duration::MAX, &waker);
        });
        assert_eq!(
            alarms.next(),
            crate::simulator::instant_now().checked_add(Duration::from_millis(2))
        );
        for expected in [0, 0, 1, 1] {
            alarms.ring();
            assert_eq!(count(), expected);
            let _ = crate::simulator::next_step();
        }
        assert!(!has_alarms());
        wake_in(Duration::from_secs(1), &waker);
        assert_eq!(count(), 2, "without alarms it is woken at once");
    }
}
