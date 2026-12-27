//! The server's databases, as its backups see them.
//!
//! Backups cover the config database and each profile's library database,
//! when they're `SQLite` files on this server. After a backup is restored,
//! the database is migrated up to date, and a restored config database's
//! profiles are set up.

use std::{path::PathBuf, sync::Arc};

use moosicbox_backup::{
    BackupSettings, Backups, DatabaseSource, LiveDatabase, SourceError, models::BackupDatabase,
};
use moosicbox_config::{AppType, profile_name::check_profile_name};
use switchy_database::profiles::PROFILES;

/// The server's databases, for its backups.
pub struct ServerDatabases {
    app_type: AppType,
}

#[async_trait::async_trait]
impl DatabaseSource for ServerDatabases {
    fn databases(&self) -> Vec<BackupDatabase> {
        std::iter::once(BackupDatabase::Config)
            .chain(
                PROFILES
                    .names()
                    .into_iter()
                    .map(|profile| BackupDatabase::Library { profile }),
            )
            .collect()
    }

    fn live(&self, #[allow(unused)] database: &BackupDatabase) -> Option<LiveDatabase> {
        // Only SQLite databases kept in files can be backed up
        #[cfg(all(
            feature = "sqlite",
            not(feature = "postgres"),
            not(feature = "simulator")
        ))]
        {
            match database {
                BackupDatabase::Config => Some(LiveDatabase {
                    path: crate::db::get_config_db_path(self.app_type)?,
                    database: crate::CONFIG_DB.read().unwrap().as_ref()?.database.clone(),
                }),
                BackupDatabase::Library { profile } => Some(LiveDatabase {
                    path: crate::db::get_profile_library_db_path(self.app_type, profile)?,
                    database: PROFILES.get(profile)?.database,
                }),
            }
        }
        #[cfg(not(all(
            feature = "sqlite",
            not(feature = "postgres"),
            not(feature = "simulator")
        )))]
        {
            None
        }
    }

    async fn restored(
        &self,
        database: &BackupDatabase,
        #[allow(unused)] live: &LiveDatabase,
    ) -> Result<(), SourceError> {
        match database {
            BackupDatabase::Config => {
                #[cfg(any(feature = "sqlite", feature = "postgres"))]
                moosicbox_schema::migrate_config(&**live.database)
                    .await
                    .map_err(|e| format!("Failed to migrate the config database: {e:?}"))?;

                set_up_restored_profiles(self.app_type, live).await
            }
            BackupDatabase::Library { profile } => {
                #[cfg(any(feature = "sqlite", feature = "postgres"))]
                moosicbox_schema::migrate_library(&**live.database)
                    .await
                    .map_err(|e| {
                        format!("Failed to migrate the library database of {profile}: {e:?}")
                    })?;
                log::debug!("Restored the library database of {profile}");
                Ok(())
            }
        }
    }
}

