//! Tidal music streaming service integration.
//!
//! This crate provides a Rust client for interacting with the Tidal music streaming API.
//! It implements the [`MusicApi`] trait to enable fetching artists, albums, tracks, and
//! search results from Tidal, as well as managing user favorites.
//!
//! # Features
//!
//! * OAuth 2.0 device authorization flow for authentication
//! * Fetch and manage favorite artists, albums, and tracks
//! * Search for music content across Tidal's catalog
//! * Retrieve track playback URLs and metadata
//! * Support for different audio quality levels (High, Lossless, Hi-Res Lossless)
//! * Optional database persistence for authentication tokens
//!
//! # Examples
//!
//! ```rust,no_run
//! # #[cfg(feature = "db")]
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! # use switchy::database::profiles::LibraryDatabase;
//! # let db: LibraryDatabase = panic!("This is example code");
//! use moosicbox_tidal::TidalMusicApi;
//!
//! let api = TidalMusicApi::builder()
//!     .with_db(db)
//!     .build()
//!     .await?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "api")]
/// HTTP API endpoints for Tidal integration.
///
/// Provides Actix Web route handlers for device authorization, favorites management,
/// track retrieval, and search functionality.
pub mod api;
pub mod credentials;
#[cfg(feature = "db")]
/// Database operations for persisting Tidal authentication credentials.
///
/// Handles storage and retrieval of OAuth tokens and user configuration.
pub mod db;

#[cfg(feature = "db")]
mod pkce;

/// Tidal API data models and type conversions.
///
/// Contains structs representing Tidal artists, albums, tracks, and search results,
/// along with conversions to/from `MoosicBox` common types.
pub mod models;

use std::sync::{Arc, LazyLock};

use itertools::Itertools as _;
use models::{TidalAlbum, TidalArtist, TidalSearchResults, TidalTrack};
#[cfg(feature = "db")]
use switchy::database::{DatabaseError, profiles::LibraryDatabase};

use async_recursion::async_recursion;
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose};
use moosicbox_api_auth::{
    Account, ApiAuth,
    poll::{DeviceAuthorization, PollAuth},
};
use moosicbox_files::get_content_length;
use moosicbox_json_utils::{
    MissingValue, ParseError, ToValueType, database::AsModelResult as _, serde_json::ToValue,
};
use moosicbox_menu_models::AlbumVersion;
use moosicbox_music_api::{
    MusicApi, TrackOrId,
    models::{
        AlbumOrder, AlbumOrderDirection, AlbumsRequest, ArtistOrder, ArtistOrderDirection,
        AudioQualityTier, ImageCoverSize, ImageCoverSource, MediaQualityRequest, MediaStreamSource,
        Playable as _, SegmentedStream, StreamFormat, TrackOrder, TrackOrderDirection,
        search::api::ApiSearchResultsResponse, segmented_stream_format,
    },
};
use moosicbox_music_models::{
    Album, AlbumSort, AlbumType, ApiSource, Artist, AudioFormat, PlaybackQuality, Track,
    id::Id,
    lyrics::{Lyrics, LyricsSource},
};
use moosicbox_paging::{Page, PagingResponse, PagingResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum_macros::{AsRefStr, EnumString};
use switchy::http::models::Method;
use switchy_async::sync::Mutex;
use url::form_urlencoded;

/// Errors that can occur when interacting with the Tidal API.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No user ID is available for the authenticated session.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// Failed to parse JSON data from the API response.
    #[error(transparent)]
    Parse(#[from] ParseError),
    /// HTTP request error from the underlying HTTP client.
    #[error(transparent)]
    Http(#[from] switchy::http::Error),
    /// Database operation failed.
    #[cfg(feature = "db")]
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// Failed to retrieve Tidal configuration from the database.
    #[cfg(feature = "db")]
    #[error(transparent)]
    TidalConfig(#[from] db::GetTidalConfigError),
    /// No access token is available for authentication.
    #[error("No access token available")]
    NoAccessTokenAvailable,
    /// Request was rejected due to invalid or missing authentication.
    #[error("Unauthorized")]
    Unauthorized,
    /// API request failed with an error message.
    #[error("Request failed (error {0})")]
    RequestFailed(String),
    /// HTTP request failed with a specific status code and message.
    #[error("Request failed (error {0}): {1}")]
    HttpRequestFailed(u16, String),
    /// Maximum number of retry attempts has been exceeded.
    #[error("MaxFailedAttempts")]
    MaxFailedAttempts,
    /// API response did not include an expected body.
    #[error("No response body")]
    NoResponseBody,
    /// Failed to serialize or deserialize JSON data.
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    /// A track's playback manifest can't be played.
    #[error("Unsupported Tidal playback manifest: {0}")]
    Manifest(String),
    /// A track's DASH playback manifest couldn't be read.
    #[error(transparent)]
    Dash(#[from] moosicbox_dash::ParseError),
    /// Tidal wouldn't let a sign-in play under the playback client.
    #[error(
        "Tidal wouldn't let this sign-in play under the playback client. Press Sign in \
         again to sign in with Tidal's sign-in page instead"
    )]
    SignInNotMovable,
}

/// Device type for Tidal API requests.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum TidalDeviceType {
    /// Browser-based device type for web applications.
    Browser,
}

trait ToUrl {
    fn to_url(&self) -> String;
}

enum TidalApiEndpoint {
    DeviceAuthorization,
    AuthorizationToken,
    Artist,
    FavoriteArtists,
    AddFavoriteArtist,
    RemoveFavoriteArtist,
    Album,
    FavoriteAlbums,
    AddFavoriteAlbum,
    RemoveFavoriteAlbum,
    ArtistAlbums,
    Track,
    FavoriteTracks,
    AddFavoriteTrack,
    RemoveFavoriteTrack,
    AlbumTracks,
    TrackUrl,
    TrackPlaybackInfo,
    TrackLyrics,
    Search,
    NewReleases,
    UserSubscription,
}

static CLIENT: LazyLock<switchy::http::Client> =
    LazyLock::new(|| switchy::http::Client::builder().build().unwrap());

static TIDAL_AUTH_API_BASE_URL: &str = "https://auth.tidal.com/v1";
static TIDAL_API_BASE_URL: &str = "https://api.tidal.com/v1";

/// The API source identifier for Tidal.
pub static API_SOURCE: LazyLock<ApiSource> =
    LazyLock::new(|| ApiSource::register("Tidal", "Tidal"));

impl ToUrl for TidalApiEndpoint {
    fn to_url(&self) -> String {
        match self {
            Self::DeviceAuthorization => {
                format!("{TIDAL_AUTH_API_BASE_URL}/oauth2/device_authorization")
            }
            Self::AuthorizationToken => format!("{TIDAL_AUTH_API_BASE_URL}/oauth2/token"),
            Self::Artist => format!("{TIDAL_API_BASE_URL}/artists/:artistId"),
            Self::FavoriteArtists | Self::AddFavoriteArtist => {
                format!("{TIDAL_API_BASE_URL}/users/:userId/favorites/artists")
            }
            Self::RemoveFavoriteArtist => {
                format!("{TIDAL_API_BASE_URL}/users/:userId/favorites/artists/:artistId")
            }
            Self::Album => format!("{TIDAL_API_BASE_URL}/albums/:albumId"),
            Self::FavoriteAlbums => format!("{TIDAL_API_BASE_URL}/users/:userId/favorites/albums"),
            Self::AddFavoriteAlbum => {
                format!("{TIDAL_API_BASE_URL}/users/:userId/favorites/albums")
            }
            Self::RemoveFavoriteAlbum => {
                format!("{TIDAL_API_BASE_URL}/users/:userId/favorites/albums/:albumId")
            }
            Self::ArtistAlbums => format!("{TIDAL_API_BASE_URL}/artists/:artistId/albums"),
            Self::Track => format!("{TIDAL_API_BASE_URL}/tracks/:trackId"),
            Self::FavoriteTracks => format!("{TIDAL_API_BASE_URL}/users/:userId/favorites/tracks"),
            Self::AddFavoriteTrack => {
                format!("{TIDAL_API_BASE_URL}/users/:userId/favorites/tracks")
            }
            Self::RemoveFavoriteTrack => {
                format!("{TIDAL_API_BASE_URL}/users/:userId/favorites/tracks/:trackId")
            }
            Self::AlbumTracks => format!("{TIDAL_API_BASE_URL}/albums/:albumId/tracks"),
            Self::TrackUrl => format!("{TIDAL_API_BASE_URL}/tracks/:trackId/urlpostpaywall"),
            Self::TrackPlaybackInfo => {
                format!("{TIDAL_API_BASE_URL}/tracks/:trackId/playbackinfopostpaywall")
            }
            Self::TrackLyrics => format!("{TIDAL_API_BASE_URL}/tracks/:trackId/lyrics"),
            Self::Search => format!("{TIDAL_API_BASE_URL}/search/top-hits"),
            Self::NewReleases => format!("{TIDAL_API_BASE_URL}/featured/new/albums"),
            Self::UserSubscription => format!("{TIDAL_API_BASE_URL}/users/:userId/subscription"),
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

/// Constructs Tidal API endpoint URLs with optional parameters and query strings.
///
/// # Examples
///
/// ```ignore
/// // Basic endpoint
/// let url = tidal_api_endpoint!(Album);
///
/// // With URL parameters
/// let url = tidal_api_endpoint!(Album, &[(":albumId", "123")]);
///
/// // With URL parameters and query string
/// let url = tidal_api_endpoint!(Album, &[(":albumId", "123")], &[("locale", "en_US")]);
/// ```
#[macro_export]
macro_rules! tidal_api_endpoint {
    ($name:ident $(,)?) => {
        TidalApiEndpoint::$name.to_url()
    };

    ($name:ident, $params:expr) => {
        replace_all(&tidal_api_endpoint!($name), $params)
    };

    ($name:ident, $params:expr, $query:expr) => {
        attach_query_string(&tidal_api_endpoint!($name, $params), $query)
    };
}

/// Initiates the OAuth 2.0 device authorization flow for Tidal.
///
/// Returns a JSON object containing the verification URL and device code that the user
/// needs to authorize the application. Optionally opens the verification URL in the
/// default browser if `open` is `true`.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
pub async fn device_authorization(client_id: String, open: bool) -> Result<Value, Error> {
    let url = tidal_api_endpoint!(DeviceAuthorization);

    let params = serde_json::json!({
        "client_id": &client_id,
        "scope": "r_usr w_usr w_sub",
    });

    let value: Value = CLIENT.post(&url).form(&params).send().await?.json().await?;

    let verification_uri_complete = value.to_value::<&str>("verificationUriComplete")?;
    let device_code = value.to_value::<&str>("deviceCode")?;

    let url = format!("https://{verification_uri_complete}");

    if open {
        match open::that(&url) {
            Ok(()) => {
                log::debug!("Opened url in default browser");
            }
            Err(err) => {
                log::error!("Failed to open url in default web browser: {err:?}");
            }
        }
    }

    Ok(serde_json::json!({
        "url": url,
        "deviceCode": device_code,
    }))
}

/// Exchanges a device code for an access token in the OAuth 2.0 flow.
///
/// Polls the Tidal API to check if the user has authorized the device. If successful,
/// returns the access token and optionally persists it to the database if `persist` is `true`.
///
/// # Panics
///
/// * If failed to serialize user `Value` to string
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
pub async fn device_authorization_token(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    client_id: String,
    client_secret: String,
    device_code: String,
    #[cfg(feature = "db")] persist: Option<bool>,
) -> Result<Value, Error> {
    let url = tidal_api_endpoint!(AuthorizationToken);

    let params = serde_json::json!({
        "client_id": &client_id,
        "client_secret": &client_secret,
        "device_code": &device_code,
        "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
        "scope": "r_usr w_usr w_sub",
    });

    let value: Value = CLIENT.post(&url).form(&params).send().await?.json().await?;

    log::trace!("Received value {value:?}");

    let access_token = value.to_value::<&str>("access_token")?;
    let refresh_token = value.to_value::<&str>("refresh_token")?;

    #[cfg(feature = "db")]
    if persist.unwrap_or(false) {
        let client_name = value.to_value("clientName")?;
        let expires_in = value.to_value("expires_in")?;
        let scope = value.to_value("scope")?;
        let token_type = value.to_value("token_type")?;
        let user = serde_json::to_string(value.to_value::<&Value>("user")?).unwrap();
        let user_id = value.to_value("user_id")?;

        db::create_tidal_config(
            db,
            &client_id,
            access_token,
            refresh_token,
            client_name,
            expires_in,
            scope,
            token_type,
            &user,
            user_id,
        )
        .await?;
    }

    Ok(serde_json::json!({
        "accessToken": access_token,
        "refreshToken": refresh_token,
    }))
}

struct TidalCredentials {
    access_token: String,
    client_id: Option<String>,
    refresh_token: Option<String>,
    #[cfg(feature = "db")]
    persist: bool,
}

#[allow(clippy::unused_async)]
async fn fetch_credentials(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    access_token: Option<String>,
) -> Result<TidalCredentials, Error> {
    #[cfg(feature = "db")]
    {
        Ok(if let Some(access_token) = access_token {
            log::debug!("Using passed access_token");
            Some(Ok(TidalCredentials {
                access_token,
                client_id: None,
                refresh_token: None,
                persist: false,
            }))
        } else {
            log::debug!("Fetching db Tidal config");

            match db::get_tidal_config(db).await {
                Ok(Some(config)) => {
                    log::debug!("Using db Tidal config");
                    Some(Ok(TidalCredentials {
                        access_token: config.access_token,
                        client_id: Some(config.client_id),
                        refresh_token: Some(config.refresh_token),
                        persist: true,
                    }))
                }
                Ok(None) => {
                    log::debug!("No Tidal config available");
                    None
                }
                Err(err) => {
                    log::error!("Failed to get Tidal config: {err:?}");
                    Some(Err(err))
                }
            }
        }
        .ok_or(Error::NoAccessTokenAvailable)??)
    }

    #[cfg(not(feature = "db"))]
    {
        Ok(TidalCredentials {
            access_token: access_token.ok_or(Error::NoAccessTokenAvailable)?,
            client_id: None,
            refresh_token: None,
        })
    }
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
        None,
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
            | Error::RequestFailed(..)
            | Error::HttpRequestFailed(..)
            | Error::MaxFailedAttempts
            | Error::NoResponseBody
            | Error::Serde(..)
            | Error::Manifest(..)
            | Error::Dash(..)
            | Error::SignInNotMovable => Err(e),
            #[cfg(feature = "db")]
            Error::Database(_) | Error::TidalConfig(_) => Err(e),
        }
    } else {
        log::debug!("validate_credentials: success");
        Ok(true)
    }
}

async fn authenticated_request(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    url: &str,
    access_token: Option<String>,
) -> Result<Value, Error> {
    authenticated_request_inner(
        #[cfg(feature = "db")]
        db,
        Method::Get,
        url,
        access_token,
        None,
        None,
        1,
    )
    .await?
    .ok_or_else(|| Error::NoResponseBody)
}

async fn authenticated_post_request(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    url: &str,
    access_token: Option<String>,
    body: Option<Value>,
    form: Option<Value>,
) -> Result<Option<Value>, Error> {
    authenticated_request_inner(
        #[cfg(feature = "db")]
        db,
        Method::Post,
        url,
        access_token,
        body,
        form,
        1,
    )
    .await
}

async fn authenticated_delete_request(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    url: &str,
    access_token: Option<String>,
) -> Result<Option<Value>, Error> {
    authenticated_request_inner(
        #[cfg(feature = "db")]
        db,
        Method::Delete,
        url,
        access_token,
        None,
        None,
        1,
    )
    .await
}

#[async_recursion]
async fn authenticated_request_inner(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    method: Method,
    url: &str,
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
        access_token,
    )
    .await?;

    let mut request = CLIENT.request(method, url).header(
        switchy::http::Header::Authorization.as_ref(),
        &format!("Bearer {}", credentials.access_token),
    );

    if let Some(form) = &form {
        request = request.form(form);
    }
    if let Some(body) = &body {
        request = request.json(body);
    }

    log::debug!("Sending authenticated {method} request to {url}");
    let response = request.send().await?;

    let status: u16 = response.status().into();

    log::debug!("Received authenticated request response status: {status}");

    match status {
        401 => {
            // Tidal says why: an expired token, or a request it won't allow
            // this sign-in, which a new token doesn't fix
            let reason = response.text().await.unwrap_or_default();
            log::warn!("Tidal refused {method} {url} (401): {reason}");
            let token_problem = is_token_problem(&reason);
            let Some(refresh_token) = &credentials.refresh_token else {
                log::debug!("No refresh_token available. Unauthorized");
                return Err(if token_problem {
                    Error::Unauthorized
                } else {
                    Error::HttpRequestFailed(status, reason)
                });
            };
            // Tidal decides what each client may play: a request refused under
            // another client is retried once the sign-in moves to the playback client
            let playback = playback_client(
                #[cfg(feature = "db")]
                db,
            )
            .await;
            let moves_client = credentials.client_id.as_deref() != Some(playback.id.as_str());
            if !token_problem && !moves_client {
                return Err(Error::HttpRequestFailed(status, reason));
            }

            authenticated_request_inner(
                #[cfg(feature = "db")]
                db,
                method,
                url,
                Some(
                    refetch_access_token(
                        #[cfg(feature = "db")]
                        db,
                        refresh_token,
                        #[cfg(feature = "db")]
                        credentials.persist,
                    )
                    .await?,
                ),
                body,
                form,
                attempt + 1,
            )
            .await
        }
        400..=599 => Err(Error::HttpRequestFailed(
            status,
            response.text().await.unwrap_or_default(),
        )),
        _ => match response.json::<Value>().await {
            Ok(value) => Ok(Some(value)),
            Err(switchy::http::Error::Decode) => Ok(None),
            Err(e) => Err(Error::Http(e)),
        },
    }
}

/// The client to play under: the one the profile set in its settings, else
/// [`credentials::default_playback_client`].
#[cfg_attr(not(feature = "db"), allow(clippy::unused_async))]
async fn playback_client(#[cfg(feature = "db")] db: &LibraryDatabase) -> credentials::Client {
    #[cfg(feature = "db")]
    match db::get_tidal_playback_client(db).await {
        Ok(Some((id, secret))) => {
            return credentials::Client { id, secret };
        }
        Ok(None) => {}
        Err(e) => log::warn!("Couldn't read the Tidal playback client: {e:?}"),
    }

    credentials::default_playback_client()
}

/// Refreshes the sign-in's access token under the playback client, which the
/// token then belongs to.
async fn refetch_access_token(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    refresh_token: &str,
    #[cfg(feature = "db")] persist: bool,
) -> Result<String, Error> {
    let client = playback_client(
        #[cfg(feature = "db")]
        db,
    )
    .await;
    log::debug!("Refetching access token under client {}", client.id);
    let url = tidal_api_endpoint!(AuthorizationToken);

    let params = refresh_params(&client, refresh_token);

    let response = CLIENT.post(&url).form(&params).send().await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_default();
        log::error!("Failed to refresh the Tidal access token ({status:?}): {message}");
        return Err(Error::HttpRequestFailed(status.into(), message));
    }

    let value: Value = response.json().await?;

    let access_token = value.to_value::<&str>("access_token")?;

    #[cfg(feature = "db")]
    if persist {
        // Tidal may rotate the refresh token, and the sign-in keeps the newest
        let new_refresh_token = value
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|x| !x.is_empty())
            .unwrap_or(refresh_token);
        let current = db::get_tidal_config(db).await?;
        // Not every client's answer has every detail: the sign-in keeps its own
        let text = |name: &str, default: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .map_or_else(|| default.to_string(), ToString::to_string)
        };
        let client_name = text(
            "clientName",
            current
                .as_ref()
                .map_or("MoosicBox", |x| x.client_name.as_str()),
        );
        let scope = text(
            "scope",
            current
                .as_ref()
                .map_or("r_usr w_usr w_sub", |x| x.scope.as_str()),
        );
        let token_type = text(
            "token_type",
            current.as_ref().map_or("Bearer", |x| x.token_type.as_str()),
        );
        let expires_in = value.to_value("expires_in")?;
        let user = value.get("user").map_or_else(
            || {
                current
                    .as_ref()
                    .map_or_else(|| "{}".to_string(), |x| x.user.clone())
            },
            Value::to_string,
        );
        let user_id = match value.get("user_id").and_then(Value::as_u64) {
            Some(user_id) => user_id,
            None => current
                .as_ref()
                .map(|x| x.user_id)
                .ok_or(Error::NoUserIdAvailable)?,
        };
        let user_id = u32::try_from(user_id).map_err(|_| Error::NoUserIdAvailable)?;

        if new_refresh_token != refresh_token {
            db::delete_tidal_config(db, refresh_token).await?;
        }
        db::create_tidal_config(
            db,
            &client.id,
            access_token,
            new_refresh_token,
            &client_name,
            expires_in,
            &scope,
            &token_type,
            &user,
            user_id,
        )
        .await?;
    }

    Ok(access_token.to_string())
}

