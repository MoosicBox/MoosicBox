//! Segmented streaming endpoints: a track as HLS and MPEG-DASH (see
//! [`crate::segmented`]).

use actix_web::{
    HttpRequest, HttpResponse, Result, route,
    web::{self, Bytes},
};
use moosicbox_music_api::{
    MusicApis,
    models::{TrackAudioQuality, TrackSource},
};
use moosicbox_music_models::{ApiSource, id::Id};
use serde::Deserialize;

use crate::{
    files::track::get_track_id_source,
    segmented::{
        self, DASH_CONTENT_TYPE, HLS_CONTENT_TYPE, Rendition, SEGMENT_CONTENT_TYPE, SegmentedError,
        parse_bitrates, parse_segment_duration,
    },
};

/// `OpenAPI` documentation of the segmented streaming endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Files")),
    paths(
        hls_master_playlist_endpoint,
        hls_media_playlist_endpoint,
        dash_manifest_endpoint,
        init_segment_endpoint,
        media_segment_endpoint,
    ),
    components(schemas(SegmentedTrackQuery))
)]
pub struct Api;

/// How long a client may keep a segment: a track's segments only change if
/// the track's file does.
const SEGMENT_CACHE_CONTROL: &str = "private, max-age=3600";

/// Query parameters of the segmented streaming endpoints.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SegmentedTrackQuery {
    /// Track ID to stream
    pub track_id: u64,
    /// API source for the track
    pub source: Option<ApiSource>,
    /// The quality to fetch the track's source at
    pub quality: Option<TrackAudioQuality>,
    /// The AAC bitrate of a media playlist or segment, in kbps (the highest
    /// offered when not given)
    pub bitrate: Option<u32>,
    /// The bitrates a multivariant playlist or manifest lists, in kbps, comma
    /// separated (320, 256, 192 and 128 when not given)
    pub bitrates: Option<String>,
    /// About how long each segment is, in seconds (1 to 30, 6 when not given)
    pub segment_duration: Option<f64>,
}

impl SegmentedTrackQuery {
    fn rendition(&self) -> Result<Rendition, SegmentedError> {
        Rendition::new(self.bitrate, self.segment_duration)
    }

    async fn source(&self, music_apis: MusicApis) -> Result<TrackSource, SegmentedError> {
        Ok(get_track_id_source(
            music_apis,
            &Id::Number(self.track_id),
            self.source.clone().unwrap_or_else(ApiSource::library),
            self.quality,
        )
        .await?)
    }
}

fn into_error(error: SegmentedError) -> actix_web::Error {
    let status = actix_web::http::StatusCode::from_u16(error.status())
        .unwrap_or(actix_web::http::StatusCode::INTERNAL_SERVER_ERROR);
    actix_web::error::InternalError::new(error, status).into()
}

fn playlist(content_type: &str, body: String) -> HttpResponse {
    HttpResponse::Ok().content_type(content_type).body(body)
}

