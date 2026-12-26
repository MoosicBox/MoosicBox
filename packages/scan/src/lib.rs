//! Music library scanning and indexing for `MoosicBox`.
//!
//! This crate provides functionality for scanning music libraries from both local
//! filesystem sources and remote music API services (e.g., streaming platforms).
//! It discovers music files, extracts metadata, downloads artwork, and updates
//! the `MoosicBox` database with artists, albums, and tracks.
//!
//! # Features
//!
//! * Scan local music files with metadata extraction
//! * Scan remote music services via API integrations
//! * Progress tracking for long-running scan operations
//! * Artwork downloading and caching
//! * Database synchronization with deduplication
//!
//! # Example
//!
//! ```rust,no_run
//! # use moosicbox_scan::{Scanner, ScanOrigin};
//! # use moosicbox_music_api::MusicApis;
//! # use switchy_database::profiles::LibraryDatabase;
//! # async fn example(db: &LibraryDatabase, music_apis: MusicApis) -> Result<(), Box<dyn std::error::Error>> {
//! // Create a scanner for a specific origin
//! let scanner = Scanner::from_origin(db, ScanOrigin::Local).await?;
//!
//! // Start scanning
//! scanner.scan(music_apis, db).await?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::{path::PathBuf, sync::atomic::AtomicUsize};

use db::get_enabled_scan_origins;
use event::{PROGRESS_LISTENERS, ProgressEvent, ScanTask};
use moosicbox_config::get_cache_dir_path;
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_music_api::{MusicApi, MusicApis, SourceToMusicApi as _};
use moosicbox_music_models::TrackApiSource;
use report::{FailedOrigin, ScanIssue, ScanReport};
use switchy_async::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use switchy_async::util::CancellationToken;
use switchy_database::{Database, profiles::LibraryDatabase};
use thiserror::Error;

#[cfg(feature = "api")]
pub mod api;
#[cfg(feature = "local")]
pub mod local;
/// Lyrics of local audio files, from their tags or `.lrc` files next to them.
#[cfg(feature = "local")]
pub mod lyrics;
#[cfg(feature = "local")]
pub mod missing;
#[cfg(feature = "watch")]
pub mod watch;

/// Database operations for scan locations and origins.
pub mod db;
/// Progress event types and listener registration for scan operations.
pub mod event;
mod items;
/// Music API scanning functionality for remote streaming services.
pub mod music_api;
/// Data structures and database update operations for scan results.
pub mod output;
/// What a scan read, and what it left out and why.
pub mod report;

/// Re-exports the scan models from `moosicbox_scan_models`.
pub use moosicbox_scan_models as models;

static CACHE_DIR: LazyLock<PathBuf> =
    LazyLock::new(|| get_cache_dir_path().expect("Could not get cache directory"));

static CANCELLATION_TOKEN: LazyLock<CancellationToken> = LazyLock::new(CancellationToken::new);

/// Cancels any ongoing scan operations.
pub fn cancel() {
    CANCELLATION_TOKEN.cancel();
}

/// The lock of each library being scanned, which goes by its connection as that's
/// the same one wherever its profile is used.
type ScanLocks = Vec<(Weak<Box<dyn Database>>, Arc<AsyncMutex<()>>)>;

static SCAN_LOCKS: Mutex<ScanLocks> = Mutex::new(vec![]);

/// Waits until no other scan of the library `db` runs, and keeps others waiting
/// until the guard it returns is dropped.
async fn one_scan_at_a_time(db: &LibraryDatabase) -> OwnedMutexGuard<()> {
    let lock = {
        let mut locks = SCAN_LOCKS.lock().unwrap();
        locks.retain(|(library, _)| library.strong_count() > 0);
        let library = Arc::downgrade(&db.database);
        if let Some((_, lock)) = locks.iter().find(|(x, _)| x.ptr_eq(&library)) {
            lock.clone()
        } else {
            let lock = Arc::new(AsyncMutex::new(()));
            locks.push((library, lock.clone()));
            lock
        }
    };
    lock.lock_owned().await
}