/// Whether a sign-in from Tidal's device flow failed to move to the playback
/// client, so sign-ins use Tidal's PKCE sign-in instead.
#[cfg(feature = "db")]
static DEVICE_SIGN_IN_CANT_MOVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Moves the saved sign-in to the playback client, refreshing its token under
/// it, which the token then belongs to.
///
/// # Errors
///
/// * If there's no saved sign-in, or Tidal refuses the refresh
#[cfg(feature = "db")]
async fn move_sign_in_to_playback_client(db: &LibraryDatabase) -> Result<(), Error> {
    let (_, refresh_token) = db::get_tidal_access_tokens(db)
        .await?
        .ok_or(Error::NoAccessTokenAvailable)?;

    refetch_access_token(db, &refresh_token, true).await?;

    Ok(())
}

/// Whether Tidal's reason for a 401 is about the access token, which a new
/// token could fix. Tidal's 4xxx sub-statuses are about the asset asked for,
/// such as 4005 "Asset is not ready for playback", and a new token doesn't
/// change those.
fn is_token_problem(reason: &str) -> bool {
    let sub_status = serde_json::from_str::<Value>(reason)
        .ok()
        .and_then(|x| x.get("subStatus").and_then(Value::as_u64));

    !sub_status.is_some_and(|x| (4000..5000).contains(&x))
}

/// The form that refreshes a sign-in's access token under `client`, with its
/// secret when the client authenticates.
fn refresh_params(client: &credentials::Client, refresh_token: &str) -> Value {
    let mut params = serde_json::json!({
        "client_id": client.id,
        "refresh_token": refresh_token,
        "grant_type": "refresh_token",
        "scope": "r_usr w_usr w_sub",
    });

    if let Some(secret) = &client.secret {
        params["client_secret"] = Value::String(secret.clone());
    }

    params
}

/// Order field for artist queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum TidalArtistOrder {
    /// Order artists by date added to favorites.
    Date,
}

/// Sort direction for artist queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum TidalArtistOrderDirection {
    /// Ascending order (oldest to newest).
    Asc,
    /// Descending order (newest to oldest).
    Desc,
}

/// Fetches the user's favorite artists from Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
/// * If no user ID is available
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the artist query must be awaited to retrieve its results"]
pub async fn favorite_artists(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    order: Option<TidalArtistOrder>,
    order_direction: Option<TidalArtistOrderDirection>,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> PagingResult<TidalArtist, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        match db::get_tidal_config(db).await {
            Ok(Some(config)) => Some(config.user_id),
            _ => None,
        }
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        FavoriteArtists,
        &[(":userId", &user_id.to_string())],
        &[
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
            ("order", order.unwrap_or(TidalArtistOrder::Date).as_ref()),
            (
                "orderDirection",
                order_direction
                    .unwrap_or(TidalArtistOrderDirection::Desc)
                    .as_ref(),
            ),
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token.clone(),
    )
    .await?;

    log::trace!("Received favorite artists response: {value:?}");

    let items = value
        .to_value::<Option<Vec<&Value>>>("items")?
        .ok_or_else(|| Error::RequestFailed(format!("{value:?}")))?
        .into_iter()
        .map(|value| value.to_value("item"))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| Error::RequestFailed(format!("{e:?}: {value:?}")))?;

    let total = value.to_value("totalNumberOfItems")?;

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
            let country_code = country_code.clone();
            let locale = locale.clone();
            let access_token = access_token.clone();

            Box::pin(async move {
                favorite_artists(
                    #[cfg(feature = "db")]
                    &db,
                    Some(offset),
                    Some(limit),
                    order,
                    order_direction,
                    country_code,
                    locale,
                    device_type,
                    access_token,
                    Some(user_id),
                )
                .await
            })
        }))),
    })
}

/// Adds an artist to the user's favorites on Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn add_favorite_artist(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    artist_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> Result<(), Error> {
    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        match db::get_tidal_config(db).await {
            Ok(Some(config)) => Some(config.user_id),
            _ => None,
        }
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        AddFavoriteArtist,
        &[(":userId", &user_id.to_string())],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_post_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
        None,
        Some(serde_json::json!({ "artistId": &artist_id })),
    )
    .await?;

    log::trace!("Received add favorite artist response: {value:?}");

    Ok(())
}

/// Removes an artist from the user's favorites on Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn remove_favorite_artist(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    artist_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> Result<(), Error> {
    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        match db::get_tidal_config(db).await {
            Ok(Some(config)) => Some(config.user_id),
            _ => None,
        }
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        RemoveFavoriteArtist,
        &[
            (":userId", &user_id.to_string()),
            (":artistId", &artist_id.to_string())
        ],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_delete_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    log::trace!("Received remove favorite artist response: {value:?}");

    Ok(())
}

/// Order field for album queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum TidalAlbumOrder {
    /// Order albums by date added to favorites.
    Date,
}

/// Sort direction for album queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum TidalAlbumOrderDirection {
    /// Ascending order (oldest to newest).
    Asc,
    /// Descending order (newest to oldest).
    Desc,
}

impl From<AlbumSort> for TidalAlbumOrderDirection {
    fn from(value: AlbumSort) -> Self {
        match value {
            AlbumSort::ArtistAsc
            | AlbumSort::NameAsc
            | AlbumSort::ReleaseDateAsc
            | AlbumSort::DateAddedAsc => Self::Asc,
            AlbumSort::NameDesc
            | AlbumSort::ArtistDesc
            | AlbumSort::ReleaseDateDesc
            | AlbumSort::DateAddedDesc => Self::Desc,
        }
    }
}

