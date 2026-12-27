//! A session's audio zone: which zone a session plays in is kept with the session, in the
//! profile's library database, while the zones and their players are in the server's
//! config database.

use std::sync::Arc;

use moosicbox_audio_zone::models::{CreateAudioZone, UpdateAudioZone};
use moosicbox_media_models::MediaQualityRequest;
use moosicbox_session::models::{
    CreateSession, CreateSessionPlaylist, PlaybackTarget, RegisterConnection, RegisterPlayer,
    UpdateSession,
};
use pretty_assertions::assert_eq;
use switchy_database::{Database, config::ConfigDatabase, profiles::LibraryDatabase};

async fn library() -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    let db: Arc<Box<dyn Database>> = Arc::new(db);
    LibraryDatabase::from(db)
}

async fn config() -> ConfigDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_config_sqlite(&*db).await.unwrap();
    ConfigDatabase::from(Arc::new(db))
}

async fn session(db: &LibraryDatabase, audio_zone_id: Option<u64>) -> u64 {
    moosicbox_session::create_session(
        db,
        &CreateSession {
            name: "Zoned".into(),
            audio_zone_id,
            playlist: CreateSessionPlaylist { items: vec![] },
            media_quality: MediaQualityRequest::default(),
        },
    )
    .await
    .unwrap()
    .id
}

#[test_log::test(switchy_async::test)]
async fn a_sessions_zone_is_read_from_the_config_database() {
    // Separate databases, as the server keeps them: a library database has no
    // `audio_zones` table to join against
    let library = library().await;
    let config = config().await;

    let connection = moosicbox_session::register_connection(
        &config,
        &RegisterConnection {
            connection_id: "self".into(),
            name: "MoosicBox Server".into(),
            players: vec![RegisterPlayer {
                name: "Speakers".into(),
                audio_output_id: "cpal:Speakers".into(),
            }],
        },
    )
    .await
    .unwrap();
    let player_id = connection.players[0].id;

    let living_room = moosicbox_audio_zone::create_audio_zone(
        &config,
        &CreateAudioZone {
            name: "Living room".into(),
        },
    )
    .await
    .unwrap();
    moosicbox_audio_zone::update_audio_zone(
        &config,
        UpdateAudioZone {
            id: living_room.id,
            name: None,
            players: Some(vec![player_id]),
        },
    )
    .await
    .unwrap();
    let kitchen = moosicbox_audio_zone::create_audio_zone(
        &config,
        &CreateAudioZone {
            name: "Kitchen".into(),
        },
    )
    .await
    .unwrap();

    let session_id = session(&library, Some(living_room.id)).await;

    let zone = moosicbox_session::get_session_audio_zone(&library, &config, session_id)
        .await
        .unwrap()
        .expect("the session plays in a zone");
    assert_eq!(zone.id, living_room.id);
    assert_eq!(zone.name, "Living room");
    assert_eq!(
        zone.players
            .iter()
            .map(|player| (player.id, player.audio_output_id.as_str()))
            .collect::<Vec<_>>(),
        vec![(player_id, "cpal:Speakers")]
    );

    // Moving the session to another zone is seen
    let in_zone = |audio_zone_id| PlaybackTarget::AudioZone { audio_zone_id };
    let left = moosicbox_session::update_session(
        &library,
        &UpdateSession {
            session_id,
            playback_target: in_zone(kitchen.id),
            ..UpdateSession::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(left, Some(in_zone(living_room.id)));
    let zone = moosicbox_session::get_session_audio_zone(&library, &config, session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((zone.id, zone.name.as_str()), (kitchen.id, "Kitchen"));
}

#[test_log::test(switchy_async::test)]
async fn a_session_without_a_zone_has_none() {
    let library = library().await;
    let config = config().await;

    let session_id = session(&library, None).await;

    assert_eq!(
        moosicbox_session::get_session_audio_zone(&library, &config, session_id)
            .await
            .unwrap(),
        None
    );
    // Nor does a session that doesn't exist
    assert_eq!(
        moosicbox_session::get_session_audio_zone(&library, &config, session_id + 1)
            .await
            .unwrap(),
        None
    );
}

#[test_log::test(switchy_async::test)]
async fn a_zone_since_deleted_is_none() {
    let library = library().await;
    let config = config().await;

    let zone = moosicbox_audio_zone::create_audio_zone(
        &config,
        &CreateAudioZone {
            name: "Gone".into(),
        },
    )
    .await
    .unwrap();
    let session_id = session(&library, Some(zone.id)).await;
    moosicbox_audio_zone::delete_audio_zone(&config, zone.id)
        .await
        .unwrap();

    assert_eq!(
        moosicbox_session::get_session_audio_zone(&library, &config, session_id)
            .await
            .unwrap(),
        None
    );
}
