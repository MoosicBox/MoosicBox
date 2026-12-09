//! Data models for `MoosicBox` application configuration.
//!
//! This crate provides the core data structures used by `MoosicBox` applications
//! to manage connections, music API integrations, and library settings.
//!
//! # Main Types
//!
//! * [`Connection`] - Server connection configuration
//! * [`ServerSelection`] - Which server the app connects to
//! * [`MusicApiSettings`] - Music API integration settings
//! * [`DownloadSettings`] - Download location management
//! * [`ScanSettings`] - Library scanning configuration
//! * [`TunnelSettings`] - The server's tunnel for remote access

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![allow(clippy::branches_sharing_code)]

use serde::{Deserialize, Serialize};

/// Re-exported authentication method type from the media API module.
///
/// Used by [`MusicApiSettings`] to specify the authentication mechanism
/// for external music API integrations.
#[cfg(feature = "media-api-api")]
pub use moosicbox_media_api_api::models::AuthMethod;

/// Observable lifecycle state for a server connection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConnectionStatus {
    /// No runtime connection has been configured.
    #[default]
    Unconfigured,
    /// A bundled backend is starting.
    StartingBackend,
    /// The client is establishing its initial connection.
    Connecting,
    /// HTTP, WebSocket, and dependent services may be used.
    Ready,
    /// A previously usable connection is being restored.
    Reconnecting {
        /// One-based reconnect attempt number.
        attempt: u32,
    },
    /// User authentication is required before activation can complete.
    AuthenticationRequired,
    /// The server is reachable, but doesn't have the profile the connection
    /// uses. A profile must be created or chosen before activation can
    /// complete.
    ProfileMissing {
        /// The profile the connection asked for.
        profile: String,
        /// The profiles the server has.
        available: Vec<String>,
    },
    /// Connection activation reached a terminal failure.
    Failed {
        /// User-presentable failure description.
        message: String,
    },
    /// Owned connection resources are shutting down.
    ShuttingDown,
}

/// The side of the screen the navigation opens from on narrow screens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NavigationSide {
    /// The left edge, with the menu button at the top left.
    #[default]
    Left,
    /// The right edge, with the menu button at the top right.
    Right,
}

impl NavigationSide {
    /// The value of the UI state that holds this side.
    #[must_use]
    pub const fn ui_state(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    /// The side a UI state value names, if any.
    #[must_use]
    pub fn from_ui_state(value: &str) -> Option<Self> {
        [Self::Left, Self::Right]
            .into_iter()
            .find(|side| side.ui_state() == value)
    }
}

/// Represents a connection to a `MoosicBox` server.
///
/// Contains the server name and API URL for establishing connections.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Connection {
    /// Display name for the connection
    pub name: String,
    /// Base URL for the API endpoint
    pub api_url: String,
    /// The server profile to use, or the default profile when unset
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The access token for servers that require one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl AsRef<Self> for Connection {
    /// Returns a reference to this connection.
    fn as_ref(&self) -> &Self {
        self
    }
}

/// The name the server built into the app goes by.
pub const BUILT_IN_SERVER_NAME: &str = "This device";

/// Which server the app is set to connect to.
///
/// Saved connections are identified by their name. The built-in server is
/// the one an app with a bundled server runs on this device: it's not a
/// saved connection, and its address changes from run to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ServerSelection {
    /// The server built into the app.
    BuiltIn,
    /// The saved connection with this name.
    Named(String),
}

impl ServerSelection {
    /// Whether this selects the saved connection named `name`.
    #[must_use]
    pub fn is_named(&self, name: &str) -> bool {
        matches!(self, Self::Named(selected) if selected == name)
    }
}

#[cfg(feature = "media-api-api")]
pub use moosicbox_media_api_api::models::{
    AccountDetails, ApiSecretField, AuthState, SourceSetting,
};

