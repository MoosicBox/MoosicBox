//! Tables that earlier versions made.

#![cfg(all(feature = "code", feature = "raw-sql"))]

mod common;

use common::{TABLE, applied, databases, runner};
use switchy_database::Database;
use switchy_schema::{
    migration::MigrationStatus,
    runner::{ChecksumConfig, RollbackStrategy},
    version::VersionTracker,
};

/// Make the table that version 0.6.0 made, with a row for every attempt.
async fn create_earlier_table(db: &dyn Database) {
    db.exec_raw(&format!(
        "CREATE TABLE {TABLE} (
            id TEXT NOT NULL,
            run_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
            finished_on TIMESTAMP,
            up_checksum VARCHAR(64) NOT NULL,
            down_checksum VARCHAR(64) NOT NULL,
            status TEXT NOT NULL,
            failure_reason TEXT
        )"
    ))
    .await
    .unwrap();
    let unknown = "0".repeat(64);
    for (id, run_on, status, reason) in [
        // It failed once, and updating the record later changed both rows
        ("001", "2026-01-01 00:00:00", "completed", "NULL"),
        ("001", "2026-01-02 00:00:00", "completed", "NULL"),
        // Run in the same second, the later one first
        ("004", "2026-01-03 00:00:00", "completed", "NULL"),
        ("003", "2026-01-03 00:00:00", "completed", "NULL"),
        ("002", "2026-01-04 00:00:00", "completed", "NULL"),
        ("005", "2026-01-05 00:00:00", "failed", "'first'"),
        ("005", "2026-01-06 00:00:00", "failed", "'second'"),
    ] {
        db.exec_raw(&format!(
            "INSERT INTO {TABLE} VALUES
                ('{id}', '{run_on}', '{run_on}', '{unknown}', '{unknown}', '{status}', {reason})"
        ))
        .await
        .unwrap();
    }
    for id in ["001", "002", "003", "004"] {
        db.exec_raw(&format!("CREATE TABLE t_{id} (id INTEGER)"))
            .await
            .unwrap();
    }
    db.clear_connection_cache().await;
}

#[switchy_async::test]
async fn an_earlier_table_is_upgraded_and_its_duplicates_are_merged() {
    let directory = tempfile::tempdir().unwrap();
    let ids = ["001", "002", "003", "004", "005"];
    for (name, db) in databases(directory.path(), "switchy_schema_earlier").await {
        let db = &*db;
        create_earlier_table(db).await;
        let runner = runner(&ids);
        let order = ["002", "003", "004", "001"];

        // Reading works before the upgrade, and changes nothing
        assert_eq!(applied(&runner, db).await, ids[..4], "{name}");
        assert_eq!(runner.plan(db).await.unwrap(), ["005"], "{name}");
        assert_eq!(
            runner
                .plan_rollback(db, &RollbackStrategy::All)
                .await
                .unwrap(),
            order,
            "{name}"
        );
        assert_eq!(db.select(TABLE).execute(db).await.unwrap().len(), 7);

        // Twice, since the second time there's nothing left to do
        let tracker = VersionTracker::new();
        for _ in 0..2 {
            tracker.ensure_table_exists(db).await.unwrap();
            assert_eq!(
                db.select(TABLE).execute(db).await.unwrap().len(),
                5,
                "{name}"
            );
        }
        let failed = tracker
            .get_migration_status(db, "005")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed.status, MigrationStatus::Failed, "{name}");
        assert_eq!(failed.failure_reason.as_deref(), Some("second"), "{name}");
        let first = tracker
            .get_migration_status(db, "001")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.run_on.to_string(), "2026-01-02 00:00:00", "{name}");

        // The database keeps an ID from being there twice
        let unknown = "0".repeat(64);
        let again = db
            .exec_raw(&format!(
                "INSERT INTO {TABLE} (id, up_checksum, down_checksum, status)
                    VALUES ('001', '{unknown}', '{unknown}', 'completed')"
            ))
            .await;
        assert!(again.is_err(), "{name}");

        runner.run(db).await.unwrap();
        assert_eq!(
            runner
                .plan_rollback(db, &RollbackStrategy::All)
                .await
                .unwrap(),
            [&["005"][..], &order].concat(),
            "{name}"
        );
        runner.rollback(db, RollbackStrategy::All).await.unwrap();
        assert!(applied(&runner, db).await.is_empty(), "{name}");
    }
}

