//! HTTP API endpoints for file services using Actix-web.
//!
//! Provides REST endpoints for streaming media items (tracks and videos, named by `type`, `id`,
//! and `source`), fetching cover images (albums, artists, and video artwork: video thumbnails,
//! channel avatars, and video playlist thumbnails), retrieving media metadata, and
//! accessing visualization data. All endpoints support both HEAD and GET requests where
//! applicable, with byte range support for audio streaming.

#![allow(clippy::needless_for_each)]

use std::{str::FromStr, time::Duration};

use actix_web::{
    HttpRequest, HttpResponse, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorInternalServerError, ErrorNotFound},
    http::header::CacheDirective,
    route,
    web::{self, Json},
};
use bytes::{Bytes, BytesMut};
use futures::{StreamExt, TryStreamExt as _};
use moosicbox_media_api::MediaApis;
use moosicbox_music_api::{
    SourceToMusicApi as _,
    models::{
        AudioQualityTier, ImageCoverSize, MediaKind, MediaQualityRequest, MediaRef,
        MediaStreamSource, VideoPreference,
    },
};
use moosicbox_music_models::{
    ApiSource, AudioFormat,
    id::{Id, IdType, ParseIdsError, parse_id_ranges},
};
use serde::Deserialize;
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio_util::codec::{BytesCodec, FramedRead};