/// Fetches the user's favorite albums from Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
/// * If no user ID is available
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the album query must be awaited to retrieve its results"]
pub async fn favorite_albums(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    order: Option<TidalAlbumOrder>,
    order_direction: Option<TidalAlbumOrderDirection>,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> PagingResult<TidalAlbum, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        match db::get_tidal_config(db).await {
            Ok(Some(config)) => Some(config.user_id),
            _ => None,
        }
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        FavoriteAlbums,
        &[(":userId", &user_id.to_string())],
        &[
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
            ("order", order.unwrap_or(TidalAlbumOrder::Date).as_ref()),
            (
                "orderDirection",
                order_direction
                    .unwrap_or(TidalAlbumOrderDirection::Desc)
                    .as_ref(),
            ),
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token.clone(),
    )
    .await?;

    log::trace!("Received favorite albums response: {value:?}");

    let items = value
        .to_value::<Option<Vec<&Value>>>("items")?
        .ok_or_else(|| Error::RequestFailed(format!("{value:?}")))?
        .into_iter()
        .map(|value| value.to_value("item"))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| Error::RequestFailed(format!("{e:?}: {value:?}")))?;

    let total = value.to_value("totalNumberOfItems")?;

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
            let country_code = country_code.clone();
            let locale = locale.clone();
            let access_token = access_token.clone();

            Box::pin(async move {
                favorite_albums(
                    #[cfg(feature = "db")]
                    &db,
                    Some(offset),
                    Some(limit),
                    order,
                    order_direction,
                    country_code,
                    locale,
                    device_type,
                    access_token,
                    Some(user_id),
                )
                .await
            })
        }))),
    })
}

/// Retrieves all favorite albums from Tidal by paginating through results.
///
/// Automatically handles pagination to fetch all albums, making multiple requests if necessary.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn all_favorite_albums(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    order: Option<TidalAlbumOrder>,
    order_direction: Option<TidalAlbumOrderDirection>,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> Result<Vec<TidalAlbum>, Error> {
    let mut all_albums = vec![];

    let mut offset = 0;
    let limit = 100;

    loop {
        let albums = favorite_albums(
            #[cfg(feature = "db")]
            db,
            Some(offset),
            Some(limit),
            order,
            order_direction,
            country_code.clone(),
            locale.clone(),
            device_type,
            access_token.clone(),
            user_id,
        )
        .await?;

        all_albums.extend_from_slice(&albums);

        if albums.is_empty() || all_albums.len() == usize::from(albums.has_more()) {
            break;
        }

        offset += limit;
    }

    Ok(all_albums)
}

/// Adds an album to the user's favorites on Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn add_favorite_album(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    album_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> Result<(), Error> {
    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        match db::get_tidal_config(db).await {
            Ok(Some(config)) => Some(config.user_id),
            _ => None,
        }
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        AddFavoriteAlbum,
        &[(":userId", &user_id.to_string())],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_post_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
        None,
        Some(serde_json::json!({ "albumId": &album_id })),
    )
    .await?;

    log::trace!("Received add favorite album response: {value:?}");

    Ok(())
}

/// Removes an album from the user's favorites on Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn remove_favorite_album(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    album_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> Result<(), Error> {
    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        match db::get_tidal_config(db).await {
            Ok(Some(config)) => Some(config.user_id),
            _ => None,
        }
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        RemoveFavoriteAlbum,
        &[
            (":userId", &user_id.to_string()),
            (":albumId", &album_id.to_string())
        ],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_delete_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    log::trace!("Received remove favorite album response: {value:?}");

    Ok(())
}

/// Order field for track queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum TidalTrackOrder {
    /// Order tracks by date added to favorites.
    Date,
}

/// Sort direction for track queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum TidalTrackOrderDirection {
    /// Ascending order (oldest to newest).
    Asc,
    /// Descending order (newest to oldest).
    Desc,
}

/// Fetches the user's favorite tracks from Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
/// * If no user ID is available
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the track query must be awaited to retrieve its results"]
pub async fn favorite_tracks(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    order: Option<TidalTrackOrder>,
    order_direction: Option<TidalTrackOrderDirection>,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> PagingResult<TidalTrack, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        match db::get_tidal_config(db).await {
            Ok(Some(config)) => Some(config.user_id),
            _ => None,
        }
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        FavoriteTracks,
        &[(":userId", &user_id.to_string())],
        &[
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
            ("order", order.unwrap_or(TidalTrackOrder::Date).as_ref()),
            (
                "orderDirection",
                order_direction
                    .unwrap_or(TidalTrackOrderDirection::Desc)
                    .as_ref(),
            ),
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token.clone(),
    )
    .await?;

    log::trace!("Received favorite tracks response: {value:?}");

    let items = value
        .to_value::<Option<Vec<&Value>>>("items")?
        .ok_or_else(|| Error::RequestFailed(format!("{value:?}")))?
        .into_iter()
        .map(|value| value.to_value("item"))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| Error::RequestFailed(format!("{e:?}: {value:?}")))?;

    let total = value.to_value("totalNumberOfItems")?;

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
            let country_code = country_code.clone();
            let locale = locale.clone();
            let access_token = access_token.clone();

            Box::pin(async move {
                favorite_tracks(
                    #[cfg(feature = "db")]
                    &db,
                    Some(offset),
                    Some(limit),
                    order,
                    order_direction,
                    country_code,
                    locale,
                    device_type,
                    access_token,
                    Some(user_id),
                )
                .await
            })
        }))),
    })
}

/// Adds a track to the user's favorites on Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn add_favorite_track(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    track_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> Result<(), Error> {
    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        match db::get_tidal_config(db).await {
            Ok(Some(config)) => Some(config.user_id),
            _ => None,
        }
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        AddFavoriteTrack,
        &[(":userId", &user_id.to_string())],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_post_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
        None,
        Some(serde_json::json!({ "trackId": &track_id })),
    )
    .await?;

    log::trace!("Received add favorite track response: {value:?}");

    Ok(())
}

/// Removes a track from the user's favorites on Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn remove_favorite_track(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    track_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> Result<(), Error> {
    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        match db::get_tidal_config(db).await {
            Ok(Some(config)) => Some(config.user_id),
            _ => None,
        }
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        RemoveFavoriteTrack,
        &[
            (":userId", &user_id.to_string()),
            (":trackId", &track_id.to_string())
        ],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_delete_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    log::trace!("Received remove favorite track response: {value:?}");

    Ok(())
}

/// Album type classification in Tidal.
#[derive(Default, Debug, Serialize, Deserialize, AsRefStr, PartialEq, Eq, Copy, Clone)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE")]
pub enum TidalAlbumType {
    /// Full-length studio album (LP).
    #[default]
    Lp,
    /// Extended plays (EPs) and single releases.
    EpsAndSingles,
    /// Compilation albums and collections.
    Compilations,
}

impl From<&str> for TidalAlbumType {
    fn from(value: &str) -> Self {
        match value {
            "EPSANDSINGLES" | "EP" | "SINGLE" => Self::EpsAndSingles,
            "COMPILATIONS" => Self::Compilations,
            _ => Self::Lp,
        }
    }
}

impl From<TidalAlbumType> for AlbumType {
    fn from(value: TidalAlbumType) -> Self {
        match value {
            TidalAlbumType::Lp => Self::Lp,
            TidalAlbumType::Compilations => Self::Compilations,
            TidalAlbumType::EpsAndSingles => Self::EpsAndSingles,
        }
    }
}

impl MissingValue<TidalAlbumType> for &Value {}
impl ToValueType<TidalAlbumType> for &Value {
    fn to_value_type(self) -> Result<TidalAlbumType, ParseError> {
        Ok(self
            .as_str()
            .ok_or_else(|| {
                ParseError::MissingValue(format!(
                    "TidalAlbumType: ({})",
                    serde_json::to_string(self).unwrap_or_default()
                ))
            })?
            .into())
    }
}

/// Fetches albums by an artist from Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the album query must be awaited to retrieve its results"]
pub async fn artist_albums(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    artist_id: &Id,
    offset: Option<u32>,
    limit: Option<u32>,
    album_type: Option<TidalAlbumType>,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
) -> PagingResult<TidalAlbum, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    let mut query: Vec<(&str, String)> = vec![
        ("offset", offset.to_string()),
        ("limit", limit.to_string()),
        (
            "countryCode",
            country_code.clone().unwrap_or_else(|| "US".into()),
        ),
        ("locale", locale.clone().unwrap_or_else(|| "en_US".into())),
        (
            "deviceType",
            device_type
                .unwrap_or(TidalDeviceType::Browser)
                .as_ref()
                .to_string(),
        ),
    ];

    if let Some(album_type) = album_type {
        match album_type {
            TidalAlbumType::Lp => {}
            _ => {
                query.push(("filter", album_type.as_ref().to_string()));
            }
        }
    }

    let url = tidal_api_endpoint!(
        ArtistAlbums,
        &[(":artistId", &artist_id.to_string())],
        &query
            .iter()
            .map(|q| (q.0, q.1.as_str()))
            .collect::<Vec<_>>()
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token.clone(),
    )
    .await?;

    log::trace!("Received artist albums response: {value:?}");

    let (items, total) = album_page(&value)?;

    #[cfg(feature = "db")]
    let db = db.clone();
    let artist_id = artist_id.clone();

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
            let country_code = country_code.clone();
            let artist_id = artist_id.clone();
            let locale = locale.clone();
            let access_token = access_token.clone();

            Box::pin(async move {
                artist_albums(
                    #[cfg(feature = "db")]
                    &db,
                    &artist_id,
                    Some(offset),
                    Some(limit),
                    album_type,
                    country_code,
                    locale,
                    device_type,
                    access_token,
                )
                .await
            })
        }))),
    })
}

/// Fetches the albums Tidal features as new releases, in the order Tidal
/// gives them.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the album query must be awaited to retrieve its results"]
pub async fn new_releases(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
) -> PagingResult<TidalAlbum, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    let url = tidal_api_endpoint!(
        NewReleases,
        &[],
        &[
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token.clone(),
    )
    .await?;

    log::trace!("Received new releases response: {value:?}");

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
            let country_code = country_code.clone();
            let locale = locale.clone();
            let access_token = access_token.clone();

            Box::pin(async move {
                new_releases(
                    #[cfg(feature = "db")]
                    &db,
                    Some(offset),
                    Some(limit),
                    country_code,
                    locale,
                    device_type,
                    access_token,
                )
                .await
            })
        }))),
    })
}

/// Reads a page of albums, with the total count, from a Tidal list response.
fn album_page(value: &Value) -> Result<(Vec<TidalAlbum>, u32), Error> {
    let items = value
        .to_value::<Option<_>>("items")?
        .ok_or_else(|| Error::RequestFailed(format!("{value:?}")))?;
    let total = value.to_value("totalNumberOfItems")?;

    Ok((items, total))
}

/// Fetches tracks from an album on Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the track query must be awaited to retrieve its results"]
pub async fn album_tracks(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    album_id: &Id,
    offset: Option<u32>,
    limit: Option<u32>,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
) -> PagingResult<TidalTrack, Error> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);

    let url = tidal_api_endpoint!(
        AlbumTracks,
        &[(":albumId", &album_id.to_string())],
        &[
            ("offset", &offset.to_string()),
            ("limit", &limit.to_string()),
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token.clone(),
    )
    .await?;

    log::trace!("Received album tracks response: {value:?}");

    let items = value
        .to_value::<Option<_>>("items")?
        .ok_or_else(|| Error::RequestFailed(format!("{value:?}")))?;

    let total = value.to_value("totalNumberOfItems")?;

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
            let country_code = country_code.clone();
            let locale = locale.clone();
            let access_token = access_token.clone();

            Box::pin(async move {
                album_tracks(
                    #[cfg(feature = "db")]
                    &db,
                    &album_id,
                    Some(offset),
                    Some(limit),
                    country_code,
                    locale,
                    device_type,
                    access_token,
                )
                .await
            })
        }))),
    })
}

