//! Which migrations are run and rolled back, and that a plan says the same.

#![cfg(all(feature = "code", feature = "raw-sql"))]

mod common;

use std::sync::{Arc, Mutex};

use common::{TABLE, applied, creates, databases, runner, runner_of, sqlite};
use switchy_schema::{
    MigrationError,
    runner::{
        ExecutionStrategy::{self, DryRun, Steps, StepsUpTo, UpTo},
        MigrationHooks, RollbackStrategy,
    },
};

const IDS: [&str; 5] = ["001", "002", "003", "004", "005"];

fn up_to(id: &str) -> ExecutionStrategy {
    UpTo(id.to_string())
}

#[switchy_async::test]
async fn unknown_targets_change_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let db = &*sqlite(directory.path()).await;

    for strategy in [up_to("0033"), StepsUpTo(1, "0033".to_string())] {
        let runner = runner(&IDS).with_strategy(strategy);
        for result in [runner.plan(db).await.map(|_| ()), runner.run(db).await] {
            let error = result.unwrap_err();
            assert!(
                matches!(&error, MigrationError::UnknownMigration(id) if id == "0033"),
                "{error:?}"
            );
        }
        assert_eq!(db.list_tables().await.unwrap(), Vec::<String>::new());
    }

    let first = runner(&IDS).with_strategy(up_to("003"));
    first.run(db).await.unwrap();
    // One that doesn't exist, and one that isn't applied yet
    for target in ["0011", "004"] {
        let strategy = RollbackStrategy::DownTo(target.to_string());
        for result in [
            first.plan_rollback(db, &strategy).await.map(|_| ()),
            first.rollback(db, strategy.clone()).await,
        ] {
            let error = result.unwrap_err();
            assert!(
                matches!(&error, MigrationError::NotApplied(id) if id == target),
                "{error:?}"
            );
        }
        assert_eq!(applied(&first, db).await, IDS[..3]);
    }
}

#[switchy_async::test]
async fn a_rollback_of_something_unknown_to_the_source_changes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let db = &*sqlite(directory.path()).await;
    runner(&IDS).run(db).await.unwrap();

    let without_the_second = runner(&["001", "003", "004", "005"]);
    let error = without_the_second
        .rollback(db, RollbackStrategy::All)
        .await
        .unwrap_err();
    assert!(matches!(error, MigrationError::Execution(_)), "{error:?}");
    assert_eq!(applied(&runner(&IDS), db).await, IDS);
}

#[switchy_async::test]
async fn limits_count_pending_migrations_alone_and_together() {
    let directory = tempfile::tempdir().unwrap();
    for (name, db) in databases(directory.path(), "switchy_schema_limits").await {
        let db = &*db;
        for (strategy, expected) in [
            (Steps(2), &IDS[..2]),
            (Steps(1), &IDS[2..3]),
            (StepsUpTo(5, "003".to_string()), &[]),
            (StepsUpTo(1, "005".to_string()), &IDS[3..4]),
            (up_to("002"), &[]),
            (up_to("005"), &IDS[4..]),
            (Steps(3), &[]),
        ] {
            let before = applied(&runner(&IDS), db).await;
            let tables = db.list_tables().await.unwrap();

            // First as a dry run, which changes nothing
            let runner = runner(&IDS).with_strategy(strategy.clone());
            assert_eq!(
                runner.plan(db).await.unwrap(),
                expected,
                "{name} {strategy:?}"
            );
            let runner = runner.dry_run();
            runner.run(db).await.unwrap();
            assert_eq!(applied(&runner, db).await, before, "{name} {strategy:?}");
            assert_eq!(db.list_tables().await.unwrap(), tables, "{name}");

            let runner = common::runner(&IDS).with_strategy(strategy.clone());
            runner.run(db).await.unwrap();
            assert_eq!(
                applied(&runner, db).await,
                [
                    &before.iter().map(String::as_str).collect::<Vec<_>>(),
                    expected
                ]
                .concat(),
                "{name} {strategy:?}"
            );
        }
    }
}

#[switchy_async::test]
async fn the_dry_run_strategy_changes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let db = &*sqlite(directory.path()).await;

    let planned = Arc::new(Mutex::new(vec![]));
    let hooks = MigrationHooks {
        before_migration: Some(Box::new({
            let planned = planned.clone();
            move |id| planned.lock().unwrap().push(id.to_string())
        })),
        ..Default::default()
    };
    let runner = runner(&IDS).with_strategy(DryRun).with_hooks(hooks);
    runner.run(db).await.unwrap();
    assert_eq!(*planned.lock().unwrap(), IDS);
    assert_eq!(db.list_tables().await.unwrap(), Vec::<String>::new());
}

#[switchy_async::test]
async fn rollback_goes_back_in_the_real_order() {
    let directory = tempfile::tempdir().unwrap();
    for (name, db) in databases(directory.path(), "switchy_schema_order").await {
        let db = &*db;
        // The second one was merged later than those after it, and all within a second
        runner(&["001", "003", "004"]).run(db).await.unwrap();
        let runner = runner(&["001", "002", "003", "004"]);
        runner.run(db).await.unwrap();

        for (strategy, expected) in [
            (RollbackStrategy::Last, vec!["002"]),
            (RollbackStrategy::Steps(2), vec!["002", "004"]),
            (
                RollbackStrategy::DownTo("001".to_string()),
                vec!["002", "004", "003"],
            ),
            (RollbackStrategy::DownTo("002".to_string()), vec![]),
            (RollbackStrategy::All, vec!["002", "004", "003", "001"]),
        ] {
            assert_eq!(
                runner.plan_rollback(db, &strategy).await.unwrap(),
                expected,
                "{name} {strategy:?}"
            );
        }

        runner
            .rollback(db, RollbackStrategy::Steps(2))
            .await
            .unwrap();
        assert_eq!(applied(&runner, db).await, ["001", "003"], "{name}");
        assert!(!db.table_exists("t_002").await.unwrap(), "{name}");
        runner.rollback(db, RollbackStrategy::All).await.unwrap();
        assert!(applied(&runner, db).await.is_empty(), "{name}");
    }
}

#[switchy_async::test]
async fn a_migration_that_failed_first_is_recorded_and_rolled_back_once() {
    let directory = tempfile::tempdir().unwrap();
    for (name, db) in databases(directory.path(), "switchy_schema_retried").await {
        let db = &*db;
        for is_transactional in [true, false] {
            let broken = || common::creates("002").with_transactional(is_transactional);
            // Something is in the way
            db.exec_raw("CREATE TABLE t_002 (id INTEGER)")
                .await
                .unwrap();
            let runner = runner_of([creates("001"), broken()]);
            for _ in 0..2 {
                runner.run(db).await.unwrap_err();
                let failed = runner.list_failed_migrations(db).await.unwrap();
                assert_eq!(failed.len(), 1, "{name}");
                assert_eq!(failed[0].id, "002", "{name}");
                assert!(failed[0].failure_reason.is_some(), "{name}");
            }
            db.exec_raw("DROP TABLE t_002").await.unwrap();
            runner.run(db).await.unwrap();

            assert_eq!(
                db.select(TABLE).execute(db).await.unwrap().len(),
                2,
                "{name}"
            );
            // A second `DROP TABLE` would fail
            runner.rollback(db, RollbackStrategy::All).await.unwrap();
        }
    }
}
