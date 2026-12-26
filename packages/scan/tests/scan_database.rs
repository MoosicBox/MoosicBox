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

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use moosicbox_date_utils::chrono::{TimeDelta, Utc};
use moosicbox_library::{
    db::{self, Hidden},
    models::LibraryItemKind,
};
use moosicbox_music_api::MusicApis;
use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
use moosicbox_scan::{
    ScanOrigin, Scanner,
    event::ScanTask,
    local::{self, ScanItem},
    output::ScanOutput,
    report::ScanIssueKind,
};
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

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../audio_pipeline/test_fixtures")
        .join(name)
}

/// Copies the MP3 fixture to `file` in `folder`.
fn add_mp3(folder: &Path, file: impl AsRef<Path>) {
    let path = folder.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::copy(fixture("sine_44100_stereo_cbr320.mp3"), path).unwrap();
}

/// The files of the library's local tracks that aren't missing, inside
/// `folder`.
async fn files(db: &LibraryDatabase, folder: &Path) -> Vec<String> {
    let mut files = db::get_local_track_files(db)
        .await
        .unwrap()
        .into_iter()
        .filter(|x| !x.missing)
        .map(|x| {
            let file = Path::new(&x.file);
            let file = file.strip_prefix(folder).unwrap_or(file);
            file.to_str().unwrap().to_string()
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

/// What scans left out, inside `folder`.
async fn issues(db: &LibraryDatabase, folder: &Path) -> Vec<(String, ScanIssueKind)> {
    let folder = format!("{}/", folder.display());
    let mut issues = moosicbox_scan::db::get_scan_issues(db, 1000)
        .await
        .unwrap()
        .into_iter()
        .map(|x| {
            assert!(!x.reason.is_empty());
            (x.path.replace(&folder, ""), x.kind)
        })
        .collect::<Vec<_>>();
    // Databases sort text in different ways
    issues.sort_by(|a, b| a.0.cmp(&b.0));
    issues
}

/// Every good file is saved whatever is next to it, files are chosen by
/// their extension, and bad ones are kept with why until they're mended.
/// A music service that can't be scanned doesn't stop the local files.
async fn bad_files_dont_stop_a_scan(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());

    let dir = music_folder();
    let folder = dir.path();
    let album = folder.join("Artist One/Album A");
    add_mp3(folder, "Artist One/Album A/03 LOUD.MP3");
    add_mp3(folder, "Artist One/Album A/._04 Mac.mp3");
    add_mp3(folder, "Artist One/Album A/05 Half.mp3.part");
    add_mp3(folder, "Artist One/Album A/06 Sheet.flac.cue");
    add_mp3(folder, ".Trash/07 Deleted.mp3");
    add_mp3(folder, "00 At the top.mp3");
    std::fs::write(album.join("08 Broken.flac"), "not music").unwrap();
    std::fs::write(album.join("09 Broken.m4a"), "").unwrap();

    let mut good = vec![
        "00 At the top.mp3",
        "Artist One/Album A/01 First.flac",
        "Artist One/Album A/02 Second.flac",
        "Artist One/Album A/03 LOUD.MP3",
        "Artist Two/Album B/01 Third.mp3",
    ];
    let mut bad = vec![
        (
            "Artist One/Album A/08 Broken.flac".to_string(),
            ScanIssueKind::Failed,
        ),
        (
            "Artist One/Album A/09 Broken.m4a".to_string(),
            ScanIssueKind::Failed,
        ),
    ];
    // Not every filesystem takes names that aren't UTF-8
    #[cfg(target_os = "linux")]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

        add_mp3(folder, OsStr::from_bytes(b"Zo\xEB/10 Latin.mp3"));
        std::fs::write(folder.join(OsStr::from_bytes(b"n\xFFtes.txt")), "").unwrap();
        bad.push(("Zo\\xEB/10 Latin.mp3".to_string(), ScanIssueKind::Skipped));
    }

    let service = ApiSource::register("ScanTestExpired", "ScanTestExpired");
    let expired = ScanOrigin::from(&service);
    moosicbox_scan::db::enable_scan_origin(db, &expired)
        .await
        .unwrap();
    add_scan_path(db, folder).await;
    let report = moosicbox_scan::run_scan(
        Some(vec![expired.clone(), ScanOrigin::Local]),
        db,
        MusicApis::default(),
    )
    .await
    .unwrap();

    assert_eq!(files(db, folder).await, good);
    assert_eq!(issues(db, folder).await, bad);
    assert_eq!(
        (report.scanned, report.skipped(), report.failed()),
        (good.len(), bad.len() - 2, 2)
    );
    assert_eq!(report.issues.len(), bad.len());
    let first = moosicbox_scan::db::get_scan_issues(db, 1).await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(
        moosicbox_scan::db::count_scan_issues(db).await.unwrap(),
        bad.len() as u64
    );
    assert_eq!(
        report
            .failed_origins
            .into_iter()
            .map(|x| x.origin)
            .collect::<Vec<_>>(),
        [expired]
    );

    // Mended, a file is in the library, whichever folder around it is
    // scanned. What's wrong elsewhere is still known
    add_mp3(folder, "Artist One/Album A/11 New.mp3");
    std::fs::copy(
        fixture("sine_s16_44100_stereo.flac"),
        album.join("08 Broken.flac"),
    )
    .unwrap();
    scan(db, &album).await;
    good.insert(4, "Artist One/Album A/08 Broken.flac");
    good.insert(5, "Artist One/Album A/11 New.mp3");
    bad.remove(0);
    assert_eq!(files(db, folder).await, good);
    assert_eq!(issues(db, folder).await, bad);

    // A track whose file breaks is still in the library
    std::fs::write(album.join("01 First.flac"), "not music").unwrap();
    scan(db, folder).await;
    assert_eq!(files(db, folder).await, good);
    assert_eq!(issues(db, folder).await.len(), bad.len() + 1);
}

/// Music isn't left out for a name that starts with a dot, and tracks that
/// are in the library already stay whatever their files are called.
async fn dotted_names_stay(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    let dotted = [
        ".38 Special/Tour de Force/01 If I'd Been the One.mp3",
        "Britney/Singles/...Baby One More Time.mp3",
        "Metallica/...And Justice for All/01 Blackened.mp3",
        "Someone/Album/.hidden.mp3",
    ];
    for file in dotted {
        add_mp3(folder, file);
    }
    // In the library from before scans left these names out
    let left_out = [
        ".Trash/Artist/Album/01 Binned.mp3",
        "Someone/Album/02 Copy.mp3.bak",
        "Someone/Album/._03 Mac.mp3",
    ];
    for (i, file) in left_out.iter().enumerate() {
        add_mp3(folder, format!("Someone/Album/1{i} Old.mp3"));
        std::fs::create_dir_all(folder.join(file).parent().unwrap()).unwrap();
    }
    add_scan_path(db, folder).await;
    scan(db, folder).await;
    for (i, file) in left_out.iter().enumerate() {
        let old = folder.join(format!("Someone/Album/1{i} Old.mp3"));
        std::fs::rename(&old, folder.join(file)).unwrap();
        db.update("tracks")
            .value("file", folder.join(file).to_str().unwrap())
            .where_eq("file", old.to_str().unwrap())
            .execute(&**db)
            .await
            .unwrap();
    }

    let mut everything = dotted
        .into_iter()
        .chain(left_out)
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    everything.sort();
    let mut skipped = left_out
        .into_iter()
        .map(|file| (file.to_string(), ScanIssueKind::Skipped))
        .collect::<Vec<_>>();
    skipped.sort_by(|a, b| a.0.cmp(&b.0));
    for _ in 0..2 {
        scan(db, folder).await;
        assert_eq!(missing(db).await, Vec::<u64>::new());
        assert_eq!(files(db, folder).await, everything);
        assert_eq!(issues(db, folder).await, skipped);
    }

    // Really deleted, they go missing like any other
    std::fs::remove_file(folder.join(left_out[0])).unwrap();
    std::fs::remove_file(folder.join(dotted[0])).unwrap();
    scan(db, folder).await;
    assert_eq!(missing(db).await.len(), 2);
}

/// A scan path that's gone or empty, as when its drive isn't mounted, is in
/// the report, and what's known about the files in it is kept.
async fn an_unmounted_scan_path_is_reported(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let dir = tempfile::tempdir().unwrap();
    let (folder, unmounted) = (dir.path().join("Music"), dir.path().join("Unmounted"));
    add_mp3(&folder, "Artist/Album/01 Song.mp3");
    std::fs::write(folder.join("Artist/Broken.flac"), "not music").unwrap();
    add_scan_path(db, &folder).await;
    scan(db, &folder).await;
    let broken = ("Artist/Broken.flac".to_string(), ScanIssueKind::Failed);
    assert_eq!(issues(db, &folder).await, vec![broken.clone()]);

    let root = folder.to_str().unwrap().to_string();
    let known = [(root.clone(), ScanIssueKind::Failed), broken.clone()];
    std::fs::rename(&folder, &unmounted).unwrap();
    for empty in [false, true] {
        if empty {
            std::fs::create_dir(&folder).unwrap();
        }
        let report =
            moosicbox_scan::run_scan(Some(vec![ScanOrigin::Local]), db, MusicApis::default())
                .await
                .unwrap();
        assert_eq!((report.scanned, report.failed()), (0, 1));
        assert!(report.issues.contains_key(&root));
        assert_eq!(issues(db, &folder).await, known);
        assert_eq!(files(db, &folder).await, ["Artist/Album/01 Song.mp3"]);
    }

    std::fs::remove_dir(&folder).unwrap();
    std::fs::rename(&unmounted, &folder).unwrap();
    scan(db, &folder.join("Artist")).await;
    assert_eq!(issues(db, &folder).await, [broken]);
}

/// What was read is saved even when what was left out can't be.
async fn unsaved_issues_dont_lose_music(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let dir = music_folder();
    std::fs::write(dir.path().join("Broken.flac"), "not music").unwrap();
    add_scan_path(db, dir.path()).await;
    db.exec_raw("DROP TABLE scan_issues").await.unwrap();
    scan(db, dir.path()).await;
    assert_eq!(track_count(db).await, 3);
}

/// A file with no folders above it to name its album and artist is scanned,
/// and covers of nobody knows what are errors.
async fn a_file_without_folders_is_scanned(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let folder = tempfile::tempdir().unwrap();
    add_mp3(folder.path(), "01 Alone.mp3");
    let metadata = std::fs::metadata(folder.path().join("01 Alone.mp3")).unwrap();

    let before = std::env::current_dir().unwrap();
    std::env::set_current_dir(folder.path()).unwrap();
    let scanner = Scanner::new(ScanTask::Local { paths: vec![] });
    let result = local::scan_items(
        vec![
            ScanItem::Track {
                path: "01 Alone.mp3".into(),
                metadata: metadata.clone(),
                track: None,
            },
            ScanItem::AlbumCover {
                path: "cover.jpg".into(),
                metadata: metadata.clone(),
                album: None,
            },
            ScanItem::ArtistCover {
                path: "artist.jpg".into(),
                metadata,
                artist: None,
            },
        ],
        db,
        CancellationToken::new(),
        scanner.clone(),
    )
    .await;
    std::env::set_current_dir(before).unwrap();

    result.unwrap();
    assert_eq!(files(db, folder.path()).await, ["01 Alone.mp3"]);
    assert_eq!(
        scanner.report().issues.into_keys().collect::<Vec<_>>(),
        ["artist.jpg", "cover.jpg"]
    );
}

/// Links are followed to files and folders that aren't scanned anyway, once
/// each, and what's behind one that leads nowhere doesn't go missing.
#[cfg(unix)]
async fn links_are_followed_once(db: &LibraryDatabase) {
    use std::os::unix::fs::symlink;

    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (folder, outside) = (dir.path(), other.path());

    add_mp3(folder, "Real/01 Song.mp3");
    add_mp3(outside, "Drive/Album/02 Far.mp3");
    add_mp3(outside, "Single/03 Single.mp3");
    std::fs::copy(
        fixture("sine_44100_stereo_cbr320.mp3"),
        outside.join("blob"),
    )
    .unwrap();

    let single = outside.join("Single/03 Single.mp3");
    for (target, link) in [
        // What's in the scan path is scanned where it is
        (folder.join("Real"), folder.join("A link")),
        (folder.join("Real/01 Song.mp3"), folder.join("Again.mp3")),
        // Loops: up in the scan path, in what a link leads to, and to itself
        (folder.to_path_buf(), folder.join("Real/up")),
        (outside.join("Drive"), outside.join("Drive/Album/round")),
        ("itself".into(), folder.join("itself")),
        // The same folder and file through two links each
        (outside.join("Drive"), folder.join("Drive 1")),
        (outside.join("Drive"), folder.join("Drive 2")),
        (single.clone(), folder.join("Single 1.mp3")),
        (single, folder.join("Single 2.mp3")),
        // Only the link has a music file's name
        (outside.join("blob"), folder.join("Stored.mp3")),
    ] {
        symlink(target, link).unwrap();
    }

    let expected = [
        "Drive 1/Album/02 Far.mp3",
        "Real/01 Song.mp3",
        "Single 1.mp3",
        "Stored.mp3",
    ];
    add_scan_path(db, folder).await;
    scan(db, folder).await;
    assert_eq!(files(db, folder).await, expected);
    assert_eq!(
        issues(db, folder).await,
        [("itself".to_string(), ScanIssueKind::Failed)]
    );

    // Scanned on its own, as when it's new, a link leads to the same
    scan(db, &folder.join("A link")).await;
    scan(db, &folder.join("Drive 1")).await;
    assert_eq!(files(db, folder).await, expected);

    // A drive that isn't mounted is gone, or an empty folder
    std::fs::rename(outside.join("Drive"), outside.join("Unmounted")).unwrap();
    for scanned in [
        folder,
        &folder.join("Drive 1"),
        &folder.join("Drive 1/Album"),
    ] {
        scan(db, scanned).await;
        assert_eq!(files(db, folder).await, expected);
    }
    std::fs::create_dir(outside.join("Drive")).unwrap();
    for scanned in [
        folder,
        &folder.join("Drive 1"),
        &folder.join("Drive 1/Album"),
    ] {
        scan(db, scanned).await;
        assert_eq!(files(db, folder).await, expected);
    }

    // A link that's deleted takes its tracks with it
    std::fs::remove_file(folder.join("Drive 1")).unwrap();
    std::fs::remove_file(folder.join("Drive 2")).unwrap();
    scan(db, folder).await;
    assert_eq!(files(db, folder).await, expected[1..]);
}

/// Links up to a folder around the scan path, or around what they're in,
/// aren't followed: they'd take in the whole disk.
#[cfg(unix)]
async fn links_up_are_skipped(db: &LibraryDatabase) {
    use std::os::unix::fs::symlink;

    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let dir = tempfile::tempdir().unwrap();
    let (folder, shelf) = (dir.path().join("Music"), dir.path().join("Outside/Shelf"));
    add_mp3(&folder, "Artist/Album/01 Song.mp3");
    add_mp3(&shelf, "Album/02 Linked.mp3");
    add_mp3(&shelf, "Other/03 Not asked for.mp3");
    symlink(dir.path(), folder.join("z:")).unwrap();
    symlink(shelf.join("Album"), folder.join("Linked")).unwrap();
    symlink(&shelf, shelf.join("Album/up")).unwrap();

    add_scan_path(db, &folder).await;
    for scanned in [&folder, &folder.join("z:"), &folder.join("Linked")] {
        scan(db, scanned).await;
        assert_eq!(
            files(db, &folder).await,
            ["Artist/Album/01 Song.mp3", "Linked/02 Linked.mp3"]
        );
        assert_eq!(
            issues(db, &folder).await,
            [
                ("Linked/up".to_string(), ScanIssueKind::Skipped),
                ("z:".to_string(), ScanIssueKind::Skipped),
            ]
        );
    }
}

/// A track whose file a scan gets to another way, as the links to it or the
/// scan paths change, is still the same track.
#[cfg(unix)]
async fn relinked_tracks_stay_the_same(db: &LibraryDatabase) {
    use std::os::unix::fs::symlink;

    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (folder, drive) = (dir.path(), &other.path().canonicalize().unwrap());
    add_mp3(folder, "Artist/Album/01 Song.mp3");
    add_mp3(drive, "Artist/Far/02 Far.mp3");
    symlink(drive, folder.join("usb")).unwrap();
    add_scan_path(db, folder).await;
    scan(db, folder).await;
    let ids = async || {
        db::get_local_track_files(db)
            .await
            .unwrap()
            .into_iter()
            .map(|x| (x.id, x.missing))
            .collect::<Vec<_>>()
    };
    let known = ids().await;
    assert_eq!(known.len(), 2);

    // Another link to the same place comes first
    symlink(drive, folder.join("a link")).unwrap();
    scan(db, folder).await;
    let song = "Artist/Album/01 Song.mp3";
    assert_eq!(
        files(db, folder).await,
        [song, "a link/Artist/Far/02 Far.mp3"]
    );
    assert_eq!(ids().await, known);

    // The place itself becomes a scan path. Until it's scanned, its tracks
    // are in no place that is
    add_scan_path(db, drive).await;
    scan(db, folder).await;
    assert_eq!(files(db, folder).await, [song]);
    scan(db, drive).await;
    assert_eq!(files(db, drive).await.len(), 2);
    assert!(
        files(db, drive)
            .await
            .contains(&"Artist/Far/02 Far.mp3".to_string())
    );
    assert_eq!(ids().await, known);
}

/// Tracks reached through a link are the same ones when the folder it leads
/// to becomes a scan path, also when some of that is in the library already.
#[cfg(unix)]
async fn relinked_tracks_join_ones_already_there(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (folder, drive) = (dir.path(), &other.path().canonicalize().unwrap());
    add_mp3(folder, "Artist/Album/01 Song.mp3");
    add_mp3(drive, "Artist/Far/02 Far.mp3");
    std::os::unix::fs::symlink(drive, folder.join("usb")).unwrap();
    add_scan_path(db, folder).await;
    scan(db, folder).await;
    let ids = async || {
        db::get_local_track_files(db)
            .await
            .unwrap()
            .into_iter()
            .map(|x| (x.id, x.missing))
            .collect::<Vec<_>>()
    };
    let mut known = ids().await;
    assert_eq!(known.len(), 2);

    // One folder is scanned first, as after a download or by the watcher
    add_scan_path(db, drive).await;
    add_mp3(drive, "Artist/New/03 New.mp3");
    scan(db, &drive.join("Artist/New")).await;
    let with_new = ids().await;
    assert_eq!(with_new[..2], known);
    known = with_new;
    assert_eq!(known.len(), 3);

    scan(db, drive).await;
    assert_eq!(ids().await, known);
    scan(db, folder).await;
    assert_eq!(ids().await, known);
    let files = files(db, drive).await;
    for file in ["Artist/Far/02 Far.mp3", "Artist/New/03 New.mp3"] {
        assert!(files.contains(&file.to_string()), "{files:?}");
    }
}

/// Adding a folder behind a link as a scan path leaves the rest of what's
/// behind the link in the library, and so does no longer following a link.
#[cfg(unix)]
async fn a_scan_path_behind_a_link_hides_nothing(db: &LibraryDatabase) {
    use std::os::unix::fs::symlink;

    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (folder, usb) = (dir.path(), other.path().canonicalize().unwrap().join("usb"));
    add_mp3(folder, "Artist/Album/01 Song.mp3");
    add_mp3(&usb, "Artist/Far/02 Far.mp3");
    add_mp3(&usb, "Extra/Some/03 Extra.mp3");
    symlink(&usb, folder.join("usb")).unwrap();
    add_scan_path(db, folder).await;
    scan(db, folder).await;
    let ids = async || {
        db::get_local_track_files(db)
            .await
            .unwrap()
            .into_iter()
            .map(|x| (x.id, x.missing))
            .collect::<Vec<_>>()
    };
    let known = ids().await;
    assert_eq!(known.len(), 3);

    let extra = usb.join("Extra");
    add_scan_path(db, &extra).await;
    scan(db, folder).await;
    let kept = ["Artist/Album/01 Song.mp3", "usb/Artist/Far/02 Far.mp3"];
    assert_eq!(files(db, folder).await, kept);
    assert_eq!(issues(db, folder).await, []);
    scan(db, &extra).await;
    assert_eq!(ids().await, known);
    assert_eq!(files(db, &extra).await[2], "Some/03 Extra.mp3");

    // The link leads up now, so it isn't followed, on purpose
    std::fs::remove_file(folder.join("usb")).unwrap();
    symlink(dir.path().parent().unwrap(), folder.join("usb")).unwrap();
    for scanned in [folder, &folder.join("usb"), &folder.join("usb/Artist")] {
        scan(db, scanned).await;
        assert_eq!(ids().await, known);
    }
}

/// A track in a folder scans leave out for its name stays while that folder
/// can't be read.
#[cfg(unix)]
async fn unreadable_junk_stays(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let dir = music_folder();
    let folder = dir.path();
    add_scan_path(db, folder).await;
    scan(db, folder).await;
    let old = folder.join("Artist Two/Album B/01 Third.mp3");
    let junk = folder.join(".Trash-1000");
    db.update("tracks")
        .value("file", junk.join("01 Third.mp3").to_str().unwrap())
        .where_eq("file", old.to_str().unwrap())
        .execute(&**db)
        .await
        .unwrap();
    std::fs::remove_file(old).unwrap();

    // It leads to itself, which fails even for root, unlike permissions
    std::os::unix::fs::symlink(&junk, &junk).unwrap();
    scan(db, folder).await;
    assert_eq!(missing(db).await, Vec::<u64>::new());

    std::fs::remove_file(&junk).unwrap();
    scan(db, folder).await;
    assert_eq!(missing(db).await.len(), 1);
}

/// Two tracks with the same details whose files turn out to be the same one
/// don't both get its new path, which the library can't have.
#[cfg(unix)]
async fn two_tracks_of_one_file_dont_fail_a_scan(db: &LibraryDatabase) {
    use std::os::unix::fs::symlink;

    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (folder, drive) = (dir.path(), other.path());
    add_mp3(drive, "Artist/Album/01 Song.mp3");
    add_mp3(folder, "copy/Artist/Album/01 Song.mp3");
    symlink(drive, folder.join("drive")).unwrap();
    add_scan_path(db, folder).await;
    scan(db, folder).await;
    assert_eq!(track_count(db).await, 2);

    std::fs::remove_dir_all(folder.join("copy")).unwrap();
    symlink(drive, folder.join("copy")).unwrap();
    symlink(drive, folder.join("a link")).unwrap();
    scan(db, folder).await;
    assert_eq!(files(db, folder).await, ["a link/Artist/Album/01 Song.mp3"]);
    assert_eq!(track_count(db).await, 2);
}

/// Tracks on a drive that's mounted in a scan path, and is a scan path of its
/// own, stay while it's away.
async fn a_nested_drive_away_keeps_its_tracks(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let (dir, aside) = (music_folder(), tempfile::tempdir().unwrap());
    let folder = dir.path();
    let drive = folder.join("usb");
    add_mp3(&drive, "Artist/Album/01 Song.mp3");
    std::fs::write(drive.join("Broken.flac"), "not music").unwrap();
    add_scan_path(db, folder).await;
    add_scan_path(db, &drive).await;
    scan(db, folder).await;
    let everything = files(db, folder).await;
    assert_eq!(everything.len(), 4);
    let broken = ("usb/Broken.flac".to_string(), ScanIssueKind::Failed);
    assert_eq!(issues(db, folder).await, vec![broken.clone()]);

    let unmounted = aside.path().join("usb");
    std::fs::rename(&drive, &unmounted).unwrap();
    for empty in [false, true] {
        if empty {
            std::fs::create_dir(&drive).unwrap();
        }
        scan(db, folder).await;
        assert_eq!(files(db, folder).await, everything);
        assert_eq!(
            issues(db, folder).await,
            [("usb".to_string(), ScanIssueKind::Failed), broken.clone()]
        );
    }

    // What's deleted from the drive itself still goes missing
    std::fs::remove_dir(&drive).unwrap();
    std::fs::rename(&unmounted, &drive).unwrap();
    std::fs::remove_dir_all(drive.join("Artist")).unwrap();
    scan(db, folder).await;
    assert_eq!(files(db, folder).await.len(), 3);
    assert_eq!(issues(db, folder).await, [broken]);
}

/// Covers behind a link whose drive is away stay, and really deleted ones go.
#[cfg(unix)]
async fn covers_out_of_reach_stay(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (folder, outside) = (dir.path(), other.path());
    let drive = outside.join("Drive");

    // The artist has an album on the drive, and another that's in both
    // places. Their picture is in both, as only the folder of the track that's
    // read first is searched for it
    add_mp3(&drive, "Artist/Far/01 Far.mp3");
    add_mp3(&drive, "Artist/Split/01 One.mp3");
    for picture in ["Far/artist.jpg", "Split/artist.jpg", "Split/cover.jpg"] {
        std::fs::write(drive.join("Artist").join(picture), "a picture").unwrap();
    }
    std::os::unix::fs::symlink(&drive, folder.join("Drive")).unwrap();
    add_scan_path(db, folder).await;
    scan(db, folder).await;
    add_mp3(folder, "Artist/Split/02 Two.mp3");

    let covers = async || {
        let artist = db::get_artists(db).await.unwrap().remove(0);
        let split = db::get_all_albums(db)
            .await
            .unwrap()
            .into_iter()
            .find(|x| x.title == "Split")
            .unwrap();
        [artist.cover, split.artwork]
    };
    let known = covers().await;
    assert!(known.iter().all(Option::is_some), "{known:?}");

    std::fs::rename(&drive, outside.join("Unmounted")).unwrap();
    scan(db, folder).await;
    assert_eq!(covers().await, known);
    std::fs::create_dir(&drive).unwrap();
    scan(db, folder).await;
    assert_eq!(covers().await, known);

    std::fs::remove_dir(&drive).unwrap();
    std::fs::rename(outside.join("Unmounted"), &drive).unwrap();
    std::fs::remove_file(drive.join("Artist/Far/artist.jpg")).unwrap();
    std::fs::remove_file(drive.join("Artist/Split/artist.jpg")).unwrap();
    std::fs::remove_file(drive.join("Artist/Split/cover.jpg")).unwrap();
    scan(db, folder).await;
    assert_eq!(covers().await, [None, None]);
}

/// The only album's artwork, date and folder, and its artist's cover.
async fn album_details(db: &LibraryDatabase) -> [Option<String>; 4] {
    let albums = db::get_all_albums(db).await.unwrap();
    let artists = db::get_artists(db).await.unwrap();
    assert_eq!((albums.len(), artists.len()), (1, 1));
    [
        albums[0].artwork.clone(),
        albums[0].date_released.clone(),
        albums[0].directory.clone(),
        artists[0].cover.clone(),
    ]
}

/// Scans that don't know an album's pictures and date keep them, and
/// pictures deleted from disk go.
async fn what_isnt_known_is_kept(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Music");
    let album = folder.join("Artist/Album");
    add_mp3(&folder, "Artist/Album/01 Song.mp3");
    let (cover, artist_cover) = (album.join("cover.jpg"), album.join("artist.jpg"));
    std::fs::write(&cover, "a picture").unwrap();
    std::fs::write(&artist_cover, "a picture").unwrap();

    add_scan_path(db, &folder).await;
    scan(db, &folder).await;
    db.update("albums")
        .value("date_released", "2020-01-02")
        .execute(&**db)
        .await
        .unwrap();
    let text = |path: &Path| Some(path.to_str().unwrap().to_string());
    let known = [
        text(&cover),
        Some("2020-01-02".to_string()),
        text(&album),
        text(&artist_cover),
    ];
    scan(db, &folder).await;
    assert_eq!(album_details(db).await, known);

    // A music service has the album too, along with one whose date it
    // knows. The second time, the pictures are out of reach with their drive
    let unplugged = dir.path().join("Unplugged");
    for plugged_in in [true, false] {
        if !plugged_in {
            std::fs::rename(&folder, &unplugged).unwrap();
        }
        let service = ApiSource::register("ScanTestPartial", "ScanTestPartial");
        let mut output = ScanOutput::new();
        let artist = output.add_artist("Artist", &None, service.clone()).await;
        for (title, date) in [("Album", None), ("Another", Some("2021-01-01".to_string()))] {
            artist
                .write()
                .await
                .add_album(title, &date, None, &None, service.clone())
                .await;
        }
        let results = output.update_database(db).await.unwrap();
        assert_eq!(
            results
                .albums
                .iter()
                .map(|x| (x.title.as_str(), x.date_released.as_deref()))
                .collect::<Vec<_>>(),
            [("Another", Some("2021-01-01"))]
        );
        db.delete("albums")
            .where_eq("title", "Another")
            .execute(&**db)
            .await
            .unwrap();
        assert_eq!(album_details(db).await, known);
    }
    std::fs::rename(&unplugged, &folder).unwrap();

    std::fs::remove_file(&cover).unwrap();
    std::fs::remove_file(&artist_cover).unwrap();
    scan(db, &folder).await;
    let [_, date, directory, _] = known;
    assert_eq!(album_details(db).await, [None, date, directory, None]);
}

/// How many artists, albums and tracks a search for `query` finds.
fn found(query: &str) -> usize {
    moosicbox_search::search_global_search_index(query, 0, 10)
        .unwrap()
        .len()
}

/// A removed scan path's tracks go missing, but for those another scan path
/// has, and are back once it's added and scanned again.
async fn a_removed_folder_takes_its_tracks(db: &LibraryDatabase) {
    let config = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(config.path().to_path_buf());
    let dir = music_folder();
    let folder = dir.path();
    std::fs::write(folder.join("Artist One/Broken.flac"), "not music").unwrap();
    std::fs::write(folder.join("Artist Two/Broken.flac"), "not music").unwrap();
    let kept = folder.join("Artist Two");
    let path = folder.to_str().unwrap();
    add_scan_path(db, folder).await;
    add_scan_path(db, &kept).await;
    scan(db, folder).await;
    let everything = listings(db).await;
    assert_ne!(found("Second"), 0);

    // Only what no other scan path has is counted before it's removed
    let leaving = moosicbox_scan::missing::tracks_only_in(db, folder)
        .await
        .unwrap();
    assert_eq!(leaving.len(), 2);
    moosicbox_scan::remove_scan_path(db, path).await.unwrap();

    assert_eq!(
        moosicbox_scan::get_scan_paths(db).await.unwrap(),
        [kept.to_str().unwrap()]
    );
    assert_eq!(files(db, folder).await, ["Artist Two/Album B/01 Third.mp3"]);
    assert_eq!(listings(db).await.0, ["Artist Two"]);
    assert_eq!(found("Second"), 0);
    assert_ne!(found("Third"), 0);
    assert_eq!(
        issues(db, folder).await,
        [("Artist Two/Broken.flac".to_string(), ScanIssueKind::Failed)]
    );
    // They're purged after the usual time, not now
    assert_eq!(missing(db).await.len(), 2);
    scan(db, &kept).await;
    assert_eq!(missing(db).await.len(), 2);

    add_scan_path(db, folder).await;
    scan(db, folder).await;
    assert_eq!(listings(db).await, everything);
    assert_ne!(found("Second"), 0);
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

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn bad_files_on_sqlite() {
    bad_files_dont_stop_a_scan(&sqlite().await).await;
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn dotted_names_on_sqlite() {
    dotted_names_stay(&sqlite().await).await;
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn an_unmounted_scan_path_on_sqlite() {
    an_unmounted_scan_path_is_reported(&sqlite().await).await;
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn unsaved_issues_on_sqlite() {
    unsaved_issues_dont_lose_music(&sqlite().await).await;
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn a_file_without_folders_on_sqlite() {
    a_file_without_folders_is_scanned(&sqlite().await).await;
}

#[cfg(all(unix, feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn links_on_sqlite() {
    links_are_followed_once(&sqlite().await).await;
}

#[cfg(all(unix, feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn links_up_on_sqlite() {
    links_up_are_skipped(&sqlite().await).await;
}

#[cfg(all(unix, feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn relinked_tracks_on_sqlite() {
    relinked_tracks_stay_the_same(&sqlite().await).await;
}

#[cfg(all(unix, feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn relinked_tracks_with_ones_already_there_on_sqlite() {
    relinked_tracks_join_ones_already_there(&sqlite().await).await;
}

#[cfg(all(unix, feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn a_scan_path_behind_a_link_on_sqlite() {
    a_scan_path_behind_a_link_hides_nothing(&sqlite().await).await;
}

#[cfg(all(unix, feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn unreadable_junk_on_sqlite() {
    unreadable_junk_stays(&sqlite().await).await;
}

