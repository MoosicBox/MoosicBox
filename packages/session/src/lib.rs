//! Session and connection management for `MoosicBox`.
//!
//! This crate provides functionality for managing playback sessions, playlists, connections,
//! and audio zones. It handles session state management, player registration, and coordination
//! between audio outputs.
//!
//! # Features
//!
//! * `api` - Enables REST API endpoints for session management
//! * `events` - Enables event notification system for player updates
//! * `openapi` - Enables `OpenAPI` documentation generation
//! * Audio format features: `aac`, `flac`, `mp3`, `opus`
//!
//! # Main Entry Points
//!
//! Session management:
//! * [`get_session`] - Retrieve a session by ID
//! * [`create_session`] - Create a new playback session
//! * [`update_session`] - Update an existing session
//! * [`delete_session`] - Delete a session
//!
//! Connection and player management:
//! * [`register_connection`] - Register a new connection with players
//! * [`create_player`] - Create a player for a connection
//! * [`get_players`] - Get all players for a connection
//!
//! # Examples
//!
//! ```rust,no_run
//! # use moosicbox_session::{get_session, models::CreateSession};
//! # use switchy_database::profiles::LibraryDatabase;
//! # async fn example(db: LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
//! // Retrieve a session by ID
//! let session = get_session(&db, 1).await?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_audio_zone::models::{AudioZone, Player};
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_media_models::ApiMediaItem;
use moosicbox_session_models::{
    CreateSession, PlaybackTarget, Session, SessionPlaylist, UpdateSession,
};
use switchy_database::{config::ConfigDatabase, profiles::LibraryDatabase};

use crate::db::{Updated, Updater};

mod db;

pub mod schedule;

/// Session data models and types.
///
/// This module re-exports types from `moosicbox_session_models`, including:
/// * [`models::Session`] - A playback session
/// * [`models::SessionPlaylist`] - A session's playlist
/// * [`models::CreateSession`] - Parameters for creating a new session
/// * [`models::UpdateSession`] - Parameters for updating a session
/// * [`models::Connection`] - A registered connection
/// * [`models::RegisterPlayer`] - Parameters for registering a player
pub use moosicbox_session_models as models;
use thiserror::Error;

/// REST API endpoints for session management.
///
/// Available when the `api` feature is enabled. Provides HTTP endpoints for
/// managing sessions, playlists, connections, and players.
#[cfg(feature = "api")]
pub mod api;

/// Event notification system for player updates.
///
/// Available when the `events` feature is enabled. Provides a subscription-based
/// event system for listening to player state changes.
#[cfg(feature = "events")]
pub mod events;

/// Retrieves all items in a session playlist, in order.
///
/// # Errors
///
/// * If a database error occurs
/// * If a stored item can't be parsed
pub async fn get_session_playlist_items(
    db: &LibraryDatabase,
    session_playlist_id: u64,
) -> Result<Vec<ApiMediaItem>, DatabaseFetchError> {
    crate::db::get_session_playlist_items(db, session_playlist_id).await
}

/// Retrieves the playlist associated with a session.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_session_playlist(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<Option<SessionPlaylist>, DatabaseFetchError> {
    crate::db::get_session_playlist(db, session_id).await
}

/// Retrieves the audio zone a session plays in, with its players.
///
/// Which zone a session plays in is kept with the session, in the profile's library
/// database, while the zones and their players are server-wide, in the config database.
///
/// # Errors
///
/// * If a database error occurs reading either database
pub async fn get_session_audio_zone(
    library_db: &LibraryDatabase,
    config_db: &ConfigDatabase,
    session_id: u64,
) -> Result<Option<AudioZone>, DatabaseFetchError> {
    let Some(audio_zone_id) = crate::db::get_session_audio_zone_id(library_db, session_id).await?
    else {
        return Ok(None);
    };

    moosicbox_audio_zone::get_zone(config_db, audio_zone_id).await
}

/// Checks whether a session is currently playing.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_session_playing(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<bool>, DatabaseFetchError> {
    crate::db::get_session_playing(db, id).await
}

/// Retrieves a session by its ID.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_session(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<Session>, DatabaseFetchError> {
    crate::db::get_session(db, id).await
}

/// Retrieves all sessions.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_sessions(db: &LibraryDatabase) -> Result<Vec<Session>, DatabaseFetchError> {
    crate::db::get_sessions(db).await
}