#[switchy_async::test]
async fn rows_that_an_earlier_version_adds_come_last() {
    let directory = tempfile::tempdir().unwrap();
    let db = &*common::sqlite(directory.path()).await;
    runner(&["002"]).run(db).await.unwrap();
    let unknown = "0".repeat(64);
    db.exec_raw(&format!(
        "INSERT INTO {TABLE} (id, up_checksum, down_checksum, status)
            VALUES ('001', '{unknown}', '{unknown}', 'completed')"
    ))
    .await
    .unwrap();

    let runner = runner(&["001", "002", "003"]);
    runner.run(db).await.unwrap();
    assert_eq!(
        runner
            .plan_rollback(db, &RollbackStrategy::All)
            .await
            .unwrap(),
        ["003", "001", "002"]
    );
}

/// The first version had only `name` and `run_on`.
#[switchy_async::test]
async fn the_oldest_table_is_upgraded() {
    let directory = tempfile::tempdir().unwrap();
    for (name, db) in databases(directory.path(), "switchy_schema_oldest").await {
        if name == "duckdb" {
            // It can't add columns that are `NOT NULL`, which that upgrade always did
            continue;
        }
        let db = &*db;
        for sql in [
            format!(
                "CREATE TABLE {TABLE} (
                    name TEXT NOT NULL,
                    run_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
                )"
            ),
            format!(
                "INSERT INTO {TABLE} VALUES
                    ('002', '2023-01-01 00:00:00'),
                    ('001', '2023-01-02 00:00:00')"
            ),
            "CREATE TABLE t_001 (id INTEGER)".to_string(),
            "CREATE TABLE t_002 (id INTEGER)".to_string(),
        ] {
            db.exec_raw(&sql).await.unwrap();
        }
        db.clear_connection_cache().await;

        let runner = runner(&["001", "002", "003"]);
        assert_eq!(runner.plan(db).await.unwrap(), ["003"], "{name}");
        runner.run(db).await.unwrap();
        assert_eq!(applied(&runner, db).await, ["001", "002", "003"], "{name}");
        assert_eq!(
            runner
                .plan_rollback(db, &RollbackStrategy::All)
                .await
                .unwrap(),
            ["003", "001", "002"],
            "{name}"
        );
        assert!(runner.validate_checksums(db).await.unwrap().is_empty());
        runner.rollback(db, RollbackStrategy::All).await.unwrap();
        assert_eq!(applied(&runner, db).await.len(), 0, "{name}");
    }
}

#[switchy_async::test]
async fn unknown_checksums_are_no_mismatch() {
    let directory = tempfile::tempdir().unwrap();
    let db = &*common::sqlite(directory.path()).await;
    let runner = runner(&["001", "002"]).with_checksum_config(ChecksumConfig {
        require_validation: true,
    });
    runner.mark_migration_completed(db, "001").await.unwrap();
    let record = VersionTracker::new()
        .get_migration_status(db, "001")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.up_checksum, None);
    assert_eq!(record.down_checksum, None);

    runner.run(db).await.unwrap();
    assert_eq!(applied(&runner, db).await, ["001", "002"]);
    // A known one is still compared
    db.update(TABLE)
        .value("up_checksum", "1".repeat(64))
        .execute(db)
        .await
        .unwrap();
    assert_eq!(runner.validate_checksums(db).await.unwrap().len(), 2);
}
