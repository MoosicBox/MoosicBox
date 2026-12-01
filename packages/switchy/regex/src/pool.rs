//! A pool of search caches for a program shared between threads, without a lock on the common
//! path: the first thread to search owns one value, reached with an atomic load and store;
//! other threads (and the owner while its value is in use) share a locked stack of spares.
//!
//! The owner's value sits in an [`UnsafeCell`] guarded by `owner`: a thread touches it only after
//! moving `owner` from its own id (a load and a store: no other thread ever moves it from there)
//! or from [`UNOWNED`] (a compare-exchange, becoming the owner) to [`IN_USE`], and hands it back
//! by storing its id again. This and `simd.rs` are the crate's only unsafe code.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

/// No thread owns the pool's own value yet.
const UNOWNED: usize = 0;
/// The owner's value is lent out.
const IN_USE: usize = 1;

/// This thread's id: never [`UNOWNED`] or [`IN_USE`], and never another thread's (ids are not
/// reused, so a pool whose owner exited simply serves everyone from its stack).
fn thread_id() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(2);
    thread_local! {
        static ID: usize = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    ID.with(|id| *id)
}

pub struct Pool<T> {
    owner: AtomicUsize,
    owned: UnsafeCell<Option<T>>,
    spares: Mutex<Vec<T>>,
}

// SAFETY: `owned` is reached only by its owner, the one thread that moved `owner` from `UNOWNED`
// (a compare-exchange, so one thread ever) and later from its own id, which no other thread ever
// moves it from (ids are never reused), to `IN_USE`; that thread's uses follow one another in
// program order, so the owner's fast path needs no ordering. Everything else goes through the
// mutex. Values move between threads (hence `T: Send`) but are never shared.
unsafe impl<T: Send> Sync for Pool<T> {}

impl<T> Pool<T> {
    pub const fn new() -> Self {
        Self {
            owner: AtomicUsize::new(UNOWNED),
            owned: UnsafeCell::new(None),
            spares: Mutex::new(Vec::new()),
        }
    }

    /// Runs `f` with a value no other caller is using, made by `create` when none is free.
    #[inline]
    pub fn with<R>(&self, create: impl FnOnce() -> T, f: impl FnOnce(&mut T) -> R) -> R {
        let caller = thread_id();
        // Relaxed: only this thread ever reads or writes the owned value (see `Sync` above).
        let claimed = match self.owner.load(Ordering::Relaxed) {
            // Only this thread moves `owner` away from its own id, so a plain store claims it.
            owner if owner == caller => {
                self.owner.store(IN_USE, Ordering::Relaxed);
                true
            }
            UNOWNED => self
                .owner
                .compare_exchange(UNOWNED, IN_USE, Ordering::Acquire, Ordering::Relaxed)
                .is_ok(),
            _ => false,
        };
        if !claimed {
            return self.with_spare(create, f);
        }
        // Gives the value back even if `f` panics.
        let release = Release {
            owner: &self.owner,
            caller,
        };
        // SAFETY: this thread moved `owner` to `IN_USE` above, so no other thread touches
        // `owned` until `release` stores this thread's id back (after this borrow ends).
        let owned = unsafe { &mut *self.owned.get() };
        let value = match owned {
            Some(value) => value,
            None => owned.insert(make(create)),
        };
        let out = f(value);
        drop(release);
        out
    }

    /// [`Self::with`] when the owner's value is taken: a spare from the stack, or a new one.
    #[cold]
    #[inline(never)]
    fn with_spare<R>(&self, create: impl FnOnce() -> T, f: impl FnOnce(&mut T) -> R) -> R {
        let spare = self
            .spares
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let mut value = spare.unwrap_or_else(|| make(create));
        let out = f(&mut value);
        self.spares
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(value);
        out
    }
}

/// Makes a value, out of the searches' way (it happens once per thread).
#[cold]
#[inline(never)]
fn make<T>(create: impl FnOnce() -> T) -> T {
    create()
}

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Hands the owner's value back when dropped.
struct Release<'a> {
    owner: &'a AtomicUsize,
    caller: usize,
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.owner.store(self.caller, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::Pool;

    /// A pooled value that notices being used by two callers at once.
    struct Exclusive {
        busy: AtomicBool,
        uses: usize,
    }

    #[test]
    fn values_are_never_shared_between_concurrent_callers() {
        let threads = if cfg!(miri) { 3 } else { 8 };
        let rounds = if cfg!(miri) { 20 } else { 20_000 };
        let pool: Pool<Exclusive> = Pool::new();
        let created = AtomicUsize::new(0);
        let start = Barrier::new(threads);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    start.wait();
                    for _ in 0..rounds {
                        pool.with(
                            || {
                                created.fetch_add(1, Ordering::Relaxed);
                                Exclusive {
                                    busy: AtomicBool::new(false),
                                    uses: 0,
                                }
                            },
                            |value| {
                                assert!(!value.busy.swap(true, Ordering::AcqRel), "shared");
                                value.uses += 1;
                                // A nested use on the same thread must get another value.
                                pool.with(
                                    || Exclusive {
                                        busy: AtomicBool::new(false),
                                        uses: 0,
                                    },
                                    |inner| assert!(!inner.busy.load(Ordering::Acquire)),
                                );
                                value.busy.store(false, Ordering::Release);
                            },
                        );
                    }
                });
            }
        });
        // Every value made is in the pool, at most one per thread at a time.
        assert!(created.load(Ordering::Relaxed) <= threads);
    }

    #[test]
    fn a_panic_hands_the_owned_value_back() {
        let pool: Pool<usize> = Pool::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.with(|| 0, |_| panic!("inside"));
        }));
        assert!(result.is_err());
        // The owner can still claim its value: no new one is made.
        pool.with(
            || unreachable!("the owned value exists"),
            |value| *value += 1,
        );
    }
}
