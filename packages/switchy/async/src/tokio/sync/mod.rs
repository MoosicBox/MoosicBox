//! Synchronization primitives for the Tokio runtime.
//!
//! This module provides channels, locks, and barriers for coordinating async tasks.

pub use tokio::sync::{
    AcquireError, BarrierWaitResult, MappedMutexGuard, Mutex, MutexGuard, Notify, OnceCell,
    OwnedMappedMutexGuard, OwnedMutexGuard, OwnedRwLockMappedWriteGuard, OwnedRwLockReadGuard,
    OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock, RwLockMappedWriteGuard, RwLockReadGuard,
    RwLockWriteGuard, Semaphore, SemaphorePermit, SetError, TryAcquireError, TryLockError,
    broadcast, futures, oneshot, watch,
};

pub mod mpmc;
pub mod mpsc;

/// A barrier for `n` tasks (Tokio's, refusing a size of zero as the other backends do).
#[derive(Debug)]
pub struct Barrier(tokio::sync::Barrier);

impl Barrier {
    /// A barrier that releases its waiters once `n` of them wait.
    ///
    /// # Panics
    ///
    /// * If `n` is zero
    #[must_use]
    pub fn new(n: usize) -> Self {
        assert!(n > 0, "barrier size must be positive");
        Self(tokio::sync::Barrier::new(n))
    }

    /// Waits until `n` tasks wait; one of them is the leader.
    pub async fn wait(&self) -> BarrierWaitResult {
        self.0.wait().await
    }
}
