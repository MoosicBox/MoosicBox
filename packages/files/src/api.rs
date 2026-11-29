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
use moosicbox_music_api::{
    MusicApis, SourceToMusicApi as _,
    models::{ImageCoverSize, TrackAudioQuality, TrackSource},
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
        audio_format_to_content_type, get_or_init_track_visualization, get_silence_bytes,
        get_track_id_source, get_track_info, get_tracks_info, track_source_to_content_type,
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
    scope
        .service(get_silence_endpoint)
        .service(track_endpoint)
        .service(track_visualization_endpoint)
        .service(track_info_endpoint)
        .service(tracks_info_endpoint)
        .service(track_urls_endpoint)
        .service(artist_source_artwork_endpoint)
        .service(artist_cover_endpoint)
        .service(album_source_artwork_endpoint)
        .service(album_artwork_endpoint)
}

/// `OpenAPI` documentation container for file service endpoints.
///
/// This struct provides `OpenAPI` schema definitions for all file service endpoints including
/// track streaming, album covers, artist covers, and audio visualization data.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Files")),
    paths(
        track_visualization_endpoint,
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
    music_apis: MusicApis,
) -> Result<Json<Vec<u8>>> {
    let source = get_track_id_source(
        music_apis,
        &query.track_id.into(),
        query.source.clone().unwrap_or_else(ApiSource::library),
        Some(TrackAudioQuality::Low),
    )
    .await?;

    Ok(Json(
        get_or_init_track_visualization(&source, query.max.unwrap_or(333)).await?,
    ))
}

