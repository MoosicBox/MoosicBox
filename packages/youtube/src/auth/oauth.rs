//! The OAuth device flow: `YouTube`'s TV sign-in, the primary way to sign in.
//!
//! [`OAuthClient`] asks `https://www.youtube.com/o/oauth2/device/code` for a
//! code the user enters at `https://www.google.com/device` (or approves by
//! opening `…/device?user_code=<code>`, which a QR code carries), polls
//! `…/o/oauth2/token` until the user approves, and refreshes access tokens.
//! It sends JSON through the `InnerTube` [`Transport`], so tests answer with a
//! fake. yt-dlp dropped OAuth, so extraction stays anonymous in this mode:
//! age-restricted playback needs a browser's cookies. If Google refuses to
//! renew the token, the sign-in needs reconnecting
//! (`TOKEN_REFRESH_REJECTED`).
//!
//! Verified on 2026-12-07: the device-code request answers a code and
//! `https://www.google.com/device`, an unapproved poll answers
//! `authorization_pending`, and an invalid refresh token answers
//! `invalid_grant`.

use std::{
    fmt,
    sync::{Arc, OnceLock},
    time::Duration,
};

use async_trait::async_trait;

use moosicbox_youtube_models::oauth::{
    DEVICE_GRANT_TYPE, DeviceCode, REFRESH_GRANT_TYPE, TokenError, TokenResponse,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use thiserror::Error;

use crate::innertube::transport::{
    HttpTransport, Transport, TransportError, TransportRequest, TransportResponse,
};

/// Where the device flow's endpoints are.
pub const DEFAULT_BASE_URL: &str = "https://www.youtube.com/o/oauth2";

/// The `YouTube` TV client's public OAuth client id (the one `YouTube` on TVs
/// and yt-dlp's former OAuth support use).
pub const TV_CLIENT_ID: &str =
    "861556708454-d6dlm3lh05idd8npek18k6be8ba3oc68.apps.googleusercontent.com";

/// The `YouTube` TV client's OAuth client secret. Installed-app secrets aren't
/// confidential: it ships in every TV app.
pub const TV_CLIENT_SECRET: &str = "SboVhoG9s0rNafixCSGGKXAT";

/// The scopes the TV client asks for.
pub const DEFAULT_SCOPE: &str =
    "http://gdata.youtube.com https://www.googleapis.com/auth/youtube-paid-content";

/// The device model the TV client reports.
const DEVICE_MODEL: &str = "ytlr::";

/// An [`HttpTransport`] built on first use.
struct LazyHttpTransport {
    timeout: Duration,
    transport: OnceLock<Result<HttpTransport, TransportError>>,
}

#[async_trait]
impl Transport for LazyHttpTransport {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        match self
            .transport
            .get_or_init(|| HttpTransport::new(self.timeout))
        {
            Ok(transport) => transport.post(request).await,
            Err(error) => Err(error.clone()),
        }
    }
}

/// Which OAuth client signs in, and where.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthClientConfig {
    /// The endpoints' base URL ([`DEFAULT_BASE_URL`])
    pub base_url: String,
    /// The OAuth client id ([`TV_CLIENT_ID`])
    pub client_id: String,
    /// The OAuth client secret ([`TV_CLIENT_SECRET`])
    pub client_secret: String,
    /// The scopes, space-separated ([`DEFAULT_SCOPE`])
    pub scope: String,
}

impl Default for OAuthClientConfig {
    /// The `YouTube` TV client.
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            client_id: TV_CLIENT_ID.to_string(),
            client_secret: TV_CLIENT_SECRET.to_string(),
            scope: DEFAULT_SCOPE.to_string(),
        }
    }
}

impl fmt::Debug for OAuthClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthClientConfig")
            .field("base_url", &self.base_url)
            .field("client_id", &self.client_id)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

/// Why an OAuth request failed. Never carries a code or token.
#[derive(Debug, Error)]
pub enum OAuthError {
    /// The request never got a response
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// The endpoint answered an OAuth error (`authorization_pending`,
    /// `invalid_grant`, ...)
    #[error("YouTube OAuth error: {0}")]
    Token(TokenError),
    /// The endpoint answered an error status without an OAuth error body
    #[error("YouTube OAuth answered HTTP {status}")]
    Status {
        /// The HTTP status
        status: u16,
    },
    /// The answer isn't the endpoint's JSON
    #[error("YouTube OAuth answered something unexpected: {0}")]
    InvalidResponse(String),
}

/// The device flow's client.
#[derive(Clone)]
pub struct OAuthClient {
    transport: Arc<dyn Transport>,
    config: OAuthClientConfig,
}