/// Sets up the profiles a restored config database has that the server
/// doesn't. Profiles the server has that the restored database doesn't stay
/// until the server restarts; their libraries stay on disk either way.
async fn set_up_restored_profiles(
    app_type: AppType,
    live: &LiveDatabase,
) -> Result<(), SourceError> {
    let config_database = switchy_database::config::ConfigDatabase {
        database: live.database.clone(),
    };
    let restored = moosicbox_config::get_profiles(&config_database)
        .await?
        .into_iter()
        .map(|x| x.name)
        .collect::<Vec<_>>();
    let loaded = PROFILES.names();

    let added = restored
        .iter()
        .filter(|x| !loaded.contains(x))
        .cloned()
        .collect::<Vec<_>>();
    let missing = loaded
        .iter()
        .filter(|x| !restored.contains(x))
        .cloned()
        .collect::<Vec<_>>();

    if !missing.is_empty() {
        log::warn!(
            "The restored config database doesn't have the profiles {missing:?}. They stay until the server restarts, and their libraries stay on disk."
        );
        for advice in keep_library_advice(app_type, &missing, &restored) {
            log::warn!("{advice}");
        }
    }

    if !added.is_empty() {
        log::info!("Setting up the restored profiles {added:?}");
        moosicbox_profiles::events::trigger_profiles_updated_event(added, vec![])
            .await
            .map_err(|errors| {
                format!(
                    "Failed to set up the restored profiles: {}",
                    errors
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            })?;
    }

    Ok(())
}

/// How to keep using the library of each of the `missing` profiles, which the
/// server has and the `restored` config database doesn't.
pub fn keep_library_advice(
    #[allow(unused)] app_type: AppType,
    missing: &[String],
    restored: &[String],
) -> Vec<String> {
    // The profiles there are once those that can be created again are
    let mut kept = restored.to_vec();
    let mut refused = vec![];
    let mut advice = vec![];

    for name in missing {
        match check_profile_name(name, kept.iter().map(String::as_str)) {
            Ok(()) => {
                advice.push(format!(
                    "To keep using the library of '{name}', create the profile again."
                ));
                kept.push(name.clone());
            }
            Err(e) => refused.push((name, e)),
        }
    }

    for (name, e) in refused {
        // Another name for a profile's folder, like `./master`: renaming it
        // would take the library from that profile
        #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
        match crate::db::get_profile_sharing_library(app_type, name, &kept) {
            Ok(Some(other)) => {
                advice.push(format!(
                    "'{name}' can't be created again: {e}. Its library is still used by the profile '{other}', which has the same folder: leave the folder as it is."
                ));
                continue;
            }
            Ok(None) => {}
            Err(io) => {
                advice.push(format!(
                    "'{name}' can't be created again: {e}. Whether another profile uses its library can't be told: {io}"
                ));
                continue;
            }
        }
        advice.push(format!(
            "'{name}' can't be created again: {e}. To keep using its library, stop the server, give the profile's folder '{}' a name that's allowed directly in the profiles folder, and create a profile with that name.",
            moosicbox_config::get_profile_dir_path(app_type, name)
                .unwrap_or_default()
                .display()
        ));
    }

    advice
}

/// The folder backups go in unless `MOOSICBOX_BACKUP_DIR` says otherwise:
/// `backups` in the app's config folder.
fn default_directory(app_type: AppType) -> PathBuf {
    moosicbox_config::get_app_config_dir_path(app_type)
        .map_or_else(|| PathBuf::from("backups"), |x| x.join("backups"))
}

/// The settings from the environment. Invalid ones are logged, and the defaults
/// used, which make no scheduled backups.
fn settings(app_type: AppType) -> BackupSettings {
    let directory = default_directory(app_type);
    BackupSettings::from_env(directory.clone()).unwrap_or_else(|e| {
        log::error!("{e}. Scheduled backups are off.");
        BackupSettings::new(directory)
    })
}

/// The server's backups, with settings from the environment. Invalid
/// settings are logged, and the defaults used, which make no scheduled
/// backups.
#[must_use]
pub fn init(app_type: AppType) -> Backups {
    Backups::new(settings(app_type), Arc::new(ServerDatabases { app_type }))
}

/// Backs up the library `database` of `profile`, which isn't migrated yet, if
/// migrating it merges duplicates. Returns whether it does.
///
/// Only `SQLite` databases kept in files are backed up. For `PostgreSQL`, the log says
/// that there's no backup.
///
/// # Errors
///
/// * What to tell the user, if the database can't be read or backed up. It mustn't be
///   migrated then.
#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub async fn back_up_before_merging(
    #[allow(unused)] app_type: AppType,
    profile: &str,
    database: &Arc<Box<dyn switchy_database::Database>>,
) -> Result<bool, String> {
    let is_merging = moosicbox_schema::has_duplicates_to_merge(&***database)
        .await
        .map_err(|e| format!("Couldn't look for duplicates in the library of {profile}: {e}"))?;

    #[cfg(all(
        feature = "sqlite",
        not(feature = "postgres"),
        not(feature = "simulator")
    ))]
    if is_merging && let Some(path) = crate::db::get_profile_library_db_path(app_type, profile) {
        let live = LiveDatabase {
            path,
            database: database.clone(),
        };
        let backup = opening::back_up(settings(app_type), profile, live).await?;
        log::warn!(
            "Merging the duplicate tracks in the library of {profile}. It's kept as it was in {} until you delete that file.",
            backup.display()
        );
    }

    #[cfg(feature = "postgres")]
    if is_merging {
        log::warn!(
            "Merging the duplicate tracks in the library of {profile}, which can't be undone. The server doesn't back up PostgreSQL databases: use pg_dump to keep one as it is before an update."
        );
    }

    Ok(is_merging)
}

#[cfg(all(
    test,
    feature = "sqlite-sqlx",
    not(feature = "postgres"),
    not(feature = "simulator")
))]
pub use opening::tests::library as library_with_duplicates;

