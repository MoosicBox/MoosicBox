//! What the `/youtube/status`, `/youtube/provisioning`, and `/youtube/auth`
//! endpoints report, and the `/youtube/auth` request bodies.
//!
//! Whether the stream extractor can run, where its binary comes from, and
//! how requests are authenticated. Nothing reported carries a cookie or
//! token.

use serde::{Deserialize, Serialize};

use crate::{
    auth::{
        AccountClient, AuthMode, BrowserCookies, CookieSource, OAuthTokens, PoTokenConfig,
        SignInMethod,
    },
    config::YoutubeConfig,
    extract::ExtractorStatus,
    health::AuthHealth,
    innertube::YoutubeAccount,
    oauth::user_code_in,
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
    /// How the settings UI signs in for the mode
    pub sign_in: SignInMethod,
    /// The `InnerTube` client an OAuth sign-in's account requests work
    /// through, once one has (`WEB`, or `TV` when the web client rejects the
    /// token); `null` until then and for the other modes
    #[serde(default)]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub account_client: Option<AccountClient>,
    /// Whether stored cookies and tokens are encrypted at rest (the server
    /// has a secret key)
    pub credentials_encrypted: bool,
    /// Whether the sign-in still works (`OK` from servers that don't report
    /// it)
    #[serde(default)]
    pub health: AuthHealth,
    /// The account requests are signed in as, when `YouTube` named it
    /// (`null` while anonymous, before it is known, and from servers that
    /// don't report it)
    #[serde(default)]
    pub account: Option<YoutubeAccount>,
    /// The phone (device) sign-in in progress, or why the last one failed
    /// (`null` when none is)
    #[serde(default)]
    pub device_sign_in: Option<DeviceSignIn>,
}

/// A phone sign-in (the OAuth device flow): waiting for the user to approve
/// it, or why it failed.
///
/// Serializes as
/// `{"state": "WAITING", "url": "https://www.google.com/device?user_code=…", "userCode": "ABC-DEF-GHIJ"}`
/// or `{"state": "FAILED", "message": "…"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "SCREAMING_SNAKE_CASE",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum DeviceSignIn {
    /// Waiting for the user to approve the code
    Waiting {
        /// The verification page with the code filled in (what a QR code
        /// shows)
        url: String,
        /// The code to enter at the verification page, when the URL carries
        /// it
        user_code: Option<String>,
    },
    /// The sign-in stopped (the user denied it, or Google refused it)
    Failed {
        /// Why
        message: String,
    },
}

impl DeviceSignIn {
    /// Waiting for approval at `url`, with the code it carries.
    #[must_use]
    pub fn waiting(url: impl Into<String>) -> Self {
        let url = url.into();
        Self::Waiting {
            user_code: user_code_in(&url),
            url,
        }
    }
}

impl AuthStatus {
    /// The auth state of `config` with the stored OAuth `tokens`, at `now`
    /// (seconds since the Unix epoch). `credentials_encrypted` says whether
    /// stored credentials are encrypted at rest.
    #[must_use]
    pub fn new(
        config: &YoutubeConfig,
        tokens: Option<&OAuthTokens>,
        now: u64,
        credentials_encrypted: bool,
    ) -> Self {
        Self {
            mode: config.auth_mode,
            cookies: config.cookies.as_ref().map(CookieKind::from),
            cookies_active: config.active_cookies().is_some(),
            oauth: tokens.map(|tokens| OAuthStatus::new(tokens, now)),
            po_token: PoTokenKind::from(&config.po_token),
            sign_in: config.auth_mode.sign_in_method(),
            account_client: None,
            credentials_encrypted,
            health: AuthHealth::Ok,
            account: None,
            device_sign_in: None,
        }
    }

    /// Whether requests are signed in: the mode's credentials are there
    /// (whether they still work is [`Self::health`]).
    #[must_use]
    pub fn is_signed_in(&self) -> bool {
        match self.mode {
            AuthMode::Anonymous => false,
            AuthMode::Cookies | AuthMode::BrowserCookies => self.cookies_active,
            AuthMode::OAuth => self
                .oauth
                .is_some_and(|oauth| !oauth.expired || oauth.refreshable),
        }
    }

    /// This status with the `account` requests are signed in as.
    #[must_use]
    pub fn with_account(mut self, account: Option<YoutubeAccount>) -> Self {
        self.account = account;
        self
    }

    /// This status with the phone sign-in in progress.
    #[must_use]
    pub fn with_device_sign_in(mut self, device_sign_in: Option<DeviceSignIn>) -> Self {
        self.device_sign_in = device_sign_in;
        self
    }

