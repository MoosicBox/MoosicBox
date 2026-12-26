//! The queries that go through the library for a few of its rows use an index, in
//! a library of 20,000 tracks, on `SQLite` and, when `POSTGRES_TEST_URL` is set,
//! on `PostgreSQL`.

use switchy_database::Database;

/// A library of 20,000 tracks in 2,000 albums, each liked, played, queued and in
/// a playlist.
const LIBRARY: &str = "
    INSERT INTO artists (id, title)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
        SELECT i, 'Artist ' || i FROM n;
    INSERT INTO albums (id, artist_id, title)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
        SELECT i, 1 + i % 2000, 'Album ' || i FROM n;
    INSERT INTO tracks (id, album_id, number, title, duration, file, format, source)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
        SELECT i, 1 + i % 2000, 1, 'Song', 10, '/m/' || i, 'FLAC', 'LOCAL' FROM n;
    INSERT INTO track_sizes (track_id, format, bytes) SELECT id, 'FLAC', 5 FROM tracks;
    INSERT INTO session_playlists (id) VALUES (1);
    INSERT INTO sessions (id, session_playlist_id, name) VALUES (1, 1, 'Session');
    INSERT INTO playlists (id, name) VALUES (1, 'Playlist');
    INSERT INTO play_history (session_id, media_type, media_id, api_source, data)
        SELECT 1, 'TRACK', CAST(id AS TEXT), 'Library', '{}' FROM tracks;
    INSERT INTO liked_items (media_type, media_id, api_source, data)
        SELECT media_type, media_id, api_source, data FROM play_history;
    INSERT INTO playlist_items (playlist_id, media_type, media_id, api_source, data)
        SELECT 1, media_type, media_id, api_source, data FROM play_history;
    INSERT INTO session_playlist_items
            (session_playlist_id, media_type, media_id, api_source, data)
        SELECT 1, media_type, media_id, api_source, data FROM play_history;
";

/// Queries as the library and scans make them, with the index each one needs.
const QUERIES: [(&str, &str); 10] = [
    (
        "SELECT * FROM tracks WHERE album_id = 7 ORDER BY number",
        "ix_tracks_album",
    ),
    (
        "SELECT albums.id, tracks.id FROM albums
            INNER JOIN tracks ON tracks.album_id = albums.id
            WHERE albums.id IN (7, 8, 9)",
        "ix_tracks_album",
    ),
    (
        "SELECT id FROM tracks WHERE file IN ('/m/1', '/m/2') AND source = 'LOCAL'",
        "ux_tracks_source_file",
    ),
    (
        "SELECT * FROM track_sizes WHERE track_id = 7 AND format = 'FLAC'",
        "ux_track_sizes_format",
    ),
    (
        "SELECT id FROM albums WHERE artist_id = 7 AND title = 'Album 6'",
        "ux_albums",
    ),
    (
        "SELECT id FROM artists WHERE title = 'Artist 7'",
        "ix_artists_title",
    ),
    (
        "SELECT id, data FROM playlist_items
            WHERE media_id IN ('7', '8') AND media_type = 'TRACK' AND api_source = 'Library'",
        "ix_playlist_items_media",
    ),
    (
        "SELECT id, data FROM session_playlist_items
            WHERE media_id IN ('7', '8') AND media_type = 'TRACK' AND api_source = 'Library'",
        "ix_session_playlist_items_media",
    ),
    (
        "SELECT id, data FROM play_history
            WHERE media_id IN ('7', '8') AND media_type = 'TRACK' AND api_source = 'Library'",
        "ix_play_history_media",
    ),
    (
        "SELECT id, data FROM liked_items
            WHERE media_id IN ('7', '8') AND media_type = 'TRACK' AND api_source = 'Library'",
        "ux_liked_items",
    ),
];

async fn assert_queries_use_indexes(db: &dyn Database, explain: &str) {
    db.exec_raw(LIBRARY).await.unwrap();
    db.exec_raw("ANALYZE").await.unwrap();

    for (query, index) in QUERIES {
        let plan = db
            .query_raw(&format!("{explain} {query}"))
            .await
            .unwrap()
            .iter()
            .flat_map(|row| row.columns.clone())
            .filter_map(|(_, value)| value.as_str().map(ToString::to_string))
            .collect::<Vec<_>>()
            .join("\n");
        println!("{query}\n{plan}\n");
        assert!(plan.contains(index), "{query} doesn't use {index}:\n{plan}");
    }
}

#[test_log::test(switchy_async::test)]
async fn queries_use_indexes_on_sqlite() {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    assert_queries_use_indexes(&*db, "EXPLAIN QUERY PLAN").await;
}

/// Skipped when `POSTGRES_TEST_URL` is unset.
#[test_log::test(switchy_async::test)]
async fn queries_use_indexes_on_postgres() {
    use switchy_database_connection::{Credentials, init_postgres_sqlx};

    const NAME: &str = "moosicbox_library_indexes";

    let Ok(url) = std::env::var("POSTGRES_TEST_URL") else {
        return;
    };
    let admin = Credentials::from_url(&url).unwrap();
    let creds = Credentials::new(
        admin.host().to_string(),
        admin.port(),
        NAME.to_string(),
        admin.user().to_string(),
        admin.password().map(ToString::to_string),
    );
    let admin = init_postgres_sqlx(admin).await.unwrap();
    admin
        .exec_raw(&format!("DROP DATABASE IF EXISTS {NAME} WITH (FORCE)"))
        .await
        .unwrap();
    admin
        .exec_raw(&format!("CREATE DATABASE {NAME}"))
        .await
        .unwrap();
    let db = init_postgres_sqlx(creds).await.unwrap();
    moosicbox_schema::migrate_library_postgres(&*db)
        .await
        .unwrap();
    assert_queries_use_indexes(&*db, "EXPLAIN").await;
}
