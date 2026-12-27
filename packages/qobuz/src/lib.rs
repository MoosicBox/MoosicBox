//! `MoosicBox` Qobuz integration providing client library for the Qobuz music streaming API.
//!
//! This crate implements the [`MusicApi`] trait for Qobuz, enabling access to high-resolution
//! music streaming, user favorites, library management, and search functionality.
//!
//! # Features
//!
//! * `api` - HTTP API endpoints for Qobuz operations (requires actix-web)
//! * `db` - Database persistence for authentication tokens and configuration
//! * `openapi` - `OpenAPI` documentation support
//! * `scan` - Library scanning capabilities
//!
//! # Basic Usage
//!
//! ```rust,no_run
//! # #[cfg(feature = "db")]
//! # {
//! use moosicbox_qobuz::QobuzMusicApi;
//! use switchy::database::profiles::LibraryDatabase;
//!
//! # async fn example(db: LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
//! // Build a Qobuz client with database support
//! let client = QobuzMusicApi::builder()
//!     .with_db(db)
//!     .build()
//!     .await?;
//! # Ok(())
//! # }
//! # }
//! ```
//!
//! # Authentication
//!
//! Use [`user_login`] to authenticate with username and password credentials,
//! which returns an access token for subsequent API calls.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    collections::BTreeMap,
    str::Utf8Error,
    sync::{Arc, LazyLock},
};