impl fmt::Debug for OAuthClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl OAuthClient {
    /// A client for `config` sending through `transport`.
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>, config: OAuthClientConfig) -> Self {
        Self { transport, config }
    }

    /// The TV client over `switchy_http`, with `timeout` per request. The
    /// HTTP client is built on the first request, which fails if it can't
    /// be.
    #[must_use]
    pub fn http(timeout: Duration) -> Self {
        Self::new(
            Arc::new(LazyHttpTransport {
                timeout,
                transport: OnceLock::new(),
            }),
            OAuthClientConfig::default(),
        )
    }

    /// This client asking the endpoints at `base_url` (like
    /// [`DEFAULT_BASE_URL`]).
    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.config.base_url = base_url.into();
        self
    }

    /// The client's configuration.
    #[must_use]
    pub const fn config(&self) -> &OAuthClientConfig {
        &self.config
    }

    async fn post<T: DeserializeOwned>(&self, path: &str, body: Value) -> Result<T, OAuthError> {
        let request = TransportRequest {
            url: format!("{}/{path}", self.config.base_url.trim_end_matches('/')),
            headers: [("Content-Type".to_string(), "application/json".to_string())].into(),
            body,
        };
        let response = self.transport.post(request).await?;
        let value = serde_json::from_str::<Value>(&response.body);
        if let Ok(value) = &value
            && value.get("error").is_some_and(Value::is_string)
        {
            return Err(OAuthError::Token(
                serde_json::from_value(value.clone())
                    .map_err(|e| OAuthError::InvalidResponse(e.to_string()))?,
            ));
        }
        if !(200..300).contains(&response.status) {
            return Err(OAuthError::Status {
                status: response.status,
            });
        }
        let value = value.map_err(|e| OAuthError::InvalidResponse(e.to_string()))?;
        // The error names the missing field, never a value
        serde_json::from_value(value).map_err(|e| OAuthError::InvalidResponse(e.to_string()))
    }

    /// Starts a sign-in: a device code and where the user enters it.
    ///
    /// # Errors
    ///
    /// * If the request fails, or the answer isn't a device code
    pub async fn device_code(&self) -> Result<DeviceCode, OAuthError> {
        self.post(
            "device/code",
            json!({
                "client_id": self.config.client_id,
                "scope": self.config.scope,
                "device_id": device_id(),
                "device_model": DEVICE_MODEL,
            }),
        )
        .await
    }

    /// Polls once for the tokens of `device_code`.
    ///
    /// # Errors
    ///
    /// * [`OAuthError::Token`] while the user hasn't approved
    ///   (`authorization_pending`, `slow_down`), or if they denied it or the
    ///   code expired
    /// * If the request fails, or the answer isn't tokens
    pub async fn poll_token(&self, device_code: &str) -> Result<TokenResponse, OAuthError> {
        self.post(
            "token",
            json!({
                "client_id": self.config.client_id,
                "client_secret": self.config.client_secret,
                "code": device_code,
                "grant_type": DEVICE_GRANT_TYPE,
            }),
        )
        .await
    }

    /// A new access token for `refresh_token`.
    ///
    /// # Errors
    ///
    /// * [`OAuthError::Token`] (`invalid_grant`) if the refresh token was
    ///   revoked or expired
    /// * If the request fails, or the answer isn't tokens
    pub async fn refresh(&self, refresh_token: &str) -> Result<TokenResponse, OAuthError> {
        self.post(
            "token",
            json!({
                "client_id": self.config.client_id,
                "client_secret": self.config.client_secret,
                "refresh_token": refresh_token,
                "grant_type": REFRESH_GRANT_TYPE,
            }),
        )
        .await
    }
}

