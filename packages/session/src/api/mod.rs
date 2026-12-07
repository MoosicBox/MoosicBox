//! REST API endpoints for session management.
//!
//! This module provides HTTP endpoints for managing sessions, playlists, connections,
//! and players through a REST API. It integrates with the Actix-Web framework and
//! optionally provides `OpenAPI` documentation.
//!
//! # Endpoints
//!
//! Session operations:
//! * GET `/session` - Retrieve a specific session
//! * GET `/sessions` - List all sessions with pagination
//! * GET `/session-playlist` - Get a session's playlist
//! * GET `/session-playlist-items` - Get the items (tracks and videos) in a session playlist
//! * GET `/session-audio-zone` - Get a session's audio zone
//! * GET `/session-playing` - Check if a session is currently playing
//! * GET `/play-history` - The most recently played items
//! * GET `/schedules` - A session's sleep timer and scheduled start
//! * POST `/schedules` - Set a session's sleep timer or scheduled start
//! * DELETE `/schedules` - Cancel a session's sleep timer or scheduled start
//!
//! Connection and player operations:
//! * POST `/register-connection` - Register a new connection
//! * POST `/register-players` - Register players for a connection
//! * DELETE `/connection` - Forget a connection and its players
//!
//! # Example
//!
//! ```rust,no_run
//! # use actix_web::App;
//! # use moosicbox_session::api::bind_services;
//! let app = App::new().service(
//!     bind_services(actix_web::web::scope("/session"))
//! );
//! ```

#![allow(clippy::needless_for_each)]

use actix_web::{
    Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorInternalServerError, ErrorNotFound},
    route,
    web::{self, Json},
};
use moosicbox_audio_zone::models::{ApiAudioZone, ApiPlayer};
use moosicbox_media_models::ApiMediaItem;
use moosicbox_paging::Page;
use moosicbox_session_models::{
    ApiConnection, CreateSessionSchedule, RegisterConnection, ScheduleAction, SessionSchedule,
};
#[cfg(feature = "openapi")]
use moosicbox_session_models::{
    ScheduleDay, ScheduleRepeat, ScheduleRun, ScheduleRunResult, ScheduleTrigger, ScheduleWhen,
};
use serde::Deserialize;
use switchy_database::{config::ConfigDatabase, profiles::LibraryDatabase};

use crate::{
    CreatePlayersError,
    models::{ApiPlayedItem, ApiSession, ApiSessionPlaylist, RegisterPlayer},
    schedule::ScheduleError,
};

/// API data models for session endpoints.
pub mod models;

/// Binds session-related API endpoints to an Actix-Web scope.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(session_playlist_endpoint)
        .service(session_playlist_items_endpoint)
        .service(session_audio_zone_endpoint)
        .service(session_playing_endpoint)
        .service(play_history_endpoint)
        .service(session_endpoint)
        .service(sessions_endpoint)
        .service(register_players_endpoint)
        .service(register_connection_endpoint)
        .service(forget_connection_endpoint)
        .service(schedules_endpoint)
        .service(set_schedule_endpoint)
        .service(delete_schedule_endpoint)
}

/// `OpenAPI` documentation structure for session-related endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Session")),
    paths(
        session_playlist_endpoint,
        session_playlist_items_endpoint,
        session_audio_zone_endpoint,
        session_playing_endpoint,
        play_history_endpoint,
        session_endpoint,
        sessions_endpoint,
        register_players_endpoint,
        forget_connection_endpoint,
        schedules_endpoint,
        set_schedule_endpoint,
        delete_schedule_endpoint,
    ),
    components(schemas(
        CreateSessionSchedule,
        ScheduleAction,
        ScheduleDay,
        ScheduleRepeat,
        ScheduleRun,
        ScheduleRunResult,
        ScheduleTrigger,
        ScheduleWhen,
        SessionSchedule,
        ApiPlayedItem,
        ApiMediaItem,
        ApiSessionPlaylist,
        ApiPlayer,
        ApiSession,
        RegisterPlayer,
    ))
)]
pub struct Api;

/// Query parameters for fetching session playlist items.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSessionPlaylistItems {
    /// The ID of the session playlist to fetch items for.
    session_playlist_id: u64,
    /// Optional pagination offset.
    offset: Option<u32>,
    /// Optional pagination limit.
    limit: Option<u32>,
}

