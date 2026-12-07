//! HTTP API endpoints for file services using Actix-web.
//!
//! Provides REST endpoints for streaming audio tracks, fetching cover images (albums and artists),
//! retrieving track metadata, and accessing visualization data. All endpoints support both HEAD and
//! GET requests where applicable, with byte range support for audio streaming.

#![allow(clippy::needless_for_each)]

use std::{str::FromStr, time::Duration};

use actix_web::{
    HttpRequest, HttpResponse, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorInternalServerError, ErrorNotFound},
    route,
    web::{self, Json},
};
use bytes::{Bytes, BytesMut};
use futures::{StreamExt, TryStreamExt as _};
use moosicbox_media_api::MediaApis;
use moosicbox_music_api::{
    SourceToMusicApi as _,
    models::{AudioQualityTier, ImageCoverSize, MediaStreamSource},
};
use moosicbox_music_models::{
    ApiSource, AudioFormat,
    id::{Id, IdType, ParseIdsError, parse_id_ranges, parse_integer_ranges_to_ids},
};
use moosicbox_parsing_utils::integer_range::ParseIntegersError;
use serde::Deserialize;
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio_util::codec::{BytesCodec, FramedRead};

use crate::files::{
    album::{AlbumCoverError, get_album_cover},
    artist::{ArtistCoverError, get_artist_cover},
    track::{
        GetSilenceBytesError, GetTrackBytesError, TrackInfo, TrackInfoError, TrackSourceError,
        get_or_init_track_visualization, get_silence_bytes, get_track_id_source, get_track_info,
        get_tracks_info, stream_track_visualization,
    },
};

/// Binds all file service endpoints to the provided Actix web scope.
///
/// This includes endpoints for tracks, artist covers, album covers, and visualizations.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    let scope = scope
        .service(get_silence_endpoint)
        .service(track_endpoint)
        .service(track_visualization_stream_endpoint)
        .service(track_visualization_endpoint)
        .service(track_info_endpoint)
        .service(tracks_info_endpoint)
        .service(track_urls_endpoint);
    #[cfg(feature = "encoder-aac")]
    let scope = scope
        .service(segmented::hls_master_playlist_endpoint)
        .service(segmented::hls_media_playlist_endpoint)
        .service(segmented::dash_manifest_endpoint)
        .service(segmented::init_segment_endpoint)
        .service(segmented::media_segment_endpoint);
    scope
        .service(artist_source_artwork_endpoint)
        .service(artist_cover_endpoint)
        .service(album_source_artwork_endpoint)
        .service(album_artwork_endpoint)
}

/// Segmented streaming endpoints: tracks as HLS and MPEG-DASH.
#[cfg(feature = "encoder-aac")]
pub mod segmented;

/// `OpenAPI` documentation container for file service endpoints.
///
/// This struct provides `OpenAPI` schema definitions for all file service endpoints including
/// track streaming, album covers, artist covers, and audio visualization data.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Files")),
    modifiers(&SegmentedStreamingPaths),
    paths(
        track_visualization_endpoint,
        track_visualization_stream_endpoint,
        get_silence_endpoint,
        track_endpoint,
        track_info_endpoint,
        tracks_info_endpoint,
        artist_cover_endpoint,
        artist_source_artwork_endpoint,
        album_artwork_endpoint,
        album_source_artwork_endpoint,
    ),
    components(schemas(
        GetTrackVisualizationQuery,
        GetTrackVisualizationStreamQuery,
        crate::files::track::VisualizationUpdate,
        GetTrackQuery,
        GetTrackInfoQuery,
        GetTracksInfoQuery,
        ArtistCoverQuery,
        AlbumCoverQuery,
        TrackInfo,
        AudioFormat,
        ApiSource,
    ))
)]
pub struct Api;

/// Adds the segmented streaming endpoints to [`Api`] when they are built.
#[cfg(feature = "openapi")]
struct SegmentedStreamingPaths;

#[cfg(feature = "openapi")]
impl utoipa::Modify for SegmentedStreamingPaths {
    #[allow(unused_variables)]
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        #[cfg(feature = "encoder-aac")]
        openapi.merge(<segmented::Api as utoipa::OpenApi>::openapi());
    }
}

impl From<TrackSourceError> for actix_web::Error {
    fn from(e: TrackSourceError) -> Self {
        match e {
            TrackSourceError::NotFound(_) => ErrorNotFound(e.to_string()),
            TrackSourceError::InvalidSource => ErrorBadRequest(e.to_string()),
            TrackSourceError::MusicApi(_) => ErrorInternalServerError(e.to_string()),
        }
    }
}

impl From<TrackInfoError> for actix_web::Error {
    fn from(e: TrackInfoError) -> Self {
        ErrorInternalServerError(e.to_string())
    }
}

