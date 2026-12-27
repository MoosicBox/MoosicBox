//! Application state management for `MoosicBox`.
//!
//! This crate provides centralized state management for `MoosicBox` applications,
//! including `WebSocket` connections, audio playback sessions, player management,
//! and persistent storage.
//!
//! # Main Components
//!
//! * [`AppState`] - Central application state containing all runtime configuration
//! * [`UpdateAppState`] - Update parameters for modifying application state
//! * [`PlaybackTarget`] - Target destinations for audio playback (re-exported from `moosicbox_session`)
//!
//! # Features
//!
//! * `upnp` - Enables UPnP/DLNA device discovery and playback support
//! * Audio codec features: `aac`, `flac`, `mp3`, `opus`
//! * Music source features: `qobuz`, `tidal`
//!
//! # Example
//!
//! ```rust
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use moosicbox_app_state::AppState;
//!
//! // Create new application state
//! let state = AppState::new();
//!
//! // Configure with persistence
//! # #[cfg(feature = "embedded")]
//! # {
//! let state = state.with_persistence_in_memory().await?;
//! # }
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    pin::Pin,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use hyperchad::state::sqlite::SqlitePersistence;
use moosicbox_app_ws::{ConnectWsError, Outbox, WsHandle};
use moosicbox_audio_output::{AudioOutputInfo, AudioOutputScannerError};
use moosicbox_audio_zone::models::{ApiAudioZoneWithSession, ApiPlayer};
use moosicbox_auth_models::{DeviceRights, RIGHTS_PATH, Rights};
use moosicbox_music_models::PlaybackQuality;
use moosicbox_paging::Page;
use moosicbox_player::{
    PlaybackHandler, PlaybackType, PlayerError, PlayerSource, local::LocalPlayer,
};
pub use moosicbox_session::models::PlaybackTarget;
use moosicbox_session::models::{
    ApiConnection, ApiPlaybackTarget, ApiSession, ApiUpdateSession, ApiUpdateSessionPlaylist,
    RegisterConnection, RegisterPlayer,
};
use moosicbox_ws::models::OutboundPayload;
use serde::{Deserialize, Serialize};
use switchy_async::sync::{RwLock, RwLockReadGuard};
use switchy_async::util::CancellationToken;
use switchy_http::RequestBuilder;
use thiserror::Error;

mod device_sign_in;
mod persistence;
mod volumes;

pub use device_sign_in::{DeviceCredentials, REFRESH_EVERY};

/// `WebSocket` connection management and message handling.
///
/// This module provides functionality for establishing and managing `WebSocket`
/// connections to `MoosicBox` servers, handling incoming/outgoing messages, and
/// synchronizing playback state across clients.
pub mod ws;

mod in_order;

type ApiPlayersMap = (ApiPlayer, PlayerType, AudioOutputInfo);

static PROXY_CLIENT: LazyLock<switchy_http::Client> = LazyLock::new(switchy_http::Client::new);

/// The connected server's media APIs, by profile.
///
/// Kept apart from [`moosicbox_media_api::profiles::PROFILES`], the registry a
/// server serves its own library from: a bundled server runs in the same
/// process, and sharing it made the server answer requests by calling itself.
pub static REMOTE_MEDIA_APIS: LazyLock<moosicbox_media_api::profiles::MediaApisProfiles> =
    LazyLock::new(moosicbox_media_api::profiles::MediaApisProfiles::default);

/// Adapter for mapping music sources to remote library API instances.
///
/// Used with `UPnP` players to provide access to the music library via
/// the remote library API.
#[cfg(feature = "upnp")]
pub struct SourceToRemoteLibrary {
    host: String,
    profile: String,
}

#[cfg(feature = "upnp")]
impl moosicbox_music_api::SourceToMusicApi for SourceToRemoteLibrary {
    fn get(
        &self,
        source: &moosicbox_music_models::ApiSource,
    ) -> Option<Arc<Box<dyn moosicbox_music_api::MusicApi>>> {
        Some(Arc::new(Box::new(
            moosicbox_remote_library::RemoteLibraryMusicApi::new(
                self.host.clone(),
                source.clone(),
                self.profile.clone(),
            ),
        )))
    }
}

