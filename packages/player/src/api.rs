//! HTTP API endpoints for playback control.
//!
//! This module provides RESTful API endpoints for controlling playback, including
//! play, pause, stop, seek, and status operations. It uses Actix-web for HTTP handling
//! and integrates with the core playback functionality.
//!
//! # Endpoints
//!
//! * Play operations: `play_media_endpoint` (tracks and videos), `play_album_endpoint`
//! * Playback control: `pause_playback_endpoint`, `resume_playback_endpoint`, `stop_track_endpoint`
//! * Seeking and position: `seek_track_endpoint`, `next_track_endpoint`, `previous_track_endpoint`
//! * Status: `player_status_endpoint`
//! * General updates: `update_playback_endpoint`

#![allow(clippy::needless_for_each)]
#![allow(clippy::future_not_send)]

use actix_web::{
    Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorFailedDependency, ErrorInternalServerError, ErrorNotFound},
    get, post,
    web::{self, Json},
};
use moosicbox_media_api::MediaApis;
use moosicbox_media_models::MediaItem;
use moosicbox_music_api::{
    SourceToMusicApi as _,
    models::{AudioQualityTier, MediaKind, MediaQualityRequest, MediaRef},
};
use moosicbox_music_models::{
    ApiSource, AudioFormat, PlaybackQuality,
    id::{Id, ParseIdsError, parse_id_ranges},
};
use moosicbox_profiles::api::ProfileName;
use moosicbox_session::models::PlaybackTarget;
use serde::Deserialize;

use crate::{
    ApiPlaybackStatus, DEFAULT_PLAYBACK_RETRY_OPTIONS, PlaybackHandler, PlaybackStatus, PlayerError,
};

/// Binds all player API endpoints to the given service scope.
///
/// This function registers all playback control endpoints including play, pause,
/// resume, stop, seek, and status endpoints.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(play_media_endpoint)
        .service(play_album_endpoint)
        .service(pause_playback_endpoint)
        .service(resume_playback_endpoint)
        .service(update_playback_endpoint)
        .service(next_track_endpoint)
        .service(previous_track_endpoint)
        .service(stop_track_endpoint)
        .service(seek_track_endpoint)
        .service(player_status_endpoint)
        .service(signal_path_endpoint)
}

#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Library")),
    paths(
        play_album_endpoint,
        play_media_endpoint,
        stop_track_endpoint,
        seek_track_endpoint,
        update_playback_endpoint,
        next_track_endpoint,
        pause_playback_endpoint,
        resume_playback_endpoint,
        previous_track_endpoint,
        player_status_endpoint,
    ),
    components(schemas(
        crate::ApiPlayback,
        ApiPlaybackStatus,
        PlaybackStatus,
    ))
)]
/// `OpenAPI` documentation structure for player API endpoints.
pub struct Api;

impl From<PlayerError> for actix_web::Error {
    fn from(err: PlayerError) -> Self {
        match err {
            PlayerError::TrackNotFound(track_id) => {
                ErrorNotFound(format!("Track not found: {track_id}"))
            }
            PlayerError::DatabaseFetch(err) => {
                ErrorInternalServerError(format!("DB error: {err:?}"))
            }
            PlayerError::Http(err) => ErrorInternalServerError(format!("Http: {err:?}")),
            PlayerError::Parse(err) => ErrorInternalServerError(format!("Parse: {err:?}")),
            PlayerError::TrackNotLocal(track_id) => {
                ErrorBadRequest(format!("Track not stored locally: {track_id}"))
            }
            PlayerError::TrackFetchFailed(track_id) => {
                ErrorInternalServerError(format!("Failed to fetch track: {track_id}"))
            }
            PlayerError::AlbumFetchFailed(album_id) => {
                ErrorInternalServerError(format!("Failed to fetch album: {album_id}"))
            }
            PlayerError::NoPlayersPlaying => ErrorBadRequest(err),
            PlayerError::PositionOutOfBounds(position) => {
                ErrorBadRequest(format!("Position out of bounds: {position}"))
            }
            PlayerError::PlaybackNotPlaying(id) => {
                ErrorBadRequest(format!("Playback not playing: {id}"))
            }
            PlayerError::PlaybackAlreadyPlaying(id) => {
                ErrorBadRequest(format!("Playback already playing: {id}"))
            }
            PlayerError::InvalidPlaybackType => {
                ErrorBadRequest("Invalid Playback Type".to_string())
            }
            PlayerError::UnsupportedFormat(format) => {
                ErrorBadRequest(format!("Unsupported format: {format:?}"))
            }
            PlayerError::Playback(message)
            | PlayerError::Item(message)
            | PlayerError::Unreachable(message)
            | PlayerError::Output(message) => ErrorInternalServerError(message),
            PlayerError::Renderer(message) => ErrorFailedDependency(message),
            PlayerError::Send(err) => ErrorInternalServerError(err),
            PlayerError::IO(err) => ErrorInternalServerError(err),
            PlayerError::InvalidSession { .. }
            | PlayerError::Join { .. }
            | PlayerError::NoAudioOutputs
            | PlayerError::Cancelled
            | PlayerError::RetryRequested
            | PlayerError::InvalidState
            | PlayerError::InvalidSource
            | PlayerError::MissingSessionId
            | PlayerError::MissingProfile => ErrorInternalServerError(err),
            PlayerError::Acquire(err) => ErrorInternalServerError(err),
            PlayerError::Seek(err) => ErrorInternalServerError(err),
        }
    }
}