/// Query parameters for retrieving track visualization data.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetTrackVisualizationQuery {
    /// Track ID to visualize
    pub track_id: u64,
    /// Maximum number of visualization data points to return
    pub max: Option<u16>,
    /// API source for the track
    pub source: Option<ApiSource>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/track/visualization",
        description = "Get the track visualization data points",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query,
                description = "The track ID"),
            ("max" = Option<u16>, Query,
                description = "The maximum number of visualization data points to return"),
            ("source" = Option<ApiSource>, Query,
                description = "The track API source"),
        ),
        responses(
            (
                status = 200,
                description = "Track audio bytes",
                body = Vec<u8>,
            )
        )
    )
)]
#[route("/track/visualization", method = "GET")]
/// Returns waveform visualization data for a track.
///
/// # Errors
///
/// * If `trackId` or `source` cannot be resolved to a valid track source
/// * If visualization generation fails while reading or decoding track audio
pub async fn track_visualization_endpoint(
    query: web::Query<GetTrackVisualizationQuery>,
    media_apis: MediaApis,
) -> Result<Json<Vec<u8>>> {
    let music_apis = media_apis.music_apis();
    let source = get_track_id_source(
        music_apis,
        &query.track_id.into(),
        query.source.clone().unwrap_or_else(ApiSource::library),
        Some(AudioQualityTier::Low.into()),
    )
    .await?;

    Ok(Json(
        get_or_init_track_visualization(&source, query.max.unwrap_or(333)).await?,
    ))
}

/// Query parameters for streaming track visualization data.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetTrackVisualizationStreamQuery {
    /// Track ID to visualize
    pub track_id: u64,
    /// Maximum number of visualization data points to return
    pub max: Option<u16>,
    /// API source for the track
    pub source: Option<ApiSource>,
    /// The track's length in seconds, used for the partial updates when the track's
    /// container doesn't state its length
    pub duration: Option<f64>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/track/visualization/stream",
        description = "Stream the track visualization data points while the track decodes, \
            as newline-delimited JSON. Each line holds every point so far, how much of the \
            track they cover, and whether they are the whole visualization (the last line).",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query,
                description = "The track ID"),
            ("max" = Option<u16>, Query,
                description = "The maximum number of visualization data points to return"),
            ("source" = Option<ApiSource>, Query,
                description = "The track API source"),
            ("duration" = Option<f64>, Query,
                description = "The track's length in seconds, for tracks whose container \
                    doesn't state it"),
        ),
        responses(
            (
                status = 200,
                description = "Visualization updates, one JSON object per line",
                content_type = "application/x-ndjson",
                body = crate::files::track::VisualizationUpdate,
            )
        )
    )
)]
#[route("/track/visualization/stream", method = "GET")]
/// Streams waveform visualization data for a track while it decodes.
///
/// The response is newline-delimited JSON, one
/// [`VisualizationUpdate`](crate::files::track::VisualizationUpdate) per line. A decode
/// that fails partway ends the response early, without a `done` update.
///
/// # Errors
///
/// * If `trackId` or `source` cannot be resolved to a valid track source
/// * If the track cannot be opened for decoding
pub async fn track_visualization_stream_endpoint(
    query: web::Query<GetTrackVisualizationStreamQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let music_apis = media_apis.music_apis();
    let source = get_track_id_source(
        music_apis,
        &query.track_id.into(),
        query.source.clone().unwrap_or_else(ApiSource::library),
        Some(AudioQualityTier::Low.into()),
    )
    .await?;

    let duration = query
        .duration
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok());
    let updates = stream_track_visualization(&source, query.max.unwrap_or(333), duration)?;
    let lines = updates.map(|update| {
        let update = update.map_err(|e| {
            log::error!("Failed to stream track visualization: {e:?}");
            std::io::Error::other(e)
        })?;
        let mut line = serde_json::to_vec(&update).map_err(std::io::Error::other)?;
        line.push(b'\n');
        Ok::<_, std::io::Error>(Bytes::from(line))
    });

    Ok(HttpResponse::Ok()
        .content_type("application/x-ndjson")
        // Compressing would hold the lines back until the compressor's buffer fills
        .insert_header(actix_web::http::header::ContentEncoding::Identity)
        .insert_header(actix_web::http::header::CacheControl(vec![
            actix_web::http::header::CacheDirective::NoCache,
        ]))
        .streaming(lines))
}

impl From<GetSilenceBytesError> for actix_web::Error {
    fn from(err: GetSilenceBytesError) -> Self {
        match err {
            GetSilenceBytesError::Pipeline(_) => ErrorInternalServerError(err),
            GetSilenceBytesError::InvalidSource | GetSilenceBytesError::DurationTooLarge => {
                ErrorBadRequest(err)
            }
        }
    }
}

