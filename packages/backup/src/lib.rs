//! Backups of the server's databases, and restoring them.
//!
//! The server keeps copies of its config database and of each profile's
//! library database in a backups folder. Backups are made on a schedule,
//! when asked for, and of a database just before a backup is restored over
//! it, so every restore can be undone.
//!
//! * [`BackupSettings`] says where backups go, whether they're made on a
//!   schedule, how often, and how many scheduled ones to keep. It's read
//!   from the environment with [`BackupSettings::from_env`].
//! * A [`DatabaseSource`] tells the backups which databases the server has
//!   open, and where their files are.
//! * [`Backups`] lists, makes, verifies, restores and deletes backups, and
//!   runs the schedule with [`Backups::run_schedule`].
//! * With the `api` feature, [`api`] serves all of that over HTTP.
//!
//! Only databases kept in `SQLite` files can be backed up. A server using
//! `PostgreSQL` reports backups as unsupported: back it up with the
//! database's own tools, such as `pg_dump`.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use moosicbox_backup_models::{
    ApiBackup, ApiBackupSettings, ApiBackups, ApiRestore, ApiVerify, BackupDatabase, BackupKind,
};
use switchy_async::util::CancellationToken;
use switchy_database::Database;

pub use moosicbox_backup_models as models;

#[cfg(feature = "api")]
pub mod api;
#[cfg(feature = "sqlite")]
pub mod sqlite;
pub mod store;

use store::StoredBackup;

/// Errors from making, restoring or deleting backups.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// The database isn't one that can be backed up or restored here: it
    /// isn't open, or isn't kept in a file on this server.
    #[error("{0:?} can't be backed up: only databases kept in files on this server can be")]
    Unsupported(BackupDatabase),
    /// There's no backup with that id.
    #[error("There's no backup {0}")]
    NotFound(String),
    /// The backup is damaged, so it wasn't restored.
    #[error("The backup is damaged, so it wasn't restored: {0}")]
    Invalid(String),
    /// There isn't enough free space where backups go, so none was made.
    #[error("There's no room for the backup: it needs {} MB, and {} has {} MB free", megabytes_needed(*needed), directory.display(), available / 1_000_000)]
    NoRoom {
        /// How many bytes the backup can take.
        needed: u64,
        /// How many bytes are free.
        available: u64,
        /// Where backups go.
        directory: PathBuf,
    },
    /// The backup was restored, but the server couldn't bring it up to date
    /// or start using it, so the database was put back as it was.
    #[error("Couldn't use the restored backup, so the database was put back as it was: {0}")]
    RolledBack(String),
    /// Reading or writing a file failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The database failed.
    #[error(transparent)]
    Database(#[from] switchy_database::DatabaseError),
    /// `SQLite` failed copying a backup into a database.
    #[cfg(feature = "sqlite")]
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}

/// Checks that `directory` has room for a backup of `needed` bytes. When the
/// system doesn't say, it's taken to have some: the copy fails if it hasn't.
#[cfg(feature = "sqlite")]
fn check_room(directory: &Path, needed: u64) -> Result<(), BackupError> {
    match fs4::available_space(directory) {
        Ok(available) if available < needed => Err(BackupError::NoRoom {
            needed,
            available,
            directory: directory.to_path_buf(),
        }),
        Ok(_) => Ok(()),
        Err(e) => {
            log::warn!(
                "Can't tell how much is free in {}: {e}",
                directory.display()
            );
            Ok(())
        }
    }
}

/// `bytes` in megabytes, rounded up.
const fn megabytes_needed(bytes: u64) -> u64 {
    bytes.div_ceil(1_000_000)
}

/// Errors reading [`BackupSettings`] from the environment.
#[derive(Debug, thiserror::Error)]
pub enum BackupSettingsError {
    /// A setting's value isn't valid.
    #[error("Invalid {name}: {value:?}: {reason}")]
    Invalid {
        /// The environment variable.
        name: &'static str,
        /// Its value.
        value: String,
        /// What's wrong with it.
        reason: &'static str,
    },
}

