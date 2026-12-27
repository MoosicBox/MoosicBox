//! What becomes of a transactional migration that's stopped half way.

#![cfg(all(feature = "code", feature = "raw-sql"))]

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use async_trait::async_trait;
use switchy_database::{Database, DatabaseError, Executable};
use switchy_schema::{
    MigrationError,
    discovery::code::{CodeMigration, CodeMigrationSource},
    runner::{MigrationRunner, RollbackStrategy},
};

/// Where the process that's killed has its database.
const DIRECTORY_VAR: &str = "INTERRUPTED_MIGRATION_DIRECTORY";

const ID: &str = "002_merge";

/// What a migration does after its first half.
enum Then {
    Finish,
    Fail,
    /// Says so with the file `half`, and waits to be killed.
    Hang(PathBuf),
}

struct Merge {
    then: Then,
    /// Whether it was run for its checksum, which is first.
    is_checked: AtomicBool,
}

#[async_trait]
impl Executable for Merge {
    async fn execute(&self, db: &dyn Database) -> Result<(), DatabaseError> {
        db.exec_raw("DELETE FROM songs WHERE id = 1; CREATE INDEX ix_songs ON songs(title)")
            .await?;
        let is_checked = self.is_checked.swap(true, Ordering::SeqCst);
        match &self.then {
            Then::Finish => {}
            Then::Fail => return db.exec_raw("DELETE FROM nowhere").await,
            Then::Hang(half) if is_checked => {
                std::fs::write(half, "").unwrap();
                std::thread::sleep(Duration::from_mins(1));
            }
            Then::Hang(_) => {}
        }
        db.exec_raw("ALTER TABLE songs ADD COLUMN size INTEGER")
            .await
    }
}

fn runner(then: Then) -> MigrationRunner<'static> {
    let mut source = CodeMigrationSource::new();
    source.add_migration(CodeMigration::new(
        "001_create".to_string(),
        Box::new(
            "CREATE TABLE songs (id INTEGER PRIMARY KEY, title TEXT);
            INSERT INTO songs (id, title) VALUES (1, 'One'), (2, 'Two')"
                .to_string(),
        ),
        None,
    ));
    source.add_migration(
        CodeMigration::new(
            ID.to_string(),
            Box::new(Merge {
                then,
                is_checked: AtomicBool::new(false),
            }),
            Some(Box::new(
                "DROP INDEX ix_songs; ALTER TABLE songs DROP COLUMN size".to_string(),
            )),
        )
        .with_transactional(true),
    );
    MigrationRunner::new(Box::new(source))
}

async fn open(directory: &Path) -> Box<dyn Database> {
    switchy_database_connection::init_sqlite_sqlx(Some(&directory.join("songs.db")))
        .await
        .unwrap()
}

/// How many songs there are, and whether the second half was done.
async fn state(db: &dyn Database) -> (usize, bool) {
    let songs = db
        .select("songs")
        .columns(&["id"])
        .execute(db)
        .await
        .unwrap();
    (
        songs.len(),
        db.column_exists("songs", "size").await.unwrap(),
    )
}

/// Not a test of its own: it's the process that the next one kills.
#[switchy_async::test]
async fn is_killed_half_way() {
    if let Ok(directory) = std::env::var(DIRECTORY_VAR) {
        let directory = Path::new(&directory);
        let runner = runner(Then::Hang(directory.join("half")));
        runner.run(&*open(directory).await).await.unwrap();
    }
}

#[switchy_async::test]
async fn a_killed_migration_is_rolled_back_and_run_again() {
    let directory = tempfile::tempdir().unwrap();
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "is_killed_half_way"])
        .env(DIRECTORY_VAR, directory.path())
        .spawn()
        .unwrap();
    while !directory.path().join("half").exists() {
        assert!(process.try_wait().unwrap().is_none(), "it wasn't killed");
        std::thread::sleep(Duration::from_millis(10));
    }
    process.kill().unwrap();
    process.wait().unwrap();

    let db = open(directory.path()).await;
    assert_eq!(state(&*db).await, (2, false));

    runner(Then::Finish).run(&*db).await.unwrap();
    assert_eq!(state(&*db).await, (1, true));
    // It's done, so it isn't run any more
    runner(Then::Fail).run(&*db).await.unwrap();
}

#[switchy_async::test]
async fn a_failed_migration_is_rolled_back_and_run_again() {
    let directory = tempfile::tempdir().unwrap();
    let db = open(directory.path()).await;

    for _ in 0..2 {
        let error = runner(Then::Fail).run(&*db).await.unwrap_err();
        assert!(matches!(error, MigrationError::Database(_)), "{error:?}");
        assert_eq!(state(&*db).await, (2, false));
    }

    let runner = runner(Then::Finish);
    runner.run(&*db).await.unwrap();
    assert_eq!(state(&*db).await, (1, true));
    runner.rollback(&*db, RollbackStrategy::Last).await.unwrap();
    assert_eq!(state(&*db).await, (1, false));
    let applied = runner.list_migrations(&*db).await.unwrap();
    assert!(applied.iter().all(|x| x.applied == (x.id != ID)));
}