use async_recursion::async_recursion;
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose};
use models::{QobuzAlbum, QobuzArtist, QobuzRelease, QobuzSearchResults, QobuzTrack};
use moosicbox_api_auth::{Account, ApiAuth};
use moosicbox_files::get_content_length;
use moosicbox_json_utils::{
    MissingValue, ParseError, ToValueType,
    serde_json::{ToNestedValue, ToValue},
};
use moosicbox_menu_models::AlbumVersion;
use moosicbox_music_api::{
    MusicApi, TrackOrId,
    models::{
        AlbumOrder, AlbumOrderDirection, AlbumsRequest, ArtistOrder, ArtistOrderDirection,
        AudioCodec, AudioQualityTier, ContainerFormat, ImageCoverSize, ImageCoverSource,
        MediaQualityRequest, MediaStreamSource, Playable as _, StreamFormat, TrackOrder,
        TrackOrderDirection, search::api::ApiSearchResultsResponse,
    },
};
use moosicbox_music_models::{
    Album, AlbumType, ApiSource, Artist, AudioFormat, PlaybackQuality, Track, id::Id,
};
use moosicbox_paging::{Page, PagingResponse, PagingResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum_macros::{AsRefStr, EnumString};
use switchy::http::models::{Method, StatusCode};
use switchy_async::sync::Mutex;
use url::form_urlencoded;

use crate::models::QobuzImage;

#[cfg(not(feature = "db"))]
use moosicbox_api_auth::username_password::UsernamePasswordAuth;
#[cfg(feature = "db")]
use moosicbox_json_utils::database::DatabaseFetchError;
#[cfg(feature = "db")]
use switchy::database::{DatabaseError, profiles::LibraryDatabase};

/// HTTP API endpoints for Qobuz operations.
///
/// Provides actix-web route handlers for album, artist, track, and search endpoints.
/// Requires the `api` feature to be enabled.
#[cfg(feature = "api")]
pub mod api;

/// Database operations for persisting Qobuz authentication and configuration.
///
/// Provides functions to store and retrieve access tokens, app configurations, and user settings.
/// Requires the `db` feature to be enabled.
#[cfg(feature = "db")]
pub mod db;

#[cfg(feature = "db")]
pub mod sign_in;

/// Data models for Qobuz API responses and internal representations.
///
/// Contains types for albums, artists, tracks, images, genres, and search results,
/// along with conversions to standard `MoosicBox` music models.
pub mod models;

/// Errors that can occur when interacting with the Qobuz API.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No user ID available for the operation.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// JSON parsing error.
    #[error(transparent)]
    Parse(#[from] ParseError),
    /// HTTP request error.
    #[error(transparent)]
    Http(#[from] switchy::http::Error),
    /// Database error (requires `db` feature).
    #[cfg(feature = "db")]
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// Database fetch error (requires `db` feature).
    #[cfg(feature = "db")]
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// No access token available for authentication.
    #[error("No access token available")]
    NoAccessTokenAvailable,
    /// No App ID found in the Qobuz bundle output.
    #[error("No App ID found in output")]
    NoAppId,
    /// No seed and timezone found in the Qobuz bundle output.
    #[error("No seed and timezone found in output")]
    NoSeedAndTimezone,
    /// No info and extras found in the Qobuz bundle output.
    #[error("No info and extras found in output")]
    NoInfoAndExtras,
    /// No matching info for timezone in the Qobuz bundle.
    #[error("No matching info for timezone")]
    NoMatchingInfoForTimezone,
    /// UTF-8 string conversion error.
    #[error(transparent)]
    Utf8(#[from] Utf8Error),
    /// Failed to fetch the Qobuz app ID from the bundle.
    #[error("Failed to fetch app id")]
    FailedToFetchAppId,
    /// No app secret available for signing requests.
    #[error("No app secret available")]
    NoAppSecretAvailable,
    /// Authentication failed (401 Unauthorized).
    #[error("Unauthorized: sign in to Qobuz again")]
    Unauthorized,
    /// Generic request failure with error message.
    #[error("Request failed (error {0})")]
    RequestFailed(String),
    /// HTTP request failed with status code and message.
    #[error("Request failed (error {0}): {1}")]
    HttpRequestFailed(u16, String),
    /// Maximum number of retry attempts exceeded.
    #[error("MaxFailedAttempts")]
    MaxFailedAttempts,
    /// HTTP response had no body.
    #[error("No response body")]
    NoResponseBody,
    /// JSON serialization/deserialization error.
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    /// Base64 decoding error.
    #[error(transparent)]
    Base64Decode(#[from] base64::DecodeError),
    /// Qobuz configuration error.
    #[error(transparent)]
    Config(#[from] QobuzConfigError),
    /// No OAuth private key found in the Qobuz bundle.
    #[error("No OAuth private key found in output")]
    NoOAuthPrivateKey,
    /// Qobuz's sign-in didn't answer with an access token.
    #[error("Qobuz's sign-in answered without an access token")]
    NoSignInToken,
    /// A browser sign-in was asked for without an address to come back to.
    #[error("Signing in to Qobuz needs this server's address to come back to")]
    NoSignInRedirect,
    /// A browser sign-in came back for an attempt this server doesn't know,
    /// such as one that timed out.
    #[error("This Qobuz sign-in isn't in progress any more. Start it again from MoosicBox")]
    UnknownSignIn,
    /// A browser sign-in came back without signing in.
    #[error("Qobuz's sign-in was cancelled")]
    SignInCancelled,
    /// A browser sign-in failed, for the reason given.
    #[error("{0}")]
    SignInFailed(String),
}

static AUTH_HEADER_NAME: &str = "x-user-auth-token";
static APP_ID_HEADER_NAME: &str = "x-app-id";

/// Device type for Qobuz API requests.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum QobuzDeviceType {
    /// Browser-based client.
    Browser,
}

trait ToUrl {
    fn to_url(&self) -> String;
}

static QOBUZ_PLAY_API_BASE_URL: &str = "https://play.qobuz.com";
static QOBUZ_SITE_BASE_URL: &str = "https://www.qobuz.com";
static QOBUZ_API_BASE_URL: &str = "https://www.qobuz.com/api.json/0.2";

/// The address of Qobuz's API, or of the fake one a test runs.
fn api_base_url() -> String {
    #[cfg(test)]
    if let Some(url) = tests::FAKE_API_URL.with_borrow(Clone::clone) {
        return url;
    }

    QOBUZ_API_BASE_URL.to_string()
}

static CLIENT: LazyLock<switchy::http::Client> =
    LazyLock::new(|| switchy::http::Client::builder().build().unwrap());

/// Global `ApiSource` identifier for Qobuz music service.
///
/// Used to tag music items (artists, albums, tracks) with their originating source
/// for multi-source library management.
pub static API_SOURCE: LazyLock<ApiSource> =
    LazyLock::new(|| ApiSource::register("Qobuz", "Qobuz"));

/// Formats a title with an optional version string appended.
///
/// If a version is provided, it will be appended to the title with a dash separator.
#[must_use]
pub fn format_title(title: &str, version: Option<&str>) -> String {
    version.as_ref().map_or_else(
        || title.to_string(),
        |version| format!("{title} - {version}"),
    )
}

#[derive(Clone)]
struct QobuzCredentials {
    access_token: String,
    app_id: Option<String>,
    username: Option<String>,
    #[cfg(feature = "db")]
    persist: bool,
}

#[allow(clippy::unused_async)]
async fn fetch_credentials(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    app_id: Option<String>,
    access_token: Option<String>,
) -> Result<QobuzCredentials, Error> {
    #[cfg(feature = "db")]
    {
        Ok(if let Some(access_token) = access_token {
            log::debug!("Using passed access_token");
            Some(Ok(QobuzCredentials {
                access_token,
                app_id,
                username: None,
                persist: false,
            }))
        } else {
            log::debug!("Fetching db Qobuz config");

            match db::get_qobuz_config(db).await {
                Ok(Some(config)) => {
                    log::debug!("Using db Qobuz config");
                    log::debug!("Fetching db Qobuz app config");
                    match db::get_qobuz_app_config(db).await {
                        Ok(Some(app_config)) => {
                            log::debug!("Using db Qobuz app config");
                            Some(Ok(QobuzCredentials {
                                access_token: config.access_token,
                                app_id: app_id.or(Some(app_config.app_id)),
                                username: Some(config.user_email),
                                persist: true,
                            }))
                        }
                        Ok(None) => {
                            log::debug!("No Qobuz app config available");
                            None
                        }
                        Err(err) => {
                            log::error!("Failed to get Qobuz app config: {err:?}");
                            Some(Err(err))
                        }
                    }
                }
                Ok(None) => {
                    log::debug!("No Qobuz config available");
                    None
                }
                Err(err) => {
                    log::error!("Failed to get Qobuz app config: {err:?}");
                    Some(Err(err))
                }
            }
        }
        .ok_or(Error::NoAccessTokenAvailable)??)
    }

    #[cfg(not(feature = "db"))]
    {
        Ok(QobuzCredentials {
            access_token: access_token.ok_or(Error::NoAccessTokenAvailable)?,
            app_id,
            username: None,
        })
    }
}

async fn authenticated_request(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    url: &str,
    app_id: Option<String>,
    access_token: Option<String>,
) -> Result<Value, Error> {
    authenticated_request_inner(
        #[cfg(feature = "db")]
        db,
        Method::Get,
        url,
        app_id,
        access_token,
        None,
        None,
        1,
    )
    .await?
    .ok_or_else(|| Error::NoResponseBody)
}

#[allow(unused)]
async fn authenticated_post_request(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    url: &str,
    app_id: Option<String>,
    access_token: Option<String>,
    body: Option<Value>,
    form: Option<Value>,
) -> Result<Option<Value>, Error> {
    authenticated_request_inner(
        #[cfg(feature = "db")]
        db,
        Method::Post,
        url,
        app_id,
        access_token,
        body,
        form,
        1,
    )
    .await
}

#[allow(unused)]
async fn authenticated_delete_request(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    url: &str,
    app_id: Option<String>,
    access_token: Option<String>,
) -> Result<Option<Value>, Error> {
    authenticated_request_inner(
        #[cfg(feature = "db")]
        db,
        Method::Delete,
        url,
        app_id,
        access_token,
        None,
        None,
        1,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
#[async_recursion]
async fn authenticated_request_inner(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    method: Method,
    url: &str,
    app_id: Option<String>,
    access_token: Option<String>,
    body: Option<Value>,
    form: Option<Value>,
    attempt: u8,
) -> Result<Option<Value>, Error> {
    if attempt > 3 {
        log::error!("Max failed attempts for reauthentication reached");
        return Err(Error::MaxFailedAttempts);
    }

    log::debug!("Making authenticated request to {url}");

    let credentials = fetch_credentials(
        #[cfg(feature = "db")]
        db,
        app_id,
        access_token,
    )
    .await?;

    let Some(app_id) = &credentials.app_id else {
        log::debug!("No app_id available");
        return Err(Error::Unauthorized);
    };

    let mut request = CLIENT
        .request(method, url)
        .header(APP_ID_HEADER_NAME, app_id)
        .header(AUTH_HEADER_NAME, &credentials.access_token);

    if let Some(form) = &form {
        request = request.form(form);
    }
    if let Some(body) = &body {
        request = request.json(body);
    }

    let response = request.send().await?;

    let status: u16 = response.status().into();

    log::debug!("Received authenticated request response status: {status}");

    match status {
        401 => {
            log::debug!("Received unauthorized response");

            let Some(username) = credentials.username else {
                return Err(Error::Unauthorized);
            };

            return authenticated_request_inner(
                #[cfg(feature = "db")]
                db,
                method,
                url,
                Some(app_id.clone()),
                Some(
                    refetch_access_token(
                        #[cfg(feature = "db")]
                        db,
                        app_id,
                        &username,
                        &credentials.access_token,
                        #[cfg(feature = "db")]
                        credentials.persist,
                    )
                    .await?,
                ),
                body,
                form,
                attempt + 1,
            )
            .await;
        }
        400..=599 => Err(Error::HttpRequestFailed(
            status,
            response.text().await.unwrap_or_else(|_| String::new()),
        )),
        _ => match response.json::<Value>().await {
            Ok(value) => Ok(Some(value)),
            Err(switchy::http::Error::Decode) => Ok(None),
            Err(e) => Err(Error::Http(e)),
        },
    }
}

/// Exchanges an access token that expired for a new one, saving it in place of
/// the old one when `persist`.
///
/// # Errors
///
/// * [`Error::Unauthorized`] if Qobuz refuses, so the user has to sign in again
/// * If the request fails, or its answer has no access token
/// * If saving the access token fails
async fn refetch_access_token(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    app_id: &str,
    username: &str,
    access_token: &str,
    #[cfg(feature = "db")] persist: bool,
) -> Result<String, Error> {
    log::debug!("Refetching access token");
    let url = qobuz_api_endpoint!(
        UserLogin,
        &[],
        &[("username", username), ("user_auth_token", access_token)]
    );

    let response = CLIENT
        .post(&url)
        .header(APP_ID_HEADER_NAME, app_id)
        .header(switchy::http::Header::ContentLength.as_ref(), "0")
        .send()
        .await?;

    let status: u16 = response.status().into();
    if !(200..300).contains(&status) {
        let message = response.text().await.unwrap_or_default();
        log::error!("Failed to refresh the Qobuz access token ({status}): {message}");
        return Err(match status {
            401 | 403 => Error::Unauthorized,
            _ => Error::HttpRequestFailed(status, message),
        });
    }

    let value: Value = response.json().await?;
    let new_access_token = text_at(&value, &["user_auth_token"])
        .or_else(|| text_at(&value, &["access_token"]))
        .ok_or(Error::NoSignInToken)?;

    #[cfg(feature = "db")]
    if persist {
        db::replace_qobuz_access_token(db, access_token, &new_access_token).await?;
    }

    Ok(new_access_token)
}

#[allow(unused)]
enum QobuzApiEndpoint {
    Login,
    Bundle,
    UserLogin,
    SignIn,
    OAuthCallback,
    Artist,
    ArtistAlbums,
    Album,
    Track,
    TrackFileUrl,
    Favorites,
    AddFavorites,
    RemoveFavorites,
    Search,
    FeaturedAlbums,
}

impl ToUrl for QobuzApiEndpoint {
    fn to_url(&self) -> String {
        match self {
            Self::Login => {
                format!("{QOBUZ_PLAY_API_BASE_URL}/login")
            }
            Self::Bundle => format!("{QOBUZ_PLAY_API_BASE_URL}/resources/:bundleVersion/bundle.js"),
            Self::UserLogin => format!("{}/user/login", api_base_url()),
            Self::SignIn => format!("{QOBUZ_SITE_BASE_URL}/signin/oauth"),
            Self::OAuthCallback => format!("{}/oauth/callback", api_base_url()),
            Self::Artist => format!("{}/artist/get", api_base_url()),
            Self::ArtistAlbums => format!("{}/artist/getReleasesList", api_base_url()),
            Self::Album => format!("{}/album/get", api_base_url()),
            Self::Track => format!("{}/track/get", api_base_url()),
            Self::TrackFileUrl => format!("{}/track/getFileUrl", api_base_url()),
            Self::Favorites => format!("{}/favorite/getUserFavorites", api_base_url()),
            Self::AddFavorites => format!("{}/favorite/create", api_base_url()),
            Self::RemoveFavorites => format!("{}/favorite/delete", api_base_url()),
            Self::Search => format!("{}/catalog/search", api_base_url()),
            Self::FeaturedAlbums => format!("{}/album/getFeatured", api_base_url()),
        }
    }
}

fn replace_all(value: &str, params: &[(&str, &str)]) -> String {
    let mut string = value.to_string();

    for (key, value) in params {
        string = string.replace(key, value);
    }

    string
}

fn attach_query_string(value: &str, query: &[(&str, &str)]) -> String {
    let mut query_string = form_urlencoded::Serializer::new(String::new());

    for (key, value) in query {
        query_string.append_pair(key, value);
    }

    format!("{}?{}", value, query_string.finish())
}

/// Constructs Qobuz API endpoint URLs with path parameters and query strings.
///
/// This macro provides a convenient way to build API URLs for Qobuz endpoints.
///
/// # Usage
///
/// - `qobuz_api_endpoint!(Endpoint)` - Returns the base URL for the endpoint
/// - `qobuz_api_endpoint!(Endpoint, &[("param", "value")])` - Replaces path parameters
/// - `qobuz_api_endpoint!(Endpoint, &[], &[("key", "value")])` - Adds query string parameters
#[macro_export]
macro_rules! qobuz_api_endpoint {
    ($name:ident $(,)?) => {
        QobuzApiEndpoint::$name.to_url()
    };

    ($name:ident, $params:expr) => {
        replace_all(&qobuz_api_endpoint!($name), $params)
    };

    ($name:ident, $params:expr, $query:expr) => {
        attach_query_string(&qobuz_api_endpoint!($name, $params), $query)
    };
}

/// Album release type categories used by Qobuz.
#[derive(Default, Debug, Serialize, Deserialize, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum QobuzAlbumReleaseType {
    /// Standard studio album.
    #[default]
    Album,
    /// Live recording.
    Live,
    /// Compilation album.
    Compilation,
    /// Extended play (EP).
    Ep,
    /// Single release.
    Single,
    /// EP or Single (combined category).
    EpSingle,
    /// Other release type.
    Other,
    /// Download-only release.
    Download,
}

impl core::str::FromStr for QobuzAlbumReleaseType {
    type Err = strum::ParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.try_into()
    }
}

impl TryFrom<&str> for QobuzAlbumReleaseType {
    type Error = strum::ParseError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Ok(match value {
            "album" => Self::Album,
            "live" => Self::Live,
            "compilation" => Self::Compilation,
            "ep" => Self::Ep,
            "single" => Self::Single,
            "epmini" | "epSingle" => Self::EpSingle,
            "other" => Self::Other,
            "download" => Self::Download,
            _ => return Err(Self::Error::VariantNotFound),
        })
    }
}

impl From<AlbumType> for QobuzAlbumReleaseType {
    fn from(value: AlbumType) -> Self {
        match value {
            AlbumType::Lp => Self::Album,
            AlbumType::Live => Self::Live,
            AlbumType::Compilations => Self::Compilation,
            AlbumType::EpsAndSingles => Self::EpSingle,
            AlbumType::Other => Self::Other,
            AlbumType::Download => Self::Download,
        }
    }
}

impl From<QobuzAlbumReleaseType> for AlbumType {
    fn from(value: QobuzAlbumReleaseType) -> Self {
        match value {
            QobuzAlbumReleaseType::Album => Self::Lp,
            QobuzAlbumReleaseType::Live => Self::Live,
            QobuzAlbumReleaseType::Compilation => Self::Compilations,
            QobuzAlbumReleaseType::Ep
            | QobuzAlbumReleaseType::Single
            | QobuzAlbumReleaseType::EpSingle => Self::EpsAndSingles,
            QobuzAlbumReleaseType::Other => Self::Other,
            QobuzAlbumReleaseType::Download => Self::Download,
        }
    }
}

impl MissingValue<QobuzAlbumReleaseType> for &Value {}
impl ToValueType<QobuzAlbumReleaseType> for &Value {
    fn to_value_type(self) -> Result<QobuzAlbumReleaseType, ParseError> {
        QobuzAlbumReleaseType::try_from(self.as_str().ok_or_else(|| {
            ParseError::MissingValue(format!(
                "QobuzAlbumReleaseType: ({})",
                serde_json::to_string(self).unwrap_or_default()
            ))
        })?)
        .map_err(|e| ParseError::ConvertType(format!("QobuzAlbumReleaseType: {e:?}")))
    }
}

/// Sort options for album listings in Qobuz.
#[derive(
    Default, Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum QobuzAlbumSort {
    /// Sort by release date.
    ReleaseDate,
    /// Sort by relevance.
    Relevant,
    /// Sort by release date with priority weighting (default).
    #[default]
    ReleaseDateByPriority,
}

/// Sort order direction for album listings in Qobuz.
#[derive(
    Default, Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy,
)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase")]
pub enum QobuzAlbumOrder {
    /// Ascending order.
    Asc,
    /// Descending order (default).
    #[default]
    Desc,
}

async fn validate_credentials(#[cfg(feature = "db")] db: &LibraryDatabase) -> Result<bool, Error> {
    if let Err(e) = favorite_albums(
        #[cfg(feature = "db")]
        db,
        Some(0),
        Some(1),
        None,
        None,
        None,
    )
    .await
    {
        log::debug!("validate_credentials: error: {e:?}");
        match e {
            Error::Unauthorized => Ok(false),
            Error::NoUserIdAvailable
            | Error::Parse(..)
            | Error::Http(..)
            | Error::NoAccessTokenAvailable
            | Error::NoAppId
            | Error::NoSeedAndTimezone
            | Error::NoInfoAndExtras
            | Error::NoMatchingInfoForTimezone
            | Error::Utf8(..)
            | Error::FailedToFetchAppId
            | Error::NoAppSecretAvailable
            | Error::RequestFailed(..)
            | Error::HttpRequestFailed(..)
            | Error::MaxFailedAttempts
            | Error::NoResponseBody
            | Error::Serde(..)
            | Error::Base64Decode(..)
            | Error::Config(..)
            | Error::NoOAuthPrivateKey
            | Error::NoSignInToken
            | Error::NoSignInRedirect
            | Error::UnknownSignIn
            | Error::SignInCancelled
            | Error::SignInFailed(..) => Err(e),
            #[cfg(feature = "db")]
            Error::Database(_) | Error::DatabaseFetch(_) => Err(e),
        }
    } else {
        log::debug!("validate_credentials: success");
        Ok(true)
    }
}

/// Authenticates a user with Qobuz using username and password credentials.
///
/// Returns an access token and user information that can be persisted to the database
/// for subsequent authenticated API requests.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
///
/// # Examples
///
/// ```rust,no_run
/// # #[cfg(feature = "db")]
/// # {
/// use moosicbox_qobuz::user_login;
/// use switchy::database::profiles::LibraryDatabase;
///
/// # async fn example(db: LibraryDatabase) -> Result<(), moosicbox_qobuz::Error> {
/// let credentials = user_login(&db, "user@example.com", "password", None, Some(false)).await?;
/// assert!(credentials.get("accessToken").is_some());
/// # Ok(())
/// # }
/// # }
/// ```
pub async fn user_login(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    username: &str,
    password: &str,
    app_id: Option<String>,
    #[cfg(feature = "db")] persist: Option<bool>,
) -> Result<Value, Error> {
    let url = qobuz_api_endpoint!(
        UserLogin,
        &[],
        &[
            ("username", username),
            ("email", username),
            ("password", password),
        ]
    );

    let app_id = match app_id {
        Some(app_id) => app_id,
        None => {
            #[cfg(feature = "db")]
            {
                app_config(db).await?.app_id
            }

            #[cfg(not(feature = "db"))]
            {
                fetch_app_config().await?.1.app_id
            }
        }
    };

    let response = CLIENT
        .post(&url)
        .header(APP_ID_HEADER_NAME, &app_id)
        .header(switchy::http::Header::ContentLength.as_ref(), "0")
        .send()
        .await?;

    if response.status() == StatusCode::Unauthorized {
        return Err(Error::Unauthorized);
    } else if !response.status().is_success() {
        log::error!(
            "Received unsuccessful response: error {}",
            response.status()
        );
    }

    let value: Value = response.json().await?;

    save_login(
        #[cfg(feature = "db")]
        db,
        &value,
        #[cfg(feature = "db")]
        persist.unwrap_or(false),
    )
    .await
}

/// Reads a `user/login` response's credentials, saving them when `persist`.
///
/// # Errors
///
/// * If the response is missing the access token or user details
/// * If saving the credentials fails
#[cfg_attr(not(feature = "db"), allow(clippy::unused_async))]
async fn save_login(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    value: &Value,
    #[cfg(feature = "db")] persist: bool,
) -> Result<Value, Error> {
    let access_token: &str = value.to_value("user_auth_token")?;
    let user_id: u64 = value.to_nested_value(&["user", "id"])?;
    let user_email: &str = value.to_nested_value(&["user", "email"])?;
    let user_public_id: &str = value.to_nested_value(&["user", "publicId"])?;

    #[cfg(feature = "db")]
    if persist {
        db::create_qobuz_config(db, access_token, user_id, user_email, user_public_id).await?;
    }

    Ok(serde_json::json!({
        "accessToken": access_token,
        "userId": user_id,
        "userEmail": user_email,
        "userPublicId": user_public_id,
    }))
}

/// The Qobuz web player's bundle version and app ID, scraped from the web
/// player the first time and saved, with the app's secrets.
///
/// # Errors
///
/// * If fetching or reading the web player's bundle fails
/// * If reading or saving the app config fails
#[cfg(feature = "db")]
pub(crate) async fn app_config(db: &LibraryDatabase) -> Result<db::models::QobuzAppConfig, Error> {
    if let Some(app_config) = db::get_qobuz_app_config(db).await? {
        return Ok(app_config);
    }

    let (bundle_version, config) = fetch_app_config().await?;

    log::debug!(
        "Creating Qobuz app config: bundle_version={bundle_version} app_id={}",
        config.app_id
    );
    let app_config = db::create_qobuz_app_config(db, &bundle_version, &config.app_id).await?;

    for (timezone, secret) in config.secrets {
        log::debug!("Creating Qobuz app secret: timezone={timezone}");
        db::create_qobuz_app_secret(db, app_config.id, &timezone, &secret).await?;
    }

    Ok(app_config)
}

/// Scrapes the Qobuz web player's current bundle version and app config.
///
/// # Errors
///
/// * If fetching or reading the web player's bundle fails
async fn fetch_app_config() -> Result<(String, AppConfig), Error> {
    let login_source = fetch_login_source().await?;
    let bundle_version = search_bundle_version(&login_source).ok_or(Error::FailedToFetchAppId)?;
    let bundle = fetch_bundle_source(&bundle_version).await?;

    Ok((bundle_version, search_app_config(&bundle)?))
}

#[cfg(feature = "db")]
/// Finds the private key the web player exchanges sign-in codes with.
fn search_oauth_private_key(bundle: &str) -> Option<String> {
    static PRIVATE_KEY_REGEX: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"privateKey:"([^"]+)""#).unwrap());

    PRIVATE_KEY_REGEX
        .captures(bundle)
        .and_then(|caps| caps.get(1))
        .map(|key| key.as_str().to_string())
}

#[cfg(feature = "db")]
/// The private key the web player of `bundle_version` exchanges sign-in
/// codes with.
///
/// # Errors
///
/// * If fetching the bundle fails
/// * If the bundle has no private key
async fn fetch_oauth_private_key(bundle_version: &str) -> Result<String, Error> {
    let bundle = fetch_bundle_source(bundle_version).await?;

    search_oauth_private_key(&bundle).ok_or(Error::NoOAuthPrivateKey)
}

#[cfg(feature = "db")]
/// Qobuz's page for signing in to the app `app_id`, which sends the browser
/// to `redirect_url` with a `code_autorisation` once the user signs in.
fn sign_in_url(app_id: &str, redirect_url: &str) -> String {
    qobuz_api_endpoint!(
        SignIn,
        &[],
        &[("ext_app_id", app_id), ("redirect_url", redirect_url)]
    )
}

#[cfg(feature = "db")]
/// Exchanges the `code` from a browser sign-in for an access token.
///
/// # Errors
///
/// * If the request fails or Qobuz rejects the code
/// * If the response has no access token
async fn exchange_sign_in_code(
    app_id: &str,
    private_key: &str,
    code: &str,
) -> Result<String, Error> {
    let url = qobuz_api_endpoint!(
        OAuthCallback,
        &[],
        &[("code", code), ("private_key", private_key)]
    );

    let response = CLIENT
        .get(&url)
        .header(APP_ID_HEADER_NAME, app_id)
        .send()
        .await?;

    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_default();
        return Err(Error::HttpRequestFailed(status.into(), message));
    }

    let value: Value = response.json().await?;
    log::debug!(
        "exchange_sign_in_code: response fields={:?}",
        value
            .as_object()
            .map_or_default(|x| x.keys().collect::<Vec<_>>())
    );

    sign_in_token(&value).ok_or(Error::NoSignInToken)
}

#[cfg(feature = "db")]
/// The access token in an `oauth/callback` response.
fn sign_in_token(value: &Value) -> Option<String> {
    ["token", "user_auth_token", "access_token"]
        .iter()
        .find_map(|key| value.get(key).and_then(Value::as_str))
        .filter(|token| !token.is_empty())
        .map(ToString::to_string)
}

/// Signs in with an access token from a browser sign-in, saving the user's
/// credentials.
///
/// # Errors
///
/// * If the request fails or Qobuz rejects the token
/// * If the response is missing the user's details
/// * If saving the credentials fails
#[cfg(feature = "db")]
async fn token_login(db: &LibraryDatabase, app_id: &str, token: &str) -> Result<Value, Error> {
    let value = fetch_token_login(app_id, token).await?;

    save_login(db, &value, true).await
}

/// Signs in with an access token, answering with the signed-in user without
/// saving anything.
///
/// # Errors
///
/// * If the request fails or Qobuz rejects the token
#[cfg(feature = "db")]
async fn fetch_token_login(app_id: &str, token: &str) -> Result<Value, Error> {
    let url = qobuz_api_endpoint!(UserLogin, &[], &[("extra", "partner")]);

    let response = CLIENT
        .post(&url)
        .header(APP_ID_HEADER_NAME, app_id)
        .header(AUTH_HEADER_NAME, token)
        .header(switchy::http::Header::ContentLength.as_ref(), "0")
        .send()
        .await?;

    let status = response.status();
    if status == StatusCode::Unauthorized {
        return Err(Error::Unauthorized);
    } else if !status.is_success() {
        let message = response.text().await.unwrap_or_default();
        return Err(Error::HttpRequestFailed(status.into(), message));
    }

    Ok(response.json().await?)
}

/// The text at `path` in `value`, if it isn't blank.
fn text_at(value: &Value, path: &[&str]) -> Option<String> {
    path.iter()
        .try_fold(value, |value, key| value.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToString::to_string)
}

/// Whether the flag at `path` in `value` is set.
#[cfg_attr(not(feature = "db"), allow(dead_code))]
fn flag_at(value: &Value, path: &[&str]) -> bool {
    path.iter()
        .try_fold(value, |value, key| value.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Adds what the `user` of a Qobuz sign-in says about the account to
/// `account`: its subscription, country and status, and the best quality it
/// streams. A subscription that ended before `today` is expired.
///
/// Qobuz doesn't say the bit depth or sample rate the account streams, only
/// whether it streams hi-res or lossless, which Qobuz offers up to 24-bit
/// 192 kHz and 16-bit 44.1 kHz. An account that streams neither has no bit
/// depth to show.
#[cfg_attr(not(feature = "db"), allow(dead_code))]
fn login_account(user: &Value, account: Account, today: chrono::NaiveDate) -> Account {
    // Free accounts' parameters are an empty list rather than an object
    let parameters = user
        .get("credential")
        .and_then(|credential| credential.get("parameters"))
        .unwrap_or(&Value::Null);
    let (max_bit_depth, max_sample_rate) = if flag_at(parameters, &["hires_streaming"]) {
        (Some(24), Some(192_000))
    } else if flag_at(parameters, &["lossless_streaming"]) {
        (Some(16), Some(44_100))
    } else {
        (None, None)
    };

    let subscription = user.get("subscription").filter(|value| value.is_object());
    let status = subscription.map(|subscription| {
        let ended = text_at(subscription, &["end_date"])
            .and_then(|date| chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok())
            .is_some_and(|end| end < today);
        if ended {
            "Expired"
        } else if flag_at(subscription, &["is_canceled"]) {
            "Canceled"
        } else {
            "Active"
        }
        .to_string()
    });

    Account {
        subscription: text_at(parameters, &["short_label"])
            .or_else(|| text_at(parameters, &["label"]))
            .or_else(|| {
                subscription
                    .and_then(|subscription| text_at(subscription, &["offer"]))
                    .map(|offer| {
                        let mut chars = offer.chars();
                        chars.next().map_or_else(String::new, |first| {
                            first.to_uppercase().collect::<String>() + chars.as_str()
                        })
                    })
            }),
        country: text_at(user, &["country_code"]).map(|code| code.to_ascii_uppercase()),
        status,
        max_bit_depth,
        max_sample_rate,
        ..account
    }
}

/// How long the music API listing waits for Qobuz to say the account's
/// subscription before showing the account without it.
#[cfg(feature = "db")]
const ACCOUNT_DETAILS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// What Qobuz says about the signed-in account: its email address, which
/// sign-in saved, and its subscription, which Qobuz answers when signing in
/// again with the saved token. The account still shows its email address
/// where Qobuz won't say the rest.
///
/// # Errors
///
/// * If reading the saved sign-in fails
#[cfg(feature = "db")]
async fn signed_in_account(db: &LibraryDatabase) -> Result<Account, Error> {
    let Some(config) = db::get_qobuz_config(db).await? else {
        return Ok(Account::default());
    };
    let account = Account {
        name: Some(config.user_email).filter(|email| !email.trim().is_empty()),
        ..Account::default()
    };

    let login = switchy_async::time::timeout(ACCOUNT_DETAILS_TIMEOUT, async {
        let app_config = app_config(db).await?;
        fetch_token_login(&app_config.app_id, &config.access_token).await
    })
    .await;

    Ok(match login {
        Ok(Ok(login)) => {
            let today = chrono::DateTime::<chrono::Utc>::from(switchy::time::now()).date_naive();
            login_account(login.get("user").unwrap_or(&Value::Null), account, today)
        }
        Ok(Err(e)) => {
            log::warn!("Failed to get the Qobuz subscription: {e}");
            account
        }
        Err(_) => {
            log::warn!("Qobuz didn't say the account's subscription in time");
            account
        }
    })
}

/// Retrieves detailed information about a specific artist from Qobuz by ID.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
pub async fn artist(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    artist_id: &Id,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<QobuzArtist, Error> {
    let url = qobuz_api_endpoint!(
        Artist,
        &[],
        &[("artist_id", &artist_id.to_string()), ("limit", "0")]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::trace!("Received artist response: {value:?}");

    Ok(value.to_value_type()?)
}

/// Retrieves a paginated list of favorite artists from Qobuz.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while fetching the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to parse the JSON response
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the artist query must be awaited to retrieve its results"]
pub async fn favorite_artists(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    access_token: Option<String>,
    app_id: Option<String>,
) -> PagingResult<QobuzArtist, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    let url = qobuz_api_endpoint!(
        Favorites,
        &[],
        &[
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
            ("type", "artists"),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id.clone(),
        access_token.clone(),
    )
    .await?;

    log::trace!("Received favorite artists response: {value:?}");

    let items: Vec<QobuzArtist> = value.to_nested_value(&["artists", "items"])?;
    let total = value.to_nested_value(&["artists", "total"])?;

    #[cfg(feature = "db")]
    let db = db.clone();

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            #[cfg(feature = "db")]
            let db = db.clone();
            let access_token = access_token.clone();
            let app_id = app_id.clone();

            Box::pin(async move {
                favorite_artists(
                    #[cfg(feature = "db")]
                    &db,
                    Some(offset),
                    Some(limit),
                    access_token,
                    app_id,
                )
                .await
            })
        }))),
    })
}

/// Adds an artist to the user's Qobuz favorites.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
pub async fn add_favorite_artist(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    artist_id: &Id,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<(), Error> {
    let url = qobuz_api_endpoint!(
        AddFavorites,
        &[],
        &[("artist_ids", &artist_id.to_string()),]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::trace!("Received add favorite artist response: {value:?}");

    Ok(())
}

/// Removes an artist from the user's Qobuz favorites.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
pub async fn remove_favorite_artist(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    artist_id: &Id,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<(), Error> {
    let url = qobuz_api_endpoint!(
        RemoveFavorites,
        &[],
        &[("artist_ids", &artist_id.to_string()),]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::trace!("Received remove favorite artist response: {value:?}");

    Ok(())
}

/// Retrieves a paginated list of albums for a specific artist from Qobuz.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while fetching the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to parse the JSON response
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the album query must be awaited to retrieve its results"]
pub async fn artist_albums(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    artist_id: &Id,
    offset: Option<u32>,
    limit: Option<u32>,
    release_type: Option<QobuzAlbumReleaseType>,
    sort: Option<QobuzAlbumSort>,
    order: Option<QobuzAlbumOrder>,
    track_size: Option<u8>,
    access_token: Option<String>,
    app_id: Option<String>,
) -> PagingResult<QobuzRelease, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    let url = qobuz_api_endpoint!(
        ArtistAlbums,
        &[],
        &[
            ("artist_id", &artist_id.to_string()),
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
            ("release_type", release_type.unwrap_or_default().as_ref()),
            ("sort", sort.unwrap_or_default().as_ref()),
            ("order", order.unwrap_or_default().as_ref()),
            ("track_size", &track_size.unwrap_or(1).to_string()),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id.clone(),
        access_token.clone(),
    )
    .await?;

    log::trace!("Received artist albums response: {value:?}");

    let items = value.to_value("items")?;
    let has_more = value.to_value("has_more")?;

    #[cfg(feature = "db")]
    let db = db.clone();
    let artist_id = artist_id.clone();

    Ok(PagingResponse {
        page: Page::WithHasMore {
            items,
            offset,
            limit,
            has_more,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            #[cfg(feature = "db")]
            let db = db.clone();
            let artist_id = artist_id.clone();
            let access_token = access_token.clone();
            let app_id = app_id.clone();

            Box::pin(async move {
                artist_albums(
                    #[cfg(feature = "db")]
                    &db,
                    &artist_id,
                    Some(offset),
                    Some(limit),
                    release_type,
                    sort,
                    order,
                    track_size,
                    access_token,
                    app_id,
                )
                .await
            })
        }))),
    })
}

/// Retrieves detailed information about a specific album from Qobuz by ID.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
pub async fn album(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    album_id: &Id,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<QobuzAlbum, Error> {
    let url = qobuz_api_endpoint!(
        Album,
        &[],
        &[("album_id", &album_id.to_string()), ("limit", "0")]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    Ok(value.to_value_type()?)
}

async fn request_favorite_albums(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    offset: u32,
    mut limit: u32,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<Value, Error> {
    let offset = offset.to_string();

    loop {
        let url = qobuz_api_endpoint!(
            Favorites,
            &[],
            &[
                ("offset", &offset),
                ("limit", &limit.to_string()),
                ("type", "albums"),
            ]
        );

        match authenticated_request(
            #[cfg(feature = "db")]
            db,
            &url,
            app_id.clone(),
            access_token.clone(),
        )
        .await
        {
            Ok(value) => return Ok(value),
            Err(err) => match err {
                Error::NoResponseBody => {
                    log::debug!("Received empty response for favorite albums... retrying");
                    limit += 1;
                }
                _ => return Err(err),
            },
        }
    }
}

/// Retrieves a paginated list of the user's favorite albums from Qobuz.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
#[async_recursion]
#[must_use = "the album query must be awaited to retrieve its results"]
pub async fn favorite_albums(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    #[allow(clippy::used_underscore_binding)] _album_type: Option<QobuzAlbumReleaseType>,
    access_token: Option<String>,
    app_id: Option<String>,
) -> PagingResult<QobuzAlbum, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    let value = request_favorite_albums(
        #[cfg(feature = "db")]
        db,
        offset,
        limit,
        access_token.clone(),
        app_id.clone(),
    )
    .await?;

    let items: Vec<QobuzAlbum> = value
        .to_nested_value::<Vec<_>>(&["albums", "items"])?
        .into_iter()
        .take(limit as usize)
        .collect();

    let total = value.to_nested_value(&["albums", "total"])?;

    #[cfg(feature = "db")]
    let db = db.clone();

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            #[cfg(feature = "db")]
            let db = db.clone();
            let access_token = access_token.clone();
            let app_id = app_id.clone();

            Box::pin(async move {
                favorite_albums(
                    #[cfg(feature = "db")]
                    &db,
                    Some(offset),
                    Some(limit),
                    _album_type,
                    access_token,
                    app_id,
                )
                .await
            })
        }))),
    })
}

