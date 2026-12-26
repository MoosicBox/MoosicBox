//! What becomes of the library's tracks when their files are tagged anew,
//! replaced, moved or left alone, on `SQLite` and, when `POSTGRES_TEST_URL` is
//! set, on `PostgreSQL`.

#![cfg(all(feature = "local", feature = "mp3"))]

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
};

use common::{
    Tags, add_scan_path, postgres, scan, set_modified, sqlite, write_mp3, write_untagged_mp3,
};
use moosicbox_library::db::{self, Hidden};
use moosicbox_scan::{Scanner, event::ScanTask, remove_scan_path, report::ScanReport};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchy_database::{
    profiles::LibraryDatabase,
    query::{FilterableQuery as _, SortDirection},
};

const TABLES: [&str; 4] = [
    "playlist_items",
    "session_playlist_items",
    "play_history",
    "liked_items",
];

const SONG: Tags<'_> = Tags {
    artist: "Artist",
    album: "Album",
    title: "Song",
    number: 1,
};

/// An empty scan path of `db`, and where the search index is meanwhile.
struct Folder {
    music: tempfile::TempDir,
    _config: tempfile::TempDir,
}

impl Folder {
    async fn new(db: &LibraryDatabase) -> Self {
        let (config, music) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        moosicbox_config::set_root_dir(config.path().to_path_buf());
        add_scan_path(db, music.path()).await;
        Self {
            music,
            _config: config,
        }
    }

    fn path(&self) -> &Path {
        self.music.path()
    }

    fn join(&self, path: &str) -> PathBuf {
        self.path().join(path)
    }

    /// Moves the file or folder at `from` to `to`.
    fn rename(&self, from: &str, to: &str) {
        let to = self.join(to);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::rename(self.join(from), to).unwrap();
    }

    /// The ID of the track at each path in the folder, and whether it's there.
    async fn tracks(&self, db: &LibraryDatabase) -> Vec<(String, u64, bool)> {
        let mut tracks = db::get_local_track_files(db)
            .await
            .unwrap()
            .into_iter()
            .map(|track| {
                let file = Path::new(&track.file).strip_prefix(self.path()).unwrap();
                (file.to_str().unwrap().to_string(), track.id, !track.missing)
            })
            .collect::<Vec<_>>();
        tracks.sort();
        tracks
    }
}