/// Creates a new playback session.
///
/// # Errors
///
/// * If a database error occurs
pub async fn create_session(
    db: &LibraryDatabase,
    session: &CreateSession,
) -> Result<Session, DatabaseFetchError> {
    crate::db::create_session(db, session).await
}

/// Updates an existing session with new settings: all of them or, if it fails, none.
///
/// Returns the target the session played on until now, if this moves it to another one. That
/// its history or schedules couldn't be kept up to date is only logged.
///
/// # Errors
///
/// * If a database error occurs
pub async fn update_session(
    db: &LibraryDatabase,
    session: &UpdateSession,
) -> Result<Option<PlaybackTarget>, DatabaseFetchError> {
    let updated = crate::db::update_session(db, session, Updater::User).await?;
    after_update(db, session).await;

    Ok(match updated {
        Updated::MovedFrom(target) => Some(target),
        Updated::InPlace | Updated::Left => None,
    })
}

/// [`update_session`] with what a player tells of itself. That never moves the session: it
/// is ignored if the session has left the player since.
///
/// Returns whether the session was updated.
///
/// # Errors
///
/// * If a database error occurs
pub async fn update_session_from_player(
    db: &LibraryDatabase,
    session: &UpdateSession,
) -> Result<bool, DatabaseFetchError> {
    if crate::db::update_session(db, session, Updater::Player).await? == Updated::Left {
        return Ok(false);
    }
    after_update(db, session).await;

    Ok(true)
}

/// Keeps the history and the schedules of a session up to date with an update of it. The
/// update is made already, so what fails here is no error of it.
async fn after_update(db: &LibraryDatabase, session: &UpdateSession) {
    let id = session.session_id;
    if (session.playing.is_some() || session.position.is_some() || session.playlist.is_some())
        && let Err(e) = record_current_item(db, id).await
    {
        log::error!("Failed to add what session {id} plays to the history: {e:?}");
    }

    match schedule::on_session_updated(db, session).await {
        Ok(true) => {
            #[cfg(feature = "events")]
            trigger_schedules_updated();
        }
        Ok(false) => {}
        Err(e) => log::error!("Failed to update the schedules of session {id}: {e:?}"),
    }
}

/// Tells the schedules-updated listeners that a session's schedules changed.
#[cfg(feature = "events")]
fn trigger_schedules_updated() {
    switchy_async::runtime::Handle::current().spawn_with_name(
        "session: schedules updated event",
        async move {
            if let Err(e) = crate::events::trigger_schedules_updated_event().await {
                moosicbox_assert::die_or_error!("Failed to trigger event: {e:?}");
            }
        },
    );
}

/// Schedules a session's start or stop, replacing the one it had, and tells
/// the schedules-updated listeners.
///
/// # Errors
///
/// * See [`schedule::set_schedule`]
pub async fn set_session_schedule(
    db: &LibraryDatabase,
    request: &models::CreateSessionSchedule,
) -> Result<models::SessionSchedule, schedule::ScheduleError> {
    let schedule = schedule::set_schedule(db, request).await?;

    #[cfg(feature = "events")]
    trigger_schedules_updated();

    Ok(schedule)
}

/// Cancels a session's start or stop, if it has one, and tells the
/// schedules-updated listeners.
///
/// # Errors
///
/// * If a database error occurs
pub async fn delete_session_schedule(
    db: &LibraryDatabase,
    session_id: u64,
    action: models::ScheduleAction,
) -> Result<(), DatabaseFetchError> {
    schedule::delete_schedule(db, session_id, action).await?;

    #[cfg(feature = "events")]
    trigger_schedules_updated();

    Ok(())
}

/// Adds the session's current item to the play history if the session is
/// playing it and it isn't already the session's latest play.
async fn record_current_item(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<(), DatabaseFetchError> {
    let Some(session) = crate::db::get_session(db, session_id).await? else {
        return Ok(());
    };
    if !session.playing {
        return Ok(());
    }
    let Some(item) = session
        .position
        .and_then(|position| session.playlist.items.get(usize::from(position)))
    else {
        return Ok(());
    };

    crate::db::record_play(db, session_id, item).await
}

/// Returns the most recently played items across all sessions, newest first.
///
/// # Errors
///
/// * If a database error occurs
/// * If a stored item can't be parsed
pub async fn get_play_history(
    db: &LibraryDatabase,
    limit: usize,
) -> Result<Vec<models::ApiPlayedItem>, DatabaseFetchError> {
    crate::db::get_play_history(db, limit).await
}

/// Deletes a session by its ID.
///
/// # Errors
///
/// * If a database error occurs
pub async fn delete_session(
    db: &LibraryDatabase,
    session_id: u64,
) -> Result<(), DatabaseFetchError> {
    crate::db::delete_session(db, session_id).await
}

/// Retrieves all registered connections.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_connections(
    db: &ConfigDatabase,
) -> Result<Vec<models::Connection>, DatabaseFetchError> {
    crate::db::get_connections(db).await
}

