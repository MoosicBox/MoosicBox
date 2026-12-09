//! A local folder scanned into the library database, on `SQLite` and, when
//! `POSTGRES_TEST_URL` is set, on `PostgreSQL`.

#![cfg(feature = "local")]
// Scanned FLAC and MP3 files only list as albums with those formats on (without
// them they are source-format files, which give an album no version), so the
// tests checking listings, and the helpers only they use, need both.
#![cfg_attr(
    not(all(feature = "flac", feature = "mp3")),
    allow(dead_code, unused_imports)
)]

use std::{path::Path, sync::Arc};

use moosicbox_date_utils::chrono::{TimeDelta, Utc};
use moosicbox_library::{
    db::{self, Hidden},
    models::LibraryItemKind,
};
use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
use moosicbox_scan::{Scanner, event::ScanTask, local, output::ScanOutput};
use pretty_assertions::assert_eq;
use switchy_async::util::CancellationToken;
use switchy_database::{
    DatabaseValue, profiles::LibraryDatabase, query::FilterableQuery as _,
    sql_interval::SqlInterval,
};

/// The music folder that gets scanned: two artists, each with an album.
fn music_folder() -> tempfile::TempDir {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../audio_pipeline/test_fixtures");
    let dir = tempfile::tempdir().unwrap();
    for (fixture, file) in [
        (
            "sine_s16_44100_stereo.flac",
            "Artist One/Album A/01 First.flac",
        ),
        (
            "sine_s16_48000_mono.flac",
            "Artist One/Album A/02 Second.flac",
        ),
        (
            "sine_44100_stereo_cbr320.mp3",
            "Artist Two/Album B/01 Third.mp3",
        ),
    ] {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::copy(fixtures.join(fixture), path).unwrap();
    }
    dir
}

async fn scan(db: &LibraryDatabase, folder: &Path) {
    let path = folder.to_str().unwrap().to_string();
    let scanner = Scanner::new(ScanTask::Local {
        paths: vec![path.clone()],
    });
    local::scan(&path, db, CancellationToken::new(), scanner)
        .await
        .unwrap();
}

async fn listings(db: &LibraryDatabase) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut artists = db::get_artists(db)
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.title)
        .collect::<Vec<_>>();
    let mut albums = db::get_albums(db, Hidden::Exclude)
        .await
        .unwrap()
        .into_iter()
        .map(|x| format!("{} - {}", x.artist, x.title))
        .collect::<Vec<_>>();
    let mut tracks = db::get_tracks(db, None)
        .await
        .unwrap()
        .into_iter()
        .map(|x| format!("{}. {} ({})", x.number, x.title, x.album))
        .collect::<Vec<_>>();
    artists.sort();
    albums.sort();
    tracks.sort();
    (artists, albums, tracks)
}

/// Scans the folder twice, then adds an artist that a music service knows,
/// checking the listings and the artist's sources along the way.
async fn scan_twice_then_add_sources(db: &LibraryDatabase) {
    // Search indexing writes under the config directory
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());

    let folder = music_folder();
    let expected = (
        vec!["Artist One".to_string(), "Artist Two".to_string()],
        vec![
            "Artist One - Album A".to_string(),
            "Artist Two - Album B".to_string(),
        ],
        vec![
            "1. First (Album A)".to_string(),
            "1. Third (Album B)".to_string(),
            "2. Second (Album A)".to_string(),
        ],
    );

    scan(db, folder.path()).await;
    assert_eq!(listings(db).await, expected);

    // Scanning again finds the same things instead of adding them twice
    scan(db, folder.path()).await;
    assert_eq!(listings(db).await, expected);

    let service = ApiSource::register("ScanTestApi", "ScanTestApi");
    let mut output = ScanOutput::new();
    output
        .add_artist("Artist Three", &Some(&Id::from("art-3")), service.clone())
        .await;
    output.update_database(db).await.unwrap();

    let artist = db::get_artists(db)
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.title == "Artist Three")
        .unwrap();
    assert_eq!(
        artist.api_sources,
        ApiSources::default()
            .with_source(ApiSource::library(), artist.id.into())
            .with_source(service, "art-3".into())
    );
}

