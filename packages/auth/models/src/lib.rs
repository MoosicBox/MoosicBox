//! Types for signing devices in to a `MoosicBox` server.
//!
//! A new device signs in by pairing: it asks the server for a short code
//! ([`DeviceAuthorizationResponse`]), shows it, and asks for tokens
//! ([`TokenRequest`]) every few seconds while someone approves it from a device
//! that's already signed in. This follows the OAuth 2.0 Device Authorization
//! Grant (RFC 8628), so the pairing and token types use its field names and
//! error codes as they appear on the wire.
//!
//! Signed-in devices get a short-lived access token and a refresh token that's
//! replaced every time it's used ([`TokenResponse`]).
//!
//! The device management types ([`Devices`], [`Device`], [`PendingDevice`])
//! are what the server's `/auth/devices` endpoints answer with. What each
//! device may do is its [`DeviceRights`].

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use serde::{Deserialize, Serialize};

/// The `grant_type` for exchanging a pairing's device code for tokens.
pub const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// The `grant_type` for exchanging a refresh token for new tokens.
pub const REFRESH_TOKEN_GRANT_TYPE: &str = "refresh_token";

/// Where a new device asks to pair, relative to the server's API URL.
pub const DEVICE_AUTHORIZATION_PATH: &str = "/auth/device/code";

/// Where a device asks for tokens, relative to the server's API URL.
pub const TOKEN_PATH: &str = "/auth/token";

/// Where signed-in devices and pairing requests are listed, relative to the
/// server's API URL.
pub const DEVICES_PATH: &str = "/auth/devices";

/// Where a signed-in device gets addresses of media that others can fetch
/// without signing in, relative to the server's API URL.
pub const MEDIA_URLS_PATH: &str = "/auth/media-urls";

/// Where a device asks what it may do, relative to the server's API URL.
pub const RIGHTS_PATH: &str = "/auth/rights";

/// What a device may do on the server. Each level may do all that the ones
/// before it may.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DeviceRights {
    /// See and hear what plays, the queue, the zones and the library, and
    /// change nothing.
    ListenOnly,
    /// Also control playback, queues and playlists.
    Player,
    /// Everything, such as settings, sources and other devices. What a server
    /// from before there were levels lets every device do.
    #[default]
    Full,
}

impl DeviceRights {
    /// Every level, from the least to the most.
    pub const ALL: [Self; 3] = [Self::ListenOnly, Self::Player, Self::Full];

    /// The level's name, as it's stored and sent.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ListenOnly => "LISTEN_ONLY",
            Self::Player => "PLAYER",
            Self::Full => "FULL",
        }
    }

    /// The level called `name`, if there is one.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|rights| rights.as_str() == name)
    }

    /// Why a device with these rights can't do what needs more, for people.
    #[must_use]
    pub const fn refusal(self) -> &'static str {
        match self {
            Self::ListenOnly => {
                "This device may only listen. A device with full rights can change that in its settings, under Devices"
            }
            Self::Player => {
                "This device may only control playback and playlists. A device with full rights can change that in its settings, under Devices"
            }
            Self::Full => "This device isn't allowed to do that",
        }
    }
}

/// What the device asking may do, from [`RIGHTS_PATH`], and what to change a
/// device's rights to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Rights {
    /// The level.
    pub rights: DeviceRights,
}

/// Addresses of media on the server, to and from [`MEDIA_URLS_PATH`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MediaUrls {
    /// The addresses, answered in the order they were asked for.
    pub urls: Vec<String>,
}

/// A new device asking to pair.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DeviceAuthorizationRequest {
    /// The name the device goes by in the list of signed-in devices, such as
    /// "Living room laptop".
    pub name: String,
    /// The one-time setup code from the server's log, which signs a device in
    /// from anywhere, without a signed-in device to approve it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_code: Option<String>,
}

/// The server's answer to a pairing request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DeviceAuthorizationResponse {
    /// The secret the new device asks for tokens with. It never leaves the
    /// new device.
    pub device_code: String,
    /// The short code the new device shows, which whoever approves it checks
    /// against the pending request, such as `BCDF-GHJK`.
    pub user_code: String,
    /// How many seconds the request waits to be approved.
    pub expires_in: u64,
    /// How many seconds to wait between asking for tokens.
    pub interval: u64,
}

/// A request for tokens: either a pairing's device code, once it's approved,
/// or a refresh token.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TokenRequest {
    /// [`DEVICE_CODE_GRANT_TYPE`] or [`REFRESH_TOKEN_GRANT_TYPE`].
    pub grant_type: String,
    /// The pairing's device code, for [`DEVICE_CODE_GRANT_TYPE`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_code: Option<String>,
    /// The refresh token, for [`REFRESH_TOKEN_GRANT_TYPE`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

impl TokenRequest {
    /// Asks for the tokens of a pairing once it's approved.
    #[must_use]
    pub fn device_code(device_code: impl Into<String>) -> Self {
        Self {
            grant_type: DEVICE_CODE_GRANT_TYPE.to_string(),
            device_code: Some(device_code.into()),
            refresh_token: None,
        }
    }