/// Registers a new connection with its associated players.
///
/// # Errors
///
/// * If a database error occurs
pub async fn register_connection(
    db: &ConfigDatabase,
    connection: &models::RegisterConnection,
) -> Result<models::Connection, DatabaseFetchError> {
    let result = crate::db::register_connection(db, connection).await?;

    for player in &connection.players {
        create_player(db, &connection.connection_id, player).await?;
    }
    crate::db::mark_missing_players_unavailable(db, &connection.connection_id, &connection.players)
        .await?;

    let players = get_players(db, &result.id).await?;

    Ok(models::Connection {
        id: result.id,
        name: result.name,
        created: result.created,
        updated: result.updated,
        players,
    })
}

/// Deletes a connection by its ID.
///
/// # Errors
///
/// * If a database error occurs
pub async fn delete_connection(
    db: &ConfigDatabase,
    connection_id: &str,
) -> Result<(), DatabaseFetchError> {
    crate::db::delete_connection(db, connection_id).await
}

/// Forgets a connection and its players, telling listeners the players
/// changed. A connection that's still running registers itself again.
///
/// # Errors
///
/// * If a database error occurs
pub async fn forget_connection(
    db: &ConfigDatabase,
    connection_id: &str,
) -> Result<(), DatabaseFetchError> {
    crate::db::delete_connection(db, connection_id).await?;

    #[cfg(feature = "events")]
    switchy_async::runtime::Handle::current().spawn_with_name(
        "forget_connection updated_events",
        async move {
            if let Err(e) = crate::events::trigger_players_updated_event().await {
                moosicbox_assert::die_or_error!("Failed to trigger event: {e:?}");
            }
        },
    );

    Ok(())
}

/// Retrieves all players associated with a connection.
///
/// # Errors
///
/// * If a database error occurs
pub async fn get_players(
    db: &ConfigDatabase,
    connection_id: &str,
) -> Result<Vec<Player>, DatabaseFetchError> {
    crate::db::get_players(db, connection_id).await
}

/// Creates a new player for a connection.
///
/// # Errors
///
/// * If a database error occurs
pub async fn create_player(
    db: &ConfigDatabase,
    connection_id: &str,
    player: &models::RegisterPlayer,
) -> Result<Player, DatabaseFetchError> {
    let result = crate::db::create_player(db, connection_id, player).await?;

    #[cfg(feature = "events")]
    {
        switchy_async::runtime::Handle::current().spawn_with_name(
            "create_player updated_events",
            async move {
                if let Err(e) = crate::events::trigger_players_updated_event().await {
                    moosicbox_assert::die_or_error!("Failed to trigger event: {e:?}");
                }
            },
        );
    }

    Ok(result)
}