/// The IDs of the library's local tracks that are missing.
async fn missing(db: &LibraryDatabase) -> Vec<u64> {
    db::get_local_track_files(db)
        .await
        .unwrap()
        .into_iter()
        .filter(|x| x.missing)
        .map(|x| x.id)
        .collect()
}

async fn track_count(db: &LibraryDatabase) -> usize {
    db::get_local_track_files(db).await.unwrap().len()
}

async fn add_scan_path(db: &LibraryDatabase, path: &Path) {
    db.insert("scan_locations")
        .value("origin", "LOCAL")
        .value("path", path.to_str().unwrap())
        .execute(&**db)
        .await
        .unwrap();
}

/// Moves `file` in `folder` aside into `aside`, or back when `back`.
fn move_file(folder: &Path, aside: &Path, file: &str, back: bool) {
    let (from, to) = (folder.join(file), aside.join(file));
    let (from, to) = if back { (to, from) } else { (from, to) };
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::rename(from, to).unwrap();
}

/// Files deleted from the scan path go missing and come back, an
/// unreachable or empty scan path marks nothing missing, a deleted folder
/// inside a scan path does, and long-missing tracks are purged.
/// `month_ago` is a time 31 days ago as `db` takes it.
async fn missing_files_come_and_go(db: &LibraryDatabase, month_ago: DatabaseValue) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());

    let folder = music_folder();
    let aside = tempfile::tempdir().unwrap();
    add_scan_path(db, folder.path()).await;
    scan(db, folder.path()).await;
    let (artists, albums, tracks) = listings(db).await;
    let ids = db::get_local_track_files(db)
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.id)
        .collect::<Vec<_>>();

    // The only track of Artist Two's album is deleted, so the album and the
    // artist drop out with it, but the track is still there by its ID
    let third = "Artist Two/Album B/01 Third.mp3";
    move_file(folder.path(), aside.path(), third, false);
    scan(db, folder.path()).await;
    assert_eq!(
        listings(db).await,
        (
            vec!["Artist One".to_string()],
            vec!["Artist One - Album A".to_string()],
            vec![
                "1. First (Album A)".to_string(),
                "2. Second (Album A)".to_string(),
            ],
        )
    );
    let gone = missing(db).await;
    assert_eq!(gone.len(), 1);
    assert_eq!(
        db::get_tracks(db, Some(&[gone[0].into()]))
            .await
            .unwrap()
            .len(),
        1
    );

    // Back where it was, it's the same track again
    move_file(folder.path(), aside.path(), third, true);
    scan(db, folder.path()).await;
    assert_eq!(
        listings(db).await,
        (artists.clone(), albums.clone(), tracks.clone())
    );
    assert_eq!(missing(db).await, Vec::<u64>::new());
    let ids_again = db::get_local_track_files(db)
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.id)
        .collect::<Vec<_>>();
    assert_eq!(ids_again, ids);

    // The whole scan path gone, as when its drive is unplugged, or an empty
    // folder in its place, as an unmounted share leaves, marks nothing
    let unplugged = aside.path().join("unplugged");
    std::fs::rename(folder.path(), &unplugged).unwrap();
    scan(db, folder.path()).await;
    assert_eq!(missing(db).await, Vec::<u64>::new());
    std::fs::create_dir(folder.path()).unwrap();
    scan(db, folder.path()).await;
    assert_eq!(missing(db).await, Vec::<u64>::new());
    assert_eq!(
        listings(db).await,
        (artists.clone(), albums.clone(), tracks.clone())
    );
    std::fs::remove_dir(folder.path()).unwrap();
    std::fs::rename(&unplugged, folder.path()).unwrap();

    // A folder deleted from a scan path that's there, as the folder watcher
    // scans it, takes its tracks with it
    let album_a = folder.path().join("Artist One/Album A");
    std::fs::rename(&album_a, aside.path().join("Album A")).unwrap();
    scan(db, &album_a).await;
    assert_eq!(missing(db).await.len(), 2);
    assert_eq!(listings(db).await.0, ["Artist Two"]);

    // Missing for longer than 30 days, they're purged with their album
    // and artist
    db.update("tracks")
        .value("missing_since", month_ago)
        .where_not_eq("missing_since", DatabaseValue::Null)
        .execute(&**db)
        .await
        .unwrap();
    scan(db, folder.path()).await;
    assert_eq!(missing(db).await, Vec::<u64>::new());
    assert_eq!(track_count(db).await, 1);
    assert_eq!(
        listings(db).await,
        (
            vec!["Artist Two".to_string()],
            vec!["Artist Two - Album B".to_string()],
            vec!["1. Third (Album B)".to_string()],
        )
    );
    assert_eq!(
        db::get_all_albums(db).await.unwrap().len(),
        1,
        "the emptied album is gone"
    );
}

