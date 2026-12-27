//! Database schema migration management for `MoosicBox`.
//!
//! This crate provides migration functionality for `MoosicBox`'s `PostgreSQL` and `SQLite` databases,
//! supporting both configuration and library schemas. Migrations are embedded at compile-time
//! and executed using the `switchy_schema` migration framework.
//!
//! # Features
//!
//! * `postgres` - Enable `PostgreSQL` migration support
//! * `sqlite` - Enable `SQLite` migration support (enabled by default)
//!
//! # Environment Variables
//!
//! * `MOOSICBOX_SKIP_MIGRATION_EXECUTION` - Set to "1" to mark migrations as completed without executing
//! * `MOOSICBOX_DROP_MIGRATIONS_TABLE` - Set to "1" to drop the migrations tracking table before running
//!
//! # Examples
//!
//! ```rust,no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use moosicbox_schema::{migrate_library, migrate_config};
//!
//! // Connect to database
//! let db = switchy_database_connection::init_sqlite_sqlx(None).await?;
//!
//! // Run configuration migrations
//! migrate_config(&*db).await?;
//!
//! // Run library migrations
//! migrate_library(&*db).await?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use switchy_database::DatabaseError;
use switchy_schema::MigrationError as SwitchyMigrationError;
use thiserror::Error;

/// Error type for database migration operations
#[derive(Debug, Error)]
pub enum MigrateError {
    /// Database connection or query error
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// Schema migration execution error
    #[error(transparent)]
    Schema(#[from] SwitchyMigrationError),
}

/// Check if migration execution should be skipped based on environment variable
///
/// `MOOSICBOX_SKIP_MIGRATION_EXECUTION=1` is an emergency recovery mechanism
/// for operators who have independently verified that the database schema is
/// already compatible. Normal fresh and upgraded startup must leave it unset;
/// using it incorrectly records unapplied migrations as completed and can make
/// the database unusable.
///
/// Returns `true` if `MOOSICBOX_SKIP_MIGRATION_EXECUTION` is set to "1".
#[cfg(any(feature = "postgres", feature = "sqlite"))]
#[must_use]
fn should_skip_migrations() -> bool {
    switchy_env::var("MOOSICBOX_SKIP_MIGRATION_EXECUTION")
        .as_deref()
        .unwrap_or("0")
        == "1"
}

/// Check if migrations table should be dropped based on environment variable
///
/// `MOOSICBOX_DROP_MIGRATIONS_TABLE=1` is a destructive emergency recovery
/// mechanism for a corrupted tracking table. Normal startup upgrades recognized
/// historical tables in place and must leave it unset. Operators must back up
/// the database and verify the physical schema before combining this with
/// `MOOSICBOX_SKIP_MIGRATION_EXECUTION=1`.
///
/// Returns `true` if `MOOSICBOX_DROP_MIGRATIONS_TABLE` is set to "1".
#[cfg(any(feature = "postgres", feature = "sqlite"))]
#[must_use]
fn should_drop_migrations_table() -> bool {
    switchy_env::var("MOOSICBOX_DROP_MIGRATIONS_TABLE")
        .as_deref()
        .unwrap_or("0")
        == "1"
}

/// A runner that waits long enough for another server to migrate a big library
#[cfg(any(feature = "postgres", feature = "sqlite"))]
#[must_use]
fn migration_runner(
    source: switchy_schema::discovery::code::CodeMigrationSource<'static>,
) -> switchy_schema::runner::MigrationRunner<'static> {
    switchy_schema::runner::MigrationRunner::new(Box::new(source))
        .with_table_name("__moosicbox_schema_migrations")
        .with_lock_config(switchy_schema::lock::LockConfig {
            timeout: std::time::Duration::from_mins(10),
            ..Default::default()
        })
}

/// Run `PostgreSQL` configuration migrations only
///
/// # Errors
///
/// * `MigrateError::Database` - If database connection or query fails
/// * `MigrateError::Schema` - If migration execution fails
#[cfg(feature = "postgres")]
pub async fn migrate_config_postgres(
    db: &dyn switchy_database::Database,
) -> Result<(), MigrateError> {
    log::debug!("migrate_config_postgres: running postgres migrations");
    let source = postgres_config_migrations();
    let runner = migration_runner(source);

    if should_drop_migrations_table() {
        log::info!("migrate_config_postgres: dropping postgres migration table");
        runner.drop_tracking_table(db).await?;
    }

    if should_skip_migrations() {
        log::info!(
            "migrate_config_postgres: populating postgres migration table without execution due to MOOSICBOX_SKIP_MIGRATION_EXECUTION"
        );
        let summary = runner
            .mark_all_migrations_completed(db, switchy_schema::MarkCompletedScope::PendingOnly)
            .await?;
        log::info!(
            "migrate_config_postgres: marked {} migrations as completed ({} newly marked, {} failed skipped, {} in-progress skipped)",
            summary.total,
            summary.newly_marked,
            summary.failed_skipped,
            summary.in_progress_skipped
        );
    } else {
        runner.run(db).await?;
    }
    log::debug!("migrate_config_postgres: finished running postgres migrations");

    Ok(())
}

/// Run `SQLite` configuration migrations only
///
/// # Errors
///
/// * `MigrateError::Database` - If database connection or query fails
/// * `MigrateError::Schema` - If migration execution fails
#[cfg(feature = "sqlite")]
pub async fn migrate_config_sqlite(
    db: &dyn switchy_database::Database,
) -> Result<(), MigrateError> {
    log::debug!("migrate_config_sqlite: running sqlite migrations");
    let source = sqlite_config_migrations();
    let runner = migration_runner(source);

    if should_drop_migrations_table() {
        log::info!("migrate_config_sqlite: dropping sqlite migration table");
        runner.drop_tracking_table(db).await?;
    }

    if should_skip_migrations() {
        log::info!(
            "migrate_config_sqlite: populating sqlite migration table without execution due to MOOSICBOX_SKIP_MIGRATION_EXECUTION"
        );
        let summary = runner
            .mark_all_migrations_completed(db, switchy_schema::MarkCompletedScope::PendingOnly)
            .await?;
        log::info!(
            "migrate_config_sqlite: marked {} migrations as completed ({} newly marked, {} failed skipped, {} in-progress skipped)",
            summary.total,
            summary.newly_marked,
            summary.failed_skipped,
            summary.in_progress_skipped
        );
    } else {
        runner.run(db).await?;
    }
    log::debug!("migrate_config_sqlite: finished running sqlite migrations");

    Ok(())
}

/// Run configuration migrations for both `PostgreSQL` and `SQLite` databases
///
/// This function attempts to run configuration migrations for both database types
/// if their respective features are enabled. `PostgreSQL` failures are logged but
/// don't prevent `SQLite` migrations from running.
///
/// # Errors
///
/// * `MigrateError::Database` - If database connection or query fails
/// * `MigrateError::Schema` - If migration execution fails
///
/// # Examples
///
/// ```rust,no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use moosicbox_schema::migrate_config;
///
/// let db = switchy_database_connection::init_sqlite_sqlx(None).await?;
/// migrate_config(&*db).await?;
/// # Ok(())
/// # }
/// ```
#[cfg(any(feature = "postgres", feature = "sqlite"))]
pub async fn migrate_config(db: &dyn switchy_database::Database) -> Result<(), MigrateError> {
    #[cfg(feature = "postgres")]
    {
        if let Err(e) = migrate_config_postgres(db).await {
            log::warn!("migrate_config: postgres migrations failed, continuing: {e:?}");
        }
    }

    #[cfg(feature = "sqlite")]
    {
        migrate_config_sqlite(db).await?;
    }

    Ok(())
}

/// Run `PostgreSQL` library migrations only
///
/// # Errors
///
/// * `MigrateError::Database` - If database connection or query fails
/// * `MigrateError::Schema` - If migration execution fails
#[cfg(feature = "postgres")]
pub async fn migrate_library_postgres(
    db: &dyn switchy_database::Database,
) -> Result<(), MigrateError> {
    migrate_library_postgres_until(db, None).await
}

/// Run `PostgreSQL` library migrations only until a specific migration
///
/// # Errors
///
/// * `MigrateError::Database` - If database connection or query fails
/// * `MigrateError::Schema` - If migration execution fails
///
/// # Examples
///
/// ```rust,ignore
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use moosicbox_schema::migrate_library_postgres_until;
///
/// let db = switchy_database_connection::init_postgres_sqlx(
///     "postgres://user:pass@localhost/test",
/// )
/// .await?;
/// migrate_library_postgres_until(
///     &*db,
///     Some("2024-09-21-130720_set_journal_mode_to_wal"),
/// )
/// .await?;
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "postgres")]
pub async fn migrate_library_postgres_until(
    db: &dyn switchy_database::Database,
    migration_name: Option<&str>,
) -> Result<(), MigrateError> {
    log::debug!("migrate_library_postgres: running postgres migrations");
    let source = postgres_library_migrations();
    let runner = migration_runner(source);

    if should_drop_migrations_table() {
        log::info!("migrate_library_postgres_until: dropping postgres migration table");
        runner.drop_tracking_table(db).await?;
    }

    if should_skip_migrations() {
        log::info!(
            "migrate_library_postgres: populating postgres migration table without execution due to MOOSICBOX_SKIP_MIGRATION_EXECUTION"
        );
        let summary = runner
            .mark_all_migrations_completed(db, switchy_schema::MarkCompletedScope::PendingOnly)
            .await?;
        log::info!(
            "migrate_library_postgres: marked {} migrations as completed ({} newly marked, {} failed skipped, {} in-progress skipped)",
            summary.total,
            summary.newly_marked,
            summary.failed_skipped,
            summary.in_progress_skipped
        );
    } else {
        let runner = if let Some(migration_name) = migration_name {
            runner.with_strategy(switchy_schema::runner::ExecutionStrategy::UpTo(
                migration_name.to_string(),
            ))
        } else {
            runner.with_strategy(switchy_schema::runner::ExecutionStrategy::All)
        };
        runner.run(db).await?;
    }
    log::debug!("migrate_library_postgres: finished running postgres migrations");

    Ok(())
}

/// Run `SQLite` library migrations only
///
/// # Errors
///
/// * `MigrateError::Database` - If database connection or query fails
/// * `MigrateError::Schema` - If migration execution fails
#[cfg(feature = "sqlite")]
pub async fn migrate_library_sqlite(
    db: &dyn switchy_database::Database,
) -> Result<(), MigrateError> {
    migrate_library_sqlite_until(db, None).await
}

/// Run `SQLite` library migrations only until a specific migration
///
/// # Errors
///
/// * `MigrateError::Database` - If database connection or query fails
/// * `MigrateError::Schema` - If migration execution fails
///
/// # Examples
///
/// ```rust,no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use moosicbox_schema::migrate_library_sqlite_until;
///
/// let db = switchy_database_connection::init_sqlite_sqlx(None).await?;
/// migrate_library_sqlite_until(
///     &*db,
///     Some("2024-09-21-130720_set_journal_mode_to_wal"),
/// )
/// .await?;
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "sqlite")]
pub async fn migrate_library_sqlite_until(
    db: &dyn switchy_database::Database,
    migration_name: Option<&str>,
) -> Result<(), MigrateError> {
    log::debug!("migrate_library_sqlite: running sqlite migrations");
    let source = sqlite_library_migrations();
    let runner = migration_runner(source);

    if should_drop_migrations_table() {
        log::info!("migrate_library_sqlite_until: dropping sqlite migration table");
        runner.drop_tracking_table(db).await?;
    }

    if should_skip_migrations() {
        log::info!(
            "migrate_library_sqlite: populating sqlite migration table without execution due to MOOSICBOX_SKIP_MIGRATION_EXECUTION"
        );
        let summary = runner
            .mark_all_migrations_completed(db, switchy_schema::MarkCompletedScope::PendingOnly)
            .await?;
        log::info!(
            "migrate_library_sqlite: marked {} migrations as completed ({} newly marked, {} failed skipped, {} in-progress skipped)",
            summary.total,
            summary.newly_marked,
            summary.failed_skipped,
            summary.in_progress_skipped
        );
    } else {
        let runner = if let Some(migration_name) = migration_name {
            runner.with_strategy(switchy_schema::runner::ExecutionStrategy::UpTo(
                migration_name.to_string(),
            ))
        } else {
            runner.with_strategy(switchy_schema::runner::ExecutionStrategy::All)
        };
        runner.run(db).await?;
    }
    log::debug!("migrate_library_sqlite: finished running sqlite migrations");

    Ok(())
}

/// Run library migrations for both `PostgreSQL` and `SQLite` databases
///
/// This function attempts to run all library migrations for both database types
/// if their respective features are enabled. `PostgreSQL` failures are logged but
/// don't prevent `SQLite` migrations from running.
///
/// # Errors
///
/// * `MigrateError::Database` - If database connection or query fails
/// * `MigrateError::Schema` - If migration execution fails
///
/// # Examples
///
/// ```rust,no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use moosicbox_schema::migrate_library;
///
/// let db = switchy_database_connection::init_sqlite_sqlx(None).await?;
/// migrate_library(&*db).await?;
/// # Ok(())
/// # }
/// ```
#[cfg(any(feature = "postgres", feature = "sqlite"))]
pub async fn migrate_library(db: &dyn switchy_database::Database) -> Result<(), MigrateError> {
    migrate_library_until(db, None).await
}

/// Run library migrations up to a specific migration for both `PostgreSQL` and `SQLite`
///
/// This function attempts to run library migrations up to the specified migration name
/// for both database types if their respective features are enabled. If `migration_name`
/// is `None`, all migrations are run. `PostgreSQL` failures are logged but don't prevent
/// `SQLite` migrations from running.
///
/// # Errors
///
/// * `MigrateError::Database` - If database connection or query fails
/// * `MigrateError::Schema` - If migration execution fails
///
/// # Examples
///
/// ```rust,no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use moosicbox_schema::migrate_library_until;
///
/// let db = switchy_database_connection::init_sqlite_sqlx(None).await?;
/// migrate_library_until(&*db, Some("2024-09-21-130720_set_journal_mode_to_wal")).await?;
/// # Ok(())
/// # }
/// ```
#[cfg(any(feature = "postgres", feature = "sqlite"))]
pub async fn migrate_library_until(
    db: &dyn switchy_database::Database,
    migration_name: Option<&str>,
) -> Result<(), MigrateError> {
    #[cfg(feature = "postgres")]
    {
        if let Err(e) = migrate_library_postgres_until(db, migration_name).await {
            log::warn!("migrate_library: postgres migrations failed, continuing: {e:?}");
        }
    }

    #[cfg(feature = "sqlite")]
    {
        migrate_library_sqlite_until(db, migration_name).await?;
    }

    Ok(())
}

