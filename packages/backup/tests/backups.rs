#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "sqlite", feature = "api"))]
//! Backing up and restoring a database the server has open, the way the
//! server opens it, and the HTTP endpoints for doing so.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use moosicbox_backup::{
    BackupError, BackupSettings, Backups, DatabaseSource, LiveDatabase, SourceError,
    models::{ApiBackup, ApiBackups, ApiRestore, ApiVerify, BackupDatabase, BackupKind},
};
use pretty_assertions::assert_eq;
use switchy_async::util::CancellationToken;
use switchy_database::Database;

/// A server with one config database.
struct Source {
    live: LiveDatabase,
    /// Whether bringing a restored database up to date fails.
    fail_restored: AtomicBool,
    /// How many times a restored database was brought up to date.
    restored: std::sync::Mutex<Vec<BackupDatabase>>,
}

#[async_trait::async_trait]
impl DatabaseSource for Source {
    fn databases(&self) -> Vec<BackupDatabase> {
        vec![BackupDatabase::Config]
    }

    fn live(&self, database: &BackupDatabase) -> Option<LiveDatabase> {
        matches!(database, BackupDatabase::Config).then(|| self.live.clone())
    }

    async fn restored(
        &self,
        database: &BackupDatabase,
        _live: &LiveDatabase,
    ) -> Result<(), SourceError> {
        self.restored.lock().unwrap().push(database.clone());
        if self.fail_restored.load(Ordering::SeqCst) {
            return Err("the restored database is from the future".into());
        }
        Ok(())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    backups_dir: PathBuf,
    database: Arc<Box<dyn Database>>,
    source: Arc<Source>,
}

/// Which `SQLite` driver the server opens its databases with.
#[derive(Clone, Copy)]
enum Driver {
    Sqlx,
    Rusqlite,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_driver(Driver::Sqlx).await
    }

    async fn with_driver(driver: Driver) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.db");
        let database = match driver {
            Driver::Sqlx => switchy_database_connection::init_sqlite_sqlx(Some(&path))
                .await
                .unwrap(),
            Driver::Rusqlite => {
                switchy_database_connection::init_sqlite_rusqlite(Some(&path)).unwrap()
            }
        };
        database
            .exec_raw("CREATE TABLE songs (name TEXT NOT NULL)")
            .await
            .unwrap();
        let database: Arc<Box<dyn Database>> = Arc::new(database);
        let source = Arc::new(Source {
            live: LiveDatabase {
                path,
                database: database.clone(),
            },
            fail_restored: AtomicBool::new(false),
            restored: std::sync::Mutex::new(vec![]),
        });

        Self {
            backups_dir: dir.path().join("backups"),
            _dir: dir,
            database,
            source,
        }
    }

    fn backups(&self, settings: impl FnOnce(&mut BackupSettings)) -> Backups {
        let mut backup_settings = BackupSettings::new(self.backups_dir.clone());
        settings(&mut backup_settings);
        Backups::new(backup_settings, self.source.clone())
    }

    async fn add(&self, name: &str) {
        self.database
            .exec_raw(&format!("INSERT INTO songs (name) VALUES ('{name}')"))
            .await
            .unwrap();
    }

    async fn songs(&self) -> Vec<String> {
        self.database
            .query_raw("SELECT name FROM songs ORDER BY name")
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get("name").unwrap().as_str().unwrap().to_string())
            .collect()
    }
}

fn files_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, Iterator::count)
}

#[test_log::test(switchy_async::test(real_time))]
async fn a_backup_deletes_what_an_interrupted_one_left() {
    let fixture = Fixture::new().await;
    let backups = fixture.backups(|_| {});
    let config = fixture.backups_dir.join("config");
    std::fs::create_dir_all(&config).unwrap();
    for name in ["1-manual.partial", "1-manual.partial-journal", "notes.txt"] {
        std::fs::write(config.join(name), "half").unwrap();
    }

    let backup = backups
        .back_up(&BackupDatabase::Config, BackupKind::Manual)
        .await
        .unwrap();
    assert_eq!(files_in(&config), 2);
    assert!(config.join("notes.txt").exists());
    assert!(backups.verify(&backup.id).await.unwrap().valid);
}

/// The room a backup is said to need is what it takes.
#[test_log::test(switchy_async::test(real_time))]
async fn the_size_of_a_backup_is_known_before_its_made() {
    for driver in [Driver::Sqlx, Driver::Rusqlite] {
        let fixture = Fixture::with_driver(driver).await;
        fixture.add(&"x".repeat(100_000)).await;
        let size = moosicbox_backup::sqlite::size(&**fixture.database)
            .await
            .unwrap();
        let backup = fixture
            .backups(|_| {})
            .back_up(&BackupDatabase::Config, BackupKind::Manual)
            .await
            .unwrap();
        assert!(backup.size > 100_000);
        assert_eq!(backup.size, size);
    }
}

