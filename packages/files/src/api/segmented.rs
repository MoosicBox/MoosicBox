//! Segmented streaming endpoints: a media item's audio as HLS and MPEG-DASH (see
//! [`crate::segmented`]).
//!
//! Every endpoint answers `HEAD` as well as `GET`, and a single byte range
//! (`Range: bytes=...`) with that part of the playlist, manifest or segment.

use actix_web::{
    HttpRequest, HttpResponse, Result,
    http::{StatusCode, header},
    route,
    web::{self, Bytes},
};
use moosicbox_media_api::MediaApis;
use moosicbox_music_api::models::{
    AudioQualityTier, MediaKind, MediaStreamSource, VideoPreference,
};
use serde::Deserialize;

use crate::{
    files::track::{get_media_source, parse_media_ref},
    range::{ResolvedRange, parse_range_header},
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
    components(schemas(SegmentedMediaQuery))
)]
pub struct Api;

/// How long a client may keep a segment: an item's segments only change if
/// its source does.
const SEGMENT_CACHE_CONTROL: &str = "private, max-age=3600";

/// Query parameters of the segmented streaming endpoints.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SegmentedMediaQuery {
    /// What the item is (`TRACK` or `VIDEO`)
    #[serde(rename = "type")]
    pub kind: MediaKind,
    /// The item's id in `source`
    pub id: String,
    /// The source the id belongs to (the library when not given)
    pub source: Option<String>,
    /// The audio quality to fetch the item's source at
    pub quality: Option<AudioQualityTier>,
    /// The AAC bitrate of a media playlist or segment, in kbps (the highest
    /// offered when not given)
    pub bitrate: Option<u32>,
    /// The bitrates a multivariant playlist or manifest lists, in kbps, comma
    /// separated (320, 256, 192 and 128 when not given)
    pub bitrates: Option<String>,
    /// About how long each segment is, in seconds (1 to 30, 6 when not given)
    pub segment_duration: Option<f64>,
}

impl SegmentedMediaQuery {
    fn rendition(&self) -> Result<Rendition, SegmentedError> {
        Rendition::new(self.bitrate, self.segment_duration)
    }

    /// The source of the item the query names, found in `media_apis` (audio only: the
    /// segments are AAC).
    ///
    /// # Errors
    ///
    /// * If the query doesn't name an item of a registered source
    /// * If the item, or its source, can't be found
    pub async fn source(
        &self,
        media_apis: &MediaApis,
    ) -> Result<MediaStreamSource, SegmentedError> {
        let media = parse_media_ref(self.kind, &self.id, self.source.as_deref())
            .map_err(|error| SegmentedError::BadRequest(error.to_string()))?;
        let quality = self.quality.map(|quality| {
            moosicbox_music_api::models::MediaQualityRequest::audio_only(quality)
                .with_video(VideoPreference::None)
        });
        Ok(get_media_source(media_apis, &media, quality).await?)
    }
}

/// What a segmented streaming request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    /// The HLS multivariant playlist, `hls/master.m3u8`.
    HlsMasterPlaylist,
    /// The HLS media playlist of one bitrate, `hls/media.m3u8`.
    HlsMediaPlaylist,
    /// The DASH manifest, `dash/manifest.mpd`.
    DashManifest,
    /// The initialization segment of one bitrate, `init.mp4`.
    InitSegment,
    /// The numbered media segment of one bitrate, `{number}.m4s`.
    MediaSegment(u64),
}

/// The answer to `req`, for `resource` of the item `source` resolves to.
///
/// The query is checked before the item is resolved, and the multivariant
/// playlist doesn't need the item at all. The endpoints find the item in
/// the server's media APIs; something serving an item of its own (such as a
/// test server) can pass it directly.
///
/// # Errors
///
/// * If a bitrate or the segment duration is invalid
/// * If the item can't be found, read, or encoded
/// * If the item has no segment of that number
#[allow(clippy::future_not_send)]
pub async fn serve(
    req: &HttpRequest,
    query: &SegmentedMediaQuery,
    resource: Resource,
    source: impl Future<Output = Result<MediaStreamSource, SegmentedError>>,
) -> Result<HttpResponse> {
    serve_resource(req, query, resource, source)
        .await
        .map_err(into_error)
}