use crate::files::{
    album::{AlbumCoverError, get_album_cover},
    artist::{ArtistCoverError, get_artist_cover},
    track::{
        GetSilenceBytesError, GetTrackBytesError, MediaInfo, MediaSourceError, ParseMediaRefError,
        TrackInfoError, get_media_info, get_media_source, get_medias_info,
        get_or_init_track_visualization, get_silence_bytes, parse_api_source, parse_media_ref,
        stream_track_visualization,
    },
    video_artwork::{
        VideoArtworkError, VideoArtworkRequest, get_account_artwork, get_video_artwork,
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
        .service(media_endpoint)
        .service(media_prefetch_endpoint)
        .service(media_visualization_stream_endpoint)
        .service(media_visualization_endpoint)
        .service(media_info_endpoint)
        .service(medias_info_endpoint)
        .service(media_urls_endpoint);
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
        .service(video_artwork_endpoint)
        .service(channel_artwork_endpoint)
        .service(video_playlist_artwork_endpoint)
        .service(channel_banner_artwork_endpoint)
        .service(account_artwork_endpoint)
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
        media_visualization_endpoint,
        media_visualization_stream_endpoint,
        get_silence_endpoint,
        media_endpoint,
        media_prefetch_endpoint,
        media_info_endpoint,
        medias_info_endpoint,
        media_urls_endpoint,
        artist_cover_endpoint,
        artist_source_artwork_endpoint,
        album_artwork_endpoint,
        album_source_artwork_endpoint,
        video_artwork_endpoint,
        channel_artwork_endpoint,
        video_playlist_artwork_endpoint,
        channel_banner_artwork_endpoint,
        account_artwork_endpoint,
    ),
    components(schemas(
        GetMediaVisualizationQuery,
        GetMediaVisualizationStreamQuery,
        crate::files::track::VisualizationUpdate,
        GetMediaQuery,
        GetMediaPrefetchQuery,
        GetMediaInfoQuery,
        GetMediasInfoQuery,
        GetMediaUrlsQuery,
        ArtistCoverQuery,
        AlbumCoverQuery,
        VideoArtworkQuery,
        MediaInfo,
        MediaKind,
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

impl From<MediaSourceError> for actix_web::Error {
    fn from(e: MediaSourceError) -> Self {
        match e {
            _ if e.is_unavailable() => ErrorNotFound(e.to_string()),
            _ if e.is_invalid_source() => ErrorBadRequest(e.to_string()),
            MediaSourceError::NotFound(_) | MediaSourceError::MediaApi(_) => {
                ErrorInternalServerError(e.to_string())
            }
        }
    }
}

impl From<TrackInfoError> for actix_web::Error {
    fn from(e: TrackInfoError) -> Self {
        match e {
            TrackInfoError::MediaNotFound(_) | TrackInfoError::NotFound(_) => {
                ErrorNotFound(e.to_string())
            }
            TrackInfoError::MediaApi(
                moosicbox_media_api::Error::ApiNotFound { .. }
                | moosicbox_media_api::Error::SourceNotFound(_),
            ) => ErrorBadRequest(e.to_string()),
            _ => ErrorInternalServerError(e.to_string()),
        }
    }
}

impl From<ParseMediaRefError> for actix_web::Error {
    fn from(e: ParseMediaRefError) -> Self {
        ErrorBadRequest(e.to_string())
    }
}

/// The item a request's `type`, `id`, and `source` name.
///
/// # Errors
///
/// * If the source isn't registered, or the id isn't one of its
fn media_ref(kind: MediaKind, id: &str, source: Option<&str>) -> Result<MediaRef> {
    Ok(parse_media_ref(kind, id, source)?)
}

/// The quality to resolve a source at: the `quality` tier and `video` preference asked for
/// (the best audio and no video when neither is given).
fn quality_request(
    quality: Option<AudioQualityTier>,
    video: Option<VideoPreference>,
) -> Option<MediaQualityRequest> {
    match (quality, video) {
        (None, None) => None,
        (quality, video) => Some(
            MediaQualityRequest::audio_only(quality.unwrap_or_default())
                .with_video(video.unwrap_or_default()),
        ),
    }
}

/// Query parameters for media visualization data.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetMediaVisualizationQuery {
    /// What the item is (`TRACK` or `VIDEO`)
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// The item's id in `source`
    pub id: String,
    /// Maximum number of visualization data points to return
    pub max: Option<u16>,
    /// The source the id belongs to (the library when not given)
    pub source: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/media/visualization",
        description = "Get a media item's visualization data points",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("max" = Option<u16>, Query,
                description = "The maximum number of visualization data points to return"),
            ("source" = Option<String>, Query,
                description = "The item's API source"),
        ),
        responses(
            (
                status = 200,
                description = "Visualization points",
                body = Vec<u8>,
            )
        )
    )
)]
#[route("/media/visualization", method = "GET")]
/// Returns waveform visualization data for a media item (a video's audio).
///
/// # Errors
///
/// * If `type`, `id`, or `source` don't name an item with a playable stream
/// * If visualization generation fails while reading or decoding its audio
pub async fn media_visualization_endpoint(
    query: web::Query<GetMediaVisualizationQuery>,
    media_apis: MediaApis,
) -> Result<Json<Vec<u8>>> {
    let media = media_ref(query.kind, &query.id, query.source.as_deref())?;
    let source = get_media_source(&media_apis, &media, Some(AudioQualityTier::Low.into())).await?;

    Ok(Json(
        get_or_init_track_visualization(&source, query.max.unwrap_or(333)).await?,
    ))
}