/// Whether [`migrate_library`] is going to merge rows of the library `db`: local
/// tracks that share a file, or sizes of a track in one format. That can't be undone.
///
/// # Errors
///
/// * If there was a database error
#[cfg(any(feature = "postgres", feature = "sqlite"))]
pub async fn has_duplicates_to_merge(
    db: &dyn switchy_database::Database,
) -> Result<bool, DatabaseError> {
    use switchy_database::{
        DatabaseValue,
        query::{FilterableQuery as _, SortDirection, count_all, identifier},
    };

    // The migration that merges them adds this column
    if !db.table_exists("tracks").await? || db.column_exists("tracks", "file_modified").await? {
        return Ok(false);
    }

    for (table, columns) in [
        ("tracks", ["file", "source"]),
        ("track_sizes", ["track_id", "format"]),
    ] {
        if !db.table_exists(table).await? {
            continue;
        }
        let mut rows = db
            .select(table)
            .project_as(count_all(), "count")
            .where_not_eq(columns[0], DatabaseValue::Null)
            .group_by(identifier(columns[0]))
            .sort("count", SortDirection::Desc);
        // An older library can be without it, and has the same one everywhere then
        if db.column_exists(table, columns[1]).await? {
            rows = rows.group_by(identifier(columns[1]));
        }
        if rows
            .execute_first(db)
            .await?
            .and_then(|row| row.get("count")?.as_i64())
            .is_some_and(|count| count > 1)
        {
            return Ok(true);
        }
    }

    Ok(false)
}

#[cfg(feature = "postgres")]
use moosicbox_schema_migrations::{postgres_config_migrations, postgres_library_migrations};
#[cfg(feature = "sqlite")]
use moosicbox_schema_migrations::{sqlite_config_migrations, sqlite_library_migrations};

// Test-only migration collection functions for use with MigrationTestBuilder

/// Get `SQLite` library migrations for testing
///
/// This function extracts the migrations from the internal migration source
/// and returns them as a Vec for use with test utilities like `MigrationTestBuilder`.
///
/// # Errors
///
/// * `MigrateError::Schema` - If the migration source fails to provide migrations
///
/// # Examples
///
/// ```rust,no_run
/// use moosicbox_schema::get_sqlite_library_migrations;
/// use switchy_schema_test_utils::MigrationTestBuilder;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let migrations = get_sqlite_library_migrations().await?;
///
/// let db = switchy_database_connection::init_sqlite_sqlx(None).await?;
///
/// // Use with MigrationTestBuilder
/// MigrationTestBuilder::new(migrations)
///     .with_table_name("__moosicbox_schema_migrations")
///     .run(&*db)
///     .await?;
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "sqlite")]
pub async fn get_sqlite_library_migrations() -> Result<
    Vec<std::sync::Arc<dyn switchy_schema::migration::Migration<'static> + 'static>>,
    MigrateError,
> {
    use switchy_schema::migration::MigrationSource;

    let source = sqlite_library_migrations();
    Ok(source.migrations().await?)
}

/// Get `SQLite` config migrations for testing
///
/// This function extracts the migrations from the internal migration source
/// and returns them as a Vec for use with test utilities like `MigrationTestBuilder`.
///
/// # Errors
///
/// * `MigrateError::Schema` - If the migration source fails to provide migrations
///
/// # Examples
///
/// ```rust,no_run
/// use moosicbox_schema::get_sqlite_config_migrations;
/// use switchy_schema_test_utils::MigrationTestBuilder;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let migrations = get_sqlite_config_migrations().await?;
///
/// let db = switchy_database_connection::init_sqlite_sqlx(None).await?;
///
/// // Use with MigrationTestBuilder
/// MigrationTestBuilder::new(migrations)
///     .with_table_name("__moosicbox_schema_migrations")
///     .run(&*db)
///     .await?;
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "sqlite")]
pub async fn get_sqlite_config_migrations() -> Result<
    Vec<std::sync::Arc<dyn switchy_schema::migration::Migration<'static> + 'static>>,
    MigrateError,
> {
    use switchy_schema::migration::MigrationSource;

    let source = sqlite_config_migrations();
    Ok(source.migrations().await?)
}

/// Get `PostgreSQL` library migrations for testing
///
/// This function extracts the migrations from the internal migration source
/// and returns them as a Vec for use with test utilities like `MigrationTestBuilder`.
///
/// # Errors
///
/// * `MigrateError::Schema` - If the migration source fails to provide migrations
///
/// # Examples
///
/// ```rust,ignore
/// use moosicbox_schema::get_postgres_library_migrations;
/// use switchy_schema_test_utils::MigrationTestBuilder;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let migrations = get_postgres_library_migrations().await?;
///
/// let db = switchy_database_connection::init_postgres_sqlx(
///     "postgres://user:pass@localhost/test"
/// ).await?;
///
/// // Use with MigrationTestBuilder
/// MigrationTestBuilder::new(migrations)
///     .with_table_name("__moosicbox_schema_migrations")
///     .run(&*db)
///     .await?;
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "postgres")]
pub async fn get_postgres_library_migrations() -> Result<
    Vec<std::sync::Arc<dyn switchy_schema::migration::Migration<'static> + 'static>>,
    MigrateError,
> {
    use switchy_schema::migration::MigrationSource;

    let source = postgres_library_migrations();
    Ok(source.migrations().await?)
}

/// Get `PostgreSQL` config migrations for testing
///
/// This function extracts the migrations from the internal migration source
/// and returns them as a Vec for use with test utilities like `MigrationTestBuilder`.
///
/// # Errors
///
/// * `MigrateError::Schema` - If the migration source fails to provide migrations
///
/// # Examples
///
/// ```rust,ignore
/// use moosicbox_schema::get_postgres_config_migrations;
/// use switchy_schema_test_utils::MigrationTestBuilder;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let migrations = get_postgres_config_migrations().await?;
///
/// let db = switchy_database_connection::init_postgres_sqlx(
///     "postgres://user:pass@localhost/test"
/// ).await?;
///
/// // Use with MigrationTestBuilder
/// MigrationTestBuilder::new(migrations)
///     .with_table_name("__moosicbox_schema_migrations")
///     .run(&*db)
///     .await?;
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "postgres")]
pub async fn get_postgres_config_migrations() -> Result<
    Vec<std::sync::Arc<dyn switchy_schema::migration::Migration<'static> + 'static>>,
    MigrateError,
> {
    use switchy_schema::migration::MigrationSource;

    let source = postgres_config_migrations();
    Ok(source.migrations().await?)
}

#[cfg(test)]
mod tests {
    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    use super::*;

    #[cfg(any(feature = "postgres", feature = "sqlite"))]
    mod env_var_tests {
        use super::*;
        use serial_test::serial;
        use switchy_env::simulator::{remove_var, set_var};

        #[cfg(feature = "sqlite")]
        #[switchy_async::test]
        #[serial]
        async fn skipped_migrations_populate_tracking_table()
        -> Result<(), switchy_schema_test_utils::TestError> {
            use switchy_database::query::FilterableQuery as _;

            use switchy_schema_test_utils::create_empty_in_memory;

            let db = create_empty_in_memory().await?;

            // Set the environment variable to skip migration execution
            switchy_env::simulator::set_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION", "1");

            // Call the actual moosicbox_schema migration functions
            // These should complete successfully but not actually run migrations
            // They should instead populate the migration table with all migrations marked as completed
            let result = crate::migrate_library(&*db).await;

            // Clean up environment variable
            switchy_env::simulator::remove_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION");

            // Migration should succeed (not error) even though it was skipped
            assert!(
                result.is_ok(),
                "Migration should succeed when skipped via env var"
            );

            // Verify migration tracking table WAS created (even though migrations were skipped)
            let tables = db
                .select("sqlite_master")
                .columns(&["name"])
                .where_eq("type", "table")
                .where_eq("name", "__moosicbox_schema_migrations")
                .execute(&*db)
                .await?;

            // Migration table should exist since we now populate it even when skipping
            assert!(
                !tables.is_empty(),
                "Migration table should exist when migrations are skipped"
            );

            // Verify that migrations were recorded in the table
            let migration_records = db
                .select("__moosicbox_schema_migrations")
                .columns(&["id", "status"])
                .execute(&*db)
                .await?;

            // Should have migration records
            assert!(
                !migration_records.is_empty(),
                "Migration records should exist when skipped via env var"
            );

            // All migrations should be marked as completed
            for record in &migration_records {
                if let Some(status_value) = record.get("status") {
                    let status = status_value.as_str();
                    assert_eq!(
                        status,
                        Some("completed"),
                        "All migrations should be marked as completed when skipped"
                    );
                } else {
                    panic!("Migration record missing status field");
                }
            }

            Ok(())
        }

        #[test_log::test]
        #[serial]
        fn test_should_skip_migrations_returns_true_when_set_to_one() {
            set_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION", "1");
            assert!(should_skip_migrations());
            remove_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION");
        }

        #[test_log::test]
        #[serial]
        fn test_should_skip_migrations_returns_false_when_set_to_zero() {
            set_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION", "0");
            assert!(!should_skip_migrations());
            remove_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION");
        }

        #[test_log::test]
        #[serial]
        fn test_should_skip_migrations_returns_false_when_not_set() {
            remove_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION");
            assert!(!should_skip_migrations());
        }

        #[test_log::test]
        #[serial]
        fn test_should_skip_migrations_returns_false_for_other_values() {
            // "true" should return false (only "1" is accepted)
            set_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION", "true");
            assert!(!should_skip_migrations());

            // "yes" should return false
            set_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION", "yes");
            assert!(!should_skip_migrations());

            // empty string should return false
            set_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION", "");
            assert!(!should_skip_migrations());

            remove_var("MOOSICBOX_SKIP_MIGRATION_EXECUTION");
        }

        #[test_log::test]
        #[serial]
        fn test_should_drop_migrations_table_returns_true_when_set_to_one() {
            set_var("MOOSICBOX_DROP_MIGRATIONS_TABLE", "1");
            assert!(should_drop_migrations_table());
            remove_var("MOOSICBOX_DROP_MIGRATIONS_TABLE");
        }

        #[test_log::test]
        #[serial]
        fn test_should_drop_migrations_table_returns_false_when_set_to_zero() {
            set_var("MOOSICBOX_DROP_MIGRATIONS_TABLE", "0");
            assert!(!should_drop_migrations_table());
            remove_var("MOOSICBOX_DROP_MIGRATIONS_TABLE");
        }

        #[test_log::test]
        #[serial]
        fn test_should_drop_migrations_table_returns_false_when_not_set() {
            remove_var("MOOSICBOX_DROP_MIGRATIONS_TABLE");
            assert!(!should_drop_migrations_table());
        }

        #[test_log::test]
        #[serial]
        fn test_should_drop_migrations_table_returns_false_for_other_values() {
            // "true" should return false (only "1" is accepted)
            set_var("MOOSICBOX_DROP_MIGRATIONS_TABLE", "true");
            assert!(!should_drop_migrations_table());

            // "yes" should return false
            set_var("MOOSICBOX_DROP_MIGRATIONS_TABLE", "yes");
            assert!(!should_drop_migrations_table());

            // empty string should return false
            set_var("MOOSICBOX_DROP_MIGRATIONS_TABLE", "");
            assert!(!should_drop_migrations_table());

            remove_var("MOOSICBOX_DROP_MIGRATIONS_TABLE");
        }
    }

    #[cfg(feature = "sqlite")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_get_sqlite_library_migrations_returns_migrations() {
        let migrations = get_sqlite_library_migrations().await.unwrap();
        // Should have at least some migrations
        assert!(
            !migrations.is_empty(),
            "Expected SQLite library migrations to be non-empty"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_get_sqlite_config_migrations_returns_migrations() {
        let migrations = get_sqlite_config_migrations().await.unwrap();
        // Should have at least some migrations
        assert!(
            !migrations.is_empty(),
            "Expected SQLite config migrations to be non-empty"
        );
    }

    #[cfg(feature = "postgres")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_get_postgres_library_migrations_returns_migrations() {
        let migrations = get_postgres_library_migrations().await.unwrap();
        // Should have at least some migrations
        assert!(
            !migrations.is_empty(),
            "Expected PostgreSQL library migrations to be non-empty"
        );
    }

    #[cfg(feature = "postgres")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_get_postgres_config_migrations_returns_migrations() {
        let migrations = get_postgres_config_migrations().await.unwrap();
        // Should have at least some migrations
        assert!(
            !migrations.is_empty(),
            "Expected PostgreSQL config migrations to be non-empty"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_migrate_library_until_with_specific_migration() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();

        // Run migrations up to a specific migration
        let result =
            migrate_library_sqlite_until(&*db, Some("2024-09-21-130720_set_journal_mode_to_wal"))
                .await;

        assert!(
            result.is_ok(),
            "Migration until specific migration should succeed"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_migrate_library_sqlite_until_with_none_runs_all() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();

        // Passing None should run all migrations
        let result = migrate_library_sqlite_until(&*db, None).await;

        assert!(
            result.is_ok(),
            "Migration with None should run all migrations successfully"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_sqlite_library_migrations_are_sorted_by_timestamp() {
        let migrations = get_sqlite_library_migrations().await.unwrap();

        // Collect migration IDs
        let ids: Vec<_> = migrations.iter().map(|m| m.id().to_string()).collect();

        // Verify migrations are sorted by ID (which includes timestamp prefix)
        let mut sorted_ids = ids.clone();
        sorted_ids.sort();

        assert_eq!(
            ids, sorted_ids,
            "Migrations should be sorted by ID (timestamp order)"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_sqlite_config_migrations_are_sorted_by_timestamp() {
        let migrations = get_sqlite_config_migrations().await.unwrap();

        // Collect migration IDs
        let ids: Vec<_> = migrations.iter().map(|m| m.id().to_string()).collect();

        // Verify migrations are sorted by ID (which includes timestamp prefix)
        let mut sorted_ids = ids.clone();
        sorted_ids.sort();

        assert_eq!(
            ids, sorted_ids,
            "Migrations should be sorted by ID (timestamp order)"
        );
    }

    #[cfg(feature = "postgres")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_postgres_library_migrations_are_sorted_by_timestamp() {
        let migrations = get_postgres_library_migrations().await.unwrap();

        // Collect migration IDs
        let ids: Vec<_> = migrations.iter().map(|m| m.id().to_string()).collect();

        // Verify migrations are sorted by ID (which includes timestamp prefix)
        let mut sorted_ids = ids.clone();
        sorted_ids.sort();

        assert_eq!(
            ids, sorted_ids,
            "Migrations should be sorted by ID (timestamp order)"
        );
    }

    #[cfg(feature = "postgres")]
    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_postgres_config_migrations_are_sorted_by_timestamp() {
        let migrations = get_postgres_config_migrations().await.unwrap();

        // Collect migration IDs
        let ids: Vec<_> = migrations.iter().map(|m| m.id().to_string()).collect();

        // Verify migrations are sorted by ID (which includes timestamp prefix)
        let mut sorted_ids = ids.clone();
        sorted_ids.sort();

        assert_eq!(
            ids, sorted_ids,
            "Migrations should be sorted by ID (timestamp order)"
        );
    }
}

/// Sessions that say themselves where they play, that only `audio_zone_sessions` says it of, or
/// that say nothing.
#[cfg(any(feature = "sqlite", feature = "postgres"))]
#[cfg(test)]
mod audio_zone_sessions_fixtures {
    use pretty_assertions::assert_eq;
    use switchy_database::{Database, query::FilterableQuery as _, query::SortDirection};

    pub const PREVIOUS_MIGRATION: &str = "2026-12-26-190000_create_scan_issues";

    pub async fn seed(db: &dyn Database) {
        db.exec_raw(
            "
            INSERT INTO session_playlists (id) VALUES (1), (2), (3), (4), (5);
            INSERT INTO sessions
                (id, session_playlist_id, name, playback_target, audio_zone_id, output_id)
            VALUES
                (1, 1, 'created in zone 1', NULL, 1, NULL),
                (2, 2, 'moved from zone 1 to 2', 'AUDIO_ZONE', 2, NULL),
                (3, 3, 'moved from zone 1 to an output', 'CONNECTION_OUTPUT', 1, 'phone'),
                (4, 4, 'in zone 3 by the table only', NULL, NULL, NULL),
                (5, 5, 'nowhere', NULL, NULL, NULL);
            INSERT INTO audio_zone_sessions (audio_zone_id, session_id)
                VALUES (1, 1), (1, 2), (1, 3), (3, 4);
            ",
        )
        .await
        .unwrap();
    }

    pub async fn check(db: &dyn Database) {
        assert!(!db.table_exists("audio_zone_sessions").await.unwrap());
        let sessions = db
            .select("sessions")
            .columns(&["id", "playback_target", "audio_zone_id"])
            .sort("id", SortDirection::Asc)
            .execute(db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.get("playback_target")
                        .and_then(|x| x.as_str().map(ToString::to_string)),
                    row.get("audio_zone_id").and_then(|x| x.as_u64()),
                )
            })
            .collect::<Vec<_>>();
        let zone = |id| (Some("AUDIO_ZONE".to_string()), Some(id));
        assert_eq!(
            sessions,
            [
                zone(1),
                zone(2),
                (Some("CONNECTION_OUTPUT".to_string()), None),
                zone(3),
                (None, None),
            ]
        );
    }

    /// Rolled back, the table has the zones the sessions are in.
    pub async fn check_rolled_back(db: &dyn Database) {
        let zone = db
            .select("audio_zone_sessions")
            .where_eq("session_id", 2)
            .execute(db)
            .await
            .unwrap();
        assert_eq!(zone.len(), 1);
        assert_eq!(zone[0].get("audio_zone_id").unwrap().as_u64(), Some(2));
    }
}

/// Download task rows for the download task quality migration's tests, on sqlite and
/// `PostgreSQL` alike.
#[cfg(all(test, any(feature = "sqlite", feature = "postgres")))]
mod download_task_fixtures {
    use switchy_database::Database;

    /// The `(quality, file_path)` of every download task, sorted.
    pub async fn download_task_qualities(db: &dyn Database) -> Vec<(String, String)> {
        let mut rows = db
            .select("download_tasks")
            .columns(&["quality", "file_path"])
            .execute(db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.get("quality").unwrap().as_str().unwrap().to_string(),
                    row.get("file_path").unwrap().as_str().unwrap().to_string(),
                )
            })
            .collect::<Vec<_>>();
        rows.sort();
        rows
    }

