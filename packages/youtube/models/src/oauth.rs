//! The OAuth device flow's wire format (`YouTube`'s TV sign-in,
//! `https://www.youtube.com/o/oauth2/`).
//!
//! The device asks for a code ([`DeviceCode`]), the user enters it at the
//! verification page, and the device polls the token endpoint until it answers
//! with tokens ([`TokenResponse`]) or an error ([`TokenError`]). Refreshing
//! answers the same way. Field names are Google's (snake case).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::auth::OAuthTokens;

/// The token endpoint's grant type for a device code.
pub const DEVICE_GRANT_TYPE: &str = "http://oauth.net/grant_type/device/1.0";

/// The token endpoint's grant type for a refresh token.
pub const REFRESH_GRANT_TYPE: &str = "refresh_token";

/// A device code: what the user enters, and where.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCode {
    /// The code the device polls with. Secret: `Debug` hides it.
    pub device_code: String,
    /// The code the user enters at [`Self::verification_url`]
    pub user_code: String,
    /// Where the user enters the code (`https://www.google.com/device`)
    pub verification_url: String,
    /// Seconds until the codes expire
    pub expires_in: u64,
    /// Seconds to wait between polls
    #[serde(default = "default_interval")]
    pub interval: u64,
}

const fn default_interval() -> u64 {
    5
}

impl DeviceCode {
    /// The verification page with the user code filled in
    /// (`?user_code=…`), so the user only confirms it.
    #[must_use]
    pub fn verification_url_complete(&self) -> String {
        let separator = if self.verification_url.contains('?') {
            '&'
        } else {
            '?'
        };
        format!(
            "{}{separator}user_code={}",
            self.verification_url, self.user_code
        )
    }
}

/// The user code a verification page URL carries (its `user_code` query
/// parameter, as [`DeviceCode::verification_url_complete`] adds it), so a
/// sign-in prompt can show the code next to the QR code of the URL.
#[must_use]
pub fn user_code_in(verification_url: &str) -> Option<String> {
    url::Url::parse(verification_url)
        .ok()?
        .query_pairs()
        .find(|(key, _)| key == "user_code")
        .map(|(_, code)| code.trim().to_string())
        .filter(|code| !code.is_empty())
}

impl fmt::Debug for DeviceCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCode")
            .field("device_code", &"<redacted>")
            .field("user_code", &self.user_code)
            .field("verification_url", &self.verification_url)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// Tokens from the token endpoint. A refresh answers without a
/// `refresh_token`: the old one stays valid.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenResponse {
    /// The bearer token
    pub access_token: String,
    /// Seconds until `access_token` expires
    #[serde(default)]
    pub expires_in: Option<u64>,
    /// The token that renews `access_token`
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Normally `Bearer`
    #[serde(default = "default_token_type")]
    pub token_type: String,
    /// The granted scopes, space-separated
    #[serde(default)]
    pub scope: Option<String>,
}

fn default_token_type() -> String {
    "Bearer".to_string()
}

impl TokenResponse {
    /// The tokens to store at `now` (seconds since the Unix epoch): the
    /// expiry becomes absolute, and a response without a refresh token keeps
    /// `previous_refresh_token`.
    #[must_use]
    pub fn into_tokens(self, now: u64, previous_refresh_token: Option<String>) -> OAuthTokens {
        OAuthTokens {
            access_token: self.access_token,
            refresh_token: self.refresh_token.or(previous_refresh_token),
            token_type: self.token_type,
            expires_at: self
                .expires_in
                .map(|expires_in| now.saturating_add(expires_in)),
        }
    }
}

impl fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenResponse")
            .field("access_token", &"<redacted>")
            .field("expires_in", &self.expires_in)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("token_type", &self.token_type)
            .field("scope", &self.scope)
            .finish()
    }
}

/// An error answer from the token endpoint
/// (`{"error": "authorization_pending", "error_description": "…"}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenError {
    /// The error code
    pub error: String,
    /// What it means
    #[serde(default)]
    pub error_description: Option<String>,
}

/// What a device-code poll of the token endpoint means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenErrorKind {
    /// The user hasn't approved yet: poll again
    Pending,
    /// Polling too often: wait longer, then poll again
    SlowDown,
    /// The user denied access
    Denied,
    /// The device code expired: start again
    Expired,
    /// The grant (device code or refresh token) is invalid or revoked
    InvalidGrant,
    /// Anything else
    Other,
}

