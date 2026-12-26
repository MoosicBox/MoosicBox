//! The tracks that playlists, queues, likes and play history have stored.
//!
//! Each of their items has a copy of what it is, so it shows without asking the
//! source it's from. The copies of the library's tracks follow the library.

use std::collections::BTreeMap;

use moosicbox_json_utils::database::{DatabaseFetchError, ToValue as _};
use moosicbox_library::db;
use moosicbox_media_models::ApiMediaItem;
use moosicbox_music_models::{ApiSource, Track, id::Id};
use serde_json::Value;
use switchy_database::{
    DatabaseError, DatabaseValue, Row, profiles::LibraryDatabase, query::FilterableQuery as _,
};

/// The tables with stored items.
const TABLES: [&str; 4] = [
    "playlist_items",
    "session_playlist_items",
    "play_history",
    "liked_items",
];

/// How many IDs go in one query.
const IDS_PER_QUERY: usize = 500;

/// Brings the stored copies of the tracks of `albums` up to date with the library.
///
/// # Errors
///
/// * If there was a database error
pub async fn update_stored_tracks(
    db: &LibraryDatabase,
    albums: &[u64],
) -> Result<(), DatabaseFetchError> {
    let mut tracks = vec![];
    for albums in albums.chunks(IDS_PER_QUERY) {
        for row in &db
            .select("tracks")
            .columns(&["id"])
            .where_in("album_id", albums.to_vec())
            .execute(&**db)
            .await?
        {
            tracks.push(row.to_value::<u64>("id")?);
        }
    }

    update_stored(db, &tracks).await
}

/// Has what's stored with the tracks that are keys of `ids` be of their values
/// instead, also the order of shuffled queues and the timers waiting for a track. A
/// track that both are liked as is liked once.
///
/// # Errors
///
/// * If there was a database error
pub async fn refer_to_others(
    db: &LibraryDatabase,
    ids: &BTreeMap<u64, u64>,
) -> Result<(), DatabaseFetchError> {
    for table in TABLES {
        for old in ids
            .keys()
            .copied()
            .collect::<Vec<_>>()
            .chunks(IDS_PER_QUERY)
        {
            for row in &rows_of(db, table, old).await? {
                let (row, id) = (row.to_value::<u64>("id")?, media_id(row)?);
                let new = ids[&id];
                if table == "liked_items" && !rows_of(db, table, &[new]).await?.is_empty() {
                    db.delete(table).where_eq("id", row).execute(&**db).await?;
                } else {
                    db.update(table)
                        .value("media_id", new.to_string())
                        .where_eq("id", row)
                        .execute(&**db)
                        .await?;
                }
            }
        }
    }
    refer_shuffles_to_others(db, ids).await?;

    for (old, new) in ids {
        db.update("session_schedules")
            .value("media", format!("TRACK:LOCAL:{new}"))
            .where_eq("media", format!("TRACK:LOCAL:{old}"))
            .execute(&**db)
            .await?;
    }
    Ok(())
}

/// Has the tracks that are keys of `ids` be their values in the order that shuffled
/// queues had before.
async fn refer_shuffles_to_others(
    db: &LibraryDatabase,
    ids: &BTreeMap<u64, u64>,
) -> Result<(), DatabaseFetchError> {
    for row in &db
        .select("sessions")
        .columns(&["id", "shuffle"])
        .where_not_eq("shuffle", DatabaseValue::Null)
        .execute(&**db)
        .await?
    {
        let shuffle = row.to_value::<String>("shuffle")?;
        let Ok(mut shuffle) = serde_json::from_str::<Value>(&shuffle) else {
            continue;
        };
        let mut is_changed = false;
        let items = shuffle.get_mut("unshuffled").and_then(Value::as_array_mut);
        for item in items.into_iter().flatten() {
            if item["kind"] == "TRACK"
                && item["origin"] == "LOCAL"
                && let Some(new) = item["id"].as_u64().and_then(|id| ids.get(&id))
            {
                item["id"] = (*new).into();
                is_changed = true;
            }
        }
        if is_changed {
            db.update("sessions")
                .value("shuffle", shuffle.to_string())
                .where_eq("id", row.to_value::<u64>("id")?)
                .execute(&**db)
                .await?;
        }
    }
    Ok(())
}

/// The rows of `table` that are of the library's `tracks`.
async fn rows_of(
    db: &LibraryDatabase,
    table: &str,
    tracks: &[u64],
) -> Result<Vec<Row>, DatabaseError> {
    let media_ids = tracks.iter().map(ToString::to_string).collect::<Vec<_>>();
    db.select(table)
        .columns(&["id", "media_id", "data"])
        .where_in("media_id", media_ids)
        .where_eq("media_type", "TRACK")
        .where_eq("api_source", ApiSource::library().to_string())
        .execute(&**db)
        .await
}

/// The ID of the library's track that `row` is of.
fn media_id(row: &Row) -> Result<u64, DatabaseFetchError> {
    row.to_value::<String>("media_id")?
        .parse()
        .map_err(|_| DatabaseFetchError::InvalidRequest)
}

/// Brings the stored copies of `tracks` up to date with the library.
///
/// # Errors
///
/// * If there was a database error
pub async fn update_stored(db: &LibraryDatabase, tracks: &[u64]) -> Result<(), DatabaseFetchError> {
    for tracks in tracks.chunks(IDS_PER_QUERY) {
        update_some_stored(db, tracks).await?;
    }
    Ok(())
}

async fn update_some_stored(
    db: &LibraryDatabase,
    tracks: &[u64],
) -> Result<(), DatabaseFetchError> {
    let mut stored = BTreeMap::<u64, Vec<(&str, u64, String)>>::new();
    for table in TABLES {
        for row in &rows_of(db, table, tracks).await? {
            stored.entry(media_id(row)?).or_default().push((
                table,
                row.to_value("id")?,
                row.to_value("data")?,
            ));
        }
    }
    if stored.is_empty() {
        return Ok(());
    }

    let ids = stored.keys().map(|id| Id::from(*id)).collect::<Vec<_>>();
    for track in db::get_tracks(db, Some(&ids)).await? {
        let (id, duration) = (track.id, track.duration);
        let item = ApiMediaItem::Track(Track::from(track).into());
        let data = serde_json::to_string(&item)
            .map_err(|e| DatabaseError::InvalidQuery(format!("Couldn't store {item:?}: {e}")))?;
        for (table, row, _) in stored
            .remove(&id)
            .into_iter()
            .flatten()
            .filter(|(_, _, old)| *old != data)
        {
            let mut update = db.update(table).value("data", data.clone());
            if table == "playlist_items" {
                update = update.value("duration", duration);
            }
            update.where_eq("id", row).execute(&**db).await?;
        }
    }

    Ok(())
}
