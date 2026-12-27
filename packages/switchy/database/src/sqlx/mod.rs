//! Database backends using the `SQLx` library
//!
//! This module provides database implementations using the async-native `SQLx` library,
//! supporting multiple database backends through a unified interface.
//!
//! # Supported Backends
//!
//! * **MySQL** (feature: `mysql-sqlx`) - MySQL database support via SQLx
//! * **PostgreSQL** (feature: `postgres-sqlx`) - PostgreSQL database support via SQLx
//! * **SQLite** (feature: `sqlite-sqlx`) - SQLite database support via SQLx
//!
//! # SQLx Architecture
//!
//! The SQLx backends use:
//! * **Native async I/O** - Built on tokio for true async database operations
//! * **Connection pooling** - Built-in connection pool management
//! * **Compile-time verification** - SQL queries can be checked at compile time (not used here)
//! * **Type safety** - Strong typing for database values
//!
//! # Schema Introspection
//!
//! Each SQLx backend implements schema introspection using database-specific system catalogs:
//! * **PostgreSQL**: Uses `information_schema` tables
//! * **MySQL**: Uses `information_schema` tables
//! * **SQLite**: Uses PRAGMA commands
//!
//! See individual backend modules for implementation details.

#[cfg(feature = "mysql-sqlx")]
/// `MySQL` database backend using `SQLx`
pub mod mysql;
#[cfg(feature = "postgres-sqlx")]
/// `PostgreSQL` database backend using `SQLx`
pub mod postgres;
#[cfg(feature = "sqlite-sqlx")]
/// `SQLite` database backend using `SQLx`
pub mod sqlite;

#[cfg(all(feature = "postgres-sqlx", feature = "schema"))]
pub(crate) mod postgres_introspection;

#[cfg(all(feature = "mysql-sqlx", feature = "schema"))]
pub(crate) mod mysql_introspection;

/// Whether raw SQL may change the columns of a table or view, which the prepared statements of its
/// connection would not notice.
#[cfg(feature = "raw-sql")]
fn changes_tables(sql: &str) -> bool {
    sql.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .any(|word| {
            ["ALTER", "CREATE", "DROP", "REPLACE"]
                .iter()
                .any(|change| word.eq_ignore_ascii_case(change))
        })
}

#[cfg(any(feature = "postgres-sqlx", feature = "sqlite-sqlx"))]
type SharedTransaction<DB> =
    std::sync::Arc<switchy_async::sync::Mutex<Option<sqlx::Transaction<'static, DB>>>>;

/// Take a transaction to commit it or roll it back, or `None` if that was done before.
///
/// If it `changed_tables`, its connection forgets the prepared statements first. Those from inside
/// of the transaction would keep the columns that a rollback takes back.
#[cfg(any(feature = "postgres-sqlx", feature = "sqlite-sqlx"))]
async fn take_transaction<DB: sqlx::Database + sqlx::database::HasStatementCache>(
    transaction: &SharedTransaction<DB>,
    changed_tables: &std::sync::atomic::AtomicBool,
) -> Result<Option<sqlx::Transaction<'static, DB>>, sqlx::Error> {
    use std::sync::atomic::Ordering;

    let mut transaction = transaction.lock().await;
    if let Some(tx) = transaction.as_mut()
        && changed_tables.load(Ordering::SeqCst)
    {
        sqlx::Connection::clear_cached_statements(&mut **tx).await?;
        changed_tables.store(false, Ordering::SeqCst);
    }
    Ok(transaction.take())
}

/// Roll back a transaction that was dropped. sqlx does that by itself, but if the transaction
/// `changed_tables`, its connection has to forget the prepared statements before.
#[cfg(any(feature = "postgres-sqlx", feature = "sqlite-sqlx"))]
fn abandon_transaction<DB: sqlx::Database + sqlx::database::HasStatementCache>(
    transaction: &SharedTransaction<DB>,
    changed_tables: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    if changed_tables.load(std::sync::atomic::Ordering::SeqCst)
        && let Ok(runtime) = tokio::runtime::Handle::try_current()
    {
        let transaction = std::sync::Arc::clone(transaction);
        let changed_tables = std::sync::Arc::clone(changed_tables);
        runtime.spawn(async move {
            if let Err(e) = take_transaction(&transaction, &changed_tables).await {
                log::error!("Failed to roll back an abandoned transaction: {e:?}");
            }
        });
    }
}
