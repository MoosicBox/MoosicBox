//! Runs in a transaction that the caller began.

#![cfg(all(feature = "code", feature = "raw-sql"))]

mod common;

use std::sync::{Arc, Mutex};

use common::{TABLE, applied, creates, databases, runner, runner_of, turso};
use switchy_database::Database;
use switchy_schema::{
    MigrationError,
    discovery::code::CodeMigration,
    runner::{MigrationHooks, RollbackStrategy},
    version::VersionTracker,
};

const LOCK: &str = "__switchy_migrations_lock";

/// The table that version 0.6.0 made, after `001` failed once and then ran.
async fn create_earlier_table(db: &dyn Database) {
    let unknown = "0".repeat(64);
    for sql in [
        format!(
            "CREATE TABLE {TABLE} (
                id TEXT NOT NULL,
                run_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                finished_on TIMESTAMP,
                up_checksum VARCHAR(64) NOT NULL,
                down_checksum VARCHAR(64) NOT NULL,
                status TEXT NOT NULL,
                failure_reason TEXT
            )"
        ),
        format!(
            "INSERT INTO {TABLE} VALUES
                ('001', '2026-01-01 00:00:00', NULL, '{unknown}', '{unknown}', 'completed', NULL),
                ('001', '2026-01-02 00:00:00', NULL, '{unknown}', '{unknown}', 'completed', NULL)"
        ),
        "CREATE TABLE t_001 (id INTEGER)".to_string(),
    ] {
        db.exec_raw(&sql).await.unwrap();
    }
    db.clear_connection_cache().await;
}

async fn has_order(db: &dyn Database) -> bool {
    db.column_exists(TABLE, "run_order").await.unwrap()
}

async fn records(db: &dyn Database) -> usize {
    db.select(TABLE).execute(db).await.unwrap().len()
}

#[switchy_async::test]
async fn everything_is_there_once_the_caller_commits() {
    let directory = tempfile::tempdir().unwrap();
    for (name, db) in databases(directory.path(), "switchy_schema_callers_commit").await {
        let db = &*db;
        let runner = runner(&["001", "002"]);

        let tx = db.begin_transaction().await.unwrap();
        runner.run(&*tx).await.unwrap();
        assert_eq!(applied(&runner, &*tx).await, ["001", "002"], "{name}");
        // Again, with nothing to do
        runner.run(&*tx).await.unwrap();
        tx.commit().await.unwrap();

        db.clear_connection_cache().await;
        assert_eq!(applied(&runner, db).await, ["001", "002"], "{name}");
        assert!(db.table_exists("t_002").await.unwrap(), "{name}");
        assert!(!db.table_exists(LOCK).await.unwrap(), "{name}");

        let tx = db.begin_transaction().await.unwrap();
        runner.rollback(&*tx, RollbackStrategy::Last).await.unwrap();
        tx.commit().await.unwrap();
        db.clear_connection_cache().await;
        assert_eq!(applied(&runner, db).await, ["001"], "{name}");
        assert!(!db.table_exists("t_002").await.unwrap(), "{name}");
        assert!(!db.table_exists(LOCK).await.unwrap(), "{name}");
    }
}

#[switchy_async::test]
async fn nothing_is_there_when_the_caller_rolls_back() {
    let directory = tempfile::tempdir().unwrap();
    for (name, db) in databases(directory.path(), "switchy_schema_callers_back").await {
        let db = &*db;
        let tx = db.begin_transaction().await.unwrap();
        runner(&["001"]).run(&*tx).await.unwrap();
        tx.rollback().await.unwrap();
        db.clear_connection_cache().await;
        for table in ["t_001", TABLE, LOCK] {
            assert!(!db.table_exists(table).await.unwrap(), "{name}: {table}");
        }
    }
}

#[switchy_async::test]
async fn an_earlier_table_is_upgraded_with_the_rest() {
    let directory = tempfile::tempdir().unwrap();
    for (name, db) in databases(directory.path(), "switchy_schema_callers_earlier").await {
        let db = &*db;
        create_earlier_table(db).await;

        let failing = runner_of([
            creates("001"),
            creates("002"),
            // It's there already
            CodeMigration::new(
                "003".to_string(),
                Box::new("CREATE TABLE t_002 (id INTEGER)".to_string()),
                None,
            ),
        ]);
        let tx = db.begin_transaction().await.unwrap();
        let error = failing.run(&*tx).await.unwrap_err();
        assert!(
            matches!(error, MigrationError::Database(_)),
            "{name}: {error:?}"
        );
        tx.rollback().await.unwrap();
        db.clear_connection_cache().await;
        // Not even the failure is recorded
        assert_eq!(records(db).await, 2, "{name}");
        assert!(!has_order(db).await, "{name}");
        assert!(!db.table_exists("t_002").await.unwrap(), "{name}");

        let runner = runner(&["001", "002"]);
        let tx = db.begin_transaction().await.unwrap();
        runner.run(&*tx).await.unwrap();
        tx.commit().await.unwrap();
        db.clear_connection_cache().await;
        assert_eq!(records(db).await, 2, "{name}");
        assert!(has_order(db).await, "{name}");
        assert_eq!(applied(&runner, db).await, ["001", "002"], "{name}");
        assert!(!db.table_exists(LOCK).await.unwrap(), "{name}");
    }
}

#[switchy_async::test]
async fn the_table_alone_is_upgraded_in_the_callers_transaction() {
    let directory = tempfile::tempdir().unwrap();
    let db = &*turso(directory.path()).await;
    create_earlier_table(db).await;
    let tracker = VersionTracker::new();

    let tx = db.begin_transaction().await.unwrap();
    tracker.ensure_table_exists(&*tx).await.unwrap();
    tx.rollback().await.unwrap();
    db.clear_connection_cache().await;
    assert!(!has_order(db).await);

    let tx = db.begin_transaction().await.unwrap();
    tracker.ensure_table_exists(&*tx).await.unwrap();
    tx.commit().await.unwrap();
    db.clear_connection_cache().await;
    assert!(has_order(db).await);
    assert_eq!(records(db).await, 1);
}

#[switchy_async::test]
async fn a_migration_that_opted_out_is_not_run() {
    let directory = tempfile::tempdir().unwrap();
    for (name, db) in databases(directory.path(), "switchy_schema_callers_out").await {
        let db = &*db;
        let errors = Arc::new(Mutex::new(vec![]));
        let seen = Arc::clone(&errors);
        let runner =
            runner_of([creates("001").with_transactional(false)]).with_hooks(MigrationHooks {
                on_error: Some(Box::new(move |id, _| {
                    seen.lock().unwrap().push(id.to_string());
                })),
                ..MigrationHooks::default()
            });

        let tx = db.begin_transaction().await.unwrap();
        let error = runner.run(&*tx).await.unwrap_err();
        assert!(
            matches!(&error, MigrationError::Validation(x) if x.contains("'001'")),
            "{name}: {error:?}"
        );
        tx.rollback().await.unwrap();
        assert_eq!(*errors.lock().unwrap(), ["001"], "{name}");

        db.clear_connection_cache().await;
        assert!(!db.table_exists("t_001").await.unwrap(), "{name}");
        runner.run(db).await.unwrap();
        assert!(db.table_exists("t_001").await.unwrap(), "{name}");
    }
}