/// Query parameters for generating silent audio.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetSilenceQuery {
    /// Duration in seconds of silent audio to generate
    pub duration: Option<u64>,
    /// Audio format for the generated silence
    pub format: Option<AudioFormat>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/silence",
        description = "Get silent audio for the specified duration",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("duration" = Option<u64>, Query, description = "Duration in seconds to return silent audio for"),
            ("format" = Option<AudioFormat>, Query, description = "The audio format to return"),
        ),
        responses(
            (
                status = 200,
                description = "Silence audio bytes",
            )
        )
    )
)]
#[route("/silence", method = "GET", method = "HEAD")]
#[allow(clippy::future_not_send)]
/// Returns generated silent audio bytes.
///
/// # Errors
///
/// * If silence generation fails for the selected output format
///
/// # Panics
///
/// * If no concrete audio format can be mapped to a content-type
pub async fn get_silence_endpoint(query: web::Query<GetSilenceQuery>) -> Result<HttpResponse> {
    #[cfg(feature = "format-aac")]
    let default = AudioFormat::Aac;
    #[cfg(not(feature = "format-aac"))]
    let default = AudioFormat::Source;
    let format = query.format.unwrap_or(default);
    let content_type = crate::files::track_stream::output_format(format)
        .ok_or_else(|| ErrorBadRequest(format!("Cannot encode silence as {format:?}")))?
        .mime_type();

    let bytes = get_silence_bytes(format, query.duration.unwrap_or(5))?;
    let mut response = HttpResponse::Ok();
    response.insert_header((actix_web::http::header::CONTENT_ENCODING, "identity"));
    response.insert_header((actix_web::http::header::CONTENT_TYPE, content_type));
    response.insert_header((actix_web::http::header::CONTENT_DISPOSITION, "inline"));
    // An encode failure ends the body with its error (K19).
    Ok(response.streaming(crate::track_http::body(bytes)))
}

fn range_not_satisfiable(
    err: impl std::fmt::Debug + std::fmt::Display + 'static,
) -> actix_web::Error {
    actix_web::error::InternalError::new(err, actix_web::http::StatusCode::RANGE_NOT_SATISFIABLE)
        .into()
}

impl From<GetTrackBytesError> for actix_web::Error {
    fn from(err: GetTrackBytesError) -> Self {
        match err {
            GetTrackBytesError::IO(_)
            | GetTrackBytesError::Http(_)
            | GetTrackBytesError::Acquire(_)
            | GetTrackBytesError::Join(_)
            | GetTrackBytesError::ParseInt(_)
            | GetTrackBytesError::Recv(_)
            | GetTrackBytesError::MusicApi(_)
            | GetTrackBytesError::TrackInfo(_) => ErrorInternalServerError(err),
            GetTrackBytesError::NotFound => ErrorNotFound(err),
            GetTrackBytesError::UnsupportedFormat => ErrorBadRequest(err),
            GetTrackBytesError::RangeNotSatisfiable(_) => range_not_satisfiable(err),
            GetTrackBytesError::Pipeline(ref error) => match error.kind {
                moosicbox_audio_pipeline::ErrorKind::Unsupported => ErrorBadRequest(err),
                // A start position past the end of the track.
                moosicbox_audio_pipeline::ErrorKind::Seek => range_not_satisfiable(err),
                _ => ErrorInternalServerError(err),
            },
        }
    }
}

/// Query parameters for streaming track audio.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetTrackQuery {
    /// Track ID to stream
    pub track_id: u64,
    /// Audio format to return
    pub format: Option<AudioFormat>,
    /// The bitrate to encode `format` at, in kbps (MP3, AAC, and Opus)
    pub bitrate: Option<u32>,
    /// The compression level to encode `format` at (FLAC, 0 to 8)
    pub compression_level: Option<u8>,
    /// Audio quality level
    pub quality: Option<AudioQualityTier>,
    /// API source for the track
    pub source: Option<ApiSource>,
    /// Start this many seconds into the track (a transcode that starts there)
    pub seek: Option<f64>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/track",
        description = "Get the track file stream audio bytes with a chunked encoding",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query, description = "The track ID"),
            ("format" = Option<AudioFormat>, Query, description = "The track format to return"),
            ("bitrate" = Option<u32>, Query, description = "The bitrate in kbps to encode the format at (MP3, AAC, and Opus)"),
            ("compressionLevel" = Option<u8>, Query, description = "The compression level to encode the format at (FLAC, 0 to 8)"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The quality to return"),
            ("source" = Option<ApiSource>, Query, description = "The track API source"),
            ("seek" = Option<f64>, Query, description = "Start this many seconds into the track"),
        ),
        responses(
            (
                status = 200,
                description = "Track audio bytes",
            )
        )
    )
)]
#[route("/track", method = "GET", method = "HEAD")]
#[allow(clippy::future_not_send, clippy::too_many_lines)]
/// Streams track audio with optional byte-range support.
///
/// # Errors
///
/// * If the `source` query parameter is invalid
/// * If the HTTP `Range` header is malformed or contains out-of-bounds values
/// * If the track cannot be found for the resolved source
/// * If reading or fetching track bytes fails
///
/// # Panics
///
/// * If a fallback content-type cannot be resolved for a remote source
pub async fn track_endpoint(
    req: HttpRequest,
    query: web::Query<GetTrackQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let music_apis = media_apis.music_apis();
    log::debug!("{} /track {query:?}", req.method());
    let headers = req.headers().clone();
    let header = move |name: &str| {
        // Byte ranges are honoured only with the track-range feature.
        if !cfg!(feature = "track-range") && name.eq_ignore_ascii_case("range") {
            return None;
        }
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(ToString::to_string)
    };
    let request = crate::track_http::TrackRequest {
        track_id: query.track_id,
        source: query.source.clone().unwrap_or_else(ApiSource::library),
        quality: query.quality.map(Into::into),
        format: query.format,
        bitrate: query.bitrate,
        compression_level: query.compression_level,
        seek: query.seek,
        header: &header,
    };
    let response = crate::track_http::serve_track_request(music_apis, request)
        .await
        .map_err(|error| {
            let status = actix_web::http::StatusCode::from_u16(error.status())
                .unwrap_or(actix_web::http::StatusCode::INTERNAL_SERVER_ERROR);
            actix_web::Error::from(actix_web::error::InternalError::new(error, status))
        })?;
    Ok(into_http_response(response))
}

