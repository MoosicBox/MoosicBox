//! How `MoosicBox` authenticates with `YouTube`: the auth mode, where cookies come
//! from, OAuth tokens, and the PO-token setting.

use std::{fmt, path::PathBuf, str::FromStr};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

/// How requests to `YouTube` are authenticated.
///
/// (De)serializes as `ANONYMOUS`, `COOKIES`, `BROWSER_COOKIES`, or `OAUTH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum AuthMode {
    /// No account: a `visitorData` id only. Public videos, search, and browse.
    #[default]
    Anonymous,
    /// A Netscape `cookies.txt` jar, pasted, uploaded, or read from a file.
    Cookies,
    /// yt-dlp reads cookies from a local browser profile
    /// (`--cookies-from-browser`). Only for a server on the same machine as
    /// the browser.
    BrowserCookies,
    /// The OAuth device flow (`YouTube`'s TV sign-in): the user approves the
    /// sign-in on their phone. The primary way to sign in; library requests
    /// carry the bearer token (see [`AccountClient`]).
    OAuth,
}

impl AuthMode {
    /// Every auth mode, in the order a settings UI lists them.
    pub const ALL: [Self; 4] = [
        Self::Anonymous,
        Self::Cookies,
        Self::BrowserCookies,
        Self::OAuth,
    ];

    /// The mode's string form: `ANONYMOUS`, `COOKIES`, `BROWSER_COOKIES`, or
    /// `OAUTH`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anonymous => "ANONYMOUS",
            Self::Cookies => "COOKIES",
            Self::BrowserCookies => "BROWSER_COOKIES",
            Self::OAuth => "OAUTH",
        }
    }

    /// Whether this mode reads a cookie jar ([`Self::Cookies`] or
    /// [`Self::BrowserCookies`]).
    #[must_use]
    pub const fn uses_cookies(self) -> bool {
        matches!(self, Self::Cookies | Self::BrowserCookies)
    }
}

/// How the settings UI signs in for an [`AuthMode`]: the shared auth kind a
/// source exposes (`moosicbox_api_auth`).
///
/// (De)serializes as `SECRET`, `POLL`, or `NONE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum SignInMethod {
    /// A form: a pasted (or uploaded) `cookies.txt` jar
    Secret,
    /// A device authorization the user approves elsewhere (OAuth)
    Poll,
    /// Nothing to fill in: the credentials are a server setting
    None,
}

impl AuthMode {
    /// How a source in this mode signs in: [`SignInMethod::Poll`] (the TV
    /// device flow, the primary sign-in) while anonymous and for OAuth,
    /// [`SignInMethod::Secret`] (paste cookies) in cookies mode, and
    /// [`SignInMethod::None`] for browser cookies, which are a setting of
    /// the server's machine. Cookies can always be uploaded through the
    /// `/youtube/auth/cookies` endpoint.
    #[must_use]
    pub const fn sign_in_method(self) -> SignInMethod {
        match self {
            Self::Anonymous | Self::OAuth => SignInMethod::Poll,
            Self::Cookies => SignInMethod::Secret,
            Self::BrowserCookies => SignInMethod::None,
        }
    }
}

/// The `InnerTube` client an OAuth sign-in's account requests (liked videos,
/// subscriptions, playlists) go through.
///
/// The bearer token comes from the TV client's device flow. The `WEB`
/// client is tried first; when it rejects the token, the `TVHTML5` client
/// is used instead, as `SmartTube` does, and the one that works is
/// remembered per profile.
///
/// (De)serializes as `WEB` or `TV`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AccountClient {
    /// The web client (`WEB`)
    Web,
    /// The TV client (`TVHTML5`)
    Tv,
}

impl AccountClient {
    /// The client's string form: `WEB` or `TV`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "WEB",
            Self::Tv => "TV",
        }
    }

    /// The other client: the one to fall back to.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Web => Self::Tv,
            Self::Tv => Self::Web,
        }
    }
}