#[cfg(feature = "local")]
static PLAYER_CACHE: std::sync::LazyLock<
    std::sync::Arc<switchy_async::sync::Mutex<std::collections::BTreeMap<String, PlaybackHandler>>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Arc::new(switchy_async::sync::Mutex::new(
        std::collections::BTreeMap::new(),
    ))
});

#[allow(clippy::unused_async)]
async fn get_player(
    #[allow(unused)] host: Option<&str>,
) -> Result<PlaybackHandler, actix_web::Error> {
    #[cfg(not(feature = "local"))]
    {
        unimplemented!("get_player not supported without `local` feature")
    }
    #[cfg(feature = "local")]
    {
        use crate::{
            PlayerSource,
            local::{AppType, LocalPlayer},
        };
        use moosicbox_audio_output::default_output;

        Ok(PLAYER_CACHE
            .lock()
            .await
            .entry(
                host.as_ref()
                    .map_or_else(|| "local".into(), |h| format!("stream|{h}")),
            )
            .or_insert(if let Some(host) = host {
                let local_player = LocalPlayer::new(
                    PlayerSource::Remote {
                        host: host.to_string(),
                        query: None,
                        headers: None,
                    },
                    Some(super::PlaybackType::Stream),
                )
                .await
                .map_err(ErrorInternalServerError)?
                .with_default_output(
                    default_output()
                        .await
                        .ok_or_else(|| ErrorInternalServerError("Missing default audio output"))?,
                )
                .with_profile_config(AppType::Server);

                let playback = local_player.playback.clone();
                let output = local_player.output.clone();

                let handler = PlaybackHandler::new(local_player.clone())
                    .with_playback(playback)
                    .with_output(output);

                local_player
                    .playback_handler
                    .write()
                    .unwrap()
                    .replace(handler.clone());

                handler
            } else {
                let local_player =
                    LocalPlayer::new(PlayerSource::Local, None)
                        .await
                        .map_err(ErrorInternalServerError)?
                        .with_default_output(default_output().await.ok_or_else(|| {
                            ErrorInternalServerError("Missing default audio output")
                        })?)
                        .with_profile_config(AppType::Server);

                let playback = local_player.playback.clone();
                let output = local_player.output.clone();

                let handler = PlaybackHandler::new(local_player.clone())
                    .with_playback(playback)
                    .with_output(output);

                local_player
                    .playback_handler
                    .write()
                    .unwrap()
                    .replace(handler.clone());

                handler
            })
            .clone())
    }
}

/// The source named `source` (the library when `None`). The source is parsed from its name,
/// so an unknown one is a bad request rather than a panic.
///
/// # Errors
///
/// * If no such source is registered
fn api_source(source: Option<&str>) -> Result<ApiSource> {
    source.map_or_else(
        || Ok(ApiSource::library()),
        |source| {
            ApiSource::try_from(source)
                .map_err(|_| ErrorBadRequest(format!("Invalid source '{source}'")))
        },
    )
}

