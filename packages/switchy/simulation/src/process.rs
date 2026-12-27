//! What one simulated program has for itself.
//!
//! A run may have several programs, and several instances of one, as a machine has. Natively
//! each has an environment, arguments, an identifier and `static`s of its own because the
//! operating system gives it an address space; simulated, they share one, so whatever is a
//! program's own is kept in its [`Process`]. Code finds the one it runs in with [`current`],
//! on every thread the program starts too.

use std::{
    any::Any,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{Slots, inherit};

/// A program that runs in a simulation, with threads of its own.
pub struct Process {
    serial: u64,
    id: u32,
    args: Vec<OsString>,
    executable: PathBuf,
    slots: Slots,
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
    /// names the program.
    ///
    /// `serial` tells it from every other of the run, also one that had its `id` before.
    #[must_use]
    pub fn new(serial: u64, id: u32, args: Vec<OsString>, executable: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            serial,
            id,
            args,
            executable,
            slots: Slots::default(),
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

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
    fn processes_and_the_run_share_nothing() {
        let process = |serial| Process::new(serial, 7, vec!["bmux".into()], "/bin/bmux".into());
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