impl fmt::Display for AccountClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that names no [`AccountClient`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Invalid YouTube account client '{0}': expected WEB or TV")]
pub struct ParseAccountClientError(pub String);

impl FromStr for AccountClient {
    type Err = ParseAccountClientError;

    /// Parses `WEB` or `TV`, ignoring case and surrounding whitespace.
    ///
    /// # Errors
    ///
    /// * If the string is not `WEB` or `TV`
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_uppercase().as_str() {
            "WEB" => Ok(Self::Web),
            "TV" => Ok(Self::Tv),
            _ => Err(ParseAccountClientError(value.to_string())),
        }
    }
}

impl fmt::Display for AuthMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that names no [`AuthMode`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Invalid YouTube auth mode '{0}': expected ANONYMOUS, COOKIES, BROWSER_COOKIES, or OAUTH")]
pub struct ParseAuthModeError(pub String);

impl FromStr for AuthMode {
    type Err = ParseAuthModeError;

    /// Parses an auth mode's string form, ignoring case and surrounding
    /// whitespace (`cookies` is [`AuthMode::Cookies`]).
    ///
    /// # Errors
    ///
    /// * If the string is not `ANONYMOUS`, `COOKIES`, `BROWSER_COOKIES`, or
    ///   `OAUTH`
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let upper = value.trim().to_ascii_uppercase();
        Self::ALL
            .into_iter()
            .find(|mode| mode.as_str() == upper)
            .ok_or_else(|| ParseAuthModeError(value.to_string()))
    }
}

impl Serialize for AuthMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AuthMode {
    /// Deserializes an auth mode's string form.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not an auth mode (see [`AuthMode::from_str`])
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// A browser profile yt-dlp reads cookies from, in yt-dlp's
/// `--cookies-from-browser` form: `BROWSER[+KEYRING][:PROFILE][::CONTAINER]`.
///
/// (De)serializes as that string. Which browsers and keyrings the installed
/// yt-dlp supports is checked when the setting is saved, not here.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BrowserCookies {
    /// The browser, lowercase (`firefox`, `chrome`, ...)
    pub browser: String,
    /// The keyring that holds the browser's cookie key, uppercase
    /// (`GNOMEKEYRING`, `KWALLET`, ...), Linux only
    pub keyring: Option<String>,
    /// The browser profile, by name or path
    pub profile: Option<String>,
    /// The Firefox container
    pub container: Option<String>,
}

impl BrowserCookies {
    /// Cookies from `browser`'s default profile.
    #[must_use]
    pub fn new(browser: impl Into<String>) -> Self {
        Self {
            browser: browser.into().to_ascii_lowercase(),
            keyring: None,
            profile: None,
            container: None,
        }
    }
}

impl fmt::Display for BrowserCookies {
    /// Writes the `--cookies-from-browser` argument.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.browser)?;
        if let Some(keyring) = &self.keyring {
            write!(f, "+{keyring}")?;
        }
        if let Some(profile) = &self.profile {
            write!(f, ":{profile}")?;
        }
        if let Some(container) = &self.container {
            write!(f, "::{container}")?;
        }
        Ok(())
    }
}

/// The browsers yt-dlp reads cookies from (`yt_dlp.cookies.SUPPORTED_BROWSERS`,
/// yt-dlp 2026.11.23).
pub const SUPPORTED_BROWSERS: [&str; 9] = [
    "brave", "chrome", "chromium", "edge", "firefox", "opera", "safari", "vivaldi", "whale",
];

/// The Linux keyrings yt-dlp reads a browser's cookie key from
/// (`yt_dlp.cookies.SUPPORTED_KEYRINGS`, yt-dlp 2026.11.23).
pub const SUPPORTED_KEYRINGS: [&str; 5] = [
    "BASICTEXT",
    "GNOMEKEYRING",
    "KWALLET",
    "KWALLET5",
    "KWALLET6",
];

