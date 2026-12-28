//! What one simulated program has for itself.
//!
//! A run may have several programs, and several instances of one, as a machine has. Natively
//! each has an environment, arguments, an identifier and `static`s of its own because the
//! operating system gives it an address space; simulated, they share one, so whatever is a
//! program's own is kept in its [`Process`]. Code finds the one it runs in with [`current`],
//! on every thread the program starts too.
//!
//! The operating system also closes what a process has open when it ends, however it does and
//! whatever its memory still refers to. A simulator does so with [`Held`].

use std::{
    any::Any,
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

use crate::{Slots, inherit};

/// A program that runs in a simulation, with threads of its own.
pub struct Process {
    serial: u64,
    id: u32,
    args: Vec<OsString>,
    executable: PathBuf,
    current_dir: PathBuf,
    slots: Slots,
    /// What it holds open, in the order it opened it.
    open: Mutex<BTreeMap<u64, Arc<Closer>>>,
}

impl std::fmt::Debug for Process {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Process")
            .field("serial", &self.serial)
            .field("id", &self.id)
            .field("args", &self.args)
            .finish_non_exhaustive()
    }
}

impl Process {
    /// The process `id`, started from the file `executable` with `args`, the first of which
    /// names the program, in the working directory `current_dir`.
    ///
    /// `serial` tells it from every other of the run, also one that had its `id` before.
    #[must_use]
    pub fn new(
        serial: u64,
        id: u32,
        args: Vec<OsString>,
        executable: PathBuf,
        current_dir: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self {
            serial,
            id,
            args,
            executable,
            current_dir,
            slots: Slots::default(),
            open: Mutex::default(),
        })
    }

    /// What tells it from every other process of the run.
    #[must_use]
    pub const fn serial(&self) -> u64 {
        self.serial
    }

    /// Its process id, which another may have once it ended.
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.id
    }

    /// Its arguments, the first of which names the program.
    #[must_use]
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// The file it was started from.
    #[must_use]
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// The directory it was started in, against which its relative paths are taken.
    #[must_use]
    pub fn current_dir(&self) -> &Path {
        &self.current_dir
    }

    /// Close whatever it still holds open ([`Held`]), in the order it opened it: it ended.
    pub fn close_all(&self) {
        // One at a time and unlocked: closing one may close another.
        while let Some(closer) = self.first_open() {
            closer.close();
        }
    }

    fn first_open(&self) -> Option<Arc<Closer>> {
        lock(&self.open).pop_first().map(|(_, closer)| closer)
    }

    /// Run `work` in this process, with the threads it starts.
    pub fn enter<R>(self: &Arc<Self>, work: impl FnOnce() -> R) -> R {
        inherit::with_inherited(Arc::clone(self), work)
    }
}

/// The process the current thread belongs to, if a simulated one.
#[must_use]
pub fn current() -> Option<Arc<Process>> {
    inherit::inherited()
}

/// Run `work` in no process, such as what starts another one.
pub fn outside<R>(work: impl FnOnce() -> R) -> R {
    inherit::without_inherited::<Process, R>(work)
}

/// The current process's value of `T`, created with `init` on first use; the run's
/// ([`crate::state_with`]) in no process.
#[must_use]
pub fn state_with<T: Any + Send + Sync>(init: impl FnOnce() -> T) -> Arc<T> {
    match current() {
        Some(process) => process.slots.get_or_init(init),
        None => crate::state_with(init),
    }
}

/// The current process's value of `T`, created with `T::default()` on first use; see
/// [`state_with`].
#[must_use]
pub fn state<T: Any + Send + Sync + Default>() -> Arc<T> {
    state_with(T::default)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How to close something, once.
struct Closer(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl Closer {
    fn close(&self) {
        let close = lock(&self.0).take();
        if let Some(close) = close {
            close();
        }
    }
}

/// Something open: a socket, a lock. It is closed when this is dropped, or when the process
/// that holds it ends ([`Process::close_all`]), whichever is first.
pub struct Held {
    closer: Arc<Closer>,
    /// The process that holds it, and what it is there.
    by: Option<(Weak<Process>, u64)>,
}

struct HeldIds;

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("by", &self.by.as_ref().map(|(_, id)| id))
            .finish_non_exhaustive()
    }
}

impl Held {
    /// What the current process, if any, opened. `close` closes it, and must not keep alive what
    /// keeps this.
    #[must_use]
    pub fn new(close: impl FnOnce() + Send + 'static) -> Self {
        let mut held = Self::by_nobody(close);
        held.pass_to_current();
        held
    }

    /// What no process holds yet, such as a connection not accepted.
    #[must_use]
    pub fn by_nobody(close: impl FnOnce() + Send + 'static) -> Self {
        Self {
            closer: Arc::new(Closer(Mutex::new(Some(Box::new(close))))),
            by: None,
        }
    }

    /// The current process, if any, holds it from now on, and no other does.
    pub fn pass_to_current(&mut self) {
        self.release();
        self.by = current().map(|process| {
            let id = crate::next_id::<HeldIds>();
            lock(&process.open).insert(id, Arc::clone(&self.closer));
            (Arc::downgrade(&process), id)
        });
    }

    /// Whether it is still open: the process that holds it has not ended.
    #[must_use]
    pub fn is_open(&self) -> bool {
        lock(&self.closer.0).is_some()
    }

    fn release(&mut self) {
        let by = self.by.take();
        if let Some((process, id)) = by
            && let Some(process) = process.upgrade()
        {
            lock(&process.open).remove(&id);
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release();
        self.closer.close();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[derive(Default)]
    struct Count(Mutex<u32>);

    fn count() -> u32 {
        let state = state::<Count>();
        let mut count = state.0.lock().unwrap();
        *count += 1;
        *count
    }

    #[test]
    fn what_a_process_holds_is_closed_once_when_dropped_or_when_it_ends() {
        let process = |serial| {
            Process::new(
                serial,
                7,
                vec!["bmux".into()],
                "/bin/bmux".into(),
                "/home/sim".into(),
            )
        };
        let (one, other) = (process(1), process(2));
        let closed = Arc::new(AtomicU32::new(0));
        let close = |value: u32| {
            let closed = Arc::clone(&closed);
            move || {
                closed.fetch_add(value, Ordering::SeqCst);
            }
        };
        let kept = one.enter(|| Held::new(close(1)));
        drop(one.enter(|| Held::new(close(10))));
        let mut passed = one.enter(|| Held::new(close(100)));
        other.enter(|| passed.pass_to_current());
        assert_eq!(closed.load(Ordering::SeqCst), 10);
        assert!(kept.is_open());
        one.close_all();
        assert!(!kept.is_open() && passed.is_open());
        assert_eq!(closed.load(Ordering::SeqCst), 11);
        drop(kept);
        assert_eq!(closed.load(Ordering::SeqCst), 11);
        other.close_all();
        drop(passed);
        assert_eq!(closed.load(Ordering::SeqCst), 111);
    }

    #[test]
    fn processes_and_the_run_share_nothing() {
        let process = |serial| {
            Process::new(
                serial,
                7,
                vec!["bmux".into()],
                "/bin/bmux".into(),
                "/home/sim".into(),
            )
        };
        let (one, other) = (process(1), process(2));
        assert_eq!((one.enter(count), one.enter(count)), (1, 2));
        assert_eq!(other.enter(count), 1);
        assert_eq!(count(), 1);
        one.enter(|| {
            assert_eq!(current().unwrap().serial(), 1);
            assert_eq!(outside(count), 2);
            assert!(outside(current).is_none());
            assert_eq!(count(), 3);
        });
        assert!(current().is_none());
    }
}