fn segment(body: Bytes) -> HttpResponse {
    HttpResponse::Ok()
        .content_type(SEGMENT_CONTENT_TYPE)
        .insert_header(("cache-control", SEGMENT_CACHE_CONTROL))
        .body(body)
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/track/hls/master.m3u8",
        description = "Get the HLS multivariant playlist of a track: a media playlist per AAC bitrate",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query, description = "The track ID"),
            ("source" = Option<ApiSource>, Query, description = "The track API source"),
            ("quality" = Option<TrackAudioQuality>, Query, description = "The quality to fetch the track's source at"),
            ("bitrates" = Option<String>, Query, description = "The bitrates to list, in kbps, comma separated"),
            ("segmentDuration" = Option<f64>, Query, description = "About how long each segment is, in seconds (1 to 30)"),
        ),
        responses(
            (status = 200, description = "The playlist", content_type = "application/vnd.apple.mpegurl")
        )
    )
)]
#[route("/track/hls/master.m3u8", method = "GET")]
#[allow(clippy::future_not_send)]
/// Returns a track's HLS multivariant playlist.
///
/// # Errors
///
/// * If a bitrate or the segment duration is invalid
pub async fn hls_master_playlist_endpoint(
    req: HttpRequest,
    query: web::Query<SegmentedTrackQuery>,
) -> Result<HttpResponse> {
    let bitrates = parse_bitrates(query.bitrates.as_deref()).map_err(into_error)?;
    parse_segment_duration(query.segment_duration).map_err(into_error)?;
    Ok(playlist(
        HLS_CONTENT_TYPE,
        segmented::hls::master_playlist(&bitrates, req.query_string()),
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/track/hls/media.m3u8",
        description = "Get the HLS media playlist of a track at one AAC bitrate. The first request for a bitrate encodes the track.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query, description = "The track ID"),
            ("source" = Option<ApiSource>, Query, description = "The track API source"),
            ("quality" = Option<TrackAudioQuality>, Query, description = "The quality to fetch the track's source at"),
            ("bitrate" = Option<u32>, Query, description = "The AAC bitrate, in kbps"),
            ("segmentDuration" = Option<f64>, Query, description = "About how long each segment is, in seconds (1 to 30)"),
        ),
        responses(
            (status = 200, description = "The playlist", content_type = "application/vnd.apple.mpegurl")
        )
    )
)]
#[route("/track/hls/media.m3u8", method = "GET")]
#[allow(clippy::future_not_send)]
/// Returns a track's HLS media playlist at one bitrate.
///
/// # Errors
///
/// * If the bitrate or the segment duration is invalid
/// * If the track can't be found, read, or encoded
pub async fn hls_media_playlist_endpoint(
    req: HttpRequest,
    query: web::Query<SegmentedTrackQuery>,
    music_apis: MusicApis,
) -> Result<HttpResponse> {
    let rendition = query.rendition().map_err(into_error)?;
    let source = query.source(music_apis).await.map_err(into_error)?;
    let body = segmented::hls_media_playlist(&source, rendition, req.query_string())
        .await
        .map_err(into_error)?;
    Ok(playlist(HLS_CONTENT_TYPE, body))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/track/dash/manifest.mpd",
        description = "Get the MPEG-DASH manifest of a track, with a representation per AAC bitrate. The first request encodes the track at the first bitrate.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query, description = "The track ID"),
            ("source" = Option<ApiSource>, Query, description = "The track API source"),
            ("quality" = Option<TrackAudioQuality>, Query, description = "The quality to fetch the track's source at"),
            ("bitrates" = Option<String>, Query, description = "The bitrates to list, in kbps, comma separated"),
            ("segmentDuration" = Option<f64>, Query, description = "About how long each segment is, in seconds (1 to 30)"),
        ),
        responses(
            (status = 200, description = "The manifest", content_type = "application/dash+xml")
        )
    )
)]
#[route("/track/dash/manifest.mpd", method = "GET")]
#[allow(clippy::future_not_send)]
/// Returns a track's MPEG-DASH manifest.
///
/// # Errors
///
/// * If a bitrate or the segment duration is invalid
/// * If the track can't be found, read, or encoded
pub async fn dash_manifest_endpoint(
    req: HttpRequest,
    query: web::Query<SegmentedTrackQuery>,
    music_apis: MusicApis,
) -> Result<HttpResponse> {
    let bitrates = parse_bitrates(query.bitrates.as_deref()).map_err(into_error)?;
    let segment_duration = parse_segment_duration(query.segment_duration).map_err(into_error)?;
    let source = query.source(music_apis).await.map_err(into_error)?;
    let body = segmented::dash_manifest(&source, &bitrates, segment_duration, req.query_string())
        .await
        .map_err(into_error)?;
    Ok(playlist(DASH_CONTENT_TYPE, body))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/track/{protocol}/init.mp4",
        description = "Get the fragmented MP4 initialization segment of a track at one AAC bitrate",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("protocol" = String, Path, description = "hls or dash"),
            ("trackId" = u64, Query, description = "The track ID"),
            ("source" = Option<ApiSource>, Query, description = "The track API source"),
            ("quality" = Option<TrackAudioQuality>, Query, description = "The quality to fetch the track's source at"),
            ("bitrate" = Option<u32>, Query, description = "The AAC bitrate, in kbps"),
        ),
        responses(
            (status = 200, description = "The initialization segment", content_type = "audio/mp4")
        )
    )
)]
#[route("/track/{protocol:hls|dash}/init.mp4", method = "GET")]
#[allow(clippy::future_not_send)]
/// Returns a track's initialization segment.
///
/// # Errors
///
/// * If the bitrate is invalid
/// * If the track can't be found, read, or encoded
pub async fn init_segment_endpoint(
    query: web::Query<SegmentedTrackQuery>,
    music_apis: MusicApis,
) -> Result<HttpResponse> {
    let rendition = query.rendition().map_err(into_error)?;
    let source = query.source(music_apis).await.map_err(into_error)?;
    let body = segmented::init_segment(&source, rendition.bitrate)
        .await
        .map_err(into_error)?;
    Ok(segment(body))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/track/{protocol}/{number}.m4s",
        description = "Get a fragmented MP4 media segment of a track at one AAC bitrate",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("protocol" = String, Path, description = "hls or dash"),
            ("number" = u64, Path, description = "The segment's number, from 1"),
            ("trackId" = u64, Query, description = "The track ID"),
            ("source" = Option<ApiSource>, Query, description = "The track API source"),
            ("quality" = Option<TrackAudioQuality>, Query, description = "The quality to fetch the track's source at"),
            ("bitrate" = Option<u32>, Query, description = "The AAC bitrate, in kbps"),
            ("segmentDuration" = Option<f64>, Query, description = "About how long each segment is, in seconds (1 to 30)"),
        ),
        responses(
            (status = 200, description = "The media segment", content_type = "audio/mp4")
        )
    )
)]
#[route("/track/{protocol:hls|dash}/{number:\\d+}.m4s", method = "GET")]
#[allow(clippy::future_not_send)]
/// Returns one of a track's media segments.
///
/// # Errors
///
/// * If the bitrate or the segment duration is invalid
/// * If the track can't be found, read, or encoded
/// * If the track has no segment of that number
pub async fn media_segment_endpoint(
    path: web::Path<(String, u64)>,
    query: web::Query<SegmentedTrackQuery>,
    music_apis: MusicApis,
) -> Result<HttpResponse> {
    let (_, number) = path.into_inner();
    let rendition = query.rendition().map_err(into_error)?;
    let source = query.source(music_apis).await.map_err(into_error)?;
    let body = segmented::media_segment(&source, rendition, number)
        .await
        .map_err(into_error)?;
    Ok(segment(body))
}