/// A browser or keyring yt-dlp can't read cookies from.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UnsupportedBrowserError {
    /// The browser isn't one of [`SUPPORTED_BROWSERS`]
    #[error("yt-dlp can't read cookies from '{0}': supported browsers are {list}", list = SUPPORTED_BROWSERS.join(", "))]
    Browser(String),
    /// The keyring isn't one of [`SUPPORTED_KEYRINGS`]
    #[error("yt-dlp can't read the '{0}' keyring: supported keyrings are {list}", list = SUPPORTED_KEYRINGS.join(", "))]
    Keyring(String),
}

impl BrowserCookies {
    /// Checks the browser and keyring against the ones yt-dlp supports
    /// ([`SUPPORTED_BROWSERS`], [`SUPPORTED_KEYRINGS`]), as yt-dlp itself
    /// does before reading anything.
    ///
    /// # Errors
    ///
    /// * [`UnsupportedBrowserError::Browser`] if yt-dlp doesn't support the
    ///   browser
    /// * [`UnsupportedBrowserError::Keyring`] if it doesn't support the keyring
    pub fn check_supported(&self) -> Result<(), UnsupportedBrowserError> {
        if !SUPPORTED_BROWSERS.contains(&self.browser.as_str()) {
            return Err(UnsupportedBrowserError::Browser(self.browser.clone()));
        }
        if let Some(keyring) = &self.keyring
            && !SUPPORTED_KEYRINGS.contains(&keyring.as_str())
        {
            return Err(UnsupportedBrowserError::Keyring(keyring.clone()));
        }
        Ok(())
    }
}

/// A string that isn't a `--cookies-from-browser` value.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "Invalid browser cookies '{value}': {reason} (expected BROWSER[+KEYRING][:PROFILE][::CONTAINER])"
)]
pub struct ParseBrowserCookiesError {
    /// The string that didn't parse
    pub value: String,
    /// What is wrong with it
    pub reason: &'static str,
}

impl FromStr for BrowserCookies {
    type Err = ParseBrowserCookiesError;

    /// Parses `BROWSER[+KEYRING][:PROFILE][::CONTAINER]` the way yt-dlp does:
    /// the browser is lowercased, the keyring uppercased, and whitespace
    /// around the separators is ignored.
    ///
    /// # Errors
    ///
    /// * If the browser name is empty
    /// * If a `+`, `:`, or `::` is followed by nothing
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let error = |reason| ParseBrowserCookiesError {
            value: value.to_string(),
            reason,
        };
        let part = |part: &str, reason| {
            let part = part.trim();
            if part.is_empty() {
                Err(error(reason))
            } else {
                Ok(part.to_string())
            }
        };

        let (rest, container) = match value.split_once("::") {
            Some((rest, container)) => (rest, Some(part(container, "empty container")?)),
            None => (value, None),
        };
        let (rest, profile) = match rest.split_once(':') {
            Some((rest, profile)) => (rest, Some(part(profile, "empty profile")?)),
            None => (rest, None),
        };
        let (browser, keyring) = match rest.split_once('+') {
            Some((browser, keyring)) => (
                browser,
                Some(part(keyring, "empty keyring")?.to_ascii_uppercase()),
            ),
            None => (rest, None),
        };

        Ok(Self {
            browser: part(browser, "empty browser")?.to_ascii_lowercase(),
            keyring,
            profile,
            container,
        })
    }
}

