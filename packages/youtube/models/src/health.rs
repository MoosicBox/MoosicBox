//! Whether a profile's `YouTube` sign-in still works.
//!
//! A cookie session dies when the browser it came from rotates or signs out
//! of it, and an OAuth sign-in when its refresh token is revoked. The server
//! notices from `YouTube`'s answers (signed-out responses, `LOGIN_REQUIRED`
//! playability, yt-dlp's sign-in errors, session cookies missing or expired)
//! and flips the profile to [`AuthHealth::NeedsReconnect`] until a request
//! signs in again or the user signs in anew. It never falls back to
//! anonymous requests without saying so.

use serde::{Deserialize, Serialize};

/// Why a profile's sign-in stopped working.
///
/// (De)serializes as `SIGNED_OUT`, `LOGIN_REQUIRED`, `EXTRACTOR_SIGNED_OUT`,
/// `SESSION_COOKIES_MISSING`, `SESSION_COOKIES_EXPIRED`, `TOKEN_REVOKED`,
/// `TOKEN_EXPIRED`, or `TOKEN_REFRESH_REJECTED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ReconnectReason {
    /// `YouTube` answered a signed-in request as signed out
    /// (`responseContext` says logged out, or HTTP 401)
    SignedOut,
    /// `YouTube` asked a signed-in request to sign in (`LOGIN_REQUIRED`
    /// playability without a signed-in response)
    LoginRequired,
    /// yt-dlp said the account's cookies are no longer valid
    ExtractorSignedOut,
    /// The cookie jar lost its session cookies (`SAPISID` and the
    /// `__Secure-*PAPISID` family, or `LOGIN_INFO` cleared by `YouTube`)
    SessionCookiesMissing,
    /// The cookie jar's session cookies expired
    SessionCookiesExpired,
    /// Google revoked the OAuth sign-in (its refresh token)
    TokenRevoked,
    /// The OAuth access token expired and there is no refresh token
    TokenExpired,
    /// Google refused to renew the OAuth access token for another reason
    /// than a revoked refresh token (an OAuth error such as
    /// `invalid_client`, or a client error status)
    TokenRefreshRejected,
}

impl ReconnectReason {
    /// The reason as it is serialized.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SignedOut => "SIGNED_OUT",
            Self::LoginRequired => "LOGIN_REQUIRED",
            Self::ExtractorSignedOut => "EXTRACTOR_SIGNED_OUT",
            Self::SessionCookiesMissing => "SESSION_COOKIES_MISSING",
            Self::SessionCookiesExpired => "SESSION_COOKIES_EXPIRED",
            Self::TokenRevoked => "TOKEN_REVOKED",
            Self::TokenExpired => "TOKEN_EXPIRED",
            Self::TokenRefreshRejected => "TOKEN_REFRESH_REJECTED",
        }
    }

    /// A sentence for the user saying what happened.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::SignedOut => "YouTube no longer accepts this sign-in",
            Self::LoginRequired => "YouTube asked to sign in again",
            Self::ExtractorSignedOut => {
                "yt-dlp reported that the YouTube cookies are no longer valid"
            }
            Self::SessionCookiesMissing => "The YouTube cookies no longer have a signed-in session",
            Self::SessionCookiesExpired => "The YouTube session cookies expired",
            Self::TokenRevoked => "Google revoked the YouTube sign-in",
            Self::TokenExpired => "The YouTube sign-in expired and can't be renewed",
            Self::TokenRefreshRejected => "Google refused to renew the YouTube sign-in",
        }
    }
}

impl std::fmt::Display for ReconnectReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// Whether a profile's sign-in works.
///
/// Serializes as `{"state": "OK"}` or
/// `{"state": "NEEDS_RECONNECT", "reason": "SIGNED_OUT", "since": 1700000000}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "SCREAMING_SNAKE_CASE",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AuthHealth {
    /// Signed in and working, or not signed in at all (anonymous has nothing
    /// to reconnect)
    #[default]
    Ok,
    /// The sign-in stopped working: requests go out without an account until
    /// the user signs in again
    NeedsReconnect {
        /// What showed it stopped working
        reason: ReconnectReason,
        /// When it was first noticed, in seconds since the Unix epoch
        since: u64,
    },
}