    /// Tasks of every state as the version before
    /// `2026-12-26-180000_add_download_files` left them, some of the same file.
    pub const UNFINISHED_DOWNLOAD_TASKS: &str = r#"
        INSERT INTO download_tasks (state, type, track_id, source, quality, file_path) VALUES
            ('FINISHED', 'TRACK', '1', '{"source":"API","url":"Tidal"}', 'HIGHEST', '/m/1_Intro.flac'),
            ('ERROR', 'TRACK', '2', '{"source":"API","url":"Tidal"}', 'HIGHEST', '/m/1_Intro.flac'),
            ('PENDING', 'TRACK', '3', '{"source":"API","url":"Tidal"}', 'HIGHEST', '/m/3.flac'),
            ('STARTED', 'TRACK', '4', '{"source":"API","url":"Tidal"}', 'HIGHEST', '/m/4.flac'),
            ('CANCELLED', 'ALBUM_COVER', NULL, '{"source":"API","url":"Tidal"}', NULL, '/m/cover.jpg');
    "#;

    /// Asserts the tasks of [`UNFINISHED_DOWNLOAD_TASKS`] that weren't finished have
    /// failed, with a reason, and that each file is one track's.
    pub async fn check_unfinished_download_tasks(db: &dyn Database) {
        let text = |row: &switchy_database::Row, column: &str| {
            row.get(column)
                .and_then(|value| value.as_str().map(str::to_string))
        };
        let mut tasks = db
            .select("download_tasks")
            .columns(&["id", "state", "error"])
            .execute(db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.get("id").unwrap().as_u64().unwrap(),
                    text(row, "state").unwrap(),
                    text(row, "error").is_some(),
                )
            })
            .collect::<Vec<_>>();
        tasks.sort();
        assert_eq!(
            tasks,
            [
                (1, "FINISHED", false),
                (2, "ERROR", false),
                (3, "ERROR", true),
                (4, "ERROR", true),
                (5, "CANCELLED", false),
            ]
            .map(|(id, state, error)| (id, state.to_string(), error))
        );

        let mut files = db
            .select("download_files")
            .execute(db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                assert_eq!(
                    text(row, "source").as_deref(),
                    Some(r#"{"source":"API","url":"Tidal"}"#)
                );
                (text(row, "path").unwrap(), text(row, "track_id").unwrap())
            })
            .collect::<Vec<_>>();
        files.sort();
        assert_eq!(
            files,
            [
                ("/m/1_intro.flac", "1"),
                ("/m/3.flac", "3"),
                ("/m/4.flac", "4")
            ]
            .map(|(path, id)| (path.to_string(), id.to_string()))
        );
    }

    pub const LEGACY_DOWNLOAD_TASKS: &str = "
        INSERT INTO download_tasks (state, type, track_id, source, quality, file_path) VALUES
            ('FINISHED', 'TRACK', '1', 'Tidal', 'FLAC_HIGHEST_RES', '/m/1.flac'),
            ('FINISHED', 'TRACK', '2', 'Tidal', 'FLAC_HI_RES', '/m/2.flac'),
            ('PENDING', 'TRACK', '3', 'Qobuz', 'FLAC_LOSSLESS', '/m/3.flac'),
            ('PENDING', 'TRACK', '4', 'Qobuz', 'LOW', '/m/4.mp3');
    ";

    pub fn migrated_download_tasks() -> Vec<(String, String)> {
        [
            ("HIGHEST", "/m/1.flac"),
            ("HI_RES", "/m/2.flac"),
            ("LOSSLESS", "/m/3.flac"),
            ("LOW", "/m/4.mp3"),
        ]
        .into_iter()
        .map(|(quality, path)| (quality.to_string(), path.to_string()))
        .collect()
    }

    pub fn legacy_download_tasks() -> Vec<(String, String)> {
        [
            ("FLAC_HIGHEST_RES", "/m/1.flac"),
            ("FLAC_HI_RES", "/m/2.flac"),
            ("FLAC_LOSSLESS", "/m/3.flac"),
            ("LOW", "/m/4.mp3"),
        ]
        .into_iter()
        .map(|(quality, path)| (quality.to_string(), path.to_string()))
        .collect()
    }

    /// Tasks a rollback has to rename: a `STANDARD` task becomes `LOW`, unless that would
    /// duplicate a `LOW` task for the same download, which it then is.
    pub const STANDARD_DOWNLOAD_TASKS: &str = "
        INSERT INTO download_tasks (state, type, track_id, source, quality, file_path) VALUES
            ('PENDING', 'TRACK', '4', 'Qobuz', 'STANDARD', '/m/4.mp3'),
            ('PENDING', 'TRACK', '5', 'Qobuz', 'STANDARD', '/m/5.mp3');
    ";
}

/// Rows for the video library migration's tests, on sqlite and `PostgreSQL` alike: what
/// is written is read back through `moosicbox_video_models`' row conversions, so the
/// tables have the columns they read.
#[cfg(all(test, any(feature = "sqlite", feature = "postgres")))]
mod video_library_fixtures {
    use moosicbox_date_utils::chrono::parse_date_time;
    use moosicbox_json_utils::ToValueType as _;
    use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
    use moosicbox_video_models::{
        Channel, ChannelRef, Thumbnail, Video, VideoPlaylist, VideoSource,
    };
    use pretty_assertions::assert_eq;
    use switchy_database::{
        Database, DatabaseValue,
        query::{FilterableQuery as _, SortDirection},
    };

    pub const MIGRATION: &str = "2026-12-06-140000_create_video_library";
    pub const PREVIOUS_MIGRATION: &str = "2026-12-06-130000_rename_download_task_qualities";
    pub const TABLES: [&str; 4] = [
        "channels",
        "videos",
        "video_playlists",
        "video_playlist_items",
    ];

    pub fn youtube() -> ApiSource {
        ApiSource::register("SchemaVideoYouTube", "YouTube")
    }

    /// Adds a channel, two videos of it, a playlist of both, and their `api_sources`.
    pub async fn seed(db: &dyn Database) {
        let channel: u64 = db
            .insert("channels")
            .value("title", "A Channel")
            .value("handle", "@a")
            .value("thumbnails", r#"[{"url":"c","width":88,"height":88}]"#)
            .value("banner", r#"{"url":"b","width":2560,"height":424}"#)
            .value("subscriber_count", 7_i64)
            .value("source", "API:SchemaVideoYouTube")
            .value(
                "api_sources",
                r#"[{"source":"SchemaVideoYouTube","id":"UC1"}]"#,
            )
            .execute(db)
            .await
            .unwrap()
            .id()
            .and_then(|x| x.as_u64())
            .unwrap();
        let mut videos = vec![];
        for (title, live) in [("First", 0_i64), ("Second", 1)] {
            videos.push(
                db.insert("videos")
                    .value("title", title)
                    .value("duration", 212.5)
                    .value("channel_id", channel)
                    .value("channel_title", "A Channel")
                    .value(
                        "published_at",
                        DatabaseValue::DateTime(parse_date_time("2009-10-25T06:57:33").unwrap()),
                    )
                    .value("view_count", 99_i64)
                    .value("is_live", live)
                    .value("source", "API:SchemaVideoYouTube")
                    .execute(db)
                    .await
                    .unwrap()
                    .id()
                    .and_then(|x| x.as_u64())
                    .unwrap(),
            );
        }
        let playlist: u64 = db
            .insert("video_playlists")
            .value("title", "A Playlist")
            .value("owner_channel_id", channel)
            .value("owner_channel_title", "A Channel")
            .value("item_count", 2_i64)
            .value("source", "API:SchemaVideoYouTube")
            .execute(db)
            .await
            .unwrap()
            .id()
            .and_then(|x| x.as_u64())
            .unwrap();
        for (position, video) in videos.iter().rev().enumerate() {
            db.insert("video_playlist_items")
                .value("playlist_id", playlist)
                .value("video_id", *video)
                .value("position", position as u64)
                .execute(db)
                .await
                .unwrap();
        }
        for (entity_type, entity_id, source_id) in [
            ("channels", channel, "UC1"),
            ("videos", videos[0], "v1"),
            ("videos", videos[1], "v2"),
            ("video_playlists", playlist, "PL1"),
            ("tracks", 1, "t1"),
        ] {
            db.insert("api_sources")
                .value("entity_type", entity_type)
                .value("entity_id", entity_id)
                .value("source", "SchemaVideoYouTube")
                .value("source_id", source_id)
                .execute(db)
                .await
                .unwrap();
        }
    }

    /// Checks the seeded rows read back as the video models.
    pub async fn check(db: &dyn Database) {
        let source = youtube();
        let rows = |table: &'static str| async move {
            db.select(table)
                .sort("id", SortDirection::Asc)
                .execute(db)
                .await
                .unwrap()
        };

        let channels = rows("channels").await;
        let channel: Channel = (&channels[0]).to_value_type().unwrap();
        let channel_id = channel.id.clone();
        assert_eq!(
            channel,
            Channel {
                id: channel_id.clone(),
                title: "A Channel".into(),
                handle: Some("@a".into()),
                description: None,
                thumbnails: vec![Thumbnail::new("c").with_size(88, 88)],
                banner: Some(Thumbnail::new("b").with_size(2560, 424)),
                subscriber_count: Some(7),
                source: VideoSource::Api(source.clone()),
                api_source: ApiSource::library(),
                sources: ApiSources::default()
                    .with_source(source.clone(), Id::String("UC1".into())),
                video_count: None,
            }
        );

        let videos = rows("videos")
            .await
            .iter()
            .map(moosicbox_json_utils::ToValueType::to_value_type)
            .collect::<Result<Vec<Video>, _>>()
            .unwrap();
        assert_eq!(videos.len(), 2);
        assert_eq!(
            videos[0],
            Video {
                id: videos[0].id.clone(),
                title: "First".into(),
                duration: 212.5,
                channel: Some(ChannelRef::new(channel_id.clone(), "A Channel")),
                published_at: Some(parse_date_time("2009-10-25T06:57:33").unwrap()),
                description: None,
                thumbnails: vec![],
                view_count: Some(99),
                is_live: false,
                source: VideoSource::Api(source.clone()),
                api_source: ApiSource::library(),
                sources: ApiSources::default(),
                ..Video::default()
            }
        );
        assert!(videos[1].is_live);

        let playlist: VideoPlaylist = (&rows("video_playlists").await[0]).to_value_type().unwrap();
        assert_eq!(playlist.title, "A Playlist");
        assert_eq!(
            playlist.owner,
            Some(ChannelRef::new(channel_id, "A Channel"))
        );
        assert_eq!(playlist.item_count, Some(2));
        assert_eq!(playlist.source, VideoSource::Api(source));

        let items = db
            .select("video_playlist_items")
            .columns(&["video_id"])
            .sort("position", SortDirection::Asc)
            .execute(db)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get("video_id").unwrap().as_u64().unwrap())
            .collect::<Vec<_>>();
        let video_ids = videos
            .iter()
            .map(|x| match x.id {
                Id::Number(id) => id,
                Id::String(_) => panic!("library ids are numbers"),
            })
            .rev()
            .collect::<Vec<_>>();
        assert_eq!(items, video_ids);
    }

    /// The `(entity_type, source_id)` of every `api_sources` row, sorted.
    pub async fn api_source_rows(db: &dyn Database) -> Vec<(String, String)> {
        let mut rows = db
            .select("api_sources")
            .columns(&["entity_type", "source_id"])
            .execute(db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.get("entity_type")
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_string(),
                    row.get("source_id").unwrap().as_str().unwrap().to_string(),
                )
            })
            .collect::<Vec<_>>();
        rows.sort();
        rows
    }

    /// A playlist can't hold two videos at one position.
    pub async fn check_positions_are_unique(db: &dyn Database) {
        let result = db
            .insert("video_playlist_items")
            .value("playlist_id", 999_u64)
            .value("video_id", 1_u64)
            .value("position", 0_u64)
            .execute(db)
            .await;
        assert!(result.is_ok());
        let duplicate = db
            .insert("video_playlist_items")
            .value("playlist_id", 999_u64)
            .value("video_id", 2_u64)
            .value("position", 0_u64)
            .execute(db)
            .await;
        assert!(duplicate.is_err(), "{duplicate:?}");
        db.delete("video_playlist_items")
            .where_eq("playlist_id", 999_u64)
            .execute(db)
            .await
            .unwrap();
    }
}