impl Serialize for BrowserCookies {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for BrowserCookies {
    /// Deserializes a `--cookies-from-browser` string.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string doesn't parse (see [`BrowserCookies::from_str`])
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Where `YouTube` cookies come from.
///
/// (De)serializes tagged by `type`: `{"type": "NETSCAPE", "contents": "..."}`,
/// `{"type": "FILE", "path": "..."}`, or
/// `{"type": "BROWSER", "browser": "firefox:default"}`. `Debug` never prints
/// cookie contents.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum CookieSource {
    /// A Netscape `cookies.txt` jar's contents, pasted or uploaded
    Netscape {
        /// The jar's text
        contents: String,
    },
    /// A Netscape `cookies.txt` file on the server
    File {
        /// The file's path
        #[cfg_attr(feature = "openapi", schema(value_type = String))]
        path: PathBuf,
    },
    /// A local browser profile yt-dlp reads cookies from
    Browser {
        /// The browser profile
        browser: BrowserCookies,
    },
}

impl CookieSource {
    /// The [`AuthMode`] this source serves: [`AuthMode::BrowserCookies`] for a
    /// browser, [`AuthMode::Cookies`] for a jar.
    #[must_use]
    pub const fn auth_mode(&self) -> AuthMode {
        match self {
            Self::Netscape { .. } | Self::File { .. } => AuthMode::Cookies,
            Self::Browser { .. } => AuthMode::BrowserCookies,
        }
    }
}

impl fmt::Debug for CookieSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Netscape { contents } => f
                .debug_struct("Netscape")
                .field("contents", &format_args!("<{} bytes>", contents.len()))
                .finish(),
            Self::File { path } => f.debug_struct("File").field("path", path).finish(),
            Self::Browser { browser } => {
                f.debug_struct("Browser").field("browser", browser).finish()
            }
        }
    }
}

/// Where yt-dlp gets a proof-of-origin (PO) token from.
///
/// (De)serializes as `NONE`, `STATIC:<token>`, or `PROVIDER_URL:<url>`.
/// `Debug` never prints a static token.
#[derive(Clone, PartialEq, Eq, Default)]
pub enum PoTokenConfig {
    /// No PO token: yt-dlp picks clients that don't need one
    #[default]
    None,
    /// A fixed token
    Static(String),
    /// A bgutil-style HTTP token provider
    ProviderUrl(Url),
}

/// A PO-token setting yt-dlp can't take.
///
/// It says what is wrong without repeating the token.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Invalid PO token setting: {0}")]
pub struct InvalidPoTokenError(pub &'static str);

impl PoTokenConfig {
    /// Checks that yt-dlp's `--extractor-args` can carry the setting: a
    /// static token without whitespace, `;`, `,`, or `:`, and a provider URL
    /// without `;` or `,` (they separate extractor arguments).
    ///
    /// # Errors
    ///
    /// * If a static token is empty or has one of those characters
    /// * If the provider URL has `;` or `,`
    pub fn check(&self) -> Result<(), InvalidPoTokenError> {
        match self {
            Self::None => Ok(()),
            Self::Static(token) => {
                if token.is_empty()
                    || token
                        .chars()
                        .any(|c| c.is_whitespace() || matches!(c, ';' | ',' | ':'))
                {
                    return Err(InvalidPoTokenError(
                        "the static PO token has characters yt-dlp can't take",
                    ));
                }
                Ok(())
            }
            Self::ProviderUrl(url) => {
                let url = url.as_str();
                if url.contains(';') || url.contains(',') {
                    return Err(InvalidPoTokenError(
                        "the PO token provider URL can't contain ';' or ','",
                    ));
                }
                Ok(())
            }
        }
    }
}

impl fmt::Debug for PoTokenConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Static(token) => write!(f, "Static(<{} bytes>)", token.len()),
            Self::ProviderUrl(url) => f.debug_tuple("ProviderUrl").field(&url.as_str()).finish(),
        }
    }
}

impl fmt::Display for PoTokenConfig {
    /// Writes the string form, including a static token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("NONE"),
            Self::Static(token) => write!(f, "STATIC:{token}"),
            Self::ProviderUrl(url) => write!(f, "PROVIDER_URL:{url}"),
        }
    }
}