/// Fetches the `kind` items listed in `ids` (comma separated, ranges for numeric ids) from
/// `source`, in the order listed.
///
/// # Errors
///
/// * If the ids can't be parsed
/// * If the source has no API for the kind, or an item isn't there
/// * If fetching the items fails
pub async fn get_media_items(
    media_apis: &MediaApis,
    kind: MediaKind,
    ids: &str,
    source: &ApiSource,
) -> Result<Vec<MediaItem>> {
    let ids = parse_id_ranges(ids, source).map_err(|e| match e {
        ParseIdsError::ParseId(id) => ErrorBadRequest(format!("Could not parse id '{id}'")),
        ParseIdsError::UnmatchedRange(range) => {
            ErrorBadRequest(format!("Unmatched range '{range}'"))
        }
        ParseIdsError::RangeTooLarge(range) => {
            ErrorBadRequest(format!("Range too large '{range}'"))
        }
    })?;

    match kind {
        MediaKind::Track => {
            let api = media_apis
                .music(source)
                .ok_or_else(|| ErrorBadRequest(format!("Invalid source '{source}'")))?;
            let tracks = api
                .tracks(Some(&ids), None, None, None, None)
                .await
                .map_err(|e| ErrorInternalServerError(format!("Failed to get tracks: {e:?}")))?
                .with_rest_of_items_in_batches()
                .await
                .map_err(|e| ErrorInternalServerError(format!("Failed to get tracks: {e:?}")))?;
            ids.iter()
                .map(|id| {
                    tracks
                        .iter()
                        .find(|track| &track.id == id)
                        .cloned()
                        .map(MediaItem::Track)
                        .ok_or_else(|| ErrorNotFound(format!("Track not found: {id}")))
                })
                .collect()
        }
        MediaKind::Video => {
            let mut items = vec![];
            for id in ids {
                let media = MediaRef::new(kind, id.clone(), source.clone());
                let item = media_apis.item(&media).await.map_err(|e| match e {
                    moosicbox_media_api::Error::ApiNotFound { .. }
                    | moosicbox_media_api::Error::SourceNotFound(_) => {
                        ErrorBadRequest(e.to_string())
                    }
                    _ => ErrorInternalServerError(format!("Failed to get video {id}: {e:?}")),
                })?;
                items.push(item.ok_or_else(|| ErrorNotFound(format!("Video not found: {id}")))?);
            }
            Ok(items)
        }
    }
}

/// The playback quality for a request's `format`, `bitrate`, and `compressionLevel`.
///
/// # Errors
///
/// * If the bitrate or compression level does not apply to the format, or is out of range
fn playback_quality(
    format: AudioFormat,
    bitrate: Option<u32>,
    compression_level: Option<u8>,
) -> Result<PlaybackQuality> {
    let quality = PlaybackQuality::new(format)
        .with_bitrate(bitrate)
        .with_compression_level(compression_level);
    quality
        .validate()
        .map_err(|error| ErrorBadRequest(error.to_string()))?;
    Ok(quality)
}

