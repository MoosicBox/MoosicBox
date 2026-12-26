//! What scans of local files change in the library, besides adding to it.
//!
//! A local track is its file, so it keeps its ID when its tags change. Its album
//! and artist only go by their names, so these operations bring them along when
//! all of their tracks get a new name together, and remove them once they're left
//! without tracks.

use std::collections::{BTreeMap, BTreeSet};

use moosicbox_json_utils::database::{DatabaseFetchError, ToValue as _};
use moosicbox_music_models::{AudioFormat, TrackApiSource};
use switchy_database::{
    Database, DatabaseError, DatabaseTransaction, DatabaseValue, boxed,
    profiles::LibraryDatabase,
    query::{FilterableQuery as _, identifier, qualified_column, select, where_eq, where_not_eq},
};

use super::{IDS_PER_QUERY, InsertTrack, ids_where_in, insert_tracks, not_missing, remove_rows};
use crate::models::LibraryTrack;

/// The pictures of an album and its artist, as the library last saw them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumCovers {
    /// Where the album's artwork is.
    pub album: Option<String>,
    /// Where its artist's cover is.
    pub artist: Option<String>,
}

/// Retrieves the pictures of every album and its artist, by album ID.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_album_covers(
    db: &LibraryDatabase,
) -> Result<BTreeMap<u64, AlbumCovers>, DatabaseFetchError> {
    db.select("albums")
        .columns(&["albums.id", "albums.artwork", "artists.cover"])
        .join(
            "artists",
            (
                qualified_column("artists", "id"),
                qualified_column("albums", "artist_id"),
            ),
        )
        .execute(&**db)
        .await?
        .iter()
        .map(|row| {
            Ok((
                row.to_value("id")?,
                AlbumCovers {
                    album: row.to_value("artwork")?,
                    artist: row.to_value("cover")?,
                },
            ))
        })
        .collect()
}

/// Where a local track is in the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownTrack {
    /// The track's ID.
    pub id: u64,
    /// The ID of its album.
    pub album_id: u64,
    /// The ID of its album's artist.
    pub artist_id: u64,
}

/// Retrieves the local tracks with the files `files`, by file.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_tracks_of_files(
    db: &LibraryDatabase,
    files: &[String],
) -> Result<BTreeMap<String, KnownTrack>, DatabaseFetchError> {
    let mut tracks = BTreeMap::new();
    for files in files.chunks(IDS_PER_QUERY) {
        for row in &db
            .select("tracks")
            .columns(&[
                "tracks.id",
                "tracks.file",
                "tracks.album_id",
                "albums.artist_id",
            ])
            .join(
                "albums",
                (
                    qualified_column("albums", "id"),
                    qualified_column("tracks", "album_id"),
                ),
            )
            .where_in("tracks.file", files.to_vec())
            .where_eq("tracks.source", TrackApiSource::Local.to_string())
            .execute(&**db)
            .await?
        {
            tracks.insert(
                row.to_value("file")?,
                KnownTrack {
                    id: row.to_value("id")?,
                    album_id: row.to_value("album_id")?,
                    artist_id: row.to_value("artist_id")?,
                },
            );
        }
    }
    Ok(tracks)
}