/// A string that isn't a [`PoTokenConfig`].
///
/// It says what is wrong without repeating the value, which may be a token.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Invalid PO token setting: {0} (expected NONE, STATIC:<token>, or PROVIDER_URL:<url>)")]
pub struct ParsePoTokenConfigError(pub &'static str);

impl FromStr for PoTokenConfig {
    type Err = ParsePoTokenConfigError;

    /// Parses `NONE`, `STATIC:<token>`, or `PROVIDER_URL:<url>`. The prefixes
    /// ignore case and the value is trimmed.
    ///
    /// # Errors
    ///
    /// * If the string has none of those forms
    /// * If a static token is empty
    /// * If the provider URL isn't an absolute `http` or `https` URL
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        let strip = |prefix: &str| {
            value
                .get(..prefix.len())
                .filter(|head| head.eq_ignore_ascii_case(prefix))
                .map(|_| value[prefix.len()..].trim())
        };

        if value.eq_ignore_ascii_case("NONE") {
            return Ok(Self::None);
        }
        if let Some(token) = strip("STATIC:") {
            if token.is_empty() {
                return Err(ParsePoTokenConfigError("empty static token"));
            }
            return Ok(Self::Static(token.to_string()));
        }
        if let Some(url) = strip("PROVIDER_URL:") {
            let url = Url::parse(url)
                .map_err(|_| ParsePoTokenConfigError("the provider URL doesn't parse"))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(ParsePoTokenConfigError(
                    "the provider URL must be http or https",
                ));
            }
            return Ok(Self::ProviderUrl(url));
        }

        Err(ParsePoTokenConfigError("unknown form"))
    }
}

impl Serialize for PoTokenConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PoTokenConfig {
    /// Deserializes `"NONE"`, `"STATIC:<token>"`, or `"PROVIDER_URL:<url>"`.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string doesn't parse (see [`PoTokenConfig::from_str`])
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// OAuth tokens from the device flow. `Debug` never prints the tokens.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OAuthTokens {
    /// The bearer token for API calls
    pub access_token: String,
    /// The token that renews `access_token`
    pub refresh_token: Option<String>,
    /// The token type, normally `Bearer`
    pub token_type: String,
    /// When `access_token` expires, in seconds since the Unix epoch
    pub expires_at: Option<u64>,
}

impl OAuthTokens {
    /// Whether the access token has expired at `now` (seconds since the Unix
    /// epoch), counting `margin_secs` early. A token without an expiry never
    /// expires.
    #[must_use]
    pub fn is_expired(&self, now: u64, margin_secs: u64) -> bool {
        self.expires_at
            .is_some_and(|expires_at| now.saturating_add(margin_secs) >= expires_at)
    }
}