/// Settings for a music API integration.
///
/// Stores configuration and capabilities for integrating with external music APIs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct MusicApiSettings {
    /// Unique identifier for the music API
    pub id: String,
    /// Display name of the music API
    pub name: String,
    /// Whether the user is currently logged in to the API
    pub logged_in: bool,
    /// Which account is signed in, such as its user name or email address,
    /// where the API says
    pub account: Option<String>,
    /// What the API says about the signed-in account besides who it is,
    /// such as its subscription
    #[cfg(feature = "media-api-api")]
    #[serde(default)]
    pub account_details: AccountDetails,
    /// Observable authentication lifecycle state.
    #[cfg(feature = "media-api-api")]
    pub auth_state: AuthState,
    /// Whether the API supports library scanning
    pub supports_scan: bool,
    /// Whether library scanning is enabled for this API
    pub scan_enabled: bool,
    /// Endpoint URL for triggering a library scan
    pub run_scan_endpoint: Option<String>,
    /// Authentication method used by the API
    #[cfg(feature = "media-api-api")]
    pub auth_method: Option<AuthMethod>,
    /// The settings the API offers
    #[cfg(feature = "media-api-api")]
    pub settings: Vec<SourceSetting>,
}

impl AsRef<Self> for MusicApiSettings {
    /// Returns a reference to these music API settings.
    fn as_ref(&self) -> &Self {
        self
    }
}

#[cfg(feature = "media-api-api")]
pub mod media_api_api {
    //! Conversions from the server's media API models.
    //!
    //! Provides `From` trait implementations to convert from API-level
    //! media source models to application-level settings.

    use moosicbox_media_api_api::models::ApiMediaApi;

    use crate::MusicApiSettings;

    /// Converts from the API-level source model to application-level settings.
    ///
    /// This conversion automatically generates the `run_scan_endpoint` URL
    /// based on the API name if scanning is supported.
    impl From<ApiMediaApi> for MusicApiSettings {
        fn from(value: ApiMediaApi) -> Self {
            Self {
                logged_in: value.logged_in,
                account: value.account,
                account_details: value.account_details,
                auth_state: value.auth_state,
                supports_scan: value.supports_scan,
                scan_enabled: value.scan_enabled,
                run_scan_endpoint: value
                    .supports_scan
                    .then(|| format!("/music-api/scan?apiSource={}", value.name)),
                auth_method: value.auth_method,
                settings: value.settings,
                name: value.name,
                id: value.id,
            }
        }
    }
}

/// Settings for managing download locations.
///
/// Stores configured download paths and the default location for new downloads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DownloadSettings {
    /// List of download locations as (ID, path) pairs
    pub download_locations: Vec<(u64, String)>,
    /// Default path for new downloads
    pub default_download_location: Option<String>,
    /// Whether downloads include the album's cover, or `None` where the
    /// server doesn't have the setting
    pub download_album_cover: Option<bool>,
    /// Whether downloads include the artist's picture, or `None` where the
    /// server doesn't have the setting
    pub download_artist_cover: Option<bool>,
}

impl AsRef<Self> for DownloadSettings {
    /// Returns a reference to these download settings.
    fn as_ref(&self) -> &Self {
        self
    }
}

/// Settings for library scanning.
///
/// Contains the filesystem paths to scan for media files.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScanSettings {
    /// List of filesystem paths to scan for media files
    pub scan_paths: Vec<String>,
    /// Whether folders whose files change are scanned again on their own,
    /// or `None` where the server doesn't have the setting
    pub auto_scan: Option<bool>,
}

impl AsRef<Self> for ScanSettings {
    /// Returns a reference to these scan settings.
    fn as_ref(&self) -> &Self {
        self
    }
}

/// What a server's tunnel to its tunnel server is doing, as the server's
/// `GET /tunnel/status` reports it.
///
/// The tunnel lets apps reach the server from anywhere, through the tunnel
/// server, without port forwarding.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelSettings {
    /// Whether the tunnel has a tunnel server it can connect to
    pub configured: bool,
    /// The tunnel server's WebSocket URL, if one is set
    pub server_url: Option<String>,
    /// Whether the tunnel is turned on
    pub enabled: bool,
    /// Whether the tunnel is connected to the tunnel server
    pub connected: bool,
    /// How many apps are connected through the tunnel server, if known
    pub remote_client_count: Option<u64>,
}
