//! Several runners at the same database.

#![cfg(all(feature = "code", feature = "raw-sql"))]

mod common;

use std::time::Duration;

use common::{TABLE, applied, creates, postgres, postgres_again, runner, runner_of, sqlite};
use switchy_database::Database;
use switchy_schema::{
    MigrationError,
    discovery::code::CodeMigration,
    lock::LockConfig,
    runner::{MigrationRunner, RollbackStrategy},
};

const LOCK: &str = "__switchy_migrations_lock";

fn quick(runner: MigrationRunner<'static>) -> MigrationRunner<'static> {
    runner.with_lock_config(LockConfig {
        timeout: Duration::from_secs(2),
        stale_after: Duration::from_millis(500),
    })
}

/// Pretend that a runner crashed while it had the lock.
async fn leave_lock(db: &dyn Database) {
    runner(&[]).run(db).await.unwrap();
    db.insert(LOCK)
        .value("id", 1_i64)
        .value("owner", "crashed")
        .value("renewals", 3_i64)
        .execute(db)
        .await
        .unwrap();
}

/// Run the same migrations from several connections at once.
async fn check_all_run_once(databases: Vec<Box<dyn Database>>) {
    let runs = databases.iter().map(|db| async move {
        // A second run of any of them would fail
        let ids = ["001", "002", "003", "004"];
        runner(&ids).run(&**db).await
    });
    for result in switchy_async::futures::future::join_all(runs).await {
        result.unwrap();
    }

    let db = &*databases[0];
    assert_eq!(db.select(TABLE).execute(db).await.unwrap().len(), 4);
    assert!(db.select(LOCK).execute(db).await.unwrap().is_empty());
}

#[switchy_async::test(real_time)]
async fn runners_at_the_same_time_take_turns_on_sqlite() {
    let directory = tempfile::tempdir().unwrap();
    let mut databases = vec![];
    for _ in 0..4 {
        databases.push(sqlite(directory.path()).await);
    }
    check_all_run_once(databases).await;
}

#[switchy_async::test(real_time)]
async fn runners_at_the_same_time_take_turns_on_postgres() {
    let name = "switchy_schema_turns";
    let Some(db) = postgres(name).await else {
        return;
    };
    let mut databases = vec![db];
    for _ in 0..5 {
        databases.push(postgres_again(name).await);
    }
    check_all_run_once(databases).await;
}

#[switchy_async::test(real_time)]
async fn a_lock_is_waited_for_until_the_time_limit() {
    let directory = tempfile::tempdir().unwrap();
    let db = &*sqlite(directory.path()).await;
    leave_lock(db).await;

    let impatient = runner(&["001"]).with_lock_config(LockConfig {
        timeout: Duration::from_millis(500),
        ..LockConfig::default()
    });
    let error = impatient.run(db).await.unwrap_err();
    assert!(
        matches!(&error, MigrationError::Locked { owner } if owner == "crashed"),
        "{error:?}"
    );
    assert!(applied(&impatient, db).await.is_empty());

    // Nobody waits when there's nothing to do
    runner(&[]).run(db).await.unwrap();
}

#[switchy_async::test(real_time)]
async fn the_lock_of_a_crashed_runner_is_taken_over() {
    let directory = tempfile::tempdir().unwrap();
    for (name, db) in common::databases(directory.path(), "switchy_schema_crashed").await {
        let db = &*db;
        leave_lock(db).await;
        let runner = quick(runner(&["001"]));
        runner.run(db).await.unwrap();
        assert_eq!(applied(&runner, db).await, ["001"], "{name}");
        assert!(
            db.select(LOCK).execute(db).await.unwrap().is_empty(),
            "{name}"
        );
    }
}

#[switchy_async::test(real_time)]
async fn a_lock_is_not_taken_over_from_a_migration_in_progress() {
    let directory = tempfile::tempdir().unwrap();
    let db = &*sqlite(directory.path()).await;
    leave_lock(db).await;
    let unknown = bytes::Bytes::from(vec![0; 32]);
    switchy_schema::version::VersionTracker::new()
        .record_migration_started(db, "001", &unknown, &unknown)
        .await
        .unwrap();

    // As soon as the lock is stale, not at the time limit
    let patient = runner(&["001", "002"]).with_lock_config(LockConfig {
        timeout: Duration::from_mins(1),
        stale_after: Duration::from_millis(500),
    });
    let started = std::time::Instant::now();
    let error = patient.run(db).await.unwrap_err();
    assert!(
        matches!(&error, MigrationError::DirtyState { migrations, .. } if migrations == &["001"]),
        "{error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("crashed has the lock and may still be running"),
        "{error}"
    );
    assert!(started.elapsed() < Duration::from_secs(30));

    // The way out is to say how it ended
    let runner = quick(runner(&["001", "002"]));
    runner.mark_migration_completed(db, "001").await.unwrap();
    runner.run(db).await.unwrap();
    assert_eq!(applied(&runner, db).await, ["001", "002"]);
}

/// A slow migration keeps the lock although it says nothing for longer than others wait.
#[switchy_async::test(real_time)]
async fn a_slow_migration_keeps_the_lock_on_postgres() {
    let name = "switchy_schema_slow";
    let Some(db) = postgres(name).await else {
        return;
    };
    let other = postgres_again(name).await;
    for is_transactional in [true, false] {
        let slow = || {
            quick(runner_of([
                CodeMigration::new(
                    "001".to_string(),
                    Box::new("CREATE TABLE t_001 (id INTEGER); SELECT pg_sleep(1.3)".to_string()),
                    Some(Box::new("DROP TABLE t_001".to_string())),
                )
                .with_transactional(is_transactional),
                creates("002"),
            ]))
        };
        let (first, second) = (slow(), slow());
        let (first, second) = switchy_async::join!(first.run(&*db), async {
            switchy_async::time::sleep(Duration::from_millis(200)).await;
            second.run(&*other).await
        });
        first.unwrap();
        if is_transactional {
            second.unwrap();
        } else {
            // It can't tell this from a crash, but it leaves the first one alone
            let error = second.unwrap_err();
            assert!(
                matches!(&error, MigrationError::DirtyState { migrations, .. } if migrations == &["001"]),
                "{error:?}"
            );
        }
        slow().rollback(&*db, RollbackStrategy::All).await.unwrap();
    }
}