    /// Asks for new tokens in exchange for a refresh token.
    #[must_use]
    pub fn refresh_token(refresh_token: impl Into<String>) -> Self {
        Self {
            grant_type: REFRESH_TOKEN_GRANT_TYPE.to_string(),
            device_code: None,
            refresh_token: Some(refresh_token.into()),
        }
    }
}

/// A signed-in device's tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TokenResponse {
    /// The token sent with every request, as `Authorization: Bearer <token>`.
    pub access_token: String,
    /// Always `Bearer`.
    pub token_type: String,
    /// How many seconds the access token works for.
    pub expires_in: u64,
    /// The token to get the next tokens with. Each one works once: using it
    /// again signs the device out, since only a copy would be used twice.
    pub refresh_token: String,
    /// The signed-in device's ID.
    pub device_id: String,
}

/// Why the server didn't hand out tokens. The names are RFC 8628's and RFC
/// 6749's, as they appear on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TokenErrorCode {
    /// The pairing hasn't been approved yet: ask again after the interval.
    AuthorizationPending,
    /// Asked too often: wait 5 more seconds between requests from now on.
    SlowDown,
    /// The pairing was turned down.
    AccessDenied,
    /// The pairing request expired: start a new one.
    ExpiredToken,
    /// The device code or refresh token isn't valid (anymore), such as for a
    /// device that was signed out.
    InvalidGrant,
    /// Something the request needs is missing.
    InvalidRequest,
    /// The `grant_type` isn't one the server knows.
    UnsupportedGrantType,
}

/// The body of a token request the server turned down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TokenErrorResponse {
    /// Why it was turned down.
    pub error: TokenErrorCode,
    /// The reason in words, for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_description: Option<String>,
}

/// A device that's signed in to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)] // each says something else about the device
pub struct Device {
    /// The device's ID.
    pub id: String,
    /// The name it paired with.
    pub name: String,
    /// Whether it's the server's first device, which signed in without being
    /// approved.
    pub owner: bool,
    /// When it paired, in seconds since the Unix epoch.
    pub created: u64,
    /// When it last got new tokens, in seconds since the Unix epoch.
    pub last_used: u64,
    /// Whether it's the device asking.
    pub current: bool,
    /// Whether this isn't one device, but everyone with the access token that
    /// magic links hand out through the tunnel, and used to hand out
    /// everywhere. When it was last used isn't known.
    #[serde(default)]
    pub shared: bool,
    /// Whether its sign-in expired, as it asked for no new tokens for too long.
    /// It has to sign in again.
    #[serde(default)]
    pub expired: bool,
    /// What it may do.
    #[serde(default)]
    pub rights: DeviceRights,
}

/// A device waiting to be approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PendingDevice {
    /// The code the new device shows, which also names the request.
    pub user_code: String,
    /// The name it asked to pair with.
    pub name: String,
    /// How many seconds are left to approve it.
    pub expires_in: u64,
}

/// The server's signed-in devices and the ones waiting to be approved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Devices {
    /// The signed-in devices, oldest first.
    pub devices: Vec<Device>,
    /// The devices waiting to be approved, oldest first.
    pub pending: Vec<PendingDevice>,
    /// Whether the server turns away requests that aren't signed in.
    pub require_sign_in: bool,
}

/// The server's sign-in settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AuthSettings {
    /// Whether the server turns away requests that aren't signed in.
    pub require_sign_in: bool,
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn token_errors_use_the_rfc_names() {
        let body = TokenErrorResponse {
            error: TokenErrorCode::AuthorizationPending,
            error_description: None,
        };
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"error":"authorization_pending"}"#
        );

        let parsed: TokenErrorResponse =
            serde_json::from_str(r#"{"error":"slow_down","error_description":"wait"}"#).unwrap();
        assert_eq!(parsed.error, TokenErrorCode::SlowDown);
    }

    #[test]
    fn rights_are_named_and_ordered() {
        assert!(DeviceRights::ListenOnly < DeviceRights::Player);
        assert!(DeviceRights::Player < DeviceRights::Full);
        for rights in DeviceRights::ALL {
            assert_eq!(serde_json::to_value(rights).unwrap(), rights.as_str());
            assert_eq!(DeviceRights::from_name(rights.as_str()), Some(rights));
        }
        assert_eq!(DeviceRights::from_name("full"), None);
    }

    #[test]
    fn devices_of_an_older_server_have_full_rights() {
        let device: Device = serde_json::from_str(
            r#"{"id":"a","name":"A","owner":false,"created":1,"lastUsed":1,"current":true}"#,
        )
        .unwrap();
        assert_eq!(device.rights, DeviceRights::Full);
    }

    #[test]
    fn token_requests_name_their_grant() {
        assert_eq!(
            TokenRequest::device_code("abc").grant_type,
            DEVICE_CODE_GRANT_TYPE
        );
        assert_eq!(
            serde_json::to_value(TokenRequest::refresh_token("r")).unwrap(),
            serde_json::json!({"grant_type": "refresh_token", "refresh_token": "r"})
        );
    }
}
