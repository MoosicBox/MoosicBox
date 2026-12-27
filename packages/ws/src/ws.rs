//! Core WebSocket message processing and connection management.
//!
//! This module provides the implementation for handling WebSocket connections,
//! processing messages, and managing session state. It includes connection
//! lifecycle management, message routing, and broadcasting updates to clients.

use core::fmt;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    future::Future,
    num::ParseIntError,
    pin::Pin,
    sync::{Arc, LazyLock, RwLock},
};

use async_trait::async_trait;
use moosicbox_audio_zone::models::CreateAudioZone;
use moosicbox_auth_models::DeviceRights;
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_session::{
    get_session_playlist,
    models::{
        ApiConnection, ApiSessionPlaylist, ApiUpdateSession, ApiUpdateSessionPlaylist, Connection,
        CreateSession, DeleteSession, PlaybackTarget, RegisterConnection, RegisterPlayer, Session,
        UpdateSession,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use switchy_database::{
    config::ConfigDatabase,
    profiles::{LibraryDatabase, PROFILES},
};
use thiserror::Error;

use crate::models::{
    AudioZoneWithSessionsPayload, ConnectionIdPayload, ConnectionsPayload, DownloadEventPayload,
    InboundPayload, OutboundPayload, PlaybackError, PlaybackErrorPayload, Refused, RefusedPayload,
    ScanEventPayload, SessionUpdatedPayload, SessionsPayload, YoutubeAuthHealthPayload,
};

/// The ID of the connection the server's own outputs are registered with.
pub const SERVER_CONNECTION_ID: &str = "self";

/// Response for websocket operations.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Response {
    /// HTTP-style status code indicating operation result.
    pub status_code: u16,
    /// Response message body.
    pub body: String,
}

/// Callback function executed when a session update affects a player.
pub type PlayerAction = fn(&UpdateSession) -> Pin<Box<dyn Future<Output = ()> + Send>>;

/// Context for a websocket connection.
#[derive(Clone, Default, Debug)]
pub struct WebsocketContext {
    /// Unique identifier for this connection.
    pub connection_id: String,
    /// Optional profile name associated with this connection.
    pub profile: Option<String>,
    /// Registered player actions that execute when sessions are updated.
    pub player_actions: Vec<(u64, PlayerAction)>,
    /// What the client's device may do.
    pub rights: DeviceRights,
}

/// Errors that can occur when sending websocket messages.
#[derive(Debug, Error)]
pub enum WebsocketSendError {
    /// Database fetch error
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Unknown error with details
    #[error("Unknown: {0}")]
    Unknown(String),
    /// Failed to parse integer value
    #[error(transparent)]
    ParseInt(#[from] ParseIntError),
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
}

/// Data associated with a websocket connection.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebsocketConnectionData {
    /// Whether the connection is currently playing audio.
    pub playing: bool,
}

/// Trait for sending messages via websocket.
#[async_trait]
pub trait WebsocketSender: Send + Sync {
    /// Sends a message to a specific connection.
    ///
    /// # Errors
    ///
    /// * If the websocket message fails to send
    async fn send(&self, connection_id: &str, data: &str) -> Result<(), WebsocketSendError>;

    /// Sends a message to all connections.
    ///
    /// # Errors
    ///
    /// * If the websocket message fails to send
    async fn send_all(&self, data: &str) -> Result<(), WebsocketSendError>;

    /// Sends a message to all connections except the specified one.
    ///
    /// # Errors
    ///
    /// * If the websocket message fails to send
    async fn send_all_except(
        &self,
        connection_id: &str,
        data: &str,
    ) -> Result<(), WebsocketSendError>;

    /// Sends a ping to all connections.
    ///
    /// # Errors
    ///
    /// * If the websocket ping fails to send
    async fn ping(&self) -> Result<(), WebsocketSendError>;
}

impl core::fmt::Debug for dyn WebsocketSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{{WebsocketSender}}")
    }
}

static CONNECTION_DATA: LazyLock<Arc<RwLock<BTreeMap<String, Connection>>>> =
    LazyLock::new(|| Arc::new(RwLock::new(BTreeMap::new())));

/// Errors that can occur when connecting to a websocket.
#[derive(Debug, Error)]
pub enum WebsocketConnectError {
    /// Unknown connection error
    #[error("Unknown")]
    Unknown,
}

/// Handles a websocket connection.
///
/// This returns a success [`Response`] after logging the connection event.
#[must_use]
pub fn connect(_sender: &impl WebsocketSender, context: &WebsocketContext) -> Response {
    log::debug!("Connected {}", context.connection_id);

    Response {
        status_code: 200,
        body: "Connected".into(),
    }
}