/// The response for `source` in `format`; see [`crate::track_http::serve_track`].
///
/// # Errors
///
/// * If the source cannot be read or transcoded, or `seek` is past its end
pub async fn track_response(
    source: &MediaStreamSource,
    format: impl Into<moosicbox_music_models::PlaybackQuality>,
    seek: Option<Duration>,
    range: Option<crate::range::ByteRange>,
    size: Option<u64>,
) -> Result<HttpResponse> {
    Ok(into_http_response(
        crate::track_http::serve_track(source, format, seek, range, size).await?,
    ))
}

/// Sends a track response over actix.
fn into_http_response(response: crate::track_http::TrackHttp) -> HttpResponse {
    let mut builder = HttpResponse::build(
        actix_web::http::StatusCode::from_u16(response.status)
            .unwrap_or(actix_web::http::StatusCode::INTERNAL_SERVER_ERROR),
    );
    for (name, value) in response.headers {
        builder.insert_header((name, value));
    }
    match response.length {
        Some(length) => builder.body(actix_web::body::SizedStream::new(length, response.body)),
        None => builder.streaming(response.body),
    }
}

/// Query parameters for retrieving track metadata.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetTrackInfoQuery {
    /// Track ID to query
    pub track_id: Id,
    /// API source for the track
    pub source: Option<ApiSource>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/track/info",
        description = "Get the track's metadata",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = Id, Query, description = "The track ID"),
            ("source" = Option<ApiSource>, Query, description = "The track API source"),
        ),
        responses(
            (
                status = 200,
                description = "Track info",
                body = TrackInfo,
            )
        )
    )
)]
#[route("/track/info", method = "GET")]
#[allow(clippy::future_not_send)]
/// Returns metadata for a single track.
///
/// # Errors
///
/// * If the `source` query parameter is invalid
/// * If the track cannot be found
/// * If metadata retrieval fails for the backing music API
pub async fn track_info_endpoint(
    query: web::Query<GetTrackInfoQuery>,
    media_apis: MediaApis,
) -> Result<Json<TrackInfo>> {
    let music_apis = media_apis.music_apis();
    Ok(Json(
        get_track_info(
            &**music_apis
                .get(&query.source.clone().unwrap_or_else(ApiSource::library))
                .ok_or_else(|| ErrorBadRequest("Invalid source"))?,
            &query.track_id,
        )
        .await?,
    ))
}

/// Query parameters for retrieving multiple tracks' metadata.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetTracksInfoQuery {
    /// Comma-separated list of track IDs or ranges (e.g., "1,2,3-5")
    pub track_ids: String,
    /// API source for the tracks
    pub source: Option<ApiSource>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/tracks/info",
        description = "Get the track's info",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackIds" = String, Query, description = "The comma-separated list of track IDs"),
            ("source" = Option<ApiSource>, Query, description = "The tracks' API source"),
        ),
        responses(
            (
                status = 200,
                description = "Tracks info",
                body = Vec<TrackInfo>,
            )
        )
    )
)]
#[route("/tracks/info", method = "GET")]
#[allow(clippy::future_not_send)]
/// Returns metadata for multiple tracks.
///
/// # Errors
///
/// * If `trackIds` contains invalid IDs or malformed ranges
/// * If the `source` query parameter is invalid
/// * If metadata retrieval fails for the backing music API
pub async fn tracks_info_endpoint(
    query: web::Query<GetTracksInfoQuery>,
    media_apis: MediaApis,
) -> Result<Json<Vec<TrackInfo>>> {
    let music_apis = media_apis.music_apis();
    let ids = parse_integer_ranges_to_ids(&query.track_ids).map_err(|e| match e {
        ParseIntegersError::ParseId(id) => {
            ErrorBadRequest(format!("Could not parse trackId '{id}'"))
        }
        ParseIntegersError::UnmatchedRange(range) => {
            ErrorBadRequest(format!("Unmatched range '{range}'"))
        }
        ParseIntegersError::RangeTooLarge(range) => {
            ErrorBadRequest(format!("Range too large '{range}'"))
        }
    })?;

    Ok(Json(
        get_tracks_info(
            &**music_apis
                .get(&query.source.clone().unwrap_or_else(ApiSource::library))
                .ok_or_else(|| ErrorBadRequest("Invalid source"))?,
            &ids,
        )
        .await?,
    ))
}