/// Retrieves paginated items from a session playlist.
///
/// # Errors
///
/// * If reading session playlist items from the database fails
///
/// # Panics
///
/// * If the number of items exceeds `u32::MAX`
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        get,
        path = "/session-playlist-items",
        description = "Get the items (tracks and videos) in a session playlist, in order",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("sessionPlaylistId" = u64, Query, description = "Session playlist ID to fetch items for"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses(
            (
                status = 200,
                description = "A paginated response of items for the session playlist",
                body = Value,
            )
        )
    )
)]
#[route("/session-playlist-items", method = "GET")]
pub async fn session_playlist_items_endpoint(
    query: web::Query<GetSessionPlaylistItems>,
    db: LibraryDatabase,
) -> Result<Json<Page<ApiMediaItem>>> {
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(30);
    let outputs = crate::get_session_playlist_items(&db, query.session_playlist_id)
        .await
        .map_err(ErrorInternalServerError)?;
    let total = u32::try_from(outputs.len()).unwrap();
    let outputs = outputs
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect::<Vec<_>>();

    Ok(Json(Page::WithTotal {
        items: outputs,
        offset,
        limit,
        total,
    }))
}

/// Query parameters for fetching the play history.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetPlayHistory {
    /// How many plays to return, newest first. Defaults to 50, at most 500.
    limit: Option<usize>,
}

/// Retrieves the most recently played items across all sessions.
///
/// # Errors
///
/// * If reading the play history from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        get,
        path = "/play-history",
        description = "Get the most recently played items (tracks and videos), newest first",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("limit" = Option<usize>, Query, description = "How many plays to return (default 50, max 500)"),
        ),
        responses(
            (
                status = 200,
                description = "The most recently played items",
                body = Vec<ApiPlayedItem>,
            )
        )
    )
)]
#[route("/play-history", method = "GET")]
pub async fn play_history_endpoint(
    query: web::Query<GetPlayHistory>,
    db: LibraryDatabase,
) -> Result<Json<Vec<ApiPlayedItem>>> {
    let limit = query.limit.unwrap_or(50).min(500);
    let history = crate::get_play_history(&db, limit)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(Json(history))
}

/// Query parameters for fetching a session playlist.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSessionPlaylist {
    /// The ID of the session playlist to fetch.
    session_playlist_id: u64,
}

/// Retrieves a session playlist by its ID.
///
/// # Errors
///
/// * If reading the session playlist from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        get,
        path = "/session-playlist",
        description = "Get a session playlist by ID",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("sessionPlaylistId" = u64, Query, description = "Session playlist ID to fetch"),
        ),
        responses(
            (
                status = 200,
                description = "The session playlist, if it exists",
                body = Option<ApiSessionPlaylist>,
            )
        )
    )
)]
#[route("/session-playlist", method = "GET")]
pub async fn session_playlist_endpoint(
    query: web::Query<GetSessionPlaylist>,
    db: LibraryDatabase,
) -> Result<Json<Option<ApiSessionPlaylist>>> {
    let playlist = crate::get_session_playlist(&db, query.session_playlist_id)
        .await
        .map_err(ErrorInternalServerError)?
        .map(Into::into);

    Ok(Json(playlist))
}

/// Query parameters for fetching a session's audio zone.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSessionActivePlayers {
    /// The ID of the session to fetch the audio zone for.
    session_id: u64,
}

/// Retrieves the audio zone configuration for a session.
///
/// # Errors
///
/// * If reading the session audio zone from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        get,
        path = "/session-audio-zone",
        description = "Get a session audio zone by session ID",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("sessionId" = u64, Query, description = "Session ID to fetch the audio zone for"),
        ),
        responses(
            (
                status = 200,
                description = "The session's active audio zone",
                body = Value,
            )
        )
    )
)]
#[route("/session-audio-zone", method = "GET")]
pub async fn session_audio_zone_endpoint(
    query: web::Query<GetSessionActivePlayers>,
    db: LibraryDatabase,
    config_db: ConfigDatabase,
) -> Result<Json<Option<ApiAudioZone>>> {
    let zone = crate::get_session_audio_zone(&db, &config_db, query.session_id)
        .await
        .map_err(ErrorInternalServerError)?
        .map(Into::into);

    Ok(Json(zone))
}

/// Query parameters for checking if a session is playing.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSessionPlaying {
    /// The ID of the session to check.
    session_id: u64,
}