impl From<GetSilenceBytesError> for actix_web::Error {
    fn from(err: GetSilenceBytesError) -> Self {
        match err {
            GetSilenceBytesError::AudioOutput(_) => ErrorInternalServerError(err),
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
    let content_type = audio_format_to_content_type(&format).unwrap();

    let mut response = HttpResponse::Ok();
    response.insert_header((actix_web::http::header::CONTENT_ENCODING, "identity"));
    response.insert_header((actix_web::http::header::CONTENT_TYPE, content_type));

    let bytes = get_silence_bytes(format, query.duration.unwrap_or(5))?;

    response.insert_header((
        actix_web::http::header::CONTENT_DISPOSITION,
        "inline".to_string(),
    ));

    log::debug!(
        "Got silent bytes with size={:?} original_size={:?}",
        bytes.size,
        bytes.original_size
    );

    let stream = bytes.stream.filter_map(|x| async { x.ok() });

    if let Some(original_size) = bytes.original_size {
        let size = original_size;

        response.insert_header((
            actix_web::http::header::CONTENT_RANGE,
            format!("bytes -{end}/{original_size}", end = original_size - 1),
        ));

        log::debug!("Returning stream body with size={size:?}");
        Ok(response.body(actix_web::body::SizedStream::new(size, stream)))
    } else {
        log::debug!("No size was found for stream");
        Ok(response.streaming(stream))
    }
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
            | GetTrackBytesError::Commander(_)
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
    /// Audio quality level
    pub quality: Option<TrackAudioQuality>,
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
            ("quality" = Option<TrackAudioQuality>, Query, description = "The quality to return"),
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
    music_apis: MusicApis,
) -> Result<HttpResponse> {
    let method = req.method();
    let api_source = query.source.clone().unwrap_or_else(ApiSource::library);
    let api = music_apis
        .get(&api_source)
        .ok_or_else(|| ErrorBadRequest("Invalid source"))?;
    let track_id = Id::Number(query.track_id);

    let source = get_track_id_source(
        music_apis.clone(),
        &query.track_id.into(),
        api_source,
        query.quality,
    )
    .await?;

    log::debug!(
        "{method} /track track_id={} quality={:?} query.source={:?} source={source:?}",
        query.track_id,
        query.quality,
        query.source
    );

    // A DLNA renderer seeks by time with a header; it means the same as `seek`.
    let dlna_seek = req
        .headers()
        .get(crate::dlna::TIME_SEEK_RANGE)
        .map(|value| {
            value
                .to_str()
                .map_err(|_| ErrorBadRequest("Invalid TimeSeekRange.dlna.org"))
                .and_then(|value| {
                    crate::dlna::parse_time_seek_range(value)
                        .map_err(|error| ErrorBadRequest(error.to_string()))
                })
        })
        .transpose()?;
    let seek = match (query.seek, dlna_seek) {
        (Some(seconds), _) => Some(
            Duration::try_from_secs_f64(seconds)
                .map_err(|_| ErrorBadRequest(format!("Invalid seek: {seconds}")))?,
        ),
        (None, Some(range)) => Some(range.start),
        (None, None) => None,
    }
    .filter(|seek| !seek.is_zero());

    // A start time on a passthrough request is a transcode to the source's own format
    // that starts there.
    let mut format = query.format.unwrap_or_default();
    if seek.is_some() && format == AudioFormat::Source {
        format = source.format();
    }

    #[cfg(feature = "track-range")]
    let range = req
        .headers()
        .get(actix_web::http::header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| match crate::range::parse_range_header(value) {
            // Several ranges: the first is served (no multipart responses).
            Ok(ranges) => ranges.first().copied(),
            Err(error) => {
                // An invalid Range header is ignored, as RFC 9110 requires.
                log::debug!("Ignoring invalid range {value:?}: {error:?}");
                None
            }
        });
    #[cfg(not(feature = "track-range"))]
    let range: Option<crate::range::ByteRange> = None;

    let passthrough = seek.is_none() && is_passthrough(&source, format);
    let size = if passthrough {
        match crate::files::track::get_or_init_track_size(
            &**api,
            &track_id,
            &source,
            moosicbox_music_models::PlaybackQuality { format },
        )
        .await
        {
            Ok(size) => Some(size),
            Err(TrackInfoError::NotFound(_)) => return Err(ErrorNotFound("Track not found")),
            Err(error) => {
                log::debug!("{method} /track size unknown: {error:?}");
                None
            }
        }
    } else {
        None
    };
    let mut response = track_response(&source, format, seek, range, size).await?;
    add_dlna_headers(&req, &mut response, &**api, &track_id, format, dlna_seek).await;
    Ok(response)
}

/// Adds the DLNA streaming headers a renderer asked for (D15): the transfer mode, the
/// content features matching how the response was produced, and the served time range.
#[allow(clippy::future_not_send)]
async fn add_dlna_headers(
    req: &HttpRequest,
    response: &mut HttpResponse,
    api: &dyn moosicbox_music_api::MusicApi,
    track_id: &Id,
    format: AudioFormat,
    time_seek: Option<crate::dlna::TimeSeekRange>,
) {
    use actix_web::http::header::{HeaderName, HeaderValue};
    use moosicbox_audio_pipeline::models::TranscodeTier;

    if !response.status().is_success() {
        return;
    }
    let insert = |response: &mut HttpResponse, name: &'static str, value: String| {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response
                .headers_mut()
                .insert(HeaderName::from_static(name), value);
        }
    };
    if req.headers().contains_key(crate::dlna::TRANSFER_MODE) {
        insert(response, "transfermode.dlna.org", "Streaming".to_string());
    }
    if req
        .headers()
        .contains_key(crate::dlna::GET_CONTENT_FEATURES)
    {
        let tier = match response
            .headers()
            .get("x-moosicbox-transcode-tier")
            .and_then(|value| value.to_str().ok())
        {
            Some("passthrough") => TranscodeTier::Passthrough,
            Some("range-addressable") => TranscodeTier::RangeAddressable,
            Some("shared-run") => TranscodeTier::SharedRun,
            _ => TranscodeTier::TimeSeek,
        };
        #[allow(unreachable_patterns)]
        let profile = match format {
            #[cfg(feature = "format-mp3")]
            AudioFormat::Mp3 => Some("MP3"),
            _ => None,
        };
        insert(
            response,
            "contentfeatures.dlna.org",
            crate::dlna::content_features(tier, profile),
        );
    }
    if let Some(range) = time_seek {
        let duration = api
            .track(track_id)
            .await
            .ok()
            .flatten()
            .and_then(|track| Duration::try_from_secs_f64(track.duration).ok());
        insert(
            response,
            "timeseekrange.dlna.org",
            crate::dlna::time_seek_range_response(range.start, duration),
        );
    }
}

fn is_passthrough(source: &TrackSource, format: AudioFormat) -> bool {
    format == AudioFormat::Source || source.format() == format
}

