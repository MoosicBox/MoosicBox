//! Saved playlists.
//!
//! A saved playlist is a named, ordered list of media items (tracks and videos)
//! from any source. Items are stored with their full API representation
//! (tagged [`ApiMediaItem`] JSON), like a session's queue, so a playlist can mix
//! library tracks, streaming tracks, and videos and still play when a source is
//! unavailable to look them up.
//!
//! Liked items are kept the same way, as one list ordered by when each item was
//! liked.
//!
//! With the `api` feature, [`api::bind_services`] serves the playlists and
//! liked items over HTTP.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::collections::BTreeMap;

use moosicbox_json_utils::{
    ParseError,
    database::{DatabaseFetchError, ToValue as _},
};
use moosicbox_media_models::{ApiMediaItem, MediaKind, Playable};
use switchy_database::{
    DatabaseValue,
    profiles::LibraryDatabase,
    query::{FilterableQuery as _, SortDirection},
};

use models::{ApiPlaylist, CreatePlaylist};
pub use moosicbox_playlist_models as models;

/// HTTP endpoints for saved playlists.
#[cfg(feature = "api")]
pub mod api;

/// Returns every playlist, most recently changed first.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_playlists(db: &LibraryDatabase) -> Result<Vec<ApiPlaylist>, DatabaseFetchError> {
    let rows = db
        .select("playlists")
        .sort("updated", SortDirection::Desc)
        .sort("id", SortDirection::Desc)
        .execute(&**db)
        .await?;

    let mut totals = BTreeMap::<u64, (u32, f64)>::new();
    for row in &db
        .select("playlist_items")
        .columns(&["playlist_id", "duration"])
        .execute(&**db)
        .await?
    {
        let total = totals.entry(row.to_value("playlist_id")?).or_default();
        total.0 += 1;
        total.1 += row.to_value::<f64>("duration")?;
    }

    rows.iter()
        .map(|row| {
            let id = row.to_value("id")?;
            let (item_count, duration) = totals.get(&id).copied().unwrap_or_default();
            Ok(ApiPlaylist {
                id,
                name: row.to_value("name")?,
                item_count,
                duration,
            })
        })
        .collect()
}

/// Returns the playlist with `id`, if there is one.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_playlist(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<ApiPlaylist>, DatabaseFetchError> {
    let Some(row) = db
        .select("playlists")
        .where_eq("id", id)
        .execute_first(&**db)
        .await?
    else {
        return Ok(None);
    };

    let durations = db
        .select("playlist_items")
        .columns(&["duration"])
        .where_eq("playlist_id", id)
        .execute(&**db)
        .await?
        .iter()
        .map(|row| row.to_value::<f64>("duration"))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Some(ApiPlaylist {
        id,
        name: row.to_value("name")?,
        item_count: u32::try_from(durations.len()).unwrap_or(u32::MAX),
        duration: durations.iter().sum(),
    }))
}

/// Creates a playlist with its starting items.
///
/// # Errors
///
/// * If a database error occurs
/// * If an item can't be serialized
pub async fn create_playlist(
    db: &LibraryDatabase,
    playlist: &CreatePlaylist,
) -> Result<ApiPlaylist, DatabaseFetchError> {
    let id = db
        .insert("playlists")
        .value("name", playlist.name.as_str())
        .execute(&**db)
        .await?
        .to_value("id")?;

    insert_items(db, id, &playlist.items).await?;

    Ok(ApiPlaylist {
        id,
        name: playlist.name.clone(),
        item_count: u32::try_from(playlist.items.len()).unwrap_or(u32::MAX),
        duration: playlist.items.iter().map(Playable::duration).sum(),
    })
}

/// Renames the playlist with `id`, returning it if it exists.
///
/// # Errors
///
/// * If a database error occurs
pub async fn rename_playlist(
    db: &LibraryDatabase,
    id: u64,
    name: &str,
) -> Result<Option<ApiPlaylist>, DatabaseFetchError> {
    db.update("playlists")
        .where_eq("id", id)
        .value("name", name)
        .value("updated", DatabaseValue::Now)
        .execute(&**db)
        .await?;

    get_playlist(db, id).await
}