/// Checks if a session is currently playing.
///
/// # Errors
///
/// * If reading the session playing state from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        get,
        path = "/session-playing",
        description = "Get if the session is currently playing",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("sessionId" = u64, Query, description = "Session ID to fetch active players for"),
        ),
        responses(
            (
                status = 200,
                description = "Whether the session is playing or not",
                body = Option<bool>,
            )
        )
    )
)]
#[route("/session-playing", method = "GET")]
pub async fn session_playing_endpoint(
    query: web::Query<GetSessionPlaying>,
    db: LibraryDatabase,
) -> Result<Json<Option<bool>>> {
    let playing = crate::get_session_playing(&db, query.session_id)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(Json(playing))
}

/// Query parameters for fetching a session.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSession {
    /// The ID of the session to fetch.
    session_id: u64,
}

/// Retrieves a session by its ID.
///
/// # Errors
///
/// * If reading the session from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        get,
        path = "/session",
        description = "Get the session by ID",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("sessionId" = u64, Query, description = "Session ID to fetch"),
        ),
        responses(
            (
                status = 200,
                description = "The session",
                body = Option<ApiSession>,
            )
        )
    )
)]
#[route("/session", method = "GET")]
pub async fn session_endpoint(
    query: web::Query<GetSession>,
    db: LibraryDatabase,
) -> Result<Json<Option<ApiSession>>> {
    let session = crate::get_session(&db, query.session_id)
        .await
        .map_err(ErrorInternalServerError)?
        .map(Into::into);

    Ok(Json(session))
}

/// Query parameters for fetching all sessions.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSessions {
    /// Optional pagination offset.
    offset: Option<u32>,
    /// Optional pagination limit.
    limit: Option<u32>,
}

/// Retrieves all sessions with pagination support.
///
/// # Errors
///
/// * If reading sessions from the database fails
///
/// # Panics
///
/// * If the number of sessions exceeds `u32::MAX`
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        get,
        path = "/sessions",
        description = "Get all sessions",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses(
            (
                status = 200,
                description = "The session",
                body = Value,
            )
        )
    )
)]
#[route("/sessions", method = "GET")]
pub async fn sessions_endpoint(
    query: web::Query<GetSessions>,
    db: LibraryDatabase,
) -> Result<Json<Page<ApiSession>>> {
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(30);
    let sessions = crate::get_sessions(&db)
        .await
        .map_err(ErrorInternalServerError)?;
    let total = u32::try_from(sessions.len()).unwrap();
    let sessions = sessions
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .map(Into::into)
        .collect::<Vec<_>>();

    Ok(Json(Page::WithTotal {
        items: sessions,
        offset,
        limit,
        total,
    }))
}

/// Query parameters for registering players to a connection.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPlayers {
    /// The ID of the connection to register players to.
    connection_id: String,
}

impl From<CreatePlayersError> for actix_web::Error {
    fn from(e: CreatePlayersError) -> Self {
        match e {
            CreatePlayersError::Db(e) => ErrorInternalServerError(e),
            CreatePlayersError::InvalidConnection => ErrorNotFound(e),
        }
    }
}

/// Registers multiple players to a connection.
///
/// # Errors
///
/// * If the specified connection does not exist
/// * If creating players in the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        post,
        path = "/register-players",
        description = "Register the players to a connection",
        request_body = Vec<RegisterPlayer>,
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("connectionId" = Option<u32>, Query, description = "The ID of the connection to register the players to"),
        ),
        responses(
            (
                status = 200,
                description = "The successfully registered players",
                body = Vec<ApiPlayer>,
            )
        )
    )
)]
#[route("/register-players", method = "POST")]
pub async fn register_players_endpoint(
    players: web::Json<Vec<RegisterPlayer>>,
    query: web::Query<RegisterPlayers>,
    db: ConfigDatabase,
) -> Result<Json<Vec<ApiPlayer>>> {
    log::debug!("/register-players: {players:?}");
    let registered = crate::create_players(&db, &query.connection_id, &players)
        .await?
        .into_iter()
        .map(Into::into)
        .collect::<Vec<_>>();

    Ok(Json(registered))
}