/// Retrieves a page of the albums Qobuz features as new releases, in the
/// order Qobuz gives them.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to parse the JSON response
#[async_recursion]
#[must_use = "the album query must be awaited to retrieve its results"]
pub async fn new_releases(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    access_token: Option<String>,
    app_id: Option<String>,
) -> PagingResult<QobuzAlbum, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    let url = qobuz_api_endpoint!(
        FeaturedAlbums,
        &[],
        &[
            ("type", "new-releases"),
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id.clone(),
        access_token.clone(),
    )
    .await?;

    let (items, total) = album_page(&value)?;

    #[cfg(feature = "db")]
    let db = db.clone();

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            #[cfg(feature = "db")]
            let db = db.clone();
            let access_token = access_token.clone();
            let app_id = app_id.clone();

            Box::pin(async move {
                new_releases(
                    #[cfg(feature = "db")]
                    &db,
                    Some(offset),
                    Some(limit),
                    access_token,
                    app_id,
                )
                .await
            })
        }))),
    })
}

/// Reads a page of albums, with the total count, from a Qobuz response that
/// lists albums under `albums`.
fn album_page(value: &Value) -> Result<(Vec<QobuzAlbum>, u32), Error> {
    Ok((
        value.to_nested_value(&["albums", "items"])?,
        value.to_nested_value(&["albums", "total"])?,
    ))
}