/// The response for `source` in `format` (spec/audio-pipeline D8): the source's bytes
/// with exact ranges when `size` is known, or a transcode streamed from `seek`.
///
/// # Errors
///
/// * If the source cannot be read or transcoded, or `seek` is past its end
// actix response builders are not `Send`; handlers run on actix's per-thread runtime.
#[allow(clippy::future_not_send)]
pub async fn track_response(
    source: &TrackSource,
    format: AudioFormat,
    seek: Option<Duration>,
    range: Option<crate::range::ByteRange>,
    size: Option<u64>,
) -> Result<HttpResponse> {
    use actix_web::http::header;
    use moosicbox_audio_pipeline::models::TranscodeTier;

    let mut response = HttpResponse::Ok();
    response.insert_header((header::CONTENT_ENCODING, "identity"));
    if seek.is_some() || !is_passthrough(source, format) {
        // The type of the bytes produced (an AAC transcode is ADTS, Opus is Ogg).
        if let Some(output) = crate::files::track_stream::output_format(format) {
            response.insert_header((header::CONTENT_TYPE, output.mime_type()));
        }
        // Tier 2: a fixed byte layout, so exact lengths and real ranges.
        if seek.is_none()
            && let Some(profile) = crate::files::track_stream::range_profile(source, format).await
        {
            return range_addressable(response, source, format, &profile, range).await;
        }
        // Tier 3: no fixed layout; one shared run produces it and caches it for every
        // request (with exact ranges once it is complete).
        if seek.is_none() {
            return shared_run(response, source, format, range).await;
        }
        // Tier 1: a transcode streamed as it encodes, from the start time if one was given.
        // Its length is unknown, so a Range header is ignored (a 200 with the whole body is
        // a valid answer to one) and byte ranges are not advertised.
        let options = crate::files::track_stream::TranscodeOptions {
            seek,
            ..crate::files::track_stream::TranscodeOptions::default()
        };
        let bytes = crate::files::track_stream::transcode(source, format, &options)
            .await
            .map_err(GetTrackBytesError::from)?;
        response.insert_header((header::ACCEPT_RANGES, "none"));
        response.insert_header(tier_header(TranscodeTier::TimeSeek));
        insert_disposition(&mut response, bytes.filename.as_deref());
        log::debug!("track: streaming a transcode to {format} from {seek:?}");
        return Ok(response.streaming(body_stream(bytes)));
    }

    // Passthrough: the source's bytes, with exact ranges when the size is known.
    if let Some(content_type) = track_source_to_content_type(source) {
        response.insert_header((header::CONTENT_TYPE, content_type));
    }
    let selected = match (range, size) {
        (Some(range), Some(size)) => match range.resolve(size) {
            Some(selected) => Some(selected),
            None => {
                return Ok(HttpResponse::RangeNotSatisfiable()
                    .insert_header((header::CONTENT_RANGE, format!("bytes */{size}")))
                    .finish());
            }
        },
        _ => None,
    };
    let bytes = crate::files::track::get_audio_bytes(
        source.clone(),
        format,
        size,
        selected.map(|range| range.start),
        selected.map(|range| range.end),
    )
    .await?;
    response.insert_header(tier_header(TranscodeTier::Passthrough));
    insert_disposition(&mut response, bytes.filename.as_deref());

    let Some(size) = size else {
        log::debug!("track: passthrough of unknown size");
        return Ok(response.streaming(body_stream(bytes)));
    };
    response.insert_header((header::ACCEPT_RANGES, "bytes"));
    let length = selected.map_or(size, |selected| {
        response.status(actix_web::http::StatusCode::PARTIAL_CONTENT);
        response.insert_header((header::CONTENT_RANGE, selected.content_range(size)));
        selected.len()
    });
    log::debug!("track: passthrough {selected:?} of {size} bytes");
    Ok(response.body(actix_web::body::SizedStream::new(
        length,
        body_stream(bytes),
    )))
}

