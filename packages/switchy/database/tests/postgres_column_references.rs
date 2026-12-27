//! `PostgreSQL` column references in select queries: qualified wildcards,
//! qualified columns and aliases, for both the raw (`tokio-postgres`) and sqlx
//! backends.
//!
//! The tests need the server that `POSTGRES_TEST_URL` names, and are ignored unless asked for.

#![cfg(feature = "raw-sql")]
#![cfg(any(feature = "postgres-raw", feature = "postgres-sqlx"))]

use switchy_database::{
    Database, DatabaseValue,
    query::{FilterableQuery as _, SortDirection, identifier, qualified_column},
};

async fn exec_all(db: &dyn Database, statements: &[String]) {
    for statement in statements {
        db.exec_raw(statement)
            .await
            .unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
}

async fn run(db: &dyn Database, prefix: &str) {
    let albums = format!("{prefix}_albums");
    let artists = format!("{prefix}_artists");

    exec_all(
        db,
        &[
            format!("DROP TABLE IF EXISTS {albums}"),
            format!("DROP TABLE IF EXISTS {artists}"),
            format!("CREATE TABLE {artists} (id BIGINT PRIMARY KEY, title TEXT NOT NULL)"),
            format!(
                "CREATE TABLE {albums} (id BIGINT PRIMARY KEY, artist_id BIGINT NOT NULL, title TEXT NOT NULL)"
            ),
            format!("INSERT INTO {artists} VALUES (1, 'Artist A'), (2, 'Artist B')"),
            format!("INSERT INTO {albums} VALUES (10, 2, 'Second'), (11, 1, 'First')"),
        ],
    )
    .await;

    let wildcard = format!("{albums}.*");
    let artist = format!("{artists}.title as artist");
    let album_id = format!("{albums}.id AS album_id");

    let rows = db
        .select(&albums)
        .columns(&[&wildcard, &album_id, &artist])
        .join(
            &artists,
            (
                qualified_column(&artists, "id"),
                qualified_column(&albums, "artist_id"),
            ),
        )
        .where_eq(format!("{artists}.title"), "Artist A")
        .sort(identifier(&format!("{albums}.id")), SortDirection::Asc)
        .execute(db)
        .await
        .expect("select with qualified wildcard, alias and qualified filter");

    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.get("id"), Some(DatabaseValue::Int64(11)));
    assert_eq!(row.get("album_id"), Some(DatabaseValue::Int64(11)));
    assert_eq!(row.get("artist_id"), Some(DatabaseValue::Int64(1)));
    assert_eq!(
        row.get("title"),
        Some(DatabaseValue::String("First".to_string()))
    );
    assert_eq!(
        row.get("artist"),
        Some(DatabaseValue::String("Artist A".to_string()))
    );

    exec_all(
        db,
        &[
            format!("DROP TABLE IF EXISTS {albums}"),
            format!("DROP TABLE IF EXISTS {artists}"),
        ],
    )
    .await;
}

#[cfg(feature = "postgres-raw")]
mod raw {
    use super::run;
    use switchy_database::postgres::postgres::PostgresDatabase;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs the server POSTGRES_TEST_URL"]
    async fn postgres_raw_column_references() {
        let url = std::env::var("POSTGRES_TEST_URL")
            .expect("POSTGRES_TEST_URL names the server to test on");
        let mut cfg = deadpool_postgres::Config::new();
        cfg.url = Some(url);
        let pool = cfg
            .create_pool(
                Some(deadpool_postgres::Runtime::Tokio1),
                tokio_postgres::NoTls,
            )
            .unwrap();
        let db = PostgresDatabase::new(pool);
        run(&db, "colref_raw").await;
    }
}

#[cfg(feature = "postgres-sqlx")]
mod sqlx_backend {
    use std::sync::Arc;

    use super::run;
    use switchy_async::sync::Mutex;
    use switchy_database::sqlx::postgres::PostgresSqlxDatabase;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs the server POSTGRES_TEST_URL"]
    async fn postgres_sqlx_column_references() {
        let url = std::env::var("POSTGRES_TEST_URL")
            .expect("POSTGRES_TEST_URL names the server to test on");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let db = PostgresSqlxDatabase::new(Arc::new(Mutex::new(pool)));
        run(&db, "colref_sqlx").await;
    }
}