/// Turns scheduled backups on with `1` or `true`. They're off otherwise.
pub const ENABLED_VAR: &str = "MOOSICBOX_BACKUPS";
/// How many minutes apart scheduled backups are.
pub const INTERVAL_VAR: &str = "MOOSICBOX_BACKUP_INTERVAL_MINUTES";
/// How many scheduled backups of each database to keep.
pub const KEEP_VAR: &str = "MOOSICBOX_BACKUP_KEEP";
/// The folder backups go in.
pub const DIR_VAR: &str = "MOOSICBOX_BACKUP_DIR";

/// Where backups go and how they're made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSettings {
    /// Whether backups are made on a schedule. Backups can be made and
    /// restored on request either way.
    pub scheduled: bool,
    /// How long apart scheduled backups of each database are.
    pub interval: Duration,
    /// How many scheduled backups of each database to keep. Older ones are
    /// deleted as new ones are made. Backups made on request or before a
    /// restore are kept until they're deleted.
    pub keep: usize,
    /// The folder backups go in.
    pub directory: PathBuf,
}

impl BackupSettings {
    /// How long apart scheduled backups are unless set: a day.
    pub const DEFAULT_INTERVAL: Duration = Duration::from_hours(24);
    /// How many scheduled backups of each database are kept unless set.
    pub const DEFAULT_KEEP: usize = 7;

    /// The settings with scheduled backups off, keeping backups in
    /// `directory`.
    #[must_use]
    pub const fn new(directory: PathBuf) -> Self {
        Self {
            scheduled: false,
            interval: Self::DEFAULT_INTERVAL,
            keep: Self::DEFAULT_KEEP,
            directory,
        }
    }

    /// Reads the settings from the environment: [`ENABLED_VAR`],
    /// [`INTERVAL_VAR`], [`KEEP_VAR`] and [`DIR_VAR`]. Backups go in
    /// `default_directory` unless [`DIR_VAR`] says otherwise.
    ///
    /// # Errors
    ///
    /// * [`BackupSettingsError::Invalid`] if a variable's value isn't valid
    pub fn from_env(default_directory: PathBuf) -> Result<Self, BackupSettingsError> {
        Self::from_lookup(default_directory, |name| switchy_env::var(name).ok())
    }

    /// Reads the settings with `lookup`, which gives a variable's value.
    ///
    /// # Errors
    ///
    /// * [`BackupSettingsError::Invalid`] if a variable's value isn't valid
    pub fn from_lookup(
        default_directory: PathBuf,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, BackupSettingsError> {
        let mut settings = Self::new(default_directory);

        if let Some(value) = lookup(ENABLED_VAR) {
            settings.scheduled = match value.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => true,
                "" | "0" | "false" | "no" | "off" => false,
                _ => {
                    return Err(BackupSettingsError::Invalid {
                        name: ENABLED_VAR,
                        value,
                        reason: "use true or false",
                    });
                }
            };
        }

        if let Some(value) = lookup(INTERVAL_VAR) {
            let minutes = value
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|x| *x > 0)
                .ok_or_else(|| BackupSettingsError::Invalid {
                    name: INTERVAL_VAR,
                    value: value.clone(),
                    reason: "use a whole number of minutes, at least 1",
                })?;
            settings.interval = Duration::from_mins(minutes);
        }

        if let Some(value) = lookup(KEEP_VAR) {
            settings.keep = value
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|x| *x > 0)
                .ok_or_else(|| BackupSettingsError::Invalid {
                    name: KEEP_VAR,
                    value: value.clone(),
                    reason: "use a whole number, at least 1",
                })?;
        }

        if let Some(value) = lookup(DIR_VAR).filter(|x| !x.trim().is_empty()) {
            settings.directory = PathBuf::from(value);
        }

        Ok(settings)
    }
}

/// A database the server has open.
#[derive(Clone)]
pub struct LiveDatabase {
    /// The file it's kept in.
    pub path: PathBuf,
    /// The server's connection to it.
    pub database: Arc<Box<dyn Database>>,
}

impl std::fmt::Debug for LiveDatabase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveDatabase")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// An error from a [`DatabaseSource`].
pub type SourceError = Box<dyn std::error::Error + Send + Sync>;

