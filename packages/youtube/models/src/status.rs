//! What the `/youtube/status` and `/youtube/provisioning` endpoints report.
//!
//! Whether the stream extractor can run, where its binary comes from, and
//! how requests are authenticated. Nothing here carries a cookie or token.

use serde::{Deserialize, Serialize};

use crate::{
    auth::{AuthMode, CookieSource, OAuthTokens, PoTokenConfig},
    config::YoutubeConfig,
    extract::ExtractorStatus,
    ytdlp::{ManagedInstall, YtDlpProvisioning},
};

/// Where yt-dlp comes from, and the managed install when there is one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ProvisioningStatus {
    /// The effective provisioning: every config layer merged
    pub provisioning: YtDlpProvisioning,
    /// The profile's own setting (`None`: the config file, the environment,
    /// or the default decides)
    pub profile_setting: Option<YtDlpProvisioning>,
    /// The program that runs: a path, or `yt-dlp` looked up on the `PATH`
    pub program: String,
    /// The managed install of the provisioning's channel, when it is managed
    /// and installed
    pub managed: Option<ManagedInstall>,
    /// Whether a background task keeps the managed install updated
    pub auto_updating: bool,
}

/// How a cookie jar is supplied, without its contents.
///
/// (De)serializes as `NETSCAPE`, `FILE`, or `BROWSER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum CookieKind {
    /// A pasted or uploaded jar
    Netscape,
    /// A cookie file on the server
    File,
    /// A local browser profile
    Browser,
}

impl From<&CookieSource> for CookieKind {
    fn from(source: &CookieSource) -> Self {
        match source {
            CookieSource::Netscape { .. } => Self::Netscape,
            CookieSource::File { .. } => Self::File,
            CookieSource::Browser { .. } => Self::Browser,
        }
    }
}

/// Which kind of PO-token setting is configured, without the token.
///
/// (De)serializes as `NONE`, `STATIC`, or `PROVIDER_URL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum PoTokenKind {
    /// No PO token
    None,
    /// A fixed token
    Static,
    /// A token provider
    ProviderUrl,
}

impl From<&PoTokenConfig> for PoTokenKind {
    fn from(config: &PoTokenConfig) -> Self {
        match config {
            PoTokenConfig::None => Self::None,
            PoTokenConfig::Static(_) => Self::Static,
            PoTokenConfig::ProviderUrl(_) => Self::ProviderUrl,
        }
    }
}

/// The OAuth tokens' state, without the tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct OAuthStatus {
    /// When the access token expires, in seconds since the Unix epoch
    pub expires_at: Option<u64>,
    /// Whether the access token has expired
    pub expired: bool,
    /// Whether a refresh token can renew it
    pub refreshable: bool,
}

impl OAuthStatus {
    /// The state of `tokens` at `now` (seconds since the Unix epoch).
    #[must_use]
    pub fn new(tokens: &OAuthTokens, now: u64) -> Self {
        Self {
            expires_at: tokens.expires_at,
            expired: tokens.is_expired(now, 0),
            refreshable: tokens.refresh_token.is_some(),
        }
    }
}

/// How requests to `YouTube` are authenticated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuthStatus {
    /// The auth mode in effect
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub mode: AuthMode,
    /// The configured cookie source's kind, even while the mode doesn't use
    /// it
    pub cookies: Option<CookieKind>,
    /// Whether requests carry the cookies (the mode reads them)
    pub cookies_active: bool,
    /// The stored OAuth tokens' state
    pub oauth: Option<OAuthStatus>,
    /// The PO-token setting's kind
    pub po_token: PoTokenKind,
}

impl AuthStatus {
    /// The auth state of `config` with the stored OAuth `tokens`, at `now`
    /// (seconds since the Unix epoch).
    #[must_use]
    pub fn new(config: &YoutubeConfig, tokens: Option<&OAuthTokens>, now: u64) -> Self {
        Self {
            mode: config.auth_mode,
            cookies: config.cookies.as_ref().map(CookieKind::from),
            cookies_active: config.active_cookies().is_some(),
            oauth: tokens.map(|tokens| OAuthStatus::new(tokens, now)),
            po_token: PoTokenKind::from(&config.po_token),
        }
    }
}