/// Type alias for track API sources used as scan origins.
pub type ScanOrigin = TrackApiSource;

#[allow(unused)]
async fn get_origins_or_default(
    db: &LibraryDatabase,
    origins: Option<Vec<ScanOrigin>>,
) -> Result<Vec<ScanOrigin>, DatabaseFetchError> {
    let enabled_origins = get_enabled_scan_origins(db).await?;

    Ok(if let Some(origins) = origins {
        origins
            .iter()
            .filter(|o| enabled_origins.iter().any(|enabled| enabled == *o))
            .cloned()
            .collect::<Vec<_>>()
    } else {
        enabled_origins
    })
}

/// Errors that can occur during scanning operations.
#[derive(Debug, Error)]
pub enum ScanError {
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Local filesystem scan failed.
    #[cfg(feature = "local")]
    #[error(transparent)]
    Local(#[from] local::ScanError),
    /// Music API operation failed.
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// Music API scan operation failed.
    #[error(transparent)]
    ScanMusicApi(#[from] music_api::ScanError),
    /// Scan source is invalid or not supported.
    #[error("Invalid source")]
    InvalidSource,
}

/// Manages scanning operations for music library sources.
#[derive(Clone)]
pub struct Scanner {
    scanned: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    issues: Arc<Mutex<BTreeMap<String, ScanIssue>>>,
    task: Arc<ScanTask>,
    full: bool,
}

impl Scanner {
    /// Creates a scanner from a scan origin by looking up its configured locations.
    ///
    /// # Errors
    ///
    /// * If a database error occurs
    #[allow(unused, clippy::unused_async)]
    // Keep the async API consistent when local scanning is disabled.
    #[cfg_attr(not(feature = "local"), allow(clippy::unused_async_trait_impl))]
    pub async fn from_origin(
        db: &LibraryDatabase,
        origin: ScanOrigin,
    ) -> Result<Self, DatabaseFetchError> {
        let task = match origin {
            #[cfg(feature = "local")]
            ScanOrigin::Local => ScanTask::Local {
                paths: get_scan_paths(db).await?,
            },
            _ => ScanTask::Api { origin },
        };

        Ok(Self::new(task))
    }

    /// Creates a new scanner for the given scan task.
    #[must_use]
    pub fn new(task: ScanTask) -> Self {
        Self {
            scanned: Arc::new(AtomicUsize::new(0)),
            total: Arc::new(AtomicUsize::new(0)),
            issues: Arc::new(Mutex::new(BTreeMap::new())),
            task: Arc::new(task),
            full: false,
        }
    }

    /// Sets whether local files are read even when they haven't changed since
    /// they were last. It finds changes that left a file's size and modification
    /// time as they were.
    #[must_use]
    pub const fn with_full_rescan(mut self, full: bool) -> Self {
        self.full = full;
        self
    }

    /// What has come of the scan so far.
    ///
    /// # Panics
    ///
    /// * If the lock on the issues is poisoned
    #[must_use]
    pub fn report(&self) -> ScanReport {
        ScanReport {
            scanned: self.scanned.load(std::sync::atomic::Ordering::SeqCst),
            issues: self.issues.lock().unwrap().clone(),
            failed_origins: vec![],
        }
    }

    /// Keeps what the scan left out for its report.
    #[cfg(feature = "local")]
    fn add_issues(&self, issues: &[ScanIssue]) {
        self.issues
            .lock()
            .unwrap()
            .extend(issues.iter().map(|x| (x.path.clone(), x.clone())));
    }

    /// Starts counting from nothing.
    fn reset(&self) {
        self.scanned.store(0, std::sync::atomic::Ordering::SeqCst);
        self.total.store(0, std::sync::atomic::Ordering::SeqCst);
        self.issues.lock().unwrap().clear();
    }

    #[allow(unused)]
    async fn increase_total(&self, count: usize) {
        let total = self.total.load(std::sync::atomic::Ordering::SeqCst) + count;
        self.on_total_updated(total).await;
    }

    #[allow(unused)]
    async fn on_total_updated(&self, total: usize) {
        let scanned = self.scanned.load(std::sync::atomic::Ordering::SeqCst);
        self.total.store(total, std::sync::atomic::Ordering::SeqCst);

        let event = ProgressEvent::ScanCountUpdated {
            scanned,
            total,
            task: self.task.deref().clone(),
        };

        let mut listeners = PROGRESS_LISTENERS.read().await;
        #[allow(unreachable_code)]
        for listener in listeners.iter() {
            listener(&event).await;
        }
    }

    /// Counts `count` files that are as they were as scanned.
    #[cfg(feature = "local")]
    async fn on_unchanged_tracks(&self, count: usize) {
        self.scanned
            .fetch_add(count, std::sync::atomic::Ordering::SeqCst);
        self.increase_total(0).await;
    }

    #[allow(unused)]
    async fn on_scanned_track(&self) {
        let total = self.total.load(std::sync::atomic::Ordering::SeqCst);
        let scanned = self
            .scanned
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let event = ProgressEvent::ItemScanned {
            scanned,
            total,
            task: self.task.deref().clone(),
        };

        let mut listeners = PROGRESS_LISTENERS.read().await;
        #[allow(unreachable_code)]
        for listener in listeners.iter() {
            listener(&event).await;
        }
    }

    /// Notifies listeners that the scan has finished.
    ///
    /// # Panics
    ///
    /// * If the lock on the issues is poisoned
    #[allow(unused)]
    pub async fn on_scan_finished(&self) {
        let report = self.report();
        let total = self.total.load(std::sync::atomic::Ordering::SeqCst);

        let event = ProgressEvent::ScanFinished {
            scanned: report.scanned,
            total,
            skipped: report.skipped(),
            failed: report.failed(),
            task: self.task.deref().clone(),
        };

        let mut listeners = PROGRESS_LISTENERS.read().await;
        #[allow(unreachable_code)]
        for listener in listeners.iter() {
            listener(&event).await;
        }
    }

    /// Executes the scan operation for this scanner's configured task.
    ///
    /// Files that can't be read don't fail it: they're left out, and in the
    /// report it returns.
    ///
    /// # Panics
    ///
    /// * If the lock on the issues is poisoned
    ///
    /// # Errors
    ///
    /// * If the scan fails
    /// * If a tokio task fails to join
    #[allow(clippy::uninhabited_references)]
    pub async fn scan(
        &self,
        music_apis: MusicApis,
        db: &LibraryDatabase,
    ) -> Result<ScanReport, ScanError> {
        self.reset();

        match &*self.task {
            #[cfg(feature = "local")]
            ScanTask::Local { paths } => self.scan_local(db, paths).await?,
            ScanTask::Api { origin } => {
                self.scan_music_api(
                    &**music_apis
                        .get(&origin.clone().into())
                        .ok_or(ScanError::InvalidSource)?,
                    db,
                )
                .await?;
            }
        }

        self.on_scan_finished().await;

        Ok(self.report())
    }

    /// Scans all local filesystem paths configured for this scanner.
    ///
    /// # Panics
    ///
    /// * If the lock on the issues is poisoned
    ///
    /// # Errors
    ///
    /// * If the scan fails
    /// * If a tokio task fails to join
    #[allow(clippy::uninhabited_references)]
    #[cfg(feature = "local")]
    pub async fn scan_all_local(&self, db: &LibraryDatabase) -> Result<(), ScanError> {
        self.reset();

        match &*self.task {
            #[cfg(feature = "local")]
            ScanTask::Local { paths } => self.scan_local(db, paths).await?,
            ScanTask::Api { .. } => {}
        }

        self.on_scan_finished().await;

        Ok(())
    }

    /// Scans the specified local filesystem paths for music files, all together:
    /// see [`local::scan_folders`].
    ///
    /// # Errors
    ///
    /// * If the scan fails
    #[cfg(feature = "local")]
    pub async fn scan_local(
        &self,
        db: &LibraryDatabase,
        paths: &[String],
    ) -> Result<(), local::ScanError> {
        local::scan_folders(paths, db, self).await
    }

    /// Checks if a scan origin is enabled in the database.
    ///
    /// # Errors
    ///
    /// * If fails to fetch the enabled scan origins
    pub async fn is_scan_origin_enabled(
        &self,
        db: &LibraryDatabase,
        origin: &ScanOrigin,
    ) -> Result<bool, music_api::ScanError> {
        is_scan_origin_enabled(db, origin).await
    }

    /// Scans a music API source for albums and tracks.
    ///
    /// # Errors
    ///
    /// * If fails to fetch the enabled scan origins
    /// * If the scan fails
    pub async fn scan_music_api(
        &self,
        api: &dyn MusicApi,
        db: &LibraryDatabase,
    ) -> Result<(), music_api::ScanError> {
        if !self
            .is_scan_origin_enabled(db, &api.source().into())
            .await?
        {
            log::debug!(
                "scan_music_api: scan origin is not enabled: {}",
                api.source()
            );
            return Ok(());
        }

        let scanner = self.clone();

        music_api::scan(api, db, CANCELLATION_TOKEN.clone(), Some(scanner)).await?;

        Ok(())
    }
}

/// Checks if a scan origin is enabled in the database.
///
/// # Errors
///
/// * If fails to fetch the enabled scan origins
pub async fn is_scan_origin_enabled(
    db: &LibraryDatabase,
    origin: &ScanOrigin,
) -> Result<bool, music_api::ScanError> {
    Ok(get_enabled_scan_origins(db).await?.contains(origin))
}

/// Retrieves all enabled scan origins from the database.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_scan_origins(db: &LibraryDatabase) -> Result<Vec<ScanOrigin>, DatabaseFetchError> {
    get_enabled_scan_origins(db).await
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
    #[cfg(feature = "local")]
    if origin == &ScanOrigin::Local {
        return Ok(());
    }

    let locations = db::get_scan_locations(db).await?;

    if locations.iter().any(|location| &location.origin == origin) {
        return Ok(());
    }

    db::enable_scan_origin(db, origin).await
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
    let locations = db::get_scan_locations(db).await?;

    if locations.iter().all(|location| &location.origin != origin) {
        return Ok(());
    }

    db::disable_scan_origin(db, origin).await
}

/// Runs a scan for the specified origins (or all enabled origins if none specified).
///
/// Every origin is scanned, even when another fails. The report says which
/// did, and which files were left out. Unless it's a `full` rescan, local files
/// that haven't changed aren't read.
///
/// # Errors
///
/// * If the origins can't be read from the database
pub async fn run_scan(
    origins: Option<Vec<ScanOrigin>>,
    db: &LibraryDatabase,
    music_apis: MusicApis,
    full: bool,
) -> Result<ScanReport, ScanError> {
    log::debug!("run_scan: origins={origins:?} full={full}");

    let origins = get_origins_or_default(db, origins).await?;
    log::debug!("run_scan: get_origins_or_default={origins:?}");

    let mut report = ScanReport::default();
    for origin in origins {
        match scan_origin(origin.clone(), db, music_apis.clone(), full).await {
            Ok(scanned) => report.merge(scanned),
            Err(e) => {
                log::error!("Failed to scan {origin}: {e:?}");
                report.failed_origins.push(FailedOrigin {
                    origin,
                    error: e.to_string(),
                });
            }
        }
    }

    Ok(report)
}

async fn scan_origin(
    origin: ScanOrigin,
    db: &LibraryDatabase,
    music_apis: MusicApis,
    full: bool,
) -> Result<ScanReport, ScanError> {
    Scanner::from_origin(db, origin)
        .await?
        .with_full_rescan(full)
        .scan(music_apis, db)
        .await
}

/// Retrieves all configured local scan paths from the database.
///
/// # Errors
///
/// * If a database error occurs
#[cfg(feature = "local")]
pub async fn get_scan_paths(db: &LibraryDatabase) -> Result<Vec<String>, DatabaseFetchError> {
    let locations = db::get_scan_locations_for_origin(db, ScanOrigin::Local).await?;

    Ok(locations
        .into_iter()
        .filter_map(|location| location.path)
        .collect())
}

/// Adds a local filesystem path to the scan locations.
///
/// # Errors
///
/// * If a database error occurs
#[cfg(feature = "local")]
pub async fn add_scan_path(db: &LibraryDatabase, path: &str) -> Result<(), DatabaseFetchError> {
    let locations = db::get_scan_locations(db).await?;

    if locations
        .iter()
        .any(|location| location.path.as_ref().is_some_and(|p| p.as_str() == path))
    {
        return Ok(());
    }

    db::add_scan_path(db, path).await
}

/// Removes a local filesystem path from the scan locations.
///
/// Its tracks that are in no other scan path are marked missing, so they
/// leave the library's listings and search now and are purged later: see
/// [`missing`].
///
/// # Errors
///
/// * If a database error occurs
/// * If the search index can't be rebuilt
#[cfg(feature = "local")]
pub async fn remove_scan_path(db: &LibraryDatabase, path: &str) -> Result<(), ScanError> {
    let locations = db::get_scan_locations(db).await?;

    if locations
        .iter()
        .all(|location| location.path.as_ref().is_none_or(|p| p.as_str() != path))
    {
        return Ok(());
    }

    // First, so that removing it again finishes the work if this fails
    missing::leave_folder(db, std::path::Path::new(path)).await?;

    Ok(db::remove_scan_path(db, path).await?)
}

#[cfg(test)]
mod tests {
    use futures::FutureExt as _;