/// Error type for player creation operations.
#[derive(Debug, Error)]
pub enum CreatePlayersError {
    /// Database operation failed.
    #[error(transparent)]
    Db(#[from] DatabaseFetchError),
    /// The specified connection ID does not exist.
    #[error("Invalid connection")]
    InvalidConnection,
}

/// Creates multiple players for a connection.
///
/// # Errors
///
/// * If a database error occurs
/// * If the specified connection does not exist
pub async fn create_players(
    db: &ConfigDatabase,
    connection_id: &str,
    players: &[models::RegisterPlayer],
) -> Result<Vec<Player>, CreatePlayersError> {
    let connections = crate::db::get_connections(db).await?;
    if !connections.iter().any(|x| x.id == connection_id) {
        return Err(CreatePlayersError::InvalidConnection);
    }

    let mut results = vec![];

    for player in players {
        results.push(crate::db::create_player(db, connection_id, player).await?);
    }
    crate::db::mark_missing_players_unavailable(db, connection_id, players).await?;

    #[cfg(feature = "events")]
    {
        switchy_async::runtime::Handle::current().spawn_with_name(
            "create_players updated_events",
            async move {
                if let Err(e) = crate::events::trigger_players_updated_event().await {
                    moosicbox_assert::die_or_error!("Failed to trigger event: {e:?}");
                }
            },
        );
    }

    Ok(results)
}

/// Deletes a player by its ID.
///
/// # Errors
///
/// * If a database error occurs
pub async fn delete_player(db: &ConfigDatabase, player_id: u64) -> Result<(), DatabaseFetchError> {
    crate::db::delete_player(db, player_id).await?;

    #[cfg(feature = "events")]
    {
        switchy_async::runtime::Handle::current().spawn_with_name(
            "delete_player updated_events",
            async move {
                if let Err(e) = crate::events::trigger_players_updated_event().await {
                    moosicbox_assert::die_or_error!("Failed to trigger event: {e:?}");
                }
            },
        );
    }

    Ok(())
}

/// Removes the library track `id` from every session playlist, returning the
/// removed item, if any.
///
/// # Errors
///
/// * If a database error occurs
/// * If a removed item can't be parsed
pub async fn delete_library_track_from_session_playlists(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<ApiMediaItem>, DatabaseFetchError> {
    crate::db::delete_library_track_from_session_playlists(db, id).await
}

/// Removes the library tracks `ids` (every library track with `None`) from every
/// session playlist, returning the removed items. Other sources' tracks and videos
/// stay.
///
/// # Errors
///
/// * If a database error occurs
/// * If a removed item can't be parsed
pub async fn delete_library_tracks_from_session_playlists(
    db: &LibraryDatabase,
    ids: Option<&[u64]>,
) -> Result<Vec<ApiMediaItem>, DatabaseFetchError> {
    crate::db::delete_library_tracks_from_session_playlists(db, ids).await
}

/// Updates the audio output IDs for a session based on its playback target.
///
/// # Errors
///
/// * If the audio zone fails to be fetched
pub async fn update_session_audio_output_ids(
    session: &UpdateSession,
    db: &ConfigDatabase,
) -> Result<Vec<String>, DatabaseFetchError> {
    Ok(match &session.playback_target {
        PlaybackTarget::AudioZone { audio_zone_id } => {
            let Some(output) = moosicbox_audio_zone::get_zone(db, *audio_zone_id).await? else {
                return Ok(vec![]);
            };

            output
                .players
                .into_iter()
                .map(|x| x.audio_output_id)
                .collect::<Vec<_>>()
        }
        PlaybackTarget::ConnectionOutput { output_id, .. } => vec![output_id.to_owned()],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    mod player_availability {
        use std::sync::Arc;

        use super::*;
        use crate::models::{RegisterConnection, RegisterPlayer};

        async fn config() -> ConfigDatabase {
            let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
            moosicbox_schema::migrate_config_sqlite(&*db).await.unwrap();
            ConfigDatabase::from(Arc::new(db))
        }

        fn output(id: &str) -> RegisterPlayer {
            RegisterPlayer {
                audio_output_id: id.into(),
                name: id.into(),
            }
        }

        async fn availability(db: &ConfigDatabase) -> Vec<(String, bool)> {
            get_players(db, "laptop")
                .await
                .unwrap()
                .into_iter()
                .map(|player| (player.audio_output_id, player.available))
                .collect()
        }

        #[test_log::test(switchy_async::test)]
        async fn outputs_a_device_stops_reporting_stay_but_are_unavailable() {
            let db = config().await;
            register_connection(
                &db,
                &RegisterConnection {
                    connection_id: "laptop".into(),
                    name: "Laptop".into(),
                    players: vec![output("cpal:Speakers"), output("cpal:Headphones")],
                },
            )
            .await
            .unwrap();
            create_players(&db, "laptop", &[output("upnp:tv")])
                .await
                .unwrap();

            // The headphones were unplugged; the TV is another kind of output
            create_players(&db, "laptop", &[output("cpal:Speakers")])
                .await
                .unwrap();
            assert_eq!(
                availability(&db).await,
                [
                    ("cpal:Speakers".to_string(), true),
                    ("cpal:Headphones".to_string(), false),
                    ("upnp:tv".to_string(), true),
                ]
            );

            // Plugged back in
            create_players(
                &db,
                "laptop",
                &[output("cpal:Speakers"), output("cpal:Headphones")],
            )
            .await
            .unwrap();
            assert!(
                availability(&db)
                    .await
                    .iter()
                    .all(|(_, available)| *available)
            );

            forget_connection(&db, "laptop").await.unwrap();
            assert_eq!(availability(&db).await, []);
        }
    }

    #[test_log::test]
    fn test_create_players_error_display() {
        let err = CreatePlayersError::InvalidConnection;
        assert_eq!(err.to_string(), "Invalid connection");
    }

    #[test_log::test]
    fn test_create_players_error_db_variant() {
        let db_err = DatabaseFetchError::InvalidRequest;
        let err = CreatePlayersError::Db(db_err);
        // Just verify it's the Db variant and displays something
        assert!(matches!(err, CreatePlayersError::Db(_)));
    }

    #[test_log::test]
    fn test_create_players_error_from_database_error() {
        let db_err = DatabaseFetchError::InvalidRequest;
        let err: CreatePlayersError = db_err.into();
        assert!(matches!(err, CreatePlayersError::Db(_)));
    }

    #[test_log::test]
    fn test_playback_target_default_from_str_audio_zone() {
        let result = PlaybackTarget::default_from_str("AUDIO_ZONE");
        assert!(result.is_some());
        assert!(matches!(
            result.unwrap(),
            PlaybackTarget::AudioZone { audio_zone_id: 0 }
        ));
    }

    #[test_log::test]
    fn test_playback_target_default_from_str_connection_output() {
        let result = PlaybackTarget::default_from_str("CONNECTION_OUTPUT");
        assert!(result.is_some());
        match result.unwrap() {
            PlaybackTarget::ConnectionOutput {
                connection_id,
                output_id,
            } => {
                assert_eq!(connection_id.len(), 0);
                assert_eq!(output_id.len(), 0);
            }
            PlaybackTarget::AudioZone { .. } => panic!("Expected ConnectionOutput variant"),
        }
    }

    #[test_log::test]
    fn test_playback_target_default_from_str_unknown_returns_none() {
        let result = PlaybackTarget::default_from_str("UNKNOWN_TYPE");
        assert!(result.is_none());
    }

    #[test_log::test]
    fn test_playback_target_default_from_str_case_sensitive() {
        // The function is case-sensitive based on SCREAMING_SNAKE_CASE strum serialization
        assert!(PlaybackTarget::default_from_str("audio_zone").is_none());
        assert!(PlaybackTarget::default_from_str("Audio_Zone").is_none());
        assert!(PlaybackTarget::default_from_str("connection_output").is_none());
    }

    #[test_log::test]
    fn test_playback_target_default_from_str_empty_string() {
        let result = PlaybackTarget::default_from_str("");
        assert!(result.is_none());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_false_when_no_fields_set() {
        let session = models::UpdateSession::default();
        assert!(!session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_true_when_play_is_set() {
        let session = models::UpdateSession {
            play: Some(true),
            ..Default::default()
        };
        assert!(session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_true_when_stop_is_set() {
        let session = models::UpdateSession {
            stop: Some(true),
            ..Default::default()
        };
        assert!(session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_true_when_active_is_set() {
        let session = models::UpdateSession {
            active: Some(false),
            ..Default::default()
        };
        assert!(session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_true_when_playing_is_set() {
        let session = models::UpdateSession {
            playing: Some(true),
            ..Default::default()
        };
        assert!(session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_true_when_position_is_set() {
        let session = models::UpdateSession {
            position: Some(5),
            ..Default::default()
        };
        assert!(session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_true_when_volume_is_set() {
        let session = models::UpdateSession {
            volume: Some(0.5),
            ..Default::default()
        };
        assert!(session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_true_when_seek_is_set() {
        let session = models::UpdateSession {
            seek: Some(30.0),
            ..Default::default()
        };
        assert!(session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_true_when_playlist_is_set() {
        let session = models::UpdateSession {
            playlist: Some(models::UpdateSessionPlaylist::default()),
            ..Default::default()
        };
        assert!(session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_returns_true_when_media_quality_is_set() {
        // Players resolve sources at it, so a new one restarts what's playing
        let session = models::UpdateSession {
            media_quality: Some(moosicbox_media_models::MediaQualityRequest::audio_only(
                moosicbox_media_models::AudioQualityTier::Low,
            )),
            ..Default::default()
        };
        assert!(session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_false_when_only_name_changed() {
        // name is not a playback field, so playback_updated should return false
        let session = models::UpdateSession {
            name: Some("New Session Name".to_string()),
            ..Default::default()
        };
        assert!(!session.playback_updated());
    }

    #[test_log::test]
    fn test_update_session_playback_updated_false_when_only_quality_changed() {
        {
            use moosicbox_music_models::PlaybackQuality;

            // quality is not checked by playback_updated, so should return false
            let session = models::UpdateSession {
                quality: Some(PlaybackQuality::default()),
                ..Default::default()
            };
            assert!(!session.playback_updated());
        }
    }
}
