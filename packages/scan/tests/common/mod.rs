//! What the scan tests share: libraries, and music files made for them.

// Not every test uses all of it
#![allow(dead_code)]

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

use moosicbox_scan::{Scanner, event::ScanTask, local};
use switchy_async::util::CancellationToken;
use switchy_database::profiles::LibraryDatabase;

/// The tags of a generated music file.
#[derive(Clone, Copy)]
pub struct Tags<'a> {
    pub artist: &'a str,
    pub album: &'a str,
    pub title: &'a str,
    pub number: usize,
}

/// Writes an MP3 file with `tags` and `frames` frames of sound, about 26 ms
/// each, to `path`.
pub fn write_mp3(path: &Path, tags: Tags<'_>, frames: usize) {
    let Tags {
        artist,
        album,
        title,
        number,
    } = tags;
    let mut fields = vec![];
    for (name, value) in [
        ("TIT2", title),
        ("TALB", album),
        ("TPE1", artist),
        ("TPE2", artist),
        ("TRCK", &number.to_string()),
    ] {
        fields.extend(name.as_bytes());
        fields.extend(u32::try_from(value.len() + 1).unwrap().to_be_bytes());
        fields.extend([0, 0, 0]);
        fields.extend(value.as_bytes());
    }

    // An ID3v2.3 tag, whose size has seven bits a byte
    let mut file = b"ID3\x03\x00\x00".to_vec();
    file.extend([21, 14, 7, 0].map(|x| u8::try_from((fields.len() >> x) & 0x7F).unwrap()));
    file.extend(fields);
    write_sound(path, file, frames);
}

/// Writes an MP3 file without tags and with `frames` frames of sound to `path`.
pub fn write_untagged_mp3(path: &Path, frames: usize) {
    write_sound(path, vec![], frames);
}

/// Writes `file` with `frames` frames of sound after it to `path`, as of an hour ago:
/// scans read a file that was just changed again.
fn write_sound(path: &Path, mut file: Vec<u8>, frames: usize) {
    for _ in 0..frames {
        // MPEG 1 layer 3 at 32 kbit/s and 44.1 kHz, which makes 104 bytes
        let mut frame = vec![0xFF, 0xFB, 0x10, 0xC0];
        frame.resize(104, 0);
        file.extend(frame);
    }

    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, file).unwrap();
    let hour_ago = SystemTime::now() - Duration::from_hours(1);
    set_modified(path, hour_ago);
}

/// Has the file at `path` last changed at `time`.
pub fn set_modified(path: &Path, time: SystemTime) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

/// Scans `folder` into `db`.
pub async fn scan(db: &LibraryDatabase, folder: &Path) {
    let path = folder.to_str().unwrap().to_string();
    let scanner = Scanner::new(ScanTask::Local {
        paths: vec![path.clone()],
    });
    local::scan(&path, db, CancellationToken::new(), scanner)
        .await
        .unwrap();
}

pub async fn add_scan_path(db: &LibraryDatabase, path: &Path) {
    db.insert("scan_locations")
        .value("origin", "LOCAL")
        .value("path", path.to_str().unwrap())
        .execute(&**db)
        .await
        .unwrap();
}

/// A new, migrated library database in memory.
pub async fn sqlite() -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    LibraryDatabase::from(Arc::new(db))
}

/// A new, migrated `PostgreSQL` library database called `name`, or `None`
/// when `POSTGRES_TEST_URL` is unset.
pub async fn postgres(name: &str) -> Option<LibraryDatabase> {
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
