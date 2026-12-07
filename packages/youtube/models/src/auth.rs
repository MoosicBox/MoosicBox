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
    /// The OAuth device flow (TV client). Experimental: Google may block it.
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
}
