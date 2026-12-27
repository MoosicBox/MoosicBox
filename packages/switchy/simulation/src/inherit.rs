//! What a simulated thread passes on to the threads it starts.
//!
//! A program's threads share what the operating system gives the program: its machine, its
//! file system. A simulator that scopes such a value to the code it runs keeps it here, and
//! `switchy_thread` hands it to every simulated thread that code starts, so all of a simulated
//! program is on one machine whichever thread does the work.

use std::{
    any::{Any, TypeId},
    cell::RefCell,
    collections::BTreeMap,
    sync::Arc,
};

type Values = BTreeMap<TypeId, Arc<dyn Any + Send + Sync>>;

thread_local! {
    static VALUES: RefCell<Values> = const { RefCell::new(BTreeMap::new()) };
}

/// Puts back what a scope replaced, also when its work panics.
struct Restore(Option<Values>);

impl Drop for Restore {
    fn drop(&mut self) {
        let previous = self.0.take().unwrap_or_default();
        // Values may run anything as they are dropped, so not while `VALUES` is borrowed.
        drop(VALUES.replace(previous));
    }
}

/// Everything the current thread passes on.
#[derive(Clone)]
pub struct Inheritance(Values);

impl std::fmt::Debug for Inheritance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inheritance")
            .field("values", &self.0.len())
            .finish()
    }
}

impl Inheritance {
    /// What the current thread passes on now.
    #[must_use]
    pub fn capture() -> Self {
        Self(VALUES.with_borrow(Clone::clone))
    }

    /// Run `work` with these values, whatever the current thread has.
    pub fn enter<R>(self, work: impl FnOnce() -> R) -> R {
        let _restore = Restore(Some(VALUES.replace(self.0)));
        work()
    }
}

/// Run `work` with `value` as the current `T`, which the threads it starts inherit. The
/// previous one is back once it returns or panics.
pub fn with_inherited<T: Any + Send + Sync, R>(value: Arc<T>, work: impl FnOnce() -> R) -> R {
    let mut values = VALUES.with_borrow(Clone::clone);
    values.insert(TypeId::of::<T>(), value);
    Inheritance(values).enter(work)
}

/// Run `work` without the current `T`, for it and the threads it starts.
pub fn without_inherited<T: Any + Send + Sync, R>(work: impl FnOnce() -> R) -> R {
    let mut values = VALUES.with_borrow(Clone::clone);
    // What was the current one is dropped here, with `VALUES` not borrowed.
    drop(values.remove(&TypeId::of::<T>()));
    Inheritance(values).enter(work)
}

/// The current `T`, set by [`with_inherited`] on this thread or one it descends from.
#[must_use]
pub fn inherited<T: Any + Send + Sync>() -> Option<Arc<T>> {
    let value = VALUES.with_borrow(|values| values.get(&TypeId::of::<T>()).cloned())?;
    value.downcast().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_ends_with_its_work() {
        assert_eq!(inherited::<u8>(), None);
        with_inherited(Arc::new(1_u8), || {
            with_inherited(Arc::new(2_u16), || {
                with_inherited(Arc::new(3_u8), || {
                    assert_eq!(inherited::<u8>().as_deref(), Some(&3));
                });
                assert_eq!(inherited::<u8>().as_deref(), Some(&1));
                assert_eq!(inherited::<u16>().as_deref(), Some(&2));
            });
            assert_eq!(inherited::<u16>(), None);
        });
        assert_eq!(inherited::<u8>(), None);
    }

    #[test]
    fn a_panic_ends_it_too() {
        let result = std::panic::catch_unwind(|| {
            with_inherited(Arc::new(1_u8), || std::panic::resume_unwind(Box::new(())));
        });
        assert!(result.is_err());
        assert_eq!(inherited::<u8>(), None);
    }

    #[test]
    fn a_capture_is_all_another_thread_has() {
        let captured = with_inherited(Arc::new(1_u8), Inheritance::capture);
        with_inherited(Arc::new(2_u16), || {
            captured.enter(|| {
                assert_eq!(inherited::<u8>().as_deref(), Some(&1));
                assert_eq!(inherited::<u16>(), None);
            });
        });
    }
}