/// A Tier 2 transcode response: the exact length, and `range` (if any) served by
/// restarting the encode at the frame that holds its first byte.
#[allow(clippy::future_not_send)]
async fn range_addressable(
    mut response: actix_web::HttpResponseBuilder,
    source: &TrackSource,
    format: AudioFormat,
    profile: &moosicbox_audio_encoder::pipeline::range::RangeProfile,
    range: Option<crate::range::ByteRange>,
) -> Result<HttpResponse> {
    use actix_web::http::header;

    let len = profile.len();
    let selected = match range.map(|range| range.resolve(len)) {
        Some(Some(selected)) => Some(selected),
        Some(None) => {
            return Ok(HttpResponse::RangeNotSatisfiable()
                .insert_header((header::CONTENT_RANGE, format!("bytes */{len}")))
                .finish());
        }
        None => None,
    };
    let bytes = crate::files::track_stream::range_encode(
        source,
        format,
        profile,
        selected.map_or(0, |selected| selected.start),
        &crate::files::track_stream::TranscodeOptions::default(),
    )
    .await
    .map_err(GetTrackBytesError::from)?;
    response.insert_header((header::ACCEPT_RANGES, "bytes"));
    response.insert_header(tier_header(
        moosicbox_audio_pipeline::models::TranscodeTier::RangeAddressable,
    ));
    insert_disposition(&mut response, bytes.filename.as_deref());
    let length = selected.map_or(len, |selected| {
        response.status(actix_web::http::StatusCode::PARTIAL_CONTENT);
        response.insert_header((header::CONTENT_RANGE, selected.content_range(len)));
        selected.len()
    });
    log::debug!("track: range-addressable transcode to {format}, {selected:?} of {len} bytes");
    Ok(response.body(actix_web::body::SizedStream::new(
        length,
        limit(body_stream(bytes), length),
    )))
}

/// A Tier 3 transcode response, served from the track's shared run.
#[allow(clippy::future_not_send)]
async fn shared_run(
    mut response: actix_web::HttpResponseBuilder,
    source: &TrackSource,
    format: AudioFormat,
    range: Option<crate::range::ByteRange>,
) -> Result<HttpResponse> {
    use actix_web::http::header;

    use crate::{
        files::shared_run::{DEFAULT_WAIT, SharedRuns},
        range::ByteRange,
    };

    let run = SharedRuns::global().get_or_start(source, format);
    let mut progress = run.progress();
    // A range waits until its first byte exists (a suffix range, until the length does).
    if let Some(range) = range {
        let first = match range {
            ByteRange::FromTo { first, .. } | ByteRange::From { first } => first,
            ByteRange::Suffix { .. } => u64::MAX,
        };
        if progress.outcome.is_none() && progress.produced <= first {
            progress = run.wait_for(first, DEFAULT_WAIT).await;
        }
    }
    if let Some(Err(error)) = &progress.outcome {
        return Err(ErrorInternalServerError(error.clone()));
    }

    response.insert_header((header::ACCEPT_RANGES, "bytes"));
    response.insert_header(tier_header(
        moosicbox_audio_pipeline::models::TranscodeTier::SharedRun,
    ));
    if let TrackSource::LocalFilePath { path, .. } = source {
        insert_disposition(
            &mut response,
            crate::files::filename_from_path_str(path).as_deref(),
        );
    }

    if let Some(len) = progress.complete_len() {
        // Complete: served like a file.
        let selected = match range.map(|range| range.resolve(len)) {
            Some(Some(selected)) => Some(selected),
            Some(None) => {
                return Ok(HttpResponse::RangeNotSatisfiable()
                    .insert_header((header::CONTENT_RANGE, format!("bytes */{len}")))
                    .finish());
            }
            None => None,
        };
        let (start, end) = selected.map_or((0, len), |selected| (selected.start, selected.end));
        if let Some(selected) = selected {
            response.status(actix_web::http::StatusCode::PARTIAL_CONTENT);
            response.insert_header((header::CONTENT_RANGE, selected.content_range(len)));
        }
        return Ok(response.body(actix_web::body::SizedStream::new(
            end - start,
            run.read(start, Some(end)),
        )));
    }

    let Some(range) = range else {
        // The whole run, following the producer.
        return Ok(response.streaming(run.read(0, None)));
    };
    // In progress: the requested bytes that exist, with the total still unknown.
    let (first, last) = match range {
        ByteRange::FromTo { first, last } => (first, Some(last)),
        ByteRange::From { first } => (first, None),
        ByteRange::Suffix { .. } => (u64::MAX, None),
    };
    if first >= progress.produced {
        return Ok(HttpResponse::ServiceUnavailable()
            .insert_header((header::RETRY_AFTER, "5"))
            .finish());
    }
    let end = last.map_or(progress.produced, |last| {
        last.saturating_add(1).min(progress.produced)
    });
    response.status(actix_web::http::StatusCode::PARTIAL_CONTENT);
    response.insert_header((
        header::CONTENT_RANGE,
        format!("bytes {first}-{}/*", end - 1),
    ));
    log::debug!("track: shared run of {format}, bytes {first}..{end} of an unfinished run");
    Ok(response.body(actix_web::body::SizedStream::new(
        end - first,
        run.read(first, Some(end)),
    )))
}