/// Backing up a library that's being opened.
#[cfg(all(
    feature = "sqlite",
    not(feature = "postgres"),
    not(feature = "simulator")
))]
mod opening {
    use std::path::{Path, PathBuf};

    use moosicbox_backup::{BackupError, models::BackupKind};

    use super::{
        Arc, BackupDatabase, BackupSettings, Backups, DatabaseSource, LiveDatabase, SourceError,
    };

    /// The one library being opened, which isn't among the server's databases yet.
    struct OpeningLibrary {
        database: BackupDatabase,
        live: LiveDatabase,
    }

    #[async_trait::async_trait]
    impl DatabaseSource for OpeningLibrary {
        fn databases(&self) -> Vec<BackupDatabase> {
            vec![self.database.clone()]
        }

        fn live(&self, database: &BackupDatabase) -> Option<LiveDatabase> {
            (*database == self.database).then(|| self.live.clone())
        }

        async fn restored(&self, _: &BackupDatabase, _: &LiveDatabase) -> Result<(), SourceError> {
            Ok(())
        }
    }

    /// Backs up the library `live` of `profile` as `settings` say, checks the backup, and
    /// returns where it is.
    ///
    /// When it's as it was in its last backup, that one is used: a migration that's
    /// interrupted again and again would fill the disk otherwise.
    ///
    /// # Errors
    ///
    /// * What to tell the user, if it can't be backed up
    pub async fn back_up(
        settings: BackupSettings,
        profile: &str,
        live: LiveDatabase,
    ) -> Result<PathBuf, String> {
        let directory = settings.directory.clone();
        let failed = |reason: &str| {
            format!(
                "The library of {profile} has duplicate tracks to merge, and couldn't be backed up to {} before that, so nothing was changed. {reason}",
                directory.display()
            )
        };
        let make_room = format!(
            "Make room, or set {} to a folder that has it, and start the server again.",
            moosicbox_backup::DIR_VAR
        );

        match checked_backup(settings, profile, live).await {
            Ok((backup, None)) => Ok(directory.join(backup)),
            Ok((_, Some(problem))) => Err(failed(&format!(
                "The backup was damaged: {problem}. Check the drive it's on, and start the server again."
            ))),
            Err(e @ BackupError::NoRoom { .. }) => Err(failed(&format!("{e}. {make_room}"))),
            Err(e) => {
                let e = e.to_string();
                // Something else can take what was free
                let is_full = e.contains("disk is full") || e.contains("No space left");
                Err(failed(&if is_full {
                    format!("There's no room for it. {make_room}")
                } else {
                    format!(
                        "{e}. Backups can go to another folder with {}.",
                        moosicbox_backup::DIR_VAR
                    )
                }))
            }
        }
    }

    /// Backs up the library `live` of `profile`, and returns the backup's ID, or that and
    /// what's wrong with it. A damaged one is deleted.
    async fn checked_backup(
        settings: BackupSettings,
        profile: &str,
        live: LiveDatabase,
    ) -> Result<(String, Option<String>), BackupError> {
        let directory = settings.directory.clone();
        let database = BackupDatabase::Library {
            profile: profile.to_string(),
        };
        let backups = Backups::new(
            settings,
            Arc::new(OpeningLibrary {
                database: database.clone(),
                live,
            }),
        );

        let last = backups
            .list()
            .await?
            .into_iter()
            .find(|x| x.database == database && x.kind == BackupKind::Manual);
        let backup = backups.back_up(&database, BackupKind::Manual).await?;
        let check = backups.verify(&backup.id).await?;
        if !check.valid {
            backups.delete(&backup.id).await?;
            return Ok((backup.id, Some(check.error.unwrap_or_default())));
        }
        if let Some(last) = last
            && last.size == backup.size
            && is_same(&directory.join(&last.id), &directory.join(&backup.id))?
        {
            backups.delete(&backup.id).await?;
            return Ok((last.id, None));
        }
        Ok((backup.id, None))
    }

    /// Whether two files have the same contents.
    fn is_same(a: &Path, b: &Path) -> std::io::Result<bool> {
        use std::io::{BufRead as _, BufReader};

        let (mut a, mut b) = (
            BufReader::new(std::fs::File::open(a)?),
            BufReader::new(std::fs::File::open(b)?),
        );
        loop {
            let (left, right) = (a.fill_buf()?, b.fill_buf()?);
            let read = left.len().min(right.len());
            if left[..read] != right[..read] {
                return Ok(false);
            }
            if read == 0 {
                return Ok(left.len() == right.len());
            }
            a.consume(read);
            b.consume(read);
        }
    }