/// The ID and title of every row of `table`.
async fn titles(db: &LibraryDatabase, table: &str) -> Vec<(u64, String)> {
    db.select(table)
        .columns(&["id", "title"])
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await
        .unwrap()
        .iter()
        .map(|row| {
            (
                row.get("id").unwrap().as_u64().unwrap(),
                row.get("title").unwrap().as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// Scans `folder`, every file of it when `full`.
async fn scan_with_report(db: &LibraryDatabase, folder: &Path, full: bool) -> ScanReport {
    let scanner = Scanner::new(ScanTask::Local {
        paths: vec![folder.to_str().unwrap().to_string()],
    })
    .with_full_rescan(full);
    scanner.scan_all_local(db).await.unwrap();
    scanner.report()
}

/// Puts the track `id` in a playlist, a queue, the likes and the history, along
/// with a music service's track of the same ID.
async fn refer_to(db: &LibraryDatabase, id: u64) {
    db.exec_raw(
        "INSERT INTO session_playlists (id) VALUES (1);
        INSERT INTO sessions (id, session_playlist_id, name) VALUES (1, 1, 'Session');
        INSERT INTO playlists (id, name) VALUES (1, 'Playlist');",
    )
    .await
    .unwrap();
    for table in TABLES {
        for source in ["Library", "Tidal"] {
            let mut insert = db
                .insert(table)
                .value("media_type", "TRACK")
                .value("media_id", id.to_string())
                .value("api_source", source)
                .value("data", r#"{"type":"TRACK","title":"Old"}"#);
            insert = match table {
                "playlist_items" => insert.value("playlist_id", 1).value("duration", 1.0),
                "session_playlist_items" => insert.value("session_playlist_id", 1),
                "play_history" => insert.value("session_id", 1),
                _ => insert,
            };
            insert.execute(&**db).await.unwrap();
        }
    }
}

/// The `keys` of what each table stored with the library's track `id`, having
/// checked that a music service's track is as it was.
async fn stored(db: &LibraryDatabase, id: u64, keys: &[&str]) -> Vec<Value> {
    let mut stored = vec![];
    for table in TABLES {
        let rows = db
            .select(table)
            .columns(&["api_source", "data"])
            .where_eq("media_id", id.to_string())
            .sort("id", SortDirection::Asc)
            .execute(&**db)
            .await
            .unwrap();
        let data = |source: &str| {
            let rows = rows
                .iter()
                .filter(|row| row.get("api_source").unwrap().as_str() == Some(source))
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), 1, "{table}");
            serde_json::from_str::<Value>(rows[0].get("data").unwrap().as_str().unwrap()).unwrap()
        };
        assert_eq!(data("Tidal"), json!({"type": "TRACK", "title": "Old"}));
        let data = data("Library");
        assert_eq!(data["type"], "TRACK");
        stored.push(keys.iter().map(|key| data[*key].clone()).collect());
    }
    stored
}

/// New tags change the track, which stays the same one everywhere.
async fn new_tags_change_the_track(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    let file = folder.join("1.mp3");
    write_mp3(&file, SONG, 5);
    write_mp3(&folder.join("2.mp3"), Tags { number: 2, ..SONG }, 6);
    scan(db, folder.path()).await;
    let known = folder.tracks(db).await;
    let id = known[0].1;
    refer_to(db, id).await;

    let tags = Tags {
        title: "Corrected",
        number: 7,
        ..SONG
    };
    write_mp3(&file, tags, 5);
    scan(db, folder.path()).await;

    assert_eq!(folder.tracks(db).await, known);
    let titles = titles(db, "tracks").await;
    assert_eq!(titles.len(), 2);
    assert!(
        titles.contains(&(id, "Corrected".to_string())),
        "{titles:?}"
    );
    assert_eq!(
        stored(db, id, &["trackId", "title", "number", "album"]).await,
        vec![json!([id, "Corrected", 7, "Album"]); 4]
    );
}

/// Another recording in the same file is the same track, listed once, with
/// nothing left of what the file was before.
async fn a_replaced_file_is_listed_once(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    let file = folder.join("1.mp3");
    write_mp3(&file, SONG, 50);
    scan(db, folder.path()).await;
    let known = folder.tracks(db).await;
    let id = known[0].1;
    refer_to(db, id).await;
    db.insert("track_sizes")
        .value("track_id", id)
        .value("format", "AAC")
        .value("bytes", 1)
        .execute(&**db)
        .await
        .unwrap();

    write_mp3(&file, SONG, 100);
    scan(db, folder.path()).await;

    assert_eq!(folder.tracks(db).await, known);
    let tracks = db::get_tracks(db, None).await.unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].bytes, fs::metadata(&file).unwrap().len());
    assert!((tracks[0].duration - 2.6).abs() < 0.1, "{tracks:?}");
    let sizes = db.select("track_sizes").execute(&**db).await.unwrap();
    assert_eq!(sizes.len(), 1);
    for data in stored(db, id, &["duration"]).await {
        assert!((data[0].as_f64().unwrap() - 2.6).abs() < 0.1, "{data}");
    }
    let items = db
        .select("playlist_items")
        .columns(&["duration"])
        .where_eq("api_source", "Library")
        .execute(&**db)
        .await
        .unwrap();
    let duration = items[0].get("duration").unwrap().as_f64().unwrap();
    assert!((duration - 2.6).abs() < 0.1, "{duration}");
}

/// Another song in the same file is a track of its own: the old one is missing, with
/// what refers to it.
async fn another_song_in_a_file_is_another_track(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    let file = folder.join("1.mp3");
    write_mp3(&file, SONG, 50);
    scan(db, folder.path()).await;
    let id = folder.tracks(db).await[0].1;
    refer_to(db, id).await;

    let tags = Tags {
        title: "New",
        ..SONG
    };
    write_mp3(&file, tags, 100);
    scan(db, folder.path()).await;
    let tracks = folder.tracks(db).await;
    assert_eq!(tracks.len(), 2);
    assert!(tracks[0].0 == "1.mp3" && tracks[0].1 != id && tracks[0].2);
    assert_eq!(
        tracks[1],
        (format!("1.mp3 (replaced, track {id})"), id, false)
    );
    assert_eq!(stored(db, id, &["title"]).await, vec![json!(["Song"]); 4]);

    // It's back once its file is, wherever that is
    write_mp3(&folder.join("2.mp3"), SONG, 50);
    scan(db, folder.path()).await;
    assert_eq!(
        folder.tracks(db).await,
        [tracks[0].clone(), ("2.mp3".to_string(), id, true)]
    );
}

/// A track that gets the tags of an equal copy that was deleted stays itself.
async fn tags_of_a_deleted_copy_dont_replace_a_track(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    let (kept, copy) = (folder.join("1.mp3"), folder.join("2.mp3"));
    write_mp3(
        &kept,
        Tags {
            title: "Sung",
            ..SONG
        },
        5,
    );
    write_mp3(&copy, SONG, 5);
    scan(db, folder.path()).await;
    let id = folder.tracks(db).await[0].1;
    refer_to(db, id).await;

    fs::remove_file(&copy).unwrap();
    write_mp3(&kept, SONG, 5);
    scan(db, folder.path()).await;
    assert_eq!(folder.tracks(db).await[0], ("1.mp3".to_string(), id, true));
    assert_eq!(stored(db, id, &["title"]).await, vec![json!(["Song"]); 4]);
}

/// Files and folders that get another name or place keep their tracks, also when
/// only the new place is scanned.
async fn moved_files_keep_their_tracks(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    // As big and long as each other, so only the tags tell them apart
    write_mp3(
        &folder.join("a/1.mp3"),
        Tags {
            title: "One",
            ..SONG
        },
        5,
    );
    write_mp3(
        &folder.join("a/2.mp3"),
        Tags {
            title: "Two",
            ..SONG
        },
        5,
    );
    scan(db, folder.path()).await;
    let known = folder.tracks(db).await;
    let (one, two) = (known[0].1, known[1].1);
    refer_to(db, one).await;

    folder.rename("a/1.mp3", "a/2 renamed.mp3");
    scan(db, folder.path()).await;
    assert_eq!(
        folder.tracks(db).await,
        [
            ("a/2 renamed.mp3".to_string(), one, true),
            ("a/2.mp3".to_string(), two, true),
        ]
    );

    folder.rename("a", "b/c");
    scan(db, &folder.join("b")).await;
    let moved = [
        ("b/c/2 renamed.mp3".to_string(), one, true),
        ("b/c/2.mp3".to_string(), two, true),
    ];
    assert_eq!(folder.tracks(db).await, moved);
    scan(db, folder.path()).await;
    assert_eq!(folder.tracks(db).await, moved);

    // Gone first, and back somewhere else later
    let aside = tempfile::tempdir().unwrap();
    let away = aside.path().join("1.mp3");
    fs::copy(folder.join("b/c/2 renamed.mp3"), &away).unwrap();
    fs::remove_file(folder.join("b/c/2 renamed.mp3")).unwrap();
    scan(db, folder.path()).await;
    assert!(
        folder
            .tracks(db)
            .await
            .contains(&(moved[0].0.clone(), one, false))
    );
    fs::copy(&away, folder.join("1.mp3")).unwrap();
    scan(db, folder.path()).await;
    assert_eq!(
        folder.tracks(db).await,
        [("1.mp3".to_string(), one, true), moved[1].clone()]
    );
    assert_eq!(
        stored(db, one, &["trackId", "title"]).await,
        vec![json!([one, "One"]); 4]
    );
}

/// Equal copies are tracks of their own, and a file is only taken for a moved one
/// when there's no doubt.
async fn equal_copies_stay_apart(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    write_mp3(&folder.join("a.mp3"), SONG, 5);
    write_mp3(&folder.join("b.mp3"), SONG, 5);
    scan(db, folder.path()).await;
    let known = folder.tracks(db).await;
    assert_eq!(known.len(), 2);
    let (a, b) = (known[0].1, known[1].1);

    // The other copy is still there, so it's the one that's gone
    folder.rename("a.mp3", "c.mp3");
    scan(db, folder.path()).await;
    let known = [
        ("b.mp3".to_string(), b, true),
        ("c.mp3".to_string(), a, true),
    ];
    assert_eq!(folder.tracks(db).await, known);

    // Either could be the new one
    folder.rename("b.mp3", "d.mp3");
    fs::remove_file(folder.join("c.mp3")).unwrap();
    scan(db, folder.path()).await;
    let tracks = folder.tracks(db).await;
    assert_eq!(tracks.len(), 3);
    assert_eq!(tracks[0], ("b.mp3".to_string(), b, false));
    assert_eq!(tracks[1], ("c.mp3".to_string(), a, false));
    assert!(tracks[2].2 && ![a, b].contains(&tracks[2].1));

    // Two new ones could both be the old one
    let other = Tags {
        title: "Other",
        ..SONG
    };
    write_mp3(&folder.join("e.mp3"), other, 5);
    scan(db, folder.path()).await;
    let e = folder.tracks(db).await[3].1;
    fs::copy(folder.join("e.mp3"), folder.join("f.mp3")).unwrap();
    folder.rename("e.mp3", "g.mp3");
    scan(db, folder.path()).await;
    let tracks = folder.tracks(db).await;
    assert_eq!(tracks[3], ("e.mp3".to_string(), e, false));
    assert_eq!(tracks.len(), 6);
}

/// Files that take each other's names keep their tracks, and a song whose file was
/// taken over by another one is gone rather than that one.
async fn renumbered_files_keep_their_tracks(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    for (i, title) in ["A", "B", "C", "D"].into_iter().enumerate() {
        let tags = Tags {
            title,
            number: i + 1,
            ..SONG
        };
        // Two and two are as big and long as each other
        write_mp3(&folder.join(&format!("0{}.mp3", i + 1)), tags, 5 + i / 2);
    }
    scan(db, folder.path()).await;
    let ids = folder
        .tracks(db)
        .await
        .iter()
        .map(|x| x.1)
        .collect::<Vec<_>>();
    let [a, b, c, d] = ids[..] else {
        panic!("{ids:?}");
    };
    refer_to(db, a).await;
    let file = |name: &str, id: u64| (name.to_string(), id, true);

    // Without the first one, the others move up
    fs::remove_file(folder.join("01.mp3")).unwrap();
    for i in 1..4 {
        folder.rename(&format!("0{}.mp3", i + 1), &format!("0{i}.mp3"));
    }
    scan(db, folder.path()).await;
    let gone = (format!("01.mp3 (replaced, track {a})"), a, false);
    assert_eq!(
        folder.tracks(db).await,
        [
            gone.clone(),
            file("01.mp3", b),
            file("02.mp3", c),
            file("03.mp3", d)
        ]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
    );
    // Nothing takes it for one of them, and it's back once its file is
    assert_eq!(stored(db, a, &["title"]).await, vec![json!(["A"]); 4]);
    let titles = titles(db, "tracks").await;
    for (id, title) in [(a, "A"), (b, "B"), (c, "C"), (d, "D")] {
        assert!(titles.contains(&(id, title.to_string())), "{titles:?}");
    }
    write_mp3(&folder.join("A.mp3"), Tags { title: "A", ..SONG }, 5);
    scan(db, folder.path()).await;
    assert_eq!(
        folder.tracks(db).await,
        [
            file("01.mp3", b),
            file("02.mp3", c),
            file("03.mp3", d),
            file("A.mp3", a)
        ]
    );

    // Two swap their names, while a third gets new tags and stays where it is
    folder.rename("01.mp3", "aside");
    folder.rename("02.mp3", "01.mp3");
    folder.rename("aside", "02.mp3");
    fs::copy(folder.join("03.mp3"), folder.join("copy.mp3")).unwrap();
    let tags = Tags {
        title: "New",
        number: 4,
        ..SONG
    };
    write_mp3(&folder.join("03.mp3"), tags, 6);
    scan(db, folder.path()).await;
    let tracks = folder.tracks(db).await;
    assert_eq!(
        tracks[..4],
        [
            file("01.mp3", c),
            file("02.mp3", b),
            file("03.mp3", d),
            file("A.mp3", a)
        ]
    );
    assert_eq!(tracks.len(), 5);
    assert!(![a, b, c, d].contains(&tracks[4].1));
    // Nothing is left to follow
    scan_with_report(db, folder.path(), true).await;
    assert_eq!(folder.tracks(db).await, tracks);
}

/// Many files without tags are as big and long as others, so only one with the same
/// time is taken for one that's gone.
async fn untagged_files_are_told_apart_by_their_time(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    write_untagged_mp3(&folder.join("a/001.mp3"), 5);
    write_untagged_mp3(&folder.join("a/002.mp3"), 5);
    scan(db, folder.path()).await;
    let known = folder.tracks(db).await;
    let (one, two) = (known[0].1, known[1].1);

    fs::remove_file(folder.join("a/001.mp3")).unwrap();
    write_untagged_mp3(&folder.join("b/001.mp3"), 5);
    folder.rename("a/002.mp3", "c/part 2.mp3");
    scan(db, folder.path()).await;
    let tracks = folder.tracks(db).await;
    assert_eq!(tracks.len(), 3);
    assert_eq!(tracks[0], ("a/001.mp3".to_string(), one, false));
    assert!(![one, two].contains(&tracks[1].1));
    assert_eq!(tracks[2], ("c/part 2.mp3".to_string(), two, true));
}

/// Music that was scanned at its new place before the old one was removed goes on
/// there as it was.
async fn a_removed_scan_path_leaves_its_tracks_to_their_copies(db: &LibraryDatabase) {
    let (old, new) = (Folder::new(db).await, Folder::new(db).await);
    for folder in [&old, &new] {
        write_mp3(&folder.join("1.mp3"), SONG, 5);
    }
    write_mp3(&old.join("2.mp3"), Tags { number: 2, ..SONG }, 6);
    scan(db, old.path()).await;
    // The drive is away
    let away = tempfile::tempdir().unwrap();
    fs::rename(old.path(), away.path().join("old")).unwrap();
    scan(db, new.path()).await;

    let file = |folder: &Folder, name: &str| folder.join(name).to_str().unwrap().to_string();
    let tracks = async || {
        let tracks = db::get_local_track_files(db).await.unwrap();
        let tracks = tracks.into_iter().map(|x| (x.file, (x.id, !x.missing)));
        tracks.collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = tracks().await;
    let (one, two) = (
        before[&file(&old, "1.mp3")].0,
        before[&file(&old, "2.mp3")].0,
    );
    let copy = before[&file(&new, "1.mp3")].0;
    // Both are liked, only the copy is shown, and it's in a shuffled queue with a timer
    refer_to(db, one).await;
    let shuffle = |id: u64| {
        json!({"type": "ON", "unshuffled": [
            {"kind": "TRACK", "id": id, "origin": "LOCAL"},
            {"kind": "TRACK", "id": copy, "origin": "API:Tidal"},
        ]})
    };
    db.update("tracks")
        .value("hidden", 1)
        .where_eq("id", one)
        .execute(&**db)
        .await
        .unwrap();
    db.update("sessions")
        .value("shuffle", shuffle(copy).to_string())
        .execute(&**db)
        .await
        .unwrap();
    db.insert("session_schedules")
        .value("session_id", 1)
        .value("action", "STOP")
        .value("media", format!("TRACK:LOCAL:{copy}"))
        .execute(&**db)
        .await
        .unwrap();
    db.insert("liked_items")
        .value("media_type", "TRACK")
        .value("media_id", copy.to_string())
        .value("api_source", "Library")
        .value("data", r#"{"type":"TRACK","title":"Old"}"#)
        .execute(&**db)
        .await
        .unwrap();

    remove_scan_path(db, old.path().to_str().unwrap())
        .await
        .unwrap();
    let after = tracks().await;
    assert_eq!(after[&file(&new, "1.mp3")], (one, true));
    assert_eq!(after[&file(&old, "2.mp3")], (two, false));
    assert_eq!(after.values().filter(|x| **x == (copy, false)).count(), 1);
    assert_eq!(
        stored(db, one, &["trackId", "title"]).await,
        vec![json!([one, "Song"]); 4]
    );
    let likes = db.select("liked_items").columns(&["id"]).execute(&**db);
    assert_eq!(likes.await.unwrap().len(), 2);
    let listed = db::get_tracks(db, None).await.unwrap();
    assert_eq!(listed.iter().map(|x| x.id).collect::<Vec<_>>(), [one]);
    let value = async |table: &str, column: &str| {
        let rows = db.select(table).columns(&[column]).execute(&**db).await;
        let value = rows.unwrap()[0].get(column).unwrap();
        value.as_str().unwrap().to_string()
    };
    let stored_shuffle = value("sessions", "shuffle").await;
    assert_eq!(
        serde_json::from_str::<Value>(&stored_shuffle).unwrap(),
        shuffle(one)
    );
    assert_eq!(
        value("session_schedules", "media").await,
        format!("TRACK:LOCAL:{one}")
    );

    scan(db, new.path()).await;
    assert_eq!(tracks().await, after);
}

/// A scan path can be removed when all the copies elsewhere are hidden: a track is
/// hidden then only if it was before.
async fn a_removed_scan_path_can_have_hidden_copies(db: &LibraryDatabase) {
    let (old, new) = (Folder::new(db).await, Folder::new(db).await);
    for folder in [&old, &new] {
        write_mp3(&folder.join("1.mp3"), SONG, 5);
        write_mp3(&folder.join("2.mp3"), Tags { number: 2, ..SONG }, 6);
        scan(db, folder.path()).await;
    }
    let ids = async |folder: &Folder| {
        let tracks = db::get_local_track_files(db).await.unwrap();
        let mut tracks = tracks
            .into_iter()
            .filter(|x| !x.missing && Path::new(&x.file).starts_with(folder.path()))
            .collect::<Vec<_>>();
        tracks.sort_by(|a, b| a.file.cmp(&b.file));
        tracks.into_iter().map(|x| x.id).collect::<Vec<_>>()
    };
    let (tracks, copies) = (ids(&old).await, ids(&new).await);
    db.update("tracks")
        .value("hidden", 1)
        .where_in("id", vec![tracks[1], copies[0], copies[1]])
        .execute(&**db)
        .await
        .unwrap();

    remove_scan_path(db, old.path().to_str().unwrap())
        .await
        .unwrap();
    assert_eq!(ids(&new).await, tracks);
    let listed = db::get_tracks(db, None).await.unwrap();
    assert_eq!(listed.iter().map(|x| x.id).collect::<Vec<_>>(), [tracks[0]]);
}

/// An album or artist whose name is corrected on all their tracks stays the same
/// one, and one that loses its last track to another goes.
async fn albums_and_artists_follow_their_tracks(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    let files = [folder.join("x/1.mp3"), folder.join("y/2.mp3")];
    let write = |file: usize, artist, album| {
        let tags = Tags {
            artist,
            album,
            title: "Song",
            number: file + 1,
        };
        write_mp3(&files[file], tags, 5);
    };
    let library = async || (titles(db, "artists").await, titles(db, "albums").await);
    let names = |rows: &[(u64, String)]| rows.iter().map(|x| x.1.clone()).collect::<Vec<_>>();

    write(0, "Artst", "Albm");
    write(1, "Artst", "Albm");
    scan(db, folder.path()).await;
    let (artists, albums) = library().await;
    assert_eq!((artists.len(), albums.len()), (1, 1));
    db.update("albums")
        .value("explicit", 1)
        .execute(&**db)
        .await
        .unwrap();
    db.update("tracks")
        .value("explicit", 1)
        .where_eq("number", 1)
        .execute(&**db)
        .await
        .unwrap();

    // One of them isn't the whole album. The other keeps it explicit
    write(1, "Artist", "Album");
    scan(db, folder.path()).await;
    let apart = library().await;
    assert_eq!(names(&apart.0), ["Artst", "Artist"]);
    assert_eq!(names(&apart.1), ["Albm", "Album"]);
    let explicit = async || {
        db::get_all_albums(db)
            .await
            .unwrap()
            .into_iter()
            .map(|x| (x.title, x.explicit))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    assert!(explicit().await["Albm"] && !explicit().await["Album"]);

    // With both, the first ones lose their last track
    write(0, "Artist", "Album");
    scan(db, folder.path()).await;
    let together = library().await;
    assert_eq!(names(&together.0), ["Artist"]);
    assert_eq!(names(&together.1), ["Album"]);
    assert_eq!((&together.0[0], &together.1[0]), (&apart.0[1], &apart.1[1]));

    // All at once, they're the same ones, whichever of the two is corrected
    for (artist, album) in [
        ("Artist", "The Album"),
        ("The Artist", "The Album"),
        ("A", "B"),
    ] {
        write(0, artist, album);
        write(1, artist, album);
        scan(db, folder.path()).await;
        assert_eq!(
            library().await,
            (
                vec![(together.0[0].0, artist.to_string())],
                vec![(together.1[0].0, album.to_string())]
            )
        );
    }
    assert_eq!(db::get_albums(db, Hidden::Exclude).await.unwrap().len(), 1);
    assert_eq!(folder.tracks(db).await.len(), 2);
}

/// Tracks whose files are away don't get the new names of the others.
async fn missing_tracks_keep_their_album(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    let (here, away) = (folder.join("1.mp3"), folder.join("2.mp3"));
    write_mp3(&here, SONG, 5);
    write_mp3(&away, Tags { number: 2, ..SONG }, 6);
    scan(db, folder.path()).await;
    let known = folder.tracks(db).await;
    let aside = tempfile::tempdir().unwrap();
    fs::rename(&away, aside.path().join("2.mp3")).unwrap();
    scan(db, folder.path()).await;

    let tags = Tags {
        artist: "Other artist",
        album: "Other album",
        ..SONG
    };
    write_mp3(&here, tags, 5);
    scan(db, folder.path()).await;
    fs::rename(aside.path().join("2.mp3"), &away).unwrap();
    scan(db, folder.path()).await;

    assert_eq!(folder.tracks(db).await, known);
    let mut tracks = db::get_tracks(db, None).await.unwrap();
    tracks.sort_by_key(|x| x.number);
    let names = tracks.iter().map(|x| (x.artist.as_str(), x.album.as_str()));
    assert_eq!(
        names.collect::<Vec<_>>(),
        [("Other artist", "Other album"), ("Artist", "Album")]
    );
}

/// A file that was changed just before it was read is read again, as another change
/// can leave it with the same time.
async fn recent_files_are_read_again(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    let file = folder.join("1.mp3");
    write_mp3(&file, SONG, 5);
    let now = std::time::SystemTime::now();
    set_modified(&file, now);
    scan(db, folder.path()).await;

    write_mp3(
        &file,
        Tags {
            title: "Gnos",
            ..SONG
        },
        5,
    );
    set_modified(&file, now);
    scan(db, folder.path()).await;
    assert_eq!(titles(db, "tracks").await[0].1, "Gnos");

    // A clock that's ahead doesn't have the file read every time
    set_modified(&file, now + std::time::Duration::from_hours(5));
    scan(db, folder.path()).await;
    let stamp = &db::get_local_track_files(db).await.unwrap()[0];
    assert!(stamp.modified.is_some());
}

/// Files that haven't changed aren't opened, unless it's a full rescan or their
/// pictures changed.
async fn unchanged_files_arent_opened(db: &LibraryDatabase) {
    let folder = Folder::new(db).await;
    let (song, other) = (folder.join("a/1.mp3"), folder.join("b/2.mp3"));
    write_mp3(&song, SONG, 5);
    write_mp3(
        &other,
        Tags {
            album: "Other",
            ..SONG
        },
        5,
    );
    let report = scan_with_report(db, folder.path(), false).await;
    assert_eq!((report.scanned, report.issues.len()), (2, 0));
    let known = folder.tracks(db).await;

    // Opening it would fail now
    let metadata = fs::metadata(&song).unwrap();
    let spoil = || {
        fs::write(&song, vec![0; usize::try_from(metadata.len()).unwrap()]).unwrap();
        set_modified(&song, metadata.modified().unwrap());
    };
    spoil();
    let report = scan_with_report(db, folder.path(), false).await;
    assert_eq!((report.scanned, report.issues.len()), (2, 0));
    // A picture has the files next to it read, and those only
    fs::write(folder.join("b/cover.jpg"), "a picture").unwrap();
    let report = scan_with_report(db, folder.path(), false).await;
    assert_eq!((report.scanned, report.issues.len()), (2, 0));
    let covers = async || {
        let mut albums = db::get_all_albums(db).await.unwrap();
        albums.sort_by(|a, b| a.title.cmp(&b.title));
        albums.into_iter().map(|x| x.artwork).collect::<Vec<_>>()
    };
    let cover = folder.join("b/cover.jpg").to_str().unwrap().to_string();
    assert_eq!(covers().await, [None, Some(cover)]);
    fs::remove_file(folder.join("b/cover.jpg")).unwrap();
    scan_with_report(db, folder.path(), false).await;
    assert_eq!(covers().await, [None, None]);

    let report = scan_with_report(db, folder.path(), true).await;
    assert_eq!((report.scanned, report.issues.len()), (1, 1));
    // It isn't taken for unchanged when only its time is new
    let report = scan_with_report(db, folder.path(), false).await;
    assert_eq!((report.scanned, report.issues.len()), (2, 0));
    fs::write(&song, fs::read(&song).unwrap()).unwrap();
    let report = scan_with_report(db, folder.path(), false).await;
    assert_eq!((report.scanned, report.issues.len()), (1, 1));
    assert_eq!(folder.tracks(db).await, known);
}

macro_rules! on_both_databases {
    ($($test:ident),* $(,)?) => {
        mod on_sqlite {
            use super::*;
            $(
                #[test_log::test(switchy_async::test)]
                #[serial_test::serial]
                async fn $test() {
                    super::$test(&sqlite().await).await;
                }
            )*
        }

        /// Skipped when `POSTGRES_TEST_URL` is unset.
        mod on_postgres {
            use super::*;
            $(
                #[test_log::test(switchy_async::test)]
                #[serial_test::serial]
                async fn $test() {
                    let name = concat!("moosicbox_scan_", stringify!($test));
                    if let Some(db) = postgres(name).await {
                        super::$test(&db).await;
                    }
                }
            )*
        }
    };
}

on_both_databases!(
    new_tags_change_the_track,
    a_replaced_file_is_listed_once,
    another_song_in_a_file_is_another_track,
    tags_of_a_deleted_copy_dont_replace_a_track,
    moved_files_keep_their_tracks,
    renumbered_files_keep_their_tracks,
    untagged_files_are_told_apart_by_their_time,
    a_removed_scan_path_leaves_its_tracks_to_their_copies,
    a_removed_scan_path_can_have_hidden_copies,
    equal_copies_stay_apart,
    missing_tracks_keep_their_album,
    recent_files_are_read_again,
    albums_and_artists_follow_their_tracks,
    unchanged_files_arent_opened,
);