#[test_log::test(switchy_async::test(real_time))]
async fn restores_a_backup_into_the_open_database_and_can_undo_it() {
    let fixture = Fixture::new().await;
    let backups = fixture.backups(|_| {});
    assert!(backups.supported());

    fixture.add("a").await;
    let backup = backups
        .back_up(&BackupDatabase::Config, BackupKind::Manual)
        .await
        .unwrap();
    assert_eq!(backup.kind, BackupKind::Manual);
    assert!(backup.size > 0);
    fixture.add("b").await;

    let restore = backups.restore(&backup.id).await.unwrap();
    assert_eq!(restore.restored, backup);
    assert_eq!(restore.safety_backup.kind, BackupKind::PreRestore);
    // The server's own open connections see the restored database
    assert_eq!(fixture.songs().await, vec!["a"]);
    assert_eq!(
        *fixture.source.restored.lock().unwrap(),
        vec![BackupDatabase::Config]
    );

    // And the backup made first puts it back
    backups.restore(&restore.safety_backup.id).await.unwrap();
    assert_eq!(fixture.songs().await, vec!["a", "b"]);

    let kinds = backups
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        vec![
            BackupKind::PreRestore,
            BackupKind::PreRestore,
            BackupKind::Manual
        ]
    );
}

#[test_log::test(switchy_async::test(real_time))]
async fn backs_up_and_restores_with_the_rusqlite_driver_too() {
    let fixture = Fixture::with_driver(Driver::Rusqlite).await;
    let backups = fixture.backups(|_| {});

    fixture.add("a").await;
    let backup = backups
        .back_up(&BackupDatabase::Config, BackupKind::Manual)
        .await
        .unwrap();
    fixture.add("b").await;
    assert_eq!(fixture.songs().await, vec!["a", "b"]);

    let restore = backups.restore(&backup.id).await.unwrap();
    // Every one of the driver's pooled connections sees the restored data
    for _ in 0..10 {
        assert_eq!(fixture.songs().await, vec!["a"]);
    }

    backups.restore(&restore.safety_backup.id).await.unwrap();
    for _ in 0..10 {
        assert_eq!(fixture.songs().await, vec!["a", "b"]);
    }
}

#[test_log::test(switchy_async::test(real_time))]
async fn a_restore_that_cant_be_used_is_undone() {
    let fixture = Fixture::new().await;
    let backups = fixture.backups(|_| {});

    fixture.add("a").await;
    let backup = backups
        .back_up(&BackupDatabase::Config, BackupKind::Manual)
        .await
        .unwrap();
    fixture.add("b").await;

    fixture.source.fail_restored.store(true, Ordering::SeqCst);
    let error = backups.restore(&backup.id).await.unwrap_err();
    assert!(matches!(error, BackupError::RolledBack(_)), "{error:?}");
    assert_eq!(fixture.songs().await, vec!["a", "b"]);
}

#[test_log::test(switchy_async::test(real_time))]
async fn a_damaged_backup_is_not_restored() {
    let fixture = Fixture::new().await;
    let backups = fixture.backups(|_| {});

    fixture.add("a").await;
    let backup = backups
        .back_up(&BackupDatabase::Config, BackupKind::Manual)
        .await
        .unwrap();
    let path = fixture.backups_dir.join(&backup.id);
    std::fs::write(&path, vec![1u8; 8192]).unwrap();

    let verify = backups.verify(&backup.id).await.unwrap();
    assert!(!verify.valid);
    assert!(verify.error.is_some());

    let error = backups.restore(&backup.id).await.unwrap_err();
    assert!(matches!(error, BackupError::Invalid(_)), "{error:?}");
    assert_eq!(fixture.songs().await, vec!["a"]);
    // Nothing was replaced, so nothing needed backing up first
    assert_eq!(backups.list().await.unwrap().len(), 1);
}