/// Query parameters for streaming media visualization data.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetMediaVisualizationStreamQuery {
    /// What the item is (`TRACK` or `VIDEO`)
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// The item's id in `source`
    pub id: String,
    /// Maximum number of visualization data points to return
    pub max: Option<u16>,
    /// The source the id belongs to (the library when not given)
    pub source: Option<String>,
    /// The item's length in seconds, used for the partial updates when its container
    /// doesn't state its length
    pub duration: Option<f64>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/media/visualization/stream",
        description = "Stream a media item's visualization data points while it decodes, \
            as newline-delimited JSON. Each line holds every point so far, how much of the \
            item they cover, and whether they are the whole visualization (the last line).",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("max" = Option<u16>, Query,
                description = "The maximum number of visualization data points to return"),
            ("source" = Option<String>, Query,
                description = "The item's API source"),
            ("duration" = Option<f64>, Query,
                description = "The item's length in seconds, for items whose container \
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
#[route("/media/visualization/stream", method = "GET")]
/// Streams waveform visualization data for a media item while it decodes.
///
/// The response is newline-delimited JSON, one
/// [`VisualizationUpdate`](crate::files::track::VisualizationUpdate) per line. A decode
/// that fails partway ends the response early, without a `done` update.
///
/// # Errors
///
/// * If `type`, `id`, or `source` don't name an item with a playable stream
/// * If the item cannot be opened for decoding
pub async fn media_visualization_stream_endpoint(
    query: web::Query<GetMediaVisualizationStreamQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let media = media_ref(query.kind, &query.id, query.source.as_deref())?;
    let source = get_media_source(&media_apis, &media, Some(AudioQualityTier::Low.into())).await?;

    let duration = query
        .duration
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok());
    let updates = stream_track_visualization(&source, query.max.unwrap_or(333), duration)?;
    let lines = updates.map(|update| {
        let update = update.map_err(|e| {
            log::error!("Failed to stream media visualization: {e:?}");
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

/// Query parameters for streaming a media item's audio.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetMediaQuery {
    /// What the item is (`TRACK` or `VIDEO`)
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// The item's id in `source`
    pub id: String,
    /// The source the id belongs to (the library when not given)
    pub source: Option<String>,
    /// Audio format to return
    pub format: Option<AudioFormat>,
    /// The bitrate to encode `format` at, in kbps (MP3, AAC, and Opus)
    pub bitrate: Option<u32>,
    /// The compression level to encode `format` at (FLAC, 0 to 8)
    pub compression_level: Option<u8>,
    /// The audio quality to fetch the source at
    pub quality: Option<AudioQualityTier>,
    /// The video to fetch the source with (`NONE`, `BEST`, or `MAX_HEIGHT:<pixels>`)
    pub video: Option<VideoPreference>,
    /// Start this many seconds into the item (a transcode that starts there)
    pub seek: Option<f64>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/media",
        description = "Get a media item's stream bytes: its source as it is, or transcoded",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("source" = Option<String>, Query, description = "The item's API source"),
            ("format" = Option<AudioFormat>, Query, description = "The audio format to return"),
            ("bitrate" = Option<u32>, Query, description = "The bitrate in kbps to encode the format at (MP3, AAC, and Opus)"),
            ("compressionLevel" = Option<u8>, Query, description = "The compression level to encode the format at (FLAC, 0 to 8)"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to fetch the source at"),
            ("video" = Option<VideoPreference>, Query, description = "The video to fetch the source with"),
            ("seek" = Option<f64>, Query, description = "Start this many seconds into the item"),
        ),
        responses(
            (
                status = 200,
                description = "The item's bytes",
            )
        )
    )
)]
#[route("/media", method = "GET", method = "HEAD")]
#[allow(clippy::future_not_send)]
/// Streams a media item's audio (or its source, video included) with optional byte-range
/// support.
///
/// # Errors
///
/// * If `type`, `id`, or `source` don't name an item, or the source isn't registered
/// * If the HTTP `Range` header is malformed or contains out-of-bounds values
/// * If the item has no playable stream
/// * If reading or fetching its bytes fails
pub async fn media_endpoint(
    req: HttpRequest,
    query: web::Query<GetMediaQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    log::debug!("{} /media {query:?}", req.method());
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
    let request = crate::track_http::MediaRequest {
        media: media_ref(query.kind, &query.id, query.source.as_deref())?,
        quality: quality_request(query.quality, query.video),
        format: query.format,
        bitrate: query.bitrate,
        compression_level: query.compression_level,
        seek: query.seek,
        header: &header,
    };
    let response = crate::track_http::serve_media_request(&media_apis, request)
        .await
        .map_err(|error| {
            let status = actix_web::http::StatusCode::from_u16(error.status())
                .unwrap_or(actix_web::http::StatusCode::INTERNAL_SERVER_ERROR);
            actix_web::Error::from(actix_web::error::InternalError::new(error, status))
        })?;
    Ok(into_http_response(response))
}

/// Query parameters for resolving a media item's stream ahead of playing it.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetMediaPrefetchQuery {
    /// What the item is (`TRACK` or `VIDEO`)
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// The item's id in `source`
    pub id: String,
    /// The source the id belongs to (the library when not given)
    pub source: Option<String>,
    /// The audio quality the source will be fetched at
    pub quality: Option<AudioQualityTier>,
    /// The video the source will be fetched with (`NONE`, `BEST`, or `MAX_HEIGHT:<pixels>`)
    pub video: Option<VideoPreference>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        post,
        path = "/media/prefetch",
        description = "Resolve a media item's stream ahead of playing it (the next item in a queue), so the request that plays it starts at once. A YouTube video's stream takes yt-dlp a few seconds to resolve.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("source" = Option<String>, Query, description = "The item's API source"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality the source will be fetched at"),
            ("video" = Option<VideoPreference>, Query, description = "The video the source will be fetched with"),
        ),
        responses(
            (
                status = 204,
                description = "The item's stream is resolved (and cached for the request that plays it)",
            )
        )
    )
)]
#[route("/media/prefetch", method = "POST")]
#[allow(clippy::future_not_send)]
/// Resolves a media item's stream ahead of playing it: it's then cached for the
/// `/files/media` request asking for it at the same quality.
///
/// # Errors
///
/// * If `type`, `id`, or `source` don't name an item, or the source isn't registered
/// * If the item has no playable stream, or resolving it fails
pub async fn media_prefetch_endpoint(
    query: web::Query<GetMediaPrefetchQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let media = media_ref(query.kind, &query.id, query.source.as_deref())?;
    let quality = quality_request(query.quality, query.video);
    log::debug!("POST /media/prefetch media={media} quality={quality:?}");
    get_media_source(&media_apis, &media, quality).await?;
    Ok(HttpResponse::NoContent().finish())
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

/// Query parameters for one media item's metadata.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetMediaInfoQuery {
    /// What the item is (`TRACK` or `VIDEO`)
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// The item's id in `source`
    pub id: String,
    /// The source the id belongs to (the library when not given)
    pub source: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/media/info",
        description = "Get a media item's metadata",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("source" = Option<String>, Query, description = "The item's API source"),
        ),
        responses(
            (
                status = 200,
                description = "The item's metadata",
                body = MediaInfo,
            )
        )
    )
)]
#[route("/media/info", method = "GET")]
#[allow(clippy::future_not_send)]
/// Returns metadata for a single media item.
///
/// # Errors
///
/// * If `type`, `id`, or `source` don't name an item, or the source isn't registered
/// * If the item cannot be found
/// * If metadata retrieval fails for the backing API
pub async fn media_info_endpoint(
    query: web::Query<GetMediaInfoQuery>,
    media_apis: MediaApis,
) -> Result<Json<MediaInfo>> {
    let media = media_ref(query.kind, &query.id, query.source.as_deref())?;
    Ok(Json(get_media_info(&media_apis, &media).await?))
}

