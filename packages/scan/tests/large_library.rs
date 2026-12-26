//! How long scanning and listing a library of 20,000 files takes, on `SQLite`
//! and, when `POSTGRES_TEST_URL` is set, on `PostgreSQL`.
//!
//! It takes about a minute, so it only runs when asked for:
//! `cargo nextest run -p moosicbox_scan --test large_library --run-ignored all --no-capture`

#![cfg(all(feature = "local", feature = "mp3"))]

mod common;

use std::{path::Path, time::Instant};

use common::{Tags, add_scan_path, postgres, scan, sqlite, write_mp3};
use moosicbox_library::db::{self, Hidden};
use pretty_assertions::assert_eq;
use switchy_database::profiles::LibraryDatabase;

const ARTISTS: usize = 400;
const ALBUMS: usize = 5;
const TRACKS: usize = 10;

fn write_library(folder: &Path) {
    for artist in 0..ARTISTS {
        for album in 0..ALBUMS {
            for number in 1..=TRACKS {
                write_mp3(
                    &folder.join(format!("{artist}/{album}/{number}.mp3")),
                    Tags {
                        artist: &format!("Artist {artist}"),
                        album: &format!("Album {album} of {artist}"),
                        title: &format!("Song {number}"),
                        number,
                    },
                    4 + number,
                );
            }
        }
    }
}

async fn timed<T>(what: &str, work: impl Future<Output = T>) -> T {
    let start = Instant::now();
    let result = work.await;
    println!("{what}: {} ms", start.elapsed().as_millis());
    result
}

async fn scan_and_list(name: &str, db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    write_library(folder);
    add_scan_path(db, folder).await;

    timed(&format!("{name}: first scan"), scan(db, folder)).await;
    let tracks = db::get_tracks(db, None).await.unwrap();
    assert_eq!(tracks.len(), ARTISTS * ALBUMS * TRACKS);
    timed(&format!("{name}: scan without changes"), scan(db, folder)).await;
    timed(
        &format!("{name}: scan of an album without changes"),
        scan(db, &folder.join("7/3")),
    )
    .await;
    write_mp3(
        &folder.join("7/3/1.mp3"),
        Tags {
            artist: "Artist 7",
            album: "Album 3 of 7",
            title: "Another",
            number: 1,
        },
        5,
    );
    timed(&format!("{name}: scan after one change"), scan(db, folder)).await;

    timed(&format!("{name}: 100 albums' tracks"), async {
        for album in 1..=100_u64 {
            db::get_album_tracks(db, &album.into()).await.unwrap();
        }
    })
    .await;
    timed(&format!("{name}: all albums"), async {
        let albums = db::get_albums(db, Hidden::Exclude).await.unwrap();
        assert_eq!(albums.len(), ARTISTS * ALBUMS);
    })
    .await;
}

#[test_log::test(switchy_async::test)]
#[ignore = "takes about a minute"]
#[serial_test::serial]
async fn a_large_library_on_sqlite() {
    scan_and_list("SQLite", &sqlite().await).await;
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[test_log::test(switchy_async::test)]
#[ignore = "takes about a minute"]
#[serial_test::serial]
async fn a_large_library_on_postgres() {
    if let Some(db) = postgres("moosicbox_scan_large").await {
        scan_and_list("PostgreSQL", &db).await;
    }
}