/// Registers a new connection with its associated players.
///
/// # Errors
///
/// * If registering the connection or players in the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        post,
        path = "/register-connection",
        description = "Register the connection to a connection",
        request_body = Vec<RegisterPlayer>,
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (
                status = 200,
                description = "The successfully registered connection",
                body = Vec<ApiConnection>,
            )
        )
    )
)]
#[route("/register-connection", method = "POST")]
pub async fn register_connection_endpoint(
    connection: web::Json<RegisterConnection>,
    db: ConfigDatabase,
) -> Result<Json<ApiConnection>> {
    log::debug!("/register-connection: {connection:?}");
    let registered = crate::register_connection(&db, &connection)
        .await
        .map_err(ErrorInternalServerError)?
        .into();

    Ok(Json(registered))
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::http::StatusCode;
    use moosicbox_json_utils::database::DatabaseFetchError;

    #[test_log::test]
    fn test_create_players_error_db_maps_to_internal_server_error() {
        let db_err = DatabaseFetchError::InvalidRequest;
        let create_err = CreatePlayersError::Db(db_err);
        let actix_err: actix_web::Error = create_err.into();

        let response = actix_err.error_response();
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "Database errors should map to 500 Internal Server Error"
        );
    }

    #[test_log::test]
    fn test_create_players_error_invalid_connection_maps_to_not_found() {
        let create_err = CreatePlayersError::InvalidConnection;
        let actix_err: actix_web::Error = create_err.into();

        let response = actix_err.error_response();
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "InvalidConnection should map to 404 Not Found"
        );
    }

    #[actix_web::test]
    async fn the_queue_and_history_are_tagged_items() {
        use std::sync::Arc;

        use actix_web::{App, test};
        use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};
        use moosicbox_video_models::api::ApiVideo;
        use pretty_assertions::assert_eq;
        use serde_json::Value;
        use switchy_database::{Database, profiles::PROFILES};

        use crate::models::{CreateSession, CreateSessionPlaylist, PlaybackTarget, UpdateSession};

        const PROFILE: &str = "session_items_api";
        let db: Arc<Box<dyn Database>> =
            Arc::new(switchy_database_connection::init_sqlite_rusqlite(None).unwrap());
        moosicbox_schema::migrate_library_sqlite(&**db)
            .await
            .unwrap();
        PROFILES.add(PROFILE.to_string(), db.clone());
        let db = LibraryDatabase::from(db);

        let items: Vec<ApiMediaItem> = vec![
            ApiTrack {
                track_id: Id::Number(1),
                title: "Track".into(),
                api_source: ApiSource::library(),
                ..ApiTrack::default()
            }
            .into(),
            ApiVideo {
                video_id: Id::String("a".into()),
                title: "Video".into(),
                api_source: ApiSource::register("YouTube", "YouTube"),
                ..ApiVideo::default()
            }
            .into(),
        ];
        let session = crate::create_session(
            &db,
            &CreateSession {
                name: "Mixed".into(),
                audio_zone_id: None,
                playlist: CreateSessionPlaylist {
                    items: items.clone(),
                },
                media_quality: moosicbox_media_models::MediaQualityRequest::default(),
            },
        )
        .await
        .unwrap();
        crate::update_session(
            &db,
            &UpdateSession {
                session_id: session.id,
                profile: PROFILE.into(),
                playback_target: PlaybackTarget::default(),
                playing: Some(true),
                position: Some(1),
                ..UpdateSession::default()
            },
        )
        .await
        .unwrap();

        let app =
            test::init_service(App::new().service(bind_services(web::scope("/session")))).await;
        let get = |uri: &str| {
            test::TestRequest::get()
                .uri(&format!("/session{uri}"))
                .insert_header(("moosicbox-profile", PROFILE))
                .to_request()
        };

        let page: Value = test::call_and_read_body_json(
            &app,
            get(&format!(
                "/session-playlist-items?sessionPlaylistId={}&offset=1&limit=5",
                session.playlist.id
            )),
        )
        .await;
        assert_eq!(page["total"], 2);
        assert_eq!(page["items"][0]["type"], "VIDEO");
        assert_eq!(
            serde_json::from_value::<Vec<ApiMediaItem>>(page["items"].clone()).unwrap(),
            items[1..].to_vec()
        );

        let history: Value = test::call_and_read_body_json(&app, get("/play-history")).await;
        assert_eq!(history[0]["item"]["type"], "VIDEO");
        assert_eq!(history[0]["item"]["videoId"], "a");
        let history: Vec<ApiPlayedItem> = serde_json::from_value(history).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].item, items[1]);

        let session: Value =
            test::call_and_read_body_json(&app, get(&format!("/session?sessionId={}", session.id)))
                .await;
        assert_eq!(session["playlist"]["items"][0]["type"], "TRACK");
        assert_eq!(
            session["mediaQuality"],
            serde_json::json!({"audio": "HIGHEST", "video": "NONE"})
        );

        // The old route is gone
        let response =
            test::call_service(&app, get("/session-playlist-tracks?sessionPlaylistId=1")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

/// Query parameters naming a connection.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionQuery {
    /// The connection's ID.
    connection_id: String,
}