impl AuthHealth {
    /// Whether the sign-in needs the user.
    #[must_use]
    pub const fn needs_reconnect(&self) -> bool {
        matches!(self, Self::NeedsReconnect { .. })
    }

    /// Why the sign-in stopped working, if it did.
    #[must_use]
    pub const fn reason(&self) -> Option<ReconnectReason> {
        match self {
            Self::Ok => None,
            Self::NeedsReconnect { reason, .. } => Some(*reason),
        }
    }

    /// The health after noticing `reason` at `now`: the first reason and time
    /// are kept while the sign-in stays broken.
    #[must_use]
    pub const fn broken(self, reason: ReconnectReason, now: u64) -> Self {
        match self {
            Self::Ok => Self::NeedsReconnect { reason, since: now },
            broken @ Self::NeedsReconnect { .. } => broken,
        }
    }
}

/// A profile's sign-in health changed (the server's `YOUTUBE_AUTH_HEALTH`
/// websocket event carries it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuthHealthEvent {
    /// The profile whose sign-in it is
    pub profile: String,
    /// Its health now
    pub health: AuthHealth,
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn health_serializes_tagged() {
        assert_eq!(
            serde_json::to_value(AuthHealth::Ok).unwrap(),
            serde_json::json!({"state": "OK"})
        );
        let broken = AuthHealth::NeedsReconnect {
            reason: ReconnectReason::SessionCookiesExpired,
            since: 1_700_000_000,
        };
        assert_eq!(
            serde_json::to_value(broken).unwrap(),
            serde_json::json!({
                "state": "NEEDS_RECONNECT",
                "reason": "SESSION_COOKIES_EXPIRED",
                "since": 1_700_000_000,
            })
        );
        assert_eq!(
            serde_json::from_str::<AuthHealth>(
                r#"{"state":"NEEDS_RECONNECT","reason":"TOKEN_REVOKED","since":5}"#
            )
            .unwrap(),
            AuthHealth::NeedsReconnect {
                reason: ReconnectReason::TokenRevoked,
                since: 5
            }
        );
        assert!(serde_json::from_str::<AuthHealth>(r#"{"state":"BROKEN"}"#).is_err());
    }

    #[test]
    fn every_reason_serializes_as_its_name() {
        for reason in [
            ReconnectReason::SignedOut,
            ReconnectReason::LoginRequired,
            ReconnectReason::ExtractorSignedOut,
            ReconnectReason::SessionCookiesMissing,
            ReconnectReason::SessionCookiesExpired,
            ReconnectReason::TokenRevoked,
            ReconnectReason::TokenExpired,
            ReconnectReason::TokenRefreshRejected,
        ] {
            assert_eq!(
                serde_json::to_value(reason).unwrap(),
                serde_json::json!(reason.as_str())
            );
            assert_ne!(reason.message(), "");
            assert_eq!(reason.to_string(), reason.message());
        }
    }

    #[test]
    fn the_first_breakage_is_kept() {
        let broken = AuthHealth::Ok.broken(ReconnectReason::SignedOut, 10);
        assert_eq!(
            broken,
            AuthHealth::NeedsReconnect {
                reason: ReconnectReason::SignedOut,
                since: 10
            }
        );
        assert_eq!(
            broken.broken(ReconnectReason::LoginRequired, 20),
            broken,
            "a second reason doesn't move the first"
        );
        assert!(broken.needs_reconnect());
        assert_eq!(broken.reason(), Some(ReconnectReason::SignedOut));
        assert!(!AuthHealth::Ok.needs_reconnect());
        assert_eq!(AuthHealth::Ok.reason(), None);
    }

    #[test]
    fn events_serialize_camel_case() {
        let event = AuthHealthEvent {
            profile: "master".into(),
            health: AuthHealth::Ok,
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::json!({"profile": "master", "health": {"state": "OK"}})
        );
    }
}