#[allow(clippy::future_not_send)]
async fn serve_resource(
    req: &HttpRequest,
    query: &SegmentedMediaQuery,
    resource: Resource,
    source: impl Future<Output = Result<MediaStreamSource, SegmentedError>>,
) -> Result<HttpResponse, SegmentedError> {
    let request_query = req.query_string();
    let rendition = query.rendition()?;
    Ok(match resource {
        Resource::HlsMasterPlaylist => {
            let bitrates = parse_bitrates(query.bitrates.as_deref())?;
            let body = segmented::hls::master_playlist(&bitrates, request_query);
            playlist(req, HLS_CONTENT_TYPE, body)
        }
        Resource::HlsMediaPlaylist => {
            let body =
                segmented::hls_media_playlist(&source.await?, rendition, request_query).await?;
            playlist(req, HLS_CONTENT_TYPE, body)
        }
        Resource::DashManifest => {
            let bitrates = parse_bitrates(query.bitrates.as_deref())?;
            let segment_duration = parse_segment_duration(query.segment_duration)?;
            let body = segmented::dash_manifest(
                &source.await?,
                &bitrates,
                segment_duration,
                request_query,
            )
            .await?;
            playlist(req, DASH_CONTENT_TYPE, body)
        }
        Resource::InitSegment => segment(
            req,
            segmented::init_segment(&source.await?, rendition.bitrate).await?,
        ),
        Resource::MediaSegment(number) => segment(
            req,
            segmented::media_segment(&source.await?, rendition, number).await?,
        ),
    })
}

fn into_error(error: SegmentedError) -> actix_web::Error {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    actix_web::error::InternalError::new(error, status).into()
}

fn playlist(req: &HttpRequest, content_type: &str, body: String) -> HttpResponse {
    respond(req, content_type, None, Bytes::from(body))
}

fn segment(req: &HttpRequest, body: Bytes) -> HttpResponse {
    respond(req, SEGMENT_CONTENT_TYPE, Some(SEGMENT_CACHE_CONTROL), body)
}

/// The part of a body a request asks for.
enum Requested {
    /// All of it.
    Whole,
    /// One byte range of it.
    Part(ResolvedRange),
    /// A range past its end.
    Unsatisfiable,
}

impl Requested {
    /// The part of a `len`-byte body `req` asks for.
    ///
    /// Only a single range is answered: a request for several (or one with an
    /// `If-Range`, which there is no validator to compare with) gets the whole
    /// body, as does one whose `Range` header isn't valid.
    fn of(req: &HttpRequest, len: u64) -> Self {
        if req.headers().contains_key(header::IF_RANGE) {
            return Self::Whole;
        }
        let ranges = req
            .headers()
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| parse_range_header(value).ok());
        match ranges.as_deref() {
            Some([range]) => range.resolve(len).map_or(Self::Unsatisfiable, Self::Part),
            _ => Self::Whole,
        }
    }
}