impl fmt::Debug for OAuthTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokens")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("token_type", &self.token_type)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn auth_modes_round_trip_through_strings_and_json() {
        for mode in AuthMode::ALL {
            assert_eq!(mode.as_str().parse::<AuthMode>().unwrap(), mode);
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(json, format!("\"{mode}\""));
            assert_eq!(serde_json::from_str::<AuthMode>(&json).unwrap(), mode);
        }
        assert_eq!(
            " browser_cookies ".parse::<AuthMode>().unwrap(),
            AuthMode::BrowserCookies
        );
        assert_eq!(AuthMode::default(), AuthMode::Anonymous);
    }

    #[test]
    fn unknown_auth_modes_are_rejected() {
        assert_eq!(
            "password".parse::<AuthMode>(),
            Err(ParseAuthModeError("password".to_string()))
        );
        assert!("".parse::<AuthMode>().is_err());
        assert!(serde_json::from_str::<AuthMode>("\"O_AUTH\"").is_err());
        assert!(serde_json::from_str::<AuthMode>("1").is_err());
    }

    #[test]
    fn only_cookie_modes_use_cookies() {
        assert!(!AuthMode::Anonymous.uses_cookies());
        assert!(AuthMode::Cookies.uses_cookies());
        assert!(AuthMode::BrowserCookies.uses_cookies());
        assert!(!AuthMode::OAuth.uses_cookies());
    }

    #[test]
    fn browser_cookies_parse_like_yt_dlp() {
        let cases = [
            ("firefox", ("firefox", None, None, None)),
            ("Chrome", ("chrome", None, None, None)),
            (
                "chrome+gnomekeyring",
                ("chrome", Some("GNOMEKEYRING"), None, None),
            ),
            ("firefox:default", ("firefox", None, Some("default"), None)),
            (
                "firefox:/home/me/.mozilla/x.default::Work",
                (
                    "firefox",
                    None,
                    Some("/home/me/.mozilla/x.default"),
                    Some("Work"),
                ),
            ),
            ("firefox::Work", ("firefox", None, None, Some("Work"))),
            (
                "chromium + kwallet6 : Profile 1",
                ("chromium", Some("KWALLET6"), Some("Profile 1"), None),
            ),
        ];

        for (value, (browser, keyring, profile, container)) in cases {
            let parsed = value.parse::<BrowserCookies>().unwrap();
            assert_eq!(
                parsed,
                BrowserCookies {
                    browser: browser.to_string(),
                    keyring: keyring.map(str::to_string),
                    profile: profile.map(str::to_string),
                    container: container.map(str::to_string),
                },
                "{value}"
            );
            // The written form parses back to the same value
            assert_eq!(
                parsed.to_string().parse::<BrowserCookies>().unwrap(),
                parsed
            );
        }

        assert_eq!(
            "chrome+kwallet:Default::C"
                .parse::<BrowserCookies>()
                .unwrap()
                .to_string(),
            "chrome+KWALLET:Default::C"
        );
        assert_eq!(BrowserCookies::new("Safari").to_string(), "safari");
    }

    #[test]
    fn malformed_browser_cookies_are_rejected() {
        for (value, reason) in [
            ("", "empty browser"),
            ("  ", "empty browser"),
            (":profile", "empty browser"),
            ("+kwallet", "empty browser"),
            ("chrome+", "empty keyring"),
            ("chrome+:p", "empty keyring"),
            ("chrome:", "empty profile"),
            ("firefox::", "empty container"),
        ] {
            assert_eq!(
                value.parse::<BrowserCookies>(),
                Err(ParseBrowserCookiesError {
                    value: value.to_string(),
                    reason,
                }),
                "{value:?}"
            );
        }
        assert!(serde_json::from_str::<BrowserCookies>("\"\"").is_err());
    }

    #[test]
    fn cookie_sources_are_tagged_and_map_to_auth_modes() {
        let sources = [
            (
                CookieSource::Netscape {
                    contents: "# Netscape HTTP Cookie File\n".to_string(),
                },
                r##"{"type":"NETSCAPE","contents":"# Netscape HTTP Cookie File\n"}"##,
                AuthMode::Cookies,
            ),
            (
                CookieSource::File {
                    path: PathBuf::from("/srv/cookies.txt"),
                },
                r#"{"type":"FILE","path":"/srv/cookies.txt"}"#,
                AuthMode::Cookies,
            ),
            (
                CookieSource::Browser {
                    browser: "firefox:default".parse().unwrap(),
                },
                r#"{"type":"BROWSER","browser":"firefox:default"}"#,
                AuthMode::BrowserCookies,
            ),
        ];

        for (source, json, mode) in sources {
            assert_eq!(serde_json::to_string(&source).unwrap(), json);
            assert_eq!(serde_json::from_str::<CookieSource>(json).unwrap(), source);
            assert_eq!(source.auth_mode(), mode);
        }

        assert!(serde_json::from_str::<CookieSource>(r#"{"type":"JAR"}"#).is_err());
        assert!(serde_json::from_str::<CookieSource>(r#"{"type":"FILE"}"#).is_err());
    }

    #[test]
    fn debug_never_prints_secrets() {
        let cookies = CookieSource::Netscape {
            contents: ".youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tsecret-value".to_string(),
        };
        let debug = format!("{cookies:?}");
        assert!(!debug.contains("secret-value"), "{debug}");
        assert!(debug.contains("bytes"), "{debug}");

        let po_token = PoTokenConfig::Static("secret-token".to_string());
        assert!(!format!("{po_token:?}").contains("secret-token"));

        let tokens = OAuthTokens {
            access_token: "secret-access".to_string(),
            refresh_token: Some("secret-refresh".to_string()),
            token_type: "Bearer".to_string(),
            expires_at: Some(10),
        };
        let debug = format!("{tokens:?}");
        assert!(!debug.contains("secret-"), "{debug}");
        assert!(debug.contains("Bearer"), "{debug}");
    }

    #[test]
    fn po_token_configs_round_trip() {
        let cases = [
            ("NONE", PoTokenConfig::None),
            ("STATIC:abc+/=", PoTokenConfig::Static("abc+/=".to_string())),
            (
                "PROVIDER_URL:http://127.0.0.1:4416/",
                PoTokenConfig::ProviderUrl(Url::parse("http://127.0.0.1:4416").unwrap()),
            ),
        ];
        for (value, config) in cases {
            assert_eq!(value.parse::<PoTokenConfig>().unwrap(), config);
            assert_eq!(config.to_string(), value);
            let json = serde_json::to_string(&config).unwrap();
            assert_eq!(json, format!("\"{value}\""));
            assert_eq!(
                serde_json::from_str::<PoTokenConfig>(&json).unwrap(),
                config
            );
        }

        assert_eq!(
            " none ".parse::<PoTokenConfig>().unwrap(),
            PoTokenConfig::None
        );
        assert_eq!(
            "static: tok ".parse::<PoTokenConfig>().unwrap(),
            PoTokenConfig::Static("tok".to_string())
        );
        assert_eq!(PoTokenConfig::default(), PoTokenConfig::None);
    }

    #[test]
    fn malformed_po_token_configs_are_rejected_without_echoing_them() {
        for (value, reason) in [
            ("", "unknown form"),
            ("secret-token", "unknown form"),
            ("STATIC:", "empty static token"),
            ("STATIC:   ", "empty static token"),
            ("PROVIDER_URL:not a url", "the provider URL doesn't parse"),
            (
                "PROVIDER_URL:ftp://host/",
                "the provider URL must be http or https",
            ),
        ] {
            let error = value.parse::<PoTokenConfig>().unwrap_err();
            assert_eq!(error, ParsePoTokenConfigError(reason), "{value:?}");
            assert!(!error.to_string().contains("secret-token"));
        }
        assert!(serde_json::from_str::<PoTokenConfig>("null").is_err());
    }

    #[test]
    fn auth_modes_map_to_sign_in_methods() {
        // The device flow is the primary sign-in: anonymous profiles offer it
        assert_eq!(AuthMode::Anonymous.sign_in_method(), SignInMethod::Poll);
        assert_eq!(AuthMode::Cookies.sign_in_method(), SignInMethod::Secret);
        assert_eq!(AuthMode::OAuth.sign_in_method(), SignInMethod::Poll);
        assert_eq!(
            AuthMode::BrowserCookies.sign_in_method(),
            SignInMethod::None
        );
        assert_eq!(
            serde_json::to_string(&SignInMethod::Secret).unwrap(),
            "\"SECRET\""
        );
        assert_eq!(
            serde_json::from_str::<SignInMethod>("\"POLL\"").unwrap(),
            SignInMethod::Poll
        );
        assert_eq!(
            serde_json::to_string(&SignInMethod::None).unwrap(),
            "\"NONE\""
        );
    }

    #[test]
    fn supported_browsers_and_keyrings_pass() {
        for browser in SUPPORTED_BROWSERS {
            assert_eq!(BrowserCookies::new(browser).check_supported(), Ok(()));
        }
        for keyring in SUPPORTED_KEYRINGS {
            let browser = format!("chrome+{keyring}:Profile 1")
                .parse::<BrowserCookies>()
                .unwrap();
            assert_eq!(browser.check_supported(), Ok(()));
        }
        // Parsing lowercases the browser and uppercases the keyring, as yt-dlp does
        assert_eq!(
            "Firefox+gnomekeyring"
                .parse::<BrowserCookies>()
                .unwrap()
                .check_supported(),
            Ok(())
        );
    }

    #[test]
    fn unsupported_browsers_and_keyrings_are_rejected() {
        let error = BrowserCookies::new("netscape")
            .check_supported()
            .unwrap_err();
        assert_eq!(
            error,
            UnsupportedBrowserError::Browser("netscape".to_string())
        );
        assert!(error.to_string().contains("firefox"), "{error}");

        let error = "chrome+wallet"
            .parse::<BrowserCookies>()
            .unwrap()
            .check_supported()
            .unwrap_err();
        assert_eq!(
            error,
            UnsupportedBrowserError::Keyring("WALLET".to_string())
        );
        assert!(error.to_string().contains("GNOMEKEYRING"), "{error}");
    }

    #[test]
    fn po_token_settings_are_checked_for_yt_dlp() {
        for valid in [
            PoTokenConfig::None,
            PoTokenConfig::Static("mweb.gvs+abc/+=".to_string()),
            PoTokenConfig::ProviderUrl(Url::parse("http://127.0.0.1:4416").unwrap()),
        ] {
            assert_eq!(valid.check(), Ok(()), "{valid:?}");
        }
        for token in ["", "a b", "a;b", "a,b", "web:x", "tab\there"] {
            let error = PoTokenConfig::Static(token.to_string())
                .check()
                .unwrap_err();
            assert!(!error.to_string().contains(token) || token.is_empty());
        }
        for url in ["http://host/a;b", "http://host/?a=1,2"] {
            assert!(
                PoTokenConfig::ProviderUrl(Url::parse(url).unwrap())
                    .check()
                    .is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn oauth_tokens_expire_with_a_margin() {
        let tokens = OAuthTokens {
            access_token: "a".to_string(),
            refresh_token: None,
            token_type: "Bearer".to_string(),
            expires_at: Some(1_000),
        };
        assert!(!tokens.is_expired(900, 0));
        assert!(!tokens.is_expired(900, 99));
        assert!(tokens.is_expired(900, 100));
        assert!(tokens.is_expired(1_000, 0));
        assert!(tokens.is_expired(u64::MAX, u64::MAX));

        let forever = OAuthTokens {
            expires_at: None,
            ..tokens
        };
        assert!(!forever.is_expired(u64::MAX, 0));

        let json = serde_json::to_string(&forever).unwrap();
        assert_eq!(
            json,
            r#"{"accessToken":"a","refreshToken":null,"tokenType":"Bearer","expiresAt":null}"#
        );
        assert_eq!(serde_json::from_str::<OAuthTokens>(&json).unwrap(), forever);
    }

    #[test]
    fn account_clients_round_trip_and_fall_back_to_each_other() {
        for (client, text) in [(AccountClient::Web, "WEB"), (AccountClient::Tv, "TV")] {
            assert_eq!(client.as_str(), text);
            assert_eq!(client.to_string(), text);
            assert_eq!(text.parse::<AccountClient>(), Ok(client));
            assert_eq!(
                serde_json::to_string(&client).unwrap(),
                format!("\"{text}\"")
            );
            assert_eq!(
                serde_json::from_str::<AccountClient>(&format!("\"{text}\"")).unwrap(),
                client
            );
            assert_eq!(client.other().other(), client);
            assert_ne!(client.other(), client);
        }
        assert_eq!(" tv ".parse::<AccountClient>(), Ok(AccountClient::Tv));
        assert_eq!(
            "TVHTML5".parse::<AccountClient>(),
            Err(ParseAccountClientError("TVHTML5".to_string()))
        );
    }
}
