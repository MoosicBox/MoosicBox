//! Database operations for download management.
//!
//! Provides functions for creating, retrieving, and managing download tasks and
//! download locations in the database.

use std::{path::Path, sync::LazyLock};

use moosicbox_files::sanitize_filename;
use moosicbox_json_utils::{ToValueType, database::DatabaseFetchError};
use moosicbox_music_models::id::Id;
use switchy_async::sync::Mutex;
use switchy_database::{
    profiles::LibraryDatabase,
    query::{FilterableQuery, where_eq},
};

use crate::DownloadApiSource;

pub mod models;

use self::models::{
    CreateDownloadTask, DownloadLocation, DownloadTask, DownloadTaskState, DownloaderSettings,
};

/// Creates or updates a download location in the database.
///
/// # Errors
///
/// * If there was a database error
pub async fn create_download_location(
    db: &LibraryDatabase,
    path: &str,
) -> Result<DownloadLocation, DatabaseFetchError> {
    Ok(db
        .upsert("download_locations")
        .where_eq("path", path)
        .value("path", path)
        .execute_first(&**db)
        .await?
        .to_value_type()?)
}

/// Deletes a download location from the database.
///
/// # Errors
///
/// * If there was a database error
pub async fn delete_download_location(
    db: &LibraryDatabase,
    path: &str,
) -> Result<Option<DownloadLocation>, DatabaseFetchError> {
    Ok(db
        .delete("download_locations")
        .where_eq("path", path)
        .execute_first(&**db)
        .await?
        .as_ref()
        .to_value_type()?)
}

/// Retrieves a download location by ID from the database.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_download_location(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<DownloadLocation>, DatabaseFetchError> {
    Ok(db
        .select("download_locations")
        .where_eq("id", id)
        .execute_first(&**db)
        .await?
        .as_ref()
        .to_value_type()?)
}

/// Retrieves all download locations from the database.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_download_locations(
    db: &LibraryDatabase,
) -> Result<Vec<DownloadLocation>, DatabaseFetchError> {
    Ok(db
        .select("download_locations")
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Retrieves what downloads include when a request doesn't say, which is
/// everything until they're changed.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_downloader_settings(
    db: &LibraryDatabase,
) -> Result<DownloaderSettings, DatabaseFetchError> {
    Ok(db
        .select("downloader_settings")
        .execute_first(&**db)
        .await?
        .as_ref()
        .map(ToValueType::to_value_type)
        .transpose()?
        .unwrap_or_default())
}

/// Saves what downloads include when a request doesn't say.
///
/// # Errors
///
/// * If there was a database error
#[cfg(any(feature = "api", test))]
pub async fn set_downloader_settings(
    db: &LibraryDatabase,
    settings: DownloaderSettings,
) -> Result<(), DatabaseFetchError> {
    db.delete("downloader_settings").execute(&**db).await?;
    db.insert("downloader_settings")
        .value("download_album_cover", settings.download_album_cover)
        .value("download_artist_cover", settings.download_artist_cover)
        .execute(&**db)
        .await?;

    Ok(())
}

/// The extensions a track may be downloaded with: which one is known once it's resolved.
const TRACK_EXTENSIONS: [&str; 13] = [
    "flac", "mp3", "m4a", "mp4", "ogg", "opus", "ogv", "webm", "mka", "mkv", "aac", "wav", "ts",
];

/// Held while a name is looked up and taken.
static CLAIMING: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// The path track `track_id` of `source` is downloaded to, given the one it's named: that
/// one, whatever its extension, unless another track was downloaded there (one of another
/// disc with the same number and title, or whose title differs in what a file name can't
/// have). It has the track's id added then.
///
/// The name is the track's from then on, so it always gets the same one.
///
/// # Errors
///
/// * If the database operation fails
pub async fn claim_track_path(
    db: &LibraryDatabase,
    path: &str,
    source: &DownloadApiSource,
    track_id: &Id,
) -> Result<String, DatabaseFetchError> {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str());
    let stem = extension.map_or(path, |extension| &path[..path.len() - extension.len() - 1]);
    let named = |stem: &str, extension: Option<&str>| {
        extension.map_or_else(
            || stem.to_string(),
            |extension| format!("{stem}.{extension}"),
        )
    };
    let track_id = track_id.to_string();

    let _claiming = CLAIMING.lock().await;
    let mut number = 0;
    loop {
        let stem = match number {
            0 => stem.to_string(),
            1 => format!("{stem}_{}", sanitize_filename(&track_id)),
            number => format!("{stem}_{}_{number}", sanitize_filename(&track_id)),
        };
        number += 1;

        let path = named(&stem, extension);
        let candidates = TRACK_EXTENSIONS
            .iter()
            .map(|extension| named(&stem, Some(extension)))
            .chain([path.clone()])
            .map(|name| name.to_ascii_lowercase())
            .collect::<Vec<_>>();
        let taken = db
            .select("download_files")
            .where_in("path", candidates)
            .execute(&**db)
            .await?;
        if taken.is_empty() {
            let claimed = db
                .insert("download_files")
                .value("path", path.to_ascii_lowercase())
                .value("source", serde_json::to_string(source).unwrap_or_default())
                .value("track_id", track_id.clone())
                .execute(&**db)
                .await;
            let Err(error) = claimed else {
                return Ok(path);
            };
            let taken_since = db
                .select("download_files")
                .where_eq("path", path.to_ascii_lowercase())
                .execute(&**db)
                .await?;
            if taken_since.is_empty() {
                return Err(error.into());
            }
            // Another server with this library took the name since: see for which track
            number -= 1;
            continue;
        }
        let is_own = taken.iter().all(|row| {
            let text = |column| row.get(column).and_then(|x| x.as_str().map(str::to_string));
            // A source that can't be read is an old way to write one
            let other_source = text("source")
                .and_then(|x| serde_json::from_str::<DownloadApiSource>(&x).ok())
                .is_some_and(|x| &x != source);
            text("track_id").as_ref() == Some(&track_id) && !other_source
        });
        if is_own {
            return Ok(path);
        }
        log::debug!("{path} is another track than {track_id}");
    }
}