/// A response with `body`, or the byte range of it the request asks for.
/// The server leaves the body out of the answer to a `HEAD` request.
fn respond(
    req: &HttpRequest,
    content_type: &str,
    cache_control: Option<&str>,
    body: Bytes,
) -> HttpResponse {
    let len = body.len() as u64;
    let requested = Requested::of(req, len);
    let mut response = match requested {
        Requested::Whole => HttpResponse::Ok(),
        Requested::Part(_) => HttpResponse::PartialContent(),
        Requested::Unsatisfiable => HttpResponse::RangeNotSatisfiable(),
    };
    response
        .content_type(content_type)
        .insert_header((header::ACCEPT_RANGES, "bytes"));
    if let Some(cache_control) = cache_control {
        response.insert_header((header::CACHE_CONTROL, cache_control));
    }
    match requested {
        Requested::Whole => response.body(body),
        Requested::Part(range) => {
            response.insert_header((header::CONTENT_RANGE, range.content_range(len)));
            // Within the body: a resolved range never passes its length
            #[allow(clippy::cast_possible_truncation)]
            let part = body.slice(range.start as usize..range.end as usize);
            response.body(part)
        }
        Requested::Unsatisfiable => {
            response.insert_header((header::CONTENT_RANGE, format!("bytes */{len}")));
            response.finish()
        }
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/media/hls/master.m3u8",
        description = "Get the HLS multivariant playlist of a media item: a media playlist per AAC bitrate",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("source" = Option<String>, Query, description = "The item's API source"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to fetch the item's source at"),
            ("bitrates" = Option<String>, Query, description = "The bitrates to list, in kbps, comma separated"),
            ("segmentDuration" = Option<f64>, Query, description = "About how long each segment is, in seconds (1 to 30)"),
        ),
        responses(
            (status = 200, description = "The playlist", content_type = "application/vnd.apple.mpegurl")
        )
    )
)]
#[route("/media/hls/master.m3u8", method = "GET", method = "HEAD")]
#[allow(clippy::future_not_send)]
/// Returns an item's HLS multivariant playlist.
///
/// # Errors
///
/// * If a bitrate or the segment duration is invalid
pub async fn hls_master_playlist_endpoint(
    req: HttpRequest,
    query: web::Query<SegmentedMediaQuery>,
) -> Result<HttpResponse> {
    let no_source = async { Err(SegmentedError::BadRequest("No item".to_string())) };
    serve(&req, &query, Resource::HlsMasterPlaylist, no_source).await
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/media/hls/media.m3u8",
        description = "Get the HLS media playlist of a media item at one AAC bitrate. The first request for a bitrate starts encoding the item.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("source" = Option<String>, Query, description = "The item's API source"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to fetch the item's source at"),
            ("bitrate" = Option<u32>, Query, description = "The AAC bitrate, in kbps"),
            ("segmentDuration" = Option<f64>, Query, description = "About how long each segment is, in seconds (1 to 30)"),
        ),
        responses(
            (status = 200, description = "The playlist", content_type = "application/vnd.apple.mpegurl")
        )
    )
)]
#[route("/media/hls/media.m3u8", method = "GET", method = "HEAD")]
#[allow(clippy::future_not_send)]
/// Returns an item's HLS media playlist at one bitrate.
///
/// # Errors
///
/// * If the bitrate or the segment duration is invalid
/// * If the item can't be found, read, or encoded
pub async fn hls_media_playlist_endpoint(
    req: HttpRequest,
    query: web::Query<SegmentedMediaQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let source = query.source(&media_apis);
    serve(&req, &query, Resource::HlsMediaPlaylist, source).await
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/media/dash/manifest.mpd",
        description = "Get the MPEG-DASH manifest of a media item, with a representation per AAC bitrate. The first request starts encoding the item at the first bitrate.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("source" = Option<String>, Query, description = "The item's API source"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to fetch the item's source at"),
            ("bitrates" = Option<String>, Query, description = "The bitrates to list, in kbps, comma separated"),
            ("segmentDuration" = Option<f64>, Query, description = "About how long each segment is, in seconds (1 to 30)"),
        ),
        responses(
            (status = 200, description = "The manifest", content_type = "application/dash+xml")
        )
    )
)]
#[route("/media/dash/manifest.mpd", method = "GET", method = "HEAD")]
#[allow(clippy::future_not_send)]
/// Returns an item's MPEG-DASH manifest.
///
/// # Errors
///
/// * If a bitrate or the segment duration is invalid
/// * If the item can't be found, read, or encoded
pub async fn dash_manifest_endpoint(
    req: HttpRequest,
    query: web::Query<SegmentedMediaQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let source = query.source(&media_apis);
    serve(&req, &query, Resource::DashManifest, source).await
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/media/{protocol}/init.mp4",
        description = "Get the fragmented MP4 initialization segment of a media item at one AAC bitrate",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("protocol" = String, Path, description = "hls or dash"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("source" = Option<String>, Query, description = "The item's API source"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to fetch the item's source at"),
            ("bitrate" = Option<u32>, Query, description = "The AAC bitrate, in kbps"),
        ),
        responses(
            (status = 200, description = "The initialization segment", content_type = "audio/mp4"),
            (status = 206, description = "The requested byte range of the initialization segment", content_type = "audio/mp4"),
            (status = 416, description = "The requested byte range is past the end of the segment")
        )
    )
)]
#[route("/media/{protocol:hls|dash}/init.mp4", method = "GET", method = "HEAD")]
#[allow(clippy::future_not_send)]
/// Returns an item's initialization segment.
///
/// # Errors
///
/// * If the bitrate is invalid
/// * If the item can't be found, read, or encoded
pub async fn init_segment_endpoint(
    req: HttpRequest,
    query: web::Query<SegmentedMediaQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let source = query.source(&media_apis);
    serve(&req, &query, Resource::InitSegment, source).await
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Files"],
        get,
        path = "/media/{protocol}/{number}.m4s",
        description = "Get a fragmented MP4 media segment of a media item at one AAC bitrate, once it is encoded",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("protocol" = String, Path, description = "hls or dash"),
            ("number" = u64, Path, description = "The segment's number, from 1"),
            ("type" = MediaKind, Query, description = "What the item is"),
            ("id" = String, Query, description = "The item's id"),
            ("source" = Option<String>, Query, description = "The item's API source"),
            ("quality" = Option<AudioQualityTier>, Query, description = "The audio quality to fetch the item's source at"),
            ("bitrate" = Option<u32>, Query, description = "The AAC bitrate, in kbps"),
            ("segmentDuration" = Option<f64>, Query, description = "About how long each segment is, in seconds (1 to 30)"),
        ),
        responses(
            (status = 200, description = "The media segment", content_type = "audio/mp4"),
            (status = 206, description = "The requested byte range of the media segment", content_type = "audio/mp4"),
            (status = 416, description = "The requested byte range is past the end of the segment")
        )
    )
)]
#[route(
    "/media/{protocol:hls|dash}/{number:\\d+}.m4s",
    method = "GET",
    method = "HEAD"
)]
#[allow(clippy::future_not_send)]
/// Returns one of a media item's media segments.
///
/// # Errors
///
/// * If the bitrate or the segment duration is invalid
/// * If the item can't be found, read, or encoded
/// * If the item has no segment of that number
pub async fn media_segment_endpoint(
    req: HttpRequest,
    path: web::Path<(String, u64)>,
    query: web::Query<SegmentedMediaQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let (_, number) = path.into_inner();
    let source = query.source(&media_apis);
    serve(&req, &query, Resource::MediaSegment(number), source).await
}