/// Retrieves album metadata from Tidal by album ID.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn album(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    album_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
) -> Result<TidalAlbum, Error> {
    let url = tidal_api_endpoint!(
        Album,
        &[(":albumId", &album_id.to_string())],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    Ok(value.as_model()?)
}

/// Retrieves artist metadata from Tidal by artist ID.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn artist(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    artist_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
) -> Result<TidalArtist, Error> {
    let url = tidal_api_endpoint!(
        Artist,
        &[(":artistId", &artist_id.to_string())],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    log::trace!("Received artist response: {value:?}");

    Ok(value.as_model()?)
}

/// Retrieves track metadata from Tidal by track ID.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
pub async fn track(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    track_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
) -> Result<TidalTrack, Error> {
    let url = tidal_api_endpoint!(
        Track,
        &[(":trackId", &track_id.to_string())],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    log::trace!("Received track response: {value:?}");

    Ok(value.as_model()?)
}

/// A track's lyrics on Tidal.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TidalLyrics {
    /// The plain lyrics.
    #[serde(default)]
    pub lyrics: Option<String>,
    /// The time-synced lyrics, in the LRC format.
    #[serde(default)]
    pub subtitles: Option<String>,
    /// Who provides the lyrics, like `MUSIXMATCH`.
    #[serde(default)]
    pub lyrics_provider: Option<String>,
}

impl TidalLyrics {
    /// The lyrics, synced if Tidal has them synced.
    #[must_use]
    pub fn into_lyrics(self) -> Option<Lyrics> {
        let source = || LyricsSource::Service {
            name: "Tidal".to_string(),
        };
        self.subtitles
            .and_then(|subtitles| Lyrics::parse(&subtitles, source()))
            .or_else(|| {
                self.lyrics
                    .and_then(|lyrics| Lyrics::parse(&lyrics, source()))
            })
    }
}

/// Retrieves a track's lyrics from Tidal.
///
/// Returns `None` when Tidal has no lyrics for the track.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
pub async fn track_lyrics(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    track_id: &Id,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
) -> Result<Option<TidalLyrics>, Error> {
    let url = tidal_api_endpoint!(
        TrackLyrics,
        &[(":trackId", &track_id.to_string())],
        &[
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = match authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await
    {
        Ok(value) => value,
        // Tidal answers "not found" for a track without lyrics
        Err(Error::HttpRequestFailed(404, _)) => return Ok(None),
        Err(e) => return Err(e),
    };

    log::trace!("Received track lyrics response: {value:?}");

    Ok(Some(serde_json::from_value(value)?))
}

/// Content types that can be searched on Tidal.
#[derive(Debug, Copy, Clone, Serialize, Deserialize, EnumString, AsRefStr)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum SearchType {
    /// Search for artists.
    Artists,
    /// Search for albums.
    Albums,
    /// Search for tracks.
    Tracks,
    /// Search for videos.
    Videos,
    /// Search for playlists.
    Playlists,
    /// Search for user profiles.
    UserProfiles,
}

impl From<SearchType> for TidalSearchType {
    fn from(value: SearchType) -> Self {
        match value {
            SearchType::Artists => Self::Artists,
            SearchType::Albums => Self::Albums,
            SearchType::Tracks => Self::Tracks,
            SearchType::Videos => Self::Videos,
            SearchType::Playlists => Self::Playlists,
            SearchType::UserProfiles => Self::UserProfiles,
        }
    }
}

/// Tidal-specific search type identifiers.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, EnumString, AsRefStr)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE")]
pub enum TidalSearchType {
    /// Search for artists.
    Artists,
    /// Search for albums.
    Albums,
    /// Search for tracks.
    Tracks,
    /// Search for videos.
    Videos,
    /// Search for playlists.
    Playlists,
    /// Search for user profiles.
    UserProfiles,
}

/// Searches for content on Tidal by query string and content types.
///
/// Returns search results containing matching artists, albums, and tracks based on the
/// specified query and search types.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
#[allow(clippy::too_many_arguments)]
pub async fn search(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    query: &str,
    offset: Option<u32>,
    limit: Option<u32>,
    include_contributions: Option<bool>,
    include_did_you_mean: Option<bool>,
    include_user_playlists: Option<bool>,
    supports_user_data: Option<bool>,
    types: Option<Vec<TidalSearchType>>,
    country_code: Option<String>,
    locale: Option<String>,
    device_type: Option<TidalDeviceType>,
    access_token: Option<String>,
) -> Result<TidalSearchResults, Error> {
    static DEFAULT_TYPES: [TidalSearchType; 3] = [
        TidalSearchType::Artists,
        TidalSearchType::Albums,
        TidalSearchType::Tracks,
    ];

    let url = tidal_api_endpoint!(
        Search,
        &[],
        &[
            ("query", query),
            ("offset", &offset.unwrap_or(0).to_string()),
            ("limit", &limit.unwrap_or(3).to_string()),
            (
                "includeContributions",
                &include_contributions.unwrap_or(false).to_string()
            ),
            (
                "includeDidYouMean",
                &include_did_you_mean.unwrap_or(false).to_string()
            ),
            (
                "includeUserPlaylists",
                &include_user_playlists.unwrap_or(false).to_string()
            ),
            (
                "supportsUserData",
                &supports_user_data.unwrap_or(false).to_string()
            ),
            (
                "types",
                &types
                    .unwrap_or_else(|| DEFAULT_TYPES.to_vec())
                    .iter()
                    .map(AsRef::as_ref)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            (
                "countryCode",
                &country_code.clone().unwrap_or_else(|| "US".into())
            ),
            ("locale", &locale.clone().unwrap_or_else(|| "en_US".into())),
            (
                "deviceType",
                device_type.unwrap_or(TidalDeviceType::Browser).as_ref(),
            ),
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    log::trace!("Received search response: {value:?}");

    Ok(value.as_model()?)
}

/// Audio quality levels supported by Tidal.
#[derive(
    Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, PartialOrd, Ord, Clone, Copy,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum TidalAudioQuality {
    /// High quality audio (AAC 320kbps).
    High,
    /// Lossless audio quality (FLAC 16-bit/44.1kHz).
    Lossless,
    /// Hi-Res lossless audio (FLAC up to 24-bit/192kHz or MQA).
    HiResLossless,
}

impl TidalAudioQuality {
    /// Returns the best quality named by a Tidal `audioQuality` value or any
    /// of its `mediaMetadata` tags.
    ///
    /// Returns `None` when none of them name a quality of at least
    /// [`Self::High`].
    pub fn from_media_metadata(
        audio_quality: &str,
        media_metadata_tags: &[String],
    ) -> Option<Self> {
        std::iter::once(audio_quality)
            .chain(media_metadata_tags.iter().map(String::as_str))
            .filter_map(|value| match value {
                "HI_RES_LOSSLESS" | "HIRES_LOSSLESS" | "HI_RES" | "MQA" => {
                    Some(Self::HiResLossless)
                }
                "LOSSLESS" => Some(Self::Lossless),
                "HIGH" => Some(Self::High),
                _ => None,
            })
            .max()
    }

    /// Returns the bit depth Tidal delivers this quality at, or its maximum
    /// for hi-res.
    ///
    /// Returns `None` for lossy quality.
    #[must_use]
    pub const fn bit_depth(self) -> Option<u8> {
        match self {
            Self::High => None,
            Self::Lossless => Some(16),
            Self::HiResLossless => Some(24),
        }
    }

    /// Returns the sample rate Tidal delivers this quality at, when it is fixed.
    ///
    /// Hi-res albums range up to 192 kHz without saying which, and lossy
    /// quality has no meaningful sample rate, so both return `None`.
    #[must_use]
    pub const fn sample_rate(self) -> Option<u32> {
        match self {
            Self::Lossless => Some(44_100),
            Self::High | Self::HiResLossless => None,
        }
    }
}

impl From<AudioQualityTier> for TidalAudioQuality {
    /// The best Tidal quality at or below the tier. Tidal has no lossy tier below its
    /// 320 kbps AAC, so both lossy tiers get it.
    fn from(value: AudioQualityTier) -> Self {
        match value {
            AudioQualityTier::Low | AudioQualityTier::Standard => Self::High,
            AudioQualityTier::Lossless => Self::Lossless,
            AudioQualityTier::HiRes | AudioQualityTier::Highest => Self::HiResLossless,
        }
    }
}

/// Retrieves the playback URLs for a track at the specified audio quality.
///
/// Returns a list of URLs that can be used to stream or download the track.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
pub async fn track_file_url(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    audio_quality: TidalAudioQuality,
    track_id: &Id,
    access_token: Option<String>,
) -> Result<Vec<String>, Error> {
    let url = tidal_api_endpoint!(
        TrackUrl,
        &[(":trackId", &track_id.to_string())],
        &[
            ("audioquality", audio_quality.as_ref()),
            ("urlusagemode", "STREAM"),
            ("assetpresentation", "FULL")
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    log::trace!("Received track file url response: {value:?}");

    Ok(value.to_value("urls")?)
}

/// Playback information for a Tidal track including audio metadata.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TidalTrackPlaybackInfo {
    /// Album peak amplitude for normalization.
    #[serde(default)]
    pub album_peak_amplitude: f64,
    /// Album replay gain in dB.
    #[serde(default)]
    pub album_replay_gain: f64,
    /// Asset presentation format (e.g., "`FULL`").
    pub asset_presentation: String,
    /// Audio mode (e.g., "`STEREO`").
    pub audio_mode: String,
    /// Audio quality level (e.g., "`HI_RES_LOSSLESS`").
    pub audio_quality: String,
    /// Bit depth in bits (e.g., 16, 24).
    pub bit_depth: Option<u8>,
    /// Playback manifest data.
    pub manifest: String,
    /// Hash of the manifest for verification.
    pub manifest_hash: String,
    /// MIME type of the manifest (e.g., "application/dash+xml").
    pub manifest_mime_type: String,
    /// Sample rate in Hz (e.g., 44100, 96000).
    pub sample_rate: Option<u32>,
    /// Tidal track ID.
    pub track_id: u64,
    /// Track peak amplitude for normalization.
    #[serde(default)]
    pub track_peak_amplitude: f64,
    /// Track replay gain in dB.
    #[serde(default)]
    pub track_replay_gain: f64,
}

/// Where a track's audio is, from its playback manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackStream {
    /// One resource.
    Url {
        /// Where it is.
        url: String,
        /// Its audio format.
        format: AudioFormat,
    },
    /// Segments read in order, as DASH delivers lossless audio.
    Segmented {
        /// The segments.
        stream: SegmentedStream,
        /// The audio format.
        format: AudioFormat,
    },
}

/// Reads where a track's audio is from its playback info's manifest: a single
/// URL (`application/vnd.tidal.bts`) or a DASH manifest
/// (`application/dash+xml`).
///
/// # Errors
///
/// * [`Error::Manifest`] for a manifest that isn't base64 text, is of another
///   type, is encrypted, or lists no URL
/// * [`Error::Serde`] for a single-URL manifest that isn't the expected JSON
/// * [`Error::Dash`] for a DASH manifest that can't be read
pub fn playback_stream(info: &TidalTrackPlaybackInfo) -> Result<PlaybackStream, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SingleUrl {
        #[serde(default)]
        codecs: String,
        encryption_type: Option<String>,
        urls: Vec<String>,
    }

    let manifest = general_purpose::STANDARD
        .decode(info.manifest.trim())
        .map_err(|e| Error::Manifest(format!("not base64: {e}")))?;
    let manifest =
        String::from_utf8(manifest).map_err(|e| Error::Manifest(format!("not text: {e}")))?;

    match info.manifest_mime_type.as_str() {
        "application/vnd.tidal.bts" => {
            let manifest: SingleUrl = serde_json::from_str(&manifest)?;
            if let Some(encryption) = manifest
                .encryption_type
                .filter(|x| !x.eq_ignore_ascii_case("NONE"))
            {
                return Err(Error::Manifest(format!("encrypted ({encryption})")));
            }
            let url = manifest
                .urls
                .into_iter()
                .next()
                .ok_or_else(|| Error::Manifest("no URL".to_string()))?;
            Ok(PlaybackStream::Url {
                url,
                format: codec_format(&manifest.codecs),
            })
        }
        "application/dash+xml" => Ok(PlaybackStream::Segmented {
            stream: moosicbox_dash::parse(&manifest, None)?,
            format: quality_format(&info.audio_quality),
        }),
        other => Err(Error::Manifest(format!("type {other}"))),
    }
}

/// The audio format of a manifest's `codecs`, such as `flac` or `mp4a.40.2`.
fn codec_format(codecs: &str) -> AudioFormat {
    let codecs = codecs.to_ascii_lowercase();
    if codecs.starts_with("flac") {
        AudioFormat::Flac
    } else if codecs.starts_with("mp4a") || codecs.starts_with("aac") {
        AudioFormat::Aac
    } else {
        AudioFormat::Source
    }
}

/// The audio format Tidal delivers an audio quality in.
fn quality_format(audio_quality: &str) -> AudioFormat {
    match audio_quality {
        "LOSSLESS" | "HI_RES" | "HI_RES_LOSSLESS" => AudioFormat::Flac,
        "LOW" | "HIGH" => AudioFormat::Aac,
        _ => AudioFormat::Source,
    }
}

/// Retrieves detailed playback information for a track including audio metadata.
///
/// Returns information such as replay gain, bit depth, sample rate, and manifest data
/// needed for playback.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
pub async fn track_playback_info(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    audio_quality: TidalAudioQuality,
    track_id: &Id,
    access_token: Option<String>,
) -> Result<TidalTrackPlaybackInfo, Error> {
    let url = tidal_api_endpoint!(
        TrackPlaybackInfo,
        &[(":trackId", &track_id.to_string())],
        &[
            ("audioquality", audio_quality.as_ref()),
            ("playbackmode", "STREAM"),
            ("assetpresentation", "FULL")
        ]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    log::trace!("Received track playback info response: {value:?}");

    Ok(serde_json::from_value(value)?)
}

impl From<ArtistOrder> for TidalArtistOrder {
    fn from(value: ArtistOrder) -> Self {
        match value {
            ArtistOrder::DateAdded => Self::Date,
        }
    }
}

impl From<ArtistOrderDirection> for TidalArtistOrderDirection {
    fn from(value: ArtistOrderDirection) -> Self {
        match value {
            ArtistOrderDirection::Ascending => Self::Asc,
            ArtistOrderDirection::Descending => Self::Desc,
        }
    }
}

impl From<AlbumSort> for TidalAlbumOrder {
    fn from(_value: AlbumSort) -> Self {
        Self::Date
    }
}

impl From<AlbumOrder> for TidalAlbumOrder {
    fn from(value: AlbumOrder) -> Self {
        match value {
            AlbumOrder::DateAdded => Self::Date,
        }
    }
}

impl From<AlbumOrderDirection> for TidalAlbumOrderDirection {
    fn from(value: AlbumOrderDirection) -> Self {
        match value {
            AlbumOrderDirection::Ascending => Self::Asc,
            AlbumOrderDirection::Descending => Self::Desc,
        }
    }
}

impl From<TrackOrder> for TidalTrackOrder {
    fn from(value: TrackOrder) -> Self {
        match value {
            TrackOrder::DateAdded => Self::Date,
        }
    }
}

impl From<TrackOrderDirection> for TidalTrackOrderDirection {
    fn from(value: TrackOrderDirection) -> Self {
        match value {
            TrackOrderDirection::Ascending => Self::Asc,
            TrackOrderDirection::Descending => Self::Desc,
        }
    }
}

/// Error returned when converting an unsupported album type to `TidalAlbumType`.
#[derive(Debug, thiserror::Error)]
#[error("Unsupported AlbumType")]
pub struct TryFromAlbumTypeError;

impl TryFrom<AlbumType> for TidalAlbumType {
    type Error = TryFromAlbumTypeError;

    fn try_from(value: AlbumType) -> Result<Self, Self::Error> {
        match value {
            AlbumType::Lp => Ok(Self::Lp),
            AlbumType::Compilations => Ok(Self::Compilations),
            AlbumType::EpsAndSingles => Ok(Self::EpsAndSingles),
            _ => Err(TryFromAlbumTypeError),
        }
    }
}

impl From<Error> for moosicbox_music_api::Error {
    fn from(err: Error) -> Self {
        match err {
            // About the track asked for, not the sign-in
            Error::HttpRequestFailed(401, ref reason) if !is_token_problem(reason) => {
                Self::Unavailable(Box::new(err))
            }
            Error::HttpRequestFailed(status, _) => Self::HttpStatus {
                status,
                source: Box::new(err),
            },
            err => Self::Other(Box::new(err)),
        }
    }
}

impl From<TryFromAlbumTypeError> for moosicbox_music_api::Error {
    fn from(err: TryFromAlbumTypeError) -> Self {
        Self::Other(Box::new(err))
    }
}

/// Errors that can occur when configuring the Tidal API client.
#[derive(Debug, thiserror::Error)]
pub enum TidalConfigError {
    /// Database connection is required but was not provided.
    #[cfg(feature = "db")]
    #[error("Missing Db")]
    MissingDb,
    /// Failed to retrieve Tidal configuration from the database.
    #[cfg(feature = "db")]
    #[error(transparent)]
    GetTidalConfig(#[from] db::GetTidalConfigError),
}

/// A Tidal user's subscription, as `users/{userId}/subscription` answers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TidalSubscription {
    /// The state of the subscription, like `ACTIVE`.
    #[serde(default)]
    pub status: Option<String>,
    /// The plan the subscription is for.
    #[serde(default)]
    pub subscription: Option<TidalSubscriptionPlan>,
    /// The best quality the subscription can stream, like `HI_RES_LOSSLESS`.
    #[serde(default)]
    pub highest_sound_quality: Option<String>,
}

/// The plan a [`TidalSubscription`] is for.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TidalSubscriptionPlan {
    /// The kind of plan, like `HIFI` or `FREE`.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

/// Retrieves the signed-in user's subscription from Tidal.
///
/// # Errors
///
/// * If the HTTP request failed
/// * If the JSON response failed to parse
/// * If a database error occurred
/// * If no user ID is available
pub async fn user_subscription(
    #[cfg(feature = "db")] db: &LibraryDatabase,
    country_code: Option<String>,
    access_token: Option<String>,
    user_id: Option<u64>,
) -> Result<TidalSubscription, Error> {
    #[cfg(feature = "db")]
    let user_id = if let Some(user_id) = user_id {
        Some(user_id)
    } else {
        db::get_tidal_config(db).await?.map(|config| config.user_id)
    };

    let user_id = user_id.ok_or(Error::NoUserIdAvailable)?;

    let url = tidal_api_endpoint!(
        UserSubscription,
        &[(":userId", &user_id.to_string())],
        &[("countryCode", &country_code.unwrap_or_else(|| "US".into()))]
    );

    let value = authenticated_request(
        #[cfg(feature = "db")]
        db,
        &url,
        access_token,
    )
    .await?;

    log::trace!("Received user subscription response: {value:?}");

    Ok(serde_json::from_value(value)?)
}

/// What the user Tidal returned at sign-in (stored as JSON) says about the
/// account: who it is, by its user name, else its email address, else its
/// name, and its country.
#[cfg_attr(not(feature = "db"), allow(dead_code))]
fn sign_in_account(user: &str) -> Account {
    let Ok(user) = serde_json::from_str::<serde_json::Value>(user) else {
        return Account::default();
    };
    let field = |field: &str| {
        user.get(field)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
    };

    Account {
        name: ["username", "email", "fullName", "nickname"]
            .into_iter()
            .find_map(field),
        country: field("countryCode"),
        ..Account::default()
    }
}

/// Turns one of Tidal's constants, like `HIFI_PLUS`, into words, like
/// `HiFi Plus`.
fn tidal_words(value: &str) -> Option<String> {
    let words = value
        .split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            if word.eq_ignore_ascii_case("hifi") {
                "HiFi".to_string()
            } else {
                let word = word.to_ascii_lowercase();
                let mut chars = word.chars();
                chars.next().map_or_else(String::new, |first| {
                    first.to_ascii_uppercase().to_string() + chars.as_str()
                })
            }
        })
        .collect::<Vec<_>>();

    (!words.is_empty()).then(|| words.join(" "))
}

impl TidalSubscription {
    /// Adds the subscription's plan, its status and the best quality it
    /// streams to `account`. Tidal says the best quality as a tier: hi-res
    /// lossless streams up to 24-bit 192 kHz and lossless up to 16-bit
    /// 44.1 kHz; other tiers have no bit depth to show.
    #[must_use]
    pub fn add_to(self, account: Account) -> Account {
        let (max_bit_depth, max_sample_rate) = match self.highest_sound_quality.as_deref() {
            Some("HI_RES_LOSSLESS") => (Some(24), Some(192_000)),
            Some("LOSSLESS") => (Some(16), Some(44_100)),
            _ => (None, None),
        };

        Account {
            subscription: self
                .subscription
                .and_then(|plan| plan.kind)
                .as_deref()
                .and_then(tidal_words),
            status: self.status.as_deref().and_then(tidal_words),
            max_bit_depth,
            max_sample_rate,
            ..account
        }
    }
}

/// How long the music API listing waits for Tidal to say the account's
/// subscription before showing the account without it.
#[cfg(feature = "db")]
const ACCOUNT_DETAILS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// What Tidal says about the signed-in account: who it is and its country
/// from what sign-in saved, and its subscription from Tidal. The account
/// still shows what sign-in saved where Tidal won't say its subscription.
///
/// # Errors
///
/// * If reading the saved sign-in fails
#[cfg(feature = "db")]
async fn signed_in_account(db: &LibraryDatabase) -> Result<Account, Error> {
    let Some(config) = db::get_tidal_config(db).await? else {
        return Ok(Account::default());
    };
    let account = sign_in_account(&config.user);

    let subscription = switchy_async::time::timeout(
        ACCOUNT_DETAILS_TIMEOUT,
        user_subscription(db, account.country.clone(), None, Some(config.user_id)),
    )
    .await;
    match subscription {
        Ok(Ok(subscription)) => Ok(subscription.add_to(account)),
        Ok(Err(e)) => {
            log::warn!("Failed to get the Tidal subscription: {e}");
            Ok(account)
        }
        Err(_) => {
            log::warn!("Tidal didn't say the account's subscription in time");
            Ok(account)
        }
    }
}

/// Builder for configuring and constructing a [`TidalMusicApi`] instance.
#[derive(Default)]
pub struct TidalMusicApiBuilder {
    #[cfg(feature = "db")]
    db: Option<LibraryDatabase>,
}

impl TidalMusicApiBuilder {
    /// Sets the database connection (builder pattern).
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

    /// Constructs a [`TidalMusicApi`] instance from the builder configuration.
    ///
    /// # Errors
    ///
    /// * If the `db` is missing
    #[allow(clippy::unused_async)]
    // Keep the async API consistent when database support is disabled.
    #[cfg_attr(not(feature = "db"), allow(clippy::unused_async_trait_impl))]
    pub async fn build(self) -> Result<TidalMusicApi, TidalConfigError> {
        #[cfg(feature = "db")]
        let db = self.db.ok_or(TidalConfigError::MissingDb)?;

        #[cfg(not(feature = "db"))]
        let logged_in = false;
        #[cfg(feature = "db")]
        let logged_in = crate::db::get_tidal_config(&db)
            .await
            .is_ok_and(|x| x.is_some());

        let auth = ApiAuth::builder()
            .with_configured(logged_in)
            .with_logged_in(logged_in)
            .with_auth(poll_auth(
                #[cfg(feature = "db")]
                db.clone(),
            ))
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
                    crate::db::delete_tidal_configs(&db)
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
                        log::warn!("Failed to validate stored Tidal credentials: {e}");
                    }
                }
            });
        }

        Ok(TidalMusicApi {
            #[cfg(feature = "db")]
            db,
            auth,
        })
    }
}