/// The server's databases, as the backups see them.
#[async_trait::async_trait]
pub trait DatabaseSource: Send + Sync {
    /// The databases the server has: its config database and each
    /// profile's library database.
    fn databases(&self) -> Vec<BackupDatabase>;

    /// The open database `database`, if it's open and kept in a file that
    /// can be backed up.
    fn live(&self, database: &BackupDatabase) -> Option<LiveDatabase>;

    /// Brings `database` up to date after a backup was restored into it,
    /// such as by migrating an older backup's schema, and has the server
    /// pick up what changed.
    ///
    /// # Errors
    ///
    /// * If the restored database can't be used. The restore is undone.
    async fn restored(
        &self,
        database: &BackupDatabase,
        live: &LiveDatabase,
    ) -> Result<(), SourceError>;
}

/// The current time in milliseconds since the Unix epoch.
fn now_millis() -> u64 {
    switchy_time::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |x| u64::try_from(x.as_millis()).unwrap_or(u64::MAX))
}

/// Runs `f` on a thread that can block.
async fn blocking<T: Send + 'static>(
    name: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, BackupError> {
    switchy_async::runtime::Handle::current()
        .spawn_blocking_with_name(name, f)
        .await
        .map_err(|e| BackupError::Io(std::io::Error::other(e)))
}

/// The server's backups.
pub struct Backups {
    settings: BackupSettings,
    source: Arc<dyn DatabaseSource>,
    /// Held while making, restoring or deleting a backup, so they happen
    /// one at a time.
    operation: switchy_async::sync::Mutex<()>,
}

impl std::fmt::Debug for Backups {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backups")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl Backups {
    /// Backups of `source`'s databases, made and kept as `settings` say.
    #[must_use]
    pub fn new(settings: BackupSettings, source: Arc<dyn DatabaseSource>) -> Self {
        Self {
            settings,
            source,
            operation: switchy_async::sync::Mutex::new(()),
        }
    }

    /// Where backups go and how they're made.
    #[must_use]
    pub const fn settings(&self) -> &BackupSettings {
        &self.settings
    }

    /// Whether any of the server's databases can be backed up.
    #[must_use]
    pub fn supported(&self) -> bool {
        cfg!(feature = "sqlite")
            && self
                .source
                .databases()
                .iter()
                .any(|x| self.source.live(x).is_some())
    }

    /// Every backup, newest first.
    ///
    /// # Errors
    ///
    /// * If the backups folder can't be read
    pub async fn list(&self) -> Result<Vec<ApiBackup>, BackupError> {
        let root = self.settings.directory.clone();
        let backups = blocking("backup: list", move || store::list(&root)).await??;
        Ok(backups.into_iter().map(|x| x.info).collect())
    }

    /// Every backup, newest first, and how backups are made.
    ///
    /// # Errors
    ///
    /// * If the backups folder can't be read
    pub async fn overview(&self) -> Result<ApiBackups, BackupError> {
        Ok(ApiBackups {
            settings: ApiBackupSettings {
                supported: self.supported(),
                scheduled: self.settings.scheduled,
                interval_minutes: self.settings.interval.as_secs() / 60,
                keep: self.settings.keep,
                directory: self.settings.directory.display().to_string(),
            },
            backups: self.list().await?,
        })
    }

    /// The backup with `id`.
    async fn find(&self, id: &str) -> Result<StoredBackup, BackupError> {
        let root = self.settings.directory.clone();
        let owned_id = id.to_string();
        blocking("backup: find", move || store::find(&root, &owned_id))
            .await??
            .ok_or_else(|| BackupError::NotFound(id.to_string()))
    }

    /// Backs up `database` now, for `kind`.
    ///
    /// # Errors
    ///
    /// * [`BackupError::Unsupported`] if the database can't be backed up
    /// * [`BackupError::NoRoom`] if there isn't enough free space for it
    /// * If copying the database or writing the backup fails
    pub async fn back_up(
        &self,
        database: &BackupDatabase,
        kind: BackupKind,
    ) -> Result<ApiBackup, BackupError> {
        let _operation = self.operation.lock().await;
        let live = self
            .source
            .live(database)
            .ok_or_else(|| BackupError::Unsupported(database.clone()))?;
        let backup = self.copy(database, &live, kind).await?;
        if kind == BackupKind::Scheduled {
            self.prune(database).await;
        }
        Ok(backup.info)
    }

