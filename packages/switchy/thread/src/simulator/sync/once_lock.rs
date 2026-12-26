//! A cell written once, whose waits are scheduled by the simulator.

use std::{fmt, sync::PoisonError};

use super::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

/// A cell written once.
///
/// Threads that find it empty wait for the one that is making the value, which may block or
/// give way while it does.
pub struct OnceLock<T> {
    value: std::sync::OnceLock<T>,
    ready: AtomicBool,
    making: Mutex<()>,
}

impl<T> OnceLock<T> {
    /// A new empty cell.
    #[must_use]
    pub fn new() -> Self {
        Self {
            value: std::sync::OnceLock::new(),
            ready: AtomicBool::new(false),
            making: Mutex::new(()),
        }
    }

    /// The value, if there is one.
    #[must_use]
    pub fn get(&self) -> Option<&T> {
        if self.ready.load(Ordering::Acquire) {
            self.value.get()
        } else {
            None
        }
    }

    /// The value, if there is one; no waiting is needed.
    #[must_use]
    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.value.get_mut()
    }

    /// The value, consuming the cell.
    #[must_use]
    pub fn into_inner(self) -> Option<T> {
        self.value.into_inner()
    }

    /// Fill the cell.
    ///
    /// # Errors
    ///
    /// * If it is full: `value`
    pub fn set(&self, value: T) -> Result<(), T> {
        let _making = self.making.lock().unwrap_or_else(PoisonError::into_inner);
        self.value.set(value)?;
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    /// The value, made by `make` if there is none. If `make` panics the cell stays empty.
    pub fn get_or_init(&self, make: impl FnOnce() -> T) -> &T {
        if let Some(value) = self.get() {
            return value;
        }
        let _making = self.making.lock().unwrap_or_else(PoisonError::into_inner);
        // (Nobody waits in here: whoever fills the cell holds `making`.)
        let value = self.value.get_or_init(make);
        self.ready.store(true, Ordering::Release);
        value
    }
}

impl<T> Default for OnceLock<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: fmt::Debug> fmt::Debug for OnceLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.fmt(f)
    }
}

impl<T> From<T> for OnceLock<T> {
    fn from(value: T) -> Self {
        Self {
            value: value.into(),
            ready: AtomicBool::new(true),
            making: Mutex::new(()),
        }
    }
}
