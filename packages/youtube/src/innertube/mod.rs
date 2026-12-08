//! A native `InnerTube` client: `YouTube`'s own JSON API
//! (`youtubei/v1/*`), as the web client (`WEB`) calls it.
//!
//! [`InnerTubeClient`] searches, browses channels and playlists, reads watch
//! pages and player metadata, and reads a signed-in account's feeds (liked
//! videos, subscriptions, playlists). It never resolves streams: the web
//! client's `player` responses only carry SABR streams (spec/youtube Phase
//! 0), so playable URLs come from the stream extractor.
//!
//! * Context: the `WEB` client name and version, `hl`/`gl`, and the
//!   session's `visitorData` (bootstrapped from the first response and
//!   persisted through a [`visitor::VisitorDataStore`])
//! * Auth: with a cookie jar, every request carries the jar's `Cookie`
//!   header and a `SAPISIDHASH` `Authorization` header; with an OAuth token,
//!   a `Bearer` `Authorization` header. A [`auth::CredentialSource`] gives
//!   them per request ([`auth`])
//! * Pacing: requests are spaced by the configured interval, and `429`s are
//!   retried with backoff ([`pacing`])
//! * Paging: continuation tokens are mapped onto `moosicbox_paging`, and
//!   search results, channel tabs, and playlists keep their cursors for a
//!   while, so a later window continues from the last token instead of
//!   walking the list again ([`paging`])
//! * OAuth: the bearer token comes from the TV client's device flow. Account
//!   requests (liked videos, subscriptions, the account's playlists, and
//!   playlists) try the `WEB` client and, when it rejects the token, the
//!   `TVHTML5` client ([`parse::tv`]); the one that works is remembered
//!   through the [`auth::CredentialSource`]. Other requests the web client
//!   rejects the token for go out without it: they don't need an account.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, UNIX_EPOCH},
};

use moosicbox_paging::PagingResult;
use moosicbox_video_models::{ChannelAbout, ChannelSort};
use moosicbox_youtube_models::{
    auth::AccountClient,
    config::PacingConfig,
    innertube::{
        CHANNEL_SEARCH_PARAMS, ChannelPage, ChannelTab, ChannelTabParams as _, Guide, ItemsPage,
        PlayerResponse, PlaylistPage, SearchFilter, SearchItem, SearchResults, WatchPage,
        YoutubeAccount, YtChannel, YtChannelRef, YtPlaylist, YtSortChip, YtVideo,
    },
};
use serde_json::{Value, json};
use thiserror::Error;

use self::{
    auth::{
        CookieJar, CredentialSource, Credentials, ResponseReport, SessionSignal, StaticCredentials,
    },
    pacing::{Pacer, RetryPolicy, RuntimeSleeper, Sleeper},
    paging::{CursorCache, CursorKey, NextPage, cached_paged, paged},
    parse::ParseError,
    transport::{HttpTransport, Transport, TransportError, TransportRequest},
    visitor::VisitorDataStore,
};

pub mod auth;
pub mod convert;
pub mod cookies;
pub mod pacing;
pub mod paging;
pub mod parse;
pub mod transport;
pub mod visitor;

/// The web client's `clientName`.
pub const WEB_CLIENT_NAME: &str = "WEB";

/// The web client's numeric id (`X-YouTube-Client-Name`).
pub const WEB_CLIENT_ID: &str = "1";

/// The web client version sent by default (the one the Phase 0 fixtures were
/// captured with).
pub const DEFAULT_CLIENT_VERSION: &str = "2.20261203.03.00";

/// Where the endpoints are.
pub const DEFAULT_BASE_URL: &str = "https://www.youtube.com/youtubei/v1";

/// The origin requests claim, and sign with when cookied.
pub const ORIGIN: &str = "https://www.youtube.com";

/// The browser `User-Agent` requests carry.
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// The language `player` requests always use: its playability reasons are
/// classified by their (English) wording.
const PLAYER_HL: &str = "en";

/// The client identity every request's `context.client` carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientContext {
    /// `clientName` (`WEB`).
    pub client_name: String,
    /// The client's numeric id, sent as `X-YouTube-Client-Name` (`1`).
    pub client_id: String,
    /// `clientVersion`.
    pub client_version: String,
    /// The interface language (`en`).
    pub hl: String,
    /// The country (`US`): decides region locks and localized results.
    pub gl: String,
    /// The `User-Agent` header.
    pub user_agent: String,
}

impl Default for ClientContext {
    fn default() -> Self {
        Self {
            client_name: WEB_CLIENT_NAME.to_string(),
            client_id: WEB_CLIENT_ID.to_string(),
            client_version: DEFAULT_CLIENT_VERSION.to_string(),
            hl: "en".to_string(),
            gl: "US".to_string(),
            user_agent: DEFAULT_USER_AGENT.to_string(),
        }
    }
}

impl ClientContext {
    /// The TV client (`TVHTML5`), in English for the US: what an OAuth
    /// sign-in's account requests fall back to.
    #[must_use]
    pub fn tv() -> Self {
        Self {
            client_name: parse::tv::TV_CLIENT_NAME.to_string(),
            client_id: parse::tv::TV_CLIENT_ID.to_string(),
            client_version: parse::tv::DEFAULT_TV_CLIENT_VERSION.to_string(),
            user_agent: parse::tv::TV_USER_AGENT.to_string(),
            ..Self::default()
        }
    }
}