/// Ends `stream` after `len` bytes (dropping the rest, which stops its producer).
fn limit(
    stream: impl futures::Stream<Item = std::result::Result<Bytes, std::io::Error>>,
    len: u64,
) -> impl futures::Stream<Item = std::result::Result<Bytes, std::io::Error>> {
    stream.scan(len, |remaining, item| {
        let item = match item {
            Ok(_) if *remaining == 0 => None,
            Ok(mut chunk) => {
                let take =
                    usize::try_from(*remaining).map_or(chunk.len(), |left| left.min(chunk.len()));
                chunk.truncate(take);
                *remaining -= take as u64;
                Some(Ok(chunk))
            }
            Err(error) => Some(Err(error)),
        };
        futures::future::ready(item)
    })
}

/// The response header naming how a track response was produced (D8).
const fn tier_header(
    tier: moosicbox_audio_pipeline::models::TranscodeTier,
) -> (&'static str, &'static str) {
    use moosicbox_audio_pipeline::models::TranscodeTier;
    (
        "X-MoosicBox-Transcode-Tier",
        match tier {
            TranscodeTier::Passthrough => "passthrough",
            TranscodeTier::TimeSeek => "time-seek",
            TranscodeTier::RangeAddressable => "range-addressable",
            TranscodeTier::SharedRun => "shared-run",
        },
    )
}

fn insert_disposition(response: &mut actix_web::HttpResponseBuilder, filename: Option<&str>) {
    response.insert_header((
        actix_web::http::header::CONTENT_DISPOSITION,
        format!(
            "inline{}",
            filename.map_or_else(String::new, |name| format!("; filename=\"{name}\""))
        ),
    ));
}

/// A track's bytes as a response body. A failure (including a stall) ends the body with
/// the error, so the client sees a broken transfer rather than a short file (K23).
fn body_stream(
    bytes: crate::files::track::TrackBytes,
) -> impl futures::Stream<Item = std::result::Result<Bytes, std::io::Error>> {
    bytes.stream.map(|item| {
        let item = item.and_then(|chunk| chunk);
        if let Err(error) = &item {
            log::error!("Track body failed: {error}");
        }
        item
    })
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
    music_apis: MusicApis,
) -> Result<Json<TrackInfo>> {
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
    music_apis: MusicApis,
) -> Result<Json<Vec<TrackInfo>>> {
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
    pub quality: TrackAudioQuality,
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
            ("quality" = TrackAudioQuality, Query, description = "Audio quality to get the URL for"),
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
    music_apis: MusicApis,
) -> Result<Json<Vec<String>>> {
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
            .track_source(id.clone().into(), query.quality)
            .await
            .map_err(ErrorInternalServerError)?
            .ok_or_else(|| ErrorNotFound(format!("Track not found: {id}")))?;

        match source {
            TrackSource::LocalFilePath { .. } => return Err(ErrorBadRequest("Invalid API source")),
            TrackSource::RemoteUrl { url, .. } => urls.push(url),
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
    music_apis: MusicApis,
) -> Result<HttpResponse> {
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
    music_apis: MusicApis,
) -> Result<HttpResponse> {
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
    music_apis: MusicApis,
) -> Result<HttpResponse> {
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
    music_apis: MusicApis,
) -> Result<HttpResponse> {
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

    let mut file = tokio::fs::File::options()
        .truncate(true)
        .write(true)
        .create_new(true)
        .open(cache_path)
        .await?;

    file.write_all(&resized).await?;

    let mut response = HttpResponse::Ok();
    response.insert_header(CacheControl(vec![CacheDirective::MaxAge(86400u32 * 14)]));
    response.content_type(format!("image/{image_type}"));

    Ok(response.body(resized))
}