#[cfg(test)]
mod tests {
    use actix_web::{body::to_bytes, test::TestRequest};
    use pretty_assertions::assert_eq;

    use super::*;

    const BODY: &[u8] = b"0123456789";

    #[allow(clippy::future_not_send)]
    async fn answer(request: TestRequest) -> (StatusCode, Option<String>, Bytes) {
        let response = respond(
            &request.to_http_request(),
            SEGMENT_CONTENT_TYPE,
            Some(SEGMENT_CACHE_CONTROL),
            Bytes::from_static(BODY),
        );
        let status = response.status();
        let range = response
            .headers()
            .get(header::CONTENT_RANGE)
            .map(|x| x.to_str().unwrap().to_string());
        assert_eq!(
            response.headers().get(header::ACCEPT_RANGES).unwrap(),
            "bytes"
        );
        let body = to_bytes(response.into_body()).await.unwrap();
        (status, range, body)
    }

    #[actix_web::test]
    async fn answers_the_whole_body_without_a_range() {
        assert_eq!(
            answer(TestRequest::get()).await,
            (StatusCode::OK, None, Bytes::from_static(BODY))
        );
    }

    #[actix_web::test]
    async fn answers_a_byte_range() {
        let ranged = |range: &'static str| TestRequest::get().insert_header((header::RANGE, range));

        assert_eq!(
            answer(ranged("bytes=2-4")).await,
            (
                StatusCode::PARTIAL_CONTENT,
                Some("bytes 2-4/10".to_string()),
                Bytes::from_static(b"234")
            )
        );
        assert_eq!(
            answer(ranged("bytes=7-")).await,
            (
                StatusCode::PARTIAL_CONTENT,
                Some("bytes 7-9/10".to_string()),
                Bytes::from_static(b"789")
            )
        );
        assert_eq!(
            answer(ranged("bytes=-2")).await,
            (
                StatusCode::PARTIAL_CONTENT,
                Some("bytes 8-9/10".to_string()),
                Bytes::from_static(b"89")
            )
        );
        // Past the end, the range stops at the end
        assert_eq!(
            answer(ranged("bytes=5-100")).await.1,
            Some("bytes 5-9/10".to_string())
        );
    }

    #[actix_web::test]
    async fn refuses_a_range_past_the_end() {
        let request = TestRequest::get().insert_header((header::RANGE, "bytes=10-"));

        assert_eq!(
            answer(request).await,
            (
                StatusCode::RANGE_NOT_SATISFIABLE,
                Some("bytes */10".to_string()),
                Bytes::new()
            )
        );
    }

    #[actix_web::test]
    async fn answers_several_ranges_or_an_invalid_one_with_the_whole_body() {
        for range in ["bytes=0-1,4-5", "bytes=5-2", "lines=1-2"] {
            let request = TestRequest::get().insert_header((header::RANGE, range));
            assert_eq!(
                answer(request).await,
                (StatusCode::OK, None, Bytes::from_static(BODY)),
                "{range}"
            );
        }
        let request = TestRequest::get()
            .insert_header((header::RANGE, "bytes=0-1"))
            .insert_header((header::IF_RANGE, "\"abc\""));
        assert_eq!(answer(request).await.0, StatusCode::OK);
    }
}