/// Signs in to Tidal: under a playback client the profile set, with Tidal's
/// PKCE sign-in, which the user finishes by pasting the address it ends on
/// (see [`pkce`]); else with its device authorization flow, where the user
/// approves `MoosicBox` on Tidal's site and the token is saved once they have.
fn poll_auth(#[cfg(feature = "db")] db: LibraryDatabase) -> PollAuth {
    let poll = PollAuth::new()
        .with_timeout(std::time::Duration::from_mins(10))
        .with_start({
            #[cfg(feature = "db")]
            let db = db.clone();
            move |_| {
                #[cfg(feature = "db")]
                let db = db.clone();
                async move {
                    // Under a playback client, the device flow signs in, then moves
                    // the sign-in to the client; where Tidal won't, its PKCE
                    // sign-in signs in under the client directly
                    #[cfg(feature = "db")]
                    {
                        let client = playback_client(&db).await;
                        if client.id != credentials::sign_in_client().id
                            && DEVICE_SIGN_IN_CANT_MOVE.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            return Ok(pkce::start(db, client));
                        }
                    }

                    let authorization =
                        device_authorization(credentials::sign_in_client().id, false)
                            .await
                            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;
                    let field =
                        |name: &str| authorization[name].as_str().unwrap_or_default().to_string();

                    Ok(DeviceAuthorization {
                        url: field("url"),
                        device_code: field("deviceCode"),
                        needs_pasted_url: false,
                    })
                }
            }
        })
        .with_check(move |device_code| {
            #[cfg(feature = "db")]
            let db = db.clone();
            async move {
                #[cfg(feature = "db")]
                if pkce::is_attempt(&device_code) {
                    return pkce::check(&device_code)
                        .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>);
                }

                let token = device_authorization_token(
                    #[cfg(feature = "db")]
                    &db,
                    credentials::sign_in_client().id,
                    credentials::sign_in_client().secret.unwrap_or_default(),
                    device_code,
                    #[cfg(feature = "db")]
                    Some(true),
                )
                .await;

                // Tidal answers with an error until the user approves
                if let Err(e) = token {
                    log::trace!("Tidal authorization pending: {e}");
                    return Ok(false);
                }

                #[cfg(feature = "db")]
                if playback_client(&db).await.id != credentials::sign_in_client().id {
                    if let Err(e) = move_sign_in_to_playback_client(&db).await {
                        log::error!(
                            "Tidal won't move a device sign-in to the playback client: {e:?}. \
                             Signing in with Tidal's PKCE sign-in from now on"
                        );
                        DEVICE_SIGN_IN_CANT_MOVE.store(true, std::sync::atomic::Ordering::SeqCst);
                        // Signed in, but under a client Tidal won't play for
                        let _ = db::delete_tidal_configs(&db).await;
                        return Err(
                            Box::new(Error::SignInNotMovable) as Box<dyn std::error::Error + Send>
                        );
                    }
                    log::debug!("Moved the Tidal sign-in to the playback client");
                }

                Ok(true)
            }
        });

    #[cfg(feature = "db")]
    let poll = poll.with_complete(|attempt, pasted_url| async move {
        pkce::complete(&attempt, &pasted_url)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)
    });

    poll
}

#[cfg(feature = "db")]
/// The setting for the playback client's id.
const PLAYBACK_CLIENT_ID_SETTING: &str = "playback_client_id";
#[cfg(feature = "db")]
/// The setting for the playback client's secret.
const PLAYBACK_CLIENT_SECRET_SETTING: &str = "playback_client_secret";

#[cfg(feature = "db")]
/// The playback client settings, for the client a profile set, if any.
fn playback_client_settings(
    client: Option<&(String, Option<String>)>,
) -> Vec<moosicbox_music_api::models::SourceSetting> {
    vec![
        moosicbox_music_api::models::SourceSetting {
            name: PLAYBACK_CLIENT_ID_SETTING.to_string(),
            label: "Playback client ID".to_string(),
            description: Some(
                "The Tidal client to sign in and play under. Tidal decides what each client \
                 may stream, and lossless needs one that may. Blank uses \
                 TIDAL_PLAYBACK_CLIENT_ID, else MoosicBox's own client."
                    .to_string(),
            ),
            value: client.map(|(id, _)| id.clone()),
            secret: false,
            is_set: client.is_some(),
            choices: vec![],
        },
        moosicbox_music_api::models::SourceSetting {
            name: PLAYBACK_CLIENT_SECRET_SETTING.to_string(),
            label: "Playback client secret".to_string(),
            description: Some("Its secret, for a client that has one.".to_string()),
            value: None,
            secret: true,
            is_set: client.is_some_and(|(_, secret)| secret.is_some()),
            choices: vec![],
        },
    ]
}