/// The Phase 0 legacy rows (`packages/media/models/tests/fixtures/db`) for the media items
/// migration's tests, on sqlite and `PostgreSQL` alike: queues, playlists, likes, and play
/// history stored as untagged `ApiTrack` JSON become tagged `ApiMediaItem` rows.
#[cfg(all(test, any(feature = "sqlite", feature = "postgres")))]
mod media_items_fixtures {
    use moosicbox_media_models::{ApiMediaItem, MediaRef};
    use moosicbox_music_models::{ApiSource, api::ApiTrack};
    use pretty_assertions::assert_eq;
    use serde_json::{Map, Value, json};
    use switchy_database::{Database, DatabaseValue, query::SortDirection};

    pub const MIGRATION: &str = "2026-12-06-150000_store_media_items";
    pub const QUALITY_MIGRATION: &str = "2026-12-06-150100_add_media_quality_to_sessions";
    pub const PREVIOUS_MIGRATION: &str = "2026-12-06-140000_create_video_library";

    /// The legacy tables, their fixture files, and the tables they become.
    pub const TABLES: [(&str, &str); 4] = [
        ("session_playlist_tracks", "session_playlist_items"),
        ("playlist_tracks", "playlist_items"),
        ("liked_tracks", "liked_items"),
        ("play_history", "play_history"),
    ];

    pub const LEGACY_SHUFFLE: &str = r#"{"type":"ON","unshuffled":[{"trackId":17,"apiSource":"Library"},{"trackId":251380837,"apiSource":"Tidal"},{"trackId":"x1","apiSource":"Qobuz"}]}"#;
    pub const SHUFFLE: &str = r#"{"type":"ON","unshuffled":[{"kind":"TRACK","id":17,"origin":"LOCAL"},{"kind":"TRACK","id":251380837,"origin":"API:Tidal"},{"kind":"TRACK","id":"x1","origin":"API:Qobuz"}]}"#;

    /// The sources the fixtures' tracks are from: an `ApiSource` must be registered to be
    /// read.
    pub fn register_sources() {
        let _ = ApiSource::library();
        ApiSource::register("Tidal", "Tidal");
        ApiSource::register("Qobuz", "Qobuz");
    }

    /// The fixture's rows: `{column: value}` objects.
    pub fn fixture(table: &str) -> Vec<Map<String, Value>> {
        let path = format!(
            "{}/../media/models/tests/fixtures/db/{table}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(fixture["table"], table);
        fixture["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row.as_object().unwrap().clone())
            .collect()
    }

    fn literal(value: &Value) -> String {
        match value {
            Value::Null => "NULL".to_string(),
            Value::Number(number) => number.to_string(),
            Value::String(string) => format!("'{}'", string.replace('\'', "''")),
            other => panic!("unexpected fixture value {other}"),
        }
    }

    async fn insert_rows(db: &dyn Database, table: &str, rows: &[Map<String, Value>]) {
        for row in rows {
            let columns = row.keys().cloned().collect::<Vec<_>>().join(", ");
            let values = row.values().map(literal).collect::<Vec<_>>().join(", ");
            db.exec_raw(&format!(
                "INSERT INTO {table} ({columns}) VALUES ({values})"
            ))
            .await
            .unwrap();
        }
    }

    /// Writes the legacy rows (with the legacy `NULL`-`data` queue row), a session
    /// shuffling three tracks, and its schedules, as they were before the migration.
    pub async fn seed(db: &dyn Database) {
        db.exec_raw("INSERT INTO session_playlists (id) VALUES (1), (2)")
            .await
            .unwrap();
        db.exec_raw(&format!(
            "INSERT INTO sessions (id, session_playlist_id, name, shuffle) VALUES
                (1, 1, 'Legacy', '{LEGACY_SHUFFLE}'),
                (2, 2, 'Unshuffled', NULL)"
        ))
        .await
        .unwrap();
        db.exec_raw(
            "INSERT INTO session_schedules (session_id, action, run_at, track) VALUES
                (1, 'STOP', NULL, 'Library:17'),
                (2, 'STOP', NULL, 'Tidal:251380837'),
                (1, 'START', 1800000000000, NULL)",
        )
        .await
        .unwrap();
        insert_rows(db, "playlists", &fixture("playlists")).await;
        for (legacy, _) in TABLES {
            insert_rows(db, legacy, &fixture(legacy)).await;
        }
    }

    fn json_value(value: &DatabaseValue) -> Value {
        value
            .as_str()
            .map(|string| json!(string))
            .or_else(|| {
                value
                    .as_datetime()
                    .map(|datetime| json!(datetime.format("%Y-%m-%dT%H:%M:%S%.3f").to_string()))
            })
            .or_else(|| value.as_i64().map(|integer| json!(integer)))
            .or_else(|| value.as_f64().map(|real| json!(real)))
            .unwrap_or(Value::Null)
    }

    /// `columns` of every row of `table`, by id.
    pub async fn rows(db: &dyn Database, table: &str, columns: &[&str]) -> Vec<Map<String, Value>> {
        db.select(table)
            .columns(columns)
            .sort("id", SortDirection::Asc)
            .execute(db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                columns
                    .iter()
                    .map(|column| ((*column).to_string(), json_value(&row.get(column).unwrap())))
                    .collect()
            })
            .collect()
    }

    /// What a legacy row becomes: the same row with `media_type` `TRACK`, `track_id` as
    /// `media_id`, `type` as `api_source`, and `data` tagged.
    fn migrated(legacy: &Map<String, Value>) -> Map<String, Value> {
        legacy
            .iter()
            .map(|(column, value)| match column.as_str() {
                "track_id" => ("media_id".to_string(), value.clone()),
                "type" => ("api_source".to_string(), value.clone()),
                "data" => (
                    "data".to_string(),
                    json!(format!(
                        r#"{{"type":"TRACK",{}"#,
                        &value.as_str().unwrap()[1..]
                    )),
                ),
                _ => (column.clone(), value.clone()),
            })
            .chain([("media_type".to_string(), json!("TRACK"))])
            .collect()
    }

    fn columns(row: &Map<String, Value>) -> Vec<&str> {
        row.keys().map(String::as_str).collect()
    }

    /// Every legacy row is in its new table, tagged and with its columns renamed, except
    /// the queue row without `data`. Each item reads back as the track it was.
    pub async fn check(db: &dyn Database, with_timestamps: bool) {
        for (legacy, table) in TABLES {
            assert!(
                !db.table_exists(legacy).await.unwrap() || legacy == table,
                "{legacy}"
            );
            let mut expected = fixture(legacy)
                .iter()
                .filter(|row| !row["data"].is_null())
                .map(migrated)
                .collect::<Vec<_>>();
            if !with_timestamps {
                for row in &mut expected {
                    row.remove("played_at");
                    row.remove("created");
                }
            }
            let actual = rows(db, table, &columns(&expected[0])).await;
            assert_eq!(actual, expected, "{table}");

            for (row, legacy_row) in actual.iter().zip(fixture(legacy)) {
                let item: ApiMediaItem =
                    serde_json::from_str(row["data"].as_str().unwrap()).unwrap();
                let track: ApiTrack =
                    serde_json::from_str(legacy_row["data"].as_str().unwrap()).unwrap();
                assert_eq!(item, ApiMediaItem::Track(track), "{table}");
                assert_eq!(item.id().to_string(), row["media_id"], "{table}");
                assert_eq!(item.api_source().to_string(), row["api_source"], "{table}");
            }
        }
        assert_eq!(
            rows(db, "session_playlist_items", &["id"]).await.len(),
            3,
            "the legacy row without data is dropped"
        );

        let shuffles = rows(db, "sessions", &["id", "shuffle"]).await;
        assert_eq!(shuffles[0]["shuffle"], SHUFFLE);
        assert_eq!(shuffles[1]["shuffle"], Value::Null);
        let order: Vec<MediaRef> = serde_json::from_value(
            serde_json::from_str::<Value>(SHUFFLE).unwrap()["unshuffled"].clone(),
        )
        .unwrap();
        assert_eq!(
            order.iter().map(ToString::to_string).collect::<Vec<_>>(),
            [
                "TRACK:LOCAL:17",
                "TRACK:API:Tidal:251380837",
                "TRACK:API:Qobuz:x1"
            ]
        );

        assert_eq!(
            schedule_keys(db, "media").await,
            [
                json!("TRACK:LOCAL:17"),
                json!("TRACK:API:Tidal:251380837"),
                Value::Null
            ]
        );
    }

    pub async fn schedule_keys(db: &dyn Database, column: &str) -> Vec<Value> {
        rows(db, "session_schedules", &["id", column])
            .await
            .into_iter()
            .map(|row| row[column].clone())
            .collect()
    }

    /// The sessions' `(audio_quality, video_quality)`.
    pub async fn qualities(db: &dyn Database) -> Vec<(Value, Value)> {
        rows(db, "sessions", &["id", "audio_quality", "video_quality"])
            .await
            .into_iter()
            .map(|row| (row["audio_quality"].clone(), row["video_quality"].clone()))
            .collect()
    }

    /// Adds a video to each table and a video to the shuffled order, which rolling back
    /// can't keep.
    pub async fn add_videos(db: &dyn Database) {
        let video = r#"{"type":"VIDEO","videoId":"v1","title":"A video","duration":1.0}"#;
        for (table, extra) in [
            ("session_playlist_items", ("session_playlist_id", "1")),
            ("playlist_items", ("playlist_id", "1")),
            ("liked_items", ("api_source", "'YouTube'")),
            ("play_history", ("session_id", "1")),
        ] {
            let (column, value) = extra;
            let (columns, values) = if column == "api_source" {
                (
                    "id, media_type, media_id, api_source, data".to_string(),
                    format!("100, 'VIDEO', 'v1', {value}, '{video}'"),
                )
            } else {
                (
                    format!("id, {column}, media_type, media_id, api_source, data"),
                    format!("100, {value}, 'VIDEO', 'v1', 'YouTube', '{video}'"),
                )
            };
            db.exec_raw(&format!(
                "INSERT INTO {table} ({columns}) VALUES ({values})"
            ))
            .await
            .unwrap();
        }
        db.exec_raw(
            r#"UPDATE sessions SET shuffle = '{"type":"ON","unshuffled":[{"kind":"VIDEO","id":"v1","origin":"API:YouTube"}]}' WHERE id = 2"#,
        )
        .await
        .unwrap();
        db.exec_raw(
            "UPDATE session_schedules SET media = 'VIDEO:API:YouTube:v1' WHERE session_id = 2",
        )
        .await
        .unwrap();
    }

    /// Rolled back, the tables are the legacy ones again with the legacy rows (but the
    /// one without `data`), shuffles and schedule keys are track-keyed, and what was
    /// about videos is gone.
    pub async fn check_rolled_back(db: &dyn Database, with_timestamps: bool) {
        for (legacy, table) in TABLES {
            if legacy != table {
                assert!(!db.table_exists(table).await.unwrap(), "{table}");
            }
            let mut expected = fixture(legacy)
                .into_iter()
                .filter(|row| !row["data"].is_null())
                .collect::<Vec<_>>();
            if !with_timestamps {
                for row in &mut expected {
                    row.remove("played_at");
                    row.remove("created");
                }
            }
            assert_eq!(
                rows(db, legacy, &columns(&expected[0])).await,
                expected,
                "{legacy}"
            );
        }
        let shuffles = rows(db, "sessions", &["id", "shuffle"]).await;
        assert_eq!(shuffles[0]["shuffle"], LEGACY_SHUFFLE);
        assert_eq!(shuffles[1]["shuffle"], Value::Null);
        // The sleep timer waiting for the video is cancelled
        assert_eq!(
            schedule_keys(db, "track").await,
            [json!("Library:17"), Value::Null]
        );
        assert!(!db.column_exists("sessions", "audio_quality").await.unwrap());
        assert!(!db.column_exists("sessions", "video_quality").await.unwrap());
    }
}

/// Local tracks that were added once more for each change of their tags, and
/// what refers to them.
#[cfg(all(test, any(feature = "sqlite", feature = "postgres")))]
mod track_identity_fixtures {
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};
    use switchy_database::{Database, DatabaseValue, query::SortDirection};
    /// A migration that can be undone and run again.
    pub type Reversible = dyn switchy_schema::migration::Migration<'static> + 'static;

    pub const MIGRATION: &str = "2026-12-26-230000_identify_local_tracks_by_their_file";

    /// Tracks 1, 2 and 3 are one file, with 3 being the newest that's there, and
    /// so are 4 and 5, of which 5 is missing. Track 6 is the file of 1 of another
    /// source, and 7 and 8 have no file.
    const DUPLICATES: &str = r#"
        INSERT INTO artists (id, title) VALUES (1, 'Artst'), (2, 'Artist');
        INSERT INTO albums (id, artist_id, title) VALUES
            (1, 1, 'Album'), (2, 2, 'Album'), (3, 2, 'Empty before');
        INSERT INTO tracks
            (id, album_id, number, title, duration, file, format, source, hidden, missing_since)
        VALUES
            (1, 1, 1, 'Sng', 11.495, '/m/1.flac', 'FLAC', 'LOCAL', 0, NULL),
            (2, 2, 1, 'Sng', 11.495, '/m/1.flac', 'FLAC', 'LOCAL', 1, NULL),
            (3, 2, 1, 'Song', 11.5, '/m/1.flac', 'FLAC', 'LOCAL', 1, NULL),
            (4, 2, 2, 'Other', 5, '/m/2.flac', 'FLAC', 'LOCAL', 0, NULL),
            (5, 2, 2, 'Othr', 5, '/m/2.flac', 'FLAC', 'LOCAL', 0, '2026-12-01 00:00:00'),
            (6, 2, 1, 'Song', 11.5, '/m/1.flac', 'FLAC', 'TIDAL', 0, NULL),
            (7, 2, 3, 'Remote', 7, NULL, 'SOURCE', 'TIDAL', 0, NULL),
            (8, 2, 4, 'Remote', 7, NULL, 'SOURCE', 'TIDAL', 0, NULL);
        INSERT INTO track_sizes (id, track_id, format, bytes, bit_depth) VALUES
            (1, 1, 'FLAC', 1, 16), (2, 3, 'FLAC', 2, 16), (3, 3, 'FLAC', 3, 24),
            (4, 3, 'MP3', 4, NULL), (5, 7, 'SOURCE', 5, NULL);
        INSERT INTO api_sources (entity_type, entity_id, source, source_id) VALUES
            ('tracks', 1, 'Tidal', 't1'), ('tracks', 3, 'Tidal', 't3'),
            ('tracks', 2, 'Qobuz', 'q2'), ('albums', 1, 'Tidal', 'a1'),
            ('artists', 1, 'Tidal', 'r1');
        INSERT INTO playlist_items (id, playlist_id, media_type, media_id, api_source, data, duration) VALUES
            (1, 1, 'TRACK', '1', 'Library', '{"type":"TRACK","trackId":1,"title":"Sng","explicit":true}', 11.495),
            (2, 1, 'TRACK', '1', 'Tidal', '{"type":"TRACK","trackId":1,"title":"Tidal"}', 1),
            (3, 1, 'VIDEO', '1', 'Library', '{"type":"VIDEO","videoId":1}', 1),
            (4, 1, 'TRACK', '3', 'Library', '{"type":"TRACK","trackId":3,"title":"Song"}', 11.5);
        INSERT INTO session_playlists (id) VALUES (1);
        INSERT INTO session_playlist_items (id, session_playlist_id, media_type, media_id, api_source, data) VALUES
            (1, 1, 'TRACK', '2', 'Library', '{"type":"TRACK","trackId":2}');
        INSERT INTO play_history (id, session_id, media_type, media_id, api_source, data) VALUES
            (1, 1, 'TRACK', '1', 'Library', '{"type":"TRACK","trackId":1}'),
            (2, 1, 'TRACK', '5', 'Library', '{"type":"TRACK","trackId":5}');
        INSERT INTO liked_items (id, media_type, media_id, api_source, data) VALUES
            (1, 'TRACK', '2', 'Library', '{"type":"TRACK","trackId":2}'),
            (2, 'TRACK', '3', 'Library', '{"type":"TRACK","trackId":3}'),
            (3, 'TRACK', '4', 'Library', '{"type":"TRACK","trackId":4}'),
            (4, 'TRACK', '2', 'Tidal', '{"type":"TRACK","trackId":2}');
        INSERT INTO sessions (id, session_playlist_id, name, shuffle) VALUES
            (1, 1, 'Shuffled', '{"type":"ON","unshuffled":[{"kind":"TRACK","id":4,"origin":"LOCAL"},{"kind":"TRACK","id":1,"origin":"LOCAL"},{"kind":"TRACK","id":1,"origin":"API:Tidal"}]}'),
            (2, 1, 'Unshuffled', NULL);
        INSERT INTO session_schedules (session_id, action, media) VALUES
            (1, 'STOP', 'TRACK:LOCAL:1'), (2, 'STOP', 'TRACK:API:Tidal:1');
    "#;

