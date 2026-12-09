#![cfg(feature = "format-flac")]
//! An album's tracks split into versions only when the album holds the same
//! track more than once, so albums with tracks in mixed qualities stay whole.

use std::sync::Arc;

use moosicbox_library::album_versions;
use moosicbox_menu_models::AlbumVersion;
use moosicbox_music_models::{TrackApiSource, id::Id};
use pretty_assertions::assert_eq;
use switchy_database::profiles::LibraryDatabase;

const CD: (u8, u32) = (16, 44_100);
const HI_RES: (u8, u32) = (24, 96_000);
const STUDIO: (u8, u32) = (24, 192_000);

/// A library with an empty album 1.
async fn library() -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    let db = LibraryDatabase::from(Arc::new(db));

    db.insert("artists")
        .value("id", 1)
        .value("title", "Artist")
        .execute(&*db)
        .await
        .unwrap();
    db.insert("albums")
        .value("id", 1)
        .value("artist_id", 1)
        .value("title", "Album")
        .execute(&*db)
        .await
        .unwrap();

    db
}

/// A FLAC track on album 1 at `file`, with its bit depth and sample rate.
async fn add_track(
    db: &LibraryDatabase,
    id: u64,
    number: u32,
    title: &str,
    file: &str,
    (bit_depth, sample_rate): (u8, u32),
) {
    db.insert("tracks")
        .value("id", id)
        .value("album_id", 1)
        .value("number", number)
        .value("title", title)
        .value("duration", 60.0)
        .value("file", file)
        .value("format", "FLAC")
        .value("source", TrackApiSource::Local.to_string())
        .execute(&**db)
        .await
        .unwrap();

    db.insert("track_sizes")
        .value("track_id", id)
        .value("bytes", 1000)
        .value("format", "FLAC")
        .value("bit_depth", bit_depth)
        .value("sample_rate", sample_rate)
        .value("channels", 2)
        .execute(&**db)
        .await
        .unwrap();
}

/// Each of album 1's versions as its bit depth, sample rate and track ids.
async fn versions(db: &LibraryDatabase) -> Vec<(Option<u8>, Option<u32>, Vec<u64>)> {
    album_versions(db, &Id::Number(1))
        .await
        .unwrap()
        .into_iter()
        .map(
            |AlbumVersion {
                 bit_depth,
                 sample_rate,
                 tracks,
                 ..
             }| {
                let ids = tracks
                    .iter()
                    .map(|track| u64::try_from(&track.id).unwrap())
                    .collect();
                (bit_depth, sample_rate, ids)
            },
        )
        .collect()
}

#[test_log::test(switchy_async::test)]
async fn album_with_tracks_in_mixed_qualities_is_one_version() {
    let db = library().await;
    add_track(&db, 1, 1, "One", "/music/Album/01.flac", CD).await;
    add_track(&db, 2, 2, "Two", "/music/Album/02.flac", HI_RES).await;
    add_track(&db, 3, 3, "Three", "/music/Album/03.flac", CD).await;
    add_track(&db, 4, 4, "Four", "/music/Album/04.flac", STUDIO).await;

    // The version shows the quality every one of its tracks reaches
    assert_eq!(
        versions(&db).await,
        vec![(Some(16), Some(44_100), vec![1, 2, 3, 4])]
    );
}

#[test_log::test(switchy_async::test)]
async fn album_with_mixed_qualities_across_disc_folders_is_one_version() {
    let db = library().await;
    add_track(&db, 1, 1, "One", "/music/Album/Disc1/01.flac", CD).await;
    add_track(&db, 2, 2, "Two", "/music/Album/Disc1/02.flac", HI_RES).await;
    add_track(&db, 3, 1, "Three", "/music/Album/Disc2/01.flac", CD).await;
    add_track(&db, 4, 2, "Four", "/music/Album/Disc2/02.flac", STUDIO).await;

    // Both discs start at track 1, so disc 1 plays first, then disc 2
    assert_eq!(
        versions(&db).await,
        vec![(Some(16), Some(44_100), vec![1, 2, 3, 4])]
    );
}

#[test_log::test(switchy_async::test)]
async fn same_number_with_different_titles_is_one_version() {
    let db = library().await;
    add_track(
        &db,
        1,
        1,
        "Song (Original Mix)",
        "/music/Album/01a.flac",
        CD,
    )
    .await;
    add_track(
        &db,
        2,
        1,
        "Song (Remastered)",
        "/music/Album/01b.flac",
        HI_RES,
    )
    .await;
    add_track(&db, 3, 2, "Another Song", "/music/Album/02.flac", CD).await;

    assert_eq!(
        versions(&db).await,
        vec![(Some(16), Some(44_100), vec![1, 2, 3])]
    );
}

#[test_log::test(switchy_async::test)]
async fn full_copies_in_one_folder_are_separate_versions() {
    let db = library().await;
    for (id, number, title) in [(1, 1, "One"), (2, 2, "Two"), (3, 3, "Three")] {
        let cd = format!("/music/Album/0{number}.flac");
        let hi_res = format!("/music/Album/0{number} (Hi-Res).flac");
        add_track(&db, id, number, title, &cd, CD).await;
        add_track(&db, id + 10, number, title, &hi_res, HI_RES).await;
    }

    assert_eq!(
        versions(&db).await,
        vec![
            (Some(24), Some(96_000), vec![11, 12, 13]),
            (Some(16), Some(44_100), vec![1, 2, 3]),
        ]
    );
}

#[test_log::test(switchy_async::test)]
async fn mixed_album_next_to_a_hi_res_copy_keeps_each_copy_whole() {
    let db = library().await;
    // The standard copy has one hi-res track; the other copy is all hi-res
    add_track(&db, 1, 1, "One", "/music/Album/01.flac", CD).await;
    add_track(&db, 2, 2, "Two", "/music/Album/02.flac", HI_RES).await;
    add_track(&db, 3, 3, "Three", "/music/Album/03.flac", CD).await;
    add_track(&db, 11, 1, "One", "/music/Album (Hi-Res)/01.flac", HI_RES).await;
    add_track(&db, 12, 2, "Two", "/music/Album (Hi-Res)/02.flac", HI_RES).await;
    add_track(&db, 13, 3, "Three", "/music/Album (Hi-Res)/03.flac", HI_RES).await;

    assert_eq!(
        versions(&db).await,
        vec![
            (Some(24), Some(96_000), vec![11, 12, 13]),
            (Some(16), Some(44_100), vec![1, 2, 3]),
        ]
    );
}
