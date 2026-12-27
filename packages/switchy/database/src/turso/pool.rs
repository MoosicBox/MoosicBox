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

#[cfg(feature = "schema")]
use std::sync::atomic::AtomicBool;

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
        Ok(TursoPooledConnection::new(Lease {
            connection,
            pool: Arc::clone(self),
            _permit: permit,
        }))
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
    /// Only taken on drop.
    lease: Option<Lease>,
    #[cfg(feature = "schema")]
    foreign_keys_suspended: AtomicBool,
}

struct Lease {
    connection: turso::Connection,
    pool: Arc<TursoConnectionPool>,
    _permit: OwnedSemaphorePermit,
}

impl TursoPooledConnection {
    const fn new(lease: Lease) -> Self {
        Self {
            lease: Some(lease),
            #[cfg(feature = "schema")]
            foreign_keys_suspended: AtomicBool::new(false),
        }
    }

    /// Whether a change of the schema has turned foreign keys off. If the connection is dropped
    /// then, it is settled before it goes back to the pool.
    #[cfg(feature = "schema")]
    pub fn set_foreign_keys_suspended(&self, suspended: bool) {
        self.foreign_keys_suspended
            .store(suspended, std::sync::atomic::Ordering::Relaxed);
    }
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
        &self
            .lease
            .as_ref()
            .expect("pooled Turso connection is only taken on drop")
            .connection
    }
}

impl Drop for TursoPooledConnection {
    fn drop(&mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        #[cfg(feature = "schema")]
        if *self.foreign_keys_suspended.get_mut() {
            settle(lease);
            return;
        }
        lease.pool.release(lease.connection);
    }
}

/// Roll back a change of the schema that was dropped halfway and turn foreign keys on again,
/// before the connection returns to the pool. A new connection would not do, as Turso opens it
/// with foreign keys off.
///
/// This has a thread of its own, as nothing can be awaited on drop.
#[cfg(feature = "schema")]
fn settle(lease: Lease) {
    let mut connection = TursoPooledConnection::new(lease);
    let settled = std::thread::Builder::new()
        .name("turso-settle".to_string())
        .spawn(move || {
            let result = futures::executor::block_on(crate::sqlite_alter::settle(&mut &connection));
            if let Err(e) = result {
                log::error!("Closing a connection whose foreign keys do not turn on again: {e}");
                drop(connection.lease.take());
            }
        });
    if let Err(e) = settled {
        log::error!("Closed a connection whose foreign keys are off: {e}");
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

#[cfg(all(test, feature = "schema", feature = "raw-sql"))]
mod tests {
    use crate::{
        Database as _, DatabaseError, DatabaseValue,
        schema::DataType,
        sqlite_alter::{AlterConnection, ColumnChange, change_column},
    };

    use super::TursoPooledConnection;

    /// Waits forever before its last statement. Turso itself rarely waits, so that a change would
    /// end at the first poll.
    struct Stalling<'a> {
        connection: &'a TursoPooledConnection,
        statements: usize,
    }

    #[async_trait::async_trait]
    impl AlterConnection for Stalling<'_> {
        fn in_transaction(&self) -> Result<bool, DatabaseError> {
            self.connection.in_transaction()
        }

        fn set_foreign_keys_suspended(&mut self, suspended: bool) {
            AlterConnection::set_foreign_keys_suspended(&mut self.connection, suspended);
        }

        async fn execute(&mut self, sql: &str) -> Result<(), DatabaseError> {
            if self.statements == 0 {
                std::future::pending::<()>().await;
            }
            self.statements -= 1;
            AlterConnection::execute(&mut self.connection, sql).await
        }

        async fn query(&mut self, sql: &str) -> Result<Vec<Vec<DatabaseValue>>, DatabaseError> {
            AlterConnection::query(&mut self.connection, sql).await
        }
    }

    /// A change dropped before any of its statements leaves the rows, the schema and the only
    /// connection as they were.
    #[allow(clippy::significant_drop_tightening)] // Dropping them is what this is about
    #[switchy_async::test]
    async fn dropped_changes_are_settled() {
        use futures::FutureExt as _;

        let db = crate::turso::TursoDatabase::new(":memory:").await.unwrap();
        for sql in [
            "PRAGMA foreign_keys = ON",
            "CREATE TABLE artists (id INTEGER PRIMARY KEY, title TEXT)",
            "CREATE TABLE albums (artist INTEGER REFERENCES artists(id) ON DELETE CASCADE)",
            "INSERT INTO artists VALUES (1, '1')",
            "INSERT INTO albums VALUES (1)",
        ] {
            db.exec_raw(sql).await.unwrap();
        }
        let mut halfway = 0;
        for statements in 0.. {
            let connection = db.connection().await.unwrap();
            let mut stalling = Stalling {
                connection: &connection,
                statements,
            };
            let change = ColumnChange {
                column: "title",
                data_type: &DataType::BigInt,
                nullable: None,
                default: None,
            };
            let finished = change_column(&mut stalling, "artists", &change)
                .now_or_never()
                .map(Result::unwrap)
                .is_some();
            if !connection.is_autocommit().unwrap() {
                let mut pragma = &connection;
                let off = pragma.query("PRAGMA foreign_keys").await.unwrap();
                assert_eq!(off, [[DatabaseValue::Int64(0)]]);
                halfway += 1;
            }
            drop(connection);

            let mut connection = &db.connection().await.unwrap();
            assert!(connection.is_autocommit().unwrap());
            for (sql, expected) in [
                ("PRAGMA foreign_keys", 1),
                ("SELECT count(*) FROM albums", 1),
                (
                    "SELECT count(*) FROM sqlite_master WHERE name LIKE 'switchy_new%'",
                    0,
                ),
            ] {
                let rows = connection.query(sql).await.unwrap();
                assert_eq!(rows, [[DatabaseValue::Int64(expected)]], "{sql}");
            }
            if finished {
                break;
            }
        }
        assert!(halfway > 3, "dropped only {halfway} in their transaction");
    }
}
