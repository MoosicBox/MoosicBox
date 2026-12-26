//! Database operations for scan locations and origins.
//!
//! This module provides functions to manage scan locations in the database,
//! including adding/removing scan paths, enabling/disabling scan origins,
//! and querying configured scan locations.

use std::collections::BTreeMap;

use moosicbox_json_utils::{
    ToValueType,
    database::{DatabaseFetchError, ToValue as _},
};
use switchy_database::{
    Database, DatabaseError, DatabaseValue, boxed,
    profiles::LibraryDatabase,
    query::{FilterableQuery, SortDirection, count_all, identifier},
};

use crate::{ScanOrigin, report::ScanIssue};

use self::models::{ScanLocation, ScanSettings};

/// Data structures for scan location database records.
pub mod models;

/// Adds a local filesystem path to the database as a scan location.
///
/// # Errors
///
/// * If a database error occurs
#[cfg(feature = "local")]
pub async fn add_scan_path(db: &LibraryDatabase, path: &str) -> Result<(), DatabaseFetchError> {
    db.upsert("scan_locations")
        .where_eq("origin", ScanOrigin::Local.to_string())
        .where_eq("path", path)
        .value("origin", ScanOrigin::Local.to_string())
        .value("path", path)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Removes a local filesystem path from the database scan locations.
///
/// # Errors
///
/// * If a database error occurs
#[cfg(feature = "local")]
pub async fn remove_scan_path(db: &LibraryDatabase, path: &str) -> Result<(), DatabaseFetchError> {
    db.delete("scan_locations")
        .where_eq("origin", ScanOrigin::Local.to_string())
        .where_eq("path", path)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Enables a scan origin in the database.
///
/// # Errors
///
/// * If a database error occurs
pub async fn enable_scan_origin(
    db: &LibraryDatabase,
    origin: &ScanOrigin,
) -> Result<(), DatabaseFetchError> {
    db.upsert("scan_locations")
        .where_eq("origin", origin.to_string())
        .value("origin", origin.to_string())
        .execute(&**db)
        .await?;

    Ok(())
}

/// Disables a scan origin in the database.
///
/// # Errors
///
/// * If a database error occurs
pub async fn disable_scan_origin(
    db: &LibraryDatabase,
    origin: &ScanOrigin,
) -> Result<(), DatabaseFetchError> {
    db.delete("scan_locations")
        .where_eq("origin", origin.to_string())
        .execute(&**db)
        .await?;

    Ok(())
}

/// Retrieves all enabled scan origins from the database.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_enabled_scan_origins(
    db: &LibraryDatabase,
) -> Result<Vec<ScanOrigin>, DatabaseFetchError> {
    let rows = db
        .select("scan_locations")
        .distinct()
        .columns(&["origin"])
        .execute(&**db)
        .await?;

    Ok(parse_rows(&rows, "scan origin"))
}

/// Parses each row, skipping rows that don't parse, such as an origin for a
/// music service this server doesn't have, so one row can't hide the rest.
fn parse_rows<'a, T>(rows: &'a [switchy_database::Row], what: &str) -> Vec<T>
where
    &'a switchy_database::Row: ToValueType<T>,
{
    rows.iter()
        .filter_map(|row| match row.to_value_type() {
            Ok(value) => Some(value),
            Err(e) => {
                log::warn!("Skipping unreadable {what} {row:?}: {e:?}");
                None
            }
        })
        .collect()
}

/// Retrieves all scan locations from the database.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_scan_locations(
    db: &LibraryDatabase,
) -> Result<Vec<ScanLocation>, DatabaseFetchError> {
    let rows = db.select("scan_locations").execute(&**db).await?;

    Ok(parse_rows(&rows, "scan location"))
}