/// Query parameters for retrieving track streaming URLs.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetTrackUrlQuery {
    /// Single track ID to get URL for
    pub track_id: Option<String>,
    /// Comma-separated list of track IDs or ranges (e.g., "1,2,3-5")
    pub track_ids: Option<String>,
    /// API source for the tracks
    pub source: Option<ApiSource>,
    /// Audio quality level for the URL
    pub quality: AudioQualityTier,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/tracks/url",
        description = "Get the tracks' stream URLs",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = Option<String>, Query, description = "Track ID"),
            ("trackIds" = Option<String>, Query, description = "Comma-separated list of track IDs"),
            ("source" = Option<ApiSource>, Query, description = "Track' API source"),
            ("quality" = AudioQualityTier, Query, description = "Audio quality to get the URL for"),
        ),
        responses(
            (
                status = 200,
                description = "Tracks' stream URLs",
                body = Vec<String>,
            )
        )
    )
)]
#[route("/tracks/url", method = "GET")]
/// Returns direct remote stream URLs for one or more tracks.
///
/// # Errors
///
/// * If `trackId` or `trackIds` cannot be parsed
/// * If the `source` query parameter is invalid
/// * If any requested track cannot be found
/// * If a track resolves to a local path instead of a remote URL
pub async fn track_urls_endpoint(
    query: web::Query<GetTrackUrlQuery>,
    media_apis: MediaApis,
) -> Result<Json<Vec<String>>> {
    let music_apis = media_apis.music_apis();
    let source = query.source.clone().unwrap_or_else(ApiSource::library);
    let mut ids = vec![];
    if let Some(track_ids) = &query.track_ids {
        ids.extend(parse_id_ranges(track_ids, &source).map_err(|e| match e {
            ParseIdsError::ParseId(id) => {
                ErrorBadRequest(format!("Could not parse trackId '{id}'"))
            }
            ParseIdsError::UnmatchedRange(range) => {
                ErrorBadRequest(format!("Unmatched range '{range}'"))
            }
            ParseIdsError::RangeTooLarge(range) => {
                ErrorBadRequest(format!("Range too large '{range}'"))
            }
        })?);
    }
    if let Some(track_id) = &query.track_id {
        ids.push(Id::try_from_str(track_id, &source).map_err(ErrorBadRequest)?);
    }

    let ids = ids;

    let api = music_apis
        .get(&source)
        .ok_or_else(|| ErrorBadRequest("Invalid source"))?;

    let mut urls = vec![];

    for id in ids {
        let source = api
            .media_source(id.clone().into(), query.quality.into())
            .await
            .map_err(ErrorInternalServerError)?
            .ok_or_else(|| ErrorNotFound(format!("Track not found: {id}")))?;

        match source {
            MediaStreamSource::LocalFilePath { .. } => {
                return Err(ErrorBadRequest("Invalid API source"));
            }
            MediaStreamSource::RemoteUrl { url, .. } => urls.push(url),
            MediaStreamSource::Segmented { .. } => {
                return Err(ErrorBadRequest(format!(
                    "Track {id} is a segmented stream, without a single URL"
                )));
            }
        }
    }

    Ok(Json(urls))
}

impl From<ArtistCoverError> for actix_web::Error {
    fn from(err: ArtistCoverError) -> Self {
        match err {
            ArtistCoverError::NotFound(..) => ErrorNotFound(err.to_string()),
            ArtistCoverError::MusicApi(_)
            | ArtistCoverError::FetchCover(_)
            | ArtistCoverError::FetchLocalArtistCover(_)
            | ArtistCoverError::IO(_)
            | ArtistCoverError::Database(_)
            | ArtistCoverError::File(_, _)
            | ArtistCoverError::InvalidSource => ErrorInternalServerError(err.to_string()),
        }
    }
}