/// Deletes the playlist with `id` and its items.
///
/// # Errors
///
/// * If a database error occurs
pub async fn delete_playlist(db: &LibraryDatabase, id: u64) -> Result<(), DatabaseFetchError> {
    db.delete("playlist_items")
        .where_eq("playlist_id", id)
        .execute(&**db)
        .await?;
    db.delete("playlists")
        .where_eq("id", id)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Returns the items of the playlist with `id`, in order.
///
/// # Errors
///
/// * If a database error occurs
/// * If a stored item can't be parsed
pub async fn get_playlist_items(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Vec<ApiMediaItem>, DatabaseFetchError> {
    db.select("playlist_items")
        .columns(&["data"])
        .where_eq("playlist_id", id)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await?
        .iter()
        .map(item_from_row)
        .collect()
}

/// Adds `items` to the end of the playlist with `id`.
///
/// # Errors
///
/// * If a database error occurs
/// * If an item can't be serialized
pub async fn add_playlist_items(
    db: &LibraryDatabase,
    id: u64,
    items: &[ApiMediaItem],
) -> Result<(), DatabaseFetchError> {
    insert_items(db, id, items).await?;
    touch(db, id).await
}

/// Removes the item at `position` (counting from zero) from the playlist
/// with `id`. Returns whether there was an item there.
///
/// # Errors
///
/// * If a database error occurs
pub async fn remove_playlist_item(
    db: &LibraryDatabase,
    id: u64,
    position: usize,
) -> Result<bool, DatabaseFetchError> {
    let entries = db
        .select("playlist_items")
        .columns(&["id"])
        .where_eq("playlist_id", id)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await?;
    let Some(entry) = entries.get(position) else {
        return Ok(false);
    };

    db.delete("playlist_items")
        .where_eq("id", entry.to_value::<u64>("id")?)
        .execute(&**db)
        .await?;
    touch(db, id).await?;

    Ok(true)
}

/// Moves the item at position `from` (counting from zero) in the playlist
/// with `id` to position `to`, shifting the items between them by one.
/// Returns whether both positions are in the playlist.
///
/// A playlist's order is the order of its entries' IDs, so the move keeps
/// the IDs where they are and shifts the items across them, all in one
/// transaction.
///
/// # Errors
///
/// * If a database error occurs
pub async fn move_playlist_item(
    db: &LibraryDatabase,
    id: u64,
    from: usize,
    to: usize,
) -> Result<bool, DatabaseFetchError> {
    let entries = db
        .select("playlist_items")
        .where_eq("playlist_id", id)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await?;
    if from >= entries.len() || to >= entries.len() {
        return Ok(false);
    }
    if from == to {
        return Ok(true);
    }

    // Read every row before writing, so nothing can fail half way through
    // the transaction except the writes themselves
    let ids = entries
        .iter()
        .map(|entry| entry.to_value::<u64>("id"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut moved = entries
        .iter()
        .map(|entry| {
            Ok::<_, DatabaseFetchError>((
                entry.to_value::<String>("media_type")?,
                entry.to_value::<String>("media_id")?,
                entry.to_value::<String>("api_source")?,
                entry.to_value::<f64>("duration")?,
                entry.to_value::<String>("data")?,
            ))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let entry = moved.remove(from);
    moved.insert(to, entry);

    let tx = db.begin_transaction().await?;
    for index in from.min(to)..=from.max(to) {
        let (media_type, media_id, api_source, duration, data) = &moved[index];
        let result = tx
            .update("playlist_items")
            .where_eq("id", ids[index])
            .value("media_type", media_type.as_str())
            .value("media_id", media_id.as_str())
            .value("api_source", api_source.as_str())
            .value("duration", *duration)
            .value("data", data.as_str())
            .execute(&*tx)
            .await;
        if let Err(e) = result {
            tx.rollback().await?;
            return Err(e.into());
        }
    }
    tx.commit().await?;
    touch(db, id).await?;

    Ok(true)
}

/// Returns the liked items, most recently liked first.
///
/// # Errors
///
/// * If a database error occurs
/// * If a stored item can't be parsed
pub async fn get_liked_items(
    db: &LibraryDatabase,
) -> Result<Vec<ApiMediaItem>, DatabaseFetchError> {
    db.select("liked_items")
        .columns(&["data"])
        .sort("id", SortDirection::Desc)
        .execute(&**db)
        .await?
        .iter()
        .map(item_from_row)
        .collect()
}

/// Likes `item`. Liking a liked item does nothing.
///
/// # Errors
///
/// * If a database error occurs
/// * If the item can't be serialized
pub async fn like_item(
    db: &LibraryDatabase,
    item: &ApiMediaItem,
) -> Result<(), DatabaseFetchError> {
    let media_id = item.id().to_string();
    let source = item.api_source().to_string();

    if db
        .select("liked_items")
        .columns(&["id"])
        .where_eq("media_type", item.kind().as_ref())
        .where_eq("media_id", media_id.as_str())
        .where_eq("api_source", source.as_str())
        .execute_first(&**db)
        .await?
        .is_some()
    {
        return Ok(());
    }

    db.insert("liked_items")
        .value("media_type", item.kind().as_ref())
        .value("media_id", media_id)
        .value("api_source", source)
        .value("data", item_data(item)?)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Unlikes the `kind` item with `media_id` from `source`.
///
/// # Errors
///
/// * If a database error occurs
pub async fn unlike_item(
    db: &LibraryDatabase,
    kind: MediaKind,
    media_id: &str,
    source: &str,
) -> Result<(), DatabaseFetchError> {
    db.delete("liked_items")
        .where_eq("media_type", kind.as_ref())
        .where_eq("media_id", media_id)
        .where_eq("api_source", source)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Stores `items` at the end of the playlist with `id`.
async fn insert_items(
    db: &LibraryDatabase,
    id: u64,
    items: &[ApiMediaItem],
) -> Result<(), DatabaseFetchError> {
    for item in items {
        db.insert("playlist_items")
            .value("playlist_id", id)
            .value("media_type", item.kind().as_ref())
            .value("media_id", item.id().to_string())
            .value("api_source", item.api_source().to_string())
            .value("duration", item.duration())
            .value("data", item_data(item)?)
            .execute(&**db)
            .await?;
    }

    Ok(())
}

/// Marks the playlist with `id` as just changed.
async fn touch(db: &LibraryDatabase, id: u64) -> Result<(), DatabaseFetchError> {
    db.update("playlists")
        .where_eq("id", id)
        .value("updated", DatabaseValue::Now)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Reads a row's stored item, its `data` column.
fn item_from_row(row: &switchy_database::Row) -> Result<ApiMediaItem, DatabaseFetchError> {
    let data: String = row.to_value("data")?;
    serde_json::from_str(&data).map_err(|e| parse_error(&e))
}

/// An item's stored form, for its `data` column.
fn item_data(item: &ApiMediaItem) -> Result<String, DatabaseFetchError> {
    serde_json::to_string(item).map_err(|e| parse_error(&e))
}

fn parse_error(error: &serde_json::Error) -> DatabaseFetchError {
    DatabaseFetchError::Parse(ParseError::Parse(format!("data: {error:?}")))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};
    use moosicbox_video_models::api::ApiVideo;
    use pretty_assertions::assert_eq;

    use super::*;

    async fn library() -> LibraryDatabase {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library_sqlite(&*db)
            .await
            .unwrap();
        LibraryDatabase::from(Arc::new(db))
    }

    fn youtube() -> ApiSource {
        ApiSource::register("YouTube", "YouTube")
    }

    fn track(id: u64, duration: f64) -> ApiMediaItem {
        ApiTrack {
            track_id: Id::Number(id),
            title: format!("Track {id}"),
            duration,
            api_source: ApiSource::library(),
            ..ApiTrack::default()
        }
        .into()
    }

    fn video(id: &str, duration: f64) -> ApiMediaItem {
        ApiVideo {
            video_id: Id::String(id.into()),
            title: format!("Video {id}"),
            duration,
            api_source: youtube(),
            ..ApiVideo::default()
        }
        .into()
    }

    fn titles(items: &[ApiMediaItem]) -> Vec<&str> {
        items.iter().map(Playable::title).collect()
    }

    async fn playlist_titles(db: &LibraryDatabase, id: u64) -> Vec<String> {
        get_playlist_items(db, id)
            .await
            .unwrap()
            .iter()
            .map(|item| item.title().to_string())
            .collect()
    }

    #[test_log::test(switchy_async::test)]
    async fn test_playlist_lifecycle() {
        let db = library().await;

        let created = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Road trip".into(),
                items: vec![track(1, 60.0), video("a", 90.0)],
            },
        )
        .await
        .unwrap();
        assert_eq!(created.item_count, 2);
        assert!((created.duration - 150.0).abs() < f64::EPSILON);
        assert_eq!(
            get_playlist(&db, created.id).await.unwrap(),
            Some(created.clone())
        );

        add_playlist_items(&db, created.id, &[track(3, 30.0)])
            .await
            .unwrap();
        let items = get_playlist_items(&db, created.id).await.unwrap();
        assert_eq!(titles(&items), ["Track 1", "Video a", "Track 3"]);
        assert_eq!(
            items,
            vec![track(1, 60.0), video("a", 90.0), track(3, 30.0)]
        );

        assert!(remove_playlist_item(&db, created.id, 0).await.unwrap());
        assert!(!remove_playlist_item(&db, created.id, 5).await.unwrap());
        let items = get_playlist_items(&db, created.id).await.unwrap();
        assert_eq!(titles(&items), ["Video a", "Track 3"]);

        let renamed = rename_playlist(&db, created.id, "Commute")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renamed.name, "Commute");
        assert_eq!(renamed.item_count, 2);
        assert!((renamed.duration - 120.0).abs() < f64::EPSILON);
        assert_eq!(get_playlists(&db).await.unwrap(), [renamed]);

        delete_playlist(&db, created.id).await.unwrap();
        assert_eq!(get_playlist(&db, created.id).await.unwrap(), None);
        assert_eq!(get_playlists(&db).await.unwrap(), []);
        assert_eq!(get_playlist_items(&db, created.id).await.unwrap(), []);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_items_are_stored_tagged_with_their_kind_id_and_source() {
        let db = library().await;
        let playlist = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Mixed".into(),
                items: vec![video("a", 1.0), track(1, 2.0)],
            },
        )
        .await
        .unwrap();

        let rows = db
            .select("playlist_items")
            .where_eq("playlist_id", playlist.id)
            .sort("id", SortDirection::Asc)
            .execute(&*db)
            .await
            .unwrap();
        let stored = rows
            .iter()
            .map(|row| {
                (
                    row.to_value::<String>("media_type").unwrap(),
                    row.to_value::<String>("media_id").unwrap(),
                    row.to_value::<String>("api_source").unwrap(),
                    row.to_value::<String>("data").unwrap()[..16].to_string(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            stored,
            vec![
                (
                    "VIDEO".to_string(),
                    "a".to_string(),
                    "YouTube".to_string(),
                    r#"{"type":"VIDEO","#.to_string()
                ),
                (
                    "TRACK".to_string(),
                    "1".to_string(),
                    "Library".to_string(),
                    r#"{"type":"TRACK","#.to_string()
                ),
            ]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_an_unreadable_stored_item_is_an_error() {
        let db = library().await;
        let playlist = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Broken".into(),
                items: vec![],
            },
        )
        .await
        .unwrap();
        // An untagged track, as rows were before the media items migration
        db.insert("playlist_items")
            .value("playlist_id", playlist.id)
            .value("media_type", "TRACK")
            .value("media_id", "1")
            .value("api_source", "Library")
            .value("data", r#"{"trackId":1}"#)
            .execute(&*db)
            .await
            .unwrap();
        assert!(get_playlist_items(&db, playlist.id).await.is_err());

        db.insert("liked_items")
            .value("media_type", "VIDEO")
            .value("media_id", "a")
            .value("api_source", "YouTube")
            .value("data", "not json")
            .execute(&*db)
            .await
            .unwrap();
        assert!(get_liked_items(&db).await.is_err());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_moving_a_playlist_item_shifts_the_ones_between() {
        let db = library().await;
        let items = vec![
            track(1, 10.0),
            video("2", 20.0),
            track(3, 30.0),
            track(4, 40.0),
            video("5", 50.0),
        ];
        let playlist = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Mix".into(),
                items,
            },
        )
        .await
        .unwrap();

        assert!(move_playlist_item(&db, playlist.id, 0, 3).await.unwrap());
        assert_eq!(
            playlist_titles(&db, playlist.id).await,
            ["Video 2", "Track 3", "Track 4", "Track 1", "Video 5"]
        );

        assert!(move_playlist_item(&db, playlist.id, 4, 1).await.unwrap());
        assert_eq!(
            playlist_titles(&db, playlist.id).await,
            ["Video 2", "Video 5", "Track 3", "Track 4", "Track 1"]
        );

        assert!(move_playlist_item(&db, playlist.id, 2, 2).await.unwrap());
        assert!(!move_playlist_item(&db, playlist.id, 0, 5).await.unwrap());
        assert!(!move_playlist_item(&db, playlist.id, 5, 0).await.unwrap());
        assert!(
            !move_playlist_item(&db, playlist.id + 1, 0, 1)
                .await
                .unwrap()
        );
        assert_eq!(
            playlist_titles(&db, playlist.id).await,
            ["Video 2", "Video 5", "Track 3", "Track 4", "Track 1"]
        );

        // Each item keeps its own details, kind, and columns, and the playlist its totals
        let moved = get_playlist_items(&db, playlist.id).await.unwrap();
        assert_eq!(moved[1], video("5", 50.0));
        assert_eq!(moved[4], track(1, 10.0));
        let row = db
            .select("playlist_items")
            .where_eq("playlist_id", playlist.id)
            .sort("id", SortDirection::Asc)
            .execute(&*db)
            .await
            .unwrap()
            .remove(1);
        assert_eq!((&row).to_value::<String>("media_type").unwrap(), "VIDEO");
        assert_eq!((&row).to_value::<String>("media_id").unwrap(), "5");
        assert_eq!((&row).to_value::<String>("api_source").unwrap(), "YouTube");
        let summary = get_playlist(&db, playlist.id).await.unwrap().unwrap();
        assert_eq!(summary.item_count, 5);
        assert!((summary.duration - 150.0).abs() < f64::EPSILON);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_moving_items_leaves_other_playlists_alone() {
        let db = library().await;
        let create = |name: &str, ids: [u64; 2]| CreatePlaylist {
            name: name.into(),
            items: ids.map(|id| track(id, 1.0)).to_vec(),
        };
        let first = create_playlist(&db, &create("First", [1, 2]))
            .await
            .unwrap();
        let second = create_playlist(&db, &create("Second", [3, 4]))
            .await
            .unwrap();

        assert!(move_playlist_item(&db, first.id, 1, 0).await.unwrap());
        assert_eq!(playlist_titles(&db, first.id).await, ["Track 2", "Track 1"]);
        assert_eq!(
            playlist_titles(&db, second.id).await,
            ["Track 3", "Track 4"]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_liked_items() {
        let db = library().await;

        like_item(&db, &track(1, 60.0)).await.unwrap();
        like_item(&db, &video("1", 60.0)).await.unwrap();
        like_item(&db, &track(2, 60.0)).await.unwrap();
        like_item(&db, &track(1, 60.0)).await.unwrap();
        like_item(&db, &video("1", 60.0)).await.unwrap();
        let liked = get_liked_items(&db).await.unwrap();
        assert_eq!(titles(&liked), ["Track 2", "Video 1", "Track 1"]);

        let library = ApiSource::library().to_string();
        // The video with the track's id stays liked
        unlike_item(&db, MediaKind::Track, "1", &library)
            .await
            .unwrap();
        unlike_item(&db, MediaKind::Track, "1", "Tidal")
            .await
            .unwrap();
        unlike_item(&db, MediaKind::Video, "2", "YouTube")
            .await
            .unwrap();
        let liked = get_liked_items(&db).await.unwrap();
        assert_eq!(titles(&liked), ["Track 2", "Video 1"]);

        unlike_item(&db, MediaKind::Video, "1", "YouTube")
            .await
            .unwrap();
        assert_eq!(get_liked_items(&db).await.unwrap(), vec![track(2, 60.0)]);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_playlists_summarize_their_own_items() {
        let db = library().await;

        let empty = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Empty".into(),
                items: vec![],
            },
        )
        .await
        .unwrap();
        let full = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Full".into(),
                items: vec![track(1, 10.0), video("1", 10.0)],
            },
        )
        .await
        .unwrap();

        let playlists = get_playlists(&db).await.unwrap();
        let summary = |id| playlists.iter().find(|p| p.id == id).unwrap();
        assert_eq!(summary(empty.id).item_count, 0);
        assert_eq!(summary(full.id).item_count, 2);
        assert!((summary(full.id).duration - 20.0).abs() < f64::EPSILON);
    }
}