/// Errors that can occur during proxied API requests.
#[derive(Debug, Error)]
pub enum ProxyRequestError {
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    /// HTTP client error
    #[error(transparent)]
    Http(#[from] switchy_http::Error),
    /// Non-success HTTP response from the server
    #[error("Failure response ({status}): {text}")]
    FailureResponse {
        /// HTTP status code
        status: u16,
        /// Response body text
        text: String,
    },
}

/// Errors that can occur when fetching audio zones from the server.
#[derive(Debug, Error)]
pub enum FetchAudioZonesError {
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    /// Required `MoosicBox` profile is missing
    #[error("Missing profile")]
    MissingProfile,
}

/// Errors that can occur when scanning for audio outputs.
#[derive(Debug, Error)]
pub enum ScanOutputsError {
    /// Audio output scanner error
    #[error(transparent)]
    AudioOutputScanner(#[from] AudioOutputScannerError),
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
}

/// Errors that can occur during `UPnP` player initialization.
#[cfg(feature = "upnp")]
#[derive(Debug, Error)]
pub enum InitUpnpError {
    /// `UPnP` device scanner error
    #[error(transparent)]
    UpnpDeviceScanner(#[from] switchy_upnp::UpnpDeviceScannerError),
    /// Error registering players with the server
    #[error(transparent)]
    RegisterPlayers(#[from] RegisterPlayersError),
}

/// Errors that can occur when registering players with the server.
#[derive(Debug, Error)]
pub enum RegisterPlayersError {
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    /// Required `MoosicBox` profile is missing
    #[error("Missing profile")]
    MissingProfile,
}

/// Primary error type for application state operations.
///
/// This error type encompasses all possible errors that can occur during
/// application state management, including player operations, `WebSocket`
/// communication, persistence, and API requests.
#[derive(Debug, Error)]
pub enum AppStateError {
    /// Unknown error with custom message
    #[error("Unknown({0})")]
    Unknown(String),
    /// Action is missing required parameter
    #[error("Action missing param")]
    ActionMissingParam,
    /// Action has invalid parameter value
    #[error("Action invalid param")]
    ActionInvalidParam,
    /// Audio player error
    #[error(transparent)]
    Player(#[from] PlayerError),
    /// `UPnP` initialization error
    #[cfg(feature = "upnp")]
    #[error(transparent)]
    InitUpnp(#[from] InitUpnpError),
    /// Player registration error
    #[error(transparent)]
    RegisterPlayers(#[from] RegisterPlayersError),
    /// Audio output scanning error
    #[error(transparent)]
    ScanOutputs(#[from] ScanOutputsError),
    /// `WebSocket` initialization error
    #[error(transparent)]
    InitWs(#[from] ws::InitWsError),
    /// `WebSocket` close error
    #[error(transparent)]
    CloseWs(#[from] ws::CloseWsError),
    /// `WebSocket` message send error
    #[error(transparent)]
    SendWsMessage(#[from] ws::SendWsMessageError),
    /// Audio zones fetch error
    #[error(transparent)]
    FetchAudioZones(#[from] FetchAudioZonesError),
    /// Proxied API request error
    #[error(transparent)]
    ProxyRequest(#[from] ProxyRequestError),
    /// `WebSocket` connection error
    #[error(transparent)]
    ConnectWs(#[from] ConnectWsError),
    /// Async task join error
    #[error(transparent)]
    Join(#[from] switchy_async::task::JoinError),
    /// Runtime connection configuration is incomplete or invalid.
    #[error("Invalid connection configuration: {0}")]
    InvalidConnectionConfiguration(&'static str),
    /// Another saved connection already has this name.
    #[error("A connection named \"{0}\" already exists")]
    DuplicateConnectionName(String),
    /// Persistence layer error
    #[error(transparent)]
    Persistence(#[from] hyperchad::state::Error),
}

impl AppStateError {
    /// Creates an unknown error with a custom message.
    ///
    /// Used for errors that don't fit into other error categories or when
    /// wrapping error messages from external sources.
    #[must_use]
    pub fn unknown(message: impl Into<String>) -> Self {
        Self::Unknown(message.into())
    }
}

/// Complete immutable configuration required to activate a server connection.
///
/// Construction validates every connection prerequisite together, preventing
/// connection-dependent services from observing a partially populated state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionConfig {
    api_url: String,
    profile: String,
    connection_id: String,
    connection_name: Option<String>,
    client_id: Option<String>,
    signature_token: Option<String>,
    api_token: Option<String>,
    built_in: bool,
}

/// What [`ConnectionConfig::server_scope`] calls the server built into the
/// app, whose address changes from run to run.
pub const BUILT_IN_SERVER_SCOPE: &str = "builtin";

impl ConnectionConfig {
    /// The server and profile this connection talks to. Sessions, audio
    /// zones and players only mean something within one of these.
    ///
    /// The URL is compared without trailing slashes, so `http://host/` and
    /// `http://host` are the same server. The built-in server is
    /// [`BUILT_IN_SERVER_SCOPE`] whatever its address, so what's remembered
    /// for it outlives the port it ran on. Behind a tunnel, the client ID tells
    /// one home from another at the same URL.
    #[must_use]
    pub fn server_scope(&self) -> String {
        let server = if self.built_in {
            BUILT_IN_SERVER_SCOPE
        } else {
            self.api_url.trim_end_matches('/')
        };
        let home = match &self.client_id {
            Some(client_id) if !self.built_in => format!("@{client_id}"),
            _ => String::new(),
        };
        format!("{server}{home}#{}", self.profile)
    }

    /// Marks this as the connection to the server built into the app.
    #[must_use]
    pub const fn built_in(mut self) -> Self {
        self.built_in = true;
        self
    }

    /// Whether this is the connection to the server built into the app.
    #[must_use]
    pub const fn is_built_in(&self) -> bool {
        self.built_in
    }

    /// Creates a validated runtime connection configuration.
    ///
    /// # Errors
    ///
    /// * If `api_url`, `profile`, or `connection_id` is empty
    pub fn new(
        api_url: impl Into<String>,
        profile: impl Into<String>,
        connection_id: impl Into<String>,
    ) -> Result<Self, AppStateError> {
        let api_url = api_url.into();
        let profile = profile.into();
        let connection_id = connection_id.into();

        if api_url.trim().is_empty() {
            return Err(AppStateError::InvalidConnectionConfiguration(
                "empty API URL",
            ));
        }
        if !api_url.starts_with("http://") && !api_url.starts_with("https://") {
            return Err(AppStateError::InvalidConnectionConfiguration(
                "API URL must use HTTP or HTTPS",
            ));
        }
        if profile.trim().is_empty() {
            return Err(AppStateError::InvalidConnectionConfiguration(
                "empty profile",
            ));
        }
        if connection_id.trim().is_empty() {
            return Err(AppStateError::InvalidConnectionConfiguration(
                "empty connection ID",
            ));
        }

        Ok(Self {
            api_url,
            profile,
            connection_id,
            connection_name: None,
            client_id: None,
            signature_token: None,
            api_token: None,
            built_in: false,
        })
    }

    /// Sets the connection display name.
    #[must_use]
    pub fn with_connection_name(mut self, connection_name: Option<String>) -> Self {
        self.connection_name = connection_name;
        self
    }

    /// Sets optional authentication values used by HTTP and WebSocket clients.
    #[must_use]
    pub fn with_credentials(
        mut self,
        client_id: Option<String>,
        signature_token: Option<String>,
        api_token: Option<String>,
    ) -> Self {
        self.client_id = client_id;
        self.signature_token = signature_token;
        self.api_token = api_token;
        self
    }

    /// Returns the API endpoint.
    #[must_use]
    pub fn api_url(&self) -> &str {
        &self.api_url
    }

    /// Returns the profile name.
    #[must_use]
    pub fn profile(&self) -> &str {
        &self.profile
    }

    /// Returns the current bearer credential. Never include it in logs or cache keys.
    #[expect(clippy::must_use_candidate, reason = "Option is already must_use")]
    pub fn api_token(&self) -> Option<&str> {
        self.api_token.as_deref()
    }

    /// Returns the client identity used for authenticated artwork requests.
    #[expect(clippy::must_use_candidate, reason = "Option is already must_use")]
    pub fn client_id(&self) -> Option<&str> {
        self.client_id.as_deref()
    }

    /// Returns the current signature credential. Never include it in logs or cache keys.
    #[expect(clippy::must_use_candidate, reason = "Option is already must_use")]
    pub fn signature_token(&self) -> Option<&str> {
        self.signature_token.as_deref()
    }

    /// Returns the stable connection identifier.
    #[must_use]
    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }
}

/// Observable lifecycle state for the active server connection.
pub use moosicbox_app_models::ConnectionStatus;
/// Which server the app is set to connect to.
pub use moosicbox_app_models::{BUILT_IN_SERVER_NAME, ServerSelection};

/// The profile a connection uses when it doesn't name one.
pub const DEFAULT_PROFILE: &str = "master";

/// Parameters for updating application state.
///
/// This struct contains optional fields for updating various aspects of the application
/// state. Each field is doubly-optional (`Option<Option<T>>`) where:
/// * `None` means don't update this field
/// * `Some(None)` means clear/remove the value
/// * `Some(Some(value))` means set to the specified value
#[derive(Debug, Clone, Default, Error, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAppState {
    /// Connection identifier
    pub connection_id: Option<Option<String>>,
    /// Connection display name
    pub connection_name: Option<Option<String>>,
    /// `MoosicBox` API server URL
    pub api_url: Option<Option<String>>,
    /// Client identifier for authentication
    pub client_id: Option<Option<String>>,
    /// Signature token for authentication
    pub signature_token: Option<Option<String>>,
    /// API authentication token
    pub api_token: Option<Option<String>>,
    /// `MoosicBox` profile name
    pub profile: Option<Option<String>>,
    /// Target for audio playback
    pub playback_target: Option<Option<PlaybackTarget>>,
    /// Currently active session identifier
    pub current_session_id: Option<Option<u64>>,
}

impl std::fmt::Display for UpdateAppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!("{self:?}"))
    }
}

/// Type of audio player.
///
/// Distinguishes between local audio players and remote `UPnP`/DLNA players,
/// each with their own configuration and requirements.
#[derive(Clone)]
pub enum PlayerType {
    /// Local audio player using system audio outputs
    Local,
    /// `UPnP`/DLNA network player
    #[cfg(feature = "upnp")]
    Upnp {
        /// Music API adapter for accessing the library
        source_to_music_api: Arc<Box<dyn moosicbox_music_api::SourceToMusicApi + Send + Sync>>,
        /// `UPnP` device information
        device: Box<switchy_upnp::Device>,
        /// `UPnP` service interface
        service: Box<switchy_upnp::Service>,
    },
}

impl std::fmt::Debug for PlayerType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local => write!(f, "Local"),
            #[cfg(feature = "upnp")]
            Self::Upnp {
                device, service, ..
            } => f
                .debug_struct("Upnp")
                .field("device", device)
                .field("service", service)
                .finish(),
        }
    }
}

/// Association between a playback target, session, and player.
///
/// Represents an active player instance that is bound to a specific playback
/// target (audio zone or connection output) and session.
#[derive(Debug, Clone)]
pub struct PlaybackTargetSessionPlayer {
    /// Target destination for audio playback
    pub playback_target: ApiPlaybackTarget,
    /// Session identifier
    pub session_id: u64,
    /// Player handler for controlling playback
    pub player: PlaybackHandler,
    /// Type of player (local or `UPnP`)
    pub player_type: PlayerType,
}

/// The choices made while connected to one server: the session being
/// looked at and where playback goes. They're kept per server so switching
/// connections never applies one server's ids to another.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionSelection {
    /// The session being looked at
    pub session_id: Option<u64>,
    /// Where playback goes
    pub playback_target: Option<PlaybackTarget>,
}

type ConnectionTask = switchy_async::task::JoinHandle<Result<(), AppStateError>>;
type ConnectionTasks = Arc<RwLock<Vec<ConnectionTask>>>;

/// Central application state container.
///
/// This struct holds all runtime state for a `MoosicBox` application, including:
/// * Server connection configuration (API URL, tokens, profile)
/// * `WebSocket` connection state and message handling
/// * Active audio players and playback sessions
/// * Audio zones and connection outputs
/// * Persistence layer for storing configuration
/// * Event listeners for state changes
///
/// All fields are wrapped in `Arc<RwLock<_>>` for thread-safe shared access.
#[derive(Clone, Default)]
pub struct AppState {
    /// `SQLite` persistence layer for storing configuration
    pub persistence: Arc<RwLock<Option<Arc<SqlitePersistence>>>>,
    /// Canonical validated configuration for the active connection.
    pub connection_config: Arc<RwLock<Option<ConnectionConfig>>>,
    /// The server the active connection was selected as, kept when it
    /// couldn't be activated, so the app can say which server it can't reach
    pub active_server: Arc<RwLock<Option<ServerSelection>>>,
    /// The address of the server built into the app, when it has one
    built_in_endpoint: Arc<std::sync::RwLock<Option<String>>>,
    /// Observable lifecycle state for the active connection.
    pub connection_status: Arc<RwLock<ConnectionStatus>>,
    /// Monotonically increasing identifier used to invalidate stale connection tasks.
    pub connection_generation: Arc<AtomicU64>,
    resource_publication: Arc<switchy_async::sync::Mutex<()>>,
    resource_epoch: Arc<AtomicU64>,
    resource_publication_incomplete: Arc<AtomicBool>,
    /// How many times a `WebSocket` connected, so a reconnect the server
    /// turns away after a working connection can refresh the sign-in again.
    ws_connects: Arc<AtomicU64>,
    /// Join handles for output/player/fetch work owned by the active generation.
    pub connection_task_handles: ConnectionTasks,
    /// One more than the connection generation `UPnP` discovery last started
    /// for, so each generation discovers once.
    #[cfg(feature = "upnp")]
    upnp_discovery_generation: Arc<AtomicU64>,
    /// `MoosicBox` API server URL
    pub api_url: Arc<RwLock<Option<String>>>,
    /// `MoosicBox` profile name
    pub profile: Arc<RwLock<Option<String>>>,
    /// `WebSocket` server URL
    pub ws_url: Arc<RwLock<Option<String>>>,
    /// `WebSocket` connection identifier
    pub ws_connection_id: Arc<RwLock<Option<String>>>,
    /// Connection identifier
    pub connection_id: Arc<RwLock<Option<String>>>,
    /// Connection display name
    pub connection_name: Arc<RwLock<Option<String>>>,
    /// Signature token for authentication
    pub signature_token: Arc<RwLock<Option<String>>>,
    /// Client identifier for authentication
    pub client_id: Arc<RwLock<Option<String>>>,
    /// API authentication token
    pub api_token: Arc<RwLock<Option<String>>>,
    /// What this device may do on the server
    rights: Arc<std::sync::RwLock<DeviceRights>>,
    /// The server is from before there were rights
    without_rights: Arc<AtomicBool>,
    /// Listeners called when what this device may do on the server changes
    #[allow(clippy::type_complexity)]
    on_rights_updated_listeners: Vec<
        Arc<Box<dyn Fn(DeviceRights) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>>,
    >,
    /// Cancellation token for `WebSocket` connection
    pub ws_token: Arc<RwLock<Option<CancellationToken>>>,
    /// Handle for `WebSocket` connection
    pub ws_handle: Arc<RwLock<Option<WsHandle>>>,
    /// Join handle for `WebSocket` task
    #[allow(clippy::type_complexity)]
    pub ws_join_handle:
        Arc<RwLock<Option<switchy_async::task::JoinHandle<Result<(), AppStateError>>>>>,
    /// Active players for each audio zone
    pub audio_zone_active_api_players: Arc<RwLock<BTreeMap<u64, Vec<ApiPlayersMap>>>>,
    /// Currently active players
    pub active_players: Arc<RwLock<Vec<PlaybackTargetSessionPlayer>>>,
    /// Current playback quality setting
    pub playback_quality: Arc<RwLock<Option<PlaybackQuality>>>,
    /// The messages for the server that weren't sent yet, or not confirmed. It lasts
    /// until the app moves to another server.
    ws_outbox: Arc<RwLock<Outbox>>,
    /// Applies the server's messages in the order they came
    ws_messages: Arc<in_order::InOrder>,
    /// Applies the user's own updates in the order they were made
    ws_updates: Arc<in_order::InOrder>,
    /// Currently selected playback target
    pub current_playback_target: Arc<RwLock<Option<PlaybackTarget>>>,
    /// List of all connections
    pub current_connections: Arc<RwLock<Vec<ApiConnection>>>,
    /// Mapping of player IDs to session IDs for players awaiting session info
    pub pending_player_sessions: Arc<RwLock<BTreeMap<u64, u64>>>,
    /// List of all active sessions
    pub current_sessions: Arc<RwLock<Vec<ApiSession>>>,
    /// Sessions whose player is waiting for audio: loading the current
    /// track, or catching up after running out
    pub buffering_sessions: Arc<RwLock<BTreeSet<u64>>>,
    /// How loud the sessions are at each place they play
    volumes: Arc<RwLock<volumes::Volumes>>,
    /// Default location for downloaded files
    pub default_download_location: Arc<std::sync::RwLock<Option<String>>>,
    /// Listeners called when sessions are updated
    #[allow(clippy::type_complexity)]
    pub on_current_sessions_updated_listeners: Vec<
        Arc<Box<dyn Fn(&[ApiSession]) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>>,
    >,
    /// Listeners called when audio zones are updated
    #[allow(clippy::type_complexity)]
    pub on_audio_zone_with_sessions_updated_listeners: Vec<
        Arc<
            Box<
                dyn Fn(&[ApiAudioZoneWithSession]) -> Pin<Box<dyn Future<Output = ()> + Send>>
                    + Send
                    + Sync,
            >,
        >,
    >,
    /// Listeners called when connections are updated
    #[allow(clippy::type_complexity)]
    pub on_connections_updated_listeners: Vec<
        Arc<
            Box<dyn Fn(&[ApiConnection]) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
        >,
    >,
    /// Listeners called when the connection status changes
    #[allow(clippy::type_complexity)]
    pub on_connection_status_updated_listeners: Vec<
        Arc<
            Box<
                dyn Fn(&ConnectionStatus) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
            >,
        >,
    >,
    /// Listeners called when commands of the user couldn't be sent to the server
    #[allow(clippy::type_complexity)]
    pub on_commands_not_sent_listeners:
        Vec<Arc<Box<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>>>,
    /// Currently selected session identifier
    pub current_session_id: Arc<RwLock<Option<u64>>>,
    /// [`ConnectionConfig::server_scope`] of the last activated connection,
    /// kept through a disconnect so reconnecting elsewhere is still a switch
    pub connection_scope: Arc<RwLock<Option<String>>>,
    /// How many times another server or profile took the place of one
    server_switches: Arc<AtomicU64>,
    /// Selections left behind on other servers this run, by server scope
    pub connection_selections: Arc<RwLock<BTreeMap<String, ConnectionSelection>>>,
    /// List of all audio zones with their sessions
    pub current_audio_zones: Arc<RwLock<Vec<ApiAudioZoneWithSession>>>,
    /// List of all available players
    #[allow(clippy::type_complexity)]
    pub current_players: Arc<RwLock<Vec<ApiPlayersMap>>>,
    /// `UPnP` AV transport services for DLNA playback
    #[cfg(feature = "upnp")]
    pub upnp_av_transport_services:
        Arc<RwLock<Vec<moosicbox_upnp::player::UpnpAvTransportService>>>,
    /// Listeners called before handling playback updates
    #[allow(clippy::type_complexity)]
    pub on_before_handle_playback_update_listeners: Vec<
        Arc<
            Box<
                dyn Fn(&ApiUpdateSession) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
            >,
        >,
    >,
    /// Listeners called after handling playback updates
    #[allow(clippy::type_complexity)]
    pub on_after_handle_playback_update_listeners: Vec<
        Arc<
            Box<
                dyn Fn(&ApiUpdateSession) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
            >,
        >,
    >,
    /// Listeners called before updating playlist
    #[allow(clippy::type_complexity)]
    pub on_before_update_playlist_listeners:
        Vec<Arc<Box<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>>>,
    /// Listeners called after updating playlist
    #[allow(clippy::type_complexity)]
    pub on_after_update_playlist_listeners: Vec<
        Arc<Box<dyn Fn(&ApiSession) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>>,
    >,
    /// Listeners called before handling `WebSocket` messages
    #[allow(clippy::type_complexity)]
    pub on_before_handle_ws_message_listeners: Vec<
        Arc<
            Box<dyn Fn(&OutboundPayload) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
        >,
    >,
    /// Listeners called after handling `WebSocket` messages
    #[allow(clippy::type_complexity)]
    pub on_after_handle_ws_message_listeners: Vec<
        Arc<
            Box<dyn Fn(&OutboundPayload) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
        >,
    >,
    /// Listeners called before updating application state
    #[allow(clippy::type_complexity)]
    pub on_before_set_state_listeners: Vec<
        Arc<Box<dyn Fn(&UpdateAppState) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>>,
    >,
    /// Listeners called after updating application state
    #[allow(clippy::type_complexity)]
    pub on_after_set_state_listeners: Vec<
        Arc<Box<dyn Fn(&UpdateAppState) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>>,
    >,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("connection_config", &self.connection_config)
            .field("active_server", &self.active_server)
            .field("built_in_endpoint", &self.built_in_endpoint)
            .field("connection_status", &self.connection_status)
            .field(
                "connection_generation",
                &self.connection_generation.load(Ordering::SeqCst),
            )
            .field("connection_task_handles", &"<JoinHandles>")
            .field("api_url", &self.api_url)
            .field("profile", &self.profile)
            .field("ws_url", &self.ws_url)
            .field("ws_connection_id", &self.ws_connection_id)
            .field("connection_id", &self.connection_id)
            .field("connection_name", &self.connection_name)
            .field("signature_token", &self.signature_token)
            .field("client_id", &self.client_id)
            .field("api_token", &self.api_token)
            .field("rights", &self.rights)
            .field("ws_token", &self.ws_token)
            .field("ws_join_handle", &"<JoinHandle>")
            .field(
                "audio_zone_active_api_players",
                &self.audio_zone_active_api_players,
            )
            .field("active_players", &self.active_players)
            .field("playback_quality", &self.playback_quality)
            .field("ws_outbox", &self.ws_outbox)
            .field("current_playback_target", &self.current_playback_target)
            .field("current_connections", &self.current_connections)
            .field("pending_player_sessions", &self.pending_player_sessions)
            .field("buffering_sessions", &self.buffering_sessions)
            .field("current_sessions", &self.current_sessions)
            .field("default_download_location", &self.default_download_location)
            .field("current_session_id", &self.current_session_id)
            .field("connection_scope", &self.connection_scope)
            .field("connection_selections", &self.connection_selections)
            .field("current_audio_zones", &self.current_audio_zones)
            .field("current_players", &self.current_players)
            .finish_non_exhaustive()
    }
}

/// Stops those of `players` that play.
async fn stop_players(players: Vec<PlaybackTargetSessionPlayer>) {
    for mut entry in players {
        let playing = entry
            .player
            .playback
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|p| p.playing);
        if playing && let Err(e) = entry.player.stop(None).await {
            log::debug!("stop_players: failed to stop player: {e:?}");
        }
    }
}

impl AppState {
    /// Returns the current connection lifecycle status.
    #[must_use]
    pub async fn connection_status(&self) -> ConnectionStatus {
        self.connection_status.read().await.clone()
    }

    /// Sets the connection lifecycle status and tells the status listeners.
    pub async fn set_connection_status(&self, status: ConnectionStatus) {
        *self.connection_status.write().await = status.clone();

        for listener in &self.on_connection_status_updated_listeners {
            listener(&status).await;
        }
    }

    /// What this device may do on the server, as far as it's known: a server
    /// from before there were rights lets every device do everything.
    ///
    /// # Panics
    ///
    /// * If the lock is poisoned
    #[must_use]
    pub fn rights(&self) -> DeviceRights {
        *self.rights.read().unwrap()
    }

    /// Whether the server knows rights: one from before there were any only
    /// lets devices do everything.
    #[must_use]
    pub fn server_has_rights(&self) -> bool {
        !self.without_rights.load(Ordering::SeqCst)
    }

    /// Notes what this device may do, and tells the listeners when it changed.
    /// What plays here stops when it may not play anymore, as it couldn't be
    /// paused either.
    async fn set_rights(&self, rights: DeviceRights) {
        let before = std::mem::replace(&mut *self.rights.write().unwrap(), rights);
        if before == rights {
            return;
        }
        log::info!("This device now has the rights {}", rights.as_str());
        if before >= DeviceRights::Player && rights < DeviceRights::Player {
            self.drop_players().await;
        }
        for listener in &self.on_rights_updated_listeners {
            listener(rights).await;
        }
    }

    /// Asks the server what this device may do. When it doesn't say, what was
    /// known stays: the server checks everything itself. An answer that comes
    /// after the app connected anew is ignored, as it may be another server's.
    pub async fn refresh_rights(&self) {
        let generation = self.connection_generation();
        let answer = self
            .api_proxy_get(RIGHTS_PATH.trim_start_matches('/').to_string(), None)
            .await;
        let rights = match answer {
            Ok(value) => serde_json::from_value::<Rights>(value)
                .map(|x| (x.rights, true))
                .ok(),
            // The server is from before there were rights
            Err(AppStateError::ProxyRequest(ProxyRequestError::FailureResponse {
                status: 404,
                ..
            })) => Some((DeviceRights::Full, false)),
            Err(e) => {
                log::debug!("refresh_rights: {e:?}");
                None
            }
        };
        if let Some((rights, has_rights)) = rights
            && self.is_active_connection_generation(generation)
        {
            self.without_rights.store(!has_rights, Ordering::SeqCst);
            self.set_rights(rights).await;
        }
    }

    /// Asks again what this device may do, where the server doesn't end the
    /// connection when that changes. Gets the app ready to play if it may now.
    pub(crate) async fn check_rights(&self, generation: u64) {
        let could_play = self.rights() >= DeviceRights::Player;
        self.refresh_rights().await;
        if !could_play
            && self.rights() >= DeviceRights::Player
            && let Err(e) = self.initialize_connection_dependencies(generation).await
        {
            log::debug!("check_rights: initialize_connection_dependencies failed: {e:?}");
        }
    }

    /// Returns the active connection generation.
    #[must_use]
    pub fn connection_generation(&self) -> u64 {
        self.connection_generation.load(Ordering::SeqCst)
    }

    /// How many times the app moved to another server or profile: what's from
    /// before the last time means nothing now, even when it moved back.
    #[must_use]
    pub fn server_switches(&self) -> u64 {
        self.server_switches.load(Ordering::SeqCst)
    }

    /// Returns the current artwork authorization epoch without exposing credentials.
    #[must_use]
    pub fn resource_context_epoch(&self) -> u64 {
        self.resource_epoch.load(Ordering::SeqCst)
    }

    /// Takes a coherent copy of the current endpoint, profile and artwork credentials.
    /// Returns `None` while a connection is absent or a cancelled publication is incomplete.
    pub async fn connection_resource_snapshot(&self) -> Option<ConnectionConfig> {
        let _publication = self.resource_publication.lock().await;
        if self.resource_publication_incomplete.load(Ordering::SeqCst) {
            return None;
        }
        let mut config = self.connection_config.read().await.clone()?;
        let id = self.connection_id.read().await.clone()?;
        let url = self.api_url.read().await.clone()?;
        let profile = self.profile.read().await.clone()?;
        if id != config.connection_id || url != config.api_url {
            return None;
        }
        config.profile = profile;
        config.client_id.clone_from(&*self.client_id.read().await);
        config.api_token.clone_from(&*self.api_token.read().await);
        config
            .signature_token
            .clone_from(&*self.signature_token.read().await);
        Some(config)
    }

    /// Returns whether `generation` still owns the active connection lifecycle.
    #[must_use]
    pub fn is_active_connection_generation(&self, generation: u64) -> bool {
        self.connection_generation() == generation
    }

    async fn cancel_connection_tasks(&self) {
        for handle in self.connection_task_handles.write().await.drain(..) {
            handle.abort();
            if let Err(error) = handle.await {
                log::debug!("Connection task finished while cancelling: {error}");
            }
        }
    }

    /// Activates a complete validated runtime connection configuration.
    ///
    /// This is the canonical entry point for starting connection-dependent
    /// services. All prerequisite fields are published before connection work is
    /// scheduled.
    ///
    /// # Errors
    ///
    /// * If existing connection resources cannot be closed
    /// * If connection-dependent startup cannot be scheduled
    pub async fn activate_connection(&self, config: ConnectionConfig) -> Result<(), AppStateError> {
        self.resource_publication_incomplete
            .store(true, Ordering::SeqCst);
        self.resource_epoch.fetch_add(1, Ordering::SeqCst);
        self.connection_generation.fetch_add(1, Ordering::SeqCst);
        self.close_ws_connection().await?;
        self.cancel_connection_tasks().await;
        self.set_connection_status(ConnectionStatus::Connecting)
            .await;
        self.enter_connection_scope(&config).await;
        {
            let _publication = self.resource_publication.lock().await;
            *self.connection_config.write().await = Some(config.clone());
        }
        Self::configure_remote_music_apis(&config);

        self.set_state(UpdateAppState {
            connection_id: Some(Some(config.connection_id.clone())),
            connection_name: Some(config.connection_name.clone()),
            api_url: Some(Some(config.api_url.clone())),
            client_id: Some(config.client_id.clone()),
            signature_token: Some(config.signature_token.clone()),
            api_token: Some(config.api_token.clone()),
            profile: Some(Some(config.profile.clone())),
            ..Default::default()
        })
        .await?;

        // `set_state` only restarts the connection when its details changed,
        // but it was closed above, so activating unchanged details (a retry,
        // or a profile created on the server) must start it again
        if self.ws_join_handle.read().await.is_none() {
            self.update_connection_state().await?;
        }

        Ok(())
    }

    fn configure_remote_music_apis(config: &ConnectionConfig) {
        use moosicbox_music_api::MusicApi;
        use moosicbox_music_models::ApiSource;
        use moosicbox_remote_library::RemoteLibraryMusicApi;

        let apis = ApiSource::all().map(|source| {
            let api: Arc<Box<dyn MusicApi>> =
                Arc::new(Box::new(moosicbox_music_api::CachedMusicApi::new(
                    RemoteLibraryMusicApi::new(
                        config.api_url.clone(),
                        source,
                        config.profile.clone(),
                    )
                    .with_token(config.api_token.clone()),
                )));
            api
        });

        REMOTE_MEDIA_APIS.upsert(
            config.profile.clone(),
            moosicbox_media_api::MediaApis::from_apis(apis, []),
        );
    }

    /// Makes the state belong to `config`'s server.
    ///
    /// Moving to another server sets the current selection aside for when it
    /// comes back, restores the one last used there (or the playback target
    /// remembered for it), and drops everything that came from the old
    /// server: its sessions, zones, connections and players (stopping any
    /// that were playing). Players are never carried over, since they'd keep
    /// a session id that means something else on the new server.
    ///
    /// Remembered targets that can't be read or saved are logged and skipped:
    /// they never stop the connection.
    async fn enter_connection_scope(&self, config: &ConnectionConfig) {
        let scope = config.server_scope();
        let previous = self.connection_scope.write().await.replace(scope.clone());
        if previous.as_ref() == Some(&scope) {
            return;
        }
        if previous.is_some() {
            self.server_switches.fetch_add(1, Ordering::SeqCst);
        }
        let remembered_target = self
            .remembered_playback_target(&scope)
            .await
            .unwrap_or_else(|e| {
                log::warn!("enter_connection_scope: couldn't read the remembered target: {e:?}");
                None
            });

        let Some(previous) = previous else {
            self.enter_first_connection_scope(&scope, remembered_target)
                .await;
            return;
        };
        log::debug!("enter_connection_scope: switching from '{previous}' to '{scope}'");

        let left_behind = ConnectionSelection {
            session_id: self.current_session_id.write().await.take(),
            playback_target: self.current_playback_target.write().await.take(),
        };
        let restored = {
            let mut selections = self.connection_selections.write().await;
            selections.insert(previous, left_behind);
            selections.remove(&scope).unwrap_or_default()
        };

        // The target goes in before the old server's lists are cleared, so
        // the outputs redrawn for the empty lists already show it. The
        // session id has to wait: the sessions listener forgets any id it
        // can't find in the (now empty) list.
        *self.current_playback_target.write().await =
            restored.playback_target.or(remembered_target);
        self.drop_server_state().await;
        *self.current_session_id.write().await = restored.session_id;
    }

    /// The first connection this run keeps the target loaded at startup,
    /// unless one was remembered for this server. A target loaded from the
    /// single key saved before targets were kept per server is moved to
    /// this server, so a later start doesn't apply it to a different one.
    async fn enter_first_connection_scope(
        &self,
        scope: &str,
        remembered_target: Option<PlaybackTarget>,
    ) {
        if remembered_target.is_some() {
            *self.current_playback_target.write().await = remembered_target;
            return;
        }
        let Some(legacy_target) = self.current_playback_target.read().await.clone() else {
            return;
        };
        if let Err(e) = self
            .remember_playback_target(scope, Some(&legacy_target))
            .await
        {
            log::warn!(
                "enter_connection_scope: couldn't move the saved target to '{scope}': {e:?}"
            );
        }
    }

    /// Stops and forgets the players, and clears the sessions, zones and
    /// connections fetched from the current server.
    async fn drop_server_state(&self) {
        self.drop_players().await;
        self.forget_messages().await;
        self.without_rights.store(false, Ordering::SeqCst);
        self.set_rights(DeviceRights::Full).await;

        self.current_sessions.write().await.clear();
        self.forget_volumes().await;
        for listener in &self.on_current_sessions_updated_listeners {
            listener(&[]).await;
        }
        self.current_audio_zones.write().await.clear();
        for listener in &self.on_audio_zone_with_sessions_updated_listeners {
            listener(&[]).await;
        }
        self.current_connections.write().await.clear();
        for listener in &self.on_connections_updated_listeners {
            listener(&[]).await;
        }
    }

    /// Stops and forgets the players, and the outputs they were made for.
    async fn drop_players(&self) {
        // The outputs first, so that no more players are made for them
        self.current_players.write().await.clear();
        self.audio_zone_active_api_players.write().await.clear();
        let players = std::mem::take(&mut *self.active_players.write().await);
        stop_players(players).await;
        self.pending_player_sessions.write().await.clear();
        // Renderers are looked for again once it may play
        #[cfg(feature = "upnp")]
        self.upnp_discovery_generation.store(0, Ordering::SeqCst);
    }

    /// Stops and forgets the players of sessions that are gone, which nobody
    /// could pause anymore.
    pub(crate) async fn drop_players_without_session(&self) {
        let sessions = self.session_ids().await;
        let gone = self
            .active_players
            .write()
            .await
            .extract_if(.., |x| !sessions.contains(&x.session_id))
            .collect();
        stop_players(gone).await;
    }

    async fn session_ids(&self) -> BTreeSet<u64> {
        let sessions = self.current_sessions.read().await;
        sessions.iter().map(|x| x.session_id).collect()
    }

    /// Replaces the active connection with a new complete configuration.
    ///
    /// All tasks owned by the previous generation are invalidated before the new
    /// configuration is activated.
    ///
    /// # Errors
    ///
    /// * If existing connection resources cannot be closed
    /// * If activating the replacement connection fails
    pub async fn replace_connection(&self, config: ConnectionConfig) -> Result<(), AppStateError> {
        self.activate_connection(config).await
    }

    /// Replaces the active connection only when its complete configuration changed.
    ///
    /// Returns `true` when a new lifecycle generation was activated.
    ///
    /// # Errors
    ///
    /// * If existing connection resources cannot be closed
    /// * If activating the replacement connection fails
    pub async fn replace_connection_if_changed(
        &self,
        config: ConnectionConfig,
    ) -> Result<bool, AppStateError> {
        if self.connection_config.read().await.as_ref() == Some(&config) {
            return Ok(false);
        }
        self.replace_connection(config).await?;
        Ok(true)
    }

    /// Retries the current connection using a new lifecycle generation.
    ///
    /// # Errors
    ///
    /// * If no active connection configuration exists
    /// * If existing connection resources cannot be closed
    /// * If reactivating the connection fails
    pub async fn retry_connection(&self) -> Result<(), AppStateError> {
        let config = self.connection_config.read().await.clone().ok_or(
            AppStateError::InvalidConnectionConfiguration("no active connection to retry"),
        )?;
        self.activate_connection(config).await
    }

    /// Marks the active generation as terminally failed.
    ///
    /// Returns `false` when the failure belongs to a stale connection generation.
    pub async fn fail_connection(&self, generation: u64, message: impl Into<String>) -> bool {
        if !self.is_active_connection_generation(generation) {
            return false;
        }
        self.set_connection_status(ConnectionStatus::Failed {
            message: message.into(),
        })
        .await;
        true
    }

    /// Marks the active connection as failed when it's to the server built
    /// into the app, which stopped for the reason in `message`. A connection
    /// to another server carries on.
    ///
    /// Returns whether the active connection was failed.
    pub async fn fail_built_in_connection(&self, message: impl Into<String>) -> bool {
        let generation = self.connection_generation();
        let built_in = self
            .connection_config
            .read()
            .await
            .as_ref()
            .is_some_and(ConnectionConfig::is_built_in);
        built_in && self.fail_connection(generation, message).await
    }

    /// Disconnects the active runtime connection and clears its configuration.
    ///
    /// # Errors
    ///
    /// * If closing the active WebSocket connection fails
    pub async fn disconnect(&self) -> Result<(), AppStateError> {
        self.resource_publication_incomplete
            .store(true, Ordering::SeqCst);
        self.resource_epoch.fetch_add(1, Ordering::SeqCst);
        self.connection_generation.fetch_add(1, Ordering::SeqCst);
        self.set_connection_status(ConnectionStatus::ShuttingDown)
            .await;
        self.close_ws_connection().await?;
        self.forget_messages().await;
        self.cancel_connection_tasks().await;
        self.connection_config.write().await.take();
        self.active_server.write().await.take();
        self.set_connection_status(ConnectionStatus::Unconfigured)
            .await;
        Ok(())
    }

    /// Creates a new application state with default values.
    ///
    /// All fields are initialized to empty/default values. Use builder methods
    /// like `with_persistence` and `with_on_*_listener` to configure the state
    /// before use.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a listener to be called before handling playback updates.
    ///
    /// The listener receives the update session information and can perform
    /// pre-processing or validation before the update is applied.
    #[must_use]
    pub fn with_on_before_handle_playback_update_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(ApiUpdateSession) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_before_handle_playback_update_listeners
            .push(Arc::new(Box::new(move |update_session| {
                let listener = listener.clone();
                let update_session = update_session.to_owned();
                Box::pin(async move { listener(update_session).await })
            })));
        self
    }

    /// Registers a listener to be called after handling playback updates.
    ///
    /// The listener receives the update session information and can perform
    /// post-processing tasks after the update has been applied to players.
    #[must_use]
    pub fn with_on_after_handle_playback_update_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(ApiUpdateSession) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_after_handle_playback_update_listeners
            .push(Arc::new(Box::new(move |update_session| {
                let listener = listener.clone();
                let update_session = update_session.to_owned();
                Box::pin(async move { listener(update_session).await })
            })));
        self
    }

    /// Registers a listener to be called before updating the playlist.
    ///
    /// The listener can perform pre-processing tasks before the playlist
    /// update is applied.
    #[must_use]
    pub fn with_on_before_update_playlist_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn() -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_before_update_playlist_listeners
            .push(Arc::new(Box::new(move || {
                let listener = listener.clone();
                Box::pin(async move { listener().await })
            })));
        self
    }