/// Why an `InnerTube` request failed.
#[derive(Debug, Error)]
pub enum InnerTubeError {
    /// The request never got a response.
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// `YouTube` kept answering `429 Too Many Requests`.
    #[error("YouTube rate limited the request (gave up after {retries} retries)")]
    RateLimited {
        /// How many times the request was retried.
        retries: u32,
    },
    /// The credentials couldn't be had (an unreadable cookie file, an OAuth
    /// token that can't be refreshed).
    #[error("YouTube credentials: {0}")]
    Credentials(#[from] auth::CredentialsError),
    /// The request needs a signed-in account (no cookies, or cookies `YouTube`
    /// no longer accepts).
    #[error("This YouTube request needs a signed-in account")]
    NotSignedIn,
    /// `YouTube` answered with an error status.
    #[error("YouTube answered HTTP {status}{}", message.as_ref().map(|m| format!(": {m}")).unwrap_or_default())]
    Http {
        /// The HTTP status.
        status: u16,
        /// The error message of `YouTube`'s error body.
        message: Option<String>,
    },
    /// The response body isn't JSON.
    #[error("YouTube's response isn't JSON: {0}")]
    InvalidJson(String),
    /// The response doesn't have the endpoint's shape, or is an error alert.
    #[error(transparent)]
    Parse(#[from] ParseError),
}

/// Configures an [`InnerTubeClient`].
pub struct InnerTubeClientBuilder {
    transport: Option<Arc<dyn Transport>>,
    sleeper: Arc<dyn Sleeper>,
    context: ClientContext,
    tv_context: ClientContext,
    base_url: String,
    credentials: Arc<dyn CredentialSource>,
    has_cookies: bool,
    visitor_data: Option<String>,
    visitor_store: Option<Arc<dyn VisitorDataStore>>,
    min_request_interval: Duration,
    retry: RetryPolicy,
    timeout: Duration,
    cursors: Option<CursorCache>,
}

impl Default for InnerTubeClientBuilder {
    fn default() -> Self {
        Self {
            transport: None,
            sleeper: Arc::new(RuntimeSleeper),
            context: ClientContext::default(),
            tv_context: ClientContext::tv(),
            base_url: DEFAULT_BASE_URL.to_string(),
            credentials: Arc::new(StaticCredentials::default()),
            has_cookies: false,
            visitor_data: None,
            visitor_store: None,
            min_request_interval: moosicbox_youtube_models::config::DEFAULT_MIN_REQUEST_INTERVAL,
            retry: RetryPolicy::default(),
            timeout: HttpTransport::DEFAULT_TIMEOUT,
            cursors: None,
        }
    }
}

impl InnerTubeClientBuilder {
    /// Sends requests through `transport` instead of `switchy_http`.
    #[must_use]
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Waits (pacing and backoff) through `sleeper` instead of the runtime's
    /// timer.
    #[must_use]
    pub fn sleeper(mut self, sleeper: Arc<dyn Sleeper>) -> Self {
        self.sleeper = sleeper;
        self
    }

    /// The client identity (name, version, `hl`, `gl`, `User-Agent`).
    #[must_use]
    pub fn context(mut self, context: ClientContext) -> Self {
        self.context = context;
        self
    }

    /// The TV client identity an OAuth sign-in's account requests fall back
    /// to ([`ClientContext::tv`]); `hl` and `gl` come from
    /// [`Self::context`].
    #[must_use]
    pub fn tv_context(mut self, context: ClientContext) -> Self {
        self.tv_context = context;
        self
    }

    /// The endpoints' base URL (`https://www.youtube.com/youtubei/v1`).
    #[must_use]
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Signs requests in with `cookies` (or anonymous with `None`).
    #[must_use]
    pub fn cookies(mut self, cookies: Option<CookieJar>) -> Self {
        self.has_cookies = cookies.is_some();
        self.credentials = Arc::new(StaticCredentials(
            cookies.map_or(Credentials::Anonymous, Credentials::Cookies),
        ));
        self
    }

    /// Signs each request in with what `source` gives at the time (cookies,
    /// an OAuth token, or nothing), such as the provider's configured auth
    /// mode.
    #[must_use]
    pub fn credentials(mut self, source: Arc<dyn CredentialSource>) -> Self {
        self.has_cookies = false;
        self.credentials = source;
        self
    }

    /// Starts the session with `visitor_data` (otherwise it is loaded from the
    /// store, or `YouTube` assigns one).
    #[must_use]
    pub fn visitor_data(mut self, visitor_data: Option<String>) -> Self {
        self.visitor_data = visitor_data;
        self
    }

    /// Loads and saves the session's `visitorData` in `store`.
    #[must_use]
    pub fn visitor_store(mut self, store: Arc<dyn VisitorDataStore>) -> Self {
        self.visitor_store = Some(store);
        self
    }

    /// Paces requests and retries `429`s as `pacing` says.
    #[must_use]
    pub const fn pacing(mut self, pacing: PacingConfig) -> Self {
        self.min_request_interval = pacing.min_request_interval;
        self.retry = RetryPolicy {
            max_retries: pacing.max_retries,
            ..self.retry
        };
        self
    }

    /// Retries `429`s with `retry`.
    #[must_use]
    pub const fn retry_policy(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// The per-request timeout of the default `switchy_http` transport.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Keeps lists' cursors in `cursors` instead of a
    /// [`CursorCache::default`] (10 minutes, 256 lists).
    #[must_use]
    pub fn cursor_cache(mut self, cursors: CursorCache) -> Self {
        self.cursors = Some(cursors);
        self
    }

    /// Builds the client.
    ///
    /// # Errors
    ///
    /// * If no transport was given and the HTTP client can't be built
    pub fn build(self) -> Result<InnerTubeClient, TransportError> {
        let transport = match self.transport {
            Some(transport) => transport,
            None => Arc::new(HttpTransport::new(self.timeout)?),
        };
        let loaded = self.visitor_data.is_some() || self.visitor_store.is_none();
        let tv_context = ClientContext {
            hl: self.context.hl.clone(),
            gl: self.context.gl.clone(),
            ..self.tv_context
        };
        Ok(InnerTubeClient {
            inner: Arc::new(Inner {
                transport,
                sleeper: self.sleeper,
                context: self.context,
                tv_context,
                base_url: self.base_url.trim_end_matches('/').to_string(),
                credentials: self.credentials,
                has_cookies: self.has_cookies,
                visitor: Mutex::new(VisitorState {
                    value: self.visitor_data,
                    loaded,
                }),
                visitor_store: self.visitor_store,
                pacer: Pacer::new(self.min_request_interval),
                retry: self.retry,
                cursors: self.cursors.unwrap_or_default(),
            }),
        })
    }
}

#[derive(Debug)]
struct VisitorState {
    value: Option<String>,
    /// Whether the store was read (or needn't be).
    loaded: bool,
}

struct Inner {
    transport: Arc<dyn Transport>,
    sleeper: Arc<dyn Sleeper>,
    context: ClientContext,
    tv_context: ClientContext,
    base_url: String,
    credentials: Arc<dyn CredentialSource>,
    has_cookies: bool,
    visitor: Mutex<VisitorState>,
    visitor_store: Option<Arc<dyn VisitorDataStore>>,
    pacer: Pacer,
    retry: RetryPolicy,
    cursors: CursorCache,
}

/// A native `InnerTube` client. Cheap to clone: clones share the session
/// (`visitorData`, pacing).
#[derive(Clone)]
pub struct InnerTubeClient {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for InnerTubeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InnerTubeClient")
            .field("context", &self.inner.context)
            .field("tv_context", &self.inner.tv_context)
            .field("base_url", &self.inner.base_url)
            .field("has_cookies", &self.inner.has_cookies)
            .finish_non_exhaustive()
    }
}

/// The current Unix time in seconds (`switchy_time`).
fn unix_now() -> u64 {
    switchy_time::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// What a successful response says about the session it was signed in
/// with: signed in or out as its `responseContext` says, else whether it
/// asks to sign in (`LOGIN_REQUIRED`).
fn session_signal(response: &Value) -> SessionSignal {
    match parse::session_state(response) {
        Some(true) => SessionSignal::SignedIn,
        Some(false) => SessionSignal::SignedOut,
        None if parse::is_login_required(response) => SessionSignal::LoginRequired,
        None => SessionSignal::Unknown,
    }
}

/// Whether `error` is `YouTube` rejecting a request's credentials: `401`, or
/// a `400` or `403` (what a client answers a token it doesn't take).
const fn rejects_token(error: &InnerTubeError) -> bool {
    matches!(
        error,
        InnerTubeError::NotSignedIn
            | InnerTubeError::Http {
                status: 400 | 403,
                ..
            }
    )
}

/// Whether an account page answered signed out: the response says so, or
/// it is a sign-in prompt instead of the page.
fn is_signed_out_answer(response: &Value) -> bool {
    parse::is_signed_out(response) || parse::is_sign_in_prompt(response)
}

/// What one request (with its `429` retries) came to.
struct Exchange {
    result: Result<Value, InnerTubeError>,
    /// What the last response said about the session.
    session: SessionSignal,
}

impl Exchange {
    const fn failed(error: InnerTubeError) -> Self {
        Self {
            result: Err(error),
            session: SessionSignal::Unknown,
        }
    }
}

/// `YouTube`'s error message from an error body
/// (`{"error": {"message": …}}`).
fn error_message(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .get("error")?
        .get("message")?
        .as_str()
        .map(ToString::to_string)
}

impl InnerTubeClient {
    /// A builder with the defaults: `switchy_http`, the `WEB` client in
    /// English for the US, anonymous, 100 ms between requests, 3 retries.
    #[must_use]
    pub fn builder() -> InnerTubeClientBuilder {
        InnerTubeClientBuilder::default()
    }

    /// The client identity.
    #[must_use]
    pub fn context(&self) -> &ClientContext {
        &self.inner.context
    }

    /// Whether the client was built with a fixed cookie jar
    /// ([`InnerTubeClientBuilder::cookies`]).
    #[must_use]
    pub fn has_cookies(&self) -> bool {
        self.inner.has_cookies
    }

    /// The lists' cursors this client keeps (see [`paging`]). Clear it
    /// when the session changes: a signed-in session's lists (a private
    /// playlist) aren't another's.
    #[must_use]
    pub fn cursors(&self) -> &CursorCache {
        &self.inner.cursors
    }

    /// The session's current `visitorData`.
    #[must_use]
    pub fn visitor_data(&self) -> Option<String> {
        self.inner
            .visitor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .value
            .clone()
    }

    /// Loads the stored `visitorData` on first use.
    async fn load_visitor_data(&self) {
        let needs_load = !self
            .inner
            .visitor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .loaded;
        if !needs_load {
            return;
        }
        let stored = match &self.inner.visitor_store {
            Some(store) => store.load().await.unwrap_or_else(|e| {
                log::warn!("Failed to load the InnerTube visitorData: {e}");
                None
            }),
            None => None,
        };
        let mut state = self
            .inner
            .visitor
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !state.loaded {
            state.loaded = true;
            if state.value.is_none() {
                state.value = stored;
            }
        }
    }

    /// Keeps (and saves) the `visitorData` a response assigns: a new
    /// `responseContext.visitorData`, or the tracked one while the session has
    /// none.
    async fn take_visitor_data(&self, response: &Value) {
        let assigned = response
            .get("responseContext")
            .and_then(|context| context.get("visitorData"))
            .and_then(Value::as_str)
            .filter(|data| !data.is_empty())
            .map(ToString::to_string);
        let new = {
            let mut state = self
                .inner
                .visitor
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let new = match assigned {
                Some(assigned) if state.value.as_deref() != Some(assigned.as_str()) => {
                    Some(assigned)
                }
                None if state.value.is_none() => parse::visitor_data(response),
                Some(_) | None => None,
            };
            if let Some(new) = &new {
                state.value = Some(new.clone());
            }
            new
        };
        if let (Some(new), Some(store)) = (new, &self.inner.visitor_store) {
            log::debug!("InnerTube assigned a new visitorData");
            if let Err(e) = store.save(&new).await {
                log::warn!("Failed to save the InnerTube visitorData: {e}");
            }
        }
    }

    /// Makes sure the session has a `visitorData`: the stored one, or one
    /// `YouTube` assigns to a `guide` request. Returns it.
    ///
    /// # Errors
    ///
    /// * If the bootstrap request fails
    pub async fn bootstrap_visitor_data(&self) -> Result<Option<String>, InnerTubeError> {
        self.load_visitor_data().await;
        if self.visitor_data().is_none() {
            self.post("guide", json!({})).await?;
        }
        Ok(self.visitor_data())
    }

    /// The context of `client`.
    fn context_of(&self, client: AccountClient) -> &ClientContext {
        match client {
            AccountClient::Web => &self.inner.context,
            AccountClient::Tv => &self.inner.tv_context,
        }
    }

    /// The request for `endpoint` with `body` plus `client`'s context.
    fn request(
        &self,
        endpoint: &str,
        mut body: Value,
        hl: Option<&str>,
        client: AccountClient,
        credentials: &Credentials,
    ) -> TransportRequest {
        let context = self.context_of(client);
        let visitor_data = self.visitor_data();
        let hl = hl.unwrap_or(&context.hl);
        let mut client = json!({
            "clientName": context.client_name,
            "clientVersion": context.client_version,
            "hl": hl,
            "gl": context.gl,
        });
        if let Some(visitor_data) = &visitor_data {
            client["visitorData"] = json!(visitor_data);
        }
        body["context"] = json!({
            "client": client,
            "user": {"lockedSafetyMode": false},
        });

        let mut headers = std::collections::BTreeMap::from([
            ("Content-Type".to_string(), "application/json".to_string()),
            ("User-Agent".to_string(), context.user_agent.clone()),
            ("Accept-Language".to_string(), format!("{hl},en;q=0.9")),
            ("Origin".to_string(), ORIGIN.to_string()),
            (
                "X-YouTube-Client-Name".to_string(),
                context.client_id.clone(),
            ),
            (
                "X-YouTube-Client-Version".to_string(),
                context.client_version.clone(),
            ),
        ]);
        if let Some(visitor_data) = visitor_data {
            headers.insert("X-Goog-Visitor-Id".to_string(), visitor_data);
        }
        credentials.apply(
            &mut headers,
            ORIGIN,
            CookieJar::YOUTUBE_HOST,
            &format!("/youtubei/v1/{endpoint}"),
            unix_now(),
        );
        TransportRequest {
            url: format!("{}/{endpoint}?prettyPrint=false", self.inner.base_url),
            headers,
            body,
        }
    }

    /// Posts `body` to `endpoint`, pacing it and retrying `429`s.
    async fn post(&self, endpoint: &str, body: Value) -> Result<Value, InnerTubeError> {
        self.post_with(endpoint, body, None).await
    }

    /// Posts a request that doesn't need an account, signed in as the
    /// credential source says. A bearer token the web client rejects (or is
    /// known to reject: the account requests went to the TV client) isn't
    /// sent: the request goes out without it. Only a signed-in answer to a
    /// bearer request is reported: one that ignores the token says nothing
    /// about it.
    async fn post_with(
        &self,
        endpoint: &str,
        body: Value,
        hl: Option<&str>,
    ) -> Result<Value, InnerTubeError> {
        self.load_visitor_data().await;
        let credentials = self.inner.credentials.credentials().await?;
        if !matches!(credentials, Credentials::Bearer(_)) {
            return self
                .exchange(endpoint, &body, hl, AccountClient::Web, &credentials)
                .await
                .result;
        }
        if self.inner.credentials.account_client().await == Some(AccountClient::Tv) {
            return self.without_token(endpoint, &body, hl).await;
        }
        let exchange = self
            .exchange(endpoint, &body, hl, AccountClient::Web, &credentials)
            .await;
        if exchange.result.as_ref().is_err_and(rejects_token) {
            log::debug!("The web client rejected the OAuth token for {endpoint}");
            return self.without_token(endpoint, &body, hl).await;
        }
        self.report_signed_in(exchange.session).await;
        exchange.result
    }

    /// Posts `body` to `endpoint` as the web client without credentials.
    async fn without_token(
        &self,
        endpoint: &str,
        body: &Value,
        hl: Option<&str>,
    ) -> Result<Value, InnerTubeError> {
        self.exchange(
            endpoint,
            body,
            hl,
            AccountClient::Web,
            &Credentials::Anonymous,
        )
        .await
        .result
    }

    /// Posts `body` to `endpoint` as `client`, signed in as the credential
    /// source says (a TV page's continuation goes to the TV client).
    async fn post_as(
        &self,
        endpoint: &str,
        body: Value,
        client: AccountClient,
    ) -> Result<Value, InnerTubeError> {
        self.load_visitor_data().await;
        let credentials = self.inner.credentials.credentials().await?;
        let exchange = self
            .exchange(endpoint, &body, None, client, &credentials)
            .await;
        if matches!(credentials, Credentials::Bearer(_)) {
            self.report_signed_in(exchange.session).await;
        }
        exchange.result
    }

    /// Tells the credential source a bearer request was answered signed in.
    async fn report_signed_in(&self, session: SessionSignal) {
        if session == SessionSignal::SignedIn {
            self.inner
                .credentials
                .report(ResponseReport {
                    cookie_changes: vec![],
                    session,
                })
                .await;
        }
    }

    /// One request to `endpoint` as `client`, signed in with `credentials`,
    /// paced, with `429`s retried. Every response to a cookie request is
    /// reported (its rotated cookies and session) at once; a bearer
    /// request's session is left to the caller, who knows whether the
    /// client that answered is the one that counts.
    async fn exchange(
        &self,
        endpoint: &str,
        body: &Value,
        hl: Option<&str>,
        client: AccountClient,
        credentials: &Credentials,
    ) -> Exchange {
        let sleeper = &*self.inner.sleeper;
        let retry = self.inner.retry;
        let mut attempt = 0;
        loop {
            self.inner.pacer.wait(sleeper).await;
            let request = self.request(endpoint, body.clone(), hl, client, credentials);
            log::trace!("InnerTube {endpoint} request as {client}");
            let response = match self.inner.transport.post(request).await {
                Ok(response) => response,
                Err(e) => return Exchange::failed(e.into()),
            };
            let json = (200..=299)
                .contains(&response.status)
                .then(|| serde_json::from_str::<Value>(&response.body));
            let session = match &json {
                Some(Ok(json)) => session_signal(json),
                _ if response.status == 401 => SessionSignal::SignedOut,
                _ => SessionSignal::Unknown,
            };
            if let Credentials::Cookies(_) = credentials {
                self.report_cookies(endpoint, &response, session).await;
            }
            let result = match (response.status, json) {
                (_, Some(json)) => match json {
                    Ok(json) => {
                        self.take_visitor_data(&json).await;
                        Ok(json)
                    }
                    Err(e) => Err(InnerTubeError::InvalidJson(e.to_string())),
                },
                (429, None) if attempt < retry.max_retries => {
                    let delay = retry.delay(attempt, response.header("Retry-After"));
                    attempt += 1;
                    log::debug!(
                        "InnerTube {endpoint} was rate limited; retry {attempt}/{} in {delay:?}",
                        retry.max_retries
                    );
                    sleeper.sleep(delay).await;
                    continue;
                }
                (429, None) => Err(InnerTubeError::RateLimited { retries: attempt }),
                (401, None) => Err(InnerTubeError::NotSignedIn),
                (status, None) => Err(InnerTubeError::Http {
                    status,
                    message: error_message(&response.body),
                }),
            };
            return Exchange { result, session };
        }
    }

    /// Tells the credential source what a response to a cookie request
    /// said: the cookies its `Set-Cookie` headers rotate and the session
    /// `signal`.
    async fn report_cookies(
        &self,
        endpoint: &str,
        response: &transport::TransportResponse,
        session: SessionSignal,
    ) {
        let path = format!("/youtubei/v1/{endpoint}");
        let now = unix_now();
        let cookie_changes = response
            .set_cookies
            .iter()
            .filter_map(|header| {
                cookies::parse_set_cookie(header, CookieJar::YOUTUBE_HOST, &path, now)
            })
            .collect::<Vec<_>>();
        if !cookie_changes.is_empty() {
            log::debug!(
                "InnerTube {endpoint}: YouTube changed {} cookie(s)",
                cookie_changes.len()
            );
        }
        self.inner
            .credentials
            .report(ResponseReport {
                cookie_changes,
                session,
            })
            .await;
    }

    /// An account request: `browse` of `browse_id` (the web client's) or
    /// `tv_browse_id` (the TV client's), answering the response and the
    /// client that answered it. Signed-out answers are
    /// [`InnerTubeError::NotSignedIn`], unless the page is `public` (a
    /// playlist anyone may see, or one of the account's).
    ///
    /// With a bearer token, the client that worked last (or `WEB`) is tried
    /// first, then the other one when it rejects the token (an auth error
    /// status, a `404`, or a signed-out answer). The client that answers
    /// signed in is remembered and its answer reported. When both reject it
    /// and the TV client (the token's own) said so outright (`401` or a
    /// signed-out answer), the sign-in is reported signed out; a `400` or
    /// `404` from both is the page, not the token (a playlist that doesn't
    /// exist answers that to everyone), and says nothing about the sign-in.
    /// Either way a `public` page is then fetched without the token.
    async fn account_browse(
        &self,
        browse_id: &str,
        tv_browse_id: &str,
        public: bool,
    ) -> Result<(Value, AccountClient), InnerTubeError> {
        self.load_visitor_data().await;
        let credentials = self.inner.credentials.credentials().await?;
        let body = |client| {
            json!({"browseId": match client {
                AccountClient::Web => browse_id,
                AccountClient::Tv => tv_browse_id,
            }})
        };
        if !matches!(credentials, Credentials::Bearer(_)) {
            let response = self
                .exchange(
                    "browse",
                    &body(AccountClient::Web),
                    None,
                    AccountClient::Web,
                    &credentials,
                )
                .await
                .result?;
            if !public && is_signed_out_answer(&response) {
                return Err(InnerTubeError::NotSignedIn);
            }
            return Ok((response, AccountClient::Web));
        }

        let first = self
            .inner
            .credentials
            .account_client()
            .await
            .unwrap_or(AccountClient::Web);
        // What the TV client answered, when it rejected the request
        let mut tv_rejection = None;
        for client in [first, first.other()] {
            let exchange = self
                .exchange("browse", &body(client), None, client, &credentials)
                .await;
            let rejected = match &exchange.result {
                Ok(response) => is_signed_out_answer(response),
                Err(error) => {
                    rejects_token(error)
                        || matches!(error, InnerTubeError::Http { status: 404, .. })
                }
            };
            if rejected {
                log::debug!("The {client} client rejected the OAuth token for {browse_id}");
                if client == AccountClient::Tv {
                    tv_rejection = Some(exchange.result);
                }
                continue;
            }
            let response = exchange.result?;
            self.inner.credentials.account_client_works(client).await;
            self.report_signed_in(exchange.session).await;
            return Ok((response, client));
        }
        let token_rejected = matches!(
            tv_rejection,
            Some(Ok(_) | Err(InnerTubeError::NotSignedIn)) | None
        );
        if token_rejected {
            log::warn!("YouTube rejected the OAuth token on both the web and the TV client");
            self.inner
                .credentials
                .report(ResponseReport {
                    cookie_changes: vec![],
                    session: SessionSignal::SignedOut,
                })
                .await;
        } else {
            log::debug!("Neither client could browse {browse_id}: not a sign-in problem");
        }
        if public {
            let response = self
                .without_token("browse", &body(AccountClient::Web), None)
                .await?;
            return Ok((response, AccountClient::Web));
        }
        match tv_rejection {
            Some(Err(error)) if !token_rejected => Err(error),
            _ => Err(InnerTubeError::NotSignedIn),
        }
    }

    // -- Search ---------------------------------------------------------------

    /// Searches for `query`.
    ///
    /// # Errors
    ///
    /// * If the request fails or the response isn't a search response
    pub async fn search(
        &self,
        query: &str,
        filter: SearchFilter,
    ) -> Result<SearchResults, InnerTubeError> {
        let mut body = json!({"query": query});
        if let Some(params) = filter.params() {
            body["params"] = json!(params);
        }
        Ok(parse::search(&self.post("search", body).await?)?)
    }

    /// The search page a continuation token names.
    ///
    /// # Errors
    ///
    /// * If the request fails
    pub async fn search_continuation(
        &self,
        token: &str,
    ) -> Result<ItemsPage<SearchItem>, InnerTubeError> {
        Ok(parse::continuation(
            &self.post("search", json!({"continuation": token})).await?,
        ))
    }

    /// The `offset`/`limit` window of the results for `query`.
    ///
    /// # Errors
    ///
    /// * If a request fails
    pub async fn search_paged(
        &self,
        query: &str,
        filter: SearchFilter,
        offset: u32,
        limit: u32,
    ) -> PagingResult<SearchItem, InnerTubeError> {
        let key = CursorKey::new("search", query, filter.params());
        let first = || async move {
            let first = self.search(query, filter).await?.page;
            let client = self.clone();
            let next: NextPage<SearchItem> = Arc::new(move |token| {
                let client = client.clone();
                Box::pin(async move { client.search_continuation(&token).await })
            });
            Ok((first, next))
        };
        cached_paged(&self.inner.cursors, key, first, offset, limit).await
    }

    // -- Channels -------------------------------------------------------------

    /// A channel's `tab`: the channel and the tab's first page (see
    /// [`parse::channel`]).
    ///
    /// What the page says besides the tab's items is kept for a while in
    /// the cursor cache: the home page itself ([`Self::channel_home`]), and
    /// a tab's sort chips ([`Self::channel_sorts`]).
    ///
    /// # Errors
    ///
    /// * If the request fails or the response doesn't describe a channel
    pub async fn channel(
        &self,
        channel_id: &str,
        tab: ChannelTab,
    ) -> Result<ChannelPage, InnerTubeError> {
        let response = self
            .post(
                "browse",
                json!({"browseId": channel_id, "params": tab.params()}),
            )
            .await?;
        let page = parse::channel(&response, tab)?;
        self.keep_channel_page(channel_id, tab, &page);
        Ok(page)
    }

    /// Keeps what a channel tab's page says besides its items.
    fn keep_channel_page(&self, channel_id: &str, tab: ChannelTab, page: &ChannelPage) {
        let key = channel_key(channel_id, tab);
        if tab == ChannelTab::Home {
            self.inner.cursors.keep(key.clone(), page.clone());
        }
        self.inner.cursors.keep(
            key,
            TabSorts {
                owner: channel_ref(&page.channel),
                chips: page.sorts.clone(),
            },
        );
    }

    /// A channel's home page: the channel, its tabs, shelves, and its
    /// about's token. Kept for a while once fetched (by this or by
    /// [`Self::channel`]), so the channel's page asks for it once.
    ///
    /// # Errors
    ///
    /// * If the request fails or the response doesn't describe a channel
    pub async fn channel_home(&self, channel_id: &str) -> Result<ChannelPage, InnerTubeError> {
        if let Some(page) = self
            .inner
            .cursors
            .value::<ChannelPage>(&channel_key(channel_id, ChannelTab::Home))
        {
            return Ok(page);
        }
        self.channel(channel_id, ChannelTab::Home).await
    }

    /// A channel tab's sort chips, and the channel they sort the items of:
    /// kept from the tab's page, else fetched with it (and its list's
    /// cursor cached, so the list starts from it).
    async fn tab_sorts(
        &self,
        channel_id: &str,
        tab: ChannelTab,
    ) -> Result<TabSorts, InnerTubeError> {
        if let Some(sorts) = self
            .inner
            .cursors
            .value::<TabSorts>(&channel_key(channel_id, tab))
        {
            return Ok(sorts);
        }
        // The tab's list in its own order, so its first page is cached too:
        // fetching it keeps its sorts
        self.tab_paged(channel_id, tab, 0, 0).await?;
        self.inner
            .cursors
            .value::<TabSorts>(&channel_key(channel_id, tab))
            .ok_or(InnerTubeError::Parse(ParseError::Missing {
                endpoint: "browse",
                what: "channel tab",
            }))
    }

    /// The orders a channel's `tab` can be sorted in (its chips): none on
    /// the home page, nor on a tab without chips.
    ///
    /// # Errors
    ///
    /// * If the tab's page can't be fetched
    pub async fn channel_sorts(
        &self,
        channel_id: &str,
        tab: ChannelTab,
    ) -> Result<Vec<ChannelSort>, InnerTubeError> {
        if tab == ChannelTab::Home {
            return Ok(vec![]);
        }
        Ok(self
            .tab_sorts(channel_id, tab)
            .await?
            .chips
            .iter()
            .map(|chip| chip.sort)
            .collect())
    }

    /// A channel's about (see [`parse::channel_about`]), from the token its
    /// home page's header has. `None` when the channel has no about.
    ///
    /// # Errors
    ///
    /// * If the home page or the about can't be fetched
    pub async fn channel_about(
        &self,
        channel_id: &str,
    ) -> Result<Option<ChannelAbout>, InnerTubeError> {
        let Some(token) = self.channel_home(channel_id).await?.about_continuation else {
            log::debug!("The channel {channel_id} has no about");
            return Ok(None);
        };
        let response = self.post("browse", json!({"continuation": token})).await?;
        Ok(parse::channel_about(&response))
    }

    /// The channel tab page (or any browse list page) a continuation token
    /// names.
    ///
    /// # Errors
    ///
    /// * If the request fails
    pub async fn browse_continuation(
        &self,
        token: &str,
    ) -> Result<ItemsPage<SearchItem>, InnerTubeError> {
        Ok(parse::continuation(
            &self.post("browse", json!({"continuation": token})).await?,
        ))
    }

    /// The `offset`/`limit` window of a channel tab's items, in the tab's
    /// own order.
    ///
    /// # Errors
    ///
    /// * If a request fails
    pub async fn channel_paged(
        &self,
        channel_id: &str,
        tab: ChannelTab,
        offset: u32,
        limit: u32,
    ) -> PagingResult<SearchItem, InnerTubeError> {
        self.channel_sorted_paged(channel_id, tab, None, offset, limit)
            .await
    }

    /// The `offset`/`limit` window of a channel tab's items sorted as `sort`
    /// says (the tab's own order when `None`).
    ///
    /// A sort is its chip's continuation, which reloads the tab's first page
    /// sorted; its next pages continue from there. Each sort is a list of
    /// its own in the cursor cache.
    ///
    /// # Errors
    ///
    /// * If a request fails
    /// * If the tab has no chip for `sort` ([`ParseError::Missing`])
    pub async fn channel_sorted_paged(
        &self,
        channel_id: &str,
        tab: ChannelTab,
        sort: Option<ChannelSort>,
        offset: u32,
        limit: u32,
    ) -> PagingResult<SearchItem, InnerTubeError> {
        let Some(sort) = sort else {
            return self.tab_paged(channel_id, tab, offset, limit).await;
        };
        let first =
            || async move {
                let sorts = self.tab_sorts(channel_id, tab).await?;
                let chip = sorts.chips.iter().find(|chip| chip.sort == sort).ok_or(
                    ParseError::Missing {
                        endpoint: "browse",
                        what: "sort chip",
                    },
                )?;
                let response = self
                    .post("browse", json!({"continuation": chip.token}))
                    .await?;
                let (mut page, _) = parse::sorted_continuation(&response);
                for item in &mut page.items {
                    parse::fill_channel(item, &sorts.owner, true);
                }
                Ok((page, self.channel_next(Some(sorts.owner), Ok)))
            };
        let key = CursorKey::new(
            "browse",
            channel_id,
            Some(&format!("{}:{sort}", tab.params())),
        );
        cached_paged(&self.inner.cursors, key, first, offset, limit).await
    }

    /// The `offset`/`limit` window of a channel tab's items in its own
    /// order.
    async fn tab_paged(
        &self,
        channel_id: &str,
        tab: ChannelTab,
        offset: u32,
        limit: u32,
    ) -> PagingResult<SearchItem, InnerTubeError> {
        let first = || async move {
            let page = self.channel(channel_id, tab).await?;
            let owner = (tab != ChannelTab::Home).then(|| channel_ref(&page.channel));
            Ok((page.page, self.channel_next(owner, Ok)))
        };
        cached_paged(
            &self.inner.cursors,
            channel_key(channel_id, tab),
            first,
            offset,
            limit,
        )
        .await
    }

    /// The `offset`/`limit` window of what a search of a channel's videos
    /// for `query` finds.
    ///
    /// # Errors
    ///
    /// * If a request fails or the response doesn't describe a channel
    pub async fn channel_search_paged(
        &self,
        channel_id: &str,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> PagingResult<SearchItem, InnerTubeError> {
        let first = || async move {
            let response = self
                .post(
                    "browse",
                    json!({
                        "browseId": channel_id,
                        "params": CHANNEL_SEARCH_PARAMS,
                        "query": query,
                    }),
                )
                .await?;
            let page = parse::channel_search(&response)?;
            let owner = channel_ref(&page.channel);
            Ok((page.page, self.channel_next(Some(owner), Ok)))
        };
        let key = CursorKey::new(
            "browse",
            channel_id,
            Some(&format!("{CHANNEL_SEARCH_PARAMS}:{query}")),
        );
        cached_paged(&self.inner.cursors, key, first, offset, limit).await
    }

    /// The `offset`/`limit` window of a channel's uploads.
    ///
    /// # Errors
    ///
    /// * If a request fails
    pub async fn channel_videos_paged(
        &self,
        channel_id: &str,
        offset: u32,
        limit: u32,
    ) -> PagingResult<YtVideo, InnerTubeError> {
        let first = || async move {
            let page = self.channel(channel_id, ChannelTab::Videos).await?;
            let owner = channel_ref(&page.channel);
            let next = self.channel_next(Some(owner), |page| Ok(only_videos(page)));
            Ok((only_videos(page.page), next))
        };
        cached_paged(
            &self.inner.cursors,
            channel_key(channel_id, ChannelTab::Videos),
            first,
            offset,
            limit,
        )
        .await
    }

    /// The `offset`/`limit` window of a channel's playlists.
    ///
    /// # Errors
    ///
    /// * If a request fails
    pub async fn channel_playlists_paged(
        &self,
        channel_id: &str,
        offset: u32,
        limit: u32,
    ) -> PagingResult<YtPlaylist, InnerTubeError> {
        let first = || async move {
            let page = self.channel(channel_id, ChannelTab::Playlists).await?;
            let owner = channel_ref(&page.channel);
            let next = self.channel_next(Some(owner), |page| Ok(only_playlists(page)));
            Ok((only_playlists(page.page), next))
        };
        cached_paged(
            &self.inner.cursors,
            channel_key(channel_id, ChannelTab::Playlists),
            first,
            offset,
            limit,
        )
        .await
    }

    /// Fetches a channel tab's continuation pages, filling in the channel the
    /// page leaves out (see [`parse::fill_channel`]) and keeping `select`'s
    /// items.
    fn channel_next<T: Send + 'static>(
        &self,
        owner: Option<YtChannelRef>,
        select: fn(ItemsPage<SearchItem>) -> Result<ItemsPage<T>, InnerTubeError>,
    ) -> NextPage<T> {
        let client = self.clone();
        Arc::new(move |token| {
            let client = client.clone();
            let owner = owner.clone();
            Box::pin(async move {
                let mut page = client.browse_continuation(&token).await?;
                if let Some(owner) = &owner {
                    for item in &mut page.items {
                        parse::fill_channel(item, owner, true);
                    }
                }
                select(page)
            })
        })
    }

    /// The next pages of an account list `client` answered: continuations go
    /// to the same client, whose responses `parse` reads.
    fn account_next<T: Send + 'static>(
        &self,
        client: AccountClient,
        select: fn(ItemsPage<SearchItem>) -> ItemsPage<T>,
    ) -> NextPage<T> {
        let inner = self.clone();
        Arc::new(move |token| {
            let inner = inner.clone();
            Box::pin(async move { Ok(select(inner.account_continuation(&token, client).await?)) })
        })
    }

    /// The page of an account list (or a playlist) a continuation token
    /// `client` gave names.
    async fn account_continuation(
        &self,
        token: &str,
        client: AccountClient,
    ) -> Result<ItemsPage<SearchItem>, InnerTubeError> {
        let body = json!({"continuation": token});
        let response = match client {
            AccountClient::Web => self.post("browse", body).await?,
            AccountClient::Tv => self.post_as("browse", body, client).await?,
        };
        Ok(match client {
            AccountClient::Web => parse::continuation(&response),
            AccountClient::Tv => parse::tv::continuation(&response),
        })
    }

    // -- Playlists ------------------------------------------------------------

    /// A playlist and its first page of videos. `playlist_id` is the
    /// playlist's id (`PL…`, `LL`, `WL`), without the browse id's `VL`.
    ///
    /// With a bearer token, a playlist is an account request (it may be the
    /// account's own, private one): the web client, else the TV client.
    ///
    /// # Errors
    ///
    /// * If the request fails
    /// * If `YouTube` says the playlist doesn't exist
    ///   ([`ParseError::Alert`])
    pub async fn playlist(&self, playlist_id: &str) -> Result<PlaylistPage, InnerTubeError> {
        Ok(self.account_playlist(playlist_id, true).await?.0)
    }

    /// A playlist's first page and the client that answered it. Only a
    /// `public` one may answer signed out.
    async fn account_playlist(
        &self,
        playlist_id: &str,
        public: bool,
    ) -> Result<(PlaylistPage, AccountClient), InnerTubeError> {
        let browse_id = format!("VL{playlist_id}");
        let (response, client) = self.account_browse(&browse_id, &browse_id, public).await?;
        let page = match client {
            AccountClient::Web => parse::playlist(&response, playlist_id)?,
            AccountClient::Tv => parse::tv::playlist(&response, playlist_id)?,
        };
        Ok((page, client))
    }

    /// The playlist (or related videos) page a continuation token names.
    ///
    /// # Errors
    ///
    /// * If the request fails
    pub async fn playlist_continuation(
        &self,
        token: &str,
    ) -> Result<ItemsPage<YtVideo>, InnerTubeError> {
        Ok(parse::video_continuation(
            &self.post("browse", json!({"continuation": token})).await?,
        ))
    }

    /// The `offset`/`limit` window of a playlist's videos.
    ///
    /// # Errors
    ///
    /// * If a request fails
    pub async fn playlist_videos_paged(
        &self,
        playlist_id: &str,
        offset: u32,
        limit: u32,
    ) -> PagingResult<YtVideo, InnerTubeError> {
        let first = || async move {
            let (first, client) = self.account_playlist(playlist_id, true).await?;
            Ok((first.page, self.account_next(client, only_videos)))
        };
        let key = CursorKey::new("browse", format!("VL{playlist_id}"), None);
        cached_paged(&self.inner.cursors, key, first, offset, limit).await
    }

    // -- Videos ---------------------------------------------------------------

    /// A video's watch page (`next`): its details, related videos, and, with
    /// `playlist_id`, the playlist panel.
    ///
    /// # Errors
    ///
    /// * If the request fails or the response isn't a watch page
    pub async fn watch(
        &self,
        video_id: &str,
        playlist_id: Option<&str>,
    ) -> Result<WatchPage, InnerTubeError> {
        let mut body = json!({"videoId": video_id});
        if let Some(playlist_id) = playlist_id {
            body["playlistId"] = json!(playlist_id);
        }
        Ok(parse::watch(&self.post("next", body).await?)?)
    }

    /// The related videos page a continuation token names.
    ///
    /// # Errors
    ///
    /// * If the request fails
    pub async fn related_continuation(
        &self,
        token: &str,
    ) -> Result<ItemsPage<YtVideo>, InnerTubeError> {
        Ok(parse::video_continuation(
            &self.post("next", json!({"continuation": token})).await?,
        ))
    }

    /// A video's metadata and playability (`player`). The response carries
    /// no playable streams.
    ///
    /// # Errors
    ///
    /// * If the request fails or the response has no playability status
    pub async fn player(&self, video_id: &str) -> Result<PlayerResponse, InnerTubeError> {
        let response = self
            .post_with(
                "player",
                json!({"videoId": video_id, "contentCheckOk": true, "racyCheckOk": true}),
                Some(PLAYER_HL),
            )
            .await?;
        Ok(parse::player(&response, &self.inner.context.gl)?)
    }

    // -- Account --------------------------------------------------------------

    /// The guide: whether the cookies are signed in, and the subscriptions it
    /// lists.
    ///
    /// # Errors
    ///
    /// * If the request fails or the response has no guide
    pub async fn guide(&self) -> Result<Guide, InnerTubeError> {
        Ok(parse::guide(&self.post("guide", json!({})).await?)?)
    }

    /// The account the session is signed in as (the account menu's name,
    /// handle, and avatar), or `None` when it is signed out.
    ///
    /// # Errors
    ///
    /// * If the request fails
    pub async fn account(&self) -> Result<Option<YoutubeAccount>, InnerTubeError> {
        let response = self.post("account/account_menu", json!({})).await?;
        if parse::is_signed_out(&response) {
            return Ok(None);
        }
        Ok(parse::account(&response))
    }

    /// The account's liked videos (`LL`).
    ///
    /// # Errors
    ///
    /// * [`InnerTubeError::NotSignedIn`] when not signed in
    /// * If the request fails
    pub async fn liked_videos(&self) -> Result<PlaylistPage, InnerTubeError> {
        Ok(self.account_playlist("LL", false).await?.0)
    }

    /// The account's Watch Later list (`WL`).
    ///
    /// # Errors
    ///
    /// * [`InnerTubeError::NotSignedIn`] when not signed in
    /// * If the request fails
    pub async fn watch_later(&self) -> Result<PlaylistPage, InnerTubeError> {
        Ok(self.account_playlist("WL", false).await?.0)
    }

    /// The `offset`/`limit` window of the account's liked videos.
    ///
    /// # Errors
    ///
    /// * [`InnerTubeError::NotSignedIn`] when not signed in
    /// * If a request fails
    pub async fn liked_videos_paged(
        &self,
        offset: u32,
        limit: u32,
    ) -> PagingResult<YtVideo, InnerTubeError> {
        let (first, client) = self.account_playlist("LL", false).await?;
        paged(
            first.page,
            self.account_next(client, only_videos),
            offset,
            limit,
        )
        .await
    }

    /// An account feed's first page (the web client's `browse_id`, or the
    /// TV client's `tv_browse_id`) and the client that answered it.
    async fn account_feed(
        &self,
        browse_id: &str,
        tv_browse_id: &str,
    ) -> Result<(ItemsPage<SearchItem>, AccountClient), InnerTubeError> {
        let (response, client) = self.account_browse(browse_id, tv_browse_id, false).await?;
        let page = match client {
            AccountClient::Web => parse::feed(&response),
            AccountClient::Tv => parse::tv::feed(&response)?,
        };
        Ok((page, client))
    }

    /// The first page of the account's subscribed channels (`FEchannels`, or
    /// the TV client's `FEsubscriptions`).
    ///
    /// # Errors
    ///
    /// * [`InnerTubeError::NotSignedIn`] when not signed in
    /// * If the request fails
    pub async fn subscriptions(&self) -> Result<ItemsPage<YtChannel>, InnerTubeError> {
        Ok(only_channels(
            self.account_feed("FEchannels", "FEsubscriptions").await?.0,
        ))
    }

    /// The `offset`/`limit` window of the account's subscribed channels.
    ///
    /// # Errors
    ///
    /// * [`InnerTubeError::NotSignedIn`] when not signed in
    /// * If a request fails
    pub async fn subscriptions_paged(
        &self,
        offset: u32,
        limit: u32,
    ) -> PagingResult<YtChannel, InnerTubeError> {
        let (first, client) = self.account_feed("FEchannels", "FEsubscriptions").await?;
        paged(
            only_channels(first),
            self.account_next(client, only_channels),
            offset,
            limit,
        )
        .await
    }

    /// The first page of the account's playlists, made or saved
    /// (`FEplaylist_aggregation`).
    ///
    /// # Errors
    ///
    /// * [`InnerTubeError::NotSignedIn`] when not signed in
    /// * If the request fails
    pub async fn user_playlists(&self) -> Result<ItemsPage<YtPlaylist>, InnerTubeError> {
        Ok(only_playlists(
            self.account_feed("FEplaylist_aggregation", "FEplaylist_aggregation")
                .await?
                .0,
        ))
    }

    /// The `offset`/`limit` window of the account's playlists.
    ///
    /// # Errors
    ///
    /// * [`InnerTubeError::NotSignedIn`] when not signed in
    /// * If a request fails
    pub async fn user_playlists_paged(
        &self,
        offset: u32,
        limit: u32,
    ) -> PagingResult<YtPlaylist, InnerTubeError> {
        let (first, client) = self
            .account_feed("FEplaylist_aggregation", "FEplaylist_aggregation")
            .await?;
        paged(
            only_playlists(first),
            self.account_next(client, only_playlists),
            offset,
            limit,
        )
        .await
    }
}

/// The list a channel's `tab` is.
fn channel_key(channel_id: &str, tab: ChannelTab) -> CursorKey {
    CursorKey::new("browse", channel_id, Some(tab.params()))
}

/// A channel tab's sort chips, and the channel whose items they sort.
#[derive(Debug, Clone)]
struct TabSorts {
    owner: YtChannelRef,
    chips: Vec<YtSortChip>,
}

fn channel_ref(channel: &YtChannel) -> YtChannelRef {
    YtChannelRef {
        id: channel.id.clone(),
        name: channel.title.clone(),
        handle: channel.handle.clone(),
        thumbnails: channel.thumbnails.clone(),
    }
}

fn only_videos(page: ItemsPage<SearchItem>) -> ItemsPage<YtVideo> {
    ItemsPage::new(
        page.items
            .into_iter()
            .filter_map(|item| match item {
                SearchItem::Video(video) => Some(video),
                SearchItem::Channel(_) | SearchItem::Playlist(_) => None,
            })
            .collect(),
        page.continuation,
    )
}

fn only_playlists(page: ItemsPage<SearchItem>) -> ItemsPage<YtPlaylist> {
    ItemsPage::new(
        page.items
            .into_iter()
            .filter_map(|item| match item {
                SearchItem::Playlist(playlist) => Some(playlist),
                SearchItem::Video(_) | SearchItem::Channel(_) => None,
            })
            .collect(),
        page.continuation,
    )
}

fn only_channels(page: ItemsPage<SearchItem>) -> ItemsPage<YtChannel> {
    ItemsPage::new(
        page.items
            .into_iter()
            .filter_map(|item| match item {
                SearchItem::Channel(channel) => Some(channel),
                SearchItem::Video(_) | SearchItem::Playlist(_) => None,
            })
            .collect(),
        page.continuation,
    )
}