/// Retrieves all of the user's favorite albums from Qobuz without pagination.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
pub async fn all_favorite_albums(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<Vec<QobuzAlbum>, Error> {
    let mut all_albums = vec![];

    let mut offset = 0;
    let limit = 100;

    loop {
        let albums = favorite_albums(
            #[cfg(feature = "db")]
            db,
            Some(offset),
            Some(limit),
            None,
            access_token.clone(),
            app_id.clone(),
        )
        .await?;

        all_albums.extend_from_slice(&albums);

        if !albums.has_more() {
            break;
        }

        offset += limit;
    }

    Ok(all_albums)
}

/// Adds an album to the user's Qobuz favorites.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
pub async fn add_favorite_album(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    album_id: &Id,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<(), Error> {
    let url = qobuz_api_endpoint!(AddFavorites, &[], &[("album_ids", &album_id.to_string()),]);

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::trace!("Received add favorite album response: {value:?}");

    Ok(())
}

/// Removes an album from the user's Qobuz favorites.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
pub async fn remove_favorite_album(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    album_id: &Id,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<(), Error> {
    let url = qobuz_api_endpoint!(
        RemoveFavorites,
        &[],
        &[("album_ids", &album_id.to_string()),]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::trace!("Received remove favorite album response: {value:?}");

    Ok(())
}

/// Retrieves a paginated list of tracks for a specific album from Qobuz.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while fetching the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to parse the JSON response
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the track query must be awaited to retrieve its results"]
pub async fn album_tracks(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    album_id: &Id,
    offset: Option<u32>,
    limit: Option<u32>,
    access_token: Option<String>,
    app_id: Option<String>,
) -> PagingResult<QobuzTrack, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    let url = qobuz_api_endpoint!(
        Album,
        &[],
        &[
            ("album_id", &album_id.to_string()),
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id.clone(),
        access_token.clone(),
    )
    .await?;

    log::trace!("Received album tracks response: {value:?}");

    let artist = value.to_nested_value(&["artist", "name"])?;
    let artist_id = value.to_nested_value(&["artist", "id"])?;
    let album = value.to_value("title")?;
    let album_type = value.to_value("release_type")?;
    let version = value.to_value("version")?;
    let image: Option<QobuzImage> = value.to_value("image")?;
    let items: Vec<QobuzTrack> = value
        .to_nested_value::<Vec<&Value>>(&["tracks", "items"])?
        .iter()
        .map(move |value| {
            QobuzTrack::from_value(
                value,
                artist,
                artist_id,
                album,
                &TryInto::<String>::try_into(album_id.clone())
                    .map_err(|e| ParseError::Parse(format!("album_id: {e:?}")))?,
                album_type,
                version,
                image.clone(),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let total = value.to_nested_value(&["tracks", "total"])?;

    #[cfg(feature = "db")]
    let db = db.clone();
    let album_id = album_id.clone();

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            #[cfg(feature = "db")]
            let db = db.clone();
            let album_id = album_id.clone();
            let access_token = access_token.clone();
            let app_id = app_id.clone();

            Box::pin(async move {
                album_tracks(
                    #[cfg(feature = "db")]
                    &db,
                    &album_id,
                    Some(offset),
                    Some(limit),
                    access_token,
                    app_id,
                )
                .await
            })
        }))),
    })
}

/// Retrieves detailed information about a specific track from Qobuz by ID.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
#[allow(clippy::too_many_arguments)]
pub async fn track(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    track_id: &Id,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<QobuzTrack, Error> {
    let url = qobuz_api_endpoint!(
        Track,
        &[],
        &[("track_id", &track_id.to_string()), ("limit", "0")]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::debug!("Received track response: {value:#?}");

    let album: QobuzAlbum = value.to_value("album")?;

    Ok(QobuzTrack::from_value(
        &value,
        &album.artist,
        album.artist_id,
        &album.title,
        album.id.as_ref(),
        album.album_type,
        album.version.as_deref(),
        album.image,
    )?)
}

/// Retrieves a paginated list of favorite tracks from Qobuz.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while fetching the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to parse the JSON response
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the track query must be awaited to retrieve its results"]
pub async fn favorite_tracks(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    access_token: Option<String>,
    app_id: Option<String>,
) -> PagingResult<QobuzTrack, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    let url = qobuz_api_endpoint!(
        Favorites,
        &[],
        &[
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
            ("type", "tracks"),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id.clone(),
        access_token.clone(),
    )
    .await?;

    let items: Vec<QobuzTrack> = value.to_nested_value(&["tracks", "items"])?;
    let total = value.to_nested_value(&["tracks", "total"])?;

    #[cfg(feature = "db")]
    let db = db.clone();

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            #[cfg(feature = "db")]
            let db = db.clone();
            let access_token = access_token.clone();
            let app_id = app_id.clone();

            Box::pin(async move {
                favorite_tracks(
                    #[cfg(feature = "db")]
                    &db,
                    Some(offset),
                    Some(limit),
                    access_token,
                    app_id,
                )
                .await
            })
        }))),
    })
}

/// Adds a track to the user's Qobuz favorites.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
pub async fn add_favorite_track(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    track_id: &Id,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<(), Error> {
    let url = qobuz_api_endpoint!(AddFavorites, &[], &[("track_ids", &track_id.to_string()),]);

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::trace!("Received add favorite track response: {value:?}");

    Ok(())
}

/// Removes a track from the user's Qobuz favorites.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
pub async fn remove_favorite_track(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    track_id: &Id,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<(), Error> {
    let url = qobuz_api_endpoint!(
        RemoveFavorites,
        &[],
        &[("track_ids", &track_id.to_string()),]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::trace!("Received remove favorite track response: {value:?}");

    Ok(())
}

/// Audio quality options for Qobuz track streaming.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum QobuzAudioQuality {
    /// MP3 320 kbps.
    Low,
    /// FLAC 16-bit 44.1kHz lossless.
    FlacLossless,
    /// FLAC 24-bit up to 96kHz high-resolution.
    FlacHiRes,
    /// FLAC 24-bit above 96kHz up to 192kHz highest resolution.
    FlacHighestRes,
}

impl QobuzAudioQuality {
    const fn as_format_id(self) -> u8 {
        match self {
            Self::Low => 5,
            Self::FlacLossless => 6,
            Self::FlacHiRes => 7,
            Self::FlacHighestRes => 27,
        }
    }

    /// What a file at this quality is: MP3 for `Low`, FLAC otherwise.
    #[must_use]
    pub const fn stream_format(self) -> StreamFormat {
        match self {
            Self::Low => StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3),
            Self::FlacLossless | Self::FlacHiRes | Self::FlacHighestRes => {
                StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac)
            }
        }
    }
}

impl From<AudioQualityTier> for QobuzAudioQuality {
    /// The best Qobuz quality at or below the tier. Qobuz's only lossy quality is MP3 at
    /// 320 kbps, so both lossy tiers get it.
    fn from(value: AudioQualityTier) -> Self {
        match value {
            AudioQualityTier::Low | AudioQualityTier::Standard => Self::Low,
            AudioQualityTier::Lossless => Self::FlacLossless,
            AudioQualityTier::HiRes => Self::FlacHiRes,
            AudioQualityTier::Highest => Self::FlacHighestRes,
        }
    }
}