    /// Registers a listener to be called after updating the playlist.
    ///
    /// The listener receives the updated session and can perform post-processing
    /// tasks such as UI updates or analytics tracking.
    #[must_use]
    pub fn with_on_after_update_playlist_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(ApiSession) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_after_update_playlist_listeners
            .push(Arc::new(Box::new(move |session| {
                let listener = listener.clone();
                let session = session.to_owned();
                Box::pin(async move { listener(session).await })
            })));
        self
    }

    /// Registers a listener to be called before handling `WebSocket` messages.
    ///
    /// The listener receives the incoming message payload and can perform
    /// validation or logging before the message is processed.
    #[must_use]
    pub fn with_on_before_handle_ws_message_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(OutboundPayload) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_before_handle_ws_message_listeners
            .push(Arc::new(Box::new(move |message| {
                let listener = listener.clone();
                let message = message.to_owned();
                Box::pin(async move { listener(message).await })
            })));
        self
    }

    /// Registers a listener to be called after handling `WebSocket` messages.
    ///
    /// The listener receives the processed message payload and can perform
    /// post-processing tasks such as UI updates or state synchronization.
    #[must_use]
    pub fn with_on_after_handle_ws_message_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(OutboundPayload) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_after_handle_ws_message_listeners
            .push(Arc::new(Box::new(move |message| {
                let listener = listener.clone();
                let message = message.to_owned();
                Box::pin(async move { listener(message).await })
            })));
        self
    }

    /// Registers a listener to be called before updating application state.
    ///
    /// The listener receives the state update parameters and can perform
    /// validation or side effects before the state is modified.
    #[must_use]
    pub fn with_on_before_set_state_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(UpdateAppState) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_before_set_state_listeners
            .push(Arc::new(Box::new(move |message| {
                let listener = listener.clone();
                let message = message.to_owned();
                Box::pin(async move { listener(message).await })
            })));
        self
    }

    /// Registers a listener to be called after updating application state.
    ///
    /// The listener receives the state update parameters and can perform
    /// post-processing tasks such as persistence or event propagation.
    #[must_use]
    pub fn with_on_after_set_state_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(UpdateAppState) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_after_set_state_listeners
            .push(Arc::new(Box::new(move |message| {
                let listener = listener.clone();
                let message = message.to_owned();
                Box::pin(async move { listener(message).await })
            })));
        self
    }

    /// Registers a listener to be called when the current sessions are updated.
    ///
    /// The listener receives the complete list of current sessions and can
    /// update UI or perform other tasks in response to session changes.
    #[must_use]
    pub fn with_on_current_sessions_updated_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(Vec<ApiSession>) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_current_sessions_updated_listeners
            .push(Arc::new(Box::new(move |message| {
                let listener = listener.clone();
                let message = message.to_owned();
                Box::pin(async move { listener(message).await })
            })));
        self
    }

    /// Registers a listener to be called when audio zones with sessions are updated.
    ///
    /// The listener receives the complete list of audio zones with their
    /// associated sessions, useful for updating zone-based UI components.
    #[must_use]
    pub fn with_on_audio_zone_with_sessions_updated_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(Vec<ApiAudioZoneWithSession>) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_audio_zone_with_sessions_updated_listeners
            .push(Arc::new(Box::new(move |message| {
                let listener = listener.clone();
                let message = message.to_owned();
                Box::pin(async move { listener(message).await })
            })));
        self
    }

    /// Registers a listener to be called when connections are updated.
    ///
    /// The listener receives the complete list of connections and can update
    /// UI or perform other tasks in response to connection changes.
    #[must_use]
    pub fn with_on_connections_updated_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(Vec<ApiConnection>) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_connections_updated_listeners
            .push(Arc::new(Box::new(move |message| {
                let listener = listener.clone();
                let message = message.to_owned();
                Box::pin(async move { listener(message).await })
            })));
        self
    }

    /// Adds a listener called whenever the connection status changes.
    #[must_use]
    pub fn with_on_connection_status_updated_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(ConnectionStatus) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_connection_status_updated_listeners
            .push(Arc::new(Box::new(move |status| {
                let listener = listener.clone();
                let status = status.to_owned();
                Box::pin(async move { listener(status).await })
            })));
        self
    }

    /// Adds a listener called when commands of the user were given up, since the
    /// server couldn't be reached in time.
    #[must_use]
    pub fn with_on_commands_not_sent_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn() -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_commands_not_sent_listeners
            .push(Arc::new(Box::new(move || {
                let listener = listener.clone();
                Box::pin(async move { listener().await })
            })));
        self
    }

    /// Adds a listener called when what this device may do on the server changes.
    #[must_use]
    pub fn with_on_rights_updated_listener<F: Future<Output = ()> + Send>(
        mut self,
        listener: impl Fn(DeviceRights) -> F + Send + Sync + 'static,
    ) -> Self {
        let listener = Arc::new(Box::new(listener));
        self.on_rights_updated_listeners
            .push(Arc::new(Box::new(move |rights| {
                let listener = listener.clone();
                Box::pin(async move { listener(rights).await })
            })));
        self
    }

    /// Gets the currently active session if one is selected.
    ///
    /// Returns a cloned copy of the session data. Use `get_current_session_ref`
    /// if you need a reference without cloning.
    #[must_use]
    pub async fn get_current_session(&self) -> Option<ApiSession> {
        self.get_current_session_ref().await.map(|x| x.clone())
    }

    /// Gets a read lock reference to the currently active session if one is selected.
    ///
    /// Returns a lock guard that provides efficient read access without cloning.
    /// The guard will block other writers until dropped.
    #[must_use]
    pub async fn get_current_session_ref(&self) -> Option<RwLockReadGuard<'_, ApiSession>> {
        let session_id = (*self.current_session_id.read().await)?;
        let binding = self.current_sessions.read().await;
        if !binding.iter().any(|x| x.session_id == session_id) {
            return None;
        }

        let binding: RwLockReadGuard<ApiSession> = RwLockReadGuard::map(binding, |x| {
            for session in x {
                if session.session_id == session_id {
                    return session;
                }
            }
            unreachable!();
        });

        Some(binding)
    }

    /// Sets the default download location path and persists it to storage.
    ///
    /// The path will be saved to the persistence layer and loaded on future
    /// application starts.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    ///
    /// # Panics
    ///
    /// * If the `default_download_location` `RwLock` is poisoned
    pub async fn set_default_download_location(&self, path: String) -> Result<(), AppStateError> {
        self.persist_default_download_location(path.as_str())
            .await?;

        *self.default_download_location.write().unwrap() = Some(path);

        Ok(())
    }

    /// Gets the default download location path.
    ///
    /// Returns the configured path for file downloads, or `None` if no default
    /// location has been set.
    ///
    /// # Panics
    ///
    /// * If the `default_download_location` `RwLock` is poisoned
    #[must_use]
    pub fn get_default_download_location(&self) -> Option<String> {
        self.default_download_location.read().unwrap().clone()
    }

    /// Where players stream from: the server this is connected to, with the credentials it
    /// takes now.
    async fn player_source(&self) -> Result<PlayerSource, AppStateError> {
        let profile = { self.profile.read().await.clone() };
        let Some(profile) = profile else {
            return Err(AppStateError::unknown("Missing profile"));
        };

        let mut headers = BTreeMap::new();
        headers.insert("moosicbox-profile".to_string(), profile);

        if self.api_token.read().await.is_some() {
            headers.insert(
                "Authorization".to_string(),
                self.api_token.read().await.as_ref().unwrap().clone(),
            );
        }

        let query = if self.client_id.read().await.is_some()
            && self.signature_token.read().await.is_some()
        {
            let mut query = BTreeMap::new();
            query.insert(
                "clientId".to_string(),
                self.client_id.read().await.as_ref().unwrap().clone(),
            );
            query.insert(
                "signature".to_string(),
                self.signature_token.read().await.as_ref().unwrap().clone(),
            );
            Some(query)
        } else {
            None
        };

        let host = self
            .api_url
            .read()
            .await
            .clone()
            .ok_or_else(|| AppStateError::unknown("API_URL not set"))?;

        Ok(PlayerSource::Remote {
            host,
            headers: Some(headers),
            query,
        })
    }

    /// Creates a new audio player for the specified session and playback target.
    ///
    /// Initializes either a local or `UPnP` player depending on the player type, configures
    /// it with the appropriate authentication headers and endpoints, and initializes it
    /// with the current session's playback state.
    ///
    /// # Errors
    ///
    /// * If there is a `PlayerError`
    /// * If the request is missing a `MoosicBox` profile
    /// * If an unknown error occurs
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    ///
    /// # Examples
    ///
    /// ```ignore
    /// # use moosicbox_app_state::{AppState, PlayerType};
    /// # use moosicbox_session::models::ApiPlaybackTarget;
    /// # use moosicbox_audio_output::AudioOutputInfo;
    /// # async fn example(state: AppState, output: AudioOutputInfo) -> Result<(), Box<dyn std::error::Error>> {
    /// let player = state
    ///     .new_player(
    ///         1,
    ///         ApiPlaybackTarget::AudioZone { audio_zone_id: 7 },
    ///         output,
    ///         PlayerType::Local,
    ///     )
    ///     .await?;
    ///
    /// let _player_id = player.id;
    /// # Ok(())
    /// # }
    /// ```
    #[allow(clippy::too_many_lines)]
    pub async fn new_player(
        &self,
        session_id: u64,
        playback_target: ApiPlaybackTarget,
        output: AudioOutputInfo,
        player_type: PlayerType,
    ) -> Result<PlaybackHandler, AppStateError> {
        let player_source = self.player_source().await?;

        let mut player = match player_type {
            PlayerType::Local => {
                let local_player = LocalPlayer::new(player_source, Some(PlaybackType::Stream))
                    .await
                    .map_err(|e| {
                        AppStateError::unknown(format!(
                            "Failed to initialize new local player: {e:?}"
                        ))
                    })?
                    .with_output(output.clone())
                    .with_profile_config(moosicbox_player::local::AppType::App);

                let playback = local_player.playback.clone();

                let handler = PlaybackHandler::new(local_player.clone())
                    .with_playback(playback)
                    .with_output(Some(Arc::new(std::sync::Mutex::new(output))));

                local_player
                    .playback_handler
                    .write()
                    .unwrap()
                    .replace(handler.clone());

                handler
            }
            #[cfg(feature = "upnp")]
            PlayerType::Upnp {
                source_to_music_api,
                device,
                service,
            } => {
                let upnp_player = moosicbox_upnp::player::UpnpPlayer::new(
                    source_to_music_api,
                    *device,
                    *service,
                    player_source,
                );

                let playback = upnp_player.playback.clone();

                let handler = PlaybackHandler::new(upnp_player.clone())
                    .with_playback(playback)
                    .with_output(Some(Arc::new(std::sync::Mutex::new(output))));

                upnp_player
                    .playback_handler
                    .write()
                    .unwrap()
                    .replace(handler.clone());

                handler
            }
        };

        let session = {
            self.current_sessions
                .read()
                .await
                .iter()
                .find(|x| x.session_id == session_id)
                .cloned()
        };

        let profile = { self.profile.read().await.clone() };

        if let (Some(profile), Some(session)) = (profile.clone(), session) {
            log::debug!("new_player: init_from_api_session session={session:?}");
            if let Err(e) = player.init_from_api_session(profile, session).await {
                log::error!("Failed to init player from api session: {e:?}");
            }
        } else {
            log::debug!("new_player: No session info available for player yet");
            self.pending_player_sessions
                .write()
                .await
                .insert(player.id, session_id);
        }

        player
            .update_playback(
                false,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                *self.playback_quality.read().await,
                None,
                Some(session_id),
                profile,
                Some(playback_target.into()),
                false,
                None,
            )
            .await?;

        Ok(player)
    }

    /// Sets the audio format playback is transcoded to, applies it to every
    /// active player, and remembers it for future application starts. A track
    /// that's playing restarts in the new format from where it is.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    /// * If updating playback quality on an active player fails
    pub async fn set_playback_quality(
        &self,
        playback_quality: PlaybackQuality,
    ) -> Result<(), AppStateError> {
        self.persist_playback_quality(&playback_quality).await?;
        self.playback_quality
            .write()
            .await
            .replace(playback_quality);

        let profile = self.profile.read().await.clone();
        let mut players = self.active_players.write().await;

        // A playing track switches to the new quality where it is
        for x in players.iter_mut() {
            x.player
                .update_playback(
                    true,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(playback_quality),
                    None,
                    Some(x.session_id),
                    profile.clone(),
                    Some(x.playback_target.clone().into()),
                    false,
                    None,
                )
                .await?;
        }

        drop(players);

        Ok(())
    }

    /// Gets all active players for a specific session and optional playback target.
    ///
    /// Returns players whose session matches `session_id`, optionally filtered by
    /// `playback_target` if provided. Used to get the players that should receive
    /// playback updates.
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    #[must_use]
    pub async fn get_players(
        &self,
        session_id: u64,
        playback_target: Option<&ApiPlaybackTarget>,
    ) -> Vec<PlaybackHandler> {
        let mut playback_handlers = vec![];
        let active_players = self.active_players.read().await.clone();

        for player in active_players {
            let target = &player.playback_target;
            moosicbox_logging::debug_or_trace!(
                ("get_players: Checking if player is in session: target={target:?} session_id={session_id} player_zone_id={playback_target:?}"),
                ("get_players: Checking if player is in session: target={target:?} session_id={session_id} player_zone_id={playback_target:?} player={player:?}")
            );
            let same_session = player.player.playback
                .read()
                .unwrap()
                .as_ref()
                .is_some_and(|p| {
                    moosicbox_logging::debug_or_trace!(
                        (
                            "get_players: player playback.session_id={} target session_id={session_id}",
                            p.session_id
                        ),
                        (
                            "get_players: player playback.session_id={} target session_id={session_id} player={player:?}",
                            p.session_id
                        )
                    );
                    log::trace!(
                        "get_players: player playback.session_id={} target session_id={session_id} player={player:?}",
                        p.session_id
                    );
                    p.session_id == session_id
                });
            if !same_session {
                continue;
            }
            moosicbox_logging::debug_or_trace!(
                ("get_players: Checking if player is in zone: target={target:?} session_id={session_id} player_zone_id={playback_target:?}"),
                ("get_players: Checking if player is in zone: target={target:?} session_id={session_id} player_zone_id={playback_target:?} player={player:?}")
            );
            if playback_target.is_some_and(|x| x != target) {
                continue;
            }

            playback_handlers.push(player.player);
        }
        playback_handlers
    }

    /// Has all active players use the current connection.
    ///
    /// This is useful when connection parameters or authentication credentials have
    /// changed. A player that can stream from elsewhere without a break goes on, along
    /// with what it plays. The others are replaced by new ones with their playback state.
    ///
    /// # Errors
    ///
    /// * If there is a `PlayerError`
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    pub async fn reinit_players(&self) -> Result<(), AppStateError> {
        let mut players_map = self.active_players.write().await;
        if players_map.is_empty() {
            return Ok(());
        }
        let source = self.player_source().await?;
        let ids = {
            players_map
                .iter()
                .map(|x| {
                    (
                        x.playback_target.clone(),
                        x.session_id,
                        x.player.clone(),
                        x.player_type.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };

        for (i, (playback_target, session_id, player, ptype)) in ids.into_iter().enumerate() {
            if player.change_source(&source) {
                log::debug!("reinit_players: player={} goes on", player.id);
                continue;
            }
            let output = player.output.as_ref().unwrap().lock().unwrap().clone();
            log::debug!(
                "reinit_players: playback_target={playback_target:?} session_id={session_id} output={output:?}"
            );
            let mut created_player = self
                .new_player(session_id, playback_target.clone(), output, ptype.clone())
                .await?;

            let playback = player.playback.read().unwrap().clone();

            if let Some(playback) = playback {
                created_player
                    .update_playback(
                        false,
                        None,
                        None,
                        Some(playback.playing),
                        Some(playback.position),
                        Some(playback.progress),
                        Some(playback.volume.load(std::sync::atomic::Ordering::SeqCst)),
                        Some(playback.items.clone()),
                        Some(playback.quality),
                        Some(playback.media_quality),
                        Some(playback.session_id),
                        Some(playback.profile),
                        Some(playback_target.clone().into()),
                        false,
                        None,
                    )
                    .await?;
            }

            players_map[i] = PlaybackTargetSessionPlayer {
                playback_target,
                session_id,
                player: created_player,
                player_type: ptype,
            };
        }
        drop(players_map);

        Ok(())
    }

    /// Sets the active players for a specific audio zone.
    ///
    /// Creates or updates player instances for the given audio zone, associating them
    /// with the specified session. Existing players for the zone are reused if they
    /// match the session and output configuration.
    ///
    /// # Errors
    ///
    /// * If a new player fails to be created
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    pub async fn set_audio_zone_active_players(
        &self,
        session_id: u64,
        audio_zone_id: u64,
        players: Vec<(ApiPlayer, PlayerType, AudioOutputInfo)>,
    ) -> Result<(), AppStateError> {
        log::debug!(
            "set_audio_zone_active_players: session_id={session_id} audio_zone_id={audio_zone_id} {:?}",
            players.iter().map(|(x, _, _)| x).collect::<Vec<_>>()
        );

        let mut api_players_map = self.audio_zone_active_api_players.write().await;
        api_players_map.insert(audio_zone_id, players.clone());

        {
            let mut players_map = self.active_players.write().await;
            // It may have lost the rights to play since `players` was read
            let may_play = self.rights() >= DeviceRights::Player;
            for (player, ptype, output) in players.iter().filter(|_| may_play) {
                // Another session can be on the same zone, with a player of its own
                if let Some(existing) = players_map.iter().find(|x| match x.playback_target {
                    ApiPlaybackTarget::AudioZone { audio_zone_id: id } => {
                        id == audio_zone_id && x.session_id == session_id
                    }
                    ApiPlaybackTarget::ConnectionOutput { .. } => false,
                }) {
                    let different_session = {
                        existing
                            .player
                            .playback
                            .read()
                            .unwrap()
                            .as_ref()
                            .is_none_or(|p| p.session_id != session_id)
                    };

                    let same_output =
                        existing.player.output.as_ref().is_some_and(|output| {
                            output.lock().unwrap().id == player.audio_output_id
                        });

                    if !different_session && same_output {
                        log::debug!(
                            "Skipping existing player for audio_zone_id={audio_zone_id} audio_output_id={}",
                            player.audio_output_id
                        );
                        continue;
                    }
                }

                let playback_target = ApiPlaybackTarget::AudioZone { audio_zone_id };
                let player = self
                    .new_player(
                        session_id,
                        playback_target.clone(),
                        output.clone(),
                        ptype.clone(),
                    )
                    .await?;
                log::debug!(
                    "set_audio_zone_active_players: audio_zone_id={audio_zone_id} session_id={session_id:?}"
                );
                let playback_target_session_player = PlaybackTargetSessionPlayer {
                    playback_target,
                    session_id,
                    player,
                    player_type: ptype.clone(),
                };
                if let Some((i, _)) =
                    players_map
                        .iter()
                        .enumerate()
                        .find(|(_, x)| match x.playback_target {
                            ApiPlaybackTarget::AudioZone { audio_zone_id: id } => {
                                id == audio_zone_id && x.session_id == session_id
                            }
                            ApiPlaybackTarget::ConnectionOutput { .. } => false,
                        })
                {
                    players_map[i] = playback_target_session_player;
                } else {
                    players_map.push(playback_target_session_player);
                }
            }
        }

        drop(api_players_map);

        Ok(())
    }

    /// Updates all audio zones with their current players.
    ///
    /// Iterates through all known audio zones and creates/updates players for each zone
    /// based on the zone's configured players. This syncs the active players list with
    /// the current audio zone configuration.
    ///
    /// # Errors
    ///
    /// * If `set_audio_zone_active_players` fails
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    pub async fn update_audio_zones(&self) -> Result<(), AppStateError> {
        let audio_zones = self.current_audio_zones.read().await.clone();
        let players = self.current_players.read().await.clone();
        let sessions = self.session_ids().await;

        log::debug!(
            "\
            Updating audio zones\n\t\
            audio_zones={audio_zones:?}\n\t\
            players={:?}\n\t\
            ",
            players.iter().map(|(x, _, _)| x).collect::<Vec<_>>()
        );

        for audio_zone in &audio_zones {
            // It's deleted, or comes with the sessions, which update the zones
            // again
            if !sessions.contains(&audio_zone.session_id) {
                continue;
            }
            let players = audio_zone
                .players
                .clone()
                .into_iter()
                .filter_map(|x| {
                    players
                        .iter()
                        .find(|(p, _, _)| p.player_id == x.player_id)
                        .map(|(_, ptype, output)| (x, ptype.clone(), output.clone()))
                })
                .collect::<Vec<_>>();

            if !players.is_empty() {
                self.set_audio_zone_active_players(audio_zone.session_id, audio_zone.id, players)
                    .await?;
            }
        }

        Ok(())
    }

    /// Initializes `UPnP`/DLNA players by scanning for network devices.
    ///
    /// Scans the network for `UPnP` devices with AV Transport services, registers
    /// them as players with the server, and adds them to the current players list.
    ///
    /// # Errors
    ///
    /// * If the `UpnpDeviceScanner` fails
    /// * If the `UpnpAvTransportService` fails to convert into an `AudioOutput`
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    #[cfg(feature = "upnp")]
    #[allow(clippy::too_many_lines)]
    pub async fn init_upnp_players(&self) -> Result<(), AppStateError> {
        use moosicbox_session::models::RegisterPlayer;

        // Again: some may have been switched on, or moved, since the last connection
        switchy_upnp::rescan_devices()
            .await
            .map_err(InitUpnpError::UpnpDeviceScanner)?;

        let services = {
            let mut av_transport_services = self.upnp_av_transport_services.write().await;
            av_transport_services.clear();

            for device in switchy_upnp::devices().await {
                let service_id = "urn:upnp-org:serviceId:AVTransport";
                if let Ok((device, service)) =
                    switchy_upnp::get_device_and_service(&device.udn, service_id)
                {
                    av_transport_services
                        .push(moosicbox_upnp::player::UpnpAvTransportService { device, service });
                }
            }

            av_transport_services.clone()
        };

        let mut outputs = Vec::with_capacity(services.len());

        let url_string = { self.api_url.read().await.clone() };
        let url = url_string.as_deref();

        let Some(url) = url else {
            return Ok(());
        };

        let Some(profile) = self.profile.read().await.clone() else {
            return Ok(());
        };

        for service in services {
            let player_type = PlayerType::Upnp {
                source_to_music_api: Arc::new(Box::new(SourceToRemoteLibrary {
                    host: url.to_owned(),
                    profile: profile.clone(),
                })),
                device: Box::new(service.device.clone()),
                service: Box::new(service.service.clone()),
            };
            let output = AudioOutputInfo::from(service);

            outputs.push((output, player_type));
        }

        if outputs.is_empty() {
            log::debug!("No players to register");
            return Ok(());
        }

        let register_players_payload = outputs
            .iter()
            .map(|(x, _)| RegisterPlayer {
                audio_output_id: x.id.clone(),
                name: x.name.clone(),
            })
            .collect::<Vec<_>>();

        let api_players = self.register_players(&register_players_payload).await?;

        log::debug!("init_upnp_players: players={api_players:?}");

        let api_players = api_players
            .into_iter()
            .filter_map(|p| {
                if let Some((output, ptype)) = outputs
                    .iter()
                    .find(|(output, _ptype)| output.id == p.audio_output_id)
                {
                    Some((p, ptype.clone(), output.clone()))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();

        self.add_players_to_current_players(api_players).await;

        let ids = {
            self.current_sessions
                .read()
                .await
                .iter()
                .map(|x| x.session_id)
                .collect::<Vec<_>>()
        };

        self.update_connection_outputs(&ids).await?;

        Ok(())
    }

    /// Registers audio players with the `MoosicBox` server.
    ///
    /// Sends player information to the server to register them under the current
    /// connection. With a connection name, the connection is registered along
    /// with them, creating it if the server doesn't have it yet.
    ///
    /// # Errors
    ///
    /// * If the request is missing a `MoosicBox` profile
    /// * If the `RegisterPlayer` `players` fail to serialize
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    /// * If the server responds with an unexpected payload shape while deserializing
    pub async fn register_players(
        &self,
        players: &[RegisterPlayer],
    ) -> Result<Vec<ApiPlayer>, AppStateError> {
        let connection_id = self.connection_id.read().await.clone().unwrap();

        // Registering the connection with its players is an upsert, so it
        // works whether or not the server knows this connection yet
        let connection_name = self.connection_name.read().await.clone();
        if let Some(name) = connection_name {
            let response = self
                .api_proxy_post(
                    "session/register-connection".to_string(),
                    Some(
                        serde_json::to_value(RegisterConnection {
                            connection_id,
                            name,
                            players: players.to_vec(),
                        })
                        .map_err(RegisterPlayersError::Serde)?,
                    ),
                    None,
                )
                .await?;
            let connection: ApiConnection = serde_json::from_value(response).unwrap();
            return Ok(connection.players);
        }

        let url = format!("session/register-players?connectionId={connection_id}");
        let body = Some(serde_json::to_value(players).map_err(RegisterPlayersError::Serde)?);
        let response = self.api_proxy_post(url, body, None).await?;

        Ok(serde_json::from_value(response).unwrap())
    }

    /// Makes a GET request to the `MoosicBox` API.
    ///
    /// Proxies a GET request to the configured API server, automatically adding
    /// authentication headers and profile information.
    ///
    /// # Errors
    ///
    /// * If the `api_url` is not set in the state
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    /// * If the headers object is not a valid JSON object
    pub async fn api_proxy_get(
        &self,
        url: String,
        headers: Option<BTreeMap<String, String>>,
    ) -> Result<serde_json::Value, AppStateError> {
        self.api_proxy("get", url, None, headers).await
    }

    /// Makes a POST request to the `MoosicBox` API.
    ///
    /// Proxies a POST request to the configured API server, automatically adding
    /// authentication headers and profile information.
    ///
    /// # Errors
    ///
    /// * If the `api_url` is not set in the state
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    /// * If the headers object is not a valid JSON object
    pub async fn api_proxy_post(
        &self,
        url: String,
        body: Option<serde_json::Value>,
        headers: Option<BTreeMap<String, String>>,
    ) -> Result<serde_json::Value, AppStateError> {
        self.api_proxy("post", url, body, headers).await
    }

    /// Makes an HTTP request to the `MoosicBox` API with the specified method.
    ///
    /// Core method for making authenticated API requests. Adds required headers
    /// (profile, authorization, content-type) and client parameters automatically.
    ///
    /// # Errors
    ///
    /// * If the `api_url` is not set in the state
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    /// * If the headers object is not a valid JSON object
    pub async fn api_proxy(
        &self,
        method: &str,
        url: String,
        body: Option<serde_json::Value>,
        headers: Option<BTreeMap<String, String>>,
    ) -> Result<serde_json::Value, AppStateError> {
        let builder = self.api_proxy_request(method, url, body, headers).await?;
        Ok(self.send_request_builder(builder).await?)
    }

    /// Makes a GET request to the `MoosicBox` API and returns the response as soon as
    /// its status is in, so its body can be read as it arrives (with
    /// `bytes_stream`) instead of all at once.
    ///
    /// # Errors
    ///
    /// * If the `api_url` is not set in the state
    /// * If the request fails
    /// * If the server responds with a failure status
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    pub async fn api_proxy_get_response(
        &self,
        url: String,
        headers: Option<BTreeMap<String, String>>,
    ) -> Result<switchy_http::Response, AppStateError> {
        let builder = self.api_proxy_request("get", url, None, headers).await?;
        let response = builder.send().await.map_err(ProxyRequestError::from)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.map_err(ProxyRequestError::from)?;
        Err(ProxyRequestError::FailureResponse {
            status: status.into(),
            text,
        }
        .into())
    }

    /// Builds an authenticated request to the `MoosicBox` API (see
    /// [`Self::api_proxy`]).
    async fn api_proxy_request(
        &self,
        method: &str,
        url: String,
        body: Option<serde_json::Value>,
        headers: Option<BTreeMap<String, String>>,
    ) -> Result<RequestBuilder, AppStateError> {
        let mut headers = headers.unwrap_or_default();

        if !headers.contains_key("moosicbox-profile") {
            let profile = { self.profile.read().await.clone() };
            let Some(profile) = profile else {
                return Err(RegisterPlayersError::MissingProfile.into());
            };
            headers.insert("moosicbox-profile".to_string(), profile);
        }
        if matches!(method, "post" | "put") && !headers.contains_key("content-type") {
            headers.insert("content-type".to_string(), "application/json".to_string());
        }

        let api_token = self.api_token.read().await;
        if let Some(api_token) = api_token.as_ref() {
            headers.insert("Authorization".to_string(), format!("bearer {api_token}"));
        }
        drop(api_token);

        let client_id = self
            .client_id
            .read()
            .await
            .clone()
            .filter(|x| !x.is_empty())
            .map_or_default(|x| {
                format!("{}clientId={x}", if url.contains('?') { '&' } else { '?' })
            });

        let url = format!(
            "{}/{url}{client_id}",
            self.api_url
                .read()
                .await
                .clone()
                .ok_or_else(|| AppStateError::unknown(format!("API_URL not set ({url})")))?
        );
        log::info!("Posting url from proxy: {url}");

        let mut builder = match method {
            "get" => PROXY_CLIENT.get(&url),
            "post" => PROXY_CLIENT.post(&url),
            _ => return Err(AppStateError::unknown(format!("Invalid method '{method}'"))),
        };

        for header in headers {
            builder = builder.header(&header.0, &header.1);
        }

        if let Some(body) = body {
            builder = builder.json(&body);
        }

        Ok(builder)
    }

    /// Sends an HTTP request and parses the JSON response.
    ///
    /// Executes the request configured in the builder, validates the response status,
    /// and deserializes the response body as JSON.
    ///
    /// # Errors
    ///
    /// * If failed to parse the JSON response
    /// * If the HTTP request fails
    pub async fn send_request_builder(
        &self,
        builder: RequestBuilder,
    ) -> Result<serde_json::Value, ProxyRequestError> {
        log::debug!("send_request_builder: Sending request");
        let resp = builder.send().await?;
        log::debug!("send_request_builder: status_code={}", resp.status());
        let status = resp.status();
        let success = status.is_success();
        let text = resp.text().await?;
        if success {
            Ok(serde_json::from_str(&text)?)
        } else {
            log::error!(
                "API request failed: status={status} response_body_bytes={}",
                text.len()
            );
            Err(ProxyRequestError::FailureResponse {
                status: status.into(),
                text,
            })
        }
    }

    /// Adds new players to the current players list.
    ///
    /// Only players not already in the list (by player ID) will be added.
    /// This prevents duplicate player entries.
    pub async fn add_players_to_current_players(&self, players: Vec<ApiPlayersMap>) {
        let mut existing_players = self.current_players.write().await;
        // It may have lost the rights to play while they were registered
        if self.rights() < DeviceRights::Player {
            return;
        }

        let new_players = players
            .into_iter()
            .filter(|(p, _, _)| {
                !existing_players
                    .iter()
                    .any(|(existing, _, _)| existing.player_id == p.player_id)
            })
            .collect::<Vec<_>>();

        log::debug!(
            "add_players_to_current_players: Adding new_players={:?}",
            new_players.iter().map(|(x, _, _)| x).collect::<Vec<_>>()
        );

        existing_players.extend(new_players);
    }

    /// Creates players for all connection outputs across specified sessions.
    ///
    /// Iterates through all available audio outputs (both local and `UPnP`) and creates
    /// players for each output/session combination. This allows individual outputs on
    /// this connection to be controlled independently.
    ///
    /// # Errors
    ///
    /// * If any `UpnpAvTransportService`s fail to convert to `AudioOutputInfo`s
    /// * If there is a `PlayerError`
    pub async fn update_connection_outputs(
        &self,
        session_ids: &[u64],
    ) -> Result<(), AppStateError> {
        let Some(current_connection_id) = ({ self.connection_id.read().await.clone() }) else {
            return Ok(());
        };

        let local_outputs = moosicbox_audio_output::outputs().await;
        #[cfg(feature = "upnp")]
        let upnp_outputs = self
            .upnp_av_transport_services
            .read()
            .await
            .iter()
            .cloned()
            .map(AudioOutputInfo::from)
            .collect::<Vec<_>>();

        #[cfg(not(feature = "upnp"))]
        let upnp_outputs = vec![];

        let outputs = [local_outputs, upnp_outputs].concat();

        for output in outputs {
            let playback_target = ApiPlaybackTarget::ConnectionOutput {
                connection_id: current_connection_id.clone(),
                output_id: output.id.clone(),
            };
            let output_id = &output.id;
            log::debug!(
                "update_connection_outputs: ApiPlaybackTarget::ConnectionOutput current_connection_id={current_connection_id} output_id={output_id}"
            );

            let binding = self.current_players.read().await;
            let current_players: &[(ApiPlayer, PlayerType, AudioOutputInfo)] = binding.as_ref();

            if let Some((_player, ptype, output)) = current_players.iter().find(|(x, _, _)| {
                log::trace!(
                    "update_connection_outputs: ApiPlaybackTarget::ConnectionOutput checking '{}' == '{output_id}'",
                    x.audio_output_id
                );
                &x.audio_output_id == output_id
            }) {
                for session_id in session_ids {
                    let session_id = *session_id;
                    log::debug!("update_connection_outputs: ApiPlaybackTarget::ConnectionOutput creating player for output_id={output_id} session_id={session_id} playback_target={playback_target:?}");

                    let player = self.new_player(
                        session_id,
                        playback_target.clone(),
                        output.clone(),
                        ptype.clone(),
                    )
                    .await?;

                    moosicbox_logging::debug_or_trace!(
                        ("update_connection_outputs: ApiPlaybackTarget::ConnectionOutput created new player={}", player.id),
                        ("update_connection_outputs: ApiPlaybackTarget::ConnectionOutput created new player={:?}", player)
                    );
                    let player = PlaybackTargetSessionPlayer {
                        playback_target: playback_target.clone(),
                        session_id,
                        player,
                        player_type: ptype.clone(),
                    };

                    let mut players = self.active_players.write().await;

                    if !players.iter().any(|x| x.session_id == session_id && x.playback_target == playback_target) {
                        players.push(player);
                    }
                }
            }

            drop(binding);
        }

        Ok(())
    }

    /// Scans for available audio outputs and registers them with the server.
    ///
    /// Discovers local audio outputs on the system, registers them as players with
    /// the `MoosicBox` server, and creates player instances for all sessions. This
    /// should be called when the connection is established or when outputs change.
    ///
    /// # Errors
    ///
    /// * If failed to scan outputs
    /// * If failed to update audio zones
    /// * If failed to update connection outputs
    pub async fn scan_outputs(&self) -> Result<(), AppStateError> {
        self.register_outputs(false).await
    }

    /// Like [`Self::scan_outputs`], but always scans again, picking up
    /// outputs that appeared or went away and setting changes.
    ///
    /// # Errors
    ///
    /// * If failed to scan outputs
    /// * If failed to update audio zones
    /// * If failed to update connection outputs
    pub async fn rescan_outputs(&self) -> Result<(), AppStateError> {
        self.register_outputs(true).await
    }

    async fn register_outputs(&self, rescan: bool) -> Result<(), AppStateError> {
        log::debug!("scan_outputs: attempting to scan outputs");
        {
            if self.api_url.as_ref().read().await.is_none()
                || self.connection_id.as_ref().read().await.is_none()
            {
                log::debug!("scan_outputs: missing API_URL or CONNECTION_ID, not scanning");
                return Ok(());
            }
        }

        if rescan || moosicbox_audio_output::outputs().await.is_empty() {
            moosicbox_audio_output::scan_outputs()
                .await
                .map_err(ScanOutputsError::AudioOutputScanner)?;
        }

        let outputs = moosicbox_audio_output::outputs().await;
        log::debug!("scan_outputs: scanned outputs={outputs:?}");

        let players = outputs
            .iter()
            .map(|x| RegisterPlayer {
                audio_output_id: x.id.clone(),
                name: x.name.clone(),
            })
            .collect::<Vec<_>>();

        if players.is_empty() {
            log::debug!("No players to register");
            return Ok(());
        }

        let players = self.register_players(&players).await?;

        log::debug!("scan_outputs: players={players:?}");

        let players = players
            .into_iter()
            .filter_map(|p| {
                outputs
                    .iter()
                    .find(|output| output.id == p.audio_output_id)
                    .map(|output| (p, PlayerType::Local, output.clone()))
            })
            .collect::<Vec<_>>();

        self.add_players_to_current_players(players).await;

        self.update_audio_zones().await?;
        let ids = {
            self.current_sessions
                .read()
                .await
                .iter()
                .map(|x| x.session_id)
                .collect::<Vec<_>>()
        };
        self.update_connection_outputs(&ids).await?;

        Ok(())
    }

    /// Gets the session playback state for a specific player.
    ///
    /// If the player's session differs from the update's session, this method
    /// will fetch the player's actual session data and merge it with the update.
    ///
    /// # Panics
    ///
    /// * If the `Playback` `RwLock` is poisoned
    #[must_use]
    pub async fn get_session_playback_for_player(
        &self,
        mut update: ApiUpdateSession,
        player: &PlaybackHandler,
    ) -> ApiUpdateSession {
        let session_id = {
            player
                .playback
                .read()
                .unwrap()
                .as_ref()
                .map(|x| x.session_id)
        };

        if let Some(session_id) = session_id
            && session_id != update.session_id
        {
            let session = {
                self.current_sessions
                    .read()
                    .await
                    .iter()
                    .find(|s| s.session_id == session_id)
                    .cloned()
            };

            if let Some(session) = session {
                update.session_id = session_id;

                if update.position.is_none() {
                    update.position = session.position;
                }
                if update.seek.is_none() {
                    update.seek = session.seek;
                }
                if update.playlist.is_none() {
                    update.playlist = Some(ApiUpdateSessionPlaylist {
                        session_playlist_id: session.playlist.session_playlist_id,
                        items: session.playlist.items,
                    });
                }
            }
        }

        update
    }

    /// Updates application state with the provided parameters.
    ///
    /// Applies the state update to the application, persisting changes and triggering
    /// reconnection if connection details changed. Notifies all registered before/after
    /// state change listeners.
    ///
    /// # Errors
    ///
    /// * If updating connection state fails after connection fields change
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use moosicbox_app_state::{AppState, UpdateAppState};
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let state = AppState::new();
    /// state
    ///     .set_state(UpdateAppState {
    ///         api_url: Some(Some("https://api.moosicbox.test".to_string())),
    ///         profile: Some(Some("default".to_string())),
    ///         ..Default::default()
    ///     })
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    #[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
    pub async fn set_state(&self, state: UpdateAppState) -> Result<(), AppStateError> {
        log::debug!("set_state: state={state:?}");

        for listener in &self.on_before_set_state_listeners {
            listener(&state).await;
        }

        let resource_publication = self.resource_publication.lock().await;
        let publication_was_incomplete =
            self.resource_publication_incomplete.load(Ordering::SeqCst);
        let complete_resource_publication = state.connection_id.is_some()
            && state.api_url.is_some()
            && state.profile.is_some()
            && state.api_token.is_some()
            && state.client_id.is_some()
            && state.signature_token.is_some();
        let changes_resource_context = state.connection_id.is_some()
            || state.api_url.is_some()
            || state.profile.is_some()
            || state.api_token.is_some()
            || state.client_id.is_some()
            || state.signature_token.is_some();
        if changes_resource_context {
            self.resource_publication_incomplete
                .store(true, Ordering::SeqCst);
            self.resource_epoch.fetch_add(1, Ordering::SeqCst);
        }
        let mut updated_connection_details = false;

        if let Some(state_connection_id) = &state.connection_id {
            let mut connection_id = self.connection_id.write().await;
            let is_empty = state_connection_id.as_ref().is_some_and(String::is_empty);

            if connection_id.as_ref() == state_connection_id.as_ref()
                || is_empty && connection_id.is_none()
            {
                log::debug!("set_state: no update to CONNECTION_ID");
            } else if is_empty {
                log::debug!("set_state: empty CONNECTION_ID, removing value");
                connection_id.take();
                drop(connection_id);
                updated_connection_details = true;
            } else {
                log::debug!(
                    "set_state: updating CONNECTION_ID from '{:?}' -> '{:?}'",
                    connection_id.as_ref(),
                    state_connection_id
                );
                (*connection_id).clone_from(state_connection_id);
                drop(connection_id);
                updated_connection_details = true;
            }
        }

        if let Some(state_connection_name) = &state.connection_name {
            let mut connection_name = self.connection_name.write().await;
            let is_empty = state_connection_name.as_ref().is_some_and(String::is_empty);

            if connection_name.as_ref() == state_connection_name.as_ref()
                || is_empty && connection_name.is_none()
            {
                log::debug!("set_state: no update to CONNECTION_NAME");
            } else if is_empty {
                log::debug!("set_state: empty CONNECTION_NAME, removing value");
                connection_name.take();
                drop(connection_name);
                updated_connection_details = true;
            } else {
                log::debug!(
                    "set_state: updating CONNECTION_NAME from '{:?}' -> '{:?}'",
                    connection_name.as_ref(),
                    state_connection_name
                );
                (*connection_name).clone_from(state_connection_name);
                drop(connection_name);
                updated_connection_details = true;
            }
        }

        if let Some(state_client_id) = &state.client_id {
            let mut client_id = self.client_id.write().await;
            let is_empty = state_client_id.as_ref().is_some_and(String::is_empty);

            if client_id.as_ref() == state_client_id.as_ref() || is_empty && client_id.is_none() {
                log::debug!("set_state: no update to CLIENT_ID");
            } else if is_empty {
                log::debug!("set_state: empty CLIENT_ID, removing value");
                client_id.take();
                drop(client_id);
                updated_connection_details = true;
            } else {
                log::debug!(
                    "set_state: updating CLIENT_ID from '{:?}' -> '{:?}'",
                    client_id.as_ref(),
                    state_client_id
                );
                (*client_id).clone_from(state_client_id);
                drop(client_id);
                updated_connection_details = true;
            }
        }

        if let Some(state_signature_token) = &state.signature_token {
            let mut signature_token = self.signature_token.write().await;
            let is_empty = state_signature_token.as_ref().is_some_and(String::is_empty);

            if signature_token.as_ref() == state_signature_token.as_ref()
                || is_empty && signature_token.is_none()
            {
                log::debug!("set_state: no update to SIGNATURE_TOKEN");
            } else if is_empty {
                log::debug!("set_state: empty SIGNATURE_TOKEN, removing value");
                signature_token.take();
                drop(signature_token);
                updated_connection_details = true;
            } else {
                log::debug!("set_state: updating SIGNATURE_TOKEN");
                (*signature_token).clone_from(state_signature_token);
                drop(signature_token);
                updated_connection_details = true;
            }
        }

        if let Some(state_api_token) = &state.api_token {
            let mut api_token = self.api_token.write().await;
            let is_empty = state_api_token.as_ref().is_some_and(String::is_empty);

            if api_token.as_ref() == state_api_token.as_ref() || is_empty && api_token.is_none() {
                log::debug!("set_state: no update to API_TOKEN");
            } else if is_empty {
                log::debug!("set_state: empty API_TOKEN, removing value");
                api_token.take();
                drop(api_token);
                updated_connection_details = true;
            } else {
                log::debug!(
                    "set_state: updating API_TOKEN from '{:?}' -> '{:?}'",
                    api_token.as_ref(),
                    state_api_token
                );
                (*api_token).clone_from(state_api_token);
                drop(api_token);
                updated_connection_details = true;
            }
        }

        if let Some(state_api_url) = &state.api_url {
            let mut api_url = self.api_url.write().await;
            let is_empty = state_api_url.as_ref().is_some_and(String::is_empty);

            if api_url.as_ref() == state_api_url.as_ref() || is_empty && api_url.is_none() {
                log::debug!("set_state: no update to API_URL");
            } else if is_empty {
                log::debug!("set_state: empty API_URL, removing value");
                api_url.take();
                drop(api_url);
                updated_connection_details = true;
            } else {
                log::debug!(
                    "set_state: updating API_URL from '{:?}' -> '{:?}'",
                    api_url.as_ref(),
                    state_api_url
                );
                (*api_url).clone_from(state_api_url);
                drop(api_url);
                updated_connection_details = true;
            }
        }

        if let Some(state_profile) = &state.profile {
            let mut profile = self.profile.write().await;
            let is_empty = state_profile.as_ref().is_some_and(String::is_empty);

            if profile.as_ref() == state_profile.as_ref() || is_empty && profile.is_none() {
                log::debug!("set_state: no update to PROFILE");
            } else if is_empty {
                log::debug!("set_state: empty PROFILE, removing value");
                profile.take();
                drop(profile);
                updated_connection_details = true;
            } else {
                log::debug!(
                    "set_state: updating PROFILE from '{:?}' -> '{:?}'",
                    profile.as_ref(),
                    state_profile
                );
                (*profile).clone_from(state_profile);
                drop(profile);
                updated_connection_details = true;
            }
        }

        if changes_resource_context {
            self.resource_publication_incomplete.store(
                publication_was_incomplete && !complete_resource_publication,
                Ordering::SeqCst,
            );
            self.resource_epoch.fetch_add(1, Ordering::SeqCst);
        }
        drop(resource_publication);

        if let Some(state_playback_target) = &state.playback_target {
            (*self.current_playback_target.write().await).clone_from(state_playback_target);
        }

        if let Some(state_current_session_id) = state.current_session_id {
            *self.current_session_id.write().await = state_current_session_id;
        }

        if state.current_session_id.is_some_and(|x| x.is_some()) {
            self.update_playlist().await;
        }

        if updated_connection_details {
            self.update_connection_state().await?;
        }

        for listener in &self.on_after_set_state_listeners {
            listener(&state).await;
        }

        Ok(())
    }

    /// Re-establishes the connection to the `MoosicBox` server.
    ///
    /// Closes existing `WebSocket` connections, reinitializes all players, scans for
    /// outputs, starts `UPnP` discovery in the background if enabled, and establishes a
    /// new `WebSocket` connection. Called after connection details (URL, auth tokens)
    /// change.
    ///
    /// # Errors
    ///
    /// * If any of the connection state fails to update
    pub async fn update_connection_state(&self) -> Result<(), AppStateError> {
        let has_connection_id = { self.connection_id.read().await.is_some() };
        log::debug!("update_connection_state: has_connection_id={has_connection_id}");

        if has_connection_id {
            let generation = self.connection_generation();
            let state = self.clone();
            let task = switchy_async::runtime::Handle::current().spawn_with_name(
                "set_state: initialize connection dependencies",
                async move { state.initialize_connection_dependencies(generation).await },
            );
            self.connection_task_handles.write().await.push(task);
        }

        self.close_ws_connection().await?;

        let ws = switchy_async::runtime::Handle::current().spawn_with_name(
            "set_state: init_ws_connection",
            {
                let generation = self.connection_generation();
                let state = self.clone();
                async move {
                    // The server turns away a WebSocket for a profile it
                    // doesn't have, so check for it first and ask for one
                    if let Some(status) = state.missing_profile().await {
                        log::warn!("Server doesn't have the connection's profile: {status:?}");
                        if state.is_active_connection_generation(generation) {
                            state.set_connection_status(status).await;
                        }
                        return Ok(());
                    }

                    // The WebSocket connections there were when the sign-in
                    // was last refreshed for being turned away. Turned away
                    // again without connecting since, the fresh token didn't
                    // help
                    let mut refreshed_at_connects = None;
                    loop {
                        if !state.is_active_connection_generation(generation) {
                            log::debug!("Ignoring stale connection generation {generation}");
                            break;
                        }
                        log::debug!("Attempting to init_ws_connection...");
                        match state.start_ws_connection().await {
                            Ok(()) => {
                                log::debug!("ws connection closed");
                                break;
                            }
                            Err(e) => {
                                if matches!(
                                    e,
                                    AppStateError::ConnectWs(ConnectWsError::Unauthorized)
                                ) {
                                    // An expired access token: refresh it
                                    // and try again
                                    let connects = state.ws_connects.load(Ordering::SeqCst);
                                    if refreshed_at_connects != Some(connects)
                                        && state.client_id.read().await.is_none()
                                        && let Some(api_url) = state.api_url.read().await.clone()
                                        && let Ok(Some(_)) =
                                            state.refresh_device_credentials(&api_url).await
                                    {
                                        refreshed_at_connects = Some(connects);
                                        continue;
                                    }

                                    if state.client_id.read().await.is_some()
                                        && state.signature_token.read().await.is_none()
                                    {
                                        state.fetch_signature_token().await?;
                                        continue;
                                    }

                                    log::warn!("WebSocket authentication required");
                                    if state.is_active_connection_generation(generation) {
                                        state
                                            .set_connection_status(
                                                ConnectionStatus::AuthenticationRequired,
                                            )
                                            .await;
                                    }
                                    return Err(e);
                                }

                                log::error!("WebSocket connection reached terminal failure: {e}");
                                if state.is_active_connection_generation(generation) {
                                    state
                                        .set_connection_status(ConnectionStatus::Failed {
                                            message: e.to_string(),
                                        })
                                        .await;
                                }

                                return Err(e);
                            }
                        }
                    }

                    Ok::<_, AppStateError>(())
                }
            },
        );

        self.ws_join_handle.write().await.replace(ws);

        Ok(())
    }

    /// Gets the app ready to play through the active connection.
    ///
    /// Rebuilds existing players and registers this device's outputs while
    /// the server's audio zones load, then returns. `UPnP` discovery waits on
    /// a fixed network timeout, so it runs in the background (once per
    /// connection generation) and adds its players when it finishes.
    pub(crate) async fn initialize_connection_dependencies(
        &self,
        generation: u64,
    ) -> Result<(), AppStateError> {
        if !self.is_active_connection_generation(generation) {
            return Ok(());
        }
        let started = switchy_time::instant_now();

        self.refresh_rights().await;
        // Without the rights to play, there's nothing to offer outputs for
        let may_play = self.rights() >= DeviceRights::Player;

        #[cfg(feature = "upnp")]
        if may_play {
            self.start_upnp_discovery(generation).await;
        }

        let local_players = async {
            if !may_play {
                return;
            }
            log::debug!("Attempting to reinit_players...");
            if let Err(e) = self.reinit_players().await {
                log::debug!("initialize_connection_dependencies: reinit_players failed: {e:?}");
            }
            if !self.is_active_connection_generation(generation) {
                return;
            }
            log::debug!("Attempting to scan_outputs...");
            if let Err(e) = self.scan_outputs().await {
                log::debug!("initialize_connection_dependencies: scan_outputs failed: {e:?}");
            }
        };
        let audio_zones = async {
            log::debug!("Attempting to fetch_audio_zones...");
            self.fetch_audio_zones().await
        };
        let ((), audio_zones) = switchy_async::join!(local_players, audio_zones);

        log::debug!(
            "initialize_connection_dependencies: done in {}ms",
            started.elapsed().as_millis()
        );

        audio_zones
    }

    /// Discovers `UPnP` players in the background, unless discovery already
    /// started for `generation`. The task belongs to the generation, so
    /// switching connections cancels it.
    #[cfg(feature = "upnp")]
    async fn start_upnp_discovery(&self, generation: u64) {
        let marker = generation + 1;
        if self
            .upnp_discovery_generation
            .swap(marker, Ordering::SeqCst)
            == marker
        {
            return;
        }

        let state = self.clone();
        let task = switchy_async::runtime::Handle::current().spawn_with_name(
            "moosicbox_app_state: discover UPnP players",
            async move {
                let started = switchy_time::instant_now();
                log::debug!("Attempting to init_upnp_players...");
                if let Err(e) = state.init_upnp_players().await {
                    log::debug!("start_upnp_discovery: init_upnp_players failed: {e:?}");
                }
                log::debug!(
                    "start_upnp_discovery: done in {}ms",
                    started.elapsed().as_millis()
                );
                if !state.is_active_connection_generation(generation) {
                    return Ok(());
                }
                // Zones fetched before discovery finished couldn't use the
                // UPnP players they contain yet
                state.update_audio_zones().await
            },
        );
        self.connection_task_handles.write().await.push(task);
    }

    /// Checks that the server has the connection's profile.
    ///
    /// Returns [`ConnectionStatus::ProfileMissing`], with the profiles the
    /// server does have, when it doesn't. Returns `None` when it does, or when
    /// the server can't be asked: connecting then reports why.
    async fn missing_profile(&self) -> Option<ConnectionStatus> {
        #[derive(serde::Deserialize)]
        struct ApiProfile {
            name: String,
        }

        let profile = self.profile.read().await.clone()?;
        let profiles = match self
            .api_proxy_get("config/profiles".to_string(), None)
            .await
        {
            Ok(profiles) => profiles,
            Err(e) => {
                log::debug!("missing_profile: couldn't list the server's profiles: {e:?}");
                return None;
            }
        };
        let profiles: Vec<ApiProfile> = match serde_json::from_value(profiles) {
            Ok(profiles) => profiles,
            Err(e) => {
                log::debug!("missing_profile: unexpected profiles response: {e:?}");
                return None;
            }
        };
        let available: Vec<String> = profiles.into_iter().map(|x| x.name).collect();

        if available.contains(&profile) {
            None
        } else {
            Some(ConnectionStatus::ProfileMissing { profile, available })
        }
    }

    async fn fetch_signature_token(&self) -> Result<(), AppStateError> {
        if self.signature_token.read().await.is_none() {
            let resource_epoch = self.resource_context_epoch();
            let generation = self.connection_generation();
            let response = self
                .api_proxy_post("auth/signature-token".to_string(), None, None)
                .await?;
            let token = response
                .get("token")
                .ok_or_else(|| AppStateError::unknown("Missing token"))?
                .as_str()
                .ok_or_else(|| AppStateError::unknown("Invalid token"))?
                .to_string();
            let _publication = self.resource_publication.lock().await;
            if resource_epoch != self.resource_context_epoch()
                || generation != self.connection_generation()
                || self.resource_publication_incomplete.load(Ordering::SeqCst)
            {
                return Ok(());
            }
            self.resource_epoch.fetch_add(1, Ordering::SeqCst);
            let mut signature_token = self.signature_token.write().await;

            *signature_token = Some(token);
        }

        Ok(())
    }

    /// Fetches audio zones from the server and updates local state.
    ///
    /// Retrieves all audio zones with their current sessions from the server,
    /// updates the local audio zones list, and triggers a player update for each zone.
    ///
    /// # Errors
    ///
    /// * If the http proxy request fails
    /// * If the http response fails to deserialize
    /// * If the audio zones fail to update
    pub async fn fetch_audio_zones(&self) -> Result<(), AppStateError> {
        let response = self
            .api_proxy_get("audio-zone/with-session".to_string(), None)
            .await?;

        log::debug!("fetch_audio_zones: audio_zones={response}");

        let zones: Page<ApiAudioZoneWithSession> =
            serde_json::from_value(response).map_err(FetchAudioZonesError::Serde)?;

        *self.current_audio_zones.write().await = zones.into_items();

        self.update_audio_zones().await?;

        Ok(())
    }

    /// Returns the live tip-to-tail audio [`moosicbox_audio_pipeline_models::SignalPath`]
    /// for the currently active playback target (reading in-process from the bundled
    /// `LocalPlayer` when playing locally, or querying `GET /player/signal-path` on the
    /// connected server when playing on a remote server audio zone).
    pub async fn current_signal_path(
        &self,
        target_label: &str,
    ) -> moosicbox_audio_pipeline_models::SignalPath {
        let current_session = self.get_current_session().await;
        let current_target = self.current_playback_target.read().await.clone();
        let target = current_session
            .as_ref()
            .and_then(|s| s.playback_target.clone())
            .or(current_target);

        if let (Some(session), Some(target)) = (current_session.as_ref(), target.as_ref()) {
            let api_target: ApiPlaybackTarget = target.clone().into();
            let local = {
                let players = self.active_players.read().await;
                players
                    .iter()
                    .find(|p| p.session_id == session.session_id && p.playback_target == api_target)
                    .map(|p| p.player.clone())
            };
            if let Some(handler) = local {
                return handler.player.signal_path(target_label);
            }
        }

        // Playing on a remote server target: ask the server for its live signal path.
        if let Ok(value) = self
            .api_proxy_get("player/signal-path".to_string(), None)
            .await
            && let Ok(mut path) =
                serde_json::from_value::<moosicbox_audio_pipeline_models::SignalPath>(value)
        {
            if !target_label.is_empty() {
                path.playback_target = target_label.to_string();
            }
            return path;
        }

        // Fallback summary from session metadata when no live pipeline is reachable.
        let live = current_session.as_ref().is_some_and(|s| s.playing);
        let track_summary = current_session.as_ref().and_then(|s| {
            let pos = usize::from(s.position.unwrap_or(0));
            s.playlist.items.get(pos).map(|item| {
                use moosicbox_music_api::models::Playable as _;
                format!("{} — {}", item.title(), item.subtitle().unwrap_or_default())
            })
        });
        moosicbox_audio_pipeline_models::SignalPath {
            live,
            quality: if live {
                moosicbox_audio_pipeline_models::SignalQuality::Enhanced
            } else {
                moosicbox_audio_pipeline_models::SignalQuality::Idle
            },
            playback_target: target_label.to_string(),
            track_summary,
            format_summary: None,
            stages: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use super::*;
    use moosicbox_session::models::{ApiSession, ApiSessionPlaylist};

    #[switchy_async::test]
    async fn resource_snapshot_tracks_current_credentials_and_rejects_partial_publication() {
        let state = AppState::new();
        *state.connection_config.write().await =
            Some(ConnectionConfig::new("http://localhost:8080", "master", "one").unwrap());
        *state.connection_id.write().await = Some("one".into());
        *state.api_url.write().await = Some("http://localhost:8080".into());
        *state.profile.write().await = Some("other-profile".into());
        *state.api_token.write().await = Some("credential".into());
        *state.client_id.write().await = Some("client".into());
        *state.signature_token.write().await = Some("signature".into());
        let snapshot = state.connection_resource_snapshot().await.unwrap();
        assert_eq!(snapshot.profile(), "other-profile");
        assert_eq!(snapshot.api_token(), Some("credential"));
        assert_eq!(snapshot.client_id(), Some("client"));
        assert_eq!(snapshot.signature_token(), Some("signature"));
        state
            .resource_publication_incomplete
            .store(true, Ordering::SeqCst);
        assert!(state.connection_resource_snapshot().await.is_none());
        let epoch = state.resource_context_epoch();
        state
            .set_state(UpdateAppState {
                profile: Some(Some("other-profile".into())),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(state.resource_context_epoch() > epoch);
        assert!(state.connection_resource_snapshot().await.is_none());
        state
            .set_state(UpdateAppState {
                connection_id: Some(Some("one".into())),
                api_url: Some(Some("http://localhost:8080".into())),
                profile: Some(Some("other-profile".into())),
                api_token: Some(Some("credential".into())),
                client_id: Some(Some("client".into())),
                signature_token: Some(Some("signature".into())),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(state.connection_resource_snapshot().await.is_some());
        state
            .resource_publication_incomplete
            .store(false, Ordering::SeqCst);
        *state.api_url.write().await = Some("http://other.example".into());
        assert!(state.connection_resource_snapshot().await.is_none());
    }

    fn create_test_session(session_id: u64, name: &str) -> ApiSession {
        ApiSession {
            session_id,
            name: name.to_string(),
            active: true,
            playing: false,
            position: None,
            seek: None,
            volume: Some(0.5),
            playback_target: None,
            playlist: ApiSessionPlaylist {
                session_playlist_id: 1,
                items: vec![],
            },
            repeat: moosicbox_session::models::RepeatMode::Off,
            shuffle: moosicbox_session::models::Shuffle::Off,
            media_quality: moosicbox_music_api::models::MediaQualityRequest::default(),
            schedules: vec![],
            schedule_runs: vec![],
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn switching_servers_keeps_each_servers_session_and_playback_target() {
        let state = AppState::new().with_persistence_in_memory().await.unwrap();
        let server_a = ConnectionConfig::new("http://a.example", "master", "device").unwrap();
        let server_b = ConnectionConfig::new("http://b.example", "master", "device").unwrap();
        let zone = |audio_zone_id| Some(PlaybackTarget::AudioZone { audio_zone_id });

        state.enter_connection_scope(&server_a).await;
        *state.current_session_id.write().await = Some(5);
        state.set_playback_target(zone(1)).await.unwrap();
        *state.current_sessions.write().await = vec![create_test_session(5, "On A")];

        // Server A's session id and zone mean nothing on server B
        state.enter_connection_scope(&server_b).await;
        assert_eq!(*state.current_session_id.read().await, None);
        assert_eq!(*state.current_playback_target.read().await, None);
        assert!(state.current_sessions.read().await.is_empty());

        *state.current_session_id.write().await = Some(9);
        state.set_playback_target(zone(2)).await.unwrap();

        // Coming back to A picks up where it was left
        state.enter_connection_scope(&server_a).await;
        assert_eq!(*state.current_session_id.read().await, Some(5));
        assert_eq!(*state.current_playback_target.read().await, zone(1));

        // Reconnecting to the same server keeps the selection as it is,
        // however its URL ends
        let server_a_slash = ConnectionConfig::new("http://a.example/", "master", "other").unwrap();
        state.enter_connection_scope(&server_a_slash).await;
        assert_eq!(*state.current_session_id.read().await, Some(5));
        assert_eq!(*state.current_playback_target.read().await, zone(1));

        // A later run remembers each server's playback target
        let next_run = AppState::new();
        *next_run.persistence.write().await = state.persistence.read().await.clone();
        next_run.enter_connection_scope(&server_b).await;
        assert_eq!(*next_run.current_playback_target.read().await, zone(2));
        assert_eq!(*next_run.current_session_id.read().await, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn target_saved_before_per_server_targets_moves_to_the_first_server() {
        let state = AppState::new().with_persistence_in_memory().await.unwrap();
        let server_a = ConnectionConfig::new("http://a.example", "master", "device").unwrap();
        let server_b = ConnectionConfig::new("http://b.example", "master", "device").unwrap();
        let zone = Some(PlaybackTarget::AudioZone { audio_zone_id: 3 });

        // Saved by an earlier version, before any connection was active
        state.set_playback_target(zone.clone()).await.unwrap();
        state.init_persistence().await.unwrap();

        state.enter_connection_scope(&server_a).await;
        assert_eq!(*state.current_playback_target.read().await, zone);

        // The next start connects to B first: A's target stays with A
        let next_run = AppState::new();
        *next_run.persistence.write().await = state.persistence.read().await.clone();
        next_run.init_persistence().await.unwrap();
        next_run.enter_connection_scope(&server_b).await;
        assert_eq!(*next_run.current_playback_target.read().await, None);
        next_run.enter_connection_scope(&server_a).await;
        assert_eq!(*next_run.current_playback_target.read().await, zone);
    }

    /// A player that goes on when its source changes, as those of renderers do.
    #[derive(Debug, Default)]
    struct SourcePlayer {
        source: Arc<std::sync::Mutex<Option<PlayerSource>>>,
        stops: Arc<AtomicU64>,
        pauses: Arc<AtomicU64>,
    }

    #[async_trait::async_trait]
    impl moosicbox_player::Player for SourcePlayer {
        async fn trigger_play(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
            Ok(())
        }
        async fn trigger_stop(&self) -> Result<(), PlayerError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn trigger_seek(&self, _seek: f64) -> Result<(), PlayerError> {
            Ok(())
        }
        async fn trigger_pause(&self) -> Result<(), PlayerError> {
            self.pauses.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn trigger_resume(&self) -> Result<(), PlayerError> {
            Ok(())
        }
        fn player_status(&self) -> Result<moosicbox_player::ApiPlaybackStatus, PlayerError> {
            Ok(moosicbox_player::ApiPlaybackStatus {
                active_playbacks: None,
            })
        }
        fn get_source(&self) -> PlayerSource {
            PlayerSource::Local
        }
        fn change_source(&self, source: &PlayerSource) -> bool {
            self.source.lock().unwrap().replace(source.clone());
            true
        }
    }

    /// `player`, playing a session in an audio zone.
    async fn playing(player: SourcePlayer, session_id: u64) -> PlaybackTargetSessionPlayer {
        let mut player = PlaybackHandler::new(player);
        player
            .update_playback(
                false,
                None,
                None,
                Some(true),
                None,
                None,
                None,
                None,
                None,
                None,
                Some(session_id),
                Some("master".to_string()),
                None,
                false,
                None,
            )
            .await
            .unwrap();
        PlaybackTargetSessionPlayer {
            playback_target: ApiPlaybackTarget::AudioZone { audio_zone_id: 1 },
            session_id,
            player,
            player_type: PlayerType::Local,
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn a_deleted_session_stops_playing_here() {
        let state = AppState::new();
        *state.current_sessions.write().await =
            vec![create_test_session(1, "One"), create_test_session(2, "Two")];
        let mut stops = vec![];
        for session_id in [1, 2] {
            let player = SourcePlayer::default();
            stops.push(Arc::clone(&player.stops));
            let playing = playing(player, session_id).await;
            state.active_players.write().await.push(playing);
        }

        let sessions = moosicbox_ws::models::SessionsPayload {
            payload: vec![create_test_session(2, "Two")],
        };
        state
            .handle_ws_message(moosicbox_ws::models::OutboundPayload::Sessions(sessions))
            .await
            .unwrap();
        for _ in 0..200 {
            if stops[0].load(Ordering::SeqCst) > 0 {
                break;
            }
            switchy_async::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        assert_eq!(stops[0].load(Ordering::SeqCst), 1, "the deleted one");
        assert_eq!(stops[1].load(Ordering::SeqCst), 0, "the other");
        let players = state.active_players.read().await;
        let left = players.iter().map(|x| x.session_id).collect::<Vec<_>>();
        drop(players);
        assert_eq!(left, [2]);
    }

    #[test_log::test(switchy_async::test)]
    async fn a_reconnect_keeps_a_player_that_can_go_on() {
        let state = AppState::new();
        // Without players there's nothing to do, whatever is missing
        state.reinit_players().await.unwrap();

        let source = Arc::default();
        let player = SourcePlayer {
            source: Arc::clone(&source),
            ..SourcePlayer::default()
        };
        let (pauses, stops) = (Arc::clone(&player.pauses), Arc::clone(&player.stops));
        let playing = playing(player, 1).await;
        let id = playing.player.id;
        state.active_players.write().await.push(playing);
        state.reinit_players().await.unwrap_err();

        *state.profile.write().await = Some("master".to_string());
        *state.api_url.write().await = Some("http://server".to_string());
        *state.api_token.write().await = Some("new token".to_string());
        state.reinit_players().await.unwrap();
        assert_eq!(state.active_players.read().await[0].player.id, id);
        let source = source.lock().unwrap().clone();
        let Some(PlayerSource::Remote { host, headers, .. }) = source else {
            panic!("{source:?}");
        };
        assert_eq!(host, "http://server");
        assert_eq!(
            headers.unwrap().get("Authorization").map(String::as_str),
            Some("new token")
        );

        // What it plays goes on, and can still be paused
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        let mut players = state.get_players(1, None).await;
        assert_eq!(players.len(), 1);
        players[0].pause(None).await.unwrap();
        assert_eq!(pauses.load(Ordering::SeqCst), 1);
    }

    /// A server that says that the device has the rights in `level`, once that isn't locked.
    pub fn rights_server(level: &Arc<std::sync::Mutex<DeviceRights>>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let level = Arc::clone(level);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                let _ = stream.read(&mut [0; 4096]);
                let body = format!(r#"{{"rights":"{}"}}"#, level.lock().unwrap().as_str());
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    #[test_log::test(switchy_async::test)]
    async fn a_device_that_may_not_play_anymore_stops() {
        let level = Arc::new(std::sync::Mutex::new(DeviceRights::Player));
        let state = AppState::new();
        *state.profile.write().await = Some("master".to_string());
        *state.api_url.write().await = Some(rights_server(&level));
        let player = SourcePlayer::default();
        let stops = Arc::clone(&player.stops);
        let playing = playing(player, 1).await;
        state.active_players.write().await.push(playing);
        let output = || {
            let player = ApiPlayer {
                player_id: 1,
                audio_output_id: "speakers".to_string(),
                name: "Speakers".to_string(),
                playing: false,
                available: true,
            };
            let output = AudioOutputInfo {
                id: "speakers".to_string(),
                name: "Speakers".to_string(),
                spec: moosicbox_audio_pipeline_models::StreamSpec::new(
                    44_100,
                    moosicbox_audio_pipeline_models::ChannelLayout::Stereo,
                    moosicbox_audio_pipeline_models::SampleFormat::F32,
                ),
            };
            vec![(player, PlayerType::Local, output)]
        };
        state.add_players_to_current_players(output()).await;
        let zones = &state.audio_zone_active_api_players;
        zones.write().await.insert(1, output());
        state.pending_player_sessions.write().await.insert(1, 1);

        // It still may
        state.refresh_rights().await;
        assert_eq!(state.rights(), DeviceRights::Player);
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        assert_eq!(state.active_players.read().await.len(), 1);
        assert_eq!(state.current_players.read().await.len(), 1);

        *level.lock().unwrap() = DeviceRights::ListenOnly;
        state.refresh_rights().await;
        assert_eq!(state.rights(), DeviceRights::ListenOnly);
        assert_eq!(stops.load(Ordering::SeqCst), 1);

        // Nor do those come back that were on their way
        state.add_players_to_current_players(output()).await;
        state
            .set_audio_zone_active_players(1, 1, output())
            .await
            .unwrap();
        assert!(state.active_players.read().await.is_empty());
        assert!(state.current_players.read().await.is_empty());
        assert!(state.pending_player_sessions.read().await.is_empty());
    }

    #[test_log::test(switchy_async::test)]
    async fn the_rights_on_the_server_before_dont_count_on_the_next() {
        let level = Arc::new(std::sync::Mutex::new(DeviceRights::ListenOnly));
        let state = AppState::new();
        *state.profile.write().await = Some("master".to_string());
        *state.api_url.write().await = Some(rights_server(&level));

        // It answers once the app has moved on
        let (asked, move_on) = std::sync::mpsc::channel::<()>();
        let answering = std::thread::spawn(move || {
            let answer = level.lock().unwrap();
            asked.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(answer);
        });
        move_on.recv().unwrap();
        switchy_async::join!(state.refresh_rights(), async {
            state.connection_generation.fetch_add(1, Ordering::SeqCst);
        });
        answering.join().unwrap();
        assert_eq!(state.rights(), DeviceRights::Full);

        state.refresh_rights().await;
        assert_eq!(state.rights(), DeviceRights::ListenOnly);
    }

    #[test_log::test(switchy_async::test)]
    async fn connection_failure_only_updates_active_generation() {
        let state = AppState::new();
        let generation = state.connection_generation();

        assert!(
            state
                .fail_connection(generation, "bundled server exited")
                .await
        );
        assert_eq!(
            state.connection_status().await,
            ConnectionStatus::Failed {
                message: "bundled server exited".to_string()
            }
        );

        state.connection_generation.fetch_add(1, Ordering::SeqCst);
        assert!(!state.fail_connection(generation, "stale server exit").await);
        assert_eq!(
            state.connection_status().await,
            ConnectionStatus::Failed {
                message: "bundled server exited".to_string()
            }
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_current_session_returns_none_when_no_session_id_set() {
        let state = AppState::new();

        // No current_session_id is set
        let result = state.get_current_session().await;

        assert!(result.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_current_session_returns_none_when_session_id_not_found() {
        let state = AppState::new();

        // Set a session ID that doesn't exist in current_sessions
        *state.current_session_id.write().await = Some(999);

        // Add some sessions, but not one with ID 999
        let session1 = create_test_session(1, "Session 1");
        let session2 = create_test_session(2, "Session 2");
        *state.current_sessions.write().await = vec![session1, session2];

        let result = state.get_current_session().await;

        assert!(result.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_current_session_returns_matching_session() {
        let state = AppState::new();

        let session1 = create_test_session(1, "Session 1");
        let session2 = create_test_session(2, "Session 2");
        let session3 = create_test_session(3, "Session 3");

        *state.current_sessions.write().await = vec![session1, session2.clone(), session3];
        *state.current_session_id.write().await = Some(2);

        let result = state.get_current_session().await;

        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.session_id, 2);
        assert_eq!(result.name, "Session 2");
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_current_session_ref_returns_none_when_no_session_id_set() {
        let state = AppState::new();

        assert!(state.get_current_session_ref().await.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_current_session_ref_returns_none_when_session_id_not_found() {
        let state = AppState::new();

        *state.current_session_id.write().await = Some(999);

        let session1 = create_test_session(1, "Session 1");
        *state.current_sessions.write().await = vec![session1];

        assert!(state.get_current_session_ref().await.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_current_session_ref_returns_matching_session() {
        let state = AppState::new();

        let session1 = create_test_session(1, "Session 1");
        let session2 = create_test_session(2, "Target Session");

        *state.current_sessions.write().await = vec![session1, session2];
        *state.current_session_id.write().await = Some(2);

        let session_ref = state.get_current_session_ref().await.unwrap();
        assert_eq!(session_ref.session_id, 2);
        assert_eq!(session_ref.name, "Target Session");
        drop(session_ref);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_current_session_first_session_in_list() {
        let state = AppState::new();

        let session1 = create_test_session(1, "First Session");
        let session2 = create_test_session(2, "Second Session");

        *state.current_sessions.write().await = vec![session1, session2];
        *state.current_session_id.write().await = Some(1);

        let result = state.get_current_session().await;

        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.session_id, 1);
        assert_eq!(result.name, "First Session");
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_current_session_last_session_in_list() {
        let state = AppState::new();

        let session1 = create_test_session(1, "First Session");
        let session2 = create_test_session(2, "Second Session");
        let session3 = create_test_session(3, "Last Session");

        *state.current_sessions.write().await = vec![session1, session2, session3];
        *state.current_session_id.write().await = Some(3);

        let result = state.get_current_session().await;

        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.session_id, 3);
        assert_eq!(result.name, "Last Session");
    }
}