/// Query parameters for retrieving artist cover artwork.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ArtistCoverQuery {
    /// API source for the artist
    pub source: Option<ApiSource>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/artists/{artistId}/source",
        description = "Get source quality artist cover",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("artistId" = u64, Path, description = "The Artist ID"),
            ("source" = Option<ApiSource>, Query, description = "The artist source"),
        ),
        responses(
            (
                status = 200,
                description = "The source quality artist cover",
            )
        )
    )
)]
#[route("/artists/{artistId}/source", method = "GET", method = "HEAD")]
#[allow(clippy::future_not_send)]
/// Returns the original/source-quality artist artwork.
///
/// # Errors
///
/// * If `artistId` cannot be parsed for the selected source
/// * If the `source` query parameter is invalid
/// * If the artist or cover cannot be found
/// * If opening the resolved file fails
pub async fn artist_source_artwork_endpoint(
    req: HttpRequest,
    path: web::Path<String>,
    query: web::Query<ArtistCoverQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let music_apis = media_apis.music_apis();
    let paths = path.into_inner();

    let artist_id_string = paths;
    let source = query.source.clone().unwrap_or_else(ApiSource::library);
    let artist_id = if source.is_library() {
        artist_id_string.parse::<u64>().map(Id::Number)
    } else {
        Ok(Id::String(artist_id_string))
    }
    .map_err(|_e| ErrorBadRequest("Invalid artist_id"))?;

    let size = ImageCoverSize::Max;
    let api = music_apis
        .get(&source)
        .ok_or_else(|| ErrorBadRequest("Invalid source"))?;
    let artist = api
        .artist(&artist_id)
        .await
        .map_err(|e| ErrorNotFound(format!("Failed to get artist: {e:?}")))?
        .ok_or_else(|| ErrorNotFound(format!("Artist not found: {}", artist_id.clone())))?;

    log::debug!("artist_source_cover_endpoint: artist={artist:?}");

    let path = get_artist_cover(&**api, &db, &artist, size).await?;
    let path_buf = std::path::PathBuf::from(path);
    let file_path = path_buf.as_path();

    let file = actix_web::web::block({
        let path = file_path.to_path_buf();
        move || actix_files::NamedFile::open(path)
    })
    .await
    .map_err(ErrorInternalServerError)?
    .map_err(|e| ArtistCoverError::File(file_path.to_str().unwrap().into(), format!("{e:?}")))
    .map_err(|e| ErrorInternalServerError(e.to_string()))?;

    Ok(file.into_response(&req))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/artists/{artistId}/{size}",
        description = "Get artist cover at the specified dimensions",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("artistId" = u64, Path, description = "The Artist ID"),
            ("size" = String, Path, description = "The {width}x{height} of the image"),
            ("source" = Option<ApiSource>, Query, description = "The artist source"),
        ),
        responses(
            (
                status = 200,
                description = "The artist cover at the specified dimensions",
            )
        )
    )
)]
#[route("/artists/{artistId}/{size}", method = "GET", method = "HEAD")]
/// Returns resized artist artwork for a `{width}x{height}` size.
///
/// # Errors
///
/// * If `artistId` cannot be parsed for the selected source
/// * If `size` does not contain valid numeric dimensions
/// * If the `source` query parameter is invalid
/// * If the artist or cover cannot be found
/// * If image resize processing fails
///
/// # Panics
///
/// * If `size` does not include both width and height values
/// * If the selected dimensions cannot be converted into the internal cover-size type
pub async fn artist_cover_endpoint(
    path: web::Path<(String, String)>,
    query: web::Query<ArtistCoverQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let music_apis = media_apis.music_apis();
    let paths = path.into_inner();

    let artist_id_string = paths.0;
    let source = query.source.clone().unwrap_or_else(ApiSource::library);
    let artist_id = if source.is_library() {
        artist_id_string.parse::<u64>().map(Id::Number)
    } else {
        Ok(Id::String(artist_id_string))
    }
    .map_err(|_e| ErrorBadRequest("Invalid artist_id"))?;

    let dimensions = paths
        .1
        .split('x')
        .take(2)
        .map(|dimension| {
            dimension
                .parse::<u32>()
                .map_err(|_e| ErrorBadRequest("Invalid dimension"))
        })
        .collect::<Result<Vec<_>>>()?;
    let (width, height) = (dimensions[0], dimensions[1]);

    let size = u16::try_from(std::cmp::max(width, height)).unwrap().into();
    let api = music_apis
        .get(&source)
        .ok_or_else(|| ErrorBadRequest("Invalid source"))?;
    let artist = api
        .artist(&artist_id)
        .await
        .map_err(|e| ErrorNotFound(format!("Failed to get artist: {e:?}")))?
        .ok_or_else(|| ErrorNotFound(format!("Artist not found: {}", artist_id.clone())))?;

    log::debug!("artist_cover_endpoint: artist={artist:?}");

    let path = get_artist_cover(&**api, &db, &artist, size).await?;

    resize_image_path(artist.id, IdType::Artist, source, &path, width, height)
        .await
        .map_err(|e| ErrorInternalServerError(format!("Failed to resize image: {e:?}")))
}

impl From<AlbumCoverError> for actix_web::Error {
    fn from(err: AlbumCoverError) -> Self {
        match err {
            AlbumCoverError::NotFound(..) => ErrorNotFound(err.to_string()),
            AlbumCoverError::MusicApi(_)
            | AlbumCoverError::FetchCover(_)
            | AlbumCoverError::FetchLocalAlbumCover(_)
            | AlbumCoverError::IO(_)
            | AlbumCoverError::Database(_)
            | AlbumCoverError::File(_, _)
            | AlbumCoverError::InvalidSource => ErrorInternalServerError(err.to_string()),
        }
    }
}