    use super::*;

    #[cfg(feature = "local")]
    use moosicbox_schema::get_sqlite_library_migrations;
    #[cfg(feature = "local")]
    use std::sync::Arc;
    #[cfg(feature = "local")]
    use switchy_schema_test_utils::MigrationTestBuilder;

    #[test_log::test(switchy_async::test)]
    async fn a_library_has_one_scan_at_a_time() {
        let library = || async {
            LibraryDatabase::from(Arc::new(
                switchy::database_connection::init_sqlite_sqlx(None)
                    .await
                    .unwrap(),
            ))
        };
        let (db, other) = (library().await, library().await);

        let scanning = one_scan_at_a_time(&db).await;
        assert!(one_scan_at_a_time(&db.clone()).now_or_never().is_none());
        assert!(one_scan_at_a_time(&other).now_or_never().is_some());
        drop(scanning);
        assert!(one_scan_at_a_time(&db).now_or_never().is_some());
    }

    #[test_log::test]
    fn test_scanner_new_initializes_with_zero_counters() {
        let tidal = moosicbox_music_models::ApiSource::register("Tidal", "Tidal");
        let task = ScanTask::Api {
            origin: ScanOrigin::Api(tidal),
        };
        let scanner = Scanner::new(task.clone());

        assert_eq!(scanner.scanned.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(scanner.total.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(*scanner.task, task);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_enable_scan_origin_returns_ok_for_local() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        // Enabling Local should be a no-op
        let result = enable_scan_origin(&db, &ScanOrigin::Local).await;
        assert!(result.is_ok());

        // Verify no scan location was added for Local
        let locations = db::get_scan_locations(&db).await.unwrap();
        assert_eq!(locations.len(), 0);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_add_scan_path_adds_new_path() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let path = "/music/library";
        let result = add_scan_path(&db, path).await;
        assert!(result.is_ok());

        let paths = get_scan_paths(&db).await.unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], path);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_add_scan_path_skips_duplicate_path() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let path = "/music/library";
        add_scan_path(&db, path).await.unwrap();

        // Try to add the same path again
        let result = add_scan_path(&db, path).await;
        assert!(result.is_ok());

        // Should still only have one path
        let paths = get_scan_paths(&db).await.unwrap();
        assert_eq!(paths.len(), 1);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_remove_scan_path_removes_existing_path() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let path = "/music/library";
        add_scan_path(&db, path).await.unwrap();

        let result = remove_scan_path(&db, path).await;
        assert!(result.is_ok());

        let paths = get_scan_paths(&db).await.unwrap();
        assert_eq!(paths.len(), 0);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_remove_scan_path_is_noop_when_path_not_exists() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let result = remove_scan_path(&db, "/nonexistent/path").await;
        assert!(result.is_ok());

        let paths = get_scan_paths(&db).await.unwrap();
        assert_eq!(paths.len(), 0);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_get_origins_or_default_returns_enabled_origins_when_none_requested() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let tidal = moosicbox_music_models::ApiSource::register("Tidal", "Tidal");
        let tidal_origin = ScanOrigin::Api(tidal);

        // Enable an origin
        db::enable_scan_origin(&db, &tidal_origin).await.unwrap();

        // With None origins, should return enabled origins
        let result = get_origins_or_default(&db, None).await.unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0], tidal_origin);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_get_origins_or_default_filters_requested_origins_to_enabled_only() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let tidal = moosicbox_music_models::ApiSource::register("Tidal", "Tidal");
        let qobuz = moosicbox_music_models::ApiSource::register("Qobuz", "Qobuz");
        let tidal_origin = ScanOrigin::Api(tidal);
        let qobuz_origin = ScanOrigin::Api(qobuz);

