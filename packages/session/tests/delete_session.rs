//! Deleting a session from a library database that an earlier release made.

use std::sync::Arc;

use moosicbox_media_models::MediaQualityRequest;
use moosicbox_session::models::{CreateSession, CreateSessionPlaylist};
use pretty_assertions::assert_eq;
use switchy_database::{Database, profiles::LibraryDatabase, query::FilterableQuery as _};

/// The last migration of the releases whose `active_players` refers to `players`
const RELEASED_MIGRATION: &str = "2026-12-26-190000_create_scan_issues";

async fn session(db: &LibraryDatabase, name: &str) -> u64 {
    moosicbox_session::create_session(
        db,
        &CreateSession {
            name: name.into(),
            audio_zone_id: Some(1),
            playlist: CreateSessionPlaylist { items: vec![] },
            media_quality: MediaQualityRequest::default(),
        },
    )
    .await
    .unwrap()
    .id
}

#[test_log::test(switchy_async::test)]
async fn a_session_of_an_earlier_release_can_be_deleted() {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite_until(&*db, Some(RELEASED_MIGRATION))
        .await
        .unwrap();
    let db: Arc<Box<dyn Database>> = Arc::new(db);
    let db = LibraryDatabase::from(db);
    let kept = session(&db, "Kept").await;
    let deleted = session(&db, "Deleted").await;

    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    for session_id in [kept, deleted] {
        db.insert("active_players")
            .value("session_id", session_id)
            .value("player_id", 1)
            .execute(&*db)
            .await
            .unwrap();
    }

    moosicbox_session::delete_session(&db, deleted)
        .await
        .unwrap();

    for (session_id, count) in [(kept, 1), (deleted, 0)] {
        let session = moosicbox_session::get_session(&db, session_id)
            .await
            .unwrap();
        assert_eq!(session.is_some(), count == 1);
        let players = db
            .select("active_players")
            .where_eq("session_id", session_id)
            .execute(&*db)
            .await
            .unwrap();
        assert_eq!(players.len(), count);
    }
}