/// Query parameters for playing an album.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PlayAlbumQuery {
    /// Session ID to play the album on
    pub session_id: u64,
    /// Album ID to play
    pub album_id: String,
    /// Starting track position in the album
    pub position: Option<u16>,
    /// Seek position in seconds within the track
    pub seek: Option<f64>,
    /// Playback volume (0.0 to 1.0)
    pub volume: Option<f64>,
    /// Remote host for playback
    pub host: Option<String>,
    /// Audio format for playback
    pub format: Option<AudioFormat>,
    /// The bitrate to encode `format` at, in kbps (MP3, AAC, and Opus)
    pub bitrate: Option<u32>,
    /// The compression level to encode `format` at (FLAC, 0 to 8)
    pub compression_level: Option<u8>,
    /// The audio quality to fetch the tracks' sources at
    pub quality: Option<AudioQualityTier>,
    /// API source for the album
    pub source: Option<ApiSource>,
    /// Audio zone ID for multi-room audio
    pub audio_zone_id: Option<u64>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        post,
        path = "/play/album",
        description = "Play the given album for the specified host or local player",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("sessionId" = u64, Query, description = "Session ID to play the album on"),
            ("albumId" = String, Query, description = "Album ID to play"),
            ("position" = Option<u16>, Query, description = "Position in the playlist to play from"),
            ("seek" = Option<f64>, Query, description = "Seek position to begin playback from"),
            ("volume" = Option<f64>, Query, description = "Volume level to play at"),
            ("host" = Option<String>, Query, description = "Remote host to fetch track audio from"),
            ("format" = Option<AudioFormat>, Query, description = "Audio format to play the tracks in"),
            ("bitrate" = Option<u32>, Query, description = "The bitrate in kbps to encode the format at (MP3, AAC, and Opus)"),
            ("compressionLevel" = Option<u8>, Query, description = "The compression level to encode the format at (FLAC, 0 to 8)"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to fetch the tracks' sources at"),
            ("source" = Option<ApiSource>, Query, description = "API source to fetch the tracks from"),
            ("audioZoneId" = Option<u64>, Query, description = "Audio zone ID to play from"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[post("/play/album")]
/// Plays an album for the requested playback target.
///
/// # Errors
///
/// * If the requested album ID is invalid
/// * If the source does not map to a configured music API
/// * If a player instance cannot be created for the requested host
/// * If the underlying playback call fails
pub async fn play_album_endpoint(
    query: web::Query<PlayAlbumQuery>,
    profile: ProfileName,
    media_apis: MediaApis,
) -> Result<Json<PlaybackStatus>> {
    let music_apis = media_apis.music_apis();
    let source = query.source.clone().unwrap_or_else(ApiSource::library);
    let album_id = Id::try_from_str(query.album_id.as_str(), &source)
        .map_err(|e| ErrorBadRequest(format!("Invalid album id: {e:?}")))?;

    get_player(query.host.as_deref())
        .await?
        .play_album(
            &**music_apis
                .get(&source)
                .ok_or_else(|| ErrorBadRequest("Invalid source"))?,
            query.session_id,
            profile.into(),
            &album_id,
            query.position,
            query.seek,
            query.volume,
            playback_quality(
                query.format.unwrap_or_default(),
                query.bitrate,
                query.compression_level,
            )?,
            MediaQualityRequest::audio_only(query.quality.unwrap_or_default()),
            query
                .audio_zone_id
                .map(|audio_zone_id| PlaybackTarget::AudioZone { audio_zone_id }),
            Some(DEFAULT_PLAYBACK_RETRY_OPTIONS),
        )
        .await?;

    Ok(Json(PlaybackStatus { success: true }))
}

/// Query parameters for playing media items (tracks or videos).
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PlayMediaQuery {
    /// Session ID to play the items on
    pub session_id: u64,
    /// What the items are (`TRACK` or `VIDEO`)
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// Comma-separated list of the item ids to play (ranges for numeric ids)
    pub ids: String,
    /// Starting position in the list
    pub position: Option<u16>,
    /// Seek position in seconds within the starting item
    pub seek: Option<f64>,
    /// Playback volume (0.0 to 1.0)
    pub volume: Option<f64>,
    /// Remote host for playback
    pub host: Option<String>,
    /// Audio format for playback
    pub format: Option<AudioFormat>,
    /// The bitrate to encode `format` at, in kbps (MP3, AAC, and Opus)
    pub bitrate: Option<u32>,
    /// The compression level to encode `format` at (FLAC, 0 to 8)
    pub compression_level: Option<u8>,
    /// The audio quality to fetch the items' sources at
    pub quality: Option<AudioQualityTier>,
    /// The source the ids belong to (the library when not given)
    pub source: Option<String>,
    /// Audio zone ID for multi-room audio
    pub audio_zone_id: Option<u64>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        post,
        path = "/play/media",
        description = "Play the given media items (tracks or videos, audio only) for the specified host or local player",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("sessionId" = u64, Query, description = "Session ID to play the items on"),
            ("type" = MediaKind, Query, description = "What the items are"),
            ("ids" = String, Query, description = "Comma-separated list of item ids to play"),
            ("position" = Option<u16>, Query, description = "Position in the list of items to play from"),
            ("seek" = Option<f64>, Query, description = "Seek position to begin playback from"),
            ("volume" = Option<f64>, Query, description = "Volume level to play at"),
            ("host" = Option<String>, Query, description = "Remote host to fetch the items' audio from"),
            ("format" = Option<AudioFormat>, Query, description = "Audio format to play the items in"),
            ("bitrate" = Option<u32>, Query, description = "The bitrate in kbps to encode the format at (MP3, AAC, and Opus)"),
            ("compressionLevel" = Option<u8>, Query, description = "The compression level to encode the format at (FLAC, 0 to 8)"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to fetch the items' sources at"),
            ("source" = Option<String>, Query, description = "API source to fetch the items from"),
            ("audioZoneId" = Option<u64>, Query, description = "Audio zone ID to play from"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[post("/play/media")]
/// Plays media items (tracks or videos) for the requested playback target.
///
/// # Errors
///
/// * If the source isn't registered, or has no API for the kind
/// * If one or more ids cannot be parsed or resolved
/// * If a player instance cannot be created for the requested host
/// * If the underlying playback call fails
pub async fn play_media_endpoint(
    query: web::Query<PlayMediaQuery>,
    profile: ProfileName,
    media_apis: MediaApis,
) -> Result<Json<PlaybackStatus>> {
    let source = api_source(query.source.as_deref())?;
    let items = get_media_items(&media_apis, query.kind, &query.ids, &source).await?;

    get_player(query.host.as_deref())
        .await?
        .play_items(
            query.session_id,
            profile.into(),
            items,
            query.position,
            query.seek,
            query.volume,
            playback_quality(
                query.format.unwrap_or_default(),
                query.bitrate,
                query.compression_level,
            )?,
            MediaQualityRequest::audio_only(query.quality.unwrap_or_default()),
            query
                .audio_zone_id
                .map(|audio_zone_id| PlaybackTarget::AudioZone { audio_zone_id }),
            Some(DEFAULT_PLAYBACK_RETRY_OPTIONS),
        )
        .await?;

    Ok(Json(PlaybackStatus { success: true }))
}

/// Query parameters for stopping playback.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct StopTrackQuery {
    /// Remote host to stop playback on
    pub host: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        post,
        path = "/stop",
        description = "Stop the current playback for the specified host",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("host" = Option<String>, Query, description = "Remote host to stop playback from"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[post("/stop")]
/// Stops playback for the requested playback target.
///
/// # Errors
///
/// * If a player instance cannot be created for the requested host
/// * If the underlying stop call fails
pub async fn stop_track_endpoint(
    query: web::Query<StopTrackQuery>,
) -> Result<Json<PlaybackStatus>> {
    get_player(query.host.as_deref())
        .await?
        .stop(Some(DEFAULT_PLAYBACK_RETRY_OPTIONS))
        .await?;

    Ok(Json(PlaybackStatus { success: true }))
}

/// Query parameters for seeking playback position.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SeekTrackQuery {
    /// Seek position in seconds
    pub seek: f64,
    /// Remote host to seek playback on
    pub host: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        post,
        path = "/seek",
        description = "Seek the current playback for the specified host",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("seek" = Option<f64>, Query, description = "Position to seek the playback to"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[post("/seek")]
/// Seeks playback to the requested position.
///
/// # Errors
///
/// * If a player instance cannot be created for the requested host
/// * If the underlying seek call fails
pub async fn seek_track_endpoint(
    query: web::Query<SeekTrackQuery>,
) -> Result<Json<PlaybackStatus>> {
    get_player(query.host.as_deref())
        .await?
        .seek(query.seek, Some(DEFAULT_PLAYBACK_RETRY_OPTIONS))
        .await?;

    Ok(Json(PlaybackStatus { success: true }))
}

/// Query parameters for updating playback state.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePlaybackQuery {
    /// Start playback
    pub play: Option<bool>,
    /// Stop playback
    pub stop: Option<bool>,
    /// Set playing state
    pub playing: Option<bool>,
    /// Track position in playlist
    pub position: Option<u16>,
    /// Seek position in seconds
    pub seek: Option<f64>,
    /// Playback volume (0.0 to 1.0)
    pub volume: Option<f64>,
    /// Remote host for playback
    pub host: Option<String>,
    /// What the items in `ids` are (`TRACK` or `VIDEO`; tracks when not given)
    #[serde(rename = "type")]
    pub kind: Option<MediaKind>,
    /// Comma-separated list of the queue's item ids
    pub ids: Option<String>,
    /// The audio quality to fetch the items' sources at
    pub quality: Option<AudioQualityTier>,
    /// Audio format for playback
    pub format: Option<AudioFormat>,
    /// The bitrate to encode `format` at, in kbps (MP3, AAC, and Opus)
    pub bitrate: Option<u32>,
    /// The compression level to encode `format` at (FLAC, 0 to 8)
    pub compression_level: Option<u8>,
    /// Session ID for playback
    pub session_id: Option<u64>,
    /// Audio zone ID for multi-room audio
    pub audio_zone_id: Option<u64>,
    /// The source `ids` belong to (the library when not given)
    pub source: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        post,
        path = "/update-playback",
        description = "Update a playback for the player",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("play" = Option<bool>, Query, description = "Trigger playback to begin on this update"),
            ("stop" = Option<bool>, Query, description = "Trigger playback to stop on this update"),
            ("playing" = Option<bool>, Query, description = "Update the 'playing' status on the playback"),
            ("position" = Option<u16>, Query, description = "Update the 'position' status on the playback"),
            ("seek" = Option<f64>, Query, description = "Update the 'seek' status on the playback"),
            ("volume" = Option<f64>, Query, description = "Update the 'volume' status on the playback"),
            ("host" = Option<String>, Query, description = "Remote host to fetch track audio from"),
            ("type" = Option<MediaKind>, Query, description = "What the items in ids are"),
            ("ids" = Option<String>, Query, description = "Comma-separated list of item ids to update the playback's queue with"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to fetch the items' sources at"),
            ("format" = Option<AudioFormat>, Query, description = "Update the 'format' status on the playback"),
            ("bitrate" = Option<u32>, Query, description = "The bitrate in kbps to encode the format at (MP3, AAC, and Opus)"),
            ("compressionLevel" = Option<u8>, Query, description = "The compression level to encode the format at (FLAC, 0 to 8)"),
            ("sessionId" = Option<u64>, Query, description = "Session ID to update the playback for"),
            ("audioZoneId" = Option<u64>, Query, description = "Audio zone ID to update the playback for"),
            ("source" = Option<String>, Query, description = "The source the ids belong to"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = PlaybackStatus,
            )
        )
    )
)]
#[post("/update-playback")]
/// Updates playback state for the requested playback target.
///
/// # Errors
///
/// * If the source isn't registered, or has no API for the kind
/// * If one or more provided ids cannot be parsed or resolved
/// * If a player instance cannot be created for the requested host
/// * If the underlying playback update call fails
pub async fn update_playback_endpoint(
    query: web::Query<UpdatePlaybackQuery>,
    profile: ProfileName,
    media_apis: MediaApis,
) -> Result<Json<PlaybackStatus>> {
    let items = if let Some(ids) = &query.ids {
        let source = api_source(query.source.as_deref())?;
        Some(get_media_items(&media_apis, query.kind.unwrap_or_default(), ids, &source).await?)
    } else {
        None
    };

    get_player(query.host.as_deref())
        .await?
        .update_playback(
            true,
            query.play,
            query.stop,
            query.playing,
            query.position,
            query.seek,
            query.volume,
            items,
            query
                .format
                .map(|format| playback_quality(format, query.bitrate, query.compression_level))
                .transpose()?,
            query.quality.map(MediaQualityRequest::audio_only),
            query.session_id,
            Some(profile.into()),
            query
                .audio_zone_id
                .map(|audio_zone_id| PlaybackTarget::AudioZone { audio_zone_id }),
            true,
            Some(DEFAULT_PLAYBACK_RETRY_OPTIONS),
        )
        .await?;

    Ok(Json(PlaybackStatus { success: true }))
}

/// Query parameters for skipping to the next track.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct NextTrackQuery {
    /// Seek position in seconds for the next track
    pub seek: Option<f64>,
    /// Remote host for playback
    pub host: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        post,
        path = "/next-track",
        description = "Skip to the next track for the playback for the specified host",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("seek" = Option<f64>, Query, description = "Position to seek the next track on the playback to"),
            ("host" = Option<String>, Query, description = "Remote host to skip to the next track on the playback for"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[post("/next-track")]
/// Advances playback to the next track.
///
/// # Errors
///
/// * If a player instance cannot be created for the requested host
/// * If there is no active playback or the playlist is already at the end
/// * If the underlying next-track call fails
pub async fn next_track_endpoint(
    query: web::Query<NextTrackQuery>,
) -> Result<Json<PlaybackStatus>> {
    get_player(query.host.as_deref())
        .await?
        .next_track(query.seek, Some(DEFAULT_PLAYBACK_RETRY_OPTIONS))
        .await?;

    Ok(Json(PlaybackStatus { success: true }))
}

/// Query parameters for pausing playback.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PauseQuery {
    /// Remote host to pause playback on
    pub host: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        post,
        path = "/pause",
        description = "Pause the playback for the specified host",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("host" = Option<String>, Query, description = "Remote host to pause the playback for"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[post("/pause")]
/// Pauses playback for the requested playback target.
///
/// # Errors
///
/// * If a player instance cannot be created for the requested host
/// * If the underlying pause call fails
pub async fn pause_playback_endpoint(
    query: web::Query<PauseQuery>,
) -> Result<Json<PlaybackStatus>> {
    get_player(query.host.as_deref())
        .await?
        .pause(Some(DEFAULT_PLAYBACK_RETRY_OPTIONS))
        .await?;

    Ok(Json(PlaybackStatus { success: true }))
}

/// Query parameters for resuming playback.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ResumeQuery {
    /// Remote host to resume playback on
    pub host: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        post,
        path = "/resume",
        description = "Resume the playback for the specified host",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("host" = Option<String>, Query, description = "Remote host to resume the playback for"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[post("/resume")]
/// Resumes playback for the requested playback target.
///
/// # Errors
///
/// * If a player instance cannot be created for the requested host
/// * If the underlying resume call fails
pub async fn resume_playback_endpoint(
    query: web::Query<ResumeQuery>,
) -> Result<Json<PlaybackStatus>> {
    get_player(query.host.as_deref())
        .await?
        .resume(Some(DEFAULT_PLAYBACK_RETRY_OPTIONS))
        .await?;

    Ok(Json(PlaybackStatus { success: true }))
}

/// Query parameters for skipping to the previous track.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PreviousTrackQuery {
    /// Seek position in seconds for the previous track
    pub seek: Option<f64>,
    /// Remote host for playback
    pub host: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        post,
        path = "/previous-track",
        description = "Skip to the previous track for the playback for the specified host",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("seek" = Option<f64>, Query, description = "Position to seek the previous track on the playback to"),
            ("host" = Option<String>, Query, description = "Remote host to skip to the previous track on the playback for"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[post("/previous-track")]
/// Moves playback to the previous track.
///
/// # Errors
///
/// * If a player instance cannot be created for the requested host
/// * If there is no active playback or the playlist is already at the beginning
/// * If the underlying previous-track call fails
pub async fn previous_track_endpoint(
    query: web::Query<PreviousTrackQuery>,
) -> Result<Json<PlaybackStatus>> {
    get_player(query.host.as_deref())
        .await?
        .previous_track(query.seek, Some(DEFAULT_PLAYBACK_RETRY_OPTIONS))
        .await?;

    Ok(Json(PlaybackStatus { success: true }))
}

/// Query parameters for getting player status.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PlayerStatusQuery {
    /// Remote host to get status from
    pub host: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Player"],
        get,
        path = "/status",
        description = "Get the playback status for the specified host",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("host" = Option<String>, Query, description = "Remote host to get playback status for"),
        ),
        responses(
            (
                status = 200,
                description = "Status for the playback",
                body = ApiPlaybackStatus,
            )
        )
    )
)]
#[get("/status")]
/// Returns current playback status for the requested playback target.
///
/// # Errors
///
/// * If a player instance cannot be created for the requested host
/// * If the underlying player status lookup fails
pub async fn player_status_endpoint(
    query: web::Query<PlayerStatusQuery>,
) -> Result<Json<ApiPlaybackStatus>> {
    Ok(Json(
        get_player(query.host.as_deref())
            .await?
            .player
            .player_status()?,
    ))
}

#[get("/signal-path")]
/// Returns the live tip-to-tail audio signal path for the requested playback target.
///
/// # Errors
///
/// * If a player instance cannot be created for the requested host
pub async fn signal_path_endpoint(
    query: web::Query<PlayerStatusQuery>,
) -> Result<Json<moosicbox_audio_pipeline::models::SignalPath>> {
    let target = query
        .host
        .as_deref()
        .map_or_else(|| "MoosicBox Server".to_string(), ToString::to_string);
    Ok(Json(
        get_player(query.host.as_deref())
            .await?
            .player
            .signal_path(&target),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_player_error_to_actix_error_track_not_found() {
        let error = PlayerError::TrackNotFound(42.into());
        let actix_error: actix_web::Error = error.into();

        // Should be a 404 Not Found error
        assert_eq!(actix_error.as_response_error().status_code(), 404);
        assert!(actix_error.to_string().contains("Track not found"));
        assert!(actix_error.to_string().contains("42"));
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_track_not_local() {
        let error = PlayerError::TrackNotLocal(123.into());
        let actix_error: actix_web::Error = error.into();

        // Should be a 400 Bad Request error
        assert_eq!(actix_error.as_response_error().status_code(), 400);
        assert!(actix_error.to_string().contains("not stored locally"));
        assert!(actix_error.to_string().contains("123"));
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_track_fetch_failed() {
        let error = PlayerError::TrackFetchFailed("remote-track-456".to_string());
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
        assert!(actix_error.to_string().contains("Failed to fetch track"));
        assert!(actix_error.to_string().contains("remote-track-456"));
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_album_fetch_failed() {
        let error = PlayerError::AlbumFetchFailed(789.into());
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
        assert!(actix_error.to_string().contains("Failed to fetch album"));
        assert!(actix_error.to_string().contains("789"));
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_no_players_playing() {
        let error = PlayerError::NoPlayersPlaying;
        let actix_error: actix_web::Error = error.into();

        // Should be a 400 Bad Request error
        assert_eq!(actix_error.as_response_error().status_code(), 400);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_position_out_of_bounds() {
        let error = PlayerError::PositionOutOfBounds(99);
        let actix_error: actix_web::Error = error.into();

        // Should be a 400 Bad Request error
        assert_eq!(actix_error.as_response_error().status_code(), 400);
        assert!(actix_error.to_string().contains("Position out of bounds"));
        assert!(actix_error.to_string().contains("99"));
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_playback_not_playing() {
        let error = PlayerError::PlaybackNotPlaying(12345);
        let actix_error: actix_web::Error = error.into();

        // Should be a 400 Bad Request error
        assert_eq!(actix_error.as_response_error().status_code(), 400);
        assert!(actix_error.to_string().contains("Playback not playing"));
        assert!(actix_error.to_string().contains("12345"));
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_playback_already_playing() {
        let error = PlayerError::PlaybackAlreadyPlaying(67890);
        let actix_error: actix_web::Error = error.into();

        // Should be a 400 Bad Request error
        assert_eq!(actix_error.as_response_error().status_code(), 400);
        assert!(actix_error.to_string().contains("Playback already playing"));
        assert!(actix_error.to_string().contains("67890"));
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_invalid_playback_type() {
        let error = PlayerError::InvalidPlaybackType;
        let actix_error: actix_web::Error = error.into();

        // Should be a 400 Bad Request error
        assert_eq!(actix_error.as_response_error().status_code(), 400);
        assert!(actix_error.to_string().contains("Invalid Playback Type"));
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_unsupported_format() {
        let error = PlayerError::UnsupportedFormat(moosicbox_music_models::AudioFormat::Source);
        let actix_error: actix_web::Error = error.into();

        // Should be a 400 Bad Request error
        assert_eq!(actix_error.as_response_error().status_code(), 400);
        assert!(actix_error.to_string().contains("Unsupported format"));
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_io_error() {
        let io_error = std::io::Error::new(std::io::ErrorKind::NotFound, "file not found");
        let error = PlayerError::IO(io_error);
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_invalid_session() {
        let error = PlayerError::InvalidSession {
            session_id: 999,
            message: "test message".to_string(),
        };
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_seek_error() {
        let error = PlayerError::Seek("seek position invalid".to_string());
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_missing_session_id() {
        let error = PlayerError::MissingSessionId;
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_missing_profile() {
        let error = PlayerError::MissingProfile;
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_invalid_state() {
        let error = PlayerError::InvalidState;
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_invalid_source() {
        let error = PlayerError::InvalidSource;
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_cancelled() {
        let error = PlayerError::Cancelled;
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_retry_requested() {
        let error = PlayerError::RetryRequested;
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    #[test_log::test]
    fn test_player_error_to_actix_error_no_audio_outputs() {
        let error = PlayerError::NoAudioOutputs;
        let actix_error: actix_web::Error = error.into();

        // Should be a 500 Internal Server Error
        assert_eq!(actix_error.as_response_error().status_code(), 500);
    }

    mod media_items {
        use moosicbox_media_api::test_utils::{FakeMusicApi, FakeVideoApi};
        use moosicbox_media_models::Playable as _;
        use moosicbox_music_models::Track;
        use moosicbox_video_models::Video;

        use super::*;

        fn tube() -> ApiSource {
            ApiSource::register("PlayerApiTube", "Player Api Tube")
        }

        fn track(id: u64) -> Track {
            Track {
                id: id.into(),
                title: format!("Track {id}"),
                api_source: ApiSource::library(),
                ..Track::default()
            }
        }

        fn video(id: &str) -> Video {
            Video {
                id: id.into(),
                title: format!("Video {id}"),
                api_source: tube(),
                ..Video::default()
            }
        }

        fn apis() -> MediaApis {
            MediaApis::from_apis(
                [FakeMusicApi::new(ApiSource::library())
                    .with_tracks(vec![track(1), track(2), track(3)])
                    .boxed()],
                [FakeVideoApi::new(tube())
                    .with_videos(vec![video("a"), video("b")])
                    .boxed()],
            )
        }

        fn refs(items: &[MediaItem]) -> Vec<MediaRef> {
            items.iter().map(MediaItem::media_ref).collect()
        }

        fn status(error: &actix_web::Error) -> u16 {
            error.as_response_error().status_code().as_u16()
        }

        #[test_log::test(switchy_async::test)]
        async fn tracks_are_fetched_in_the_order_listed() {
            let library = ApiSource::library();
            let items = get_media_items(&apis(), MediaKind::Track, "3,1-2", &library)
                .await
                .unwrap();
            assert_eq!(
                refs(&items),
                vec![
                    MediaRef::track(3, library.clone()),
                    MediaRef::track(1, library.clone()),
                    MediaRef::track(2, library),
                ]
            );
        }

        #[test_log::test(switchy_async::test)]
        async fn videos_are_fetched_from_their_source_in_the_order_listed() {
            let items = get_media_items(&apis(), MediaKind::Video, "b,a", &tube())
                .await
                .unwrap();
            assert_eq!(
                refs(&items),
                vec![MediaRef::video("b", tube()), MediaRef::video("a", tube())]
            );
        }

        #[test_log::test(switchy_async::test)]
        async fn an_item_the_source_does_not_have_is_not_found() {
            let library = ApiSource::library();
            let error = get_media_items(&apis(), MediaKind::Track, "1,9", &library)
                .await
                .unwrap_err();
            assert_eq!(status(&error), 404, "{error}");

            let error = get_media_items(&apis(), MediaKind::Video, "a,zz", &tube())
                .await
                .unwrap_err();
            assert_eq!(status(&error), 404, "{error}");
        }

        #[test_log::test(switchy_async::test)]
        async fn what_cant_be_asked_is_a_bad_request() {
            let library = ApiSource::library();
            // The library's ids are numbers
            let error = get_media_items(&apis(), MediaKind::Track, "abc", &library)
                .await
                .unwrap_err();
            assert_eq!(status(&error), 400, "{error}");
            // An unmatched range
            let error = get_media_items(&apis(), MediaKind::Track, "1-", &library)
                .await
                .unwrap_err();
            assert_eq!(status(&error), 400, "{error}");
            // The video source has no music API, and the library no video API
            let error = get_media_items(&apis(), MediaKind::Track, "a", &tube())
                .await
                .unwrap_err();
            assert_eq!(status(&error), 400, "{error}");
            let error = get_media_items(&apis(), MediaKind::Video, "1", &library)
                .await
                .unwrap_err();
            assert_eq!(status(&error), 400, "{error}");
        }

        #[test_log::test]
        fn a_source_is_parsed_from_its_name() {
            assert_eq!(api_source(None).unwrap(), ApiSource::library());
            assert_eq!(api_source(Some(tube().as_ref())).unwrap(), tube());
            let error = api_source(Some("NoSuchPlayerSource")).unwrap_err();
            assert_eq!(status(&error), 400, "{error}");
        }
    }
}
