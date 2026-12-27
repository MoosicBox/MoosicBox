#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! What is stored of a session's updates, in a database file opened as the server opens it.

use std::sync::Arc;

use moosicbox_media_models::{ApiMediaItem, MediaQualityRequest};
use moosicbox_music_models::api::ApiTrack;
use moosicbox_session::models::{
    CreateSession, CreateSessionPlaylist, PlaybackTarget, UpdateSession, UpdateSessionPlaylist,
};
use pretty_assertions::assert_eq;
use switchy_database::{Database, profiles::LibraryDatabase};

struct Library {
    db: LibraryDatabase,
    _dir: tempfile::TempDir,
}

async fn library() -> Library {
    let dir = tempfile::tempdir().unwrap();
    let db = switchy_database_connection::init_sqlite_sqlx(Some(&dir.path().join("library.db")))
        .await
        .unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    let db: Arc<Box<dyn Database>> = Arc::new(db);
    Library {
        db: LibraryDatabase::from(db),
        _dir: dir,
    }
}

/// The tracks `from`, `from + 1`, ...
fn queue(from: u64, len: u64) -> Vec<ApiMediaItem> {
    (from..from + len)
        .map(|id| {
            ApiTrack {
                track_id: id.into(),
                title: format!("Track {id}"),
                ..ApiTrack::default()
            }
            .into()
        })
        .collect()
}

async fn session(db: &LibraryDatabase, items: Vec<ApiMediaItem>) -> u64 {
    moosicbox_session::create_session(
        db,
        &CreateSession {
            name: "Session".into(),
            audio_zone_id: Some(1),
            playlist: CreateSessionPlaylist { items },
            media_quality: MediaQualityRequest::default(),
        },
    )
    .await
    .unwrap()
    .id
}

/// An update to `items` as a player tells of it: it doesn't know the ID of the playlist.
fn update(session_id: u64, position: u16, items: Vec<ApiMediaItem>) -> UpdateSession {
    UpdateSession {
        session_id,
        playback_target: PlaybackTarget::AudioZone { audio_zone_id: 1 },
        position: Some(position),
        playlist: Some(UpdateSessionPlaylist {
            session_playlist_id: 0,
            items,
        }),
        ..UpdateSession::default()
    }
}

async fn stored(db: &LibraryDatabase, session_id: u64) -> (Option<u16>, Vec<ApiMediaItem>) {
    let session = moosicbox_session::get_session(db, session_id)
        .await
        .unwrap()
        .unwrap();
    (session.position, session.playlist.items)
}

#[test_log::test(tokio::test)]
async fn the_queue_goes_to_the_playlist_of_the_session() {
    let library = library().await;
    let db = &library.db;
    // The IDs of sessions and their playlists aren't the same any more
    db.insert("session_playlists").execute(&**db).await.unwrap();
    let first = session(db, queue(1, 3)).await;
    let second = session(db, queue(10, 3)).await;

    let update = update(first, 1, queue(20, 4));
    assert!(
        moosicbox_session::update_session_from_player(db, &update)
            .await
            .unwrap()
    );

    assert_eq!(stored(db, first).await, (Some(1), queue(20, 4)));
    assert_eq!(stored(db, second).await.1, queue(10, 3));
    let playlist = moosicbox_session::get_session_playlist(db, first)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(playlist.items, queue(20, 4));
}

#[test_log::test(tokio::test)]
async fn a_deleted_session_takes_no_other_queue_with_it() {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    // `active_players`, which the deletion clears, still refers to this table, which is only
    // in the config database now
    db.exec_raw("CREATE TABLE players (id INTEGER PRIMARY KEY)")
        .await
        .unwrap();
    let db: Arc<Box<dyn Database>> = Arc::new(db);
    let db = &LibraryDatabase::from(db);
    db.insert("session_playlists").execute(&**db).await.unwrap();
    let first = session(db, queue(1, 3)).await;
    let second = session(db, queue(10, 3)).await;

    moosicbox_session::delete_session(db, second).await.unwrap();

    assert_eq!(stored(db, first).await.1, queue(1, 3));
    let session = moosicbox_session::get_session(db, second).await.unwrap();
    assert!(session.is_none());
}