    /// Backs up every database that can be, for `kind`.
    ///
    /// # Errors
    ///
    /// * [`BackupError::Unsupported`] if none of the server's databases
    ///   can be backed up
    /// * The first failure, if backing up any database fails. The others
    ///   are still backed up.
    pub async fn back_up_all(&self, kind: BackupKind) -> Result<Vec<ApiBackup>, BackupError> {
        let databases = self
            .source
            .databases()
            .into_iter()
            .filter(|x| self.source.live(x).is_some())
            .collect::<Vec<_>>();
        if databases.is_empty() {
            return Err(BackupError::Unsupported(BackupDatabase::Config));
        }

        let mut backups = vec![];
        let mut first_error = None;
        for database in &databases {
            match self.back_up(database, kind).await {
                Ok(backup) => backups.push(backup),
                Err(e) => {
                    log::error!("Failed to back up {database:?}: {e}");
                    first_error.get_or_insert(e);
                }
            }
        }

        first_error.map_or(Ok(backups), Err)
    }

    /// Copies `live` into a new backup of `database` for `kind`, if there's
    /// room for it. The caller holds the operation lock.
    #[cfg_attr(
        not(feature = "sqlite"),
        allow(clippy::unused_async, clippy::unused_async_trait_impl)
    )]
    async fn copy(
        &self,
        database: &BackupDatabase,
        live: &LiveDatabase,
        kind: BackupKind,
    ) -> Result<StoredBackup, BackupError> {
        #[cfg(feature = "sqlite")]
        {
            let (path, _created) =
                store::new_backup(&self.settings.directory, database, kind, now_millis())?;
            // Those of backups that were interrupted, as this is the only one now
            store::remove_partial(&self.settings.directory, database)?;
            check_room(
                &self.settings.directory,
                sqlite::size(&**live.database).await?,
            )?;

            let partial = path.with_extension(store::PARTIAL_EXTENSION);

            if let Err(e) = sqlite::copy(&**live.database, &partial).await {
                let _ = std::fs::remove_file(&partial);
                return Err(e.into());
            }
            std::fs::rename(&partial, &path)?;

            let backup = store::describe(database, &path)?;
            log::info!(
                "Backed up {database:?} to {} ({} bytes)",
                path.display(),
                backup.info.size
            );
            Ok(backup)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = (live, kind);
            Err(BackupError::Unsupported(database.clone()))
        }
    }

    /// Deletes `database`'s scheduled backups past the number to keep.
    async fn prune(&self, database: &BackupDatabase) {
        let root = self.settings.directory.clone();
        let owned = database.clone();
        let keep = self.settings.keep;

        let pruned = blocking("backup: prune", move || -> std::io::Result<()> {
            let old = store::list_database(&root, &owned)?
                .into_iter()
                .filter(|x| x.info.kind == BackupKind::Scheduled)
                .skip(keep);
            for backup in old {
                log::debug!("Deleting old backup {}", backup.path.display());
                std::fs::remove_file(&backup.path)?;
            }
            Ok(())
        })
        .await;

        match pruned {
            Ok(Ok(())) => {}
            Ok(Err(e)) => log::error!("Failed to delete old backups of {database:?}: {e}"),
            Err(e) => log::error!("Failed to delete old backups of {database:?}: {e}"),
        }
    }

    /// Checks that the backup with `id` is whole and readable.
    ///
    /// # Errors
    ///
    /// * [`BackupError::NotFound`] if there's no such backup
    /// * If the backups folder can't be read
    pub async fn verify(&self, id: &str) -> Result<ApiVerify, BackupError> {
        let backup = self.find(id).await?;
        let problem = Self::problem(backup.path).await?;
        Ok(ApiVerify {
            valid: problem.is_none(),
            error: problem,
        })
    }

    /// What's wrong with the backup at `path`, if anything.
    #[cfg_attr(
        not(feature = "sqlite"),
        allow(clippy::unused_async, clippy::unused_async_trait_impl)
    )]
    async fn problem(path: PathBuf) -> Result<Option<String>, BackupError> {
        #[cfg(feature = "sqlite")]
        {
            blocking("backup: verify", move || sqlite::verify(&path).err()).await
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = path;
            Ok(Some("SQLite backups aren't supported here".to_string()))
        }
    }

    /// Restores the backup with `id` over the database it's a backup of,
    /// first backing that database up so the restore can be undone.
    ///
    /// The database is replaced in one transaction while the server keeps
    /// running, then brought up to date by the [`DatabaseSource`]. If that
    /// fails, the database is put back as it was.
    ///
    /// # Errors
    ///
    /// * [`BackupError::NotFound`] if there's no such backup
    /// * [`BackupError::Unsupported`] if its database isn't open here
    /// * [`BackupError::Invalid`] if the backup is damaged
    /// * [`BackupError::RolledBack`] if the restored database couldn't be
    ///   used
    /// * If backing up the current database or copying the backup fails, in
    ///   which case the database is unchanged
    pub async fn restore(&self, id: &str) -> Result<ApiRestore, BackupError> {
        let _operation = self.operation.lock().await;

        let backup = self.find(id).await?;
        let database = backup.info.database.clone();
        let live = self
            .source
            .live(&database)
            .ok_or_else(|| BackupError::Unsupported(database.clone()))?;

        if let Some(problem) = Self::problem(backup.path.clone()).await? {
            return Err(BackupError::Invalid(problem));
        }

        let safety = self.copy(&database, &live, BackupKind::PreRestore).await?;

        log::info!(
            "Restoring {database:?} from {} (kept the current one as {})",
            backup.path.display(),
            safety.path.display()
        );
        Self::copy_into(&live.path, &backup.path).await?;

        if let Err(e) = self.source.restored(&database, &live).await {
            log::error!("Failed to use restored {database:?}, putting it back: {e}");
            Self::copy_into(&live.path, &safety.path).await?;
            if let Err(e) = self.source.restored(&database, &live).await {
                log::error!("Failed to reload {database:?} after putting it back: {e}");
            }
            return Err(BackupError::RolledBack(e.to_string()));
        }

        log::info!("Restored {database:?} from {}", backup.path.display());

        Ok(ApiRestore {
            restored: backup.info,
            safety_backup: safety.info,
        })
    }

    /// Copies the backup at `backup` into the live database at `live`.
    #[cfg_attr(
        not(feature = "sqlite"),
        allow(clippy::unused_async, clippy::unused_async_trait_impl)
    )]
    async fn copy_into(live: &Path, backup: &Path) -> Result<(), BackupError> {
        #[cfg(feature = "sqlite")]
        {
            let live = live.to_path_buf();
            let backup = backup.to_path_buf();
            blocking("backup: restore", move || {
                sqlite::restore(&live, &backup, sqlite::RESTORE_TIMEOUT)
            })
            .await??;
            Ok(())
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = (live, backup);
            Err(BackupError::Unsupported(BackupDatabase::Config))
        }
    }

    /// Deletes the backup with `id`.
    ///
    /// # Errors
    ///
    /// * [`BackupError::NotFound`] if there's no such backup
    /// * If the backup can't be deleted
    pub async fn delete(&self, id: &str) -> Result<(), BackupError> {
        let _operation = self.operation.lock().await;
        let backup = self.find(id).await?;
        std::fs::remove_file(&backup.path)?;
        log::info!("Deleted backup {}", backup.path.display());
        Ok(())
    }

    /// When each database that can be backed up is next due a scheduled
    /// backup, in milliseconds since the Unix epoch: right away if it's
    /// never had one.
    async fn due(&self) -> Result<Vec<(BackupDatabase, u64)>, BackupError> {
        let interval = u64::try_from(self.settings.interval.as_millis()).unwrap_or(u64::MAX);
        let backups = self.list().await?;

        Ok(self
            .source
            .databases()
            .into_iter()
            .filter(|x| self.source.live(x).is_some())
            .map(|database| {
                let last = backups
                    .iter()
                    .filter(|x| x.kind == BackupKind::Scheduled && x.database == database)
                    .map(|x| x.created)
                    .max();
                let due = last.map_or(0, |x| x.saturating_add(interval));
                (database, due)
            })
            .collect())
    }

    /// Makes each scheduled backup that's due, and returns how long until
    /// the next one is.
    async fn run_due(&self) -> Duration {
        let due = match self.due().await {
            Ok(due) => due,
            Err(e) => {
                log::error!("Failed to check which backups are due: {e}");
                return self.settings.interval;
            }
        };

        let now = now_millis();
        for (database, _) in due.iter().filter(|(_, due)| *due <= now) {
            if let Err(e) = self.back_up(database, BackupKind::Scheduled).await {
                log::error!("Scheduled backup of {database:?} failed: {e}");
            }
        }

        let now = now_millis();
        let interval = u64::try_from(self.settings.interval.as_millis()).unwrap_or(u64::MAX);
        let next = due
            .iter()
            .map(|(_, due)| if *due <= now { interval } else { due - now })
            .min()
            .unwrap_or(interval);

        // At least a minute apart, so a failing backup isn't retried in a
        // tight loop
        Duration::from_millis(next.max(60_000))
    }

    /// Makes scheduled backups until `token` is cancelled: each database's
    /// first one right away, then one each interval after its last. Does
    /// nothing when scheduled backups are off, and logs why when none of
    /// the server's databases can be backed up.
    pub async fn run_schedule(&self, token: CancellationToken) {
        if !self.settings.scheduled {
            log::debug!("Scheduled backups are off");
            return;
        }
        if !self.supported() {
            log::warn!(
                "Scheduled backups are on, but this server's databases can't be backed up: only SQLite databases kept in files on the server can be. Back up a PostgreSQL database with its own tools, such as pg_dump."
            );
            return;
        }

        log::info!(
            "Backing up databases every {} minutes to {}, keeping {} of each",
            self.settings.interval.as_secs() / 60,
            self.settings.directory.display(),
            self.settings.keep
        );

        loop {
            let wait = self.run_due().await;
            log::debug!("Next scheduled backup check in {}s", wait.as_secs());
            switchy_async::select! {
                () = token.cancelled() => {
                    log::debug!("Scheduled backups stopped");
                    return;
                }
                () = switchy_async::time::sleep(wait) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn lookup<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        }
    }

    #[test]
    fn settings_default_to_no_schedule() {
        let settings = BackupSettings::from_lookup("/default".into(), lookup(&[])).unwrap();
        assert_eq!(settings, BackupSettings::new("/default".into()));
        assert!(!settings.scheduled);
        assert_eq!(settings.keep, 7);
        assert_eq!(settings.interval, Duration::from_hours(24));
    }

    #[test]
    fn settings_read_every_variable() {
        let settings = BackupSettings::from_lookup(
            "/default".into(),
            lookup(&[
                (ENABLED_VAR, "true"),
                (INTERVAL_VAR, "90"),
                (KEEP_VAR, "3"),
                (DIR_VAR, "/srv/backups"),
            ]),
        )
        .unwrap();
        assert_eq!(
            settings,
            BackupSettings {
                scheduled: true,
                interval: Duration::from_mins(90),
                keep: 3,
                directory: "/srv/backups".into(),
            }
        );
    }

    #[test]
    fn settings_reject_values_that_dont_make_sense() {
        for vars in [
            [(ENABLED_VAR, "sometimes")],
            [(INTERVAL_VAR, "0")],
            [(INTERVAL_VAR, "daily")],
            [(KEEP_VAR, "0")],
            [(KEEP_VAR, "-1")],
        ] {
            assert!(
                BackupSettings::from_lookup("/default".into(), lookup(&vars)).is_err(),
                "{vars:?}"
            );
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn a_backup_there_is_no_room_for_says_how_much_it_needs() {
        let directory = tempfile::tempdir().unwrap();
        assert!(check_room(directory.path(), 1).is_ok());
        let error = check_room(directory.path(), u64::MAX).unwrap_err();
        assert!(matches!(error, BackupError::NoRoom { .. }), "{error:?}");
        let error = error.to_string();
        assert!(error.contains("needs 18446744073710 MB"), "{error}");
    }
}