#[test_log::test(switchy_async::test(real_time))]
async fn only_scheduled_backups_are_pruned() {
    let fixture = Fixture::new().await;
    let backups = fixture.backups(|x| x.keep = 2);

    backups
        .back_up(&BackupDatabase::Config, BackupKind::Manual)
        .await
        .unwrap();
    let mut scheduled = vec![];
    for _ in 0..4 {
        scheduled.push(
            backups
                .back_up(&BackupDatabase::Config, BackupKind::Scheduled)
                .await
                .unwrap(),
        );
    }

    let listed = backups.list().await.unwrap();
    let ids = listed.iter().map(|x| x.id.clone()).collect::<Vec<_>>();
    assert_eq!(listed.len(), 3, "{ids:?}");
    assert!(ids.contains(&scheduled[3].id));
    assert!(ids.contains(&scheduled[2].id));
    assert!(!ids.contains(&scheduled[0].id));
    assert_eq!(
        listed
            .iter()
            .filter(|x| x.kind == BackupKind::Manual)
            .count(),
        1
    );
    assert_eq!(files_in(&fixture.backups_dir.join("config")), 3);
}

#[test_log::test(switchy_async::test(real_time))]
async fn the_schedule_backs_up_right_away_then_waits() {
    let fixture = Fixture::new().await;
    let backups = Arc::new(fixture.backups(|x| {
        x.scheduled = true;
        x.interval = Duration::from_hours(1);
    }));

    let token = CancellationToken::new();
    let schedule = switchy_async::runtime::Handle::current().spawn_with_name("test: schedule", {
        let backups = backups.clone();
        let token = token.clone();
        async move { backups.run_schedule(token).await }
    });

    let mut listed = vec![];
    for _ in 0..200 {
        listed = backups.list().await.unwrap();
        if !listed.is_empty() {
            break;
        }
        switchy_async::time::sleep(Duration::from_millis(25)).await;
    }
    token.cancel();
    schedule.await.unwrap();

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].kind, BackupKind::Scheduled);
    assert_eq!(listed[0].database, BackupDatabase::Config);
}

#[test_log::test(switchy_async::test(real_time))]
async fn nothing_is_scheduled_when_scheduled_backups_are_off() {
    let fixture = Fixture::new().await;
    let backups = fixture.backups(|_| {});
    // Returns at once rather than waiting to be cancelled
    backups.run_schedule(CancellationToken::new()).await;
    assert!(backups.list().await.unwrap().is_empty());
}

mod api {
    use actix_web::{
        App,
        http::StatusCode,
        test::{TestRequest, call_and_read_body_json, call_service, init_service},
        web,
    };

    use pretty_assertions::assert_eq;

    use super::*;

    #[actix_web::test]
    async fn lists_makes_verifies_restores_and_deletes_backups() {
        let fixture = Fixture::new().await;
        let backups = Arc::new(fixture.backups(|x| x.keep = 3));
        let app = init_service(
            App::new()
                .app_data(web::Data::from(backups))
                .service(moosicbox_backup::api::bind_services(web::scope("/backup"))),
        )
        .await;

        let overview: ApiBackups =
            call_and_read_body_json(&app, TestRequest::get().uri("/backup/backups").to_request())
                .await;
        assert!(overview.settings.supported);
        assert!(!overview.settings.scheduled);
        assert_eq!(overview.settings.keep, 3);
        assert_eq!(overview.settings.interval_minutes, 24 * 60);
        assert!(overview.backups.is_empty());

        fixture.add("a").await;
        let made: Vec<ApiBackup> = call_and_read_body_json(
            &app,
            TestRequest::post().uri("/backup/backups").to_request(),
        )
        .await;
        assert_eq!(made.len(), 1);
        let id = &made[0].id;
        fixture.add("b").await;

        let verify: ApiVerify = call_and_read_body_json(
            &app,
            TestRequest::get()
                .uri(&format!("/backup/verify?id={id}"))
                .to_request(),
        )
        .await;
        assert_eq!(
            verify,
            ApiVerify {
                valid: true,
                error: None
            }
        );

        let restore: ApiRestore = call_and_read_body_json(
            &app,
            TestRequest::post()
                .uri(&format!("/backup/restore?id={id}"))
                .to_request(),
        )
        .await;
        assert_eq!(&restore.restored.id, id);
        assert_eq!(fixture.songs().await, vec!["a"]);

        let response = call_service(
            &app,
            TestRequest::delete()
                .uri(&format!("/backup/backups?id={id}"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let overview: ApiBackups =
            call_and_read_body_json(&app, TestRequest::get().uri("/backup/backups").to_request())
                .await;
        assert_eq!(
            overview
                .backups
                .into_iter()
                .map(|x| x.id)
                .collect::<Vec<_>>(),
            vec![restore.safety_backup.id]
        );

        for request in [
            TestRequest::post().uri(&format!("/backup/restore?id={id}")),
            TestRequest::get().uri(&format!("/backup/verify?id={id}")),
            TestRequest::delete().uri("/backup/backups?id=../../config.db"),
        ] {
            let response = call_service(&app, request.to_request()).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }
}
