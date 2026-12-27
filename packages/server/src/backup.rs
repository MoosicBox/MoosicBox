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

/// The server's backups, with settings from the environment. Invalid
/// settings are logged, and the defaults used, which make no scheduled
/// backups.
#[must_use]
pub fn init(app_type: AppType) -> Backups {
    let directory = default_directory(app_type);
    let settings = BackupSettings::from_env(directory.clone()).unwrap_or_else(|e| {
        log::error!("{e}. Scheduled backups are off.");
        BackupSettings::new(directory)
    });

    Backups::new(settings, Arc::new(ServerDatabases { app_type }))
}