/// Retrieves the streaming URL for a Qobuz track at the specified audio quality.
///
/// This function generates a signed request to obtain the direct file URL for streaming
/// or downloading a track. The URL is time-limited and requires proper authentication.
///
/// # Panics
///
/// * If the system clock returned a time earlier than the Unix epoch (January 1, 1970)
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
///
/// # Examples
///
/// ```rust,no_run
/// # #[cfg(feature = "db")]
/// # {
/// use moosicbox_music_models::id::Id;
/// use moosicbox_qobuz::{QobuzAudioQuality, track_file_url};
/// use switchy::database::profiles::LibraryDatabase;
///
/// # async fn example(db: LibraryDatabase) -> Result<(), moosicbox_qobuz::Error> {
/// let url = track_file_url(
///     &db,
///     &Id::from(123_u64),
///     QobuzAudioQuality::FlacLossless,
///     None,
///     None,
///     None,
/// )
/// .await?;
/// assert!(url.starts_with("http"));
/// # Ok(())
/// # }
/// # }
/// ```
#[allow(clippy::too_many_arguments)]
pub async fn track_file_url(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    track_id: &Id,
    quality: QobuzAudioQuality,
    access_token: Option<String>,
    app_id: Option<String>,
    app_secret: Option<String>,
) -> Result<String, Error> {
    #[cfg(feature = "db")]
    let app_secret = if let Some(app_secret) = app_secret {
        app_secret
    } else {
        let app_secrets = db::get_qobuz_app_secrets(db).await?;
        let app_secrets = app_secrets
            .iter()
            .find(|secret| secret.timezone == "berlin")
            .or_else(|| app_secrets.first())
            .ok_or(Error::NoAppSecretAvailable)?;

        app_secrets.secret.clone()
    };

    #[cfg(not(feature = "db"))]
    let app_secret = app_secret.ok_or(Error::NoAppSecretAvailable)?;

    let intent = "stream";
    let format_id = quality.as_format_id();
    let request_ts = switchy::time::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let request_sig = format!(
        "trackgetFileUrlformat_id{format_id}intent{intent}track_id{track_id}{request_ts}{app_secret}"
    );
    let request_sig = format!("{:x}", md5::compute(request_sig));

    let url = qobuz_api_endpoint!(
        TrackFileUrl,
        &[],
        &[
            ("track_id", &track_id.to_string()),
            ("format_id", &format_id.to_string()),
            ("intent", intent),
            ("request_ts", &request_ts.to_string()),
            ("request_sig", &request_sig),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::trace!("Received track file url response: {value:?}");

    let url = value.to_value("url")?;

    Ok(url)
}

/// Searches the Qobuz catalog for artists, albums, and tracks matching a query.
///
/// # Errors
///
/// * If the API request failed
/// * If there is a database error while saving the configuration
/// * If there is no access token available
/// * If there is no app ID available
/// * If failed to fetch the Qobuz login source
/// * If failed to fetch the Qobuz app bundle
/// * If failed to fetch the Qobuz app secrets
/// * If failed to fetch the Qobuz app ID
/// * If failed to parse the JSON response
#[allow(clippy::too_many_arguments)]
pub async fn search(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    query: &str,
    offset: Option<u32>,
    limit: Option<u32>,
    access_token: Option<String>,
    app_id: Option<String>,
) -> Result<QobuzSearchResults, Error> {
    let url = qobuz_api_endpoint!(
        Search,
        &[],
        &[
            ("query", query),
            ("offset", &offset.unwrap_or(0).to_string()),
            ("limit", &limit.unwrap_or(10).to_string()),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        app_id,
        access_token,
    )
    .await?;

    log::trace!("Received search response: {value:?}");

    Ok(value.to_value_type()?)
}

#[allow(unused)]
async fn fetch_login_source() -> Result<String, Error> {
    let url = qobuz_api_endpoint!(Login);

    Ok(CLIENT.get(&url).send().await?.text().await?)
}

#[allow(unused)]
fn search_bundle_version(login_source: &str) -> Option<String> {
    static BUNDLE_ID_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"<script src="/resources/(\d+\.\d+\.\d+-[a-z]\d{3})/bundle\.js"></script>"#,
        )
        .unwrap()
    });

    if let Some(caps) = BUNDLE_ID_REGEX.captures(login_source)
        && let Some(version) = caps.get(1)
    {
        let version = version.as_str();
        log::debug!("Found version={version}");
        return Some(version.to_string());
    }

    None
}

#[allow(unused)]
async fn fetch_bundle_source(bundle_version: &str) -> Result<String, Error> {
    let url = qobuz_api_endpoint!(Bundle, &[(":bundleVersion", bundle_version)]);

    Ok(CLIENT.get(&url).send().await?.text().await?)
}

fn capitalize(value: &str) -> String {
    let mut v: Vec<char> = value.chars().collect();
    v[0] = v[0].to_uppercase().next().unwrap();
    v.into_iter().collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppConfig {
    pub(crate) app_id: String,
    pub(crate) secrets: BTreeMap<String, String>,
}

#[allow(unused)]
pub(crate) fn search_app_config(bundle: &str) -> Result<AppConfig, Error> {
    static SEED_AND_TIMEZONE_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"[a-z]\.initialSeed\("([\w=]+)",window\.utimezone\.(.+?)\)"#).unwrap()
    });
    static INFO_AND_EXTRAS_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"name:"\w+/([^"]+)",info:"([\w=]+)",extras:"([\w=]+)""#).unwrap()
    });
    static APP_ID_REGEX: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"production:\{api:\{appId:"([^"]+)""#).unwrap());

    let app_id = if let Some(caps) = APP_ID_REGEX.captures(bundle) {
        if let Some(app_id) = caps.get(1) {
            let app_id = app_id.as_str();
            log::debug!("Found app_id={app_id}");
            app_id.to_string()
        } else {
            return Err(Error::NoAppId);
        }
    } else {
        return Err(Error::NoAppId);
    };

    let mut seed_timezones = vec![];

    for caps in SEED_AND_TIMEZONE_REGEX.captures_iter(bundle) {
        let seed = if let Some(seed) = caps.get(1) {
            let seed = seed.as_str();
            log::debug!("Found seed={seed}");
            seed.to_string()
        } else {
            return Err(Error::NoSeedAndTimezone);
        };
        let timezone = if let Some(timezone) = caps.get(2) {
            let timezone = timezone.as_str();
            log::debug!("Found timezone={timezone}");
            timezone.to_string()
        } else {
            return Err(Error::NoSeedAndTimezone);
        };

        seed_timezones.push((seed, timezone));
    }

    if seed_timezones.is_empty() {
        return Err(Error::NoSeedAndTimezone);
    }

    let mut name_info_extras = vec![];

    for caps in INFO_AND_EXTRAS_REGEX.captures_iter(bundle) {
        let name = if let Some(name) = caps.get(1) {
            let name = name.as_str();
            log::debug!("Found name={name}");
            name.to_string()
        } else {
            return Err(Error::NoInfoAndExtras);
        };
        let info = if let Some(info) = caps.get(2) {
            let info = info.as_str();
            log::debug!("Found info={info}");
            info.to_string()
        } else {
            return Err(Error::NoInfoAndExtras);
        };
        let extras = if let Some(extras) = caps.get(3) {
            let extras = extras.as_str();
            log::debug!("Found extras={extras}");
            extras.to_string()
        } else {
            return Err(Error::NoInfoAndExtras);
        };

        name_info_extras.push((name, info, extras));
    }

    if name_info_extras.is_empty() {
        return Err(Error::NoInfoAndExtras);
    }

    let mut secrets = BTreeMap::new();

    log::trace!("seed_timezones={seed_timezones:?}");
    for (seed, timezone) in seed_timezones {
        log::trace!("name_info_extras={name_info_extras:?}");
        let (_, info, _) = name_info_extras
            .iter()
            .find(|(name, _, _)| name.starts_with(&capitalize(&timezone)))
            .ok_or(Error::NoMatchingInfoForTimezone)
            .expect("No matching name for timezone");

        let secret_base64 = format!("{seed}{info}");
        let secret_base64 = &secret_base64[..44];
        let secret = general_purpose::STANDARD.decode(secret_base64)?;
        let secret = std::str::from_utf8(&secret)?.to_string();

        secrets.insert(timezone, secret);
    }

    Ok(AppConfig { app_id, secrets })
}

impl From<Error> for moosicbox_music_api::Error {
    fn from(err: Error) -> Self {
        match err {
            Error::HttpRequestFailed(status, _) => Self::HttpStatus {
                status,
                source: Box::new(err),
            },
            err => Self::Other(Box::new(err)),
        }
    }
}

/// Errors that can occur during Qobuz API configuration and initialization.
#[derive(Debug, thiserror::Error)]
pub enum QobuzConfigError {
    /// Database connection is missing (requires `db` feature).
    #[cfg(feature = "db")]
    #[error("Missing Db")]
    MissingDb,
    /// Database fetch error (requires `db` feature).
    #[cfg(feature = "db")]
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Music API error.
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// The username and password sign-in couldn't be set up (without the `db` feature).
    #[cfg(not(feature = "db"))]
    #[error(transparent)]
    Auth(#[from] moosicbox_api_auth::Error),
}

/// Builder for constructing a `QobuzMusicApi` instance with configuration options.
#[derive(Default)]
pub struct QobuzMusicApiBuilder {
    /// Database connection for persisting authentication tokens and configuration (requires `db` feature).
    #[cfg(feature = "db")]
    db: Option<LibraryDatabase>,
}

/// How Qobuz signs in: in a browser where there's a database to keep the
/// credentials in, since Qobuz no longer takes passwords from its web
/// player's app; else with a username and password.
#[cfg_attr(feature = "db", allow(clippy::unnecessary_wraps))]
fn sign_in_auth(
    #[cfg(feature = "db")] db: LibraryDatabase,
) -> Result<moosicbox_api_auth::Auth, QobuzConfigError> {
    #[cfg(feature = "db")]
    {
        Ok(sign_in::poll_auth(db).into())
    }

    #[cfg(not(feature = "db"))]
    {
        Ok(UsernamePasswordAuth::builder()
            .with_handler(|username, password| async move {
                user_login(&username, &password, None)
                    .await
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;
                Ok(true)
            })
            .build()?
            .into())
    }
}

impl QobuzMusicApiBuilder {
    /// Creates a new builder instance.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "db")]
            db: None,
        }
    }

    /// Sets the database connection (builder pattern, consumes self).
    #[cfg(feature = "db")]
    #[must_use]
    pub fn with_db(mut self, db: LibraryDatabase) -> Self {
        self.db = Some(db);
        self
    }

    /// Sets the database connection (mutable reference pattern).
    #[cfg(feature = "db")]
    pub fn db(&mut self, db: LibraryDatabase) -> &mut Self {
        self.db = Some(db);
        self
    }

    /// Builds a `QobuzMusicApi` instance with the configured settings.
    ///
    /// # Errors
    ///
    /// * If the `db` is missing
    #[allow(clippy::unused_async)]
    // Keep the async API consistent when database support is disabled.
    #[cfg_attr(not(feature = "db"), allow(clippy::unused_async_trait_impl))]
    pub async fn build(self) -> Result<QobuzMusicApi, QobuzConfigError> {
        #[cfg(feature = "db")]
        let db = self.db.ok_or(QobuzConfigError::MissingDb)?;

        #[cfg(not(feature = "db"))]
        let logged_in = false;
        #[cfg(feature = "db")]
        let logged_in = crate::db::get_qobuz_config(&db)
            .await
            .is_ok_and(|x| x.is_some());

        let auth = ApiAuth::builder()
            .with_configured(logged_in)
            .with_logged_in(logged_in)
            .with_auth(sign_in_auth(
                #[cfg(feature = "db")]
                db.clone(),
            )?)
            .with_validate_credentials({
                #[cfg(feature = "db")]
                let db = db.clone();
                move || {
                    #[cfg(feature = "db")]
                    let db = db.clone();
                    async move {
                        validate_credentials(
                            #[cfg(feature = "db")]
                            &db,
                        )
                        .await
                        .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)
                    }
                }
            });
        #[cfg(feature = "db")]
        let auth = auth.with_logout({
            let db = db.clone();
            move || {
                let db = db.clone();
                async move {
                    crate::db::delete_qobuz_configs(&db)
                        .await
                        .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)
                }
            }
        });
        #[cfg(feature = "db")]
        let auth = auth.with_account({
            let db = db.clone();
            move || {
                let db = db.clone();
                async move {
                    signed_in_account(&db)
                        .await
                        .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)
                }
            }
        });
        let auth = auth.build();

        if logged_in {
            switchy::unsync::task::spawn({
                let auth = auth.clone();
                async move {
                    if let Err(e) = auth.validate_credentials().await {
                        log::warn!("Failed to validate stored Qobuz credentials: {e}");
                    }
                }
            });
        }

        Ok(QobuzMusicApi {
            #[cfg(feature = "db")]
            db,
            auth,
        })
    }
}