    /// This status with the `InnerTube` client the account requests work
    /// through.
    #[must_use]
    pub const fn with_account_client(mut self, client: Option<AccountClient>) -> Self {
        self.account_client = client;
        self
    }

    /// This status with the sign-in's `health`.
    #[must_use]
    pub const fn with_health(mut self, health: AuthHealth) -> Self {
        self.health = health;
        self
    }
}

/// The body of `PUT /youtube/auth/mode`: the profile's auth mode, or `null`
/// to clear it (the config file, the environment, or the cookie source then
/// decides).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SetAuthModeRequest {
    /// The auth mode
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub mode: Option<AuthMode>,
}

/// The body of `PUT /youtube/auth/browser-cookies` and
/// `POST /youtube/auth/use-browser`.
///
/// It names the browser profile yt-dlp reads cookies from, in its
/// `BROWSER[+KEYRING][:PROFILE][::CONTAINER]` form (like a detected
/// browser's `browser`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SetBrowserCookiesRequest {
    /// The browser profile
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub browser: BrowserCookies,
}

/// The body of `PUT /youtube/auth/po-token`: `NONE`, `STATIC:<token>`,
/// `PROVIDER_URL:<url>`, or `null` to clear the profile's setting.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SetPoTokenRequest {
    /// The PO-token setting
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub po_token: Option<PoTokenConfig>,
}