    #[cfg(test)]
    pub mod tests {
        use switchy_database::{Database, query::FilterableQuery as _};

        use super::*;

        const MERGE: &str = "2026-12-26-230000_identify_local_tracks_by_their_file";

        /// A library file with two tracks of one file, before they're merged.
        pub async fn library(path: &Path) -> Arc<Box<dyn Database>> {
            let db = switchy_database_connection::init(Some(path), None)
                .await
                .unwrap();
            moosicbox_schema::migrate_library(&*db).await.unwrap();
            let migrations = moosicbox_schema::get_sqlite_library_migrations()
                .await
                .unwrap();
            let merge = migrations.iter().find(|x| x.id() == MERGE).unwrap();
            db.delete("__moosicbox_schema_migrations")
                .where_eq("id", MERGE)
                .execute(&*db)
                .await
                .unwrap();
            merge.down(&*db).await.unwrap();
            // A single insert can return before other connections see its row
            let tx = db.begin_transaction().await.unwrap();
            for (table, id) in [("artists", "id"), ("albums", "artist_id")] {
                tx.insert(table)
                    .value(id, 1)
                    .value("title", "Title")
                    .execute(&*tx)
                    .await
                    .unwrap();
            }
            for title in ["Sng", "Song"] {
                tx.insert("tracks")
                    .value("album_id", 1)
                    .value("number", 1)
                    .value("title", title)
                    .value("duration", 1.5)
                    .value("file", "/music/1.mp3")
                    .execute(&*tx)
                    .await
                    .unwrap();
            }
            tx.commit().await.unwrap();
            Arc::new(db)
        }

        async fn tracks(db: &dyn Database) -> usize {
            let tracks = db.select("tracks").columns(&["id"]);
            tracks.execute(db).await.unwrap().len()
        }

        #[switchy_async::test(real_time)]
        async fn a_library_is_kept_as_it_was_before_its_tracks_are_merged() {
            let directory = tempfile::tempdir().unwrap();
            let live = LiveDatabase {
                path: directory.path().join("library.db"),
                database: library(&directory.path().join("library.db")).await,
            };
            let db = live.database.clone();
            let settings = BackupSettings::new(directory.path().join("backups"));
            assert!(
                moosicbox_schema::has_duplicates_to_merge(&**db)
                    .await
                    .unwrap()
            );

            // What a start that was killed left
            let partial = settings.directory.join("library/main/1-manual.partial");
            std::fs::create_dir_all(partial.parent().unwrap()).unwrap();
            std::fs::write(&partial, "half").unwrap();

            let first = back_up(settings.clone(), "main", live.clone())
                .await
                .unwrap();
            // Again, as after a migration that didn't get through
            let again = back_up(settings.clone(), "main", live.clone())
                .await
                .unwrap();
            assert_eq!(first, again);
            assert_eq!(
                std::fs::read_dir(first.parent().unwrap()).unwrap().count(),
                1
            );

            moosicbox_schema::migrate_library(&**db).await.unwrap();
            assert_eq!(tracks(&**db).await, 1);
            assert!(
                !moosicbox_schema::has_duplicates_to_merge(&**db)
                    .await
                    .unwrap()
            );
            let kept = switchy_database_connection::init(Some(&first), None)
                .await
                .unwrap();
            assert_eq!(tracks(&*kept).await, 2);

            // It isn't the same library any more
            let other = back_up(settings, "main", live).await.unwrap();
            assert_ne!(first, other);
        }

        #[switchy_async::test(real_time)]
        async fn says_what_to_do_when_the_backup_cant_be_made() {
            let directory = tempfile::tempdir().unwrap();
            let live = LiveDatabase {
                path: directory.path().join("library.db"),
                database: library(&directory.path().join("library.db")).await,
            };
            let blocked = directory.path().join("blocked");
            std::fs::write(&blocked, "a file, not a folder").unwrap();

            let error = back_up(BackupSettings::new(blocked), "main", live)
                .await
                .unwrap_err();
            assert!(error.contains("nothing was changed"), "{error}");
            assert!(error.contains("MOOSICBOX_BACKUP_DIR"), "{error}");
        }
    }
}