/// The library ID of the album titled `title`.
async fn album_id(db: &LibraryDatabase, title: &str) -> u64 {
    db::get_all_albums(db)
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.title == title)
        .unwrap()
        .id
}

/// An album removed from the library only stays out of scans until its
/// files are let back in, and one removed with its files is gone from disk
/// and stays out without being missing.
async fn removed_items_stay_out_of_scans(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());

    let folder = music_folder();
    add_scan_path(db, folder.path()).await;
    scan(db, folder.path()).await;
    let everything = listings(db).await;

    // Removed from the library only, Album A's files stay and scans leave
    // them out
    let album_a = album_id(db, "Album A").await;
    let removal = moosicbox_library::item_removal(db, LibraryItemKind::Album, album_a)
        .await
        .unwrap();
    assert_eq!((removal.tracks.len(), removal.files().len()), (2, 2));
    let removed = moosicbox_library::remove_item(db, LibraryItemKind::Album, album_a, false)
        .await
        .unwrap();
    assert_eq!(
        (
            removed.removed.artists,
            removed.removed.albums,
            removed.removed.tracks,
            removed.files_deleted
        ),
        (1, 1, 2, 0)
    );
    let without_album_a = (
        vec!["Artist Two".to_string()],
        vec!["Artist Two - Album B".to_string()],
        vec!["1. Third (Album B)".to_string()],
    );
    assert_eq!(listings(db).await, without_album_a);
    assert!(
        folder
            .path()
            .join("Artist One/Album A/01 First.flac")
            .exists()
    );
    let excluded = db::get_excluded_files(db).await.unwrap();
    assert_eq!(excluded.len(), 2);

    scan(db, folder.path()).await;
    assert_eq!(listings(db).await, without_album_a);
    assert_eq!(missing(db).await, Vec::<u64>::new());

    // Let back in, its files come back with the next scan
    for file in &excluded {
        assert!(db::remove_excluded_file(db, file).await.unwrap());
    }
    scan(db, folder.path()).await;
    assert_eq!(listings(db).await, everything);

    // Removed with its files, Album B is gone from disk too, and scanning
    // doesn't find it missing
    let album_b = album_id(db, "Album B").await;
    let removed = moosicbox_library::remove_item(db, LibraryItemKind::Album, album_b, true)
        .await
        .unwrap();
    assert_eq!(removed.files_deleted, 1);
    assert_eq!(removed.files_not_deleted, Vec::<String>::new());
    assert!(
        !folder
            .path()
            .join("Artist Two/Album B/01 Third.mp3")
            .exists()
    );
    assert!(folder.path().join("Artist Two/Album B").exists());
    assert_eq!(
        db::get_excluded_files(db).await.unwrap(),
        Vec::<String>::new()
    );
    scan(db, folder.path()).await;
    assert_eq!(listings(db).await.0, ["Artist One"]);
    assert_eq!(missing(db).await, Vec::<u64>::new());
    assert_eq!(track_count(db).await, 2);
}