#[cfg(feature = "db")]
/// The playback client the settings `values` set, given the `current` one: a
/// blank id clears it, and a blank secret keeps the current secret for the same
/// client.
fn playback_client_setting(
    values: &std::collections::BTreeMap<String, String>,
    current: Option<(String, Option<String>)>,
) -> Option<(String, Option<String>)> {
    let value = |name| {
        values
            .get(name)
            .map(|x: &String| x.trim().to_string())
            .filter(|x| !x.is_empty())
    };
    let id = value(PLAYBACK_CLIENT_ID_SETTING)?;
    let secret = value(PLAYBACK_CLIENT_SECRET_SETTING).or_else(|| {
        current
            .filter(|(current_id, _)| *current_id == id)
            .and_then(|(_, secret)| secret)
    });

    Some((id, secret))
}

/// Implementation of the [`MusicApi`] trait for Tidal streaming service.
pub struct TidalMusicApi {
    #[cfg(feature = "db")]
    db: LibraryDatabase,
    auth: ApiAuth,
}

impl TidalMusicApi {
    /// Creates a new builder for configuring a `TidalMusicApi` instance.
    #[must_use]
    pub fn builder() -> TidalMusicApiBuilder {
        TidalMusicApiBuilder::default()
    }

    #[cfg(test)]
    fn auth_state(&self) -> moosicbox_api_auth::AuthState {
        self.auth.state()
    }
}

#[async_trait]
impl MusicApi for TidalMusicApi {
    fn source(&self) -> &ApiSource {
        &API_SOURCE
    }

    async fn artists(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
        order: Option<ArtistOrder>,
        order_direction: Option<ArtistOrderDirection>,
    ) -> PagingResult<Artist, moosicbox_music_api::Error> {
        Ok(favorite_artists(
            #[cfg(feature = "db")]
            &self.db,
            offset,
            limit,
            order.map(Into::into),
            order_direction.map(Into::into),
            None,
            None,
            None,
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
            None,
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
            None,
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
            None,
            None,
        )
        .await?;

        Ok(artist
            .picture_url(size.into())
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
            request.sort.as_ref().map(|x| (*x).into()),
            request.sort.as_ref().map(|x| (*x).into()),
            None,
            None,
            None,
            None,
            None,
        )
        .await?
        .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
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

        let tracks = album_tracks(
            #[cfg(feature = "db")]
            &self.db,
            album_id,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await?
        .with_rest_of_items_in_batches()
        .await?;

        let quality = tracks
            .iter()
            .filter_map(|track| {
                TidalAudioQuality::from_media_metadata(
                    &track.audio_quality,
                    &track.media_metadata_tags,
                )
            })
            .max();

        let items = vec![AlbumVersion {
            tracks: tracks.into_iter().map(Into::into).collect(),
            format: Some(AudioFormat::Flac),
            bit_depth: quality.and_then(TidalAudioQuality::bit_depth),
            sample_rate: quality.and_then(TidalAudioQuality::sample_rate),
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
        let offset = offset.unwrap_or(0);
        let limit = limit.unwrap_or(100);

        Ok(if let Some(album_type) = album_type {
            artist_albums(
                #[cfg(feature = "db")]
                &self.db,
                artist_id,
                Some(offset),
                Some(limit),
                Some(album_type.try_into()?),
                None,
                None,
                None,
                None,
            )
            .await?
            .inner_try_into_map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
        } else {
            let pages = futures::future::join_all(
                vec![
                    TidalAlbumType::Lp,
                    TidalAlbumType::EpsAndSingles,
                    TidalAlbumType::Compilations,
                ]
                .into_iter()
                .map(|album_type| {
                    artist_albums(
                        #[cfg(feature = "db")]
                        &self.db,
                        artist_id,
                        Some(offset),
                        Some(limit),
                        Some(album_type),
                        None,
                        None,
                        None,
                        None,
                    )
                }),
            )
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;

            let total = pages.iter().map(|page| page.total().unwrap()).sum();

            #[cfg(feature = "db")]
            let db = self.db.clone();
            let artist_id = artist_id.clone();

            PagingResponse {
                page: Page::WithTotal {
                    items: pages
                        .into_iter()
                        .flat_map(moosicbox_paging::PagingResponse::into_items)
                        .collect::<Vec<_>>(),
                    offset,
                    limit,
                    total,
                },
                fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
                    #[cfg(feature = "db")]
                    let db = db.clone();
                    let artist_id = artist_id.clone();

                    Box::pin(async move {
                        artist_albums(
                            #[cfg(feature = "db")]
                            &db,
                            &artist_id,
                            Some(offset),
                            Some(limit),
                            None,
                            None,
                            None,
                            None,
                            None,
                        )
                        .await
                    })
                }))),
            }
            .inner_try_into_map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
        })
    }