/// Implementation of the `MusicApi` trait for Qobuz music service.
pub struct QobuzMusicApi {
    /// Database connection for storing authentication and configuration (requires `db` feature).
    #[cfg(feature = "db")]
    db: LibraryDatabase,
    /// Authentication manager for handling login and credential validation.
    auth: ApiAuth,
}

impl QobuzMusicApi {
    /// Creates a new builder for configuring and constructing a `QobuzMusicApi` instance.
    #[must_use]
    pub const fn builder() -> QobuzMusicApiBuilder {
        QobuzMusicApiBuilder::new()
    }

    #[cfg(test)]
    fn auth_state(&self) -> moosicbox_api_auth::AuthState {
        self.auth.state()
    }
}

#[async_trait]
impl MusicApi for QobuzMusicApi {
    fn source(&self) -> &ApiSource {
        &API_SOURCE
    }

    async fn artists(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
        _order: Option<ArtistOrder>,
        _order_direction: Option<ArtistOrderDirection>,
    ) -> PagingResult<Artist, moosicbox_music_api::Error> {
        Ok(favorite_artists(
            #[cfg(feature = "db")]
            &self.db,
            offset,
            limit,
            None,
            None,
        )
        .await?
        .inner_into())
    }

    async fn artist(&self, artist_id: &Id) -> Result<Option<Artist>, moosicbox_music_api::Error> {
        Ok(
            match artist(
                #[cfg(feature = "db")]
                &self.db,
                artist_id,
                None,
                None,
            )
            .await
            {
                Ok(artist) => Some(artist.into()),
                Err(e) => {
                    if let Error::HttpRequestFailed(status, _) = &e
                        && *status == 404
                    {
                        return Ok(None);
                    }

                    return Err(e.into());
                }
            },
        )
    }

    async fn add_artist(&self, artist_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(add_favorite_artist(
            #[cfg(feature = "db")]
            &self.db,
            artist_id,
            None,
            None,
        )
        .await?)
    }

    async fn remove_artist(&self, artist_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(remove_favorite_artist(
            #[cfg(feature = "db")]
            &self.db,
            artist_id,
            None,
            None,
        )
        .await?)
    }

    async fn artist_cover_source(
        &self,
        artist: &Artist,
        size: ImageCoverSize,
    ) -> Result<Option<ImageCoverSource>, moosicbox_music_api::Error> {
        let artist = crate::artist(
            #[cfg(feature = "db")]
            &self.db,
            &artist.id,
            None,
            None,
        )
        .await?;

        Ok(artist
            .image
            .as_ref()
            .and_then(|x| x.cover_url_for_size(size.into()))
            .map(|url| ImageCoverSource::RemoteUrl { url, headers: None }))
    }

    async fn albums(
        &self,
        request: &AlbumsRequest,
    ) -> PagingResult<Album, moosicbox_music_api::Error> {
        Ok(favorite_albums(
            #[cfg(feature = "db")]
            &self.db,
            request.page.as_ref().map(|x| x.offset),
            request.page.as_ref().map(|x| x.limit),
            request
                .filters
                .as_ref()
                .and_then(|x| x.album_type.map(Into::into)),
            None,
            None,
        )
        .await?
        .inner_try_into_map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?)
    }

    async fn album(&self, album_id: &Id) -> Result<Option<Album>, moosicbox_music_api::Error> {
        Ok(Some(
            album(
                #[cfg(feature = "db")]
                &self.db,
                album_id,
                None,
                None,
            )
            .await?
            .try_into()
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?,
        ))
    }