/// A random version 4 UUID, which the TV client sends as its device id.
fn device_id() -> String {
    let mut bytes = [0_u8; 16];
    if switchy_random::os_fill_bytes(&mut bytes).is_err() {
        // Only identifies the device to Google; any value works
        bytes = (switchy_time::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos()))
        .to_le_bytes();
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use moosicbox_youtube_models::oauth::TokenErrorKind;
    use pretty_assertions::assert_eq;

    use super::*;

    /// Answers each request with the next queued response, recording them.
    #[derive(Default)]
    struct FakeTransport {
        responses: Mutex<Vec<Result<TransportResponse, TransportError>>>,
        requests: Mutex<Vec<TransportRequest>>,
    }

    impl FakeTransport {
        fn answering(responses: Vec<Result<TransportResponse, TransportError>>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into_iter().rev().collect()),
                requests: Mutex::default(),
            })
        }
    }

    #[async_trait]
    impl Transport for FakeTransport {
        async fn post(
            &self,
            request: TransportRequest,
        ) -> Result<TransportResponse, TransportError> {
            self.requests.lock().unwrap().push(request);
            self.responses.lock().unwrap().pop().unwrap()
        }
    }

    fn client(transport: Arc<FakeTransport>) -> OAuthClient {
        OAuthClient::new(
            transport,
            OAuthClientConfig {
                base_url: "https://oauth.test/o/oauth2/".to_string(),
                ..OAuthClientConfig::default()
            },
        )
    }

    #[test_log::test(switchy_async::test)]
    async fn device_codes_are_requested_as_the_tv_client() {
        let transport = FakeTransport::answering(vec![Ok(TransportResponse::new(
            200,
            r#"{"device_code":"dc","user_code":"ABCD-EFGH","expires_in":1800,"interval":5,"verification_url":"https://www.google.com/device"}"#,
        ))]);
        let code = client(transport.clone()).device_code().await.unwrap();

        assert_eq!(code.user_code, "ABCD-EFGH");
        let request = transport.requests.lock().unwrap()[0].clone();
        assert_eq!(request.url, "https://oauth.test/o/oauth2/device/code");
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(request.body["client_id"], TV_CLIENT_ID);
        assert_eq!(request.body["scope"], DEFAULT_SCOPE);
        assert_eq!(request.body["device_model"], "ytlr::");
        let device_id = request.body["device_id"].as_str().unwrap();
        assert_eq!(device_id.len(), 36, "{device_id}");
        assert_eq!(&device_id[14..15], "4", "{device_id}");
    }

    #[test_log::test(switchy_async::test)]
    async fn polls_answer_tokens_or_oauth_errors() {
        let transport = FakeTransport::answering(vec![
            Ok(TransportResponse::new(
                428,
                r#"{"error":"authorization_pending","error_description":"Precondition Required"}"#,
            )),
            Ok(TransportResponse::new(
                200,
                r#"{"access_token":"at","expires_in":3599,"refresh_token":"rt","token_type":"Bearer"}"#,
            )),
        ]);
        let client = client(transport.clone());

        let pending = client.poll_token("dc").await.unwrap_err();
        assert!(
            matches!(&pending, OAuthError::Token(error) if error.kind() == TokenErrorKind::Pending),
            "{pending:?}"
        );
        let tokens = client.poll_token("dc").await.unwrap();
        assert_eq!(tokens.access_token, "at");
        assert_eq!(tokens.refresh_token.as_deref(), Some("rt"));

        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[1].url, "https://oauth.test/o/oauth2/token");
        assert_eq!(requests[1].body["code"], "dc");
        assert_eq!(requests[1].body["client_secret"], TV_CLIENT_SECRET);
        assert_eq!(requests[1].body["grant_type"], DEVICE_GRANT_TYPE);
    }

    #[test_log::test(switchy_async::test)]
    async fn refreshes_send_the_refresh_token() {
        let transport = FakeTransport::answering(vec![
            Ok(TransportResponse::new(
                200,
                r#"{"access_token":"new","expires_in":3599}"#,
            )),
            Ok(TransportResponse::new(
                400,
                r#"{"error":"invalid_grant","error_description":"Bad Request"}"#,
            )),
        ]);
        let client = client(transport.clone());

        assert_eq!(client.refresh("rt").await.unwrap().access_token, "new");
        let error = client.refresh("revoked").await.unwrap_err();
        assert!(
            matches!(&error, OAuthError::Token(e) if e.kind() == TokenErrorKind::InvalidGrant),
            "{error:?}"
        );
        assert!(!error.to_string().contains("revoked"));

        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].body["refresh_token"], "rt");
        assert_eq!(requests[0].body["grant_type"], "refresh_token");
    }

    #[test_log::test(switchy_async::test)]
    async fn unexpected_answers_are_errors() {
        let transport = FakeTransport::answering(vec![
            Ok(TransportResponse::new(503, "Service Unavailable")),
            Ok(TransportResponse::new(200, "not json")),
            Ok(TransportResponse::new(200, r#"{"user_code":"x"}"#)),
            Err(TransportError::new("connection refused")),
        ]);
        let client = client(transport);

        assert!(matches!(
            client.device_code().await,
            Err(OAuthError::Status { status: 503 })
        ));
        assert!(matches!(
            client.device_code().await,
            Err(OAuthError::InvalidResponse(_))
        ));
        assert!(matches!(
            client.device_code().await,
            Err(OAuthError::InvalidResponse(_))
        ));
        assert!(matches!(
            client.device_code().await,
            Err(OAuthError::Transport(_))
        ));
    }

    #[test]
    fn the_default_client_is_the_tv_client_and_hides_its_secret() {
        let config = OAuthClientConfig::default();
        assert_eq!(config.base_url, DEFAULT_BASE_URL);
        assert_eq!(config.client_id, TV_CLIENT_ID);
        let debug = format!("{config:?}");
        assert!(!debug.contains(TV_CLIENT_SECRET), "{debug}");
        let client = OAuthClient::http(Duration::from_secs(5));
        assert_eq!(client.config(), &OAuthClientConfig::default());
    }

    #[test]
    fn device_ids_are_random_v4_uuids() {
        let (a, b) = (device_id(), device_id());
        assert_ne!(a, b);
        for id in [a, b] {
            let parts = id.split('-').map(str::len).collect::<Vec<_>>();
            assert_eq!(parts, [8, 4, 4, 4, 12], "{id}");
            assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
        }
    }
}
