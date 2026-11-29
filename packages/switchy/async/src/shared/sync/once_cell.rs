//! A cell initialized once, asynchronously (as `tokio::sync::OnceCell`).

use std::{fmt, future::Future, sync::OnceLock};

use super::Mutex;

/// Why [`OnceCell::set`] failed; the value is returned.
#[derive(Debug, PartialEq, Eq)]
pub enum SetError<T> {
    /// The cell already holds a value.
    AlreadyInitializedError(T),
    /// Another task is initializing the cell.
    InitializingError(T),
}

impl<T> fmt::Display for SetError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyInitializedError(_) => f.write_str("AlreadyInitializedError"),
            Self::InitializingError(_) => f.write_str("InitializingError"),
        }
    }
}

impl<T: fmt::Debug> std::error::Error for SetError<T> {}

/// A cell holding a value set at most once; concurrent initializers wait for the first.
pub struct OnceCell<T> {
    value: OnceLock<T>,
    initializing: Mutex<()>,
}

impl<T: fmt::Debug> fmt::Debug for OnceCell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnceCell")
            .field("value", &self.value.get())
            .finish_non_exhaustive()
    }
}

impl<T> Default for OnceCell<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> OnceCell<T> {
    /// An empty cell.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            value: OnceLock::new(),
            initializing: Mutex::const_new(()),
        }
    }

    /// An empty cell, usable in a `static`.
    #[must_use]
    pub const fn const_new() -> Self {
        Self::new()
    }

    /// A cell holding `value`, if given.
    #[must_use]
    pub fn new_with(value: Option<T>) -> Self {
        let cell = Self::new();
        if let Some(value) = value {
            let _ = cell.value.set(value);
        }
        cell
    }

    /// The value, if set.
    #[must_use]
    pub fn get(&self) -> Option<&T> {
        self.value.get()
    }

    /// The value, if set.
    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.value.get_mut()
    }

    /// Whether the value is set.
    #[must_use]
    pub fn initialized(&self) -> bool {
        self.value.get().is_some()
    }

    /// Sets the value if the cell is empty and not being initialized.
    ///
    /// # Errors
    ///
    /// * [`SetError`] with the value otherwise
    pub fn set(&self, value: T) -> Result<(), SetError<T>> {
        if self.initialized() {
            return Err(SetError::AlreadyInitializedError(value));
        }
        let Ok(_guard) = self.initializing.try_lock() else {
            return Err(SetError::InitializingError(value));
        };
        self.value
            .set(value)
            .map_err(SetError::AlreadyInitializedError)
    }

    /// The value, initializing it with `f` first if the cell is empty. Concurrent callers wait
    /// for one initialization.
    #[allow(clippy::future_not_send)] // Send exactly when `T`, `F` and its future are
    pub async fn get_or_init<F, Fut>(&self, f: F) -> &T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        if let Some(value) = self.value.get() {
            return value;
        }
        let _guard = self.initializing.lock().await;
        if let Some(value) = self.value.get() {
            return value;
        }
        let value = f().await;
        self.value.get_or_init(|| value)
    }

    /// The value, initializing it with fallible `f` first if the cell is empty.
    ///
    /// # Errors
    ///
    /// * `f`'s error (the cell stays empty)
    #[allow(clippy::future_not_send)] // Send exactly when `T`, `E`, `F` and its future are
    pub async fn get_or_try_init<E, F, Fut>(&self, f: F) -> Result<&T, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        if let Some(value) = self.value.get() {
            return Ok(value);
        }
        let _guard = self.initializing.lock().await;
        if let Some(value) = self.value.get() {
            return Ok(value);
        }
        let value = f().await?;
        Ok(self.value.get_or_init(|| value))
    }

    /// The value, consuming the cell.
    pub fn into_inner(self) -> Option<T> {
        self.value.into_inner()
    }

    /// Takes the value, leaving the cell empty.
    pub fn take(&mut self) -> Option<T> {
        self.value.take()
    }
}