/// Forgets a connection and its players, such as a device that's gone. A
/// connection that's still running registers itself again.
///
/// # Errors
///
/// * If deleting the connection from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        delete,
        path = "/connection",
        description = "Forget a connection and its players",
        params(
            ("connectionId" = String, Query, description = "The connection's ID"),
        ),
        responses((status = 204, description = "The connection is forgotten"))
    )
)]
#[route("/connection", method = "DELETE")]
pub async fn forget_connection_endpoint(
    query: web::Query<ConnectionQuery>,
    db: ConfigDatabase,
) -> Result<actix_web::HttpResponse> {
    crate::forget_connection(&db, &query.connection_id)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(actix_web::HttpResponse::NoContent().finish())
}

/// Query parameters naming a session.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSchedulesQuery {
    /// The session's ID.
    session_id: u64,
}

/// Query parameters naming a session's schedule.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionScheduleQuery {
    /// The session's ID.
    session_id: u64,
    /// Which of its schedules: its start or its stop.
    action: ScheduleAction,
}

impl From<ScheduleError> for actix_web::Error {
    fn from(e: ScheduleError) -> Self {
        match e {
            ScheduleError::NoSession(_) => ErrorNotFound(e),
            ScheduleError::EndOfTrackStart
            | ScheduleError::NoCurrentTrack(_)
            | ScheduleError::InvalidTime { .. }
            | ScheduleError::MissingTimeZone
            | ScheduleError::UnknownTimeZone(_)
            | ScheduleError::StartOnlyOption
            | ScheduleError::FadeInTooLong => ErrorBadRequest(e),
            ScheduleError::Db(_) => ErrorInternalServerError(e),
        }
    }
}

/// Lists a session's sleep timer and scheduled start.
///
/// # Errors
///
/// * If reading the schedules from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        get,
        path = "/schedules",
        description = "Get a session's sleep timer and scheduled start, the earliest first",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("sessionId" = u64, Query, description = "The session's ID"),
        ),
        responses(
            (
                status = 200,
                description = "The session's schedules",
                body = Vec<SessionSchedule>,
            )
        )
    )
)]
#[route("/schedules", method = "GET")]
pub async fn schedules_endpoint(
    query: web::Query<SessionSchedulesQuery>,
    db: LibraryDatabase,
) -> Result<Json<Vec<SessionSchedule>>> {
    Ok(Json(
        crate::schedule::get_schedules(&db, query.session_id)
            .await
            .map_err(ErrorInternalServerError)?,
    ))
}

/// Sets a session's sleep timer or scheduled start, replacing the one it had.
///
/// # Errors
///
/// * If the session doesn't exist
/// * If a start is asked to wait for the end of a track
/// * If a sleep timer is asked to wait for the end of the current track and
///   the session has none
/// * If saving the schedule fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        post,
        path = "/schedules",
        description = "Set a session's sleep timer (STOP) or scheduled start (START), replacing the one it had",
        request_body = CreateSessionSchedule,
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The schedule", body = SessionSchedule),
            (status = 400, description = "A start can't wait for the end of a track, and a sleep timer can only wait for one while there's a current track. A time of day needs a valid time and an IANA time zone. Only a start can fade in or stop after a while, and a fade-in lasts at most 30 minutes"),
            (status = 404, description = "No such session"),
        )
    )
)]
#[route("/schedules", method = "POST")]
pub async fn set_schedule_endpoint(
    request: web::Json<CreateSessionSchedule>,
    db: LibraryDatabase,
) -> Result<Json<SessionSchedule>> {
    Ok(Json(crate::set_session_schedule(&db, &request).await?))
}

/// Cancels a session's sleep timer or scheduled start.
///
/// # Errors
///
/// * If deleting the schedule from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Session"],
        delete,
        path = "/schedules",
        description = "Cancel a session's sleep timer (STOP) or scheduled start (START)",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("sessionId" = u64, Query, description = "The session's ID"),
            ("action" = ScheduleAction, Query, description = "START or STOP"),
        ),
        responses((status = 204, description = "The schedule is cancelled, or there was none"))
    )
)]
#[route("/schedules", method = "DELETE")]
pub async fn delete_schedule_endpoint(
    query: web::Query<SessionScheduleQuery>,
    db: LibraryDatabase,
) -> Result<actix_web::HttpResponse> {
    crate::delete_session_schedule(&db, query.session_id, query.action)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(actix_web::HttpResponse::NoContent().finish())
}