/// Creates or updates a download task in the database.
///
/// If a task already exists with the same file path, type, source, IDs (its track, album,
/// and artist, or its video), and quality, it will be updated.
///
/// # Panics
///
/// * If serializing the download source to JSON fails
///
/// # Errors
///
/// * If the database operation fails
pub async fn create_download_task(
    db: &LibraryDatabase,
    task: &CreateDownloadTask,
) -> Result<DownloadTask, DatabaseFetchError> {
    let source = serde_json::to_string(task.item.source()).unwrap();
    let quality = task.item.quality().map(AsRef::as_ref);
    let track_id = task.item.track_id();
    let track = task.item.track();
    let album_id = task.item.album_id();
    let album = task.item.album();
    let artist_id = task.item.artist_id();
    let artist = task.item.artist();
    let video_id = task.item.video_id();
    let video = task.item.video();
    let channel_id = task.item.channel_id();
    let channel = task.item.channel();
    let contains_cover = task.item.contains_cover();

    Ok(db
        .upsert("download_tasks")
        .where_eq("file_path", task.file_path.clone())
        .where_eq("type", task.item.as_ref())
        .where_eq("source", &source)
        .filter_if_some(album_id.map(|x| where_eq("album_id", x)))
        .filter_if_some(artist_id.map(|x| where_eq("artist_id", x)))
        .filter_if_some(track_id.map(|x| where_eq("track_id", x)))
        .filter_if_some(video_id.map(|x| where_eq("video_id", x)))
        .filter_if_some(quality.map(|x| where_eq("quality", x)))
        .value("file_path", task.file_path.clone())
        .value("type", task.item.as_ref())
        .value("track", track)
        .value("source", &source)
        .value("quality", quality)
        .value("track_id", track_id)
        .value("album", album)
        .value("album_id", album_id)
        .value("artist", artist)
        .value("artist_id", artist_id)
        .value("video_id", video_id)
        .value("video", video)
        .value("channel_id", channel_id)
        .value("channel", channel)
        .value("contains_cover", contains_cover)
        .execute_first(&**db)
        .await?
        .to_value_type()?)
}