/// Retrieves scan locations for a specific origin from the database.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_scan_locations_for_origin(
    db: &LibraryDatabase,
    origin: ScanOrigin,
) -> Result<Vec<ScanLocation>, DatabaseFetchError> {
    Ok(db
        .select("scan_locations")
        .where_eq("origin", origin.to_string())
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Retrieves how the library is scanned, which is the defaults until
/// they're changed.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_scan_settings(db: &LibraryDatabase) -> Result<ScanSettings, DatabaseFetchError> {
    Ok(db
        .select("scan_settings")
        .execute_first(&**db)
        .await?
        .as_ref()
        .map(ToValueType::to_value_type)
        .transpose()?
        .unwrap_or_default())
}

/// Saves how the library is scanned.
///
/// # Errors
///
/// * If a database error occurs
pub async fn set_scan_settings(
    db: &LibraryDatabase,
    settings: ScanSettings,
) -> Result<(), DatabaseFetchError> {
    db.delete("scan_settings").execute(&**db).await?;
    db.insert("scan_settings")
        .value("auto_scan", i64::from(settings.auto_scan))
        .execute(&**db)
        .await?;

    Ok(())
}

/// Counts the files and folders the last scans of their folders left out.
///
/// # Errors
///
/// * If a database error occurs
pub async fn count_scan_issues(db: &LibraryDatabase) -> Result<u64, DatabaseFetchError> {
    let count = db
        .select("scan_issues")
        .project_as(count_all(), "count")
        .execute_first(&**db)
        .await?
        .map(|row| row.to_value("count"))
        .transpose()?;

    Ok(count.unwrap_or_default())
}

/// Retrieves the first `limit` of the files and folders the last scans of
/// their folders left out, in path order.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_scan_issues(
    db: &LibraryDatabase,
    limit: usize,
) -> Result<Vec<ScanIssue>, DatabaseFetchError> {
    Ok(db
        .select("scan_issues")
        .sort("path", SortDirection::Asc)
        .limit(limit)
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Forgets the files and folders whose paths `rescanned` accepts, and keeps
/// `issues`, all or nothing.
///
/// # Errors
///
/// * If a database error occurs, in which case nothing changes
pub async fn replace_scan_issues(
    db: &LibraryDatabase,
    rescanned: impl Fn(&str) -> bool + Send,
    issues: &[ScanIssue],
) -> Result<(), DatabaseFetchError> {
    let mut old = vec![];
    for row in &db
        .select("scan_issues")
        .columns(&["id", "path"])
        .execute(&**db)
        .await?
    {
        let path: String = row.to_value("path")?;
        if rescanned(&path) {
            old.push(row.to_value::<u64>("id")?);
        }
    }
    if old.is_empty() && issues.is_empty() {
        return Ok(());
    }

    let tx = db.begin_transaction().await?;
    match write_scan_issues(&*tx, &old, issues).await {
        Ok(()) => {
            tx.commit().await?;
            Ok(())
        }
        Err(e) => {
            tx.rollback().await?;
            Err(e.into())
        }
    }
}

/// [`replace_scan_issues`]'s work, in `db`'s transaction: `old` are the IDs
/// to forget.
async fn write_scan_issues(
    db: &dyn Database,
    old: &[u64],
    issues: &[ScanIssue],
) -> Result<(), DatabaseError> {
    // Well under every database's limit on bound values
    const ROWS_PER_QUERY: usize = 500;

    for ids in old.chunks(ROWS_PER_QUERY) {
        db.delete("scan_issues")
            .where_in("id", ids.to_vec())
            .execute(db)
            .await?;
    }

    // One statement can't add the same path twice
    let rows = issues
        .iter()
        .map(|issue| (&issue.path, issue))
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .map(|issue| {
            vec![
                ("path", DatabaseValue::String(issue.path.clone())),
                (
                    "kind",
                    DatabaseValue::String(issue.kind.as_ref().to_string()),
                ),
                ("reason", DatabaseValue::String(issue.reason.clone())),
            ]
        })
        .collect::<Vec<_>>();
    for rows in rows.chunks(ROWS_PER_QUERY) {
        db.upsert_multi("scan_issues")
            .unique(boxed![identifier("path")])
            .values(rows.to_vec())
            .execute(db)
            .await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use moosicbox_schema::get_sqlite_library_migrations;
    use switchy_schema_test_utils::MigrationTestBuilder;

    use super::*;

    #[test_log::test(switchy_async::test)]
    async fn auto_scan_is_off_until_the_settings_turn_it_on() {
        let db = LibraryDatabase {
            database: Arc::new(
                switchy::database_connection::init_sqlite_sqlx(None)
                    .await
                    .unwrap(),
            ),
        };
        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        assert_eq!(
            get_scan_settings(&db).await.unwrap(),
            ScanSettings { auto_scan: false }
        );

        let settings = ScanSettings { auto_scan: true };
        set_scan_settings(&db, settings).await.unwrap();
        set_scan_settings(&db, settings).await.unwrap();

        assert_eq!(get_scan_settings(&db).await.unwrap(), settings);
    }
}