/// Errors that can occur when disconnecting from a websocket.
#[derive(Debug, Error)]
pub enum WebsocketDisconnectError {
    /// Database fetch error
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Websocket send error
    #[error(transparent)]
    WebsocketSend(#[from] WebsocketSendError),
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
}

/// Handles a websocket disconnection and cleans up connection state.
///
/// # Errors
///
/// * If the list of connections fails to serialize
/// * If a database error occurs when trying to delete the connection
/// * If a `WebsocketSendError` error occurs
///
/// # Panics
///
/// * If the connection data `RwLock` panics
pub async fn disconnect(
    db: &ConfigDatabase,
    sender: &impl WebsocketSender,
    context: &WebsocketContext,
) -> Result<Response, WebsocketDisconnectError> {
    let connections = {
        let mut connection_data = CONNECTION_DATA.write().unwrap();

        connection_data.remove(&context.connection_id);

        &serde_json::to_string(&connection_data.values().collect::<Vec<_>>())?
    };

    moosicbox_session::delete_connection(db, &context.connection_id).await?;

    sender.send(&context.connection_id, connections).await?;

    sender.send_all(&get_connections(db).await?).await?;

    log::debug!("Disconnected {}", context.connection_id);

    Ok(Response {
        status_code: 200,
        body: "Disconnected".into(),
    })
}

/// Processes an incoming websocket message and routes it to the appropriate handler.
///
/// Every message of a client comes through here, whether straight from it or through the
/// tunnel. One that the client's device doesn't have the rights for does nothing: the client
/// is told so ([`OutboundPayload::Refused`]).
///
/// # Errors
///
/// * If the incoming JSON cannot be deserialized into [`InboundPayload`]
/// * If the payload contains an invalid message type
/// * If message routing or handler execution fails
///
/// # Examples
///
/// ```rust,ignore
/// # use moosicbox_ws::{process_message, WebsocketContext, WebsocketSender};
/// # use serde_json::json;
/// # use switchy_database::config::ConfigDatabase;
/// # async fn demo(
/// #     db: &ConfigDatabase,
/// #     sender: &impl WebsocketSender,
/// # ) -> Result<(), moosicbox_ws::WebsocketMessageError> {
/// let context = WebsocketContext {
///     connection_id: "client-1".to_string(),
///     profile: Some("default".to_string()),
///     player_actions: vec![],
///     ..Default::default()
/// };
/// let body = json!({"type": "PING"});
///
/// let response = process_message(db, body, context, sender).await?;
/// assert_eq!(response.status_code, 200);
/// # Ok(())
/// # }
/// ```
pub async fn process_message(
    config_db: &ConfigDatabase,
    body: Value,
    context: WebsocketContext,
    sender: &impl WebsocketSender,
) -> Result<Response, WebsocketMessageError> {
    let payload: InboundPayload = serde_json::from_value(body).map_err(|e| {
        moosicbox_assert::die_or_error!("Invalid message type: {e:?}");
        WebsocketMessageError::InvalidMessageType
    })?;

    if context.rights < payload.required_rights() {
        return refuse(sender, &payload, &context).await;
    }

    message(config_db, sender, payload, &context).await
}

/// Tells the client why `payload` isn't done.
async fn refuse(
    sender: &impl WebsocketSender,
    payload: &InboundPayload,
    context: &WebsocketContext,
) -> Result<Response, WebsocketMessageError> {
    let rights = context.rights;
    log::warn!(
        "Refused {payload} from {} with the rights {}",
        context.connection_id,
        rights.as_str()
    );
    let message_type = serde_json::to_value(payload)?["type"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let refused = OutboundPayload::Refused(RefusedPayload {
        payload: Refused {
            message_type,
            rights,
            required_rights: payload.required_rights(),
            message: rights.refusal().to_string(),
        },
    });
    sender
        .send(
            &context.connection_id,
            &serde_json::to_value(refused)?.to_string(),
        )
        .await?;

    Ok(Response {
        status_code: 403,
        body: rights.refusal().into(),
    })
}

/// Errors that can occur when processing a websocket message.
#[derive(Debug, Error)]
pub enum WebsocketMessageError {
    /// Message is missing the required type field
    #[error("Missing message type")]
    MissingMessageType,
    /// Message type is not recognized or invalid
    #[error("Invalid message type")]
    InvalidMessageType,
    /// Message payload is invalid or malformed
    #[error("Invalid payload: '{0}' ({1})")]
    InvalidPayload(String, String),
    /// Message is missing the required payload
    #[error("Missing payload")]
    MissingPayload,
    /// Connection is missing the required profile
    #[error("Missing profile")]
    MissingProfile,
    /// Websocket send error
    #[error(transparent)]
    WebsocketSend(#[from] WebsocketSendError),
    /// Session update error
    #[error(transparent)]
    UpdateSession(#[from] UpdateSessionError),
    /// Database fetch error
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Unknown error with details
    #[error("Unknown {message:?}")]
    Unknown {
        /// Error message details
        message: String,
    },
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
}

/// Routes a parsed websocket message to its appropriate handler.
///
/// # Errors
///
/// * If the message requires a profile and the context profile is missing
/// * If websocket broadcasting fails
/// * If session or audio-zone database operations fail
/// * If outbound payload serialization fails
pub async fn message(
    config_db: &ConfigDatabase,
    sender: &impl WebsocketSender,
    message: InboundPayload,
    context: &WebsocketContext,
) -> Result<Response, WebsocketMessageError> {
    let message_type = message.as_ref().to_string();
    log::debug!(
        "Received message type {} from {}: {:?}",
        message_type,
        context.connection_id,
        message
    );
    let db = context.profile.as_ref().and_then(|x| PROFILES.get(x));
    match message {
        InboundPayload::GetConnectionId(_) => {
            get_connection_id(sender, context).await?;
            let db = db.ok_or(WebsocketMessageError::MissingProfile)?;
            broadcast_sessions(&db, sender, context, false).await?;
            Ok::<_, WebsocketMessageError>(())
        }
        InboundPayload::GetSessions(_) => {
            let db = db.ok_or(WebsocketMessageError::MissingProfile)?;
            broadcast_sessions(&db, sender, context, false).await?;
            Ok(())
        }
        InboundPayload::RegisterConnection(payload) => {
            register_connection(config_db, sender, context, &payload.payload).await?;

            sender.send_all(&get_connections(config_db).await?).await?;

            Ok(())
        }
        InboundPayload::RegisterPlayers(payload) => {
            register_players(config_db, sender, context, &payload.payload)
                .await
                .map_err(|e| WebsocketMessageError::Unknown {
                    message: e.to_string(),
                })?;

            broadcast_connections(config_db, sender)
                .await
                .map_err(|e| WebsocketMessageError::Unknown {
                    message: e.to_string(),
                })?;

            Ok(())
        }
        InboundPayload::CreateAudioZone(payload) => {
            let db = db.ok_or(WebsocketMessageError::MissingProfile)?;
            create_audio_zone(config_db, &db, sender, context, &payload.payload).await?;

            sender
                .send_all_except(&context.connection_id, &get_connections(config_db).await?)
                .await?;

            Ok(())
        }
        InboundPayload::CreateSession(payload) => {
            let db = db.ok_or(WebsocketMessageError::MissingProfile)?;
            create_session(&db, sender, context, &payload.payload).await?;
            Ok(())
        }
        InboundPayload::UpdateSession(payload) => {
            let db = db.ok_or(WebsocketMessageError::MissingProfile)?;
            update_session(config_db, &db, sender, Some(context), &payload.payload).await?;
            Ok(())
        }
        InboundPayload::DeleteSession(payload) => {
            let db = db.ok_or(WebsocketMessageError::MissingProfile)?;
            delete_session(&db, sender, context, &payload.payload).await?;
            Ok(())
        }
        InboundPayload::Ping(_) => {
            log::trace!("Ping");
            Ok(())
        }
        InboundPayload::SetSeek(payload) => {
            sender
                .send_all_except(
                    &context.connection_id,
                    &serde_json::to_value(OutboundPayload::SetSeek(payload))?.to_string(),
                )
                .await?;

            Ok(())
        }
    }?;

    log::debug!(
        "Successfully processed message type {} from {}",
        message_type,
        context.connection_id
    );
    Ok(Response {
        status_code: 200,
        body: "Received".into(),
    })
}

/// Broadcasts audio zones with their associated sessions to websocket clients.
///
/// # Errors
///
/// * If querying audio zones with sessions fails
/// * If serializing [`OutboundPayload::AudioZoneWithSessions`] fails
/// * If websocket delivery fails
pub async fn broadcast_audio_zones(
    config_db: &ConfigDatabase,
    library_db: &LibraryDatabase,
    sender: &impl WebsocketSender,
    context: &WebsocketContext,
    send_all: bool,
) -> Result<(), WebsocketSendError> {
    let audio_zones = {
        moosicbox_audio_zone::zones_with_sessions(config_db, library_db)
            .await?
            .into_iter()
            .map(Into::into)
            .collect::<Vec<_>>()
    };

    let audio_zones_json = serde_json::to_value(OutboundPayload::AudioZoneWithSessions(
        AudioZoneWithSessionsPayload {
            payload: audio_zones,
        },
    ))?
    .to_string();

    if send_all {
        sender.send_all(&audio_zones_json).await
    } else {
        sender.send(&context.connection_id, &audio_zones_json).await
    }
}

/// Broadcasts session information to websocket clients.
///
/// # Errors
///
/// * If querying sessions fails
/// * If serializing [`OutboundPayload::Sessions`] fails
/// * If websocket delivery fails
pub async fn broadcast_sessions(
    db: &LibraryDatabase,
    sender: &impl WebsocketSender,
    context: &WebsocketContext,
    send_all: bool,
) -> Result<(), WebsocketSendError> {
    let sessions = {
        moosicbox_session::get_sessions(db)
            .await?
            .into_iter()
            .map(Into::into)
            .collect::<Vec<_>>()
    };

    let sessions_json = serde_json::to_value(OutboundPayload::Sessions(SessionsPayload {
        payload: sessions,
    }))?
    .to_string();

    if send_all {
        sender.send_all(&sessions_json).await
    } else {
        sender.send(&context.connection_id, &sessions_json).await
    }
}

async fn create_session(
    db: &LibraryDatabase,
    sender: &impl WebsocketSender,
    context: &WebsocketContext,
    payload: &CreateSession,
) -> Result<(), WebsocketSendError> {
    moosicbox_session::create_session(db, payload).await?;
    broadcast_sessions(db, sender, context, true).await?;
    Ok(())
}

async fn get_connections(db: &ConfigDatabase) -> Result<String, WebsocketSendError> {
    let connection_data = CONNECTION_DATA.as_ref().read().unwrap().clone();
    let connections = {
        moosicbox_session::get_connections(db)
            .await?
            .into_iter()
            .map(|connection| {
                let id = connection.id.clone();
                let mut api: ApiConnection = connection.into();

                api.alive = connection_data.values().any(|c| c.id == id);

                api
            })
            .collect::<Vec<_>>()
    };

    let connections_json =
        serde_json::to_value(OutboundPayload::Connections(ConnectionsPayload {
            payload: connections,
        }))?
        .to_string();

    Ok(connections_json)
}

/// Registers a new websocket connection in the database and connection state.
///
/// # Errors
///
/// * If the connection cannot be persisted in the config database
///
/// # Panics
///
/// * If the connection data `RwLock` panics
pub async fn register_connection(
    db: &ConfigDatabase,
    _sender: &impl WebsocketSender,
    context: &WebsocketContext,
    payload: &RegisterConnection,
) -> Result<Connection, WebsocketSendError> {
    let connection = moosicbox_session::register_connection(db, payload).await?;

    let mut connection_data = CONNECTION_DATA.write().unwrap();
    connection_data.insert(context.connection_id.clone(), connection.clone());
    drop(connection_data);

    Ok(connection)
}

/// Registers multiple players associated with a websocket connection.
///
/// # Errors
///
/// * If creating any player for the connection fails
pub async fn register_players(
    db: &ConfigDatabase,
    _sender: &impl WebsocketSender,
    context: &WebsocketContext,
    payload: &Vec<RegisterPlayer>,
) -> Result<Vec<moosicbox_audio_zone::models::Player>, WebsocketSendError> {
    let mut players = vec![];
    for player in payload {
        players.push(moosicbox_session::create_player(db, &context.connection_id, player).await?);
    }

    Ok(players)
}

/// Broadcasts the list of connections to all websocket clients.
///
/// # Errors
///
/// * If querying connections fails
/// * If serializing the connection payload fails
/// * If websocket delivery fails
pub async fn broadcast_connections(
    db: &ConfigDatabase,
    sender: &impl WebsocketSender,
) -> Result<(), WebsocketSendError> {
    sender.send_all(&get_connections(db).await?).await?;

    Ok(())
}

async fn create_audio_zone(
    config_db: &ConfigDatabase,
    db: &LibraryDatabase,
    sender: &impl WebsocketSender,
    context: &WebsocketContext,
    payload: &CreateAudioZone,
) -> Result<(), WebsocketMessageError> {
    moosicbox_audio_zone::create_audio_zone(config_db, payload).await?;
    broadcast_sessions(db, sender, context, true).await?;
    Ok(())
}

/// Broadcasts a download event to websocket clients.
///
/// # Errors
///
/// * If the `OutboundPayload::DownloadEvent` fails to serialize
/// * If the ws message fails to broadcast
///
/// # Examples
///
/// ```rust,ignore
/// # use moosicbox_ws::{send_download_event, WebsocketSender};
/// # async fn demo(sender: &impl WebsocketSender) -> Result<(), moosicbox_ws::WebsocketSendError> {
/// send_download_event(sender, None, serde_json::json!({"progress": 42})).await
/// # }
/// ```
pub async fn send_download_event<ProgressEvent: Serialize + Send>(
    sender: &impl WebsocketSender,
    context: Option<&WebsocketContext>,
    payload: ProgressEvent,
) -> Result<(), WebsocketSendError> {
    let download_even =
        serde_json::to_value(OutboundPayload::DownloadEvent(DownloadEventPayload {
            payload: serde_json::to_value(payload)?,
        }))?
        .to_string();

    if let Some(context) = context {
        sender
            .send_all_except(&context.connection_id, &download_even)
            .await?;
    } else {
        sender.send_all(&download_even).await?;
    }

    Ok(())
}

/// Broadcasts a scan event to websocket clients.
///
/// # Errors
///
/// * If the `OutboundPayload::ScanEvent` fails to serialize
/// * If the ws message fails to broadcast
///
/// # Examples
///
/// ```rust,ignore
/// # use moosicbox_ws::{send_scan_event, WebsocketSender};
/// # async fn demo(sender: &impl WebsocketSender) -> Result<(), moosicbox_ws::WebsocketSendError> {
/// send_scan_event(sender, None, serde_json::json!({"scanned": 100})).await
/// # }
/// ```
pub async fn send_scan_event<ProgressEvent: Serialize + Send>(
    sender: &impl WebsocketSender,
    context: Option<&WebsocketContext>,
    payload: ProgressEvent,
) -> Result<(), WebsocketSendError> {
    let scan_even = serde_json::to_value(OutboundPayload::ScanEvent(ScanEventPayload {
        payload: serde_json::to_value(payload)?,
    }))?
    .to_string();

    if let Some(context) = context {
        sender
            .send_all_except(&context.connection_id, &scan_even)
            .await?;
    } else {
        sender.send_all(&scan_even).await?;
    }

    Ok(())
}

/// Broadcasts that a profile's `YouTube` sign-in started or stopped working
/// (`YOUTUBE_AUTH_HEALTH`) to every websocket client: each shows it for the
/// profile it names.
///
/// # Errors
///
/// * If the `OutboundPayload::YoutubeAuthHealth` fails to serialize
/// * If the ws message fails to broadcast
///
/// # Examples
///
/// ```rust,ignore
/// # use moosicbox_ws::{send_youtube_auth_health_event, WebsocketSender};
/// # async fn demo(sender: &impl WebsocketSender) -> Result<(), moosicbox_ws::WebsocketSendError> {
/// send_youtube_auth_health_event(
///     sender,
///     serde_json::json!({"profile": "master", "health": {"state": "OK"}}),
/// )
/// .await
/// # }
/// ```
pub async fn send_youtube_auth_health_event<Event: Serialize + Send>(
    sender: &impl WebsocketSender,
    event: Event,
) -> Result<(), WebsocketSendError> {
    let message = serde_json::to_value(OutboundPayload::YoutubeAuthHealth(
        YoutubeAuthHealthPayload {
            payload: serde_json::to_value(event)?,
        },
    ))?
    .to_string();

    sender.send_all(&message).await?;

    Ok(())
}

/// Broadcasts that a session's player couldn't do what it was asked to (`PLAYBACK_ERROR`)
/// to every websocket client: each shows it for the profile it names.
///
/// # Errors
///
/// * If the `OutboundPayload::PlaybackError` fails to serialize
/// * If the ws message fails to broadcast
pub async fn send_playback_error_event(
    sender: &impl WebsocketSender,
    error: PlaybackError,
) -> Result<(), WebsocketSendError> {
    let message = serde_json::to_value(OutboundPayload::PlaybackError(PlaybackErrorPayload {
        payload: error,
    }))?
    .to_string();

    sender.send_all(&message).await?;

    Ok(())
}

/// Errors that can occur when updating a session.
#[derive(Debug, Error)]
pub enum UpdateSessionError {
    /// The requested session does not exist
    #[error("No session found")]
    NoSessionFound,
    /// Websocket send error
    #[error(transparent)]
    WebsocketSend(#[from] WebsocketSendError),
    /// Database fetch error
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
}

/// Updates a session and broadcasts the changes to websocket clients.
///
/// Without a `context`, `payload` is what a player of this server tells of itself. That, and
/// what looks like it from a client, is ignored if the session has left that player since.
///
/// # Errors
///
/// * If updating the session in the library database fails
/// * If fetching the updated session or playlist fails
/// * If fetching audio-zone players for playback updates fails
/// * If serializing [`OutboundPayload::SessionUpdated`] fails
/// * If websocket delivery fails
///
/// # Examples
///
/// ```rust,ignore
/// # use moosicbox_session::models::UpdateSession;
/// # use moosicbox_ws::{update_session, WebsocketSender};
/// # use switchy_database::{config::ConfigDatabase, profiles::LibraryDatabase};
/// # async fn demo(
/// #     config_db: &ConfigDatabase,
/// #     library_db: &LibraryDatabase,
/// #     sender: &impl WebsocketSender,
/// #     payload: &UpdateSession,
/// # ) -> Result<(), moosicbox_ws::UpdateSessionError> {
/// update_session(config_db, library_db, sender, None, payload).await
/// # }
/// ```
pub async fn update_session(
    config_db: &ConfigDatabase,
    db: &LibraryDatabase,
    sender: &impl WebsocketSender,
    context: Option<&WebsocketContext>,
    payload: &UpdateSession,
) -> Result<(), UpdateSessionError> {
    let actions = context.map(|context| context.player_actions.as_slice());
    let connection_id = context.map(|context| context.connection_id.as_str());

    if context.is_some() && !is_report(payload) {
        return update_session_with_actions(config_db, db, sender, actions, connection_id, payload)
            .await;
    }
    if !moosicbox_session::update_session_from_player(db, payload).await? {
        log::debug!(
            "Ignoring a player that session {} has left",
            payload.session_id
        );
        return Ok(());
    }
    if context.is_none() {
        return broadcast_session_update(db, sender, None, payload).await;
    }
    act_on_session_update(config_db, db, sender, actions, connection_id, payload, None).await
}

/// Whether a client's `update` may be what its player tells of itself: where it is in the
/// queue, or that it waits or stopped. Such an update may be late, and doesn't move a session.
///
/// Whoever moves one names the target only, or says to play there.
fn is_report(update: &UpdateSession) -> bool {
    update.play != Some(true)
        && (update.seek.is_some()
            || update.position.is_some()
            || update.buffering.is_some()
            || update.playing == Some(false)
            || update.stop == Some(true))
}

/// Updates a session, runs the `player_actions` of the session's audio zone
/// players, and broadcasts the changes to every websocket client but
/// `except_connection_id`.
///
/// If it moves the session to another target, what plays on the old one is stopped, and a
/// session that is playing goes on where it is on the new one. If it is to play in a zone
/// that has none of its outputs, the clients are told (`PLAYBACK_ERROR`).
///
/// Use this to update a session for no client, such as when its sleep timer
/// stops it.
///
/// # Errors
///
/// * If updating the session in the library database fails
/// * If fetching the updated session or playlist fails
/// * If fetching audio-zone players for playback updates fails
/// * If serializing [`OutboundPayload::SessionUpdated`] fails
/// * If websocket delivery fails
pub async fn update_session_with_actions(
    config_db: &ConfigDatabase,
    db: &LibraryDatabase,
    sender: &impl WebsocketSender,
    player_actions: Option<&[(u64, PlayerAction)]>,
    except_connection_id: Option<&str>,
    payload: &UpdateSession,
) -> Result<(), UpdateSessionError> {
    moosicbox_logging::debug_or_trace!(
        ("Updating session id={}", payload.session_id),
        (
            "Updating session id={} payload={payload:?}",
            payload.session_id
        )
    );
    let left = moosicbox_session::update_session(db, payload).await?;
    act_on_session_update(
        config_db,
        db,
        sender,
        player_actions,
        except_connection_id,
        payload,
        left,
    )
    .await
}

/// Has the players and the clients follow `payload`, which was made, and with which the
/// session `left` a target.
async fn act_on_session_update(
    config_db: &ConfigDatabase,
    db: &LibraryDatabase,
    sender: &impl WebsocketSender,
    player_actions: Option<&[(u64, PlayerAction)]>,
    except_connection_id: Option<&str>,
    payload: &UpdateSession,
    left: Option<PlaybackTarget>,
) -> Result<(), UpdateSessionError> {
    let mut payload = Cow::Borrowed(payload);

    if (left.is_some() || payload.playback_updated())
        && let Some(session) = moosicbox_session::get_session(db, payload.session_id).await?
    {
        if let Some(left) = left {
            let stop = UpdateSession {
                session_id: payload.session_id,
                profile: payload.profile.clone(),
                playback_target: left,
                stop: Some(true),
                playing: Some(false),
                ..UpdateSession::default()
            };
            run_player_actions(config_db, player_actions, &stop).await?;
            if session.playing {
                broadcast_session_update(db, sender, except_connection_id, &stop).await?;
                payload = Cow::Owned(continued(&payload, &session));
            }
        }

        if payload.playback_updated()
            && player_actions.is_some()
            && !run_player_actions(config_db, player_actions, &payload).await?
            && (payload.play == Some(true) || payload.playing == Some(true))
            && let Some(message) = why_silent(config_db, &payload.playback_target).await?
        {
            log::error!("Session {} can't play: {message}", payload.session_id);
            let error = PlaybackError {
                session_id: payload.session_id,
                profile: payload.profile.clone(),
                message,
            };
            send_playback_error_event(sender, error).await?;
        }
    }

    broadcast_session_update(db, sender, except_connection_id, &payload).await
}

/// `update`, which moves the playing `session`, with all that its new players need to go on
/// where it is.
fn continued(update: &UpdateSession, session: &Session) -> UpdateSession {
    let mut update = update.clone();
    // Another item starts at its own start
    if update.position.is_none() && update.playlist.is_none() {
        update.seek = update.seek.or(session.seek);
    }
    update.position = update.position.or(session.position);
    update.play = Some(true);
    update.playing = Some(true);
    update
}

/// Runs those of `actions` that are for players of the audio zone `update` is for. Returns
/// whether there were any.
async fn run_player_actions(
    config_db: &ConfigDatabase,
    actions: Option<&[(u64, PlayerAction)]>,
    update: &UpdateSession,
) -> Result<bool, DatabaseFetchError> {
    let (Some(actions), PlaybackTarget::AudioZone { audio_zone_id }) =
        (actions, &update.playback_target)
    else {
        return Ok(false);
    };
    let players = moosicbox_audio_zone::db::get_players(config_db, *audio_zone_id).await?;
    let actions = players
        .iter()
        .filter_map(|player| actions.iter().find(|(id, _)| *id == player.id))
        .collect::<Vec<_>>();

    log::debug!(
        "Running {} player actions of zone {audio_zone_id} for session {}",
        actions.len(),
        update.session_id,
    );
    for (_, action) in &actions {
        action(update).await;
    }

    Ok(!actions.is_empty())
}

/// Why nothing plays on `target`, for which the server has no player, if the server should
/// play there: outputs of other connections are played to by those.
async fn why_silent(
    config_db: &ConfigDatabase,
    target: &PlaybackTarget,
) -> Result<Option<String>, DatabaseFetchError> {
    let PlaybackTarget::AudioZone { audio_zone_id } = target else {
        return Ok(None);
    };
    let players = moosicbox_audio_zone::db::get_players(config_db, *audio_zone_id).await?;
    if players.is_empty() {
        return Ok(Some("The audio zone has no outputs".to_string()));
    }
    let own = moosicbox_session::get_players(config_db, SERVER_CONNECTION_ID).await?;
    if !players
        .iter()
        .all(|player| own.iter().any(|own| own.id == player.id))
    {
        return Ok(None);
    }
    let names = players
        .iter()
        .map(|player| format!("\"{}\"", player.name))
        .collect::<Vec<_>>()
        .join(", ");

    Ok(Some(format!("Not connected to the server: {names}")))
}

/// Tells every websocket client but `except_connection_id` that `payload` was made.
async fn broadcast_session_update(
    db: &LibraryDatabase,
    sender: &impl WebsocketSender,
    except_connection_id: Option<&str>,
    payload: &UpdateSession,
) -> Result<(), UpdateSessionError> {
    let playlist = if payload.playlist.is_some() {
        get_session_playlist(db, payload.session_id)
            .await?
            .map(Into::into)
            .map(|playlist: ApiSessionPlaylist| ApiUpdateSessionPlaylist {
                session_playlist_id: playlist.session_playlist_id,
                items: playlist.items,
            })
    } else {
        None
    };

    let response = ApiUpdateSession {
        session_id: payload.session_id,
        profile: payload.profile.clone(),
        play: payload.play,
        stop: payload.stop,
        name: payload.name.clone(),
        active: payload.active,
        playing: payload.playing,
        position: payload.position,
        seek: payload.seek,
        volume: payload.volume,
        playback_target: payload.playback_target.clone().into(),
        playlist,
        quality: payload.quality,
        media_quality: payload.media_quality,
        repeat: payload.repeat,
        shuffle: payload.shuffle.clone(),
        buffering: payload.buffering,
    };

    let session_updated =
        serde_json::to_value(OutboundPayload::SessionUpdated(SessionUpdatedPayload {
            payload: response,
        }))?
        .to_string();

    if let Some(connection_id) = except_connection_id {
        sender
            .send_all_except(connection_id, &session_updated)
            .await?;
    } else {
        sender.send_all(&session_updated).await?;
    }

    Ok(())
}

async fn delete_session(
    db: &LibraryDatabase,
    sender: &impl WebsocketSender,
    context: &WebsocketContext,
    payload: &DeleteSession,
) -> Result<(), WebsocketSendError> {
    moosicbox_session::delete_session(db, payload.session_id).await?;

    broadcast_sessions(db, sender, context, true).await?;

    Ok(())
}

async fn get_connection_id(
    sender: &impl WebsocketSender,
    context: &WebsocketContext,
) -> Result<(), WebsocketSendError> {
    sender
        .send(
            &context.connection_id,
            &serde_json::to_value(OutboundPayload::ConnectionId(ConnectionIdPayload {
                connection_id: context.connection_id.clone(),
            }))?
            .to_string(),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use strum::VariantNames as _;

    #[test_log::test]
    fn test_websocket_context_default() {
        let context = WebsocketContext::default();

        assert_eq!(context.connection_id, "");
        assert_eq!(context.profile, None);
        assert_eq!(context.player_actions.len(), 0);
    }

    #[test_log::test]
    fn test_websocket_context_clone() {
        let context1 = WebsocketContext {
            connection_id: "test-123".to_string(),
            profile: Some("my-profile".to_string()),
            player_actions: vec![],
            rights: DeviceRights::Full,
        };

        let context2 = context1.clone();
        assert_eq!(context1.connection_id, context2.connection_id);
        assert_eq!(context1.profile, context2.profile);
    }

    #[test_log::test]
    fn test_response_serialization() {
        let response = Response {
            status_code: 200,
            body: "Success".to_string(),
        };

        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["statusCode"], 200);
        assert_eq!(json["body"], "Success");
    }

    #[test_log::test]
    fn test_response_deserialization() {
        let json = serde_json::json!({
            "statusCode": 404,
            "body": "Not Found"
        });

        let response: Response = serde_json::from_value(json).unwrap();
        assert_eq!(response.status_code, 404);
        assert_eq!(response.body, "Not Found");
    }

    #[test_log::test]
    fn test_websocket_send_error_display() {
        let error = WebsocketSendError::Unknown("test error".to_string());
        let error_str = error.to_string();
        assert!(error_str.contains("test error"));
    }

    #[test_log::test]
    fn test_websocket_message_error_display() {
        let error = WebsocketMessageError::MissingMessageType;
        assert_eq!(error.to_string(), "Missing message type");

        let error = WebsocketMessageError::InvalidMessageType;
        assert_eq!(error.to_string(), "Invalid message type");

        let error = WebsocketMessageError::MissingPayload;
        assert_eq!(error.to_string(), "Missing payload");

        let error = WebsocketMessageError::MissingProfile;
        assert_eq!(error.to_string(), "Missing profile");
    }

    #[test_log::test]
    fn test_websocket_message_error_invalid_payload() {
        let error =
            WebsocketMessageError::InvalidPayload("field_name".to_string(), "reason".to_string());
        let error_str = error.to_string();
        assert!(error_str.contains("field_name"));
        assert!(error_str.contains("reason"));
    }

    #[test_log::test]
    fn test_update_session_error_display() {
        let error = UpdateSessionError::NoSessionFound;
        assert_eq!(error.to_string(), "No session found");
    }

    #[test_log::test]
    fn test_websocket_connect_error_display() {
        let error = WebsocketConnectError::Unknown;
        assert_eq!(error.to_string(), "Unknown");
    }

    #[test_log::test]
    fn test_websocket_connection_data_serialization() {
        let data = WebsocketConnectionData { playing: true };
        let json = serde_json::to_value(&data).unwrap();
        assert_eq!(json["playing"], true);
    }

    #[test_log::test]
    fn test_websocket_connection_data_deserialization() {
        let json = serde_json::json!({
            "playing": false
        });
        let data: WebsocketConnectionData = serde_json::from_value(json).unwrap();
        assert!(!data.playing);
    }

    struct MockWebsocketSender;

    #[async_trait]
    impl WebsocketSender for MockWebsocketSender {
        async fn send(&self, _connection_id: &str, _data: &str) -> Result<(), WebsocketSendError> {
            Ok(())
        }

        async fn send_all(&self, _data: &str) -> Result<(), WebsocketSendError> {
            Ok(())
        }

        async fn send_all_except(
            &self,
            _connection_id: &str,
            _data: &str,
        ) -> Result<(), WebsocketSendError> {
            Ok(())
        }

        async fn ping(&self) -> Result<(), WebsocketSendError> {
            Ok(())
        }
    }

    /// Every message a client can send, and the rights it needs.
    fn messages() -> Vec<(serde_json::Value, DeviceRights)> {
        use DeviceRights::{Full, ListenOnly, Player};
        let target = serde_json::json!({"type": "AUDIO_ZONE", "audioZoneId": 1});
        [
            ("PING", ListenOnly, serde_json::json!({})),
            ("GET_CONNECTION_ID", ListenOnly, serde_json::json!({})),
            ("GET_SESSIONS", ListenOnly, serde_json::json!({})),
            (
                "CREATE_SESSION",
                Player,
                serde_json::json!({"name": "a", "playlist": {"items": []}}),
            ),
            (
                "UPDATE_SESSION",
                Player,
                serde_json::json!({"sessionId": 1, "profile": "a", "playbackTarget": target}),
            ),
            (
                "DELETE_SESSION",
                Player,
                serde_json::json!({"sessionId": 1}),
            ),
            (
                "REGISTER_CONNECTION",
                Player,
                serde_json::json!({"connectionId": "a", "name": "a", "players": []}),
            ),
            ("REGISTER_PLAYERS", Player, serde_json::json!([])),
            (
                "SET_SEEK",
                Player,
                serde_json::json!({
                    "sessionId": 1, "profile": "a", "playbackTarget": target, "seek": 1,
                }),
            ),
            ("CREATE_AUDIO_ZONE", Full, serde_json::json!({"name": "a"})),
        ]
        .into_iter()
        .map(|(type_, rights, payload)| {
            (
                serde_json::json!({"type": type_, "payload": payload}),
                rights,
            )
        })
        .collect()
    }

    #[test_log::test(switchy_async::test)]
    async fn a_message_needs_the_rights_that_the_table_says() {
        let mut known = std::collections::BTreeSet::new();
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let config_db: ConfigDatabase =
            Arc::new(database as Box<dyn switchy_database::Database>).into();

        for (message, required) in messages() {
            let payload: InboundPayload = serde_json::from_value(message.clone()).unwrap();
            assert_eq!(payload.required_rights(), required, "{message}");
            known.insert(payload.as_ref().to_string());

            for rights in DeviceRights::ALL.into_iter().filter(|x| *x < required) {
                let sender = RecordingMockSender::new();
                let context = WebsocketContext {
                    connection_id: "1".to_string(),
                    rights,
                    ..WebsocketContext::default()
                };
                let response = process_message(&config_db, message.clone(), context, &sender)
                    .await
                    .unwrap();
                assert_eq!(response.status_code, 403, "{message} with {rights:?}");
                assert!(sender.send_called.load(Ordering::SeqCst));
                assert!(!sender.send_all_called.load(Ordering::SeqCst));
                assert!(!sender.send_all_except_called.load(Ordering::SeqCst));
            }
        }

        let all = InboundPayload::VARIANTS
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(known, all, "a message isn't in the table");
    }

    #[test_log::test]
    fn test_connect_returns_success_response() {
        let sender = MockWebsocketSender;
        let context = WebsocketContext {
            connection_id: "test-conn-123".to_string(),
            profile: Some("default".to_string()),
            player_actions: vec![],
            rights: DeviceRights::Full,
        };

        let response = connect(&sender, &context);

        assert_eq!(response.status_code, 200);
        assert_eq!(response.body, "Connected");
    }

    #[test_log::test]
    fn test_websocket_sender_debug() {
        let sender = MockWebsocketSender;
        let debug_str = format!("{:?}", &sender as &dyn WebsocketSender);
        assert_eq!(debug_str, "{WebsocketSender}");
    }

    #[test_log::test]
    fn test_websocket_send_error_from_parse_int() {
        let parse_error = "invalid".parse::<u64>().unwrap_err();
        let ws_error = WebsocketSendError::from(parse_error);

        match ws_error {
            WebsocketSendError::ParseInt(_) => {}
            _ => panic!("Expected ParseInt variant"),
        }
    }

    #[test_log::test]
    fn test_websocket_send_error_from_serde() {
        // Create a value that will fail during deserialization
        let invalid_json = r#"{"key": invalid}"#;
        let serde_error: serde_json::Error =
            serde_json::from_str::<serde_json::Value>(invalid_json).unwrap_err();
        let ws_error = WebsocketSendError::from(serde_error);

        match ws_error {
            WebsocketSendError::Serde(_) => {}
            _ => panic!("Expected Serde variant"),
        }
    }

    #[test_log::test]
    fn test_websocket_message_error_from_websocket_send_error() {
        let send_error = WebsocketSendError::Unknown("test".to_string());
        let message_error = WebsocketMessageError::from(send_error);

        match message_error {
            WebsocketMessageError::WebsocketSend(_) => {}
            _ => panic!("Expected WebsocketSend variant"),
        }
    }

    #[test_log::test]
    fn test_websocket_message_error_from_serde() {
        let invalid_json = r#"{"key": invalid}"#;
        let serde_error: serde_json::Error =
            serde_json::from_str::<serde_json::Value>(invalid_json).unwrap_err();
        let message_error = WebsocketMessageError::from(serde_error);

        match message_error {
            WebsocketMessageError::Serde(_) => {}
            _ => panic!("Expected Serde variant"),
        }
    }

    #[test_log::test]
    fn test_update_session_error_from_websocket_send_error() {
        let send_error = WebsocketSendError::Unknown("test".to_string());
        let update_error = UpdateSessionError::from(send_error);

        match update_error {
            UpdateSessionError::WebsocketSend(_) => {}
            _ => panic!("Expected WebsocketSend variant"),
        }
    }

    #[test_log::test]
    fn test_update_session_error_from_serde() {
        let invalid_json = r#"{"key": invalid}"#;
        let serde_error: serde_json::Error =
            serde_json::from_str::<serde_json::Value>(invalid_json).unwrap_err();
        let update_error = UpdateSessionError::from(serde_error);

        match update_error {
            UpdateSessionError::Serde(_) => {}
            _ => panic!("Expected Serde variant"),
        }
    }

    #[test_log::test]
    fn test_websocket_disconnect_error_from_websocket_send_error() {
        let send_error = WebsocketSendError::Unknown("test".to_string());
        let disconnect_error = WebsocketDisconnectError::from(send_error);

        match disconnect_error {
            WebsocketDisconnectError::WebsocketSend(_) => {}
            _ => panic!("Expected WebsocketSend variant"),
        }
    }

    #[test_log::test]
    fn test_websocket_disconnect_error_from_serde() {
        let invalid_json = r#"{"key": invalid}"#;
        let serde_error: serde_json::Error =
            serde_json::from_str::<serde_json::Value>(invalid_json).unwrap_err();
        let disconnect_error = WebsocketDisconnectError::from(serde_error);

        match disconnect_error {
            WebsocketDisconnectError::Serde(_) => {}
            _ => panic!("Expected Serde variant"),
        }
    }

    use std::sync::atomic::{AtomicBool, Ordering};

    struct RecordingMockSender {
        send_called: AtomicBool,
        send_all_called: AtomicBool,
        sent_to_all: std::sync::Mutex<Vec<String>>,
        send_all_except_called: AtomicBool,
        fail_on_send: bool,
        fail_on_send_all: bool,
        fail_on_send_all_except: bool,
    }

    impl RecordingMockSender {
        fn new() -> Self {
            Self {
                send_called: AtomicBool::new(false),
                send_all_called: AtomicBool::new(false),
                sent_to_all: std::sync::Mutex::new(vec![]),
                send_all_except_called: AtomicBool::new(false),
                fail_on_send: false,
                fail_on_send_all: false,
                fail_on_send_all_except: false,
            }
        }

        fn with_send_all_failing(mut self) -> Self {
            self.fail_on_send_all = true;
            self
        }

        fn with_send_all_except_failing(mut self) -> Self {
            self.fail_on_send_all_except = true;
            self
        }
    }

    #[async_trait]
    impl WebsocketSender for RecordingMockSender {
        async fn send(&self, _connection_id: &str, _data: &str) -> Result<(), WebsocketSendError> {
            self.send_called.store(true, Ordering::SeqCst);
            if self.fail_on_send {
                Err(WebsocketSendError::Unknown("send failed".to_string()))
            } else {
                Ok(())
            }
        }

        async fn send_all(&self, data: &str) -> Result<(), WebsocketSendError> {
            self.send_all_called.store(true, Ordering::SeqCst);
            self.sent_to_all.lock().unwrap().push(data.to_string());
            if self.fail_on_send_all {
                Err(WebsocketSendError::Unknown("send_all failed".to_string()))
            } else {
                Ok(())
            }
        }

        async fn send_all_except(
            &self,
            _connection_id: &str,
            _data: &str,
        ) -> Result<(), WebsocketSendError> {
            self.send_all_except_called.store(true, Ordering::SeqCst);
            if self.fail_on_send_all_except {
                Err(WebsocketSendError::Unknown(
                    "send_all_except failed".to_string(),
                ))
            } else {
                Ok(())
            }
        }

        async fn ping(&self) -> Result<(), WebsocketSendError> {
            Ok(())
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_download_event_with_context_calls_send_all_except() {
        let sender = RecordingMockSender::new();
        let context = WebsocketContext {
            connection_id: "test-conn".to_string(),
            profile: None,
            player_actions: vec![],
            rights: DeviceRights::Full,
        };

        let result =
            send_download_event(&sender, Some(&context), serde_json::json!({"progress": 50})).await;

        assert!(result.is_ok());
        assert!(sender.send_all_except_called.load(Ordering::SeqCst));
        assert!(!sender.send_all_called.load(Ordering::SeqCst));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_download_event_without_context_calls_send_all() {
        let sender = RecordingMockSender::new();

        let result = send_download_event(&sender, None, serde_json::json!({"progress": 75})).await;

        assert!(result.is_ok());
        assert!(sender.send_all_called.load(Ordering::SeqCst));
        assert!(!sender.send_all_except_called.load(Ordering::SeqCst));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_download_event_propagates_send_all_error() {
        let sender = RecordingMockSender::new().with_send_all_failing();

        let result = send_download_event(&sender, None, serde_json::json!({"progress": 25})).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            WebsocketSendError::Unknown(msg) => assert_eq!(msg, "send_all failed"),
            _ => panic!("Expected Unknown error variant"),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_download_event_propagates_send_all_except_error() {
        let sender = RecordingMockSender::new().with_send_all_except_failing();
        let context = WebsocketContext {
            connection_id: "test-conn".to_string(),
            profile: None,
            player_actions: vec![],
            rights: DeviceRights::Full,
        };

        let result =
            send_download_event(&sender, Some(&context), serde_json::json!({"progress": 10})).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            WebsocketSendError::Unknown(msg) => assert_eq!(msg, "send_all_except failed"),
            _ => panic!("Expected Unknown error variant"),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_youtube_auth_health_event_broadcasts_to_everyone() {
        let sender = RecordingMockSender::new();
        let event = serde_json::json!({
            "profile": "master",
            "health": {"state": "NEEDS_RECONNECT", "reason": "SIGNED_OUT", "since": 5},
        });

        send_youtube_auth_health_event(&sender, event.clone())
            .await
            .unwrap();

        assert!(!sender.send_all_except_called.load(Ordering::SeqCst));
        let sent = sender.sent_to_all.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        let message: serde_json::Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(
            message,
            serde_json::json!({"type": "YOUTUBE_AUTH_HEALTH", "payload": event})
        );
        assert!(matches!(
            serde_json::from_str::<OutboundPayload>(&sent[0]).unwrap(),
            OutboundPayload::YoutubeAuthHealth(_)
        ));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_playback_error_event_broadcasts_to_everyone() {
        let sender = RecordingMockSender::new();
        let error = PlaybackError {
            session_id: 3,
            profile: "master".to_string(),
            message: "Living Room stopped answering".to_string(),
        };

        send_playback_error_event(&sender, error.clone())
            .await
            .unwrap();

        assert!(!sender.send_all_except_called.load(Ordering::SeqCst));
        let sent = sender.sent_to_all.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&sent[0]).unwrap(),
            serde_json::json!({
                "type": "PLAYBACK_ERROR",
                "payload": {
                    "sessionId": 3,
                    "profile": "master",
                    "message": "Living Room stopped answering",
                },
            })
        );
        let OutboundPayload::PlaybackError(received) = serde_json::from_str(&sent[0]).unwrap()
        else {
            panic!("Expected a playback error");
        };
        assert_eq!(received.payload, error);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_youtube_auth_health_event_propagates_send_all_error() {
        let sender = RecordingMockSender::new().with_send_all_failing();

        let result =
            send_youtube_auth_health_event(&sender, serde_json::json!({"profile": "p"})).await;

        assert!(matches!(result, Err(WebsocketSendError::Unknown(_))));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_scan_event_with_context_calls_send_all_except() {
        let sender = RecordingMockSender::new();
        let context = WebsocketContext {
            connection_id: "scan-conn".to_string(),
            profile: None,
            player_actions: vec![],
            rights: DeviceRights::Full,
        };

        let result =
            send_scan_event(&sender, Some(&context), serde_json::json!({"scanned": 100})).await;

        assert!(result.is_ok());
        assert!(sender.send_all_except_called.load(Ordering::SeqCst));
        assert!(!sender.send_all_called.load(Ordering::SeqCst));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_scan_event_without_context_calls_send_all() {
        let sender = RecordingMockSender::new();

        let result = send_scan_event(&sender, None, serde_json::json!({"scanned": 200})).await;

        assert!(result.is_ok());
        assert!(sender.send_all_called.load(Ordering::SeqCst));
        assert!(!sender.send_all_except_called.load(Ordering::SeqCst));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_scan_event_propagates_send_all_error() {
        let sender = RecordingMockSender::new().with_send_all_failing();

        let result = send_scan_event(&sender, None, serde_json::json!({"scanned": 50})).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            WebsocketSendError::Unknown(msg) => assert_eq!(msg, "send_all failed"),
            _ => panic!("Expected Unknown error variant"),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_send_scan_event_propagates_send_all_except_error() {
        let sender = RecordingMockSender::new().with_send_all_except_failing();
        let context = WebsocketContext {
            connection_id: "scan-conn".to_string(),
            profile: None,
            player_actions: vec![],
            rights: DeviceRights::Full,
        };

        let result =
            send_scan_event(&sender, Some(&context), serde_json::json!({"scanned": 25})).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            WebsocketSendError::Unknown(msg) => assert_eq!(msg, "send_all_except failed"),
            _ => panic!("Expected Unknown error variant"),
        }
    }

    #[test_log::test]
    fn test_websocket_message_error_unknown_variant() {
        let error = WebsocketMessageError::Unknown {
            message: "custom error message".to_string(),
        };
        let error_str = error.to_string();
        assert!(error_str.contains("custom error message"));
    }
}