/// Query parameters for several media items' metadata.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetMediasInfoQuery {
    /// What the items are (`TRACK` or `VIDEO`)
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// Comma-separated list of ids or ranges (e.g., "1,2,3-5", ranges for numeric ids)
    pub ids: String,
    /// The source the ids belong to (the library when not given)
    pub source: Option<String>,
}

/// The ids `ids` lists (comma separated, ranges for numeric ids) in `source`.
fn parse_ids(ids: &str, source: &ApiSource) -> Result<Vec<Id>> {
    parse_id_ranges(ids, source).map_err(|e| match e {
        ParseIdsError::ParseId(id) => ErrorBadRequest(format!("Could not parse id '{id}'")),
        ParseIdsError::UnmatchedRange(range) => {
            ErrorBadRequest(format!("Unmatched range '{range}'"))
        }
        ParseIdsError::RangeTooLarge(range) => {
            ErrorBadRequest(format!("Range too large '{range}'"))
        }
    })
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/medias/info",
        description = "Get several media items' metadata",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the items are"),
            ("ids" = String, Query, description = "The comma-separated list of ids"),
            ("source" = Option<String>, Query, description = "The items' API source"),
        ),
        responses(
            (
                status = 200,
                description = "The items' metadata, in the order asked for",
                body = Vec<MediaInfo>,
            )
        )
    )
)]
#[route("/medias/info", method = "GET")]
#[allow(clippy::future_not_send)]
/// Returns metadata for several media items, in the order asked for (ids the source
/// doesn't have are left out).
///
/// # Errors
///
/// * If `ids` contains invalid ids or malformed ranges
/// * If the source isn't registered, or has no API for the kind
/// * If metadata retrieval fails for the backing API
pub async fn medias_info_endpoint(
    query: web::Query<GetMediasInfoQuery>,
    media_apis: MediaApis,
) -> Result<Json<Vec<MediaInfo>>> {
    let source = parse_api_source(query.source.as_deref())?;
    let ids = parse_ids(&query.ids, &source)?;

    Ok(Json(
        get_medias_info(&media_apis, query.kind, &ids, &source).await?,
    ))
}