impl std::fmt::Debug for SetPoTokenRequest {
    /// Never prints a static token (see [`PoTokenConfig`]'s `Debug`).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetPoTokenRequest")
            .field("po_token", &self.po_token)
            .finish()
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
        let status = AuthStatus::new(&config, Some(&tokens(Some(100), true)), 150, true);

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
                sign_in: SignInMethod::Secret,
                account_client: None,
                credentials_encrypted: true,
                health: AuthHealth::Ok,
                account: None,
                device_sign_in: None,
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
                "signIn": "SECRET",
                "accountClient": null,
                "credentialsEncrypted": true,
                "health": {"state": "OK"},
                "account": null,
                "deviceSignIn": null,
            })
        );
        assert_eq!(serde_json::from_str::<AuthStatus>(&json).unwrap(), status);
    }

    #[test]
    fn auth_status_carries_health_and_reads_servers_without_it() {
        let broken = AuthHealth::NeedsReconnect {
            reason: crate::health::ReconnectReason::SignedOut,
            since: 7,
        };
        let status = AuthStatus::new(&YoutubeConfig::default(), None, 0, true).with_health(broken);
        assert_eq!(status.health, broken);
        assert_eq!(
            serde_json::to_value(&status).unwrap()["health"],
            serde_json::json!({"state": "NEEDS_RECONNECT", "reason": "SIGNED_OUT", "since": 7})
        );

        let mut older = serde_json::to_value(&status).unwrap();
        older.as_object_mut().unwrap().remove("health");
        assert_eq!(
            serde_json::from_value::<AuthStatus>(older).unwrap().health,
            AuthHealth::Ok
        );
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
        let status = AuthStatus::new(&config, Some(&tokens(None, false)), 150, false);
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

        assert!(!status.credentials_encrypted);

        let anonymous = AuthStatus::new(&YoutubeConfig::default(), None, 0, false);
        // The device flow is how an anonymous profile signs in
        assert_eq!(anonymous.sign_in, SignInMethod::Poll);
        assert_eq!(anonymous.account_client, None);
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
    fn oauth_is_signed_in_by_poll_and_names_its_account_client() {
        let config = YoutubeConfig::from_layer(crate::config::YoutubeConfigLayer {
            auth_mode: Some(AuthMode::OAuth),
            ..Default::default()
        })
        .unwrap();
        let status = AuthStatus::new(&config, None, 0, true);
        assert_eq!(status.sign_in, SignInMethod::Poll);
        assert_eq!(status.account_client, None);
        let status = status.with_account_client(Some(AccountClient::Tv));
        assert_eq!(
            serde_json::to_value(&status).unwrap()["accountClient"],
            "TV"
        );

        // Servers from before account clients, and before OAuth stopped
        // being experimental
        let mut older = serde_json::to_value(&status).unwrap();
        older.as_object_mut().unwrap().remove("accountClient");
        older["experimental"] = serde_json::json!(true);
        assert_eq!(
            serde_json::from_value::<AuthStatus>(older)
                .unwrap()
                .account_client,
            None
        );

        let config = YoutubeConfig::from_layer(crate::config::YoutubeConfigLayer {
            cookies: Some(CookieSource::Browser {
                browser: BrowserCookies::new("firefox"),
            }),
            ..Default::default()
        })
        .unwrap();
        let status = AuthStatus::new(&config, None, 0, true);
        assert_eq!(status.mode, AuthMode::BrowserCookies);
        assert_eq!(status.sign_in, SignInMethod::None);
    }

    #[test]
    fn auth_requests_parse() {
        assert_eq!(
            serde_json::from_str::<SetAuthModeRequest>(r#"{"mode":"OAUTH"}"#).unwrap(),
            SetAuthModeRequest {
                mode: Some(AuthMode::OAuth)
            }
        );
        assert_eq!(
            serde_json::from_str::<SetAuthModeRequest>(r#"{"mode":null}"#).unwrap(),
            SetAuthModeRequest { mode: None }
        );
        assert!(serde_json::from_str::<SetAuthModeRequest>(r#"{"mode":"PASSWORD"}"#).is_err());

        assert_eq!(
            serde_json::from_str::<SetBrowserCookiesRequest>(r#"{"browser":"Firefox:default"}"#)
                .unwrap()
                .browser,
            "firefox:default".parse::<BrowserCookies>().unwrap()
        );
        assert!(serde_json::from_str::<SetBrowserCookiesRequest>(r#"{"browser":""}"#).is_err());

        let request: SetPoTokenRequest =
            serde_json::from_str(r#"{"poToken":"STATIC:secret-token"}"#).unwrap();
        assert_eq!(
            request.po_token,
            Some(PoTokenConfig::Static("secret-token".into()))
        );
        assert!(!format!("{request:?}").contains("secret-token"));
        assert_eq!(
            serde_json::from_str::<SetPoTokenRequest>(r#"{"poToken":null}"#)
                .unwrap()
                .po_token,
            None
        );
        assert!(serde_json::from_str::<SetPoTokenRequest>(r#"{"poToken":"bad"}"#).is_err());
    }

    #[test]
    fn auth_status_names_the_account_and_the_phone_sign_in() {
        let waiting = DeviceSignIn::waiting("https://www.google.com/device?user_code=ABC-DEF-GHIJ");
        assert_eq!(
            waiting,
            DeviceSignIn::Waiting {
                url: "https://www.google.com/device?user_code=ABC-DEF-GHIJ".into(),
                user_code: Some("ABC-DEF-GHIJ".into()),
            }
        );
        assert_eq!(
            DeviceSignIn::waiting("https://www.google.com/device"),
            DeviceSignIn::Waiting {
                url: "https://www.google.com/device".into(),
                user_code: None,
            }
        );
        let account = YoutubeAccount {
            name: Some("Me".into()),
            handle: Some("@me".into()),
            photo_url: Some("https://yt3.ggpht.com/me".into()),
        };
        let status = AuthStatus::new(&YoutubeConfig::default(), None, 0, true)
            .with_account(Some(account))
            .with_device_sign_in(Some(waiting));
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(
            json["deviceSignIn"],
            serde_json::json!({
                "state": "WAITING",
                "url": "https://www.google.com/device?user_code=ABC-DEF-GHIJ",
                "userCode": "ABC-DEF-GHIJ",
            })
        );
        assert_eq!(json["account"]["handle"], "@me");
        assert_eq!(
            serde_json::to_value(DeviceSignIn::Failed {
                message: "denied".into()
            })
            .unwrap(),
            serde_json::json!({"state": "FAILED", "message": "denied"})
        );

        // Servers that don't report them
        let mut older = json;
        let fields = older.as_object_mut().unwrap();
        fields.remove("account");
        fields.remove("deviceSignIn");
        let older = serde_json::from_value::<AuthStatus>(older).unwrap();
        assert_eq!(older.account, None);
        assert_eq!(older.device_sign_in, None);
    }

    #[test]
    fn signed_in_means_the_modes_credentials_are_there() {
        let mut status = AuthStatus::new(&YoutubeConfig::default(), None, 0, true);
        assert!(!status.is_signed_in());

        status.mode = AuthMode::Cookies;
        assert!(!status.is_signed_in());
        status.cookies_active = true;
        assert!(status.is_signed_in());
        status.mode = AuthMode::BrowserCookies;
        assert!(status.is_signed_in());

        status.mode = AuthMode::OAuth;
        assert!(!status.is_signed_in());
        status.oauth = Some(OAuthStatus::new(&tokens(Some(100), false), 50));
        assert!(status.is_signed_in());
        status.oauth = Some(OAuthStatus::new(&tokens(Some(100), false), 150));
        assert!(!status.is_signed_in(), "expired without a refresh token");
        status.oauth = Some(OAuthStatus::new(&tokens(Some(100), true), 150));
        assert!(status.is_signed_in(), "expired but renewable");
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
