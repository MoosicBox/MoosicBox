//! Rolling back SQL that turns foreign keys off, which `SQLite` ignores in a transaction.

#![cfg(all(feature = "directory", feature = "embedded", feature = "raw-sql"))]

mod common;

use common::sqlite;
use include_dir::{Dir, DirEntry, File};
use switchy_schema::runner::{MigrationRunner, RollbackStrategy};

const UP: &str = "ALTER TABLE parents ADD COLUMN extra TEXT;";
const DOWN: &str = "PRAGMA foreign_keys=OFF;
CREATE TABLE parents_new (id INTEGER PRIMARY KEY);
INSERT INTO parents_new SELECT id FROM parents;
DROP TABLE parents;
ALTER TABLE parents_new RENAME TO parents;
PRAGMA foreign_keys=ON;";

static FILES: [DirEntry; 2] = [
    DirEntry::File(File::new("001/up.sql", UP.as_bytes())),
    DirEntry::File(File::new("001/down.sql", DOWN.as_bytes())),
];
static MIGRATIONS: [DirEntry; 1] = [DirEntry::Dir(Dir::new("001", &FILES))];
static EMBEDDED: Dir = Dir::new("", &MIGRATIONS);

async fn check_children_stay(runner: MigrationRunner<'static>) {
    let directory = tempfile::tempdir().unwrap();
    let db = &*sqlite(directory.path()).await;
    db.exec_raw(
        "PRAGMA foreign_keys=ON;
        CREATE TABLE parents (id INTEGER PRIMARY KEY);
        CREATE TABLE children (
            id INTEGER PRIMARY KEY,
            parent_id INTEGER NOT NULL REFERENCES parents (id) ON DELETE CASCADE
        );
        INSERT INTO parents (id) VALUES (1);
        INSERT INTO children (id, parent_id) VALUES (1, 1), (2, 1);",
    )
    .await
    .unwrap();

    runner.run(db).await.unwrap();
    assert!(db.column_exists("parents", "extra").await.unwrap());
    runner.rollback(db, RollbackStrategy::Last).await.unwrap();

    db.clear_connection_cache().await;
    assert!(!db.column_exists("parents", "extra").await.unwrap());
    assert_eq!(db.select("parents").execute(db).await.unwrap().len(), 1);
    assert_eq!(db.select("children").execute(db).await.unwrap().len(), 2);
}

#[switchy_async::test(real_fs)]
async fn a_directory_rollback_deletes_no_rows_of_other_tables() {
    let directory = tempfile::tempdir().unwrap();
    let migration = directory.path().join("001");
    std::fs::create_dir(&migration).unwrap();
    std::fs::write(migration.join("up.sql"), UP).unwrap();
    std::fs::write(migration.join("down.sql"), DOWN).unwrap();
    check_children_stay(MigrationRunner::new_directory(directory.path())).await;
}

#[switchy_async::test]
async fn an_embedded_rollback_deletes_no_rows_of_other_tables() {
    check_children_stay(MigrationRunner::new_embedded(&EMBEDDED)).await;
}