#[cfg(all(unix, feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn two_tracks_of_one_file_on_sqlite() {
    two_tracks_of_one_file_dont_fail_a_scan(&sqlite().await).await;
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn a_nested_drive_on_sqlite() {
    a_nested_drive_away_keeps_its_tracks(&sqlite().await).await;
}

#[cfg(all(unix, feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn covers_out_of_reach_on_sqlite() {
    covers_out_of_reach_stay(&sqlite().await).await;
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn unknown_details_on_sqlite() {
    what_isnt_known_is_kept(&sqlite().await).await;
}

#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn removed_folders_on_sqlite() {
    a_removed_folder_takes_its_tracks(&sqlite().await).await;
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn bad_files_on_postgres() {
    if let Some(db) = postgres("moosicbox_scan_bad_files").await {
        bad_files_dont_stop_a_scan(&db).await;
    }
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn unknown_details_on_postgres() {
    if let Some(db) = postgres("moosicbox_scan_unknown").await {
        what_isnt_known_is_kept(&db).await;
    }
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[cfg(all(feature = "flac", feature = "mp3"))]
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn removed_folders_on_postgres() {
    if let Some(db) = postgres("moosicbox_scan_removed_folder").await {
        a_removed_folder_takes_its_tracks(&db).await;
    }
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