/// Query parameters for media items' source stream URLs.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GetMediaUrlsQuery {
    /// What the items are (`TRACK` or `VIDEO`)
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// A single id
    pub id: Option<String>,
    /// Comma-separated list of ids or ranges (e.g., "1,2,3-5", ranges for numeric ids)
    pub ids: Option<String>,
    /// The source the ids belong to (the library when not given)
    pub source: Option<String>,
    /// The audio quality to get the URLs for
    pub quality: AudioQualityTier,
    /// The video to get the URLs with (no video when not given)
    pub video: Option<VideoPreference>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/medias/url",
        description = "Get media items' source stream URLs",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the items are"),
            ("id" = Option<String>, Query, description = "An item's id"),
            ("ids" = Option<String>, Query, description = "Comma-separated list of ids"),
            ("source" = Option<String>, Query, description = "The items' API source"),
            ("quality" = AudioQualityTier, Query, description = "Audio quality to get the URLs for"),
            ("video" = Option<VideoPreference>, Query, description = "Video to get the URLs with"),
        ),
        responses(
            (
                status = 200,
                description = "The items' stream URLs",
                body = Vec<String>,
            )
        )
    )
)]
#[route("/medias/url", method = "GET")]
/// Returns direct remote stream URLs for one or more media items (`ids`, then `id`).
///
/// # Errors
///
/// * If `id` or `ids` cannot be parsed, or the source isn't registered
/// * If any requested item cannot be found
/// * If an item resolves to a local file or a segmented stream instead of a remote URL
pub async fn media_urls_endpoint(
    query: web::Query<GetMediaUrlsQuery>,
    media_apis: MediaApis,
) -> Result<Json<Vec<String>>> {
    let source = parse_api_source(query.source.as_deref())?;
    let mut ids = vec![];
    if let Some(item_ids) = &query.ids {
        ids.extend(parse_ids(item_ids, &source)?);
    }
    if let Some(id) = &query.id {
        ids.push(Id::try_from_str(id, &source).map_err(ErrorBadRequest)?);
    }
    let quality =
        MediaQualityRequest::audio_only(query.quality).with_video(query.video.unwrap_or_default());

    let mut urls = vec![];
    for id in ids {
        let media = MediaRef::new(query.kind, id, source.clone());
        match get_media_source(&media_apis, &media, Some(quality)).await? {
            MediaStreamSource::LocalFilePath { .. } => {
                return Err(ErrorBadRequest(format!(
                    "{media} is a local file, without a URL"
                )));
            }
            MediaStreamSource::RemoteUrl { url, .. } => urls.push(url),
            MediaStreamSource::Segmented { .. } => {
                return Err(ErrorBadRequest(format!(
                    "{media} is a segmented stream, without a single URL"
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

/// How long a client may keep artwork: 14 days.
const ARTWORK_MAX_AGE: u32 = 86400 * 14;

/// How long a client may keep the signed-in account's avatar: 5 minutes.
///
/// Its URL stays the same when another account signs in, so it is kept
/// briefly (the server's own cache is keyed by the avatar itself).
const ACCOUNT_ARTWORK_MAX_AGE: u32 = 60 * 5;

impl From<VideoArtworkError> for actix_web::Error {
    fn from(err: VideoArtworkError) -> Self {
        use actix_web::error::{ErrorBadGateway, ErrorUnauthorized};

        match err {
            VideoArtworkError::InvalidSize { .. } => ErrorBadRequest(err.to_string()),
            VideoArtworkError::NotFound { .. }
            | VideoArtworkError::Missing { .. }
            | VideoArtworkError::NoAccountArtwork { .. }
            | VideoArtworkError::VideoApi(moosicbox_video_api::Error::VideoApiNotFound(_)) => {
                ErrorNotFound(err.to_string())
            }
            VideoArtworkError::VideoApi(moosicbox_video_api::Error::Unauthorized) => {
                ErrorUnauthorized(err.to_string())
            }
            VideoArtworkError::VideoApi(_) | VideoArtworkError::Fetch { .. } => {
                ErrorBadGateway(err.to_string())
            }
            VideoArtworkError::NoImageResizeFeaturesEnabled | VideoArtworkError::IO(_) => {
                ErrorInternalServerError(err.to_string())
            }
        }
    }
}

/// Query parameters for retrieving video artwork.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct VideoArtworkQuery {
    /// The source the id belongs to (the library when not given)
    pub source: Option<ApiSource>,
}

/// Parses a `{width}x{height}` size.
fn parse_size(size: &str) -> Result<(u32, u32)> {
    size.split_once('x')
        .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)))
        .ok_or_else(|| ErrorBadRequest(format!("Invalid size '{size}' (expected WIDTHxHEIGHT)")))
}

/// Serves the `kind` artwork of the item and size in `path`.
async fn video_artwork_response(
    kind: moosicbox_video_models::VideoArtworkKind,
    path: (String, String),
    query: &VideoArtworkQuery,
    media_apis: &MediaApis,
) -> Result<HttpResponse> {
    let (id, size) = path;
    let source = query.source.clone().unwrap_or_else(ApiSource::library);
    let id = Id::try_from_str(&id, &source)
        .map_err(|e| ErrorBadRequest(format!("Invalid id '{id}': {e:?}")))?;
    let (width, height) = parse_size(&size)?;
    let api = media_apis
        .video(&source)
        .ok_or_else(|| ErrorNotFound(format!("{source} has no videos")))?;
    let cache_dir = moosicbox_config::get_cache_dir_path()
        .ok_or_else(|| ErrorInternalServerError("No cache directory"))?;
    let request = VideoArtworkRequest {
        kind,
        id,
        source,
        width,
        height,
    };

    Ok(artwork_response(
        get_video_artwork(&**api, &request, &cache_dir).await?,
        CacheDirective::Public,
        ARTWORK_MAX_AGE,
    ))
}

/// `artwork`, cacheable (`scope` is public or private) for `max_age` seconds.
fn artwork_response(
    artwork: crate::files::video_artwork::VideoArtwork,
    scope: CacheDirective,
    max_age: u32,
) -> HttpResponse {
    use actix_web::http::header::CacheControl;

    HttpResponse::Ok()
        .insert_header(CacheControl(vec![scope, CacheDirective::MaxAge(max_age)]))
        .content_type(artwork.content_type)
        .body(artwork.bytes)
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/account/{size}",
        description = "Get the avatar of the account a source is signed in as, covering the specified dimensions",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("size" = String, Path, description = "The {width}x{height} the image covers"),
            ("source" = ApiSource, Query, description = "The source signed in to"),
        ),
        responses(
            (status = 200, description = "The avatar, as WebP or JPEG"),
            (status = 400, description = "The size is invalid"),
            (status = 404, description = "The source isn't signed in, or knows no avatar"),
            (status = 502, description = "The source or its images failed"),
        )
    )
)]
#[route("/account/{size}", method = "GET", method = "HEAD")]
/// Returns the signed-in account's avatar covering a `{width}x{height}` box.
///
/// The server scales it down (never up), and caches it.
///
/// # Errors
///
/// * 400 if the size is invalid
/// * 404 if the source isn't signed in, knows no avatar, or has no videos
/// * 502 if the source or every one of its images fails
/// * 500 if the image can't be cached or resized
pub async fn account_artwork_endpoint(
    path: web::Path<String>,
    query: web::Query<VideoArtworkQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let source = query.source.clone().unwrap_or_else(ApiSource::library);
    let (width, height) = parse_size(&path)?;
    let api = media_apis
        .video(&source)
        .ok_or_else(|| ErrorNotFound(format!("{source} has no videos")))?;
    let cache_dir = moosicbox_config::get_cache_dir_path()
        .ok_or_else(|| ErrorInternalServerError("No cache directory"))?;

    Ok(artwork_response(
        get_account_artwork(&**api, &source, width, height, &cache_dir).await?,
        CacheDirective::Private,
        ACCOUNT_ARTWORK_MAX_AGE,
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/videos/{videoId}/{size}",
        description = "Get a video's thumbnail covering the specified dimensions",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("videoId" = String, Path, description = "The video's id in its source"),
            ("size" = String, Path, description = "The {width}x{height} the image covers"),
            ("source" = Option<ApiSource>, Query, description = "The video's source"),
        ),
        responses(
            (status = 200, description = "The thumbnail, as WebP or JPEG"),
            (status = 400, description = "The id or size is invalid"),
            (status = 404, description = "The video has no thumbnail, or the source no videos"),
            (status = 502, description = "The source or its images failed"),
        )
    )
)]
#[route("/videos/{videoId}/{size}", method = "GET", method = "HEAD")]
/// Returns a video's thumbnail covering a `{width}x{height}` box.
///
/// The server scales it down (never up), and caches it.
///
/// # Errors
///
/// * 400 if the id or the size is invalid
/// * 401 if the source needs signing in to find the thumbnail
/// * 404 if the video has no thumbnail (none of the source's images exists), or the
///   source has no videos
/// * 502 if the source or every one of its images fails
/// * 500 if the image can't be cached or resized
pub async fn video_artwork_endpoint(
    path: web::Path<(String, String)>,
    query: web::Query<VideoArtworkQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    video_artwork_response(
        moosicbox_video_models::VideoArtworkKind::Video,
        path.into_inner(),
        &query,
        &media_apis,
    )
    .await
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/channels/{channelId}/{size}",
        description = "Get a channel's avatar covering the specified dimensions",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Path, description = "The channel's id in its source"),
            ("size" = String, Path, description = "The {width}x{height} the image covers"),
            ("source" = Option<ApiSource>, Query, description = "The channel's source"),
        ),
        responses(
            (status = 200, description = "The avatar, as WebP or JPEG"),
            (status = 400, description = "The id or size is invalid"),
            (status = 404, description = "The channel has no avatar, or the source no videos"),
            (status = 502, description = "The source or its images failed"),
        )
    )
)]
#[route("/channels/{channelId}/{size}", method = "GET", method = "HEAD")]
/// Returns a channel's avatar covering a `{width}x{height}` box.
///
/// The server scales it down (never up), and caches it.
///
/// # Errors
///
/// * 400 if the id or the size is invalid
/// * 401 if the source needs signing in to find the avatar
/// * 404 if the channel has no avatar (none of the source's images exists), or the
///   source has no videos
/// * 502 if the source or every one of its images fails
/// * 500 if the image can't be cached or resized
pub async fn channel_artwork_endpoint(
    path: web::Path<(String, String)>,
    query: web::Query<VideoArtworkQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    video_artwork_response(
        moosicbox_video_models::VideoArtworkKind::Channel,
        path.into_inner(),
        &query,
        &media_apis,
    )
    .await
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/video-playlists/{playlistId}/{size}",
        description = "Get a video playlist's thumbnail covering the specified dimensions",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = String, Path, description = "The playlist's id in its source"),
            ("size" = String, Path, description = "The {width}x{height} the image covers"),
            ("source" = Option<ApiSource>, Query, description = "The playlist's source"),
        ),
        responses(
            (status = 200, description = "The thumbnail, as WebP or JPEG"),
            (status = 400, description = "The id or size is invalid"),
            (status = 404, description = "The playlist has no thumbnail, or the source no videos"),
            (status = 502, description = "The source or its images failed"),
        )
    )
)]
#[route(
    "/video-playlists/{playlistId}/{size}",
    method = "GET",
    method = "HEAD"
)]
/// Returns a video playlist's thumbnail covering a `{width}x{height}` box.
///
/// The server scales it down (never up), and caches it.
///
/// # Errors
///
/// * 400 if the id or the size is invalid
/// * 401 if the source needs signing in to find the thumbnail
/// * 404 if the playlist has no thumbnail (none of the source's images exists), or
///   the source has no videos
/// * 502 if the source or every one of its images fails
/// * 500 if the image can't be cached or resized
pub async fn video_playlist_artwork_endpoint(
    path: web::Path<(String, String)>,
    query: web::Query<VideoArtworkQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    video_artwork_response(
        moosicbox_video_models::VideoArtworkKind::VideoPlaylist,
        path.into_inner(),
        &query,
        &media_apis,
    )
    .await
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        method(head, get),
        path = "/channel-banners/{channelId}/{size}",
        description = "Get a channel's banner covering the specified dimensions",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Path, description = "The channel's id in its source"),
            ("size" = String, Path, description = "The {width}x{height} the image covers"),
            ("source" = Option<ApiSource>, Query, description = "The channel's source"),
        ),
        responses(
            (status = 200, description = "The banner, as WebP or JPEG"),
            (status = 400, description = "The id or size is invalid"),
            (status = 404, description = "The channel has no banner, or the source no videos"),
            (status = 502, description = "The source or its images failed"),
        )
    )
)]
#[route("/channel-banners/{channelId}/{size}", method = "GET", method = "HEAD")]
/// Returns a channel's banner (the wide image across the top of its page)
/// covering a `{width}x{height}` box.
///
/// The server scales it down (never up), and caches it.
///
/// # Errors
///
/// * 400 if the id or the size is invalid
/// * 401 if the source needs signing in to find the banner
/// * 404 if the channel has no banner (none of the source's images exists), or the
///   source has no videos
/// * 502 if the source or every one of its images fails
/// * 500 if the image can't be cached or resized
pub async fn channel_banner_artwork_endpoint(
    path: web::Path<(String, String)>,
    query: web::Query<VideoArtworkQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    video_artwork_response(
        moosicbox_video_models::VideoArtworkKind::ChannelBanner,
        path.into_inner(),
        &query,
        &media_apis,
    )
    .await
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
    /// Blocking task join error
    #[error(transparent)]
    Join(#[from] switchy_async::task::JoinError),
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