impl TokenError {
    /// What the error code means.
    #[must_use]
    pub fn kind(&self) -> TokenErrorKind {
        match self.error.as_str() {
            "authorization_pending" => TokenErrorKind::Pending,
            "slow_down" => TokenErrorKind::SlowDown,
            "access_denied" => TokenErrorKind::Denied,
            "expired_token" => TokenErrorKind::Expired,
            "invalid_grant" => TokenErrorKind::InvalidGrant,
            _ => TokenErrorKind::Other,
        }
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.error_description {
            Some(description) => write!(f, "{} ({description})", self.error),
            None => f.write_str(&self.error),
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn device_codes_parse_and_complete_the_verification_url() {
        let code: DeviceCode = serde_json::from_str(
            r#"{
              "device_code": "secret-device-code",
              "user_code": "GSXL-BRWX",
              "expires_in": 1800,
              "interval": 5,
              "verification_url": "https://www.google.com/device"
            }"#,
        )
        .unwrap();
        assert_eq!(code.user_code, "GSXL-BRWX");
        assert_eq!(code.expires_in, 1800);
        assert_eq!(
            code.verification_url_complete(),
            "https://www.google.com/device?user_code=GSXL-BRWX"
        );
        assert_eq!(
            user_code_in(&code.verification_url_complete()).as_deref(),
            Some("GSXL-BRWX")
        );
        let debug = format!("{code:?}");
        assert!(!debug.contains("secret-device-code"), "{debug}");
        assert!(debug.contains("GSXL-BRWX"), "{debug}");

        let with_query = DeviceCode {
            verification_url: "https://example.com/device?hl=en".to_string(),
            ..code
        };
        assert_eq!(
            with_query.verification_url_complete(),
            "https://example.com/device?hl=en&user_code=GSXL-BRWX"
        );
        assert_eq!(
            user_code_in(&with_query.verification_url_complete()).as_deref(),
            Some("GSXL-BRWX")
        );
        assert_eq!(user_code_in("https://www.google.com/device"), None);
        assert_eq!(
            user_code_in("https://www.google.com/device?user_code="),
            None
        );
        assert_eq!(user_code_in("not a url"), None);

        // The interval defaults to 5 seconds
        let code: DeviceCode = serde_json::from_str(
            r#"{"device_code":"d","user_code":"u","verification_url":"v","expires_in":60}"#,
        )
        .unwrap();
        assert_eq!(code.interval, 5);
        assert!(serde_json::from_str::<DeviceCode>(r#"{"device_code":"d"}"#).is_err());
    }

    #[test]
    fn token_responses_become_stored_tokens() {
        let response: TokenResponse = serde_json::from_str(
            r#"{
              "access_token": "secret-access",
              "expires_in": 3599,
              "refresh_token": "secret-refresh",
              "scope": "https://www.googleapis.com/auth/youtube",
              "token_type": "Bearer"
            }"#,
        )
        .unwrap();
        let debug = format!("{response:?}");
        assert!(!debug.contains("secret-"), "{debug}");

        assert_eq!(
            response.into_tokens(1_000, Some("old".to_string())),
            OAuthTokens {
                access_token: "secret-access".to_string(),
                refresh_token: Some("secret-refresh".to_string()),
                token_type: "Bearer".to_string(),
                expires_at: Some(4_599),
            }
        );

        // A refresh answers without a refresh token: the old one is kept
        let refreshed: TokenResponse =
            serde_json::from_str(r#"{"access_token":"new","expires_in":10}"#).unwrap();
        assert_eq!(
            refreshed.into_tokens(u64::MAX - 1, Some("old".to_string())),
            OAuthTokens {
                access_token: "new".to_string(),
                refresh_token: Some("old".to_string()),
                token_type: "Bearer".to_string(),
                expires_at: Some(u64::MAX),
            }
        );
        let forever: TokenResponse = serde_json::from_str(r#"{"access_token":"a"}"#).unwrap();
        assert_eq!(forever.into_tokens(5, None).expires_at, None);
    }

    #[test]
    fn token_errors_are_classified() {
        for (code, kind) in [
            ("authorization_pending", TokenErrorKind::Pending),
            ("slow_down", TokenErrorKind::SlowDown),
            ("access_denied", TokenErrorKind::Denied),
            ("expired_token", TokenErrorKind::Expired),
            ("invalid_grant", TokenErrorKind::InvalidGrant),
            ("invalid_client", TokenErrorKind::Other),
        ] {
            let error: TokenError = serde_json::from_str(&format!(
                r#"{{"error":"{code}","error_description":"Precondition Required"}}"#
            ))
            .unwrap();
            assert_eq!(error.kind(), kind, "{code}");
            assert_eq!(error.to_string(), format!("{code} (Precondition Required)"));
        }
        let bare: TokenError = serde_json::from_str(r#"{"error":"slow_down"}"#).unwrap();
        assert_eq!(bare.to_string(), "slow_down");
        assert!(serde_json::from_str::<TokenError>(r#"{"access_token":"a"}"#).is_err());
    }
}
