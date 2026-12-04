//! Saved playlists.
//!
//! A saved playlist is a named, ordered list of tracks from any music source.
//! Tracks are stored with their full API representation, like a session's
//! queue, so a playlist can mix library and streaming tracks and still play
//! when a streaming service is unavailable to look them up.
//!
//! Liked tracks are kept the same way, as one list ordered by when each
//! track was liked.
//!
//! With the `api` feature, [`api::bind_services`] serves the playlists and
//! liked tracks over HTTP.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::collections::BTreeMap;

use moosicbox_json_utils::{
    ParseError,
    database::{DatabaseFetchError, ToValue as _},
};
use moosicbox_music_models::api::ApiTrack;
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
        .select("playlist_tracks")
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
            let (track_count, duration) = totals.get(&id).copied().unwrap_or_default();
            Ok(ApiPlaylist {
                id,
                name: row.to_value("name")?,
                track_count,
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
        .select("playlist_tracks")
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
        track_count: u32::try_from(durations.len()).unwrap_or(u32::MAX),
        duration: durations.iter().sum(),
    }))
}

/// Creates a playlist with its starting tracks.
///
/// # Errors
///
/// * If a database error occurs
/// * If a track can't be serialized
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

    insert_tracks(db, id, &playlist.tracks).await?;

    Ok(ApiPlaylist {
        id,
        name: playlist.name.clone(),
        track_count: u32::try_from(playlist.tracks.len()).unwrap_or(u32::MAX),
        duration: playlist.tracks.iter().map(|track| track.duration).sum(),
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

/// Deletes the playlist with `id` and its tracks.
///
/// # Errors
///
/// * If a database error occurs
pub async fn delete_playlist(db: &LibraryDatabase, id: u64) -> Result<(), DatabaseFetchError> {
    db.delete("playlist_tracks")
        .where_eq("playlist_id", id)
        .execute(&**db)
        .await?;
    db.delete("playlists")
        .where_eq("id", id)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Returns the tracks of the playlist with `id`, in order.
///
/// # Errors
///
/// * If a database error occurs
/// * If a stored track can't be parsed
pub async fn get_playlist_tracks(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Vec<ApiTrack>, DatabaseFetchError> {
    db.select("playlist_tracks")
        .columns(&["data"])
        .where_eq("playlist_id", id)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await?
        .iter()
        .map(|row| {
            let data: String = row.to_value("data")?;
            serde_json::from_str(&data).map_err(|e| parse_error(&e))
        })
        .collect()
}

/// Adds `tracks` to the end of the playlist with `id`.
///
/// # Errors
///
/// * If a database error occurs
/// * If a track can't be serialized
pub async fn add_playlist_tracks(
    db: &LibraryDatabase,
    id: u64,
    tracks: &[ApiTrack],
) -> Result<(), DatabaseFetchError> {
    insert_tracks(db, id, tracks).await?;
    touch(db, id).await
}

/// Removes the track at `position` (counting from zero) from the playlist
/// with `id`. Returns whether there was a track there.
///
/// # Errors
///
/// * If a database error occurs
pub async fn remove_playlist_track(
    db: &LibraryDatabase,
    id: u64,
    position: usize,
) -> Result<bool, DatabaseFetchError> {
    let entries = db
        .select("playlist_tracks")
        .columns(&["id"])
        .where_eq("playlist_id", id)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await?;
    let Some(entry) = entries.get(position) else {
        return Ok(false);
    };

    db.delete("playlist_tracks")
        .where_eq("id", entry.to_value::<u64>("id")?)
        .execute(&**db)
        .await?;
    touch(db, id).await?;

    Ok(true)
}

/// Moves the track at position `from` (counting from zero) in the playlist
/// with `id` to position `to`, shifting the tracks between them by one.
/// Returns whether both positions are in the playlist.
///
/// A playlist's order is the order of its entries' IDs, so the move keeps
/// the IDs where they are and shifts the tracks across them, all in one
/// transaction.
///
/// # Errors
///
/// * If a database error occurs
pub async fn move_playlist_track(
    db: &LibraryDatabase,
    id: u64,
    from: usize,
    to: usize,
) -> Result<bool, DatabaseFetchError> {
    let entries = db
        .select("playlist_tracks")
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
                entry.to_value::<String>("track_id")?,
                entry.to_value::<String>("type")?,
                entry.to_value::<f64>("duration")?,
                entry.to_value::<String>("data")?,
            ))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let entry = moved.remove(from);
    moved.insert(to, entry);

    let tx = db.begin_transaction().await?;
    for index in from.min(to)..=from.max(to) {
        let (track_id, track_type, duration, data) = &moved[index];
        let result = tx
            .update("playlist_tracks")
            .where_eq("id", ids[index])
            .value("track_id", track_id.as_str())
            .value("type", track_type.as_str())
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

/// Returns the liked tracks, most recently liked first.
///
/// # Errors
///
/// * If a database error occurs
/// * If a stored track can't be parsed
pub async fn get_liked_tracks(db: &LibraryDatabase) -> Result<Vec<ApiTrack>, DatabaseFetchError> {
    db.select("liked_tracks")
        .columns(&["data"])
        .sort("id", SortDirection::Desc)
        .execute(&**db)
        .await?
        .iter()
        .map(|row| {
            let data: String = row.to_value("data")?;
            serde_json::from_str(&data).map_err(|e| parse_error(&e))
        })
        .collect()
}

/// Likes `track`. Liking a liked track does nothing.
///
/// # Errors
///
/// * If a database error occurs
/// * If the track can't be serialized
pub async fn like_track(db: &LibraryDatabase, track: &ApiTrack) -> Result<(), DatabaseFetchError> {
    let track_id = track.track_id.to_string();
    let source = track.api_source.to_string();

    if db
        .select("liked_tracks")
        .columns(&["id"])
        .where_eq("track_id", track_id.as_str())
        .where_eq("type", source.as_str())
        .execute_first(&**db)
        .await?
        .is_some()
    {
        return Ok(());
    }

    db.insert("liked_tracks")
        .value("track_id", track_id)
        .value("type", source)
        .value(
            "data",
            serde_json::to_string(track).map_err(|e| parse_error(&e))?,
        )
        .execute(&**db)
        .await?;

    Ok(())
}

/// Unlikes the track with `track_id` from `source`.
///
/// # Errors
///
/// * If a database error occurs
pub async fn unlike_track(
    db: &LibraryDatabase,
    track_id: &str,
    source: &str,
) -> Result<(), DatabaseFetchError> {
    db.delete("liked_tracks")
        .where_eq("track_id", track_id)
        .where_eq("type", source)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Stores `tracks` at the end of the playlist with `id`.
async fn insert_tracks(
    db: &LibraryDatabase,
    id: u64,
    tracks: &[ApiTrack],
) -> Result<(), DatabaseFetchError> {
    for track in tracks {
        db.insert("playlist_tracks")
            .value("playlist_id", id)
            .value("track_id", track.track_id.to_string())
            .value("type", track.api_source.to_string())
            .value("duration", track.duration)
            .value(
                "data",
                serde_json::to_string(track).map_err(|e| parse_error(&e))?,
            )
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

fn parse_error(error: &serde_json::Error) -> DatabaseFetchError {
    DatabaseFetchError::Parse(ParseError::Parse(format!("data: {error:?}")))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use moosicbox_music_models::{ApiSource, id::Id};

    use super::*;

    async fn library() -> LibraryDatabase {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library_sqlite(&*db)
            .await
            .unwrap();
        LibraryDatabase::from(Arc::new(db))
    }

    fn track(id: u64, duration: f64) -> ApiTrack {
        ApiTrack {
            track_id: Id::Number(id),
            title: format!("Track {id}"),
            duration,
            api_source: ApiSource::library(),
            ..ApiTrack::default()
        }
    }

    fn titles(tracks: &[ApiTrack]) -> Vec<&str> {
        tracks.iter().map(|track| track.title.as_str()).collect()
    }

    async fn playlist_titles(db: &LibraryDatabase, id: u64) -> Vec<String> {
        get_playlist_tracks(db, id)
            .await
            .unwrap()
            .into_iter()
            .map(|track| track.title)
            .collect()
    }

    #[test_log::test(switchy_async::test)]
    async fn test_playlist_lifecycle() {
        let db = library().await;

        let created = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Road trip".into(),
                tracks: vec![track(1, 60.0), track(2, 90.0)],
            },
        )
        .await
        .unwrap();
        assert_eq!(created.track_count, 2);
        assert!((created.duration - 150.0).abs() < f64::EPSILON);
        assert_eq!(
            get_playlist(&db, created.id).await.unwrap(),
            Some(created.clone())
        );

        add_playlist_tracks(&db, created.id, &[track(3, 30.0)])
            .await
            .unwrap();
        let tracks = get_playlist_tracks(&db, created.id).await.unwrap();
        assert_eq!(titles(&tracks), ["Track 1", "Track 2", "Track 3"]);

        assert!(remove_playlist_track(&db, created.id, 1).await.unwrap());
        assert!(!remove_playlist_track(&db, created.id, 5).await.unwrap());
        let tracks = get_playlist_tracks(&db, created.id).await.unwrap();
        assert_eq!(titles(&tracks), ["Track 1", "Track 3"]);

        let renamed = rename_playlist(&db, created.id, "Commute")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renamed.name, "Commute");
        assert_eq!(renamed.track_count, 2);
        assert!((renamed.duration - 90.0).abs() < f64::EPSILON);
        assert_eq!(get_playlists(&db).await.unwrap(), [renamed]);

        delete_playlist(&db, created.id).await.unwrap();
        assert_eq!(get_playlist(&db, created.id).await.unwrap(), None);
        assert_eq!(get_playlists(&db).await.unwrap(), []);
        assert_eq!(get_playlist_tracks(&db, created.id).await.unwrap(), []);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_moving_a_playlist_track_shifts_the_ones_between() {
        let db = library().await;
        let tracks = [10.0, 20.0, 30.0, 40.0, 50.0]
            .into_iter()
            .zip(1..)
            .map(|(duration, id)| track(id, duration))
            .collect();
        let playlist = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Mix".into(),
                tracks,
            },
        )
        .await
        .unwrap();

        assert!(move_playlist_track(&db, playlist.id, 0, 3).await.unwrap());
        assert_eq!(
            playlist_titles(&db, playlist.id).await,
            ["Track 2", "Track 3", "Track 4", "Track 1", "Track 5"]
        );

        assert!(move_playlist_track(&db, playlist.id, 4, 1).await.unwrap());
        assert_eq!(
            playlist_titles(&db, playlist.id).await,
            ["Track 2", "Track 5", "Track 3", "Track 4", "Track 1"]
        );

        assert!(move_playlist_track(&db, playlist.id, 2, 2).await.unwrap());
        assert!(!move_playlist_track(&db, playlist.id, 0, 5).await.unwrap());
        assert!(!move_playlist_track(&db, playlist.id, 5, 0).await.unwrap());
        assert!(
            !move_playlist_track(&db, playlist.id + 1, 0, 1)
                .await
                .unwrap()
        );
        assert_eq!(
            playlist_titles(&db, playlist.id).await,
            ["Track 2", "Track 5", "Track 3", "Track 4", "Track 1"]
        );

        // Each track keeps its own details, and the playlist its totals
        let moved = get_playlist_tracks(&db, playlist.id).await.unwrap();
        assert!((moved[1].duration - 50.0).abs() < f64::EPSILON);
        assert_eq!(moved[1].track_id, Id::Number(5));
        let summary = get_playlist(&db, playlist.id).await.unwrap().unwrap();
        assert_eq!(summary.track_count, 5);
        assert!((summary.duration - 150.0).abs() < f64::EPSILON);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_moving_tracks_leaves_other_playlists_alone() {
        let db = library().await;
        let create = |name: &str, ids: [u64; 2]| CreatePlaylist {
            name: name.into(),
            tracks: ids.map(|id| track(id, 1.0)).to_vec(),
        };
        let first = create_playlist(&db, &create("First", [1, 2]))
            .await
            .unwrap();
        let second = create_playlist(&db, &create("Second", [3, 4]))
            .await
            .unwrap();

        assert!(move_playlist_track(&db, first.id, 1, 0).await.unwrap());
        assert_eq!(playlist_titles(&db, first.id).await, ["Track 2", "Track 1"]);
        assert_eq!(
            playlist_titles(&db, second.id).await,
            ["Track 3", "Track 4"]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_liked_tracks() {
        let db = library().await;

        like_track(&db, &track(1, 60.0)).await.unwrap();
        like_track(&db, &track(2, 60.0)).await.unwrap();
        like_track(&db, &track(1, 60.0)).await.unwrap();
        let liked = get_liked_tracks(&db).await.unwrap();
        assert_eq!(titles(&liked), ["Track 2", "Track 1"]);

        let source = ApiSource::library().to_string();
        unlike_track(&db, "1", &source).await.unwrap();
        unlike_track(&db, "1", "Tidal").await.unwrap();
        let liked = get_liked_tracks(&db).await.unwrap();
        assert_eq!(titles(&liked), ["Track 2"]);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_playlists_summarize_their_own_tracks() {
        let db = library().await;

        let empty = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Empty".into(),
                tracks: vec![],
            },
        )
        .await
        .unwrap();
        let full = create_playlist(
            &db,
            &CreatePlaylist {
                name: "Full".into(),
                tracks: vec![track(1, 10.0), track(1, 10.0)],
            },
        )
        .await
        .unwrap();

        let playlists = get_playlists(&db).await.unwrap();
        let summary = |id| playlists.iter().find(|p| p.id == id).unwrap();
        assert_eq!(summary(empty.id).track_count, 0);
        assert_eq!(summary(full.id).track_count, 2);
        assert!((summary(full.id).duration - 20.0).abs() < f64::EPSILON);
    }
}