/// Query parameters for retrieving album cover artwork.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AlbumCoverQuery {
    /// API source for the album
    pub source: Option<ApiSource>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/albums/{albumId}/source",
        description = "Get source quality album cover",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("albumId" = u64, Path, description = "The Album ID"),
            ("source" = Option<ApiSource>, Query, description = "The album source"),
        ),
        responses(
            (
                status = 200,
                description = "The source quality album cover",
            )
        )
    )
)]
#[route("/albums/{albumId}/source", method = "GET", method = "HEAD")]
#[allow(clippy::future_not_send)]
/// Returns the original/source-quality album artwork.
///
/// # Errors
///
/// * If `albumId` cannot be parsed for the selected source
/// * If the `source` query parameter is invalid
/// * If the album or cover cannot be found
/// * If opening the resolved file fails
pub async fn album_source_artwork_endpoint(
    req: HttpRequest,
    path: web::Path<String>,
    query: web::Query<AlbumCoverQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let music_apis = media_apis.music_apis();
    let paths = path.into_inner();

    let album_id_string = paths;
    let source = query.source.clone().unwrap_or_else(ApiSource::library);
    let album_id = if source.is_library() {
        album_id_string.parse::<u64>().map(Id::Number)
    } else {
        Ok(Id::String(album_id_string))
    }
    .map_err(|_e| ErrorBadRequest("Invalid album_id"))?;

    let size = ImageCoverSize::Max;
    let api = music_apis
        .get(&source)
        .ok_or_else(|| ErrorBadRequest("Invalid source"))?;
    let album = api
        .album(&album_id)
        .await
        .map_err(|e| ErrorNotFound(format!("Failed to get album: {e:?}")))?
        .ok_or_else(|| ErrorNotFound(format!("Album not found: {}", album_id.clone())))?;

    log::debug!("album_source_cover_endpoint: album={album:?}");

    let path = get_album_cover(&**api, &db, &album, size).await?;
    let path_buf = std::path::PathBuf::from(path);
    let file_path = path_buf.as_path();

    let file = actix_web::web::block({
        let path = file_path.to_path_buf();
        move || actix_files::NamedFile::open(path)
    })
    .await
    .map_err(ErrorInternalServerError)?
    .map_err(|e| AlbumCoverError::File(file_path.to_str().unwrap().into(), format!("{e:?}")))
    .map_err(|e| ErrorInternalServerError(e.to_string()))?;

    Ok(file.into_response(&req))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/albums/{albumId}/{size}",
        description = "Get album cover at the specified dimensions",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("albumId" = u64, Path, description = "The Album ID"),
            ("size" = String, Path, description = "The {width}x{height} of the image"),
            ("source" = Option<ApiSource>, Query, description = "The album source"),
        ),
        responses(
            (
                status = 200,
                description = "The album cover at the specified dimensions",
            )
        )
    )
)]
#[route("/albums/{albumId}/{size}", method = "GET", method = "HEAD")]
/// Returns resized album artwork for a `{width}x{height}` size.
///
/// # Errors
///
/// * If `albumId` cannot be parsed for the selected source
/// * If `size` does not contain valid numeric dimensions
/// * If the `source` query parameter is invalid
/// * If the album or cover cannot be found
/// * If image resize processing fails
///
/// # Panics
///
/// * If `size` does not include both width and height values
/// * If the selected dimensions cannot be converted into the internal cover-size type
pub async fn album_artwork_endpoint(
    path: web::Path<(String, String)>,
    query: web::Query<AlbumCoverQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let music_apis = media_apis.music_apis();
    let paths = path.into_inner();

    let album_id_string = paths.0;
    let source = query.source.clone().unwrap_or_else(ApiSource::library);
    let album_id = if source.is_library() {
        album_id_string.parse::<u64>().map(Id::Number)
    } else {
        Ok(Id::String(album_id_string))
    }
    .map_err(|_e| ErrorBadRequest("Invalid album_id"))?;

    let dimensions = paths
        .1
        .split('x')
        .take(2)
        .map(|dimension| {
            dimension
                .parse::<u32>()
                .map_err(|_e| ErrorBadRequest("Invalid dimension"))
        })
        .collect::<Result<Vec<_>>>()?;
    let (width, height) = (dimensions[0], dimensions[1]);

    let size = u16::try_from(std::cmp::max(width, height)).unwrap().into();
    let api = music_apis
        .get(&source)
        .ok_or_else(|| ErrorBadRequest("Invalid source"))?;
    let album = api
        .album(&album_id)
        .await
        .map_err(|e| ErrorNotFound(format!("Failed to get album: {e:?}")))?
        .ok_or_else(|| ErrorNotFound(format!("Album not found: {}", album_id.clone())))?;

    log::debug!("album_cover_endpoint: album={album:?}");

    let path = get_album_cover(&**api, &db, &album, size).await?;

    resize_image_path(album.id, IdType::Album, source, &path, width, height)
        .await
        .map_err(|e| ErrorInternalServerError(format!("Failed to resize image: {e:?}")))
}

