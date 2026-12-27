//! Runs the migrations on a `PostgreSQL` server and compares what they leave with `SQLite`, whose
//! migrations are separate files that are meant to do the same.
//!
//! The tests need a server, which `POSTGRES_TEST_URL` names. They are ignored unless asked for
//! (`--include-ignored`, or `--run-ignored all` with nextest), and fail if the server isn't there.

#![cfg(all(feature = "postgres", feature = "sqlite"))]

use std::collections::{BTreeMap, BTreeSet};

use moosicbox_schema_migrations::{
    postgres_config_migrations, postgres_library_migrations, sqlite_config_migrations,
    sqlite_library_migrations,
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchy_database::{Database, DatabaseValue, schema::DataType};
use switchy_database_connection::{Credentials, init_postgres_sqlx, init_sqlite_rusqlite};
use switchy_schema::{
    discovery::code::CodeMigrationSource,
    migration::MigrationSource as _,
    runner::{ExecutionStrategy, MigrationRunner, RollbackStrategy},
};

const TRACKING_TABLE: &str = "__moosicbox_schema_migrations";

/// Migrations from this day on are run one by one on a database with rows. Older ones are only run
/// on an empty one.
const FIRST_COMPARED: &str = "2026-12-25";

/// All times in the rows below are before this or in 2027, so any other was made by a default.
const FIRST_GENERATED: &str = "2026-12-10";

/// Rows for every config table, as a server leaves them that has a paired device, a zone and access
/// to a tunnel server.
const CONFIG_ROWS: &str = "
    INSERT INTO identity (id) VALUES ('server-1');
    INSERT INTO profiles (name) VALUES ('master'), ('kids');
    INSERT INTO connections (id, name, created, updated) VALUES
        ('c1', 'Phone', '2026-12-01 10:00:00', '2026-12-01 10:00:00');
    INSERT INTO players (connection_id, name, playing, audio_output_id, available) VALUES
        ('c1', 'Speaker', 0, 'cpal:default', 1), ('c1', 'Other', 1, 'cpal:other', 0);
    INSERT INTO audio_zones (name) VALUES ('Kitchen'), ('Hall');
    INSERT INTO audio_zone_players (audio_zone_id, player_id) VALUES (1, 1), (2, 1), (2, 2);
    INSERT INTO client_access_tokens (token, client_id, expires) VALUES
        ('t1', 'cl1', NULL), ('t2', 'cl2', '2027-06-01 00:00:00');
    INSERT INTO magic_tokens (magic_token, client_id, access_token, expires) VALUES
        ('m1', 'cl1', 't1', NULL), ('m2', 'cl2', 't2', '2026-12-01 00:00:00');
    INSERT INTO tunnel_settings (enabled, server_url) VALUES (1, 'https://tunnel.example.com');
    INSERT INTO auth_signing_keys (id, secret_key, created) VALUES ('k1', 'secret', 1766000000);
    INSERT INTO auth_devices (id, name, owner, created, last_used) VALUES
        ('d1', 'Laptop', 1, 1766000000, 1766000001), ('d2', 'Tablet', 0, 1766000000, 1766000001);
    INSERT INTO auth_refresh_tokens (token_hash, device_id, created, expires, used) VALUES
        ('h1', 'd1', 1766000000, 1796000000, NULL),
        ('h2', 'd1', 1766000000, 1796000000, 1766000005);
";

/// Rows for the library tables that migrations have changed since [`FIRST_COMPARED`].
///
/// Tracks 1, 2 and 3 are one file, and so are 4 and 5, of which 5 is missing. 9 and 10 are two songs
/// of the same file. The sessions are in a zone by themselves, by the table of zones, by both or
/// not at all, or play to an output.
const LIBRARY_ROWS: &str = r#"
    INSERT INTO artists (id, title) VALUES (1, 'Artst'), (2, 'Artist');
    INSERT INTO albums (id, artist_id, title) VALUES
        (1, 1, 'Album'), (2, 2, 'Album'), (3, 2, 'Without tracks'), (4, 2, 'Replaced');
    INSERT INTO tracks
        (id, album_id, number, title, duration, file, format, source, hidden, missing_since)
    VALUES
        (1, 1, 1, 'Sng', 11.495, '/m/1.flac', 'FLAC', 'LOCAL', 0, NULL),
        (2, 2, 1, 'Sng', 11.495, '/m/1.flac', 'FLAC', 'LOCAL', 1, NULL),
        (3, 2, 1, 'Song', 11.5, '/m/1.flac', 'FLAC', 'LOCAL', 1, NULL),
        (4, 2, 2, 'Other', 5, '/m/2.flac', 'FLAC', 'LOCAL', 0, NULL),
        (5, 2, 2, 'Othr', 5, '/m/2.flac', 'FLAC', 'LOCAL', 0, '2026-12-01 00:00:00'),
        (6, 2, 1, 'Song', 11.5, '/m/1.flac', 'FLAC', 'TIDAL', 0, NULL),
        (7, 2, 3, 'Remote', 7, NULL, 'SOURCE', 'TIDAL', 0, NULL),
        (9, 4, 1, 'Before', 130, '/m/9.mp3', 'MP3', 'LOCAL', 0, NULL),
        (10, 2, 4, 'After', 230, '/m/9.mp3', 'MP3', 'LOCAL', 0, NULL);
    INSERT INTO track_sizes (id, track_id, format, bytes, bit_depth) VALUES
        (1, 1, 'FLAC', 1, 16), (2, 3, 'FLAC', 2, 16), (3, 3, 'FLAC', 3, 24),
        (4, 3, 'MP3', 4, NULL), (5, 7, 'SOURCE', 5, NULL), (6, 9, 'MP3', 6, NULL),
        (7, 10, 'MP3', 7, NULL);
    INSERT INTO api_sources (entity_type, entity_id, source, source_id) VALUES
        ('tracks', 1, 'Tidal', 't1'), ('tracks', 3, 'Tidal', 't3'), ('tracks', 2, 'Qobuz', 'q2'),
        ('albums', 1, 'Tidal', 'a1'), ('albums', 2, 'Tidal', 'a2'), ('artists', 1, 'Tidal', 'r1');
    INSERT INTO playlists (id, name) VALUES (1, 'Playlist');
    INSERT INTO playlist_items
        (id, playlist_id, media_type, media_id, api_source, data, duration)
    VALUES
        (1, 1, 'TRACK', '1', 'Library', '{"type":"TRACK","trackId":1,"explicit":true}', 11.495),
        (2, 1, 'TRACK', '1', 'Tidal', '{"type":"TRACK","trackId":1}', 1),
        (3, 1, 'VIDEO', '1', 'Library', '{"type":"VIDEO","videoId":1}', 1);
    INSERT INTO session_playlists (id) VALUES (1), (2), (3), (4), (5), (6), (7);
    INSERT INTO session_playlist_items
        (id, session_playlist_id, media_type, media_id, api_source, data)
    VALUES
        (1, 1, 'TRACK', '2', 'Library', '{"type":"TRACK","trackId":2,"title":"It''s"}'),
        (2, 1, 'TRACK', '99', 'Tidal', '{"type":"TRACK","trackId":99}'),
        (3, 2, 'TRACK', '1', 'Library', 'not JSON');
    INSERT INTO sessions
        (id, session_playlist_id, name, playback_target, audio_zone_id, output_id, shuffle)
    VALUES
        (1, 1, 'created in zone 1', NULL, 1, NULL,
            '{"type":"ON","unshuffled":[{"kind":"TRACK","id":2,"origin":"LOCAL"},{"kind":"TRACK","id":99,"origin":"API:Tidal"}]}'),
        (2, 2, 'moved from zone 1 to 2', 'AUDIO_ZONE', 2, NULL, 'not JSON'),
        (3, 3, 'moved from zone 1 to an output', 'CONNECTION_OUTPUT', 1, 'phone', NULL),
        (4, 4, 'in zone 3 or 4 by the table only', NULL, NULL, NULL, NULL),
        (5, 5, 'nowhere', NULL, NULL, NULL, '{"type":"ON","unshuffled":[]}'),
        (6, 6, 'in zone 1 by the table only', 'AUDIO_ZONE', NULL, NULL, NULL),
        (7, 7, 'to an output, with a zone', 'CONNECTION_OUTPUT', NULL, 'phone', NULL);
    INSERT INTO audio_zone_sessions (audio_zone_id, session_id, created) VALUES
        (1, 1, '2026-12-01 10:00:00'), (1, 2, '2026-12-01 10:00:00'),
        (1, 3, '2026-12-01 10:00:00'), (3, 4, '2026-12-01 10:00:00'),
        (4, 4, '2026-12-02 10:00:00'), (1, 6, '2026-12-01 10:00:00'),
        (1, 7, '2026-12-01 10:00:00');
    INSERT INTO active_players (id, session_id, player_id) VALUES (1, 1, 1), (2, 2, 2);
    INSERT INTO session_schedules (id, session_id, action, media) VALUES
        (1, 1, 'STOP', 'TRACK:LOCAL:1'), (2, 2, 'STOP', 'TRACK:API:Tidal:1');
    INSERT INTO play_history (id, session_id, media_type, media_id, api_source, data) VALUES
        (1, 1, 'TRACK', '5', 'Library', '{"type":"TRACK","trackId":5}'),
        (2, 1, 'TRACK', '9', 'Library', '{"type":"TRACK","trackId":9}');
    INSERT INTO liked_items (id, media_type, media_id, api_source, data) VALUES
        (1, 'TRACK', '2', 'Library', '{"type":"TRACK","trackId":2}'),
        (2, 'TRACK', '3', 'Library', '{"type":"TRACK","trackId":3}'),
        (3, 'TRACK', '2', 'Tidal', '{"type":"TRACK","trackId":2}');
    INSERT INTO download_tasks (id, state, type, track_id, source, quality, file_path) VALUES
        (1, 'FINISHED', 'TRACK', '1', '{"source":"API","url":"Tidal"}', 'HIGHEST', '/m/1_Intro.flac'),
        (2, 'ERROR', 'TRACK', '2', '{"source":"API","url":"Tidal"}', 'HIGHEST', '/m/1_Intro.flac'),
        (3, 'PENDING', 'TRACK', '3', '{"source":"API","url":"Tidal"}', 'HIGHEST', '/m/3.flac'),
        (4, 'STARTED', 'TRACK', '4', '{"source":"API","url":"Tidal"}', 'HIGHEST', '/M/Étude.flac'),
        (5, 'FINISHED', 'TRACK', '5', NULL, 'HIGHEST', '/m/5.flac'),
        (6, 'CANCELLED', 'ALBUM_COVER', NULL, '{"source":"API","url":"Tidal"}', NULL, '/m/cover.jpg');
"#;

/// A property of a table's definition: the table, the kind of property, its name, and its value.
type Property = (String, &'static str, String, String);

struct Side {
    name: &'static str,
    db: Box<dyn Database>,
    migrations: fn() -> CodeMigrationSource<'static>,
}

impl Side {
    fn runner(&self) -> MigrationRunner<'static> {
        MigrationRunner::new(Box::new((self.migrations)())).with_table_name(TRACKING_TABLE)
    }

    async fn ids(&self) -> Vec<String> {
        (self.migrations)()
            .migrations()
            .await
            .unwrap()
            .iter()
            .map(|migration| migration.id().to_string())
            .collect()
    }

    /// Has the queries see the tables as they are now. A migration in a transaction runs on another
    /// connection, and the one that's kept would go on with the columns it knows.
    async fn forget_queries(&self) {
        self.db.clear_connection_cache().await;
    }

    async fn up_to(&self, id: &str) {
        self.runner()
            .with_strategy(ExecutionStrategy::UpTo(id.to_string()))
            .run(&*self.db)
            .await
            .unwrap_or_else(|e| panic!("{} {id}/up.sql: {e}", self.name));
        self.forget_queries().await;
    }

    async fn down(&self, id: &str) {
        self.runner()
            .rollback(&*self.db, RollbackStrategy::Last)
            .await
            .unwrap_or_else(|e| panic!("{} {id}/down.sql: {e}", self.name));
        self.forget_queries().await;
    }

    async fn tables(&self) -> Vec<String> {
        let mut tables = self.db.list_tables().await.unwrap();
        tables.retain(|table| table != TRACKING_TABLE && !table.starts_with("sqlite_"));
        tables.sort();
        tables
    }

    /// The definitions of all tables, with the types as `SQLite` tells them apart.
    async fn schema(&self) -> BTreeSet<Property> {
        let mut properties = BTreeSet::new();
        for table in self.tables().await {
            let info = self.db.get_table_info(&table).await.unwrap().unwrap();
            let mut add = |kind, name: &str, value| {
                properties.insert((table.clone(), kind, name.to_string(), value));
            };
            for (name, column) in &info.columns {
                let kind = match &column.data_type {
                    DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::BigSerial => {
                        "integer".to_string()
                    }
                    DataType::Real | DataType::Double => "real".to_string(),
                    DataType::Text
                    | DataType::VarChar(_)
                    | DataType::Timestamp
                    | DataType::DateTime => "text".to_string(),
                    other => format!("{other:?}"),
                };
                add("column", name, kind);
                add("nullable", name, column.nullable.to_string());
                add("primary key", name, column.is_primary_key.to_string());
            }
            for (name, index) in &info.indexes {
                // Their names are the database's own
                if !index.is_primary && !name.starts_with("sqlite_") && !name.ends_with("_key") {
                    add("index", name, index.unique.to_string());
                }
            }
            for key in info.foreign_keys.values() {
                add(
                    "foreign key",
                    &key.column,
                    format!("{}.{}", key.referenced_table, key.referenced_column),
                );
            }
        }
        properties
    }

    /// The rows of all tables, sorted, with the values that are written differently made equal.
    async fn rows(&self) -> BTreeMap<String, Vec<String>> {
        let mut tables = BTreeMap::new();
        for table in self.tables().await {
            let mut rows = self
                .db
                .select(&table)
                .execute(&*self.db)
                .await
                .unwrap()
                .into_iter()
                .map(|row| {
                    row.columns
                        .iter()
                        // The IDs that migrations have the database make up can differ
                        .filter(|(column, _)| {
                            column != "id"
                                || !["api_sources", "auth_settings"].contains(&table.as_str())
                        })
                        .map(|(column, value)| (column.clone(), comparable(value)))
                        .collect::<BTreeMap<_, _>>()
                })
                .map(|row| json!(row).to_string())
                .collect::<Vec<_>>();
            rows.sort();
            tables.insert(table, rows);
        }
        tables
    }
}

fn comparable(value: &DatabaseValue) -> Value {
    if let DatabaseValue::DateTime(time) = value {
        return comparable_text(&time.to_string());
    }
    if let Some(text) = value.as_str() {
        return comparable_text(text);
    }
    value
        .as_i64()
        .map(|x| json!(x))
        .or_else(|| value.as_f64().map(comparable_number))
        .unwrap_or(Value::Null)
}

/// `5.0` as `5`: `SQLite` and `PostgreSQL` write a whole number in JSON differently.
fn comparable_number(number: f64) -> Value {
    json!(number.to_string())
}

fn comparable_text(text: &str) -> Value {
    fn numbers(value: Value) -> Value {
        match value {
            Value::Number(number) => comparable_number(number.as_f64().unwrap()),
            Value::Array(values) => values.into_iter().map(numbers).collect(),
            Value::Object(values) => values
                .into_iter()
                .map(|(key, value)| (key, numbers(value)))
                .collect(),
            other => other,
        }
    }

    let bytes = text.as_bytes();
    if bytes.len() >= 19 && bytes[4] == b'-' && bytes[7] == b'-' && bytes[13] == b':' {
        return if (FIRST_GENERATED.."2027").contains(&text) {
            json!("generated")
        } else {
            json!(text[..19].replace('T', " "))
        };
    }
    if text.starts_with(['{', '[']) {
        return serde_json::from_str(text).map_or_else(|_| json!(text), numbers);
    }
    json!(text)
}

/// An empty database of the server that `POSTGRES_TEST_URL` names, called `name`.
async fn empty_postgres(name: &str) -> Box<dyn Database> {
    let url =
        std::env::var("POSTGRES_TEST_URL").expect("POSTGRES_TEST_URL names the server to test on");
    let admin = Credentials::from_url(&url).unwrap();
    let credentials = Credentials::new(
        admin.host().to_string(),
        admin.port(),
        name.to_string(),
        admin.user().to_string(),
        admin.password().map(ToString::to_string),
    );
    let admin = init_postgres_sqlx(admin).await.unwrap();
    for statement in [
        format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
        format!("CREATE DATABASE {name}"),
    ] {
        admin.exec_raw(&statement).await.unwrap();
    }
    init_postgres_sqlx(credentials).await.unwrap()
}

async fn sides(
    name: &str,
    postgres: fn() -> CodeMigrationSource<'static>,
    sqlite: fn() -> CodeMigrationSource<'static>,
) -> [Side; 2] {
    [
        Side {
            name: "postgres",
            db: empty_postgres(name).await,
            migrations: postgres,
        },
        Side {
            name: "sqlite",
            db: init_sqlite_rusqlite(None).unwrap(),
            migrations: sqlite,
        },
    ]
}

/// What only one of the two has, as `(PostgreSQL, SQLite)`.
fn differences(schemas: &[BTreeSet<Property>; 2]) -> [BTreeSet<Property>; 2] {
    let [postgres, sqlite] = schemas;
    [postgres - sqlite, sqlite - postgres]
}

async fn schemas([postgres, sqlite]: &[Side; 2]) -> [BTreeSet<Property>; 2] {
    [postgres.schema().await, sqlite.schema().await]
}

/// Asserts that both have the same rows, and that their tables differ in nothing they didn't
/// differ in `before`.
async fn assert_same(sides: &[Side; 2], before: &[BTreeSet<Property>; 2], when: &str) {
    let [postgres, sqlite] = sides;
    let after = differences(&schemas(sides).await);
    for (after, before) in after.iter().zip(before) {
        assert_eq!(after - before, BTreeSet::new(), "schema {when}");
    }
    assert_eq!(
        postgres.rows().await,
        sqlite.rows().await,
        "rows (postgres < > sqlite) {when}"
    );
}

/// Runs the migrations since [`FIRST_COMPARED`] on `rows`, one by one, then undoes them and runs
/// them again, and compares both databases after each.
async fn check_upgrade(sides: &[Side; 2], rows: &str) {
    let mut ids = BTreeSet::new();
    for side in sides {
        let (old, new): (Vec<_>, Vec<_>) = side
            .ids()
            .await
            .into_iter()
            .partition(|id| id.as_str() < FIRST_COMPARED);
        for id in old {
            side.up_to(&id).await;
        }
        ids.extend(new.into_iter().map(|id| (id, side.name)));
    }
    let has = |side: &Side, id: &str| ids.contains(&(id.to_string(), side.name));
    let steps = ids
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<BTreeSet<_>>();

    for side in sides {
        let rows = if side.name == "sqlite" {
            // `active_players` refers to a table that's in the other database, up to a migration
            format!("PRAGMA foreign_keys = OFF; {rows} PRAGMA foreign_keys = ON;")
        } else {
            rows.to_string()
        };
        side.db.exec_raw(&rows).await.unwrap();
    }
    let known = differences(&schemas(sides).await);
    assert_same(sides, &known, "before the migrations").await;

    for id in &steps {
        for side in sides {
            if has(side, id) {
                side.up_to(id).await;
            }
        }
        assert_same(sides, &known, &format!("after {id}/up.sql")).await;
    }
    let upgraded = schemas(sides).await;

    for id in steps.iter().rev() {
        for side in sides {
            if has(side, id) {
                side.down(id).await;
            }
        }
        assert_same(sides, &known, &format!("after {id}/down.sql")).await;
    }

    for id in &steps {
        for side in sides {
            if has(side, id) {
                side.up_to(id).await;
            }
        }
        assert_same(sides, &known, &format!("after {id}/up.sql again")).await;
    }
    assert_eq!(
        schemas(sides).await,
        upgraded,
        "schema after all migrations again"
    );
}

#[test_log::test(tokio::test)]
#[ignore = "needs the server POSTGRES_TEST_URL"]
async fn postgres_config_migrations_run_on_an_empty_database() {
    let db = empty_postgres("moosicbox_migrations_config_empty").await;
    moosicbox_schema::migrate_config_postgres(&*db)
        .await
        .unwrap();
    // Nothing is left to run
    moosicbox_schema::migrate_config_postgres(&*db)
        .await
        .unwrap();
    assert!(db.table_exists("auth_settings").await.unwrap());
}

#[test_log::test(tokio::test)]
#[ignore = "needs the server POSTGRES_TEST_URL"]
async fn postgres_library_migrations_run_on_an_empty_database() {
    let db = empty_postgres("moosicbox_migrations_library_empty").await;
    moosicbox_schema::migrate_library_postgres(&*db)
        .await
        .unwrap();
    moosicbox_schema::migrate_library_postgres(&*db)
        .await
        .unwrap();
    assert!(db.table_exists("scan_issues").await.unwrap());
}

#[test_log::test(tokio::test)]
#[ignore = "needs the server POSTGRES_TEST_URL"]
async fn postgres_config_migrations_do_what_the_sqlite_ones_do() {
    let sides = sides(
        "moosicbox_migrations_config",
        postgres_config_migrations,
        sqlite_config_migrations,
    )
    .await;
    check_upgrade(&sides, CONFIG_ROWS).await;
}

#[test_log::test(tokio::test)]
#[ignore = "needs the server POSTGRES_TEST_URL"]
async fn postgres_library_migrations_do_what_the_sqlite_ones_do() {
    let sides = sides(
        "moosicbox_migrations_library",
        postgres_library_migrations,
        sqlite_library_migrations,
    )
    .await;
    check_upgrade(&sides, LIBRARY_ROWS).await;
}
