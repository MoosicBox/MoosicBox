//! Profile management event handling and initialization.
//!
//! This module handles profile lifecycle events including creating and removing profiles,
//! initializing profile-specific databases, and registering each profile's media APIs
//! (Library music and video, Tidal, Qobuz, `YouTube`) in
//! `moosicbox_media_api::profiles::PROFILES`.

use std::sync::Arc;

use moosicbox_config::AppType;
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_media_api::MediaApis;
#[cfg(any(feature = "library", feature = "qobuz", feature = "tidal"))]
use moosicbox_music_api::MusicApi as _;
use moosicbox_profiles::events::{
    BoxErrorSend, on_profiles_updated_event, trigger_profiles_updated_event,
};
#[cfg(feature = "youtube")]
use moosicbox_youtube::profiles::YoutubeProfiles;
use switchy_database::{Database, config::ConfigDatabase};

/// Errors that can occur when adding a new profile.
#[derive(Debug, thiserror::Error)]
pub enum AddProfileError {
    /// Database query error.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// The profile's name leads out of the profiles folder.
    #[cfg(feature = "sqlite")]
    #[error(
        "The name leads out of the profiles folder '{profiles}'. To keep using a library at '{library}', move it to 'db/library.db' in a new folder in there, and create a profile with that folder's name"
    )]
    OutsideFolder {
        /// The folder that has the profiles' folders.
        profiles: String,
        /// Where the profile's library was looked for before.
        library: String,
    },
    /// The profile's name can't be a folder, or its folder can't be made.
    #[cfg(feature = "sqlite")]
    #[error("There can be no folder for the library")]
    Folder,
    /// The library database can't be opened.
    #[error("Failed to open the library database: {0}")]
    InitDatabase(#[from] switchy_database_connection::InitDbError),
    /// The library has duplicate tracks to merge and couldn't be backed up, so it wasn't
    /// migrated. It's what to tell the user.
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    #[error("{0}")]
    BackUp(String),
    /// The library database can't be migrated.
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    #[error("Failed to migrate the library database: {0}")]
    Migrate(#[from] moosicbox_schema::MigrateError),
    /// Tidal music service configuration error.
    #[cfg(feature = "tidal")]
    #[error(transparent)]
    TidalConfig(#[from] moosicbox_tidal::TidalConfigError),
    /// Qobuz music service configuration error.
    #[cfg(feature = "qobuz")]
    #[error(transparent)]
    QobuzConfig(#[from] moosicbox_qobuz::QobuzConfigError),
    /// The profile's config file couldn't be read
    #[cfg(feature = "youtube")]
    #[error(transparent)]
    ConfigFile(#[from] moosicbox_config::file::ConfigError),
    /// `YouTube` couldn't be set up for the profile
    #[cfg(feature = "youtube")]
    #[error(transparent)]
    Youtube(#[from] moosicbox_youtube::profiles::YoutubeProfileError),
}

/// Adds a new profile with its database connection and music API instances.
///
/// This function creates a profile-specific database, runs migrations, and initializes media
/// APIs for all enabled services (Library, Tidal, Qobuz, `YouTube`). A library whose
/// migration merges tracks is backed up first. When any of it fails, the profile isn't
/// loaded, and what was created for it is removed.
///
/// # Errors
///
/// * [`AddProfileError::DatabaseFetch`] - If database operations fail
/// * [`AddProfileError::OutsideFolder`] - If the profile's name leads out of the profiles folder
///   (with `sqlite` feature, non-simulator mode)
/// * [`AddProfileError::Folder`] - If there can be no folder for the profile (with `sqlite`
///   feature, non-simulator mode)
/// * [`AddProfileError::InitDatabase`] - If the library database can't be opened
/// * [`AddProfileError::BackUp`] - If the library has tracks to merge and can't be backed up
///   (with `sqlite` or `postgres` features)
/// * [`AddProfileError::Migrate`] - If the library database can't be migrated (with `sqlite` or
///   `postgres` features)
/// * [`AddProfileError::TidalConfig`] - If Tidal API initialization fails (with `tidal` feature)
/// * [`AddProfileError::QobuzConfig`] - If Qobuz API initialization fails (with `qobuz` feature)
/// * [`AddProfileError::ConfigFile`] - If the profile's config file can't be read (with
///   `youtube` feature)
/// * [`AddProfileError::Youtube`] - If the `YouTube` provider can't be set up (with `youtube`
///   feature)
async fn add_profile(
    #[allow(unused)] app_type: AppType,
    profile: &str,
    #[cfg(feature = "youtube")] youtube: &YoutubeProfiles,
) -> Result<(), AddProfileError> {
    #[cfg(all(not(feature = "postgres"), feature = "sqlite"))]
    let missing = MissingPaths::find(app_type, profile);

    let result = set_up_profile(
        app_type,
        profile,
        #[cfg(feature = "youtube")]
        youtube,
    )
    .await;

    if result.is_err() {
        unload_profile(
            profile,
            #[cfg(feature = "youtube")]
            youtube,
        )
        .await;
        #[cfg(all(not(feature = "postgres"), feature = "sqlite"))]
        missing.remove().await;
    }

    result
}

/// What a profile's library lacked before the profile was set up.
#[cfg(all(not(feature = "postgres"), feature = "sqlite"))]
struct MissingPaths {
    /// The library database, if there was none.
    library: Option<std::path::PathBuf>,
    /// The folders for it that didn't exist, innermost first.
    folders: Vec<std::path::PathBuf>,
}

#[cfg(all(not(feature = "postgres"), feature = "sqlite"))]
impl MissingPaths {
    fn find(app_type: AppType, profile: &str) -> Self {
        let Some(library) = crate::db::get_profile_library_db_path(app_type, profile) else {
            return Self {
                library: None,
                folders: vec![],
            };
        };
        // A path that can't be looked up counts as there, so it stays. So does a link whose
        // target is gone, which may be back once a disk is mounted.
        let is_missing = |path: &std::path::Path| {
            path.symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        };
        let folders = library
            .ancestors()
            .skip(1)
            .take_while(|x| is_missing(x))
            .map(std::path::Path::to_path_buf)
            .collect::<Vec<_>>();
        // Behind a folder that can't be reached now, the library may be there after all
        let is_reachable = library
            .ancestors()
            .nth(1 + folders.len())
            .is_some_and(std::path::Path::is_dir);

        Self {
            library: (is_reachable && is_missing(&library)).then_some(library),
            folders,
        }
    }

    /// Removes what was created since.
    async fn remove(self) {
        if let Some(library) = self.library
            && let Err(e) = remove_library(&library).await
        {
            log::error!("Failed to remove {}: {e:?}", library.display());
        }
        for folder in self.folders {
            // Fails for one that something else was put into, which stays
            if let Err(e) = tokio::fs::remove_dir(&folder).await {
                log::debug!("Didn't remove {}: {e:?}", folder.display());
            }
        }
    }
}

/// Deletes the library database at `path` and the files SQLite keeps beside it.
#[cfg(all(not(feature = "postgres"), feature = "sqlite"))]
async fn remove_library(path: &std::path::Path) -> std::io::Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        match tokio::fs::remove_file(&file).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Why there's no folder for `profile`'s library.
#[cfg(feature = "sqlite")]
fn no_folder(app_type: AppType, profile: &str) -> AddProfileError {
    match moosicbox_config::get_profiles_dir_path(app_type) {
        Some(profiles) if moosicbox_config::get_profile_dir_path(app_type, profile).is_none() => {
            AddProfileError::OutsideFolder {
                library: profiles
                    .join(profile)
                    .join("db")
                    .join("library.db")
                    .display()
                    .to_string(),
                profiles: profiles.display().to_string(),
            }
        }
        _ => AddProfileError::Folder,
    }
}

async fn set_up_profile(
    #[allow(unused)] app_type: AppType,
    profile: &str,
    #[cfg(feature = "youtube")] youtube: &YoutubeProfiles,
) -> Result<(), AddProfileError> {
    log::debug!("add_profile: app_type={app_type} profile={profile}");

    #[cfg(feature = "sqlite")]
    let library_db_profile_path = {
        if cfg!(feature = "simulator") {
            None
        } else {
            Some(
                crate::db::make_profile_library_db_path(app_type, profile)
                    .ok_or_else(|| no_folder(app_type, profile))?,
            )
        }
    };

    let library_db = switchy_database_connection::init(
        #[cfg(feature = "sqlite")]
        library_db_profile_path.as_deref(),
        None,
    )
    .await?;

    let library_database: Arc<Box<dyn Database>> = Arc::new(library_db);

    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    #[allow(unused_variables)]
    let is_merged = crate::backup::back_up_before_merging(app_type, profile, &library_database)
        .await
        .map_err(AddProfileError::BackUp)?;

    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    moosicbox_schema::migrate_library(&**library_database).await?;

    #[allow(unused)]
    let library_database =
        switchy_database::profiles::PROFILES.add_fetch(profile, library_database.clone());

    // The search index still has the tracks that are gone
    #[cfg(all(feature = "scan", any(feature = "sqlite", feature = "postgres")))]
    if is_merged
        && let Err(e) = moosicbox_scan::output::ScanOutput::new()
            .reindex_global_search_index(&library_database)
            .await
    {
        log::error!("Failed to update the search index of profile {profile}: {e:?}");
    }

    #[cfg(feature = "scan")]
    if let Err(e) = moosicbox_scan::watch::refresh(profile, &library_database).await {
        log::error!("Failed to watch profile {profile}'s scan paths for changes: {e:?}");
    }

    #[allow(clippy::redundant_clone)]
    #[cfg(feature = "library")]
    let library_music_api =
        moosicbox_library_music_api::LibraryMusicApi::new(library_database.clone());

    #[allow(unused_mut)]
    let mut media_apis = MediaApis::new();
    #[cfg(feature = "library")]
    media_apis.add_music(Arc::new(Box::new(library_music_api.cached())));
    // Uncached: its lookups are database reads, and the library's video routes change
    // what they find.
    #[cfg(feature = "library")]
    media_apis.add_video(Arc::new(Box::new(
        #[allow(clippy::redundant_clone)]
        moosicbox_library::video::LibraryVideoApi::new(library_database.clone()),
    )));
    #[cfg(feature = "tidal")]
    media_apis.add_music(Arc::new(Box::new(
        #[allow(clippy::redundant_clone)]
        moosicbox_tidal::TidalMusicApi::builder()
            .with_db(library_database.clone())
            .build()
            .await?
            .cached(),
    )));
    #[cfg(feature = "qobuz")]
    media_apis.add_music(Arc::new(Box::new(
        #[allow(clippy::redundant_clone)]
        moosicbox_qobuz::QobuzMusicApi::builder()
            .with_db(library_database.clone())
            .build()
            .await?
            .cached(),
    )));
    // The profile's provider, registered with the `/youtube` routes too; its
    // config file's `services.youtube` is its lowest settings layer
    #[cfg(feature = "youtube")]
    {
        use moosicbox_video_api::VideoApi as _;

        let file_layer = crate::youtube::profile_file_layer(app_type, profile)?;
        let api = youtube.add(profile, &library_database, file_layer).await?;
        media_apis.add_video(Arc::new(Box::new(api.cached())));
    }
    moosicbox_media_api::profiles::PROFILES.add(profile.to_string(), media_apis);

    #[cfg(feature = "library")]
    moosicbox_library_music_api::profiles::PROFILES.add(profile.to_string(), library_database);

    Ok(())
}

/// Goes on with the downloads `profile` had left when the server stopped.
#[cfg(feature = "downloader")]
async fn resume_downloads(profile: &str) {
    let Some(db) = switchy_database::profiles::PROFILES.get(profile) else {
        return;
    };
    let Some(media_apis) = moosicbox_media_api::profiles::PROFILES.get(profile) else {
        return;
    };
    if let Err(e) = moosicbox_downloader::resume_downloads(profile, &db, &media_apis).await {
        log::error!("Failed to go on with profile {profile}'s downloads: {e:?}");
    }
}

/// Removes a profile and cleans up its resources.
///
/// This function removes the profile from all registries (database profiles, music API profiles,
/// library profiles) and, with SQLite, deletes the profile's library database. The profile's
/// directory stays: other parts of an app, like the bundled app's state, live there too. The
/// library stays as well if another profile uses it, or if it's outside the profiles folder.
///
/// # Errors
///
/// * If the other profiles can't be read (with `sqlite` and without `postgres` features)
/// * If deleting the library database fails (with `sqlite` and without `postgres` features)
async fn remove_profile(
    #[allow(unused)] app_type: AppType,
    profile: &str,
    #[allow(unused)] config_db: &ConfigDatabase,
    #[cfg(feature = "youtube")] youtube: &YoutubeProfiles,
) -> Result<(), BoxErrorSend> {
    log::debug!("remove_profile: app_type={app_type} profile={profile}");

    unload_profile(
        profile,
        #[cfg(feature = "youtube")]
        youtube,
    )
    .await;

    // Only the server's own files go: the profile's folder is shared, and in
    // the bundled app it also holds the app's state database
    #[cfg(all(not(feature = "postgres"), feature = "sqlite"))]
    {
        let others = moosicbox_config::get_profiles(config_db)
            .await
            .map_err(|e| Box::new(e) as BoxErrorSend)?
            .into_iter()
            .map(|x| x.name)
            .filter(|x| x != profile)
            .collect::<Vec<_>>();
        if let Some(path) = crate::db::get_own_profile_library_db_path(app_type, profile, &others)
            .map_err(|e| Box::new(e) as BoxErrorSend)?
        {
            remove_library(&path)
                .await
                .map_err(|e| Box::new(e) as BoxErrorSend)?;
        } else {
            log::warn!("Profile '{profile}' has no library to itself, so none was deleted");
        }
    }

    Ok(())
}

/// Removes a profile from all registries and stops what runs for it.
#[allow(clippy::unused_async)]
async fn unload_profile(profile: &str, #[cfg(feature = "youtube")] youtube: &YoutubeProfiles) {
    #[cfg(feature = "scan")]
    moosicbox_scan::watch::stop(profile);
    #[cfg(feature = "downloader")]
    moosicbox_downloader::stop_downloads(profile).await;
    // Stops its periodic account sync and forgets its sign-in
    #[cfg(feature = "youtube")]
    youtube.remove(profile).await;
    switchy_database::profiles::PROFILES.remove(profile);
    moosicbox_media_api::profiles::PROFILES.remove(profile);
    #[cfg(feature = "library")]
    moosicbox_library_music_api::profiles::PROFILES.remove(profile);
}

/// Initializes profile management and loads existing profiles.
///
/// This function sets up event handlers for profile additions and removals, then loads all
/// existing profiles from the database. Each profile gets its own database connection and
/// media API instances for enabled services (Tidal, Qobuz, `YouTube`, etc.). With `youtube`,
/// each change puts the profiles' yt-dlp provisioning in place in the background.
///
/// A profile that can't be set up is logged and skipped, so that the others can be used.
///
/// # Errors
///
/// * If profile retrieval from the database fails
pub async fn init(
    #[allow(unused)] app_type: AppType,
    config_db: ConfigDatabase,
    #[cfg(feature = "youtube")] youtube: YoutubeProfiles,
) -> Result<(), Vec<Box<dyn std::error::Error + Send>>> {
    let listener_config_db = config_db.clone();
    on_profiles_updated_event(move |added, removed| {
        let config_db = listener_config_db.clone();
        let added = added.to_vec();
        let removed = removed.to_vec();
        #[cfg(feature = "youtube")]
        let youtube = youtube.clone();

        Box::pin(async move {
            for profile in &removed {
                remove_profile(
                    app_type,
                    profile,
                    &config_db,
                    #[cfg(feature = "youtube")]
                    &youtube,
                )
                .await?;
            }

            // One that fails doesn't keep the others from being used
            let mut failed = None;
            for profile in &added {
                if let Err(e) = add_profile(
                    app_type,
                    profile,
                    #[cfg(feature = "youtube")]
                    &youtube,
                )
                .await
                {
                    log::error!("Skipping profile '{profile}', which can't be set up: {e}");
                    failed.get_or_insert(e);
                }
            }

            #[cfg(feature = "youtube")]
            crate::youtube::apply_provisioning(&youtube);

            #[cfg(feature = "downloader")]
            for profile in &added {
                resume_downloads(profile).await;
            }

            failed.map_or(Ok(()), |e| Err(Box::new(e) as BoxErrorSend))
        })
    })
    .await;

    let profiles = moosicbox_config::get_profiles(&config_db)
        .await
        .map_err(|e| vec![Box::new(e) as BoxErrorSend])?;

    // A profile whose library database doesn't exist yet, as on a first
    // start, gets one when it's added below; it stays a profile meanwhile

    if let Err(errors) = trigger_profiles_updated_event(
        profiles.iter().map(|x| x.name.clone()).collect::<Vec<_>>(),
        vec![],
    )
    .await
    {
        log::error!("The server starts without the profiles that failed: {errors:?}");
    }

    Ok(())
}

#[cfg(all(
    test,
    feature = "sqlite-sqlx",
    not(feature = "postgres"),
    not(feature = "simulator")
))]
mod tests {
    use std::path::Path;

    use super::*;

    /// Puts a profile's row in the database without the checks that a new one gets.
    async fn insert(db: &ConfigDatabase, name: &str) {
        db.insert("profiles")
            .value("name", name)
            .execute(&**db)
            .await
            .unwrap();
    }

    fn library(profiles: &Path, profile: &str) -> std::path::PathBuf {
        profiles.join(profile).join("db").join("library.db")
    }

    fn loaded(profile: &str) -> bool {
        switchy_database::profiles::PROFILES.get(profile).is_some()
    }

    // One test, since the listener, the registries and the root folder are global
    #[switchy_async::test]
    async fn profiles_are_set_up_whole_and_only_lose_a_library_of_their_own() {
        let root = tempfile::tempdir().unwrap();
        moosicbox_config::set_root_dir(root.path().to_path_buf());
        let profiles = root.path().join("server").join("profiles");

        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_config(&*database).await.unwrap();
        let db: ConfigDatabase = Arc::new(database as Box<dyn Database>).into();

        // The names that can't be set up come first, and don't keep the server from starting
        let too_long = "x".repeat(300);
        std::fs::create_dir_all(library(&profiles, "broken").parent().unwrap()).unwrap();
        std::fs::write(library(&profiles, "broken"), "not a database, but whole").unwrap();
        for name in [&too_long, "../outside", "broken", "master", "./master"] {
            insert(&db, name).await;
        }
        init(
            AppType::Server,
            db.clone(),
            #[cfg(feature = "youtube")]
            crate::youtube::init_in(root.path()).unwrap(),
        )
        .await
        .unwrap();
        for name in [&too_long, "../outside", "broken"] {
            assert!(!loaded(name), "{name}");
        }
        assert!(loaded("master"));
        assert!(loaded("./master"));
        assert!(!root.path().join("server").join("outside").exists());
        let outside = no_folder(AppType::Server, "../outside").to_string();
        for path in [&profiles, &library(&profiles, "../outside")] {
            assert!(outside.contains(&path.display().to_string()), "{outside}");
        }
        assert_eq!(
            std::fs::read_to_string(library(&profiles, "broken")).unwrap(),
            "not a database, but whole"
        );

        // After a restore without them, only a folder that's no other profile's is to be renamed
        let names = |x: &[&str]| x.iter().map(ToString::to_string).collect::<Vec<_>>();
        let advice = |missing: &[&str], restored: &[&str]| {
            crate::backup::keep_library_advice(AppType::Server, &names(missing), &names(restored))
        };
        let shared = advice(&["./master"], &["master"]);
        assert_eq!(shared.len(), 1);
        assert!(shared[0].contains("still used by the profile 'master'"));
        assert!(!shared[0].contains("give the profile's folder"));
        // `master` is missing too, but can be created again
        let both = advice(&["./master", "master"], &[]);
        assert_eq!(both.len(), 2);
        assert!(both[0].contains("'master', create the profile again"));
        assert!(both[1].contains("still used by the profile 'master'"));
        // Similar names have folders of their own where case matters
        std::fs::create_dir_all(library(&profiles, "Master").parent().unwrap()).unwrap();
        let case_matters = std::fs::read_dir(&profiles)
            .unwrap()
            .any(|x| x.unwrap().file_name() == "Master");
        let similar = advice(&["Master"], &["master"]);
        assert_eq!(similar.len(), 1);
        assert!(similar[0].contains("There is a profile named 'master' already"));
        assert_eq!(
            similar[0].contains("give the profile's folder"),
            case_matters
        );

        // Another name for the folder of a profile leaves that profile's library
        moosicbox_config::delete_other_profile(&db, "./master", "master")
            .await
            .unwrap();
        assert!(!loaded("./master"));
        assert!(loaded("master"));
        assert!(library(&profiles, "master").is_file());

        // So do links, to another profile's folder and out of the profiles folder
        #[cfg(unix)]
        {
            let elsewhere = root.path().join("elsewhere");
            std::fs::create_dir(&elsewhere).unwrap();
            for (name, target) in [("linked", &profiles.join("master")), ("away", &elsewhere)] {
                std::os::unix::fs::symlink(target, profiles.join(name)).unwrap();
                moosicbox_config::create_profile(&db, name).await.unwrap();
                moosicbox_config::delete_other_profile(&db, name, "master")
                    .await
                    .unwrap();
                assert!(!loaded(name));
            }
            assert!(library(&profiles, "master").is_file());
            assert!(elsewhere.join("db").join("library.db").is_file());

            // Links to a disk that isn't mounted stay when the setup fails
            let unmounted = root.path().join("unmounted");
            let file_link = library(&profiles, "file on a disk");
            let folder_link = profiles.join("folder on a disk");
            std::fs::create_dir_all(file_link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(unmounted.join("library.db"), &file_link).unwrap();
            std::os::unix::fs::symlink(&unmounted, &folder_link).unwrap();
            for name in ["file on a disk", "folder on a disk"] {
                moosicbox_config::create_profile(&db, name)
                    .await
                    .unwrap_err();
                assert!(!loaded(name), "{name}");
            }
            assert!(file_link.is_symlink());
            assert!(folder_link.is_symlink());
            let missing = MissingPaths::find(AppType::Server, "folder on a disk");
            assert_eq!(missing.library, None);
        }

        // A profile with a folder to itself loses its library
        moosicbox_config::create_profile(&db, "guest")
            .await
            .unwrap();
        assert!(loaded("guest"));
        assert!(library(&profiles, "guest").is_file());
        moosicbox_config::delete_other_profile(&db, "guest", "master")
            .await
            .unwrap();
        assert!(!loaded("guest"));
        assert!(!library(&profiles, "guest").exists());

        // What can't be set up leaves neither a row nor files, and nothing that was there goes
        std::fs::write(profiles.join("a file"), "kept").unwrap();
        std::fs::create_dir_all(library(&profiles, "old").parent().unwrap()).unwrap();
        std::fs::write(library(&profiles, "old"), "an old library that broke").unwrap();
        for name in ["a file", "old"] {
            moosicbox_config::create_profile(&db, name)
                .await
                .unwrap_err();
            assert!(!loaded(name), "{name}");
            assert!(
                moosicbox_config::get_profiles(&db)
                    .await
                    .unwrap()
                    .iter()
                    .all(|x| x.name != name),
                "{name}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(profiles.join("a file")).unwrap(),
            "kept"
        );
        assert_eq!(
            std::fs::read_to_string(library(&profiles, "old")).unwrap(),
            "an old library that broke"
        );

        // One that can't be backed up isn't migrated, and the user is told why
        let backups = root.path().join("server").join("backups");
        std::fs::write(&backups, "a file, not a folder").unwrap();
        let doubled = library(&profiles, "doubled");
        std::fs::create_dir_all(doubled.parent().unwrap()).unwrap();
        let tracks = crate::backup::library_with_duplicates(&doubled).await;
        let error = moosicbox_config::create_profile(&db, "doubled")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("nothing was changed"), "{error}");
        assert!(error.contains("MOOSICBOX_BACKUP_DIR"), "{error}");
        assert!(!loaded("doubled"));
        assert!(
            moosicbox_schema::has_duplicates_to_merge(&**tracks)
                .await
                .unwrap()
        );
        std::fs::remove_file(&backups).unwrap();
        moosicbox_config::create_profile(&db, "doubled")
            .await
            .unwrap();
        assert!(loaded("doubled"));
        assert!(
            !moosicbox_schema::has_duplicates_to_merge(&**tracks)
                .await
                .unwrap()
        );
        let kept = std::fs::read_dir(backups.join("library").join("doubled"));
        assert_eq!(kept.unwrap().count(), 1);
    }

    #[switchy_async::test]
    async fn what_a_failed_setup_created_is_removed() {
        let root = tempfile::tempdir().unwrap();
        let there = root.path().join("there");
        std::fs::create_dir(&there).unwrap();
        let folder = there.join("new");
        let library = folder.join("db").join("library.db");
        std::fs::create_dir_all(library.parent().unwrap()).unwrap();
        std::fs::write(&library, "").unwrap();
        std::fs::write(folder.join("db").join("library.db-wal"), "").unwrap();

        MissingPaths {
            folders: vec![folder.join("db"), folder.clone()],
            library: Some(library),
        }
        .remove()
        .await;

        assert!(!folder.exists());
        assert!(there.exists());
    }
}