/// The `YouTube` provider's state: the stream extractor, its binary, and
/// authentication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct YoutubeStatus {
    /// Whether the stream extractor runs, its version, and what it lacks
    pub extractor: ExtractorStatus,
    /// Where its binary comes from
    pub provisioning: ProvisioningStatus,
    /// How requests are authenticated
    pub auth: AuthStatus,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;
    use url::Url;

    use super::*;
    use crate::{auth::BrowserCookies, config::YoutubeConfigLayer};

    fn tokens(expires_at: Option<u64>, refresh: bool) -> OAuthTokens {
        OAuthTokens {
            access_token: "secret-access".into(),
            refresh_token: refresh.then(|| "secret-refresh".into()),
            token_type: "Bearer".into(),
            expires_at,
        }
    }

    #[test]
    fn auth_status_reports_kinds_without_secrets() {
        let config = YoutubeConfig::from_layer(YoutubeConfigLayer {
            cookies: Some(CookieSource::Netscape {
                contents: "secret-jar".into(),
            }),
            po_token: Some(PoTokenConfig::Static("secret-token".into())),
            ..YoutubeConfigLayer::default()
        })
        .unwrap();
        let status = AuthStatus::new(&config, Some(&tokens(Some(100), true)), 150);

        assert_eq!(
            status,
            AuthStatus {
                mode: AuthMode::Cookies,
                cookies: Some(CookieKind::Netscape),
                cookies_active: true,
                oauth: Some(OAuthStatus {
                    expires_at: Some(100),
                    expired: true,
                    refreshable: true,
                }),
                po_token: PoTokenKind::Static,
            }
        );
        let json = serde_json::to_string(&status).unwrap();
        assert!(!json.contains("secret"), "{json}");
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            serde_json::json!({
                "mode": "COOKIES",
                "cookies": "NETSCAPE",
                "cookiesActive": true,
                "oauth": {"expiresAt": 100, "expired": true, "refreshable": true},
                "poToken": "STATIC",
            })
        );
        assert_eq!(serde_json::from_str::<AuthStatus>(&json).unwrap(), status);
    }

    #[test]
    fn inactive_cookies_and_live_tokens() {
        let config = YoutubeConfig::from_layer(YoutubeConfigLayer {
            auth_mode: Some(AuthMode::Anonymous),
            cookies: Some(CookieSource::File {
                path: PathBuf::from("/cookies.txt"),
            }),
            po_token: Some(PoTokenConfig::ProviderUrl(
                Url::parse("http://127.0.0.1:4416").unwrap(),
            )),
            ..YoutubeConfigLayer::default()
        })
        .unwrap();
        let status = AuthStatus::new(&config, Some(&tokens(None, false)), 150);
        assert_eq!(status.mode, AuthMode::Anonymous);
        assert_eq!(status.cookies, Some(CookieKind::File));
        assert!(!status.cookies_active);
        assert_eq!(
            status.oauth,
            Some(OAuthStatus {
                expires_at: None,
                expired: false,
                refreshable: false,
            })
        );
        assert_eq!(status.po_token, PoTokenKind::ProviderUrl);

        let anonymous = AuthStatus::new(&YoutubeConfig::default(), None, 0);
        assert_eq!(anonymous.cookies, None);
        assert_eq!(anonymous.oauth, None);
        assert_eq!(anonymous.po_token, PoTokenKind::None);
        assert_eq!(
            CookieKind::from(&CookieSource::Browser {
                browser: BrowserCookies::new("firefox"),
            }),
            CookieKind::Browser
        );
    }

    #[test]
    fn provisioning_status_serializes_camel_case() {
        let status = ProvisioningStatus {
            provisioning: YtDlpProvisioning::System,
            profile_setting: None,
            program: "yt-dlp".into(),
            managed: None,
            auto_updating: false,
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            serde_json::json!({
                "provisioning": {"type": "SYSTEM"},
                "profileSetting": null,
                "program": "yt-dlp",
                "managed": null,
                "autoUpdating": false,
            })
        );
    }
}