    async fn album_versions(
        &self,
        album_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<AlbumVersion, moosicbox_music_api::Error> {
        let offset = offset.unwrap_or(0);
        let limit = limit.unwrap_or(50);

        if limit == 0 || offset > 0 {
            return Ok(PagingResponse::empty());
        }

        let quality = album(
            #[cfg(feature = "db")]
            &self.db,
            album_id,
            None,
            None,
        )
        .await?
        .version_quality();

        let tracks = album_tracks(
            #[cfg(feature = "db")]
            &self.db,
            album_id,
            None,
            None,
            None,
            None,
        )
        .await?
        .with_rest_of_items_in_batches()
        .await?
        .into_iter()
        .map(Into::into)
        .collect();

        let items = vec![AlbumVersion {
            tracks,
            format: Some(AudioFormat::Flac),
            bit_depth: quality.bit_depth,
            sample_rate: quality.sample_rate,
            channels: Some(2),
            source: API_SOURCE.clone().into(),
        }];

        Ok(PagingResponse::new(
            Page::WithTotal {
                items,
                offset,
                limit,
                total: 1,
            },
            |_, _| Box::pin(async move { Ok(PagingResponse::empty()) }),
        ))
    }

    async fn artist_albums(
        &self,
        artist_id: &Id,
        album_type: Option<AlbumType>,
        offset: Option<u32>,
        limit: Option<u32>,
        _order: Option<AlbumOrder>,
        _order_direction: Option<AlbumOrderDirection>,
    ) -> PagingResult<Album, moosicbox_music_api::Error> {
        Ok(artist_albums(
            #[cfg(feature = "db")]
            &self.db,
            artist_id,
            offset,
            limit,
            album_type.map(Into::into),
            None,
            None,
            None,
            None,
            None,
        )
        .await?
        .inner_try_into_map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?)
    }

    async fn add_album(&self, album_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(add_favorite_album(
            #[cfg(feature = "db")]
            &self.db,
            album_id,
            None,
            None,
        )
        .await?)
    }

    async fn remove_album(&self, album_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(remove_favorite_album(
            #[cfg(feature = "db")]
            &self.db,
            album_id,
            None,
            None,
        )
        .await?)
    }

    async fn album_cover_source(
        &self,
        album: &Album,
        size: ImageCoverSize,
    ) -> Result<Option<ImageCoverSource>, moosicbox_music_api::Error> {
        let album = crate::album(
            #[cfg(feature = "db")]
            &self.db,
            &album.id,
            None,
            None,
        )
        .await?;

        Ok(album
            .image
            .as_ref()
            .and_then(|x| x.cover_url_for_size(size.into()))
            .map(|url| ImageCoverSource::RemoteUrl { url, headers: None }))
    }

    async fn tracks(
        &self,
        track_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
        _order: Option<TrackOrder>,
        _order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<Track, moosicbox_music_api::Error> {
        let Some(track_ids) = track_ids else {
            return Ok(favorite_tracks(
                #[cfg(feature = "db")]
                &self.db,
                offset,
                limit,
                None,
                None,
            )
            .await?
            .inner_into());
        };

        #[cfg(feature = "db")]
        let db = self.db.clone();

        moosicbox_music_api_helpers::tracks::tracks_by_ids(track_ids, offset, limit, move |id| {
            #[cfg(feature = "db")]
            let db = db.clone();

            async move {
                Ok(track(
                    #[cfg(feature = "db")]
                    &db,
                    &id,
                    None,
                    None,
                )
                .await?
                .into())
            }
        })
        .await
    }

    async fn album_tracks(
        &self,
        album_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
        _order: Option<TrackOrder>,
        _order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<Track, moosicbox_music_api::Error> {
        Ok(album_tracks(
            #[cfg(feature = "db")]
            &self.db,
            album_id,
            offset,
            limit,
            None,
            None,
        )
        .await?
        .inner_into())
    }

    async fn track(&self, track_id: &Id) -> Result<Option<Track>, moosicbox_music_api::Error> {
        Ok(Some(
            track(
                #[cfg(feature = "db")]
                &self.db,
                track_id,
                None,
                None,
            )
            .await?
            .into(),
        ))
    }

    async fn add_track(&self, track_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(add_favorite_track(
            #[cfg(feature = "db")]
            &self.db,
            track_id,
            None,
            None,
        )
        .await?)
    }

    async fn remove_track(&self, track_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(remove_favorite_track(
            #[cfg(feature = "db")]
            &self.db,
            track_id,
            None,
            None,
        )
        .await?)
    }

    async fn media_source(
        &self,
        track: TrackOrId,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, moosicbox_music_api::Error> {
        let quality = QobuzAudioQuality::from(quality.audio);
        let url = track_file_url(
            #[cfg(feature = "db")]
            &self.db,
            track.id(),
            quality,
            None,
            None,
            None,
        )
        .await?;

        Ok(track
            .track(self)
            .await?
            .map(|track| MediaStreamSource::RemoteUrl {
                url,
                format: quality.stream_format(),
                media: track.media_ref(),
                headers: None,
                expires_at: None,
            }))
    }

    async fn media_size(
        &self,
        _track: TrackOrId,
        source: &MediaStreamSource,
        _quality: PlaybackQuality,
    ) -> Result<Option<u64>, moosicbox_music_api::Error> {
        let MediaStreamSource::RemoteUrl { url, .. } = source else {
            return Ok(None);
        };

        Ok(get_content_length(url, None, None)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?)
    }

    fn supports_scan(&self) -> bool {
        cfg!(feature = "scan")
    }

    #[cfg(feature = "scan")]
    async fn enable_scan(&self) -> Result<(), moosicbox_music_api::Error> {
        moosicbox_music_api_helpers::scan::enable_scan(self, &self.db).await
    }

    #[cfg(feature = "scan")]
    async fn scan_enabled(&self) -> Result<bool, moosicbox_music_api::Error> {
        moosicbox_music_api_helpers::scan::scan_enabled(self, &self.db).await
    }

    #[cfg(feature = "scan")]
    async fn scan(&self) -> Result<(), moosicbox_music_api::Error> {
        moosicbox_music_api_helpers::scan::scan(self, &self.db).await
    }

    fn auth(&self) -> Option<&ApiAuth> {
        Some(&self.auth)
    }

    fn supports_new_releases(&self) -> bool {
        true
    }

    async fn new_releases(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Album, moosicbox_music_api::Error> {
        Ok(new_releases(
            #[cfg(feature = "db")]
            &self.db,
            offset,
            limit,
            None,
            None,
        )
        .await?
        .inner_try_into_map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?)
    }

    fn supports_search(&self) -> bool {
        true
    }

    async fn search(
        &self,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> Result<ApiSearchResultsResponse, moosicbox_music_api::Error> {
        let results = search(
            #[cfg(feature = "db")]
            &self.db,
            query,
            offset,
            limit,
            None,
            None,
        )
        .await?;

        Ok(results.into())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use moosicbox_api_auth::AuthState;
    use moosicbox_music_models::AlbumType;

    use crate::*;

    thread_local! {
        /// Where this thread's test runs a fake Qobuz API, if it does.
        pub(super) static FAKE_API_URL: std::cell::RefCell<Option<String>> =
            const { std::cell::RefCell::new(None) };
    }

    static TEST_LOGIN_SOURCE: &str = r#"</script>
        <script src="/resources/7.1.3-b011/bundle.js"></script>
        </body>"#;
    static TEST_BUNDLE_SOURCE: &str = r#"s,extra:o},production:{api:{appId:"123456789",appSecret{var e=window.__ENVIRONMENT__;return"recette"===e?d.initialSeed("YjBiMGIwYmQzYWRiMzNmY2Q2YTc0MD",window.utimezone.london):"integration"===e?d.initialSeed("MjBiMGIwYmQzYWRiMzNmY2Q2YTc0MD",window.utimezone.algier):d.initialSeed("MzBiMGIwYmQzYWRiMzNmY2Q2YTc0MD",window.utimezone.berlin)},d.string{offset:"GMT",name:"Europe/Dublin",info:"XXXXX",extras:"XXXXX"},{offset:"GMT",name:"Europe/Lisbon"},{offset:"GMT",name:"Europe/London",info:"VmMjU1NTU1NTU=YjBiMGIwYmQzMzMz",extras:"MzMzMzMzMzMzMDVmMjU4OTA1NTU="},{offset:"UTC",name:"UTC"},{offset:"GMT+01:00",name:"Africa/Algiers",info:"VmMjU1NTU1NTI=YjBiMGIwYmQzMzMz",extras:"MzMzMzMzMzMzMDVmMjU4OTA1NTU="},{offset:"GMT+01:00",name:"Africa/Windhoek"},{offset:"GMT+01:00",name:"Atlantic/Azores"},{offset:"GMT+01:00",name:"Atlantic/Stanley"},{offset:"GMT+01:00",name:"Europe/Amsterdam"},{offset:"GMT+01:00",name:"Europe/Paris",info:"XXXXX",extras:"XXXXX"},{offset:"GMT+01:00",name:"Europe/Belgrade"},{offset:"GMT+01:00",name:"Europe/Brussels"},{offset:"GMT+02:00",name:"Africa/Cairo"},{offset:"GMT+02:00",name:"Africa/Blantyre"},{offset:"GMT+02:00",name:"Asia/Beirut"},{offset:"GMT+02:00",name:"Asia/Damascus"},{offset:"GMT+02:00",name:"Asia/Gaza"},{offset:"GMT+02:00",name:"Asia/Jerusalem"},{offset:"GMT+02:00",name:"Europe/Berlin",info:"VmMjU1NTU1NTM=YjBiMGIwYmQzMzMz",extras:"MzMzMzMzMzMzMDVmMjU4OTA1NTU="},{offset:"GMT+03:00",name:"Africa/Addis_Ababa"},{offset:"GMT+03:00",name:"Asia/Riyadh89"},{offset:"GMT+03:00",name:"Europe/Minsk"},{offset:"GMT+03:30""#;

    fn day(date: &str) -> chrono::NaiveDate {
        chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap()
    }

    fn signed_in_as_me() -> Account {
        Account {
            name: Some("me@example.com".to_string()),
            ..Account::default()
        }
    }

    #[test]
    fn a_hi_res_subscription_shows_its_plan_country_and_best_quality() {
        let user = serde_json::json!({
            "id": 1,
            "email": "me@example.com",
            "country_code": "fr",
            "credential": {
                "id": 2,
                "label": "Studio",
                "parameters": {
                    "lossy_streaming": true,
                    "lossless_streaming": true,
                    "hires_streaming": true,
                    "label": "Studio Premier",
                    "short_label": "Studio",
                },
            },
            "subscription": {
                "offer": "studio",
                "end_date": "2027-01-01",
                "is_canceled": false,
            },
        });

        assert_eq!(
            login_account(&user, signed_in_as_me(), day("2026-12-05")),
            Account {
                name: Some("me@example.com".to_string()),
                subscription: Some("Studio".to_string()),
                country: Some("FR".to_string()),
                status: Some("Active".to_string()),
                max_bit_depth: Some(24),
                max_sample_rate: Some(192_000),
            }
        );
    }

    #[test]
    fn a_lossless_subscription_streams_cd_quality() {
        let user = serde_json::json!({
            "credential": {
                "parameters": { "lossless_streaming": true, "hires_streaming": false },
            },
            "subscription": { "offer": "premium", "is_canceled": true },
        });

        let account = login_account(&user, Account::default(), day("2026-12-05"));

        assert_eq!(account.subscription.as_deref(), Some("Premium"));
        assert_eq!(account.status.as_deref(), Some("Canceled"));
        assert_eq!(account.max_bit_depth, Some(16));
        assert_eq!(account.max_sample_rate, Some(44_100));
    }

    #[test]
    fn a_subscription_that_ended_is_expired() {
        let user = serde_json::json!({
            "subscription": { "offer": "studio", "end_date": "2026-01-01", "is_canceled": true },
        });

        let account = login_account(&user, Account::default(), day("2026-12-05"));

        assert_eq!(account.status.as_deref(), Some("Expired"));
    }

    #[test]
    fn a_free_account_shows_only_what_qobuz_says() {
        // Qobuz answers an account without a subscription with empty lists
        let user = serde_json::json!({
            "country_code": "US",
            "credential": { "parameters": [] },
            "subscription": null,
        });

        assert_eq!(
            login_account(&user, signed_in_as_me(), day("2026-12-05")),
            Account {
                name: Some("me@example.com".to_string()),
                country: Some("US".to_string()),
                ..Account::default()
            }
        );
    }

    #[cfg(feature = "db")]
    #[test]
    fn test_search_oauth_private_key() {
        // As the web player's sign-in passes it
        let bundle = r#"(0,g.setLoginLoading)(!0)),n.authenticate({privateKey:"6lz8C03UDIC7",code:t}).pipe("#;

        assert_eq!(
            search_oauth_private_key(bundle).as_deref(),
            Some("6lz8C03UDIC7")
        );
        assert_eq!(search_oauth_private_key(TEST_BUNDLE_SOURCE), None);
    }

    #[cfg(feature = "db")]
    #[test]
    fn test_sign_in_url_sends_the_browser_back() {
        let url = sign_in_url(
            "798273057",
            "http://localhost:8000/qobuz/auth/oauth-callback?state=abc",
        );

        assert_eq!(
            url,
            "https://www.qobuz.com/signin/oauth?ext_app_id=798273057&redirect_url=\
             http%3A%2F%2Flocalhost%3A8000%2Fqobuz%2Fauth%2Foauth-callback%3Fstate%3Dabc"
        );
    }

    #[cfg(feature = "db")]
    #[test]
    fn test_sign_in_token() {
        assert_eq!(
            sign_in_token(&serde_json::json!({"token": "t", "userId": 1})).as_deref(),
            Some("t")
        );
        assert_eq!(
            sign_in_token(&serde_json::json!({"user_auth_token": "u"})).as_deref(),
            Some("u")
        );
        assert_eq!(sign_in_token(&serde_json::json!({"token": ""})), None);
        assert_eq!(sign_in_token(&serde_json::json!({"userId": 1})), None);
    }

    #[switchy_async::test]
    async fn test_search_bundle_version() {
        let version =
            search_bundle_version(TEST_LOGIN_SOURCE).expect("Failed to search_bundle_version");

        assert_eq!(version, "7.1.3-b011");
    }

    #[switchy_async::test]
    async fn test_search_app_config() {
        let secrets = search_app_config(TEST_BUNDLE_SOURCE).expect("Failed to search_app_config");

        assert_eq!(
            secrets,
            AppConfig {
                app_id: "123456789".to_string(),
                secrets: BTreeMap::from([
                    (
                        "london".to_string(),
                        "b0b0b0bd3adb33fcd6a7405f25555555".to_string()
                    ),
                    (
                        "algier".to_string(),
                        "20b0b0bd3adb33fcd6a7405f25555552".to_string()
                    ),
                    (
                        "berlin".to_string(),
                        "30b0b0bd3adb33fcd6a7405f25555553".to_string()
                    )
                ])
            }
        );
    }

    #[test_log::test]
    fn an_answers_status_is_told_and_other_errors_are_not_answers() {
        let error = moosicbox_music_api::Error::from(Error::HttpRequestFailed(429, "busy".into()));
        let text = Error::HttpRequestFailed(429, "busy".into()).to_string();
        assert_eq!(error.to_string(), text);
        assert!(matches!(
            error,
            moosicbox_music_api::Error::HttpStatus { status: 429, .. }
        ));
        assert!(matches!(
            moosicbox_music_api::Error::from(Error::Unauthorized),
            moosicbox_music_api::Error::Other(_)
        ));
    }

    /// Runs a fake Qobuz API for this test, which takes the access token
    /// `new` and answers `user/login` with `login`. Returns its address.
    #[cfg(feature = "db")]
    fn fake_api(login: (u16, Value)) -> String {
        use std::io::{BufRead as _, BufReader, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let request = BufReader::new(stream.try_clone().unwrap())
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .to_lowercase();
                let (status, body) = if request.starts_with("post /user/login?") {
                    assert!(request.contains("user_auth_token=old"), "{request}");
                    login.clone()
                } else if request.contains("x-user-auth-token: new")
                    && request.contains("x-app-id: app")
                {
                    (200, serde_json::json!({ "answer": 42 }))
                } else {
                    (401, serde_json::json!({ "status": "error" }))
                };
                let body = body.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status} Fake\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        FAKE_API_URL.set(Some(url.clone()));
        url
    }

    /// Asks a fake Qobuz API something with an access token that expired.
    /// Returns its answer, and the access token saved after it.
    #[cfg(feature = "db")]
    async fn request_with_expired_token(login: (u16, Value)) -> (Result<Value, Error>, String) {
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_library(&*database).await.unwrap();
        let db = LibraryDatabase::from(Arc::new(database));
        db::create_qobuz_app_config(&db, "1", "app").await.unwrap();
        db::create_qobuz_config(&db, "old", 1, "me@example.com", "me")
            .await
            .unwrap();

        let url = fake_api(login);
        let answer = authenticated_request(&db, &format!("{url}/anything"), None, None).await;
        let config = db::get_qobuz_config(&db).await.unwrap().unwrap();
        assert_eq!(config.user_email, "me@example.com");

        (answer, config.access_token)
    }

    #[cfg(feature = "db")]
    #[test_log::test(switchy_async::test(no_simulator))]
    async fn an_expired_token_is_replaced_and_the_request_sent_again() {
        for login in [
            serde_json::json!({ "user_auth_token": "new", "access_token": "other" }),
            serde_json::json!({ "access_token": "new" }),
        ] {
            let (answer, saved) = request_with_expired_token((200, login)).await;

            assert_eq!(answer.unwrap(), serde_json::json!({ "answer": 42 }));
            assert_eq!(saved, "new");
        }
    }

    #[cfg(feature = "db")]
    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_refused_refresh_asks_to_sign_in_again() {
        // Whatever the body says, a refusal has no token to use
        let body = serde_json::json!({ "user_auth_token": "new" });

        let (answer, saved) = request_with_expired_token((401, body.clone())).await;
        let error = answer.unwrap_err();
        assert!(matches!(error, Error::Unauthorized), "{error:?}");
        assert!(error.to_string().contains("sign in to Qobuz again"));
        assert_eq!(saved, "old");

        let (answer, saved) = request_with_expired_token((503, body)).await;
        let error = answer.unwrap_err();
        assert!(
            matches!(error, Error::HttpRequestFailed(503, _)),
            "{error:?}"
        );
        assert_eq!(saved, "old");
    }

    #[cfg(feature = "db")]
    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_refresh_without_a_token_fails() {
        let (answer, saved) = request_with_expired_token((200, serde_json::json!({}))).await;

        let error = answer.unwrap_err();
        assert!(matches!(error, Error::NoSignInToken), "{error:?}");
        assert_eq!(saved, "old");
    }

    #[test_log::test(switchy_async::test)]
    async fn qobuz_auth_state_covers_stored_credential_outcomes() {
        let builder = QobuzMusicApi::builder();
        #[cfg(feature = "db")]
        let builder = {
            let database = switchy_database_connection::init_sqlite_sqlx(None)
                .await
                .unwrap();
            moosicbox_schema::migrate_library(&*database).await.unwrap();
            builder.with_db(std::sync::Arc::new(database).into())
        };
        let api = builder.build().await.unwrap();
        assert_eq!(api.auth_state(), AuthState::NotConfigured);

        assert!(
            api.auth
                .attempt_login(|_| async { Ok(true) })
                .await
                .unwrap()
        );
        assert_eq!(api.auth_state(), AuthState::Authenticated);

        api.auth.set_state(AuthState::Expired);
        assert_eq!(api.auth_state(), AuthState::Expired);

        assert!(
            api.auth
                .attempt_login(|_| async {
                    Err(
                        Box::new(std::io::Error::other("stored Qobuz credentials rejected"))
                            as Box<dyn std::error::Error + Send>,
                    )
                })
                .await
                .is_err()
        );
        assert_eq!(
            api.auth_state(),
            AuthState::Failed {
                message: "stored Qobuz credentials rejected".to_string()
            }
        );
    }

    #[test_log::test]
    fn test_format_title_without_version() {
        let title = "My Album";
        let result = format_title(title, None);
        assert_eq!(result, "My Album");
    }

    #[test_log::test]
    fn test_format_title_with_version() {
        let title = "My Album";
        let version = "Deluxe Edition";
        let result = format_title(title, Some(version));
        assert_eq!(result, "My Album - Deluxe Edition");
    }

    #[test_log::test]
    fn test_format_title_with_empty_version() {
        let title = "My Album";
        let version = "";
        let result = format_title(title, Some(version));
        assert_eq!(result, "My Album - ");
    }

    #[test_log::test]
    fn test_qobuz_album_release_type_try_from_str_all_variants() {
        assert_eq!(
            QobuzAlbumReleaseType::try_from("album").unwrap(),
            QobuzAlbumReleaseType::Album
        );
        assert_eq!(
            QobuzAlbumReleaseType::try_from("live").unwrap(),
            QobuzAlbumReleaseType::Live
        );
        assert_eq!(
            QobuzAlbumReleaseType::try_from("compilation").unwrap(),
            QobuzAlbumReleaseType::Compilation
        );
        assert_eq!(
            QobuzAlbumReleaseType::try_from("ep").unwrap(),
            QobuzAlbumReleaseType::Ep
        );
        assert_eq!(
            QobuzAlbumReleaseType::try_from("single").unwrap(),
            QobuzAlbumReleaseType::Single
        );
        assert_eq!(
            QobuzAlbumReleaseType::try_from("epmini").unwrap(),
            QobuzAlbumReleaseType::EpSingle
        );
        assert_eq!(
            QobuzAlbumReleaseType::try_from("epSingle").unwrap(),
            QobuzAlbumReleaseType::EpSingle
        );
        assert_eq!(
            QobuzAlbumReleaseType::try_from("other").unwrap(),
            QobuzAlbumReleaseType::Other
        );
        assert_eq!(
            QobuzAlbumReleaseType::try_from("download").unwrap(),
            QobuzAlbumReleaseType::Download
        );
    }

    #[test_log::test]
    fn test_qobuz_album_release_type_try_from_str_invalid() {
        let result = QobuzAlbumReleaseType::try_from("invalid_type");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_qobuz_album_release_type_from_album_type() {
        assert_eq!(
            QobuzAlbumReleaseType::from(AlbumType::Lp),
            QobuzAlbumReleaseType::Album
        );
        assert_eq!(
            QobuzAlbumReleaseType::from(AlbumType::Live),
            QobuzAlbumReleaseType::Live
        );
        assert_eq!(
            QobuzAlbumReleaseType::from(AlbumType::Compilations),
            QobuzAlbumReleaseType::Compilation
        );
        assert_eq!(
            QobuzAlbumReleaseType::from(AlbumType::EpsAndSingles),
            QobuzAlbumReleaseType::EpSingle
        );
        assert_eq!(
            QobuzAlbumReleaseType::from(AlbumType::Other),
            QobuzAlbumReleaseType::Other
        );
        assert_eq!(
            QobuzAlbumReleaseType::from(AlbumType::Download),
            QobuzAlbumReleaseType::Download
        );
    }

    #[test_log::test]
    fn test_album_type_from_qobuz_album_release_type() {
        assert_eq!(AlbumType::from(QobuzAlbumReleaseType::Album), AlbumType::Lp);
        assert_eq!(
            AlbumType::from(QobuzAlbumReleaseType::Live),
            AlbumType::Live
        );
        assert_eq!(
            AlbumType::from(QobuzAlbumReleaseType::Compilation),
            AlbumType::Compilations
        );
        // Ep, Single, and EpSingle all map to EpsAndSingles
        assert_eq!(
            AlbumType::from(QobuzAlbumReleaseType::Ep),
            AlbumType::EpsAndSingles
        );
        assert_eq!(
            AlbumType::from(QobuzAlbumReleaseType::Single),
            AlbumType::EpsAndSingles
        );
        assert_eq!(
            AlbumType::from(QobuzAlbumReleaseType::EpSingle),
            AlbumType::EpsAndSingles
        );
        assert_eq!(
            AlbumType::from(QobuzAlbumReleaseType::Other),
            AlbumType::Other
        );
        assert_eq!(
            AlbumType::from(QobuzAlbumReleaseType::Download),
            AlbumType::Download
        );
    }

    #[test_log::test]
    fn test_qobuz_audio_quality_format_id_mappings() {
        // These format IDs are used in Qobuz API requests and must be correct
        assert_eq!(QobuzAudioQuality::Low.as_format_id(), 5);
        assert_eq!(QobuzAudioQuality::FlacLossless.as_format_id(), 6);
        assert_eq!(QobuzAudioQuality::FlacHiRes.as_format_id(), 7);
        assert_eq!(QobuzAudioQuality::FlacHighestRes.as_format_id(), 27);
    }

    #[test_log::test]
    fn test_qobuz_audio_quality_from_audio_quality_tier() {
        for (tier, expected) in [
            (AudioQualityTier::Low, QobuzAudioQuality::Low),
            (AudioQualityTier::Standard, QobuzAudioQuality::Low),
            (AudioQualityTier::Lossless, QobuzAudioQuality::FlacLossless),
            (AudioQualityTier::HiRes, QobuzAudioQuality::FlacHiRes),
            (AudioQualityTier::Highest, QobuzAudioQuality::FlacHighestRes),
        ] {
            assert_eq!(QobuzAudioQuality::from(tier), expected, "{tier}");
        }
    }

    #[test_log::test]
    fn test_qobuz_audio_quality_stream_format() {
        assert_eq!(
            QobuzAudioQuality::Low.stream_format(),
            StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3)
        );
        for quality in [
            QobuzAudioQuality::FlacLossless,
            QobuzAudioQuality::FlacHiRes,
            QobuzAudioQuality::FlacHighestRes,
        ] {
            assert_eq!(
                quality.stream_format(),
                StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac),
                "{quality:?}"
            );
        }
    }

    #[test_log::test]
    fn test_replace_all_single_replacement() {
        let result = replace_all("/path/:id/resource", &[(":id", "123")]);
        assert_eq!(result, "/path/123/resource");
    }

    #[test_log::test]
    fn test_replace_all_multiple_replacements() {
        let result = replace_all(
            "/users/:userId/albums/:albumId",
            &[(":userId", "42"), (":albumId", "99")],
        );
        assert_eq!(result, "/users/42/albums/99");
    }

    #[test_log::test]
    fn test_replace_all_no_match() {
        let result = replace_all("/path/to/resource", &[(":id", "123")]);
        assert_eq!(result, "/path/to/resource");
    }

    #[test_log::test]
    fn test_replace_all_empty_params() {
        let result = replace_all("/path/to/resource", &[]);
        assert_eq!(result, "/path/to/resource");
    }

    #[test_log::test]
    fn test_attach_query_string_single_param() {
        let result = attach_query_string("https://api.example.com/endpoint", &[("key", "value")]);
        assert_eq!(result, "https://api.example.com/endpoint?key=value");
    }

    #[test_log::test]
    fn test_attach_query_string_multiple_params() {
        let result = attach_query_string(
            "https://api.example.com/endpoint",
            &[("offset", "0"), ("limit", "100"), ("type", "albums")],
        );
        assert_eq!(
            result,
            "https://api.example.com/endpoint?offset=0&limit=100&type=albums"
        );
    }

    #[test_log::test]
    fn test_attach_query_string_special_characters() {
        let result = attach_query_string(
            "https://api.example.com/search",
            &[("query", "hello world"), ("filter", "name=test")],
        );
        // URL encoding should be applied
        assert_eq!(
            result,
            "https://api.example.com/search?query=hello+world&filter=name%3Dtest"
        );
    }

    #[test_log::test]
    fn test_attach_query_string_empty_params() {
        let result = attach_query_string("https://api.example.com/endpoint", &[]);
        assert_eq!(result, "https://api.example.com/endpoint?");
    }

    #[test_log::test]
    fn test_capitalize_lowercase() {
        assert_eq!(capitalize("berlin"), "Berlin");
    }

    #[test_log::test]
    fn test_capitalize_already_capitalized() {
        assert_eq!(capitalize("Berlin"), "Berlin");
    }

    #[test_log::test]
    fn test_capitalize_all_caps() {
        assert_eq!(capitalize("BERLIN"), "BERLIN");
    }

    #[test_log::test]
    fn test_search_bundle_version_no_match() {
        let html = "<html><body>No bundle here</body></html>";
        let result = search_bundle_version(html);
        assert!(result.is_none());
    }

    #[test_log::test]
    fn test_search_app_config_no_app_id() {
        let bundle = r"some bundle content without app id";
        let result = search_app_config(bundle);
        assert!(matches!(result, Err(Error::NoAppId)));
    }

    #[test_log::test]
    fn test_search_app_config_no_seed_timezone() {
        let bundle = r#"production:{api:{appId:"123456789""#;
        let result = search_app_config(bundle);
        assert!(matches!(result, Err(Error::NoSeedAndTimezone)));
    }

    #[test_log::test]
    fn test_search_app_config_no_info_extras() {
        let bundle = r#"production:{api:{appId:"123456789"
        d.initialSeed("YjBiMGIwYmQzYWRiMzNmY2Q2YTc0MD",window.utimezone.london)"#;
        let result = search_app_config(bundle);
        assert!(matches!(result, Err(Error::NoInfoAndExtras)));
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_login_url() {
        let url = QobuzApiEndpoint::Login.to_url();
        assert_eq!(url, "https://play.qobuz.com/login");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_bundle_url() {
        let url = QobuzApiEndpoint::Bundle.to_url();
        assert_eq!(
            url,
            "https://play.qobuz.com/resources/:bundleVersion/bundle.js"
        );
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_user_login_url() {
        let url = QobuzApiEndpoint::UserLogin.to_url();
        assert_eq!(url, "https://www.qobuz.com/api.json/0.2/user/login");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_artist_url() {
        let url = QobuzApiEndpoint::Artist.to_url();
        assert_eq!(url, "https://www.qobuz.com/api.json/0.2/artist/get");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_artist_albums_url() {
        let url = QobuzApiEndpoint::ArtistAlbums.to_url();
        assert_eq!(
            url,
            "https://www.qobuz.com/api.json/0.2/artist/getReleasesList"
        );
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_featured_albums_url() {
        assert_eq!(
            QobuzApiEndpoint::FeaturedAlbums.to_url(),
            "https://www.qobuz.com/api.json/0.2/album/getFeatured"
        );
    }

    #[test_log::test]
    fn test_album_page_reads_the_albums_and_total() {
        let value = serde_json::json!({
            "albums": {
                "offset": 0,
                "limit": 1,
                "total": 500,
                "items": [{
                    "id": "abc123",
                    "qobuz_id": 42,
                    "title": "New Album",
                    "version": null,
                    "artist": { "id": 7, "name": "Someone" },
                    "maximum_bit_depth": 24,
                    "maximum_channel_count": 2,
                    "maximum_sampling_rate": 96.0,
                    "image": {
                        "thumbnail": "https://img/t.jpg",
                        "small": "https://img/s.jpg",
                        "large": "https://img/l.jpg",
                    },
                    "released_at": 1_764_201_600,
                    "release_date_original": "2026-11-27",
                    "duration": 2400,
                    "tracks_count": 10,
                    "parental_warning": false,
                    "popularity": 0,
                    "genre": { "id": 1, "name": "Pop", "slug": "pop" },
                }],
            },
        });

        let (albums, total) = album_page(&value).unwrap();

        assert_eq!(total, 500);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].id, "abc123");
        assert_eq!(albums[0].title, "New Album");
        assert_eq!(albums[0].artist, "Someone");
        assert_eq!(albums[0].release_date_original, "2026-11-27");
    }

    #[test_log::test]
    fn test_album_page_without_albums_is_an_error() {
        assert!(album_page(&serde_json::json!({ "message": "Invalid app" })).is_err());
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_album_url() {
        let url = QobuzApiEndpoint::Album.to_url();
        assert_eq!(url, "https://www.qobuz.com/api.json/0.2/album/get");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_track_url() {
        let url = QobuzApiEndpoint::Track.to_url();
        assert_eq!(url, "https://www.qobuz.com/api.json/0.2/track/get");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_track_file_url() {
        let url = QobuzApiEndpoint::TrackFileUrl.to_url();
        assert_eq!(url, "https://www.qobuz.com/api.json/0.2/track/getFileUrl");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_favorites_url() {
        let url = QobuzApiEndpoint::Favorites.to_url();
        assert_eq!(
            url,
            "https://www.qobuz.com/api.json/0.2/favorite/getUserFavorites"
        );
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_add_favorites_url() {
        let url = QobuzApiEndpoint::AddFavorites.to_url();
        assert_eq!(url, "https://www.qobuz.com/api.json/0.2/favorite/create");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_remove_favorites_url() {
        let url = QobuzApiEndpoint::RemoveFavorites.to_url();
        assert_eq!(url, "https://www.qobuz.com/api.json/0.2/favorite/delete");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_search_url() {
        let url = QobuzApiEndpoint::Search.to_url();
        assert_eq!(url, "https://www.qobuz.com/api.json/0.2/catalog/search");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_macro_basic() {
        let url = qobuz_api_endpoint!(Login);
        assert_eq!(url, "https://play.qobuz.com/login");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_macro_with_params() {
        let url = qobuz_api_endpoint!(Bundle, &[(":bundleVersion", "7.1.3-b011")]);
        assert_eq!(url, "https://play.qobuz.com/resources/7.1.3-b011/bundle.js");
    }

    #[test_log::test]
    fn test_qobuz_api_endpoint_macro_with_query() {
        let url = qobuz_api_endpoint!(Artist, &[], &[("artist_id", "12345"), ("limit", "10")]);
        assert_eq!(
            url,
            "https://www.qobuz.com/api.json/0.2/artist/get?artist_id=12345&limit=10"
        );
    }

    #[test_log::test]
    fn test_qobuz_album_sort_default() {
        assert_eq!(
            QobuzAlbumSort::default(),
            QobuzAlbumSort::ReleaseDateByPriority
        );
    }

    #[test_log::test]
    fn test_qobuz_album_order_default() {
        assert_eq!(QobuzAlbumOrder::default(), QobuzAlbumOrder::Desc);
    }

    #[test_log::test]
    fn test_qobuz_album_release_type_default() {
        assert_eq!(
            QobuzAlbumReleaseType::default(),
            QobuzAlbumReleaseType::Album
        );
    }
}
