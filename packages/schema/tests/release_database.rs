//! Databases that the release `master-4c377e0a9e` made are upgraded.
//!
//! The fixtures are dumps of them, the library with an artist, an album and two
//! tracks.

#![cfg(feature = "sqlite")]

use std::collections::BTreeSet;

use moosicbox_schema::{
    get_sqlite_config_migrations, get_sqlite_library_migrations, migrate_config_sqlite,
    migrate_library_sqlite,
};
use switchy_database::{Database, query::FilterableQuery as _};
use switchy_schema::version::VersionTracker;

const TABLE: &str = "__moosicbox_schema_migrations";

async fn open(dump: &str) -> Box<dyn Database> {
    let db = switchy_database_connection::init_sqlite_sqlx(None)
        .await
        .unwrap();
    db.exec_raw(dump).await.unwrap();
    // The dump turns them off
    db.exec_raw("PRAGMA foreign_keys = ON").await.unwrap();
    db.clear_connection_cache().await;
    db
}

async fn ids(db: &dyn Database) -> Vec<String> {
    VersionTracker::with_table_name(TABLE)
        .get_applied_migration_ids(db, None)
        .await
        .unwrap()
}

/// Everything that was done stays, in its order, and the rest is run after it.
async fn check_history(db: &dyn Database, before: &[String], all: BTreeSet<String>) {
    let after = ids(db).await;
    assert_eq!(after[..before.len()], *before);
    assert_eq!(after.iter().cloned().collect::<BTreeSet<_>>(), all);
    assert_eq!(after.len(), all.len());
    let rows = db.select(TABLE).execute(db).await.unwrap();
    assert_eq!(rows.len(), all.len());
}

#[switchy_async::test]
async fn a_library_is_upgraded() {
    let db = &*open(include_str!("fixtures/release_library.sql")).await;
    let before = ids(db).await;
    let all = get_sqlite_library_migrations()
        .await
        .unwrap()
        .iter()
        .map(|x| x.id().to_string())
        .collect::<BTreeSet<_>>();
    assert!(!before.is_empty() && before.len() < all.len());

    // Twice, like the server when it's started again
    for _ in 0..2 {
        migrate_library_sqlite(db).await.unwrap();
        check_history(db, &before, all.clone()).await;
    }

    let titles = db
        .select("tracks")
        .columns(&["title"])
        .where_eq("album_id", 1_i64)
        .execute(db)
        .await
        .unwrap()
        .iter()
        .map(|x| x.get("title").unwrap().as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(titles, BTreeSet::from(["First".into(), "Second".into()]));
}

#[switchy_async::test]
async fn a_config_is_upgraded() {
    let db = &*open(include_str!("fixtures/release_config.sql")).await;
    let before = ids(db).await;
    assert!(!before.is_empty());
    let all = get_sqlite_config_migrations()
        .await
        .unwrap()
        .iter()
        .map(|x| x.id().to_string())
        .collect();
    migrate_config_sqlite(db).await.unwrap();
    check_history(db, &before, all).await;
}
