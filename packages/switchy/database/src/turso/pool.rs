//! Connection pool for the Turso backend.
//!
//! A Turso [`turso::Database`] can hand out any number of connections, all of
//! which see the same database (including `:memory:` databases). The pool opens
//! connections lazily, up to a configured maximum, and keeps idle ones for reuse.
//!
//! Every operation leases one connection for its duration, and a transaction
//! leases one for its whole lifetime, so a transaction never shares its
//! connection with other work. When all connections are leased, callers wait
//! for one to be returned.
//!
//! A connection returned while still inside a transaction (for example, a
//! transaction dropped without commit or rollback) is discarded rather than
//! reused, which rolls the transaction back.

use std::{
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::Duration,
};

use switchy_async::sync::{OwnedSemaphorePermit, Semaphore};

use crate::DatabaseError;

/// Busy timeout applied to pooled connections when none is configured and the
/// pool holds more than one connection, matching rusqlite's default.
pub const DEFAULT_POOLED_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// A lazily populated pool of connections to one Turso database.
#[derive(Debug)]
pub struct TursoConnectionPool {
    database: turso::Database,
    idle: Mutex<Vec<turso::Connection>>,
    permits: Arc<Semaphore>,
    max_connections: NonZeroUsize,
    busy_timeout: Option<Duration>,
}

impl TursoConnectionPool {
    /// Create a pool and open its first connection, so that configuration
    /// errors surface when the database is opened.
    ///
    /// # Errors
    ///
    /// * If the first connection cannot be opened or configured
    pub fn new(
        database: turso::Database,
        max_connections: NonZeroUsize,
        busy_timeout: Option<Duration>,
    ) -> Result<Arc<Self>, turso::Error> {
        let busy_timeout = busy_timeout
            .or_else(|| (max_connections.get() > 1).then_some(DEFAULT_POOLED_BUSY_TIMEOUT));
        let pool = Self {
            database,
            idle: Mutex::new(Vec::with_capacity(max_connections.get())),
            permits: Arc::new(Semaphore::new(max_connections.get())),
            max_connections,
            busy_timeout,
        };
        let connection = pool.open_connection()?;
        pool.idle_connections().push(connection);
        Ok(Arc::new(pool))
    }

    /// The maximum number of connections the pool opens at once.
    pub const fn max_connections(&self) -> NonZeroUsize {
        self.max_connections
    }

    /// The number of opened connections currently waiting to be leased.
    #[cfg(all(test, feature = "raw-sql"))]
    pub fn idle_count(&self) -> usize {
        self.idle_connections().len()
    }

    fn idle_connections(&self) -> std::sync::MutexGuard<'_, Vec<turso::Connection>> {
        // The idle list is only pushed to and popped from, so it stays valid
        // even if a thread panicked while holding the lock.
        self.idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn open_connection(&self) -> Result<turso::Connection, turso::Error> {
        log::trace!("Opening pooled Turso connection");
        let connection = self.database.connect()?;
        if let Some(timeout) = self.busy_timeout {
            connection.busy_timeout(timeout)?;
        }
        Ok(connection)
    }

    /// Lease a connection, waiting while every connection is in use.
    ///
    /// # Errors
    ///
    /// * [`DatabaseError::ConnectionClosed`] if the pool has been closed
    /// * If a new connection is needed and cannot be opened
    pub async fn acquire(self: &Arc<Self>) -> Result<TursoPooledConnection, DatabaseError> {
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|_| DatabaseError::ConnectionClosed)?;
        let idle = self.idle_connections().pop();
        let connection = match idle {
            Some(connection) => connection,
            None => self.open_connection()?,
        };
        Ok(TursoPooledConnection {
            connection: Some(connection),
            pool: Arc::clone(self),
            _permit: permit,
        })
    }

    /// Wait until no connection is leased, then hand back exclusive access to
    /// the pool. Returns `None` if the pool is already closed.
    pub async fn acquire_all(self: &Arc<Self>) -> Option<TursoPoolExclusive> {
        let permits = u32::try_from(self.max_connections.get()).unwrap_or(u32::MAX);
        let permit = Arc::clone(&self.permits)
            .acquire_many_owned(permits)
            .await
            .ok()?;
        Some(TursoPoolExclusive {
            pool: Arc::clone(self),
            _permit: permit,
        })
    }

    fn release(&self, connection: turso::Connection) {
        if self.permits.is_closed() {
            return;
        }
        // A connection still inside a transaction is dropped, which rolls the
        // transaction back, so the next lease starts from a clean state.
        if connection.is_autocommit().unwrap_or(false) {
            self.idle_connections().push(connection);
        } else {
            log::debug!("Discarding pooled Turso connection left inside a transaction");
        }
    }
}

/// A leased pool connection, returned to the pool when dropped.
pub struct TursoPooledConnection {
    connection: Option<turso::Connection>,
    pool: Arc<TursoConnectionPool>,
    _permit: OwnedSemaphorePermit,
}

impl std::fmt::Debug for TursoPooledConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TursoPooledConnection")
            .finish_non_exhaustive()
    }
}

impl std::ops::Deref for TursoPooledConnection {
    type Target = turso::Connection;

    fn deref(&self) -> &Self::Target {
        self.connection
            .as_ref()
            .expect("pooled Turso connection is only taken on drop")
    }
}

impl Drop for TursoPooledConnection {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            self.pool.release(connection);
        }
    }
}

/// Exclusive access to a pool with no leased connections.
pub struct TursoPoolExclusive {
    pool: Arc<TursoConnectionPool>,
    _permit: OwnedSemaphorePermit,
}

impl TursoPoolExclusive {
    /// An idle connection, opening one if none is idle.
    ///
    /// # Errors
    ///
    /// * If no connection is idle and a new one cannot be opened
    pub fn connection(&self) -> Result<turso::Connection, turso::Error> {
        let idle = self.pool.idle_connections().last().cloned();
        if let Some(connection) = idle {
            return Ok(connection);
        }
        let connection = self.pool.open_connection()?;
        self.pool.idle_connections().push(connection.clone());
        Ok(connection)
    }

    /// Close every connection and refuse later leases.
    pub fn close(self) {
        self.pool.permits.close();
        self.pool.idle_connections().clear();
    }
}