/// Whether the library has a track in one of `albums` besides `tracks`. A missing
/// one counts too: its file still has the old names when it's back.
async fn has_other_tracks(
    db: &LibraryDatabase,
    albums: &[u64],
    tracks: &BTreeSet<u64>,
) -> Result<bool, DatabaseFetchError> {
    for albums in albums.chunks(IDS_PER_QUERY) {
        for row in db
            .select("tracks")
            .columns(&["id"])
            .where_in("album_id", albums.to_vec())
            .execute(&**db)
            .await?
        {
            if !tracks.contains(&row.to_value("id")?) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Calls the artist whose tracks are all among `tracks` `title`, unless there's
/// an artist called that already.
///
/// It's for before `tracks` are saved as theirs: the artist stays the same one
/// when their name is corrected.
///
/// Returns the ID of the artist that was renamed. Of several artists the first one
/// is.
///
/// # Errors
///
/// * If there was a database error
pub async fn rename_artist_of(
    db: &LibraryDatabase,
    title: &str,
    tracks: &[KnownTrack],
) -> Result<Option<u64>, DatabaseFetchError> {
    if tracks.is_empty()
        || db
            .select("artists")
            .columns(&["id"])
            .where_eq("title", title)
            .execute_first(&**db)
            .await?
            .is_some()
    {
        return Ok(None);
    }

    let ids = tracks.iter().map(|x| x.id).collect();
    let artists: BTreeSet<_> = tracks.iter().map(|x| x.artist_id).collect();
    for artist in artists {
        let albums = ids_where_in(&**db, "albums", "id", "artist_id", &[artist])
            .await?
            .into_iter()
            .collect::<Vec<_>>();
        if !has_other_tracks(db, &albums, &ids).await? {
            db.update("artists")
                .value("title", title)
                .where_eq("id", artist)
                .execute(&**db)
                .await?;
            return Ok(Some(artist));
        }
    }
    Ok(None)
}

/// Makes the album whose tracks are all among `tracks` the one of the artist
/// `artist_id` called `title`, unless there's one already.
///
/// It's for before `tracks` are saved as its own: the album stays the same one
/// when its title or artist is corrected.
///
/// Returns the ID of the album that was renamed. Of several albums the first one is.
///
/// # Errors
///
/// * If there was a database error
pub async fn rename_album_of(
    db: &LibraryDatabase,
    artist_id: u64,
    title: &str,
    tracks: &[KnownTrack],
) -> Result<Option<u64>, DatabaseFetchError> {
    if tracks.is_empty()
        || db
            .select("albums")
            .columns(&["id"])
            .where_eq("artist_id", artist_id)
            .where_eq("title", title)
            .execute_first(&**db)
            .await?
            .is_some()
    {
        return Ok(None);
    }

    let ids = tracks.iter().map(|x| x.id).collect();
    let albums: BTreeSet<_> = tracks.iter().map(|x| x.album_id).collect();
    for album in albums {
        if !has_other_tracks(db, &[album], &ids).await? {
            db.update("albums")
                .value("artist_id", artist_id)
                .value("title", title)
                .where_eq("id", album)
                .execute(&**db)
                .await?;
            return Ok(Some(album));
        }
    }
    Ok(None)
}

/// Adds `tracks` as [`add_tracks`](super::add_tracks) does. The albums among
/// `albums` that this leaves without tracks, not even missing ones, are deleted, as
/// are the artists among `artists` and theirs that are left without albums.
///
/// # Errors
///
/// * If there was a database error, in which case nothing changes
pub async fn save_tracks(
    db: &LibraryDatabase,
    tracks: Vec<InsertTrack>,
    albums: &[u64],
    artists: &[u64],
) -> Result<Vec<LibraryTrack>, DatabaseFetchError> {
    let tx = db.begin_transaction().await?;
    let result = async {
        let tracks = insert_tracks(&*tx, tracks).await?;
        remove_rows(&*tx, &[], albums, artists).await?;
        Ok(tracks)
    }
    .await;
    finish(tx, result).await
}

/// Commits `tx` when `result` is what was wanted, and undoes it otherwise.
async fn finish<T: Send>(
    tx: Box<dyn DatabaseTransaction>,
    result: Result<T, DatabaseFetchError>,
) -> Result<T, DatabaseFetchError> {
    if result.is_ok() {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    result
}

/// Gives each local track in `moves` the path of the file it's in now, all of them
/// at once: they can take each other's. The next scan reads those files again.
///
/// The tracks `replaced` aren't in their files any more, as others are, and in no
/// other one either. They're missing from then on, at paths that are no files'.
///
/// # Errors
///
/// * If there was a database error, in which case nothing changes
pub async fn move_track_files(
    db: &LibraryDatabase,
    moves: &[(u64, String)],
    replaced: &[u64],
) -> Result<(), DatabaseFetchError> {
    if moves.is_empty() && replaced.is_empty() {
        return Ok(());
    }
    let tx = db.begin_transaction().await?;
    let result = move_files(&*tx, moves, replaced).await;
    finish(tx, result).await
}

async fn move_files(
    db: &dyn Database,
    moves: &[(u64, String)],
    replaced: &[u64],
) -> Result<(), DatabaseFetchError> {
    // The tracks that are in the way go first
    let mut leaving = vec![];
    for moves in moves.chunks(IDS_PER_QUERY) {
        let files = moves.iter().map(|(_, file)| file.clone());
        leaving.extend(
            db.select("tracks")
                .columns(&["id", "file"])
                .where_in("file", files.collect::<Vec<_>>())
                .where_eq("source", TrackApiSource::Local.to_string())
                .execute(db)
                .await?,
        );
    }
    for ids in replaced.chunks(IDS_PER_QUERY) {
        leaving.extend(
            db.select("tracks")
                .columns(&["id", "file"])
                .where_in("id", ids.to_vec())
                .execute(db)
                .await?,
        );
        db.update("tracks")
            .value("missing_since", DatabaseValue::Now)
            .where_in("id", ids.to_vec())
            .filter(not_missing("tracks"))
            .execute(db)
            .await?;
    }
    for row in &leaving {
        let (id, file): (u64, String) = (row.to_value("id")?, row.to_value("file")?);
        db.update("tracks")
            .value("file", format!("{file} (replaced, track {id})"))
            .where_eq("id", id)
            .execute(db)
            .await?;
    }

    for (id, file) in moves {
        db.update("tracks")
            .value("file", file.clone())
            .value("file_modified", DatabaseValue::Null)
            .where_eq("id", *id)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Marks each of `albums` explicit when one of its tracks that aren't missing is,
/// and not explicit otherwise.
///
/// # Errors
///
/// * If there was a database error
pub async fn update_explicit_albums(
    db: &LibraryDatabase,
    albums: &[u64],
) -> Result<(), DatabaseError> {
    let explicit_tracks = || {
        select("tracks")
            .project(qualified_column("tracks", "album_id"))
            .filter(Box::new(where_eq("tracks.explicit", 1)))
            .filter(not_missing("tracks"))
    };
    for albums in albums.chunks(IDS_PER_QUERY) {
        db.update("albums")
            .value("explicit", 1)
            .where_in("albums.id", albums.to_vec())
            .where_not_eq("albums.explicit", 1)
            .where_in("albums.id", explicit_tracks())
            .execute(&**db)
            .await?;
        db.update("albums")
            .value("explicit", 0)
            .where_in("albums.id", albums.to_vec())
            .where_not_eq("albums.explicit", 0)
            .where_not_in("albums.id", explicit_tracks())
            .execute(&**db)
            .await?;
    }
    Ok(())
}

/// Forgets the sizes that `tracks` have in other formats than `format`, their
/// files' own: they're those of what was in the files before.
///
/// # Errors
///
/// * If there was a database error
pub async fn delete_converted_sizes(
    db: &LibraryDatabase,
    format: AudioFormat,
    tracks: &[u64],
) -> Result<(), DatabaseError> {
    for tracks in tracks.chunks(IDS_PER_QUERY) {
        db.delete("track_sizes")
            .where_in("track_id", tracks.to_vec())
            .filter(Box::new(where_not_eq("format", format.as_ref())))
            .execute(&**db)
            .await?;
    }
    Ok(())
}

/// The size and modification time of a file that a scan read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    /// The path of the file.
    pub file: String,
    /// Its size in bytes.
    pub size: u64,
    /// When it was last changed, in nanoseconds since the Unix epoch, if the file
    /// system says.
    pub modified: Option<i64>,
}

/// Keeps the stamps of local tracks' files, so that the next scan leaves the files
/// alone that still have them. It's for when everything in them is saved.
///
/// # Errors
///
/// * If there was a database error
pub async fn set_file_stamps(
    db: &LibraryDatabase,
    stamps: &[FileStamp],
) -> Result<(), DatabaseError> {
    // What a track can't be without, for adding many stamps with one statement:
    // the tracks are there, so it only changes the stamps
    const REQUIRED: [&str; 6] = ["file", "source", "album_id", "number", "title", "duration"];

    for stamps in stamps.chunks(IDS_PER_QUERY) {
        let stamps = stamps
            .iter()
            .map(|stamp| (stamp.file.as_str(), stamp))
            .collect::<BTreeMap<_, _>>();
        let files = stamps.keys().map(ToString::to_string).collect::<Vec<_>>();
        let tracks = db
            .select("tracks")
            .columns(&REQUIRED)
            .where_in("file", files)
            .where_eq("source", TrackApiSource::Local.to_string())
            .execute(&**db)
            .await?;

        let rows = tracks
            .iter()
            .filter_map(|track| {
                let file = track.get("file")?;
                let stamp = stamps.get(file.as_str()?)?;
                let mut values = REQUIRED
                    .iter()
                    .map(|column| Some((*column, track.get(column)?)))
                    .collect::<Option<Vec<_>>>()?;
                values.push((
                    "file_size",
                    DatabaseValue::Int64Opt(i64::try_from(stamp.size).ok()),
                ));
                values.push(("file_modified", DatabaseValue::Int64Opt(stamp.modified)));
                Some(values)
            })
            .collect::<Vec<_>>();
        if !rows.is_empty() {
            db.upsert_multi("tracks")
                .unique(boxed![identifier("file"), identifier("source")])
                .values(rows)
                .execute(&**db)
                .await?;
        }
    }
    Ok(())
}