        // Only enable Tidal
        db::enable_scan_origin(&db, &tidal_origin).await.unwrap();

        // Request both Tidal and Qobuz
        let result = get_origins_or_default(&db, Some(vec![tidal_origin.clone(), qobuz_origin]))
            .await
            .unwrap();

        // Should only return Tidal (the only enabled one)
        assert_eq!(result.len(), 1);
        assert_eq!(result[0], tidal_origin);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_get_origins_or_default_returns_empty_when_none_enabled() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        // No origins enabled, request None
        let result = get_origins_or_default(&db, None).await.unwrap();
        assert_eq!(result.len(), 0);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_is_scan_origin_enabled_returns_true_for_enabled_origin() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let tidal = moosicbox_music_models::ApiSource::register("Tidal", "Tidal");
        let tidal_origin = ScanOrigin::Api(tidal);

        // Enable the origin
        db::enable_scan_origin(&db, &tidal_origin).await.unwrap();

        let result = is_scan_origin_enabled(&db, &tidal_origin).await.unwrap();
        assert!(result);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_is_scan_origin_enabled_returns_false_for_disabled_origin() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let qobuz = moosicbox_music_models::ApiSource::register("Qobuz", "Qobuz");
        let qobuz_origin = ScanOrigin::Api(qobuz);