#[test_log::test(tokio::test)]
async fn a_failed_update_changes_nothing() {
    let library = library().await;
    let db = &library.db;
    let id = session(db, queue(1, 3)).await;
    moosicbox_session::update_session(db, &update(id, 2, queue(1, 3)))
        .await
        .unwrap();
    db.exec_raw(
        "
        CREATE TRIGGER full_disk BEFORE INSERT ON session_playlist_items
        WHEN NEW.media_id = '12' BEGIN SELECT RAISE(ABORT, 'no space'); END;
        ",
    )
    .await
    .unwrap();

    // Its third item can't be stored
    moosicbox_session::update_session(db, &update(id, 0, queue(10, 5)))
        .await
        .unwrap_err();

    assert_eq!(stored(db, id).await, (Some(2), queue(1, 3)));
}

#[test_log::test(tokio::test)]
async fn a_move_is_told_of_even_if_the_history_fails() {
    let library = library().await;
    let db = &library.db;
    let id = session(db, queue(1, 3)).await;
    db.exec_raw(
        "
        CREATE TRIGGER full_disk BEFORE INSERT ON play_history
        BEGIN SELECT RAISE(ABORT, 'no space'); END;
        ",
    )
    .await
    .unwrap();

    let mut update = update(id, 1, queue(1, 3));
    update.playing = Some(true);
    update.playback_target = PlaybackTarget::AudioZone { audio_zone_id: 2 };
    let left = moosicbox_session::update_session(db, &update).await;

    assert_eq!(
        left.unwrap(),
        Some(PlaybackTarget::AudioZone { audio_zone_id: 1 })
    );
    let history = moosicbox_session::get_play_history(db, 10).await.unwrap();
    assert_eq!(history.len(), 0);
}

#[test_log::test(tokio::test)]
async fn updates_at_the_same_time_leave_the_queue_of_one_of_them() {
    let library = library().await;
    let db = &library.db;
    let id = session(db, queue(1, 3)).await;

    for _ in 0..15 {
        let (one, other) = (update(id, 1, queue(100, 30)), update(id, 2, queue(200, 20)));
        let (first, second) = futures::join!(
            moosicbox_session::update_session(db, &one),
            moosicbox_session::update_session_from_player(db, &other),
        );
        first.unwrap();
        second.unwrap();

        let stored = stored(db, id).await;
        assert!(
            stored == (Some(1), queue(100, 30)) || stored == (Some(2), queue(200, 20)),
            "{stored:?}"
        );
    }
}

#[test_log::test(tokio::test)]
async fn only_a_user_moves_a_session() {
    let library = library().await;
    let db = &library.db;
    let id = session(db, queue(1, 3)).await;
    let zone = |audio_zone_id| PlaybackTarget::AudioZone { audio_zone_id };
    let phone = PlaybackTarget::ConnectionOutput {
        connection_id: "phone".into(),
        output_id: "speaker".into(),
    };
    let to = |playback_target: &PlaybackTarget| UpdateSession {
        session_id: id,
        playback_target: playback_target.clone(),
        seek: Some(7.0),
        ..UpdateSession::default()
    };
    let zone_id = async || {
        moosicbox_session::get_session(db, id)
            .await
            .unwrap()
            .unwrap()
            .playback_target
    };
    assert_eq!(zone_id().await, Some(zone(1)));

    for (from, target) in [(zone(1), &phone), (phone.clone(), &zone(2))] {
        let left = moosicbox_session::update_session(db, &to(target))
            .await
            .unwrap();
        assert_eq!(left, Some(from));
        assert_eq!(zone_id().await.as_ref(), Some(target));
    }
    let left = moosicbox_session::update_session(db, &to(&zone(2))).await;
    assert_eq!(left.unwrap(), None);

    // The player of the first zone tells of its last second
    let is_updated = moosicbox_session::update_session_from_player(db, &to(&zone(1))).await;
    assert!(!is_updated.unwrap());
    assert_eq!(zone_id().await, Some(zone(2)));
}
