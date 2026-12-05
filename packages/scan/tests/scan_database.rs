//! A local folder scanned into the library database, on `SQLite` and, when
//! `POSTGRES_TEST_URL` is set, on `PostgreSQL`.

#![cfg(feature = "local")]

use std::{path::Path, sync::Arc};

use moosicbox_library::db::{self, Hidden};
use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
use moosicbox_scan::{Scanner, event::ScanTask, local, output::ScanOutput};
use pretty_assertions::assert_eq;
use switchy_async::util::CancellationToken;
use switchy_database::profiles::LibraryDatabase;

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

#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn scanning_a_folder_on_sqlite() {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    let db = LibraryDatabase::from(Arc::new(db));

    scan_twice_then_add_sources(&db).await;
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[test_log::test(switchy_async::test)]
#[serial_test::serial]
async fn scanning_a_folder_on_postgres() {
    use switchy_database::Database;
    use switchy_database_connection::{Credentials, init_postgres_sqlx};

    let Ok(url) = std::env::var("POSTGRES_TEST_URL") else {
        return;
    };
    let name = "moosicbox_scan_database";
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
    let db = LibraryDatabase::from(Arc::new(db));

    scan_twice_then_add_sources(&db).await;
}