/// Errors that can occur when resizing images.
#[derive(Debug, Error)]
pub enum ResizeImageError {
    /// Failed to read image file at path
    #[error("Failed to read file with path: {0} ({1})")]
    File(String, String),
    /// No image processing features enabled (requires `image` or `libvips` feature)
    #[error("No image resize features enabled")]
    NoImageResizeFeaturesEnabled,
    /// Image file has invalid or missing file extension
    #[error("Invalid image extension")]
    InvalidExtension,
    /// Tokio task join error
    #[error(transparent)]
    Join(#[from] tokio::task::JoinError),
    /// IO error
    #[error(transparent)]
    IO(#[from] std::io::Error),
}

#[allow(unused, clippy::unused_async, clippy::too_many_lines)]
pub(crate) async fn resize_image_path(
    id: Id,
    id_type: IdType,
    source: ApiSource,
    path: &str,
    width: u32,
    height: u32,
) -> Result<HttpResponse, ResizeImageError> {
    use actix_web::http::header::{CacheControl, CacheDirective};

    log::trace!("resize_image_path");

    #[allow(unused_mut)]
    let mut image_type = "webp";

    let extension = std::path::PathBuf::from_str(path)
        .unwrap()
        .extension()
        .map_or_else(String::new, |x| format!(".{}", x.to_str().unwrap()));

    let cache_path = moosicbox_config::get_cache_dir_path()
        .unwrap()
        .join("covers")
        .join(source.to_string())
        .join(id_type.to_string())
        .join(format!("{id}_{width}_{height}{extension}"));

    if cache_path.is_file() {
        log::debug!(
            "resize_image_path: cache_path={} is_file=true",
            cache_path.display()
        );
        let Some(image_type) = extension.strip_prefix(".") else {
            return Err(ResizeImageError::InvalidExtension);
        };
        let mut file = tokio::fs::File::open(&cache_path).await?;

        let framed_read = FramedRead::with_capacity(
            file,
            BytesCodec::new(),
            usize::try_from(cache_path.metadata().unwrap().len()).unwrap(),
        );

        let stream = framed_read.map_ok(BytesMut::freeze).boxed();

        let mut response = HttpResponse::Ok();
        response.insert_header(CacheControl(vec![CacheDirective::MaxAge(86400u32 * 14)]));
        response.content_type(format!("image/{image_type}"));

        return Ok(response.streaming(stream));
    }
    log::debug!(
        "resize_image_path: cache_path={} is_file=false",
        cache_path.display()
    );

    let resized: Bytes = if cfg!(feature = "libvips") {
        #[cfg(feature = "libvips")]
        {
            use actix_web::http::header::{CacheControl, CacheDirective};
            use moosicbox_image::libvips::{get_error, resize_local_file};

            image_type = "jpeg";
            switchy_async::runtime::Handle::current()
                .spawn_blocking_with_name("files: resize_image_path", {
                    let path = path.to_owned();
                    move || {
                        resize_local_file(width, height, &path).map_err(|e| {
                            log::error!("{}", get_error());
                            ResizeImageError::File(path, e.to_string())
                        })
                    }
                })
                .await??
        }
        #[cfg(not(feature = "libvips"))]
        {
            #[allow(unreachable_code)]
            return Err(ResizeImageError::NoImageResizeFeaturesEnabled);
        }
    } else if cfg!(feature = "image") {
        #[cfg(feature = "image")]
        {
            use moosicbox_image::{Encoding, image::try_resize_local_file_async};

            if let Ok(Some(resized)) =
                try_resize_local_file_async(width, height, path, Encoding::Webp, 80)
                    .await
                    .map_err(|e| ResizeImageError::File(path.to_string(), e.to_string()))
            {
                resized
            } else {
                image_type = "jpeg";
                try_resize_local_file_async(width, height, path, Encoding::Jpeg, 80)
                    .await
                    .map_err(|e| ResizeImageError::File(path.to_string(), e.to_string()))?
                    .expect("Failed to resize to jpeg image")
            }
        }
        #[cfg(not(feature = "image"))]
        {
            #[allow(unreachable_code)]
            return Err(ResizeImageError::NoImageResizeFeaturesEnabled);
        }
    } else {
        #[allow(unreachable_code)]
        return Err(ResizeImageError::NoImageResizeFeaturesEnabled);
    };

    tokio::fs::create_dir_all(cache_path.parent().unwrap()).await?;

    // Concurrent requests for the same size race to cache it; the loser
    // still serves the image it resized.
    match tokio::fs::File::options()
        .write(true)
        .create_new(true)
        .open(&cache_path)
        .await
    {
        Ok(mut file) => file.write_all(&resized).await?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            log::debug!("resized image already cached: {}", cache_path.display());
        }
        Err(error) => return Err(error.into()),
    }

    let mut response = HttpResponse::Ok();
    response.insert_header(CacheControl(vec![CacheDirective::MaxAge(86400u32 * 14)]));
    response.content_type(format!("image/{image_type}"));

    Ok(response.body(resized))
}