        // Don't enable the origin
        let result = is_scan_origin_enabled(&db, &qobuz_origin).await.unwrap();
        assert!(!result);
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_disable_scan_origin_removes_enabled_origin() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let tidal = moosicbox_music_models::ApiSource::register("Tidal", "Tidal");
        let tidal_origin = ScanOrigin::Api(tidal);

        // Enable then disable
        db::enable_scan_origin(&db, &tidal_origin).await.unwrap();
        assert!(is_scan_origin_enabled(&db, &tidal_origin).await.unwrap());

        disable_scan_origin(&db, &tidal_origin).await.unwrap();
        assert!(!is_scan_origin_enabled(&db, &tidal_origin).await.unwrap());
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_disable_scan_origin_is_noop_when_not_enabled() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let qobuz = moosicbox_music_models::ApiSource::register("Qobuz", "Qobuz");
        let qobuz_origin = ScanOrigin::Api(qobuz);

        // Try to disable an origin that was never enabled
        let result = disable_scan_origin(&db, &qobuz_origin).await;
        assert!(result.is_ok());
    }

    #[cfg(feature = "local")]
    #[test_log::test(switchy_async::test)]
    async fn test_enable_scan_origin_skips_existing_origin() {
        let db = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let db = LibraryDatabase {
            database: Arc::new(db),
        };

        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        let tidal = moosicbox_music_models::ApiSource::register("Tidal", "Tidal");
        let tidal_origin = ScanOrigin::Api(tidal);

        // Enable twice
        enable_scan_origin(&db, &tidal_origin).await.unwrap();
        enable_scan_origin(&db, &tidal_origin).await.unwrap();

        // Should still only have one location
        let locations = db::get_scan_locations(&db).await.unwrap();
        assert_eq!(locations.len(), 1);
    }
}