/// Retrieves all download tasks from the database.
///
/// Tasks are sorted by ID in descending order (newest first).
///
/// # Errors
///
/// * If the database operation fails
#[cfg(feature = "api")]
pub async fn get_download_tasks(
    db: &LibraryDatabase,
) -> Result<Vec<DownloadTask>, DatabaseFetchError> {
    Ok(db
        .select("download_tasks")
        .sort("id", switchy_database::query::SortDirection::Desc)
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Retrieves the download task with `task_id`, if there is one.
///
/// # Errors
///
/// * If the database operation fails
pub async fn get_download_task(
    db: &LibraryDatabase,
    task_id: u64,
) -> Result<Option<DownloadTask>, DatabaseFetchError> {
    Ok(db
        .select("download_tasks")
        .where_eq("id", task_id)
        .execute_first(&**db)
        .await?
        .as_ref()
        .to_value_type()?)
}

/// Retrieves the download tasks that were waiting or underway when their queue stopped,
/// in the order they were queued.
///
/// One that can't be read (its source is gone from this server) fails with a reason,
/// rather than keeping the others from going on.
///
/// # Errors
///
/// * If the database operation fails
pub async fn get_unfinished_download_tasks(
    db: &LibraryDatabase,
) -> Result<Vec<DownloadTask>, DatabaseFetchError> {
    let rows = db
        .select("download_tasks")
        .where_in(
            "state",
            [DownloadTaskState::Pending, DownloadTaskState::Started]
                .iter()
                .map(|state| state.as_ref().to_string())
                .collect::<Vec<_>>(),
        )
        .sort("id", switchy_database::query::SortDirection::Asc)
        .execute(&**db)
        .await?;

    let mut tasks = vec![];
    for row in &rows {
        match row.to_value_type() {
            Ok(task) => tasks.push(task),
            Err(e) => {
                log::error!("Can't go on with download task {:?}: {e:?}", row.id());
                if let Some(id) = row.id() {
                    db.update("download_tasks")
                        .where_eq("id", id)
                        .value("state", DownloadTaskState::Error.as_ref())
                        .value("error", format!("The download can't be continued: {e}"))
                        .execute(&**db)
                        .await?;
                }
            }
        }
    }
    Ok(tasks)
}

/// Deletes a download task from the database.
///
/// Returns the deleted task if found, or `None` if no task existed with that ID.
///
/// # Errors
///
/// * If the database operation fails
#[cfg(feature = "api")]
pub async fn delete_download_task(
    db: &LibraryDatabase,
    task_id: u64,
) -> Result<Option<DownloadTask>, DatabaseFetchError> {
    Ok(db
        .delete("download_tasks")
        .where_eq("id", task_id)
        .execute_first(&**db)
        .await?
        .as_ref()
        .to_value_type()?)
}

/// The download task states that are history: done with, one way or
/// another, rather than waiting or underway.
#[cfg(feature = "api")]
pub const DOWNLOAD_HISTORY_STATES: [DownloadTaskState; 3] = [
    DownloadTaskState::Finished,
    DownloadTaskState::Error,
    DownloadTaskState::Cancelled,
];

/// Deletes the download history: the tasks that finished, failed or were
/// cancelled. Tasks waiting, paused or underway stay, as do the downloaded
/// files.
///
/// Returns the deleted tasks.
///
/// # Errors
///
/// * If the database operation fails
#[cfg(feature = "api")]
pub async fn clear_download_history(
    db: &LibraryDatabase,
) -> Result<Vec<DownloadTask>, DatabaseFetchError> {
    Ok(db
        .delete("download_tasks")
        .where_in(
            "state",
            DOWNLOAD_HISTORY_STATES
                .iter()
                .map(|state| state.as_ref().to_string())
                .collect::<Vec<_>>(),
        )
        .execute(&**db)
        .await?
        .to_value_type()?)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use moosicbox_schema::get_sqlite_library_migrations;
    use switchy_schema_test_utils::MigrationTestBuilder;
    #[cfg(feature = "api")]
    use {
        super::models::DownloadItem,
        moosicbox_music_api::models::AudioQualityTier,
        moosicbox_music_models::{ApiSource, id::Id},
    };

    use super::*;

    #[test_log::test(switchy_async::test)]
    async fn downloads_include_covers_until_the_settings_say_otherwise() {
        let db = LibraryDatabase {
            database: Arc::new(
                switchy::database_connection::init_sqlite_sqlx(None)
                    .await
                    .unwrap(),
            ),
        };
        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();

        assert_eq!(
            get_downloader_settings(&db).await.unwrap(),
            DownloaderSettings::default()
        );

        let settings = DownloaderSettings {
            download_album_cover: false,
            download_artist_cover: true,
        };
        set_downloader_settings(&db, settings).await.unwrap();
        set_downloader_settings(&db, settings).await.unwrap();

        assert_eq!(get_downloader_settings(&db).await.unwrap(), settings);
    }

    #[cfg(feature = "api")]
    #[test_log::test(switchy_async::test)]
    async fn a_video_task_is_stored_with_its_video_and_channel_once() {
        let db = LibraryDatabase {
            database: Arc::new(
                switchy::database_connection::init_sqlite_sqlx(None)
                    .await
                    .unwrap(),
            ),
        };
        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();
        let source = ApiSource::register("DownloaderDbTube", "Downloader DB Tube");
        let video = |id: &str, channel: Option<(&str, &str)>| CreateDownloadTask {
            item: DownloadItem::Video {
                source: crate::DownloadApiSource::Api(source.clone()),
                video_id: Id::from(id),
                quality: AudioQualityTier::Highest,
                channel_id: channel.map(|(id, _)| Id::from(id)),
                channel: channel.map(|(_, name)| name.to_string()),
                title: format!("Video {id}"),
                contains_cover: channel.is_some(),
            },
            file_path: format!("/videos/{id}.opus"),
        };

        let first = create_download_task(&db, &video("v-1", Some(("UC1", "One"))))
            .await
            .unwrap();
        assert_eq!(first.item, video("v-1", Some(("UC1", "One"))).item);
        assert_eq!(first.file_path, "/videos/v-1.opus");
        // The same task again is the same row.
        let again = create_download_task(&db, &video("v-1", Some(("UC1", "One"))))
            .await
            .unwrap();
        assert_eq!(again.id, first.id);
        let second = create_download_task(&db, &video("v-2", None))
            .await
            .unwrap();
        assert_ne!(second.id, first.id);

        let tasks = get_download_tasks(&db).await.unwrap();
        assert_eq!(
            tasks.into_iter().map(|task| task.item).collect::<Vec<_>>(),
            vec![
                video("v-2", None).item,
                video("v-1", Some(("UC1", "One"))).item
            ]
        );
    }
}