    /// A library of `files` tracks in albums of ten, each `rows` times, and each
    /// liked, played and in a playlist.
    async fn insert_library(db: &dyn Database, files: usize, rows: usize) {
        let total = files * rows;
        db.exec_raw(&format!(
            "
            INSERT INTO artists (id, title)
                WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {files} / 50)
                SELECT i, 'Artist ' || i FROM n;
            INSERT INTO albums (id, artist_id, title)
                WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {files} / 10)
                SELECT i, 1 + i % ({files} / 50), 'Album ' || i FROM n;
            INSERT INTO tracks (id, album_id, number, title, duration, file, format, source)
                WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {total})
                SELECT i, 1 + i % ({files} / 10), 1, 'Song ' || i, 10, '/m/' || (i % {files}), 'FLAC', 'LOCAL'
                FROM n;
            INSERT INTO track_sizes (track_id, format, bytes) SELECT id, 'FLAC', 5 FROM tracks;
            INSERT INTO play_history (session_id, media_type, media_id, api_source, data)
                SELECT 1, 'TRACK', CAST(id AS TEXT), 'Library', '{{\"type\":\"TRACK\",\"trackId\":' || id || '}}'
                FROM tracks;
            INSERT INTO liked_items (media_type, media_id, api_source, data)
                SELECT media_type, media_id, api_source, data FROM play_history;
            INSERT INTO playlist_items (playlist_id, media_type, media_id, api_source, data)
                SELECT 1, media_type, media_id, api_source, data FROM play_history;
            "
        ))
        .await
        .unwrap();
    }

    fn json_value(value: &DatabaseValue) -> Value {
        value
            .as_str()
            .map(|x| serde_json::from_str(x).unwrap_or_else(|_| json!(x)))
            .or_else(|| value.as_i64().map(|x| json!(x)))
            .or_else(|| value.as_f64().map(|x| json!(x)))
            .unwrap_or(Value::Null)
    }

    /// `columns` of every row of `table`, by ID, with the JSON in them parsed.
    async fn rows(db: &dyn Database, table: &str, columns: &[&str]) -> Vec<Value> {
        db.select(table)
            .columns(columns)
            .sort("id", SortDirection::Asc)
            .execute(db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                Value::Array(
                    columns
                        .iter()
                        .map(|column| json_value(&row.get(column).unwrap()))
                        .collect(),
                )
            })
            .collect()
    }

    /// Everything the migration can change.
    async fn everything(db: &dyn Database) -> Vec<Vec<Value>> {
        let item = ["id", "media_type", "media_id", "api_source", "data"];
        vec![
            rows(db, "artists", &["id", "title"]).await,
            rows(db, "albums", &["id", "artist_id", "title"]).await,
            rows(
                db,
                "tracks",
                &[
                    "id",
                    "album_id",
                    "title",
                    "file",
                    "source",
                    "hidden",
                    "api_sources",
                ],
            )
            .await,
            rows(db, "track_sizes", &["id", "track_id", "format", "bytes"]).await,
            rows(db, "playlist_items", &item).await,
            rows(db, "session_playlist_items", &item).await,
            rows(db, "play_history", &item).await,
            rows(db, "liked_items", &item).await,
            rows(db, "sessions", &["id", "shuffle"]).await,
            rows(db, "session_schedules", &["id", "media"]).await,
        ]
    }

    /// Runs `migration` on tracks that share their file: one of each stays, and
    /// what refers to the others refers to it.
    pub async fn check_duplicates_are_merged(db: &dyn Database, migration: &Reversible) {
        assert!(!crate::has_duplicates_to_merge(db).await.unwrap());
        db.exec_raw(DUPLICATES).await.unwrap();
        assert!(crate::has_duplicates_to_merge(db).await.unwrap());
        migration.up(db).await.unwrap();
        assert!(!crate::has_duplicates_to_merge(db).await.unwrap());

        // The newest that isn't missing stays, and is hidden only if all were
        assert_eq!(
            rows(db, "tracks", &["id", "title", "hidden", "api_sources"]).await,
            [
                json!([3, "Song", 0, [{"id": "t3", "source": "Tidal"}, {"id": "q2", "source": "Qobuz"}]]),
                json!([4, "Other", 0, []]),
                json!([6, "Song", 0, []]),
                json!([7, "Remote", 0, []]),
                json!([8, "Remote", 0, []]),
            ]
        );
        assert_eq!(
            rows(db, "track_sizes", &["track_id", "format", "bytes"]).await,
            [
                json!([3, "FLAC", 3]),
                json!([3, "MP3", 4]),
                json!([7, "SOURCE", 5]),
            ]
        );
        // The album that only had a duplicate went with its artist, while one
        // that had no tracks before isn't this migration's business
        assert_eq!(rows(db, "artists", &["id"]).await, [json!([2])]);
        assert_eq!(rows(db, "albums", &["id"]).await, [json!([2]), json!([3])]);
        assert_eq!(
            rows(
                db,
                "api_sources",
                &["entity_type", "entity_id", "source_id"]
            )
            .await,
            [json!(["tracks", 3, "t3"]), json!(["tracks", 3, "q2"])]
        );

        let song = json!({
            "type": "TRACK", "trackId": 3, "number": 1, "title": "Song", "duration": 11.5,
            "album": "Album", "albumId": 2, "artist": "Artist", "artistId": 2,
        });
        let mut listed = song.clone();
        listed["explicit"] = json!(true);
        assert_eq!(
            rows(db, "playlist_items", &["media_id", "data", "duration"]).await,
            [
                json!([3, listed, 11.5]),
                json!([1, {"type": "TRACK", "trackId": 1, "title": "Tidal"}, 1.0]),
                json!([1, {"type": "VIDEO", "videoId": 1}, 1.0]),
                json!([3, {"type": "TRACK", "trackId": 3, "title": "Song"}, 11.5]),
            ]
        );
        assert_eq!(
            rows(db, "session_playlist_items", &["media_id", "data"]).await,
            [json!([3, song])]
        );
        let history = rows(db, "play_history", &["media_id", "data"]).await;
        assert_eq!(history[0], json!([3, song]));
        assert_eq!(history[1][0], 4);
        assert_eq!(history[1][1]["title"], "Other");
        assert_eq!(
            rows(db, "liked_items", &["id", "media_id", "api_source"]).await,
            [
                json!([1, 3, "Library"]),
                json!([3, 4, "Library"]),
                json!([4, 2, "Tidal"]),
            ]
        );
        assert_eq!(
            rows(db, "sessions", &["shuffle"]).await,
            [
                json!([{"type": "ON", "unshuffled": [
                    {"kind": "TRACK", "id": 4, "origin": "LOCAL"},
                    {"kind": "TRACK", "id": 3, "origin": "LOCAL"},
                    {"kind": "TRACK", "id": 1, "origin": "API:Tidal"},
                ]}]),
                json!([null]),
            ]
        );
        assert_eq!(
            rows(db, "session_schedules", &["media"]).await,
            [json!(["TRACK:LOCAL:3"]), json!(["TRACK:API:Tidal:1"])]
        );

        // Nothing is left to merge, so nothing changes from here on
        let merged = everything(db).await;
        migration.down(db).await.unwrap();
        assert!(!db.column_exists("tracks", "file_modified").await.unwrap());
        assert_eq!(everything(db).await, merged);
        migration.up(db).await.unwrap();
        assert_eq!(everything(db).await, merged);
        assert!(db.column_exists("tracks", "file_modified").await.unwrap());
        assert!(
            db.exec_raw(
                "INSERT INTO tracks (album_id, number, title, duration, file, source)
                    VALUES (2, 1, 'New', 1, '/m/1.flac', 'LOCAL')"
            )
            .await
            .is_err()
        );
    }

    /// Runs `migration` on a library with rows from before its files were renumbered,
    /// swapped their names or got other songs: what refers to a song refers to it where
    /// it is now, and never to another one.
    pub async fn check_renumbered_files_keep_their_songs(
        db: &dyn Database,
        migration: &Reversible,
    ) {
        // The first of three songs was deleted, and the others moved up. In the
        // second album, two swapped their files, and one got a corrected title. Of
        // two equal ones in the third, nothing tells which the old row is. A new song took
        // the place of the only one of the fourth.
        db.exec_raw(
            r#"
            INSERT INTO artists (id, title) VALUES (1, 'Artist'), (2, 'Replaced');
            INSERT INTO albums (id, artist_id, title) VALUES
                (1, 1, 'Shifted'), (2, 1, 'Swapped'), (3, 1, 'Equal'), (4, 2, 'Old'), (5, 1, 'New');
            INSERT INTO tracks
                (id, album_id, number, title, duration, file, format, source, missing_since)
            VALUES
                (1, 1, 1, 'A', 100, '/s/1.mp3', 'MP3', 'LOCAL', NULL),
                (2, 1, 2, 'B', 200, '/s/2.mp3', 'MP3', 'LOCAL', NULL),
                (3, 1, 3, 'C', 300, '/s/3.mp3', 'MP3', 'LOCAL', '2026-12-01 00:00:00'),
                (4, 1, 1, 'B', 200.001, '/s/1.mp3', 'MP3', 'LOCAL', NULL),
                (5, 1, 2, 'C', 300, '/s/2.mp3', 'MP3', 'LOCAL', NULL),
                (6, 2, 1, 'D', 110, '/w/1.mp3', 'MP3', 'LOCAL', NULL),
                (7, 2, 2, 'E', 210, '/w/2.mp3', 'MP3', 'LOCAL', NULL),
                (8, 2, 1, 'E', 210, '/w/1.mp3', 'MP3', 'LOCAL', NULL),
                (9, 2, 2, 'D', 110, '/w/2.mp3', 'MP3', 'LOCAL', NULL),
                (10, 2, 3, 'Fx', 310, '/w/3.mp3', 'MP3', 'LOCAL', NULL),
                (11, 2, 3, 'F', 310, '/w/3.mp3', 'MP3', 'LOCAL', NULL),
                (12, 3, 1, 'G', 120, '/e/1.mp3', 'MP3', 'LOCAL', NULL),
                (13, 3, 1, 'H', 220, '/e/1.mp3', 'MP3', 'LOCAL', NULL),
                (14, 3, 2, 'G', 120, '/e/2.mp3', 'MP3', 'LOCAL', NULL),
                (15, 3, 3, 'G', 120, '/e/3.mp3', 'MP3', 'LOCAL', NULL),
                (16, 4, 1, 'I', 130, '/o/1.mp3', 'MP3', 'LOCAL', NULL),
                (17, 5, 1, 'J', 230, '/o/1.mp3', 'MP3', 'LOCAL', NULL);
            INSERT INTO track_sizes (track_id, format, bytes) SELECT id, 'MP3', id FROM tracks;
            INSERT INTO liked_items (id, media_type, media_id, api_source, data)
                SELECT id, 'TRACK', CAST(id AS TEXT), 'Library', '{"type":"TRACK"}' FROM tracks
                WHERE id IN (1, 2, 6, 7, 10, 12, 16);
            "#,
        )
        .await
        .unwrap();
        migration.up(db).await.unwrap();

        assert_eq!(
            rows(db, "tracks", &["id", "title", "file", "file_size"]).await,
            [
                json!([1, "A", "/s/1.mp3 (replaced, track 1)", 1]),
                json!([3, "C", "/s/3.mp3", 3]),
                json!([4, "B", "/s/1.mp3", 4]),
                json!([5, "C", "/s/2.mp3", 5]),
                json!([8, "E", "/w/1.mp3", 8]),
                json!([9, "D", "/w/2.mp3", 9]),
                json!([11, "F", "/w/3.mp3", 11]),
                json!([12, "G", "/e/1.mp3 (replaced, track 12)", 12]),
                json!([13, "H", "/e/1.mp3", 13]),
                json!([14, "G", "/e/2.mp3", 14]),
                json!([15, "G", "/e/3.mp3", 15]),
                json!([16, "I", "/o/1.mp3 (replaced, track 16)", 16]),
                json!([17, "J", "/o/1.mp3", 17]),
            ]
        );
        for (table, expected) in [
            ("tracks", vec![1, 3, 12, 16]),
            ("albums", vec![4]),
            ("artists", vec![2]),
        ] {
            let missing = db
                .select(table)
                .columns(&["id", "missing_since"])
                .sort("id", SortDirection::Asc)
                .execute(db)
                .await
                .unwrap()
                .iter()
                .filter(|row| !row.get("missing_since").unwrap().is_null())
                .map(|row| row.get("id").unwrap().as_i64().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(missing, expected, "{table}");
        }
        let likes = rows(db, "liked_items", &["id", "media_id", "data"]).await;
        let songs = likes
            .iter()
            .map(|like| (like[0].clone(), like[1].clone(), like[2]["title"].clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            songs,
            [
                (json!(1), json!(1), Value::Null),
                (json!(2), json!(4), json!("B")),
                (json!(6), json!(9), json!("D")),
                (json!(7), json!(8), json!("E")),
                (json!(10), json!(11), json!("F")),
                (json!(12), json!(12), Value::Null),
                (json!(16), json!(16), Value::Null),
            ]
        );
    }

    /// Runs `migration` on 60,000 rows, of which two in three are duplicates.
    pub async fn check_a_big_library_is_merged(db: &dyn Database, migration: &Reversible) {
        insert_library(db, 20_000, 3).await;
        let start = std::time::Instant::now();
        migration.up(db).await.unwrap();
        println!("Merged 60000 tracks in {} ms", start.elapsed().as_millis());

        let ids = rows(db, "tracks", &["id"]).await;
        assert_eq!(ids.len(), 20_000);
        assert_eq!(rows(db, "track_sizes", &["track_id"]).await.len(), 20_000);
        for (table, count) in [
            ("liked_items", 20_000),
            ("play_history", 60_000),
            ("playlist_items", 60_000),
        ] {
            let media = rows(db, table, &["media_id"]).await;
            assert_eq!(media.len(), count, "{table}");
            let known = ids
                .iter()
                .map(ToString::to_string)
                .collect::<std::collections::BTreeSet<_>>();
            assert!(
                media.iter().all(|x| known.contains(&x.to_string())),
                "{table}"
            );
        }
    }

    /// Runs `migration` on a library without duplicates: nothing changes.
    pub async fn check_a_library_without_duplicates_stays(
        db: &dyn Database,
        migration: &Reversible,
    ) {
        // Without anything at all it works too
        migration.up(db).await.unwrap();
        migration.down(db).await.unwrap();

        insert_library(db, 200, 1).await;
        let before = everything(db).await;
        assert!(!crate::has_duplicates_to_merge(db).await.unwrap());
        migration.up(db).await.unwrap();
        assert_eq!(everything(db).await, before);

        // A replaced file left its track with two sizes
        migration.down(db).await.unwrap();
        db.exec_raw("INSERT INTO track_sizes (track_id, format, bytes, bit_depth) VALUES (1, 'FLAC', 6, 24)")
            .await
            .unwrap();
        assert!(crate::has_duplicates_to_merge(db).await.unwrap());
    }
}

#[cfg(feature = "sqlite")]
#[cfg(test)]
mod sqlite_tests {
    use crate::audio_zone_sessions_fixtures as zones;
    use crate::media_items_fixtures as items;
    use crate::track_identity_fixtures as identity;
    use crate::video_library_fixtures as fixtures;
    use moosicbox_json_utils::ToValueType;
    use moosicbox_music_models::{
        ApiSource, ApiSources,
        id::{ApiId, Id},
    };
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use switchy_database::DatabaseValue;
    use switchy_database::query::{FilterableQuery as _, SortDirection};
    use switchy_database::schema::ForeignKeyScope;

    const API_SOURCES_COLUMN: &str = "
            (
                SELECT json_group_array(
                    json_object(
                       'id', api_sources.source_id,
                       'source', api_sources.source
                    )
                )
                FROM api_sources
                WHERE api_sources.entity_type='{table}' AND api_sources.entity_id = {table}.id

            ) AS api_sources
            ";

    use super::*;

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn session_zones_are_kept_with_the_sessions() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, Some(zones::PREVIOUS_MIGRATION))
            .await
            .unwrap();
        zones::seed(&*db).await;

        migrate_library_sqlite_until(&*db, None).await.unwrap();
        zones::check(&*db).await;

        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-27-120000_drop_audio_zone_sessions")
            .unwrap();
        assert!(migration.is_transactional());
        migration.down(&*db).await.unwrap();
        zones::check_rolled_back(&*db).await;
        migration.up(&*db).await.unwrap();
        zones::check(&*db).await;
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn sqlx_config_migrations() {
        let db = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();

        migrate_config_sqlite(&*db).await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn sqlx_config_migrations_are_idempotent_for_upgraded_startup() {
        let db = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();

        migrate_config_sqlite(&*db).await.unwrap();
        migrate_config_sqlite(&*db).await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn sqlx_library_migrations_are_idempotent_for_upgraded_startup() {
        let db = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();

        migrate_library_sqlite(&*db).await.unwrap();
        migrate_library_sqlite(&*db).await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn sqlx_library_migrations() {
        let db = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();

        migrate_library_sqlite(&*db).await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn rusqlite_config_migrations() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();

        migrate_config_sqlite(&*db).await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn rusqlite_library_migrations() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();

        migrate_library_sqlite(&*db).await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn foreign_keys_refer_to_tables_of_their_own_database() {
        let library = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite(&*library).await.unwrap();
        let config = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_config_sqlite(&*config).await.unwrap();

        for db in [library, config] {
            // `list_foreign_keys` leaves out the keys to tables that don't exist
            let dangling = db
                .query_raw(
                    "
                    SELECT m.name, f.`table` FROM sqlite_master m
                    JOIN pragma_foreign_key_list(m.name) f
                    WHERE m.type = 'table' AND NOT EXISTS (
                        SELECT 1 FROM sqlite_master r
                        WHERE r.type = 'table' AND r.name = f.`table` COLLATE NOCASE
                    )
                    ",
                )
                .await
                .unwrap();
            assert_eq!(dangling, []);
        }
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn active_players_are_kept_without_their_reference_to_players() {
        let db = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        migrate_library_sqlite_until(&*db, Some("2026-12-26-190000_create_scan_issues"))
            .await
            .unwrap();
        // Only a library from before `players` moved to the config database can have such rows,
        // and it still has the table
        db.exec_raw(
            "
            CREATE TABLE players (id INTEGER PRIMARY KEY NOT NULL);
            INSERT INTO players (id) VALUES (7), (8);
            INSERT INTO session_playlists (id) VALUES (1);
            INSERT INTO sessions (id, session_playlist_id, name) VALUES (1, 1, 'session');
            INSERT INTO active_players (id, session_id, player_id, created, updated)
                VALUES (3, 1, 7, 'then', 'later'), (5, 1, 8, 'then', 'later');

            -- Its session was deleted with a tool that has foreign keys off
            PRAGMA foreign_keys = OFF;
            INSERT INTO active_players (id, session_id, player_id) VALUES (6, 2, 7);
            PRAGMA foreign_keys = ON;
            ",
        )
        .await
        .unwrap();
        let rows = async || {
            db.select("active_players")
                .columns(&["id", "session_id", "player_id", "created", "updated"])
                .sort("id", SortDirection::Asc)
                .execute(&*db)
                .await
                .unwrap()
        };
        let mut before = rows().await;
        assert_eq!(before.len(), 3);
        before.pop();

        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|x| x.id() == "2026-12-27-130000_drop_players_reference_from_active_players")
            .unwrap();
        assert!(migration.is_transactional());
        migrate_library_sqlite(&*db).await.unwrap();

        assert_eq!(rows().await, before);
        let referenced = db
            .list_foreign_keys(&ForeignKeyScope::Schema(None))
            .await
            .unwrap()
            .into_iter()
            .filter(|key| key.table.name == "active_players")
            .map(|key| key.foreign_key.referenced_table)
            .collect::<Vec<_>>();
        assert_eq!(referenced, ["sessions"]);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_api_sources_table_migration() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let qobuz = ApiSource::register("Qobuz", "Qobuz");

        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();

        migrate_library_sqlite_until(&*db, Some("2024-09-21-130720_set_journal_mode_to_wal"))
            .await
            .unwrap();

        // Insert test data
        db.exec_raw(
            "
            INSERT INTO artists (id, title, cover, tidal_id, qobuz_id) VALUES
                (1, 'title1', '', 'art123', 'art456'),
                (2, 'title2', '', 'art789', NULL),
                (3, 'title3', '', NULL, 'art101112'),
                (4, 'title4', '', NULL, NULL);
            INSERT INTO albums (id, artist_id, title, date_released, date_added, artwork, directory, blur, tidal_id, qobuz_id) VALUES
                (1, 1, 'title1', '2022-01-01', '2022-01-01', '', '', 0, 'alb123', 'alb456'),
                (2, 2, 'title2', '2022-01-01', '2022-01-01', '', '', 0, 'alb789', NULL),
                (3, 3, 'title3', '2022-01-01', '2022-01-01', '', '', 0, NULL, 'alb101112'),
                (4, 4, 'title4', '2022-01-01', '2022-01-01', '', '', 0, NULL, NULL);
            INSERT INTO tracks (id, album_id, number, title, duration, file, format, source, tidal_id, qobuz_id) VALUES
                (1, 1, 1, 'title1', 10, 'file1', 'FLAC', 'LOCAL', '123', '456'),
                (2, 2, 2, 'title2', 13, 'file2', 'FLAC', 'LOCAL', '789', NULL),
                (3, 3, 3, 'title3', 19, 'file3', 'FLAC', 'LOCAL', NULL, '101112'),
                (4, 4, 4, 'title4', 15, 'file4', 'FLAC', 'LOCAL', NULL, NULL),
                (5, 4, 4, 'title4', 15, NULL, 'SOURCE', 'LOCAL', '123', NULL),
                (6, 4, 4, 'title4', 15, NULL, 'SOURCE', 'LOCAL', NULL, '123');
        ",
        )
        .await
        .unwrap();

        // Run the migration
        migrate_library_sqlite(&*db).await.unwrap();

        // Verify artists migration
        let artists = db
            .select("artists")
            .columns(&[&API_SOURCES_COLUMN.replace("{table}", "artists")])
            .execute(&*db)
            .await
            .unwrap();

        assert_eq!(artists.len(), 4);
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                artists[0].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
                .with_api_id(ApiId {
                    source: tidal.clone(),
                    id: Id::String("art123".into())
                })
                .with_api_id(ApiId {
                    source: qobuz.clone(),
                    id: Id::String("art456".into())
                })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                artists[1].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: tidal.clone(),
                id: Id::String("art789".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                artists[2].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: qobuz.clone(),
                id: Id::String("art101112".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                artists[3].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
        );

        // Verify albums migration
        let albums = db
            .select("albums")
            .columns(&[&API_SOURCES_COLUMN.replace("{table}", "albums")])
            .execute(&*db)
            .await
            .unwrap();

        assert_eq!(albums.len(), 4);
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                albums[0].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
                .with_api_id(ApiId {
                    source: tidal.clone(),
                    id: Id::String("alb123".into())
                })
                .with_api_id(ApiId {
                    source: qobuz.clone(),
                    id: Id::String("alb456".into())
                })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                albums[1].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: tidal.clone(),
                id: Id::String("alb789".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                albums[2].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: qobuz.clone(),
                id: Id::String("alb101112".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                albums[3].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
        );

        // Verify tracks migration
        let tracks = db
            .select("tracks")
            .columns(&["id", &API_SOURCES_COLUMN.replace("{table}", "tracks")])
            .sort("id", switchy_database::query::SortDirection::Asc)
            .execute(&*db)
            .await
            .unwrap();

        assert_eq!(tracks.len(), 5);
        assert_eq!(
            tracks
                .iter()
                .filter_map(|x| x.get("id").and_then(|x| x.as_u64()))
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 6]
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[0].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
                .with_api_id(ApiId {
                    source: tidal.clone(),
                    id: Id::String("123".into())
                })
                .with_api_id(ApiId {
                    source: qobuz.clone(),
                    id: Id::String("456".into())
                })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[1].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: tidal.clone(),
                id: Id::String("789".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[2].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: qobuz.clone(),
                id: Id::String("101112".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[3].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[4].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
                .with_api_id(ApiId {
                    source: tidal.clone(),
                    id: Id::String("123".into())
                })
                .with_api_id(ApiId {
                    source: qobuz.clone(),
                    id: Id::String("123".into())
                })
        );
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_scan_location_origins_are_renamed() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, Some("2026-12-04-140000_create_liked_tracks"))
            .await
            .unwrap();
        db.exec_raw(
            "
            INSERT INTO scan_locations (origin, path) VALUES
                ('TIDAL', NULL),
                ('QOBUZ', NULL),
                ('API:Qobuz', NULL),
                ('LOCAL', '/music');
            ",
        )
        .await
        .unwrap();

        migrate_library_sqlite_until(&*db, None).await.unwrap();

        let mut origins = db
            .select("scan_locations")
            .columns(&["origin"])
            .execute(&*db)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get("origin").unwrap().as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        origins.sort();
        assert_eq!(origins, ["API:Qobuz", "API:Tidal", "LOCAL"]);
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_yt_config_table_is_dropped() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, Some("2026-12-05-200100_create_excluded_files"))
            .await
            .unwrap();
        assert!(db.table_exists("yt_config").await.unwrap());
        db.exec_raw(
            "
            INSERT INTO yt_config (access_token, user_id, user_email, user_public_id)
                VALUES ('token', 1, 'user@example.com', 'public');
            ",
        )
        .await
        .unwrap();

        migrate_library_sqlite_until(&*db, None).await.unwrap();
        assert!(!db.table_exists("yt_config").await.unwrap());

        // Re-running is a no-op and rolling back restores an empty table.
        migrate_library_sqlite_until(&*db, None).await.unwrap();
        assert!(!db.table_exists("yt_config").await.unwrap());

        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-06-120000_drop_yt_config_table")
            .expect("drop yt_config migration is registered");
        migration.down(&*db).await.unwrap();
        assert!(db.table_exists("yt_config").await.unwrap());
        assert_eq!(
            db.select("yt_config").execute(&*db).await.unwrap().len(),
            0,
            "rollback recreates the table without the dropped rows"
        );
        migration.up(&*db).await.unwrap();
        assert!(!db.table_exists("yt_config").await.unwrap());
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_download_task_qualities_are_renamed_to_tiers() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, Some("2026-12-06-120000_drop_yt_config_table"))
            .await
            .unwrap();
        db.exec_raw(crate::download_task_fixtures::LEGACY_DOWNLOAD_TASKS)
            .await
            .unwrap();

        migrate_library_sqlite_until(&*db, None).await.unwrap();
        assert_eq!(
            crate::download_task_fixtures::download_task_qualities(&*db).await,
            crate::download_task_fixtures::migrated_download_tasks()
        );
        // Re-running changes nothing.
        migrate_library_sqlite_until(&*db, None).await.unwrap();
        assert_eq!(
            crate::download_task_fixtures::download_task_qualities(&*db).await,
            crate::download_task_fixtures::migrated_download_tasks()
        );

        db.exec_raw(crate::download_task_fixtures::STANDARD_DOWNLOAD_TASKS)
            .await
            .unwrap();
        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-06-130000_rename_download_task_qualities")
            .expect("download task quality migration is registered");
        migration.down(&*db).await.unwrap();
        let mut legacy = crate::download_task_fixtures::legacy_download_tasks();
        legacy.push(("LOW".to_string(), "/m/5.mp3".to_string()));
        legacy.sort();
        assert_eq!(
            crate::download_task_fixtures::download_task_qualities(&*db).await,
            legacy
        );

        migration.up(&*db).await.unwrap();
        let mut migrated = crate::download_task_fixtures::migrated_download_tasks();
        migrated.push(("LOW".to_string(), "/m/5.mp3".to_string()));
        migrated.sort();
        assert_eq!(
            crate::download_task_fixtures::download_task_qualities(&*db).await,
            migrated
        );
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_video_library_tables_are_created() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, Some(fixtures::PREVIOUS_MIGRATION))
            .await
            .unwrap();
        for table in fixtures::TABLES {
            assert!(!db.table_exists(table).await.unwrap(), "{table}");
        }

        migrate_library_sqlite_until(&*db, None).await.unwrap();
        for table in fixtures::TABLES {
            assert!(db.table_exists(table).await.unwrap(), "{table}");
        }
        fixtures::seed(&*db).await;
        fixtures::check(&*db).await;
        fixtures::check_positions_are_unique(&*db).await;

        // Re-running changes nothing.
        migrate_library_sqlite_until(&*db, None).await.unwrap();
        fixtures::check(&*db).await;

        // Rolling back drops the tables and the videos' api_sources, not the tracks'.
        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == fixtures::MIGRATION)
            .expect("video library migration is registered");
        migration.down(&*db).await.unwrap();
        for table in fixtures::TABLES {
            assert!(!db.table_exists(table).await.unwrap(), "{table}");
        }
        assert_eq!(
            fixtures::api_source_rows(&*db).await,
            vec![("tracks".to_string(), "t1".to_string())]
        );
        migration.up(&*db).await.unwrap();
        db.delete("api_sources").execute(&*db).await.unwrap();
        fixtures::seed(&*db).await;
        fixtures::check(&*db).await;
    }

    const VIDEO_DOWNLOADS_MIGRATION: &str = "2026-12-07-130000_add_video_downloads";
    const VIDEO_DOWNLOAD_COLUMNS: [(&str, &str); 5] = [
        ("videos", "file"),
        ("download_tasks", "video_id"),
        ("download_tasks", "video"),
        ("download_tasks", "channel_id"),
        ("download_tasks", "channel"),
    ];

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_video_download_columns_are_added() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, Some("2026-12-07-120000_add_youtube_account_sync"))
            .await
            .unwrap();
        for (table, column) in VIDEO_DOWNLOAD_COLUMNS {
            assert!(
                !db.column_exists(table, column).await.unwrap(),
                "{table}.{column}"
            );
        }

        migrate_library_sqlite_until(&*db, None).await.unwrap();
        for (table, column) in VIDEO_DOWNLOAD_COLUMNS {
            assert!(
                db.column_exists(table, column).await.unwrap(),
                "{table}.{column}"
            );
        }
        for (kind, path) in [("TRACK", "/m/1.flac"), ("VIDEO", "/v/1.opus")] {
            db.insert("download_tasks")
                .value("type", kind)
                .value("file_path", path)
                .execute(&*db)
                .await
                .unwrap();
        }

        // Rolling back drops the columns and the video tasks, which can't be read without them.
        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == VIDEO_DOWNLOADS_MIGRATION)
            .expect("video download migration is registered");
        migration.down(&*db).await.unwrap();
        for (table, column) in VIDEO_DOWNLOAD_COLUMNS {
            assert!(
                !db.column_exists(table, column).await.unwrap(),
                "{table}.{column}"
            );
        }
        let kinds = db
            .select("download_tasks")
            .columns(&["type"])
            .execute(&*db)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get("type").unwrap().as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(kinds, vec!["TRACK".to_string()]);

        migration.up(&*db).await.unwrap();
        for (table, column) in VIDEO_DOWNLOAD_COLUMNS {
            assert!(
                db.column_exists(table, column).await.unwrap(),
                "{table}.{column}"
            );
        }
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_download_task_errors_are_kept_and_dropped_with_their_column() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, Some("2026-12-07-210000_add_youtube_account_client"))
            .await
            .unwrap();
        assert!(!db.column_exists("download_tasks", "error").await.unwrap());

        migrate_library_sqlite_until(&*db, None).await.unwrap();
        assert!(db.column_exists("download_tasks", "error").await.unwrap());
        db.insert("download_tasks")
            .value("type", "VIDEO")
            .value("file_path", "/v/1.opus")
            .value("error", "No audio-only stream")
            .execute(&*db)
            .await
            .unwrap();

        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-08-120000_add_download_task_errors")
            .expect("download task errors migration is registered");
        migration.down(&*db).await.unwrap();
        assert!(!db.column_exists("download_tasks", "error").await.unwrap());
        // The task itself stays
        assert_eq!(
            db.select("download_tasks")
                .execute(&*db)
                .await
                .unwrap()
                .len(),
            1
        );
        migration.up(&*db).await.unwrap();
        assert!(db.column_exists("download_tasks", "error").await.unwrap());
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_download_task_outcomes_are_added_and_dropped() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, None).await.unwrap();
        assert!(db.column_exists("download_tasks", "outcome").await.unwrap());

        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-26-120000_add_download_task_outcomes")
            .expect("download task outcomes migration is registered");
        migration.down(&*db).await.unwrap();
        assert!(!db.column_exists("download_tasks", "outcome").await.unwrap());
        migration.up(&*db).await.unwrap();
        assert!(db.column_exists("download_tasks", "outcome").await.unwrap());
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_unfinished_download_tasks_have_failed_and_files_are_one_tracks() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, Some("2026-12-26-120000_add_download_task_outcomes"))
            .await
            .unwrap();
        db.exec_raw(crate::download_task_fixtures::UNFINISHED_DOWNLOAD_TASKS)
            .await
            .unwrap();

        migrate_library_sqlite_until(&*db, None).await.unwrap();
        crate::download_task_fixtures::check_unfinished_download_tasks(&*db).await;

        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-26-180000_add_download_files")
            .expect("download files migration is registered");
        migration.down(&*db).await.unwrap();
        assert!(!db.table_exists("download_files").await.unwrap());
        migration.up(&*db).await.unwrap();
        crate::download_task_fixtures::check_unfinished_download_tasks(&*db).await;
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_legacy_track_rows_migrate_to_tagged_media_items() {
        items::register_sources();
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        migrate_library_sqlite_until(&*db, Some(items::PREVIOUS_MIGRATION))
            .await
            .unwrap();
        items::seed(&*db).await;

        migrate_library_sqlite_until(&*db, None).await.unwrap();
        items::check(&*db, true).await;
        assert_eq!(
            items::qualities(&*db).await,
            vec![(json!("HIGHEST"), json!("NONE")); 2]
        );
        // Re-running changes nothing.
        migrate_library_sqlite_until(&*db, None).await.unwrap();
        items::check(&*db, true).await;

        // New rows take the next ids
        let id = db
            .insert("liked_items")
            .value("media_type", "VIDEO")
            .value("media_id", "v2")
            .value("api_source", "YouTube")
            .value("data", "{}")
            .execute(&*db)
            .await
            .unwrap()
            .id()
            .and_then(|id| id.as_u64())
            .unwrap();
        assert_eq!(id, 4);
        db.delete("liked_items")
            .where_eq("id", id)
            .execute(&*db)
            .await
            .unwrap();

        // Rolling back keeps the tracks and drops what's about videos
        items::add_videos(&*db).await;
        let migrations = get_sqlite_library_migrations().await.unwrap();
        let migration = |id: &str| {
            migrations
                .iter()
                .find(|migration| migration.id() == id)
                .unwrap_or_else(|| panic!("{id} is registered"))
                .clone()
        };
        migration(items::QUALITY_MIGRATION)
            .down(&*db)
            .await
            .unwrap();
        migration(items::MIGRATION).down(&*db).await.unwrap();
        items::check_rolled_back(&*db, true).await;

        migration(items::MIGRATION).up(&*db).await.unwrap();
        migration(items::QUALITY_MIGRATION).up(&*db).await.unwrap();
        let liked = items::rows(&*db, "liked_items", &["id", "media_type", "data"]).await;
        assert_eq!(liked.len(), 3);
        assert!(liked.iter().all(|row| row["media_type"] == "TRACK"));
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn test_api_sources_column_migration() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let qobuz = ApiSource::register("Qobuz", "Qobuz");

        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();

        migrate_library_sqlite_until(
            &*db,
            Some("2025-05-31-110603_update_api_source_id_structure"),
        )
        .await
        .unwrap();

        // Insert test data
        db.exec_raw(
            "
            INSERT INTO artists (id, title, cover) VALUES
                (1, 'title1', ''),
                (2, 'title2', ''),
                (3, 'title3', ''),
                (4, 'title4', '');
            INSERT INTO albums (id, artist_id, title, date_released, date_added, artwork, directory, blur) VALUES
                (1, 1, 'title1', '2022-01-01', '2022-01-01', '', '', 0),
                (2, 2, 'title2', '2022-01-01', '2022-01-01', '', '', 0),
                (3, 3, 'title3', '2022-01-01', '2022-01-01', '', '', 0),
                (4, 4, 'title4', '2022-01-01', '2022-01-01', '', '', 0);
            INSERT INTO tracks (id, album_id, number, title, duration, file, format, source) VALUES
                (1, 1, 1, 'title1', 10, 'file1', 'FLAC', 'LOCAL'),
                (2, 2, 2, 'title2', 13, 'file2', 'FLAC', 'LOCAL'),
                (3, 3, 3, 'title3', 19, 'file3', 'FLAC', 'LOCAL'),
                (4, 4, 4, 'title4', 15, 'file4', 'FLAC', 'LOCAL'),
                (6, 4, 4, 'title4', 15, NULL, 'SOURCE', 'LOCAL');

            INSERT INTO api_sources (entity_type, entity_id, source, source_id) VALUES
                ('artists', 1, 'Tidal', 'art123'),
                ('artists', 1, 'Qobuz', 'art456'),
                ('artists', 2, 'Tidal', 'art789'),
                ('artists', 3, 'Qobuz', 'art101112');
            INSERT INTO api_sources (entity_type, entity_id, source, source_id) VALUES
                ('albums', 1, 'Tidal', 'alb123'),
                ('albums', 1, 'Qobuz', 'alb456'),
                ('albums', 2, 'Tidal', 'alb789'),
                ('albums', 3, 'Qobuz', 'alb101112');
            INSERT INTO api_sources (entity_type, entity_id, source, source_id) VALUES
                ('tracks', 1, 'Tidal', '123'),
                ('tracks', 1, 'Qobuz', '456'),
                ('tracks', 2, 'Tidal', '789'),
                ('tracks', 3, 'Qobuz', '101112'),
                ('tracks', 6, 'Tidal', '123'),
                ('tracks', 6, 'Qobuz', '123');
        ",
        )
        .await
        .unwrap();

        // Run the migration
        migrate_library_sqlite(&*db).await.unwrap();

        // Verify artists migration
        let artists = db
            .select("artists")
            .columns(&["api_sources"])
            .execute(&*db)
            .await
            .unwrap();

        assert_eq!(artists.len(), 4);
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                artists[0].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
                .with_api_id(ApiId {
                    source: tidal.clone(),
                    id: Id::String("art123".into())
                })
                .with_api_id(ApiId {
                    source: qobuz.clone(),
                    id: Id::String("art456".into())
                })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                artists[1].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: tidal.clone(),
                id: Id::String("art789".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                artists[2].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: qobuz.clone(),
                id: Id::String("art101112".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                artists[3].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
        );

        // Verify albums migration
        let albums = db
            .select("albums")
            .columns(&["api_sources"])
            .execute(&*db)
            .await
            .unwrap();

        assert_eq!(albums.len(), 4);
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                albums[0].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
                .with_api_id(ApiId {
                    source: tidal.clone(),
                    id: Id::String("alb123".into())
                })
                .with_api_id(ApiId {
                    source: qobuz.clone(),
                    id: Id::String("alb456".into())
                })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                albums[1].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: tidal.clone(),
                id: Id::String("alb789".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                albums[2].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: qobuz.clone(),
                id: Id::String("alb101112".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                albums[3].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
        );

        // Verify tracks migration
        let tracks = db
            .select("tracks")
            .columns(&["id", "api_sources"])
            .sort("id", switchy_database::query::SortDirection::Asc)
            .execute(&*db)
            .await
            .unwrap();

        assert_eq!(tracks.len(), 5);
        assert_eq!(
            tracks
                .iter()
                .filter_map(|x| x.get("id").and_then(|x| x.as_u64()))
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 6]
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[0].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
                .with_api_id(ApiId {
                    source: tidal.clone(),
                    id: Id::String("123".into())
                })
                .with_api_id(ApiId {
                    source: qobuz.clone(),
                    id: Id::String("456".into())
                })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[1].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: tidal.clone(),
                id: Id::String("789".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[2].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default().with_api_id(ApiId {
                source: qobuz.clone(),
                id: Id::String("101112".into())
            })
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[3].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
        );
        assert_eq!(
            <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                tracks[4].get("api_sources").unwrap()
            )
            .unwrap(),
            ApiSources::default()
                .with_api_id(ApiId {
                    source: tidal.clone(),
                    id: Id::String("123".into())
                })
                .with_api_id(ApiId {
                    source: qobuz.clone(),
                    id: Id::String("123".into())
                })
        );
    }

    /// The migration that makes a local track's file its identity, on a library
    /// that has every other one.
    async fn before_track_identity(
        db: &dyn switchy_database::Database,
    ) -> std::sync::Arc<dyn switchy_schema::migration::Migration<'static> + 'static> {
        migrate_library_sqlite(db).await.unwrap();
        let migration = get_sqlite_library_migrations()
            .await
            .unwrap()
            .into_iter()
            .find(|migration| migration.id() == identity::MIGRATION)
            .expect("track identity migration is registered");
        migration.down(db).await.unwrap();
        migration
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn tracks_of_one_file_are_merged_sqlx() {
        let db = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let migration = before_track_identity(&*db).await;
        identity::check_duplicates_are_merged(&*db, &*migration).await;
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn tracks_of_one_file_are_merged_rusqlite() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        let migration = before_track_identity(&*db).await;
        identity::check_duplicates_are_merged(&*db, &*migration).await;
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn songs_of_renumbered_files_stay_themselves() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        let migration = before_track_identity(&*db).await;
        identity::check_renumbered_files_keep_their_songs(&*db, &*migration).await;
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn a_big_library_of_duplicates_is_merged() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        let migration = before_track_identity(&*db).await;
        identity::check_a_big_library_is_merged(&*db, &*migration).await;
    }

    #[test_log::test(switchy_async::test)]
    #[serial_test::serial]
    async fn a_library_without_duplicates_stays() {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        let migration = before_track_identity(&*db).await;
        identity::check_a_library_without_duplicates_stays(&*db, &*migration).await;
    }
}

/// Library migrations against a real `PostgreSQL` server.
///
/// Gated on `POSTGRES_TEST_URL`; each test creates its own database there and
/// returns early when the variable is unset.
#[cfg(feature = "postgres")]
#[cfg(test)]
mod postgres_tests {
    use crate::audio_zone_sessions_fixtures as zones;
    use crate::media_items_fixtures as items;
    use crate::track_identity_fixtures as identity;
    use crate::video_library_fixtures as fixtures;
    use moosicbox_json_utils::ToValueType;
    use moosicbox_music_models::{
        ApiSource, ApiSources,
        id::{ApiId, Id},
    };
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use switchy_database::{
        Database, DatabaseValue,
        query::{FilterableQuery as _, SortDirection},
    };
    use switchy_database_connection::{Credentials, init_postgres_sqlx};

    use super::*;

    async fn fresh_database(name: &str) -> Option<Box<dyn Database>> {
        let url = std::env::var("POSTGRES_TEST_URL").ok()?;
        let admin = Credentials::from_url(&url).unwrap();
        let creds = Credentials::new(
            admin.host().to_string(),
            admin.port(),
            name.to_string(),
            admin.user().to_string(),
            admin.password().map(ToString::to_string),
        );
        let admin = init_postgres_sqlx(admin).await.unwrap();
        admin
            .exec_raw(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
            .await
            .unwrap();
        admin
            .exec_raw(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        Some(init_postgres_sqlx(creds).await.unwrap())
    }

    async fn api_sources(db: &dyn Database, table: &str) -> Vec<(u64, ApiSources)> {
        db.select(table)
            .columns(&["id", "api_sources"])
            .sort("id", SortDirection::Asc)
            .execute(db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.get("id").unwrap().as_u64().unwrap(),
                    <DatabaseValue as ToValueType<ApiSources>>::to_value_type(
                        row.get("api_sources").unwrap(),
                    )
                    .unwrap(),
                )
            })
            .collect()
    }

    fn sources(ids: &[(&ApiSource, &str)]) -> ApiSources {
        ids.iter()
            .fold(ApiSources::default(), |sources, (source, id)| {
                sources.with_api_id(ApiId {
                    source: (*source).clone(),
                    id: Id::String((*id).to_string()),
                })
            })
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn session_zones_are_kept_with_the_sessions() {
        let Some(db) = fresh_database("moosicbox_schema_session_zones").await else {
            return;
        };

        migrate_library_postgres_until(&*db, Some(zones::PREVIOUS_MIGRATION))
            .await
            .unwrap();
        zones::seed(&*db).await;

        migrate_library_postgres_until(&*db, None).await.unwrap();
        zones::check(&*db).await;

        let migrations = get_postgres_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-27-120000_drop_audio_zone_sessions")
            .unwrap();
        assert!(migration.is_transactional());
        migration.down(&*db).await.unwrap();
        zones::check_rolled_back(&*db).await;
        migration.up(&*db).await.unwrap();
        zones::check(&*db).await;
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn library_migrations_are_idempotent() {
        let Some(db) = fresh_database("moosicbox_schema_idempotent").await else {
            return;
        };

        migrate_library_postgres(&*db).await.unwrap();
        migrate_library_postgres(&*db).await.unwrap();
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn yt_config_table_is_dropped() {
        let Some(db) = fresh_database("moosicbox_schema_drop_yt_config").await else {
            return;
        };

        migrate_library_postgres_until(&*db, Some("2026-12-05-200100_create_excluded_files"))
            .await
            .unwrap();
        assert!(db.table_exists("yt_config").await.unwrap());
        db.exec_raw(
            "
            INSERT INTO yt_config (access_token, user_id, user_email, user_public_id)
                VALUES ('token', 1, 'user@example.com', 'public');
            ",
        )
        .await
        .unwrap();

        migrate_library_postgres(&*db).await.unwrap();
        assert!(!db.table_exists("yt_config").await.unwrap());

        let migrations = get_postgres_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-06-120000_drop_yt_config_table")
            .expect("drop yt_config migration is registered");
        migration.down(&*db).await.unwrap();
        assert!(db.table_exists("yt_config").await.unwrap());
        migration.up(&*db).await.unwrap();
        assert!(!db.table_exists("yt_config").await.unwrap());
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn download_task_outcomes_are_added_and_dropped() {
        let Some(db) = fresh_database("moosicbox_schema_download_task_outcomes").await else {
            return;
        };

        migrate_library_postgres(&*db).await.unwrap();
        assert!(db.column_exists("download_tasks", "outcome").await.unwrap());

        let migrations = get_postgres_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-26-120000_add_download_task_outcomes")
            .expect("download task outcomes migration is registered");
        migration.down(&*db).await.unwrap();
        assert!(!db.column_exists("download_tasks", "outcome").await.unwrap());
        migration.up(&*db).await.unwrap();
        assert!(db.column_exists("download_tasks", "outcome").await.unwrap());
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn unfinished_download_tasks_have_failed_and_files_are_one_tracks() {
        let Some(db) = fresh_database("moosicbox_schema_download_files").await else {
            return;
        };
        migrate_library_postgres_until(&*db, Some("2026-12-26-120000_add_download_task_outcomes"))
            .await
            .unwrap();
        db.exec_raw(crate::download_task_fixtures::UNFINISHED_DOWNLOAD_TASKS)
            .await
            .unwrap();

        migrate_library_postgres(&*db).await.unwrap();
        crate::download_task_fixtures::check_unfinished_download_tasks(&*db).await;

        let migrations = get_postgres_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-26-180000_add_download_files")
            .expect("download files migration is registered");
        migration.down(&*db).await.unwrap();
        assert!(!db.table_exists("download_files").await.unwrap());
        migration.up(&*db).await.unwrap();
        crate::download_task_fixtures::check_unfinished_download_tasks(&*db).await;
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn download_task_qualities_are_renamed_to_tiers() {
        let Some(db) = fresh_database("moosicbox_schema_download_task_qualities").await else {
            return;
        };

        migrate_library_postgres_until(&*db, Some("2026-12-06-120000_drop_yt_config_table"))
            .await
            .unwrap();
        db.exec_raw(crate::download_task_fixtures::LEGACY_DOWNLOAD_TASKS)
            .await
            .unwrap();

        migrate_library_postgres(&*db).await.unwrap();
        assert_eq!(
            crate::download_task_fixtures::download_task_qualities(&*db).await,
            crate::download_task_fixtures::migrated_download_tasks()
        );

        db.exec_raw(crate::download_task_fixtures::STANDARD_DOWNLOAD_TASKS)
            .await
            .unwrap();
        let migrations = get_postgres_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == "2026-12-06-130000_rename_download_task_qualities")
            .expect("download task quality migration is registered");
        migration.down(&*db).await.unwrap();
        let mut legacy = crate::download_task_fixtures::legacy_download_tasks();
        legacy.push(("LOW".to_string(), "/m/5.mp3".to_string()));
        legacy.sort();
        assert_eq!(
            crate::download_task_fixtures::download_task_qualities(&*db).await,
            legacy
        );
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn legacy_track_rows_migrate_to_tagged_media_items() {
        let Some(db) = fresh_database("moosicbox_schema_media_items").await else {
            return;
        };
        items::register_sources();
        migrate_library_postgres_until(&*db, Some(items::PREVIOUS_MIGRATION))
            .await
            .unwrap();
        items::seed(&*db).await;
        // The fixture rows came with their ids: move the sequences past them, as a
        // database that wrote them would have
        for table in [
            "session_playlist_tracks",
            "playlist_tracks",
            "liked_tracks",
            "play_history",
        ] {
            db.exec_raw(&format!(
                "SELECT setval(pg_get_serial_sequence('{table}', 'id'), (SELECT MAX(id) FROM {table}))"
            ))
            .await
            .unwrap();
        }

        migrate_library_postgres(&*db).await.unwrap();
        items::check(&*db, true).await;
        assert_eq!(
            items::qualities(&*db).await,
            vec![(json!("HIGHEST"), json!("NONE")); 2]
        );
        migrate_library_postgres(&*db).await.unwrap();
        items::check(&*db, true).await;

        // The renamed tables keep their id sequences
        let id = db
            .insert("liked_items")
            .value("media_type", "VIDEO")
            .value("media_id", "v2")
            .value("api_source", "YouTube")
            .value("data", "{}")
            .execute(&*db)
            .await
            .unwrap()
            .id()
            .and_then(|id| id.as_u64())
            .unwrap();
        assert_eq!(id, 4);
        db.delete("liked_items")
            .where_eq("id", id)
            .execute(&*db)
            .await
            .unwrap();

        items::add_videos(&*db).await;
        let migrations = get_postgres_library_migrations().await.unwrap();
        let migration = |id: &str| {
            migrations
                .iter()
                .find(|migration| migration.id() == id)
                .unwrap_or_else(|| panic!("{id} is registered"))
                .clone()
        };
        migration(items::QUALITY_MIGRATION)
            .down(&*db)
            .await
            .unwrap();
        migration(items::MIGRATION).down(&*db).await.unwrap();
        items::check_rolled_back(&*db, true).await;

        migration(items::MIGRATION).up(&*db).await.unwrap();
        migration(items::QUALITY_MIGRATION).up(&*db).await.unwrap();
        let liked = items::rows(&*db, "liked_items", &["id", "media_type", "data"]).await;
        assert_eq!(liked.len(), 3);
        assert!(liked.iter().all(|row| row["media_type"] == "TRACK"));
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn video_library_tables_are_created() {
        let Some(db) = fresh_database("moosicbox_schema_video_library").await else {
            return;
        };

        migrate_library_postgres_until(&*db, Some(fixtures::PREVIOUS_MIGRATION))
            .await
            .unwrap();
        for table in fixtures::TABLES {
            assert!(!db.table_exists(table).await.unwrap(), "{table}");
        }

        migrate_library_postgres(&*db).await.unwrap();
        fixtures::seed(&*db).await;
        fixtures::check(&*db).await;
        fixtures::check_positions_are_unique(&*db).await;

        let migrations = get_postgres_library_migrations().await.unwrap();
        let migration = migrations
            .iter()
            .find(|migration| migration.id() == fixtures::MIGRATION)
            .expect("video library migration is registered");
        migration.down(&*db).await.unwrap();
        for table in fixtures::TABLES {
            assert!(!db.table_exists(table).await.unwrap(), "{table}");
        }
        assert_eq!(
            fixtures::api_source_rows(&*db).await,
            vec![("tracks".to_string(), "t1".to_string())]
        );
        migration.up(&*db).await.unwrap();
        db.delete("api_sources").execute(&*db).await.unwrap();
        fixtures::seed(&*db).await;
        fixtures::check(&*db).await;
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn tidal_and_qobuz_ids_move_to_api_sources() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let qobuz = ApiSource::register("Qobuz", "Qobuz");

        let Some(db) = fresh_database("moosicbox_schema_api_sources").await else {
            return;
        };

        migrate_library_postgres_until(
            &*db,
            Some("2024-09-16-113743_fix_ids_on_download_tasks_table"),
        )
        .await
        .unwrap();

        db.exec_raw(
            "
            INSERT INTO artists (id, title, cover, tidal_id, qobuz_id) VALUES
                (1, 'title1', '', 123, 456),
                (2, 'title2', '', 789, NULL),
                (3, 'title3', '', NULL, 101112),
                (4, 'title4', '', NULL, NULL);
            INSERT INTO albums (id, artist_id, title, date_released, date_added, artwork, directory, blur, tidal_id, qobuz_id) VALUES
                (1, 1, 'title1', '2022-01-01', '2022-01-01', '', '', 0, 1123, 'alb456'),
                (2, 2, 'title2', '2022-01-01', '2022-01-01', '', '', 0, 1789, NULL),
                (3, 3, 'title3', '2022-01-01', '2022-01-01', '', '', 0, NULL, 'alb101112'),
                (4, 4, 'title4', '2022-01-01', '2022-01-01', '', '', 0, NULL, NULL);
            INSERT INTO tracks (id, album_id, number, title, duration, file, format, source, tidal_id, qobuz_id) VALUES
                (1, 1, 1, 'title1', 10, 'file1', 'FLAC', 'LOCAL', 123, 456),
                (2, 2, 2, 'title2', 13, 'file2', 'FLAC', 'LOCAL', 789, NULL),
                (3, 3, 3, 'title3', 19, 'file3', 'FLAC', 'LOCAL', NULL, 101112),
                (4, 4, 4, 'title4', 15, 'file4', 'FLAC', 'LOCAL', NULL, NULL),
                (5, 4, 4, 'title4', 15, NULL, 'SOURCE', 'TIDAL', 123, NULL),
                (6, 4, 4, 'title4', 15, NULL, 'SOURCE', 'TIDAL', NULL, 123);
            INSERT INTO session_playlist_tracks (session_playlist_id, track_id, type, data) VALUES
                (1, '5', 'LIBRARY', NULL),
                (1, '5', 'Library', NULL),
                (1, '42', 'TIDAL', '{\"apiSource\":\"TIDAL\"}');
            ",
        )
        .await
        .unwrap();

        // Up to the migration before the queue rows become media items (checked by
        // `legacy_track_rows_migrate_to_tagged_media_items`)
        migrate_library_postgres_until(&*db, Some(crate::media_items_fixtures::PREVIOUS_MIGRATION))
            .await
            .unwrap();

        assert_eq!(
            api_sources(&*db, "artists").await,
            vec![
                (1, sources(&[(&tidal, "123"), (&qobuz, "456")])),
                (2, sources(&[(&tidal, "789")])),
                (3, sources(&[(&qobuz, "101112")])),
                (4, ApiSources::default()),
            ]
        );
        assert_eq!(
            api_sources(&*db, "albums").await,
            vec![
                (1, sources(&[(&tidal, "1123"), (&qobuz, "alb456")])),
                (2, sources(&[(&tidal, "1789")])),
                (3, sources(&[(&qobuz, "alb101112")])),
                (4, ApiSources::default()),
            ]
        );
        // Tracks 5 and 6 only differed by their ids, so they merge into 6.
        assert_eq!(
            api_sources(&*db, "tracks").await,
            vec![
                (1, sources(&[(&tidal, "123"), (&qobuz, "456")])),
                (2, sources(&[(&tidal, "789")])),
                (3, sources(&[(&qobuz, "101112")])),
                (4, ApiSources::default()),
                (6, sources(&[(&qobuz, "123"), (&tidal, "123")])),
            ]
        );

        let track_source = db
            .select("tracks")
            .columns(&["source"])
            .where_eq("id", 6_i64)
            .execute_first(&*db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            track_source.get("source").unwrap().as_str(),
            Some("API:Tidal")
        );

        let session_tracks = db
            .select("session_playlist_tracks")
            .columns(&["track_id", "type", "data"])
            .sort("id", SortDirection::Asc)
            .execute(&*db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.get("track_id").unwrap().as_str().unwrap().to_string(),
                    row.get("type").unwrap().as_str().unwrap().to_string(),
                    row.get("data").unwrap().as_str().map(ToString::to_string),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            session_tracks,
            vec![
                ("6".to_string(), "Library".to_string(), None),
                ("6".to_string(), "Library".to_string(), None),
                (
                    "42".to_string(),
                    "Tidal".to_string(),
                    Some("{\"apiSource\":\"Tidal\"}".to_string())
                ),
            ]
        );
    }

    /// A library in a new database called `name` with every migration but the one
    /// that makes a local track's file its identity, and that one.
    async fn before_track_identity(
        name: &str,
    ) -> Option<(
        Box<dyn Database>,
        std::sync::Arc<dyn switchy_schema::migration::Migration<'static> + 'static>,
    )> {
        let db = fresh_database(name).await?;
        migrate_library_postgres(&*db).await.unwrap();
        let migration = get_postgres_library_migrations()
            .await
            .unwrap()
            .into_iter()
            .find(|migration| migration.id() == identity::MIGRATION)
            .expect("track identity migration is registered");
        migration.down(&*db).await.unwrap();
        Some((db, migration))
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn tracks_of_one_file_are_merged() {
        if let Some((db, migration)) = before_track_identity("moosicbox_schema_one_file").await {
            identity::check_duplicates_are_merged(&*db, &*migration).await;
        }
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn songs_of_renumbered_files_stay_themselves() {
        if let Some((db, migration)) = before_track_identity("moosicbox_schema_moved").await {
            identity::check_renumbered_files_keep_their_songs(&*db, &*migration).await;
        }
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn a_big_library_of_duplicates_is_merged() {
        if let Some((db, migration)) = before_track_identity("moosicbox_schema_big").await {
            identity::check_a_big_library_is_merged(&*db, &*migration).await;
        }
    }

    #[test_log::test(tokio::test)]
    #[serial_test::serial]
    async fn a_library_without_duplicates_stays() {
        if let Some((db, migration)) = before_track_identity("moosicbox_schema_no_dup").await {
            identity::check_a_library_without_duplicates_stays(&*db, &*migration).await;
        }
    }
}
