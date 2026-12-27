//! Backing up, checking and restoring `SQLite` databases.
//!
//! A backup is made with `VACUUM INTO` through the database's own open
//! connection, which copies a consistent snapshot while the server keeps
//! using it, whichever `SQLite` driver the server uses.
//!
//! A restore copies the backup into the live database file with `SQLite`'s
//! backup API, in one write transaction. The server's own connections stay
//! open and see the restored database from their next query, so nothing
//! that holds a connection needs replacing, and a restore that fails part
//! way leaves the database as it was.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use rusqlite::{Connection, OpenFlags, backup::StepResult};
use switchy_database::{Database, DatabaseError};

/// How long a restore waits for the server's other connections to finish
/// what they're writing before giving up.
pub const RESTORE_TIMEOUT: Duration = Duration::from_secs(30);

/// Quotes `value` as an SQL string literal.
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Copies `database` into a new file at `destination`, while it stays in
/// use.
///
/// # Errors
///
/// * If `destination` isn't a UTF-8 path
/// * If `destination` already exists or can't be written
/// * If the database can't be read
pub async fn copy(database: &dyn Database, destination: &Path) -> Result<(), DatabaseError> {
    let destination = destination.to_str().ok_or_else(|| {
        DatabaseError::InvalidQuery(format!(
            "Backup path isn't UTF-8: {}",
            destination.display()
        ))
    })?;
    database
        .exec_raw(&format!("VACUUM INTO {}", quote(destination)))
        .await
}

/// How many bytes a [`copy`] of `database` takes at most.
///
/// # Errors
///
/// * If the database can't be read
pub async fn size(database: &dyn Database) -> Result<u64, DatabaseError> {
    let rows = database
        .query_raw(
            "SELECT (page_count - freelist_count) * page_size AS size
            FROM pragma_page_count, pragma_freelist_count, pragma_page_size",
        )
        .await?;
    rows.first()
        .and_then(|row| row.get("size")?.as_i64())
        .and_then(|size| u64::try_from(size).ok())
        .ok_or(DatabaseError::NoRow)
}

/// Checks that the database at `path` is whole and readable.
///
/// # Errors
///
/// * What's wrong with it, if it isn't a database or `SQLite`'s integrity
///   check finds problems
pub fn verify(path: &Path) -> Result<(), String> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;

    let mut statement = connection
        .prepare("PRAGMA integrity_check")
        .map_err(|e| e.to_string())?;
    let problems = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    if problems == ["ok"] {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

/// Replaces the contents of the live database at `live` with the backup at
/// `backup`, in one transaction, waiting up to `timeout` for other
/// connections to the live database to finish writing.
///
/// # Errors
///
/// * If either database can't be opened
/// * If the live database stays locked for longer than `timeout`
/// * If copying fails, in which case the live database is unchanged
pub fn restore(live: &Path, backup: &Path, timeout: Duration) -> Result<(), rusqlite::Error> {
    let source = Connection::open_with_flags(
        backup,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut destination = Connection::open_with_flags(
        live,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    destination.busy_timeout(timeout)?;

    let copy = rusqlite::backup::Backup::new(&source, &mut destination)?;
    let deadline = Instant::now() + timeout;

    loop {
        // Every page in one step, so the restore is one transaction
        match copy.step(-1)? {
            StepResult::Done => return Ok(()),
            StepResult::Busy | StepResult::Locked if Instant::now() >= deadline => {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    Some("The database stayed in use for too long to restore it".to_string()),
                ));
            }
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_paths_with_quotes_in_them() {
        assert_eq!(quote("/tmp/it's.db"), "'/tmp/it''s.db'");
    }

    #[test]
    fn verify_rejects_files_that_arent_databases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.db");
        std::fs::write(&path, vec![7u8; 8192]).unwrap();
        assert!(verify(&path).is_err());
        assert!(verify(&dir.path().join("missing.db")).is_err());
    }
}