    async fn add_album(&self, album_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(add_favorite_album(
            #[cfg(feature = "db")]
            &self.db,
            album_id,
            None,
            None,
            None,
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
            None,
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
            None,
            None,
        )
        .await?;

        Ok(album
            .cover_url(size.into())
            .map(|url| ImageCoverSource::RemoteUrl { url, headers: None }))
    }

    async fn tracks(
        &self,
        track_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
        order: Option<TrackOrder>,
        order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<Track, moosicbox_music_api::Error> {
        let Some(track_ids) = track_ids else {
            return Ok(favorite_tracks(
                #[cfg(feature = "db")]
                &self.db,
                offset,
                limit,
                order.map(Into::into),
                order_direction.map(Into::into),
                None,
                None,
                None,
                None,
                None,
            )
            .await?
            .inner_into());
        };

        let offset = offset.unwrap_or(0) as usize;
        let offset = if offset > track_ids.len() {
            track_ids.len()
        } else {
            offset
        };
        let limit = limit.unwrap_or(30) as usize;
        let limit = if limit > track_ids.len() {
            track_ids.len()
        } else {
            limit
        };

        let track_ids = &track_ids[offset..limit];
        let mut all_tracks = vec![];

        let chunks = track_ids
            .iter()
            .chunks(10)
            .into_iter()
            .map(|x| x.into_iter().collect_vec())
            .collect_vec();

        for chunk in chunks {
            let mut tracks = vec![];

            for track_id in chunk {
                tracks.push(track(
                    #[cfg(feature = "db")]
                    &self.db,
                    track_id,
                    None,
                    None,
                    None,
                    None,
                ));
            }

            let tracks = futures::future::join_all(tracks).await;
            let tracks = tracks.into_iter().collect::<Result<Vec<_>, _>>();
            let tracks = match tracks {
                Ok(tracks) => tracks,
                Err(e) => {
                    moosicbox_assert::die_or_err!(
                        moosicbox_music_api::Error::Other(Box::new(e)),
                        "Failed to fetch track: {e:?}",
                    );
                }
            };
            all_tracks.extend(tracks);
        }

        Ok(PagingResponse {
            page: Page::WithTotal {
                items: all_tracks.into_iter().map(Into::into).collect(),
                offset: u32::try_from(offset).unwrap(),
                limit: u32::try_from(limit).unwrap(),
                total: u32::try_from(track_ids.len()).unwrap(),
            },
            fetch: Arc::new(Mutex::new(Box::new(move |_offset, _count| {
                Box::pin(async move { unimplemented!("Fetching tracks is not implemented") })
            }))),
        })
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
                None,
                None,
            )
            .await?
            .into(),
        ))
    }

    async fn track_lyrics(
        &self,
        track_id: &Id,
    ) -> Result<Option<Lyrics>, moosicbox_music_api::Error> {
        Ok(track_lyrics(
            #[cfg(feature = "db")]
            &self.db,
            track_id,
            None,
            None,
            None,
            None,
        )
        .await?
        .and_then(TidalLyrics::into_lyrics))
    }

    async fn add_track(&self, track_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(add_favorite_track(
            #[cfg(feature = "db")]
            &self.db,
            track_id,
            None,
            None,
            None,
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
            None,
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
        let info = track_playback_info(
            #[cfg(feature = "db")]
            &self.db,
            quality.audio.into(),
            track.id(),
            None,
        )
        .await?;
        let stream = playback_stream(&info)?;

        let Some(track) = track.track(self).await? else {
            return Ok(None);
        };
        let media = track.media_ref();

        Ok(Some(match stream {
            PlaybackStream::Url { url, format } => MediaStreamSource::RemoteUrl {
                url,
                format: StreamFormat::from_audio_format(format)
                    .unwrap_or_else(StreamFormat::unknown_audio),
                media,
                headers: None,
                expires_at: None,
            },
            PlaybackStream::Segmented { stream, format } => MediaStreamSource::Segmented {
                format: segmented_stream_format(
                    &stream,
                    StreamFormat::from_audio_format(format)
                        .and_then(|format| format.audio_codec())
                        .unwrap_or_default(),
                ),
                stream,
                media,
                headers: None,
            },
        }))
    }

    async fn media_size(
        &self,
        _track: TrackOrId,
        source: &MediaStreamSource,
        _quality: PlaybackQuality,
    ) -> Result<Option<u64>, moosicbox_music_api::Error> {
        // The source's own size: a segmented one's isn't known until it's read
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

    #[cfg(feature = "db")]
    async fn settings(
        &self,
    ) -> Result<Vec<moosicbox_music_api::models::SourceSetting>, moosicbox_music_api::Error> {
        let client = db::get_tidal_playback_client(&self.db)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?;

        Ok(playback_client_settings(client.as_ref()))
    }

    #[cfg(feature = "db")]
    async fn set_settings(
        &self,
        values: std::collections::BTreeMap<String, String>,
    ) -> Result<(), moosicbox_music_api::Error> {
        let current = db::get_tidal_playback_client(&self.db)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?;
        let client = playback_client_setting(&values, current);

        db::set_tidal_playback_client(
            &self.db,
            client
                .as_ref()
                .map(|(id, secret)| (id.as_str(), secret.as_deref())),
        )
        .await
        .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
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
            None,
            None,
        )
        .await?
        .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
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
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await?;

        Ok(results.into())
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_api_auth::AuthState;

    use super::*;
    use pretty_assertions::assert_eq;

    #[test_log::test]
    fn an_answers_status_is_told_and_other_errors_are_not_answers() {
        let error = moosicbox_music_api::Error::from(Error::HttpRequestFailed(429, "busy".into()));
        let text = Error::HttpRequestFailed(429, "busy".into()).to_string();
        assert_eq!(error.to_string(), text);
        assert!(matches!(
            error,
            moosicbox_music_api::Error::HttpStatus { status: 429, .. }
        ));
        let not_ready = r#"{"status":401,"subStatus":4005}"#;
        assert!(matches!(
            Error::HttpRequestFailed(401, not_ready.into()).into(),
            moosicbox_music_api::Error::Unavailable(_)
        ));
        assert!(matches!(
            moosicbox_music_api::Error::from(Error::Unauthorized),
            moosicbox_music_api::Error::Other(_)
        ));
    }

    #[test]
    fn lyrics_are_synced_when_tidal_has_them_synced() {
        let lyrics: TidalLyrics = serde_json::from_value(serde_json::json!({
            "trackId": 1,
            "lyricsProvider": "MUSIXMATCH",
            "lyrics": "One\nTwo",
            "subtitles": "[00:01.00] One\n[00:02.50] Two",
            "isRightToLeft": false,
        }))
        .unwrap();
        let lyrics = lyrics.into_lyrics().unwrap();

        assert!(lyrics.synced);
        assert_eq!(lyrics.line_at(2.6), Some(1));
        assert_eq!(
            lyrics.source,
            LyricsSource::Service {
                name: "Tidal".into()
            }
        );
    }

    #[test]
    fn lyrics_are_plain_without_synced_ones() {
        let lyrics: TidalLyrics = serde_json::from_value(serde_json::json!({
            "lyrics": "One\nTwo",
            "subtitles": "",
        }))
        .unwrap();
        let lyrics = lyrics.into_lyrics().unwrap();

        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines.len(), 2);

        let none: TidalLyrics = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(none.into_lyrics(), None);
    }

    #[test]
    fn the_account_is_the_sign_in_user_s_name_or_email() {
        let name = |user| sign_in_account(user).name;

        assert_eq!(
            name(r#"{"userId":1,"username":"me@example.com","email":"other@example.com"}"#)
                .as_deref(),
            Some("me@example.com")
        );
        assert_eq!(
            name(r#"{"userId":1,"username":" ","email":"me@example.com"}"#).as_deref(),
            Some("me@example.com")
        );
        // A sign-in that didn't return the user stores an empty object
        assert_eq!(sign_in_account("{}"), Account::default());
        assert_eq!(sign_in_account(""), Account::default());
    }

    #[test]
    fn the_account_s_country_is_the_sign_in_user_s() {
        let account =
            sign_in_account(r#"{"userId":1,"email":"me@example.com","countryCode":"NO"}"#);

        assert_eq!(account.country.as_deref(), Some("NO"));
    }

    #[test]
    fn a_subscription_adds_its_plan_status_and_best_quality_to_the_account() {
        let subscription: TidalSubscription = serde_json::from_value(serde_json::json!({
            "startDate": "2024-01-01T00:00:00.000+0000",
            "validUntil": "2027-01-01T00:00:00.000+0000",
            "status": "ACTIVE",
            "subscription": { "type": "HIFI_PLUS", "offlineGracePeriod": 30 },
            "highestSoundQuality": "HI_RES_LOSSLESS",
            "premiumAccess": true,
        }))
        .unwrap();
        let account = Account {
            name: Some("me@example.com".to_string()),
            country: Some("US".to_string()),
            ..Account::default()
        };

        assert_eq!(
            subscription.add_to(account),
            Account {
                name: Some("me@example.com".to_string()),
                subscription: Some("HiFi Plus".to_string()),
                country: Some("US".to_string()),
                status: Some("Active".to_string()),
                max_bit_depth: Some(24),
                max_sample_rate: Some(192_000),
            }
        );
    }

    #[test]
    fn a_lossy_subscription_has_no_bit_depth_to_show() {
        let subscription: TidalSubscription = serde_json::from_value(serde_json::json!({
            "status": "CANCELLED",
            "subscription": { "type": "FREE" },
            "highestSoundQuality": "HIGH",
        }))
        .unwrap();

        let account = subscription.add_to(Account::default());

        assert_eq!(account.subscription.as_deref(), Some("Free"));
        assert_eq!(account.status.as_deref(), Some("Cancelled"));
        assert_eq!(account.max_bit_depth, None);
        assert_eq!(account.max_sample_rate, None);
    }

    #[test]
    fn a_lossless_subscription_streams_cd_quality() {
        let subscription = TidalSubscription {
            highest_sound_quality: Some("LOSSLESS".to_string()),
            ..TidalSubscription::default()
        };

        let account = subscription.add_to(Account::default());

        assert_eq!(account.max_bit_depth, Some(16));
        assert_eq!(account.max_sample_rate, Some(44_100));
        assert_eq!(account.subscription, None);
    }

    #[test]
    fn a_page_of_new_releases_reads_its_albums_and_total() {
        let value = serde_json::json!({
            "limit": 1,
            "offset": 0,
            "totalNumberOfItems": 250,
            "items": [{
                "id": 12,
                "title": "New Album",
                "type": "ALBUM",
                "artist": { "id": 34, "name": "Someone" },
                "audioQuality": "LOSSLESS",
                "copyright": null,
                "cover": "aa-bb",
                "duration": 2400,
                "explicit": false,
                "numberOfTracks": 10,
                "popularity": 50,
                "releaseDate": "2026-11-27",
                "mediaMetadata": { "tags": ["LOSSLESS"] },
            }],
        });

        let (albums, total) = album_page(&value).unwrap();

        assert_eq!(total, 250);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].id, 12);
        assert_eq!(albums[0].title, "New Album");
        assert_eq!(albums[0].artist, "Someone");
        assert_eq!(albums[0].release_date.as_deref(), Some("2026-11-27"));
    }

    #[test]
    fn a_list_response_without_items_is_a_failed_request() {
        let value = serde_json::json!({ "status": 401, "userMessage": "Unauthorized" });

        assert!(album_page(&value).is_err());
    }

    #[test]
    fn new_releases_come_from_tidal_s_featured_new_albums() {
        assert_eq!(
            TidalApiEndpoint::NewReleases.to_url(),
            "https://api.tidal.com/v1/featured/new/albums"
        );
    }

    fn playback_info(
        mime_type: &str,
        manifest: &str,
        audio_quality: &str,
    ) -> TidalTrackPlaybackInfo {
        TidalTrackPlaybackInfo {
            album_peak_amplitude: 1.0,
            album_replay_gain: -7.0,
            asset_presentation: "FULL".to_string(),
            audio_mode: "STEREO".to_string(),
            audio_quality: audio_quality.to_string(),
            bit_depth: Some(16),
            manifest: general_purpose::STANDARD.encode(manifest),
            manifest_hash: String::new(),
            manifest_mime_type: mime_type.to_string(),
            sample_rate: Some(44_100),
            track_id: 1,
            track_peak_amplitude: 1.0,
            track_replay_gain: -7.0,
        }
    }

    #[test]
    fn a_single_url_manifest_is_one_resource_in_its_codec() {
        let flac = playback_info(
            "application/vnd.tidal.bts",
            r#"{"mimeType":"audio/flac","codecs":"flac","encryptionType":"NONE","urls":["https://cdn.example.com/1.flac"]}"#,
            "LOSSLESS",
        );
        let aac = playback_info(
            "application/vnd.tidal.bts",
            r#"{"mimeType":"audio/mp4","codecs":"mp4a.40.2","encryptionType":"NONE","urls":["https://cdn.example.com/1.m4a"]}"#,
            "HIGH",
        );

        assert_eq!(
            playback_stream(&flac).unwrap(),
            PlaybackStream::Url {
                url: "https://cdn.example.com/1.flac".to_string(),
                format: AudioFormat::Flac,
            }
        );
        assert_eq!(
            playback_stream(&aac).unwrap(),
            PlaybackStream::Url {
                url: "https://cdn.example.com/1.m4a".to_string(),
                format: AudioFormat::Aac,
            }
        );
    }

    #[test]
    fn a_dash_manifest_is_segments() {
        let info = playback_info(
            "application/dash+xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT8.2S">
  <Period id="0">
    <AdaptationSet id="0" contentType="audio" mimeType="audio/mp4">
      <Representation id="FLAC,44100,16" codecs="flac" bandwidth="845000">
        <SegmentTemplate timescale="44100" startNumber="1"
            initialization="https://cdn.example.com/0.mp4?token=x"
            media="https://cdn.example.com/$Number$.mp4?token=x">
          <SegmentTimeline><S d="176128" r="1"/><S d="10000"/></SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#,
            "LOSSLESS",
        );

        let PlaybackStream::Segmented { stream, format } = playback_stream(&info).unwrap() else {
            panic!("expected segments");
        };
        assert_eq!(format, AudioFormat::Flac);
        assert_eq!(
            stream.init.map(|x| x.url).as_deref(),
            Some("https://cdn.example.com/0.mp4?token=x")
        );
        assert_eq!(stream.segments.len(), 3);
        assert_eq!(
            stream.segments[2].url,
            "https://cdn.example.com/3.mp4?token=x"
        );
    }

    #[test]
    fn manifests_that_cannot_play_are_refused() {
        let encrypted = playback_info(
            "application/vnd.tidal.bts",
            r#"{"codecs":"flac","encryptionType":"OLD_AES","urls":["https://cdn.example.com/1.flac"]}"#,
            "LOSSLESS",
        );
        let unknown = playback_info("application/vnd.example", "{}", "LOSSLESS");
        let no_url = playback_info(
            "application/vnd.tidal.bts",
            r#"{"codecs":"flac","encryptionType":"NONE","urls":[]}"#,
            "LOSSLESS",
        );

        assert!(
            matches!(playback_stream(&encrypted), Err(Error::Manifest(x)) if x.contains("encrypted"))
        );
        assert!(
            matches!(playback_stream(&unknown), Err(Error::Manifest(x)) if x.contains("vnd.example"))
        );
        assert!(
            matches!(playback_stream(&no_url), Err(Error::Manifest(x)) if x.contains("no URL"))
        );
    }

    #[cfg(feature = "db")]
    #[test]
    fn the_playback_client_setting_keeps_its_secret_unless_replaced() {
        let values = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let current = Some(("client".to_string(), Some("secret".to_string())));

        // A blank secret keeps the saved one for the same client
        assert_eq!(
            playback_client_setting(
                &values(&[
                    (PLAYBACK_CLIENT_ID_SETTING, "client"),
                    (PLAYBACK_CLIENT_SECRET_SETTING, ""),
                ]),
                current.clone()
            ),
            current
        );
        // But not for another client
        assert_eq!(
            playback_client_setting(
                &values(&[(PLAYBACK_CLIENT_ID_SETTING, " other ")]),
                current.clone()
            ),
            Some(("other".to_string(), None))
        );
        // A new secret replaces it
        assert_eq!(
            playback_client_setting(
                &values(&[
                    (PLAYBACK_CLIENT_ID_SETTING, "client"),
                    (PLAYBACK_CLIENT_SECRET_SETTING, "new"),
                ]),
                current.clone()
            ),
            Some(("client".to_string(), Some("new".to_string())))
        );
        // A blank id clears it
        assert_eq!(
            playback_client_setting(&values(&[(PLAYBACK_CLIENT_ID_SETTING, "")]), current),
            None
        );
    }

    #[cfg(feature = "db")]
    #[test]
    fn the_playback_client_settings_never_give_out_the_secret() {
        let client = ("client".to_string(), Some("secret".to_string()));
        let settings = playback_client_settings(Some(&client));

        assert_eq!(settings[0].value.as_deref(), Some("client"));
        assert!(settings[1].secret);
        assert!(settings[1].is_set);
        assert_eq!(settings[1].value, None);
        assert!(!playback_client_settings(None)[1].is_set);
    }

    #[test]
    fn only_token_problems_are_worth_a_new_token() {
        assert!(!is_token_problem(
            r#"{"status":401,"subStatus":4005,"userMessage":"Asset is not ready for playback"}"#
        ));
        assert!(is_token_problem(
            r#"{"status":401,"subStatus":11003,"userMessage":"The token has expired."}"#
        ));
        assert!(is_token_problem(""));
    }

    #[test]
    fn refreshing_authenticates_a_client_with_a_secret() {
        let client = credentials::Client {
            id: "client".to_string(),
            secret: Some("secret".to_string()),
        };
        let params = refresh_params(&client, "refresh");

        assert_eq!(params["client_id"], "client");
        assert_eq!(params["client_secret"], "secret");
        assert_eq!(params["refresh_token"], "refresh");
        assert_eq!(params["grant_type"], "refresh_token");
    }

    #[test]
    fn refreshing_a_client_without_a_secret_sends_none() {
        let client = credentials::Client {
            id: "public-client".to_string(),
            secret: None,
        };
        let params = refresh_params(&client, "refresh");

        assert_eq!(params["client_id"], "public-client");
        assert!(params.get("client_secret").is_none());
    }

    #[cfg(feature = "db")]
    #[test_log::test(switchy_async::test)]
    async fn once_device_sign_ins_cant_move_sign_in_is_finished_by_pasting() {
        // Where Tidal won't move a device sign-in to the playback client
        DEVICE_SIGN_IN_CANT_MOVE.store(true, std::sync::atomic::Ordering::SeqCst);

        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_library(&*database).await.unwrap();
        let db: LibraryDatabase = std::sync::Arc::new(database).into();
        db::set_tidal_playback_client(&db, Some(("the-client", None)))
            .await
            .unwrap();
        let api = TidalMusicApi::builder()
            .with_db(db.clone())
            .build()
            .await
            .unwrap();

        let authorization = api
            .auth
            .begin_poll_login(moosicbox_api_auth::poll::AuthorizationRequest::default())
            .await
            .unwrap();

        assert!(authorization.needs_pasted_url);
        let url = url::Url::parse(&authorization.url).unwrap();
        assert_eq!(url.host_str(), Some("login.tidal.com"));
        assert!(
            url.query_pairs()
                .any(|(name, value)| name == "client_id" && value == "the-client")
        );
        assert!(matches!(
            api.auth_state(),
            AuthState::AwaitingAuthorization {
                needs_pasted_url: true,
                ..
            }
        ));

        // An address without a code is refused, and can be pasted again
        assert!(
            api.auth
                .complete_poll_login("https://tidal.com/android/login/auth?error=x")
                .await
                .is_err()
        );
        assert!(pkce::is_attempt(&authorization.device_code));
    }

    #[cfg(feature = "db")]
    #[test_log::test(switchy_async::test)]
    async fn the_playback_client_is_saved_per_profile_and_used_for_playback() {
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_library(&*database).await.unwrap();
        let db: LibraryDatabase = std::sync::Arc::new(database).into();
        let api = TidalMusicApi::builder()
            .with_db(db.clone())
            .build()
            .await
            .unwrap();

        // Unset: the default client
        assert_eq!(
            playback_client(&db).await,
            credentials::default_playback_client()
        );
        assert!(!api.settings().await.unwrap()[0].is_set);

        api.set_settings(std::collections::BTreeMap::from([
            (PLAYBACK_CLIENT_ID_SETTING.to_string(), "client".to_string()),
            (
                PLAYBACK_CLIENT_SECRET_SETTING.to_string(),
                "secret".to_string(),
            ),
        ]))
        .await
        .unwrap();
        assert_eq!(
            playback_client(&db).await,
            credentials::Client {
                id: "client".to_string(),
                secret: Some("secret".to_string()),
            }
        );
        let settings = api.settings().await.unwrap();
        assert_eq!(settings[0].value.as_deref(), Some("client"));
        assert!(settings[1].is_set);

        // Cleared: the default again
        api.set_settings(std::collections::BTreeMap::from([(
            PLAYBACK_CLIENT_ID_SETTING.to_string(),
            String::new(),
        )]))
        .await
        .unwrap();
        assert_eq!(
            playback_client(&db).await,
            credentials::default_playback_client()
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn tidal_auth_state_covers_stored_credential_outcomes() {
        let builder = TidalMusicApi::builder();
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
                        Box::new(std::io::Error::other("stored Tidal credentials rejected"))
                            as Box<dyn std::error::Error + Send>,
                    )
                })
                .await
                .is_err()
        );
        assert_eq!(
            api.auth_state(),
            AuthState::Failed {
                message: "stored Tidal credentials rejected".to_string()
            }
        );
    }

    #[test_log::test]
    fn test_replace_all_single_replacement() {
        let input = "https://api.tidal.com/v1/artists/:artistId";
        let result = replace_all(input, &[(":artistId", "12345")]);
        assert_eq!(result, "https://api.tidal.com/v1/artists/12345");
    }

    #[test_log::test]
    fn test_replace_all_multiple_replacements() {
        let input = "https://api.tidal.com/v1/users/:userId/favorites/artists/:artistId";
        let result = replace_all(input, &[(":userId", "999"), (":artistId", "12345")]);
        assert_eq!(
            result,
            "https://api.tidal.com/v1/users/999/favorites/artists/12345"
        );
    }

    #[test_log::test]
    fn test_replace_all_no_replacements() {
        let input = "https://api.tidal.com/v1/search";
        let result = replace_all(input, &[]);
        assert_eq!(result, "https://api.tidal.com/v1/search");
    }

    #[test_log::test]
    fn test_replace_all_pattern_not_found() {
        let input = "https://api.tidal.com/v1/search";
        let result = replace_all(input, &[(":artistId", "12345")]);
        assert_eq!(result, "https://api.tidal.com/v1/search");
    }

    #[test_log::test]
    fn test_attach_query_string_single_param() {
        let result = attach_query_string("https://api.tidal.com/v1/search", &[("query", "test")]);
        assert_eq!(result, "https://api.tidal.com/v1/search?query=test");
    }

    #[test_log::test]
    fn test_attach_query_string_multiple_params() {
        let result = attach_query_string(
            "https://api.tidal.com/v1/search",
            &[("query", "test"), ("limit", "10"), ("offset", "0")],
        );
        assert_eq!(
            result,
            "https://api.tidal.com/v1/search?query=test&limit=10&offset=0"
        );
    }

    #[test_log::test]
    fn test_attach_query_string_url_encoding() {
        let result = attach_query_string(
            "https://api.tidal.com/v1/search",
            &[("query", "test artist")],
        );
        assert_eq!(result, "https://api.tidal.com/v1/search?query=test+artist");
    }

    #[test_log::test]
    fn test_attach_query_string_special_characters() {
        let result = attach_query_string(
            "https://api.tidal.com/v1/search",
            &[("query", "test&special=chars")],
        );
        assert_eq!(
            result,
            "https://api.tidal.com/v1/search?query=test%26special%3Dchars"
        );
    }

    #[test_log::test]
    fn test_attach_query_string_empty_params() {
        let result = attach_query_string("https://api.tidal.com/v1/search", &[]);
        assert_eq!(result, "https://api.tidal.com/v1/search?");
    }

    #[test_log::test]
    fn test_tidal_api_endpoint_basic() {
        let url = tidal_api_endpoint!(Album);
        assert_eq!(url, "https://api.tidal.com/v1/albums/:albumId");
    }

    #[test_log::test]
    fn test_tidal_api_endpoint_with_params() {
        let url = tidal_api_endpoint!(Album, &[(":albumId", "123456")]);
        assert_eq!(url, "https://api.tidal.com/v1/albums/123456");
    }

    #[test_log::test]
    fn test_tidal_api_endpoint_with_query() {
        let url = tidal_api_endpoint!(Album, &[(":albumId", "123456")], &[("locale", "en_US")]);
        assert_eq!(url, "https://api.tidal.com/v1/albums/123456?locale=en_US");
    }

    #[test_log::test]
    fn test_tidal_api_endpoint_search() {
        let url = tidal_api_endpoint!(Search);
        assert_eq!(url, "https://api.tidal.com/v1/search/top-hits");
    }

    #[test_log::test]
    fn test_tidal_api_endpoint_favorite_artists() {
        let url = tidal_api_endpoint!(FavoriteArtists, &[(":userId", "999")]);
        assert_eq!(url, "https://api.tidal.com/v1/users/999/favorites/artists");
    }

    #[test_log::test]
    fn test_tidal_api_endpoint_remove_favorite_artist() {
        let url = tidal_api_endpoint!(
            RemoveFavoriteArtist,
            &[(":userId", "999"), (":artistId", "12345")]
        );
        assert_eq!(
            url,
            "https://api.tidal.com/v1/users/999/favorites/artists/12345"
        );
    }

    #[test_log::test]
    fn test_album_type_from_tidal_album_type() {
        assert_eq!(AlbumType::from(TidalAlbumType::Lp), AlbumType::Lp);
        assert_eq!(
            AlbumType::from(TidalAlbumType::EpsAndSingles),
            AlbumType::EpsAndSingles
        );
        assert_eq!(
            AlbumType::from(TidalAlbumType::Compilations),
            AlbumType::Compilations
        );
    }

    #[test_log::test]
    fn test_search_type_from_tidal_search_type() {
        assert_eq!(
            TidalSearchType::from(SearchType::Artists),
            TidalSearchType::Artists
        );
        assert_eq!(
            TidalSearchType::from(SearchType::Albums),
            TidalSearchType::Albums
        );
        assert_eq!(
            TidalSearchType::from(SearchType::Tracks),
            TidalSearchType::Tracks
        );
        assert_eq!(
            TidalSearchType::from(SearchType::Videos),
            TidalSearchType::Videos
        );
        assert_eq!(
            TidalSearchType::from(SearchType::Playlists),
            TidalSearchType::Playlists
        );
        assert_eq!(
            TidalSearchType::from(SearchType::UserProfiles),
            TidalSearchType::UserProfiles
        );
    }

    #[test_log::test]
    fn test_tidal_album_type_from_str_epsandsingles() {
        assert_eq!(
            TidalAlbumType::from("EPSANDSINGLES"),
            TidalAlbumType::EpsAndSingles
        );
    }

    #[test_log::test]
    fn test_tidal_album_type_from_str_ep() {
        assert_eq!(TidalAlbumType::from("EP"), TidalAlbumType::EpsAndSingles);
    }

    #[test_log::test]
    fn test_tidal_album_type_from_str_single() {
        assert_eq!(
            TidalAlbumType::from("SINGLE"),
            TidalAlbumType::EpsAndSingles
        );
    }

    #[test_log::test]
    fn test_tidal_album_type_from_str_compilations() {
        assert_eq!(
            TidalAlbumType::from("COMPILATIONS"),
            TidalAlbumType::Compilations
        );
    }

    #[test_log::test]
    fn test_tidal_album_type_from_str_lp() {
        assert_eq!(TidalAlbumType::from("LP"), TidalAlbumType::Lp);
    }

    #[test_log::test]
    fn test_tidal_album_type_from_str_unknown_defaults_to_lp() {
        assert_eq!(TidalAlbumType::from("UNKNOWN"), TidalAlbumType::Lp);
        assert_eq!(TidalAlbumType::from("ALBUM"), TidalAlbumType::Lp);
        assert_eq!(TidalAlbumType::from(""), TidalAlbumType::Lp);
    }

    #[test_log::test]
    fn test_tidal_album_order_direction_from_album_sort_ascending() {
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumSort::ArtistAsc),
            TidalAlbumOrderDirection::Asc
        );
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumSort::NameAsc),
            TidalAlbumOrderDirection::Asc
        );
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumSort::ReleaseDateAsc),
            TidalAlbumOrderDirection::Asc
        );
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumSort::DateAddedAsc),
            TidalAlbumOrderDirection::Asc
        );
    }

    #[test_log::test]
    fn test_tidal_album_order_direction_from_album_sort_descending() {
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumSort::NameDesc),
            TidalAlbumOrderDirection::Desc
        );
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumSort::ArtistDesc),
            TidalAlbumOrderDirection::Desc
        );
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumSort::ReleaseDateDesc),
            TidalAlbumOrderDirection::Desc
        );
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumSort::DateAddedDesc),
            TidalAlbumOrderDirection::Desc
        );
    }

    #[test_log::test]
    fn test_tidal_artist_order_from_artist_order() {
        assert_eq!(
            TidalArtistOrder::from(ArtistOrder::DateAdded),
            TidalArtistOrder::Date
        );
    }

    #[test_log::test]
    fn test_tidal_artist_order_direction_from_artist_order_direction() {
        assert_eq!(
            TidalArtistOrderDirection::from(ArtistOrderDirection::Ascending),
            TidalArtistOrderDirection::Asc
        );
        assert_eq!(
            TidalArtistOrderDirection::from(ArtistOrderDirection::Descending),
            TidalArtistOrderDirection::Desc
        );
    }

    #[test_log::test]
    fn test_tidal_album_order_from_album_sort() {
        assert_eq!(
            TidalAlbumOrder::from(AlbumSort::NameAsc),
            TidalAlbumOrder::Date
        );
        assert_eq!(
            TidalAlbumOrder::from(AlbumSort::DateAddedDesc),
            TidalAlbumOrder::Date
        );
    }

    #[test_log::test]
    fn test_tidal_album_order_from_album_order() {
        assert_eq!(
            TidalAlbumOrder::from(AlbumOrder::DateAdded),
            TidalAlbumOrder::Date
        );
    }

    #[test_log::test]
    fn test_tidal_album_order_direction_from_album_order_direction() {
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumOrderDirection::Ascending),
            TidalAlbumOrderDirection::Asc
        );
        assert_eq!(
            TidalAlbumOrderDirection::from(AlbumOrderDirection::Descending),
            TidalAlbumOrderDirection::Desc
        );
    }

    #[test_log::test]
    fn test_tidal_track_order_from_track_order() {
        assert_eq!(
            TidalTrackOrder::from(TrackOrder::DateAdded),
            TidalTrackOrder::Date
        );
    }

    #[test_log::test]
    fn test_tidal_track_order_direction_from_track_order_direction() {
        assert_eq!(
            TidalTrackOrderDirection::from(TrackOrderDirection::Ascending),
            TidalTrackOrderDirection::Asc
        );
        assert_eq!(
            TidalTrackOrderDirection::from(TrackOrderDirection::Descending),
            TidalTrackOrderDirection::Desc
        );
    }

    #[test_log::test]
    fn test_tidal_audio_quality_from_audio_quality_tier() {
        for (tier, expected) in [
            (AudioQualityTier::Low, TidalAudioQuality::High),
            (AudioQualityTier::Standard, TidalAudioQuality::High),
            (AudioQualityTier::Lossless, TidalAudioQuality::Lossless),
            (AudioQualityTier::HiRes, TidalAudioQuality::HiResLossless),
            (AudioQualityTier::Highest, TidalAudioQuality::HiResLossless),
        ] {
            assert_eq!(TidalAudioQuality::from(tier), expected, "{tier}");
        }
    }

    #[test_log::test]
    fn test_tidal_album_type_try_from_album_type_success() {
        assert_eq!(
            TidalAlbumType::try_from(AlbumType::Lp).unwrap(),
            TidalAlbumType::Lp
        );
        assert_eq!(
            TidalAlbumType::try_from(AlbumType::Compilations).unwrap(),
            TidalAlbumType::Compilations
        );
        assert_eq!(
            TidalAlbumType::try_from(AlbumType::EpsAndSingles).unwrap(),
            TidalAlbumType::EpsAndSingles
        );
    }

    #[test_log::test]
    fn test_tidal_album_type_try_from_album_type_unsupported() {
        assert!(TidalAlbumType::try_from(AlbumType::Live).is_err());
        assert!(TidalAlbumType::try_from(AlbumType::Other).is_err());
        assert!(TidalAlbumType::try_from(AlbumType::Download).is_err());
    }

    // ToValueType<TidalAlbumType> tests for JSON parsing
    #[test_log::test]
    fn test_tidal_album_type_to_value_type_lp() {
        let json_value = serde_json::json!("LP");
        let result: TidalAlbumType = (&json_value).to_value_type().unwrap();
        assert_eq!(result, TidalAlbumType::Lp);
    }

    #[test_log::test]
    fn test_tidal_album_type_to_value_type_epsandsingles() {
        let json_value = serde_json::json!("EPSANDSINGLES");
        let result: TidalAlbumType = (&json_value).to_value_type().unwrap();
        assert_eq!(result, TidalAlbumType::EpsAndSingles);
    }

    #[test_log::test]
    fn test_tidal_album_type_to_value_type_ep() {
        let json_value = serde_json::json!("EP");
        let result: TidalAlbumType = (&json_value).to_value_type().unwrap();
        assert_eq!(result, TidalAlbumType::EpsAndSingles);
    }

    #[test_log::test]
    fn test_tidal_album_type_to_value_type_single() {
        let json_value = serde_json::json!("SINGLE");
        let result: TidalAlbumType = (&json_value).to_value_type().unwrap();
        assert_eq!(result, TidalAlbumType::EpsAndSingles);
    }

    #[test_log::test]
    fn test_tidal_album_type_to_value_type_compilations() {
        let json_value = serde_json::json!("COMPILATIONS");
        let result: TidalAlbumType = (&json_value).to_value_type().unwrap();
        assert_eq!(result, TidalAlbumType::Compilations);
    }

    #[test_log::test]
    fn test_tidal_album_type_to_value_type_unknown_defaults_to_lp() {
        let json_value = serde_json::json!("UNKNOWN");
        let result: TidalAlbumType = (&json_value).to_value_type().unwrap();
        assert_eq!(result, TidalAlbumType::Lp);
    }

    #[test_log::test]
    fn test_tidal_album_type_to_value_type_null_returns_error() {
        let json_value = serde_json::json!(null);
        let result: Result<TidalAlbumType, _> = (&json_value).to_value_type();
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_tidal_album_type_to_value_type_number_returns_error() {
        let json_value = serde_json::json!(123);
        let result: Result<TidalAlbumType, _> = (&json_value).to_value_type();
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_tidal_album_type_to_value_type_object_returns_error() {
        let json_value = serde_json::json!({"type": "LP"});
        let result: Result<TidalAlbumType, _> = (&json_value).to_value_type();
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_tidal_album_type_to_value_type_array_returns_error() {
        let json_value = serde_json::json!(["LP"]);
        let result: Result<TidalAlbumType, _> = (&json_value).to_value_type();
        assert!(result.is_err());
    }
}