/// A downloaded video's file is the library's video, not music: scans leave
/// it out while a library video has it.
async fn downloaded_videos_stay_out_of_scans(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());

    let folder = music_folder();
    let file = folder.path().join("A_Channel/A_Video_v1.mp3");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::copy(folder.path().join("Artist Two/Album B/01 Third.mp3"), &file).unwrap();
    let video = db
        .insert("videos")
        .value("title", "A Video")
        .value("source", "LOCAL")
        .execute(&**db)
        .await
        .unwrap()
        .id()
        .and_then(|x| x.as_u64())
        .unwrap();
    assert!(
        db::video::set_video_file(db, video, file.to_str().unwrap())
            .await
            .unwrap()
    );

    add_scan_path(db, folder.path()).await;
    scan(db, folder.path()).await;
    assert_eq!(track_count(db).await, 3);

    // Once no video has it, it's music like any other file.
    db.update("videos")
        .value("file", DatabaseValue::Null)
        .where_eq("id", video)
        .execute(&**db)
        .await
        .unwrap();
    scan(db, folder.path()).await;
    assert_eq!(track_count(db).await, 4);
}

async fn sqlite() -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    LibraryDatabase::from(Arc::new(db))
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn scanning_a_folder_on_sqlite() {
    scan_twice_then_add_sources(&sqlite().await).await;
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn missing_files_on_sqlite() {
    missing_files_come_and_go(
        &sqlite().await,
        DatabaseValue::NowPlus(SqlInterval::from_days(-31)),
    )
    .await;
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn removed_items_on_sqlite() {
    removed_items_stay_out_of_scans(&sqlite().await).await;
}

#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn downloaded_videos_on_sqlite() {
    downloaded_videos_stay_out_of_scans(&sqlite().await).await;
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn downloaded_videos_on_postgres() {
    if let Some(db) = postgres("moosicbox_scan_videos").await {
        downloaded_videos_stay_out_of_scans(&db).await;
    }
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn removed_items_on_postgres() {
    if let Some(db) = postgres("moosicbox_scan_removed").await {
        removed_items_stay_out_of_scans(&db).await;
    }
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn scanning_a_folder_on_postgres() {
    if let Some(db) = postgres("moosicbox_scan_database").await {
        scan_twice_then_add_sources(&db).await;
    }
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn missing_files_on_postgres() {
    if let Some(db) = postgres("moosicbox_scan_missing").await {
        let month_ago = Utc::now() - TimeDelta::days(31);
        missing_files_come_and_go(&db, DatabaseValue::DateTime(month_ago.naive_utc())).await;
    }
}

/// A new, migrated `PostgreSQL` library database called `name`, or `None`
/// when `POSTGRES_TEST_URL` is unset.
async fn postgres(name: &str) -> Option<LibraryDatabase> {
    use switchy_database::Database;
    use switchy_database_connection::{Credentials, init_postgres_sqlx};

    let url = std::env::var("POSTGRES_TEST_URL").ok()?;
    let admin = Credentials::from_url(&url).unwrap();
    let creds = Credentials::new(
        admin.host().to_string(),
        admin.port(),
        name.to_string(),
        admin.user().to_string(),
        admin.password().map(ToString::to_string),
    );
    let admin = init_postgres_sqlx(admin).await.unwrap();
    admin
        .exec_raw(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await
        .unwrap();
    admin
        .exec_raw(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();

    let db: Box<dyn Database> = init_postgres_sqlx(creds).await.unwrap();
    moosicbox_schema::migrate_library_postgres(&*db)
        .await
        .unwrap();
    Some(LibraryDatabase::from(Arc::new(db)))
}
