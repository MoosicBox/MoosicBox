#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
// Allow for utoipa::OpenApi derive macro generated code
#![allow(clippy::needless_for_each)]

//! Generic HTTP browse endpoints for video sources, under `/video-api`.
//!
//! Every endpoint names its source with `apiSource` and asks that source's
//! `VideoApi` (from the profile's `MediaApis`), whatever the source is:
//!
//! * `GET /video`, `GET /video/page`, `GET /videos`, `POST /video`,
//!   `DELETE /video`, `GET /video/stream-format`
//! * `GET /channel`, `GET /channels`, `POST /channel`, `DELETE /channel`,
//!   `GET /channel/videos`, `GET /channel/playlists`
//! * A channel's page: `GET /channel/tabs` (its tabs, and whether it has a
//!   search and an about), `GET /channel/tab` (a tab's items, sorted with
//!   `sort`), `GET /channel/sorts` (a tab's sorts), `GET /channel/shelves`
//!   (its home page), `GET /channel/search`, and `GET /channel/about`
//! * `GET /playlist`, `GET /playlists`, `POST /playlist`, `DELETE /playlist`,
//!   `GET /playlist/videos`
//!
//! The plural listings and the `POST`/`DELETE` endpoints are the user's
//! library on that source; a source that doesn't keep one answers 400.
//! `GET /videos` with `videoIds` is a batch lookup any source answers.

use std::sync::Arc;

use actix_web::{
    HttpResponse, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorInternalServerError, ErrorNotFound, ErrorUnauthorized},
    route,
    web::{self, Json},
};
use moosicbox_media_api::MediaApis;
use moosicbox_media_models::{MediaQualityRequest, StreamFormat};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use moosicbox_video_api::VideoApi;
use moosicbox_video_models::{
    ChannelAbout, ChannelSort, ChannelTab, ChannelTabs, VideoOrId,
    api::{ApiChannel, ApiChannelItem, ApiChannelShelf, ApiVideo, ApiVideoPage, ApiVideoPlaylist},
};
use serde::Deserialize;

/// How many items a page holds when the request doesn't say.
pub const DEFAULT_LIMIT: u32 = 100;

/// Binds the video API endpoints to an Actix-Web scope (usually `/video-api`).
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(video_endpoint)
        .service(video_page_endpoint)
        .service(video_stream_format_endpoint)
        .service(videos_endpoint)
        .service(add_video_endpoint)
        .service(remove_video_endpoint)
        .service(channel_endpoint)
        .service(channels_endpoint)
        .service(add_channel_endpoint)
        .service(remove_channel_endpoint)
        .service(channel_videos_endpoint)
        .service(channel_playlists_endpoint)
        .service(channel_tabs_endpoint)
        .service(channel_tab_endpoint)
        .service(channel_sorts_endpoint)
        .service(channel_shelves_endpoint)
        .service(channel_search_endpoint)
        .service(channel_about_endpoint)
        .service(playlist_endpoint)
        .service(playlists_endpoint)
        .service(add_playlist_endpoint)
        .service(remove_playlist_endpoint)
        .service(playlist_videos_endpoint)
}

/// `OpenAPI` specification for the video API endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "VideoApi")),
    paths(
        video_endpoint,
        video_page_endpoint,
        video_stream_format_endpoint,
        videos_endpoint,
        add_video_endpoint,
        remove_video_endpoint,
        channel_endpoint,
        channels_endpoint,
        add_channel_endpoint,
        remove_channel_endpoint,
        channel_videos_endpoint,
        channel_playlists_endpoint,
        channel_tabs_endpoint,
        channel_tab_endpoint,
        channel_sorts_endpoint,
        channel_shelves_endpoint,
        channel_search_endpoint,
        channel_about_endpoint,
        playlist_endpoint,
        playlists_endpoint,
        add_playlist_endpoint,
        remove_playlist_endpoint,
        playlist_videos_endpoint,
    ),
    components(schemas(
        ApiVideo,
        ApiVideoPage,
        ApiChannel,
        ApiVideoPlaylist,
        StreamFormat,
        ApiChannelItem,
        ApiChannelShelf,
        ChannelAbout,
        moosicbox_video_models::ChannelLink,
        ChannelSort,
        ChannelTab,
        ChannelTabs,
    ))
)]
pub struct Api;

/// The HTTP error for a video API error: an unsupported action is a bad
/// request, a missing sign-in unauthorized, and anything else a server
/// error.
fn error(error: moosicbox_video_api::Error) -> actix_web::Error {
    match error {
        moosicbox_video_api::Error::UnsupportedAction(action) => {
            ErrorBadRequest(format!("Unsupported action: {action}"))
        }
        moosicbox_video_api::Error::Unauthorized
        | moosicbox_video_api::Error::Auth(moosicbox_api_auth::Error::Unauthorized) => {
            ErrorUnauthorized("Sign in to this source first")
        }
        moosicbox_video_api::Error::VideoApiNotFound(source) => {
            ErrorNotFound(format!("No video API for source '{source}'"))
        }
        moosicbox_video_api::Error::Unavailable(e) => ErrorNotFound(e.to_string()),
        e @ (moosicbox_video_api::Error::Auth(_) | moosicbox_video_api::Error::Other(_)) => {
            log::error!("Video API request failed: {e:?}");
            ErrorInternalServerError(e.to_string())
        }
    }
}

/// Parses a source named in a query; an unknown one is a bad request.
fn parse_source(source: &str) -> Result<ApiSource> {
    ApiSource::try_from(source).map_err(|e| ErrorBadRequest(format!("Invalid apiSource: {e:?}")))
}

/// The video API of the source named `source`.
fn video_api(media_apis: &MediaApis, source: &str) -> Result<(ApiSource, Arc<Box<dyn VideoApi>>)> {
    let source = parse_source(source)?;
    let api = media_apis
        .video(&source)
        .ok_or_else(|| ErrorNotFound(format!("No video API for source '{source}'")))?;
    Ok((source, api))
}

/// Parses an id as `source` names its items.
fn parse_id(id: &str, source: &ApiSource, name: &str) -> Result<Id> {
    Id::try_from_str(id, source).map_err(|e| ErrorBadRequest(format!("Invalid {name}: {e:?}")))
}

/// The page of `response`'s items, converted to their wire form.
fn page<T: Send + 'static, U: Send + 'static>(
    response: moosicbox_paging::PagingResponse<T, moosicbox_video_api::Error>,
    into: fn(T) -> U,
) -> Json<Page<U>> {
    Json(response.page.map(into))
}

/// A video, by id.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoQuery {
    /// The video's id on its source
    video_id: String,
    /// Its source
    api_source: String,
}

/// A channel, by id.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelQuery {
    /// The channel's id on its source
    channel_id: String,
    /// Its source
    api_source: String,
}

/// A video playlist, by id.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistQuery {
    /// The playlist's id on its source
    playlist_id: String,
    /// Its source
    api_source: String,
}

/// A page of a source's library.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryQuery {
    /// The source
    api_source: String,
    /// Starting offset (default: 0)
    offset: Option<u32>,
    /// Maximum number of items (default: 100)
    limit: Option<u32>,
}

/// A page of a source's library videos, or of the videos with some ids.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideosQuery {
    /// The source
    api_source: String,
    /// Comma-separated ids of the videos to list (the library's when not
    /// given)
    video_ids: Option<String>,
    /// Only the videos downloaded to the source (default: false)
    downloaded: Option<bool>,
    /// Starting offset (default: 0)
    offset: Option<u32>,
    /// Maximum number of videos (default: 100)
    limit: Option<u32>,
}

/// A page of a channel's videos or playlists.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelPageQuery {
    /// The channel's id on its source
    channel_id: String,
    /// Its source
    api_source: String,
    /// Starting offset (default: 0)
    offset: Option<u32>,
    /// Maximum number of items (default: 100)
    limit: Option<u32>,
}

/// A page of a channel's tab, sorted.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelTabQuery {
    /// The channel's id on its source
    channel_id: String,
    /// Its source
    api_source: String,
    /// The tab (`VIDEOS`, `SHORTS`, …)
    tab: String,
    /// How it's sorted (`LATEST`, `POPULAR`, `OLDEST`; its own order when
    /// not given)
    sort: Option<String>,
    /// Starting offset (default: 0)
    offset: Option<u32>,
    /// Maximum number of items (default: 100)
    limit: Option<u32>,
}

/// A channel's tab, for its sorts.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelSortsQuery {
    /// The channel's id on its source
    channel_id: String,
    /// Its source
    api_source: String,
    /// The tab (`VIDEOS`, `SHORTS`, …)
    tab: String,
}

/// A page of a search of a channel's videos.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelSearchQuery {
    /// The channel's id on its source
    channel_id: String,
    /// Its source
    api_source: String,
    /// What to search for
    query: String,
    /// Starting offset (default: 0)
    offset: Option<u32>,
    /// Maximum number of items (default: 100)
    limit: Option<u32>,
}

/// Parses a channel tab named in a query; an unknown one is a bad request.
fn parse_tab(tab: &str) -> Result<ChannelTab> {
    tab.parse()
        .map_err(|e| ErrorBadRequest(format!("Invalid tab: {e}")))
}

/// Parses a channel sort named in a query; an unknown one is a bad request.
fn parse_sort(sort: Option<&str>) -> Result<Option<ChannelSort>> {
    sort.map(str::parse)
        .transpose()
        .map_err(|e| ErrorBadRequest(format!("Invalid sort: {e}")))
}

/// A page of a video playlist's videos.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistPageQuery {
    /// The playlist's id on its source
    playlist_id: String,
    /// Its source
    api_source: String,
    /// Starting offset (default: 0)
    offset: Option<u32>,
    /// Maximum number of videos (default: 100)
    limit: Option<u32>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/video",
        description = "Get a video",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("videoId" = String, Query, description = "The video's id"),
            ("apiSource" = String, Query, description = "The video's source"),
        ),
        responses((status = 200, description = "The video", body = ApiVideo))
    )
)]
#[route("/video", method = "GET")]
/// Gets a video.
///
/// # Errors
///
/// * 404 if the source has no video API or no such video
/// * 400 if the id is invalid for the source
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn video_endpoint(
    query: web::Query<VideoQuery>,
    media_apis: MediaApis,
) -> Result<Json<ApiVideo>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.video_id, &source, "videoId")?;

    api.video(&id)
        .await
        .map_err(error)?
        .map(|video| Json(video.into()))
        .ok_or_else(|| ErrorNotFound(format!("Video '{id}' not found")))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/video/page",
        description = "Get what a video's page shows: the video in full with its chapters, its \
            channel's subscriber count, and related videos",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("videoId" = String, Query, description = "The video's id"),
            ("apiSource" = String, Query, description = "The video's source"),
        ),
        responses((status = 200, description = "The video's page", body = ApiVideoPage))
    )
)]
#[route("/video/page", method = "GET")]
/// Gets what a video's page shows: the video in full (with its chapters),
/// its channel's subscriber count, and related videos.
///
/// # Errors
///
/// * 404 if the source has no video API or no such video
/// * 400 if the id is invalid for the source
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn video_page_endpoint(
    query: web::Query<VideoQuery>,
    media_apis: MediaApis,
) -> Result<Json<ApiVideoPage>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.video_id, &source, "videoId")?;

    api.video_page(&id)
        .await
        .map_err(error)?
        .map(|page| Json(page.into()))
        .ok_or_else(|| ErrorNotFound(format!("Video '{id}' not found")))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/video/stream-format",
        description = "Get the format of the stream a video plays from: its source's best audio, \
            as the video is played when no quality is asked for",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("videoId" = String, Query, description = "The video's id"),
            ("apiSource" = String, Query, description = "The video's source"),
        ),
        responses(
            (status = 200, description = "The stream's format", body = StreamFormat),
            (status = 404, description = "The video has no playable stream"),
        )
    )
)]
#[route("/video/stream-format", method = "GET")]
/// Gets the format of the stream a video plays from, resolved at the
/// default quality (its source's best audio, no video), as playback
/// resolves it when no quality is asked for. A source that caches what it
/// resolved answers a playing video's format without resolving it again.
///
/// # Errors
///
/// * 404 if the source has no video API, or the video has no playable stream
/// * 400 if the id is invalid for the source
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn video_stream_format_endpoint(
    query: web::Query<VideoQuery>,
    media_apis: MediaApis,
) -> Result<Json<StreamFormat>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.video_id, &source, "videoId")?;

    api.video_source(VideoOrId::from(id.clone()), MediaQualityRequest::default())
        .await
        .map_err(error)?
        .map(|stream| Json(stream.format()))
        .ok_or_else(|| ErrorNotFound(format!("Video '{id}' has no playable stream")))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/videos",
        description = "Get the videos in a source's library, or look the videos with some ids up \
            at once (in that order, leaving out ids the source doesn't have)",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("apiSource" = String, Query, description = "The source"),
            ("videoIds" = Option<String>, Query, description = "Comma-separated video ids"),
            ("downloaded" = Option<bool>, Query, description = "Only the videos downloaded to the source (its files), most recently added first"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses((status = 200, description = "A page of videos", body = Value))
    )
)]
#[route("/videos", method = "GET")]
/// Lists the videos in a source's library, or with `downloaded` the ones
/// downloaded to it (see `VideoApi::downloaded_videos`), or with `videoIds`
/// looks those videos up at once (any source answers that; see
/// `VideoApi::lookup_videos`): the ones it has, in that order, `offset` and
/// `limit` (every one by default) at a time.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source keeps no library (without `videoIds`), keeps no
///   downloads (with `downloaded`), or an id is invalid
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn videos_endpoint(
    query: web::Query<VideosQuery>,
    media_apis: MediaApis,
) -> Result<Json<Page<ApiVideo>>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    if query.downloaded == Some(true) {
        let videos = api
            .downloaded_videos(
                Some(query.offset.unwrap_or(0)),
                Some(query.limit.unwrap_or(DEFAULT_LIMIT)),
            )
            .await
            .map_err(error)?;
        return Ok(page(videos, ApiVideo::from));
    }
    let Some(ids) = query.video_ids.as_deref() else {
        let videos = api
            .videos(
                None,
                Some(query.offset.unwrap_or(0)),
                Some(query.limit.unwrap_or(DEFAULT_LIMIT)),
            )
            .await
            .map_err(error)?;
        return Ok(page(videos, ApiVideo::from));
    };
    let ids = ids
        .split(',')
        .filter(|id| !id.is_empty())
        .map(|id| parse_id(id, &source, "videoIds"))
        .collect::<Result<Vec<_>>>()?;

    let videos = api.lookup_videos(&ids).await.map_err(error)?;
    let total = u32::try_from(videos.len()).unwrap_or(u32::MAX);
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(total);
    Ok(Json(Page::WithTotal {
        items: videos
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(ApiVideo::from)
            .collect(),
        offset,
        limit,
        total,
    }))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        post,
        path = "/video",
        description = "Add a video to a source's library",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("videoId" = String, Query, description = "The video's id"),
            ("apiSource" = String, Query, description = "The video's source"),
        ),
        responses((status = 204, description = "Added"))
    )
)]
#[route("/video", method = "POST")]
/// Adds a video to a source's library.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source keeps no library, or the id is invalid
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn add_video_endpoint(
    query: web::Query<VideoQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.video_id, &source, "videoId")?;

    api.add_video(&id).await.map_err(error)?;

    Ok(HttpResponse::NoContent().finish())
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        delete,
        path = "/video",
        description = "Remove a video from a source's library",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("videoId" = String, Query, description = "The video's id"),
            ("apiSource" = String, Query, description = "The video's source"),
        ),
        responses((status = 204, description = "Removed"))
    )
)]
#[route("/video", method = "DELETE")]
/// Removes a video from a source's library.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source keeps no library, or the id is invalid
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn remove_video_endpoint(
    query: web::Query<VideoQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.video_id, &source, "videoId")?;

    api.remove_video(&id).await.map_err(error)?;

    Ok(HttpResponse::NoContent().finish())
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channel",
        description = "Get a channel",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
        ),
        responses((status = 200, description = "The channel", body = ApiChannel))
    )
)]
#[route("/channel", method = "GET")]
/// Gets a channel.
///
/// # Errors
///
/// * 404 if the source has no video API or no such channel
/// * 400 if the id is invalid for the source
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channel_endpoint(
    query: web::Query<ChannelQuery>,
    media_apis: MediaApis,
) -> Result<Json<ApiChannel>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;

    api.channel(&id)
        .await
        .map_err(error)?
        .map(|channel| Json(channel.into()))
        .ok_or_else(|| ErrorNotFound(format!("Channel '{id}' not found")))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channels",
        description = "Get the channels in a source's library",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("apiSource" = String, Query, description = "The source"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses((status = 200, description = "A page of channels", body = Value))
    )
)]
#[route("/channels", method = "GET")]
/// Lists the channels in a source's library (such as subscriptions).
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source keeps no library
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channels_endpoint(
    query: web::Query<LibraryQuery>,
    media_apis: MediaApis,
) -> Result<Json<Page<ApiChannel>>> {
    let (_, api) = video_api(&media_apis, &query.api_source)?;

    let channels = api
        .channels(
            Some(query.offset.unwrap_or(0)),
            Some(query.limit.unwrap_or(DEFAULT_LIMIT)),
        )
        .await
        .map_err(error)?;

    Ok(page(channels, ApiChannel::from))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        post,
        path = "/channel",
        description = "Add a channel to a source's library",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
        ),
        responses((status = 204, description = "Added"))
    )
)]
#[route("/channel", method = "POST")]
/// Adds a channel to a source's library.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source keeps no library, or the id is invalid
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn add_channel_endpoint(
    query: web::Query<ChannelQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;

    api.add_channel(&id).await.map_err(error)?;

    Ok(HttpResponse::NoContent().finish())
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        delete,
        path = "/channel",
        description = "Remove a channel from a source's library",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
        ),
        responses((status = 204, description = "Removed"))
    )
)]
#[route("/channel", method = "DELETE")]
/// Removes a channel from a source's library.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source keeps no library, or the id is invalid
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn remove_channel_endpoint(
    query: web::Query<ChannelQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;

    api.remove_channel(&id).await.map_err(error)?;

    Ok(HttpResponse::NoContent().finish())
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channel/videos",
        description = "Get a channel's videos, newest first",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses((status = 200, description = "A page of videos", body = Value))
    )
)]
#[route("/channel/videos", method = "GET")]
/// Lists a channel's videos, newest first.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the id is invalid for the source
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channel_videos_endpoint(
    query: web::Query<ChannelPageQuery>,
    media_apis: MediaApis,
) -> Result<Json<Page<ApiVideo>>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;

    let videos = api
        .channel_videos(
            &id,
            Some(query.offset.unwrap_or(0)),
            Some(query.limit.unwrap_or(DEFAULT_LIMIT)),
        )
        .await
        .map_err(error)?;

    Ok(page(videos, ApiVideo::from))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channel/playlists",
        description = "Get a channel's playlists",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses((status = 200, description = "A page of video playlists", body = Value))
    )
)]
#[route("/channel/playlists", method = "GET")]
/// Lists a channel's playlists.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source doesn't list channels' playlists, or the id is invalid
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channel_playlists_endpoint(
    query: web::Query<ChannelPageQuery>,
    media_apis: MediaApis,
) -> Result<Json<Page<ApiVideoPlaylist>>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;

    let playlists = api
        .channel_playlists(
            &id,
            Some(query.offset.unwrap_or(0)),
            Some(query.limit.unwrap_or(DEFAULT_LIMIT)),
        )
        .await
        .map_err(error)?;

    Ok(page(playlists, ApiVideoPlaylist::from))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channel/tabs",
        description = "Get what a channel's page can show: its tabs, and whether it can be \
            searched and has an about",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
        ),
        responses((status = 200, description = "The channel's tabs", body = ChannelTabs))
    )
)]
#[route("/channel/tabs", method = "GET")]
/// Gets what a channel's page can show: its tabs, in order, and whether it
/// can be searched and has an about.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the id is invalid for the source
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channel_tabs_endpoint(
    query: web::Query<ChannelQuery>,
    media_apis: MediaApis,
) -> Result<Json<ChannelTabs>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;

    Ok(Json(api.channel_tabs(&id).await.map_err(error)?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channel/tab",
        description = "Get a page of a channel's tab: its videos, playlists, or channels, \
            sorted as asked",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
            ("tab" = ChannelTab, Query, description = "The tab"),
            ("sort" = Option<ChannelSort>, Query, description = "How it's sorted (the tab's own order when not given)"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses((status = 200, description = "A page of the tab's items", body = Value))
    )
)]
#[route("/channel/tab", method = "GET")]
/// Lists a page of a channel's tab, sorted as `sort` says.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the id, tab, or sort is invalid, or the source doesn't have the
///   tab or can't sort it so
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channel_tab_endpoint(
    query: web::Query<ChannelTabQuery>,
    media_apis: MediaApis,
) -> Result<Json<Page<ApiChannelItem>>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;
    let tab = parse_tab(&query.tab)?;
    let sort = parse_sort(query.sort.as_deref())?;

    let items = api
        .channel_tab_items(
            &id,
            tab,
            sort,
            Some(query.offset.unwrap_or(0)),
            Some(query.limit.unwrap_or(DEFAULT_LIMIT)),
        )
        .await
        .map_err(error)?;

    Ok(page(items, ApiChannelItem::from))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channel/sorts",
        description = "Get the orders a channel's tab can be sorted in",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
            ("tab" = ChannelTab, Query, description = "The tab"),
        ),
        responses((status = 200, description = "The tab's sorts", body = Vec<ChannelSort>))
    )
)]
#[route("/channel/sorts", method = "GET")]
/// Gets the orders a channel's tab can be sorted in (none when only its
/// own).
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the id or tab is invalid
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channel_sorts_endpoint(
    query: web::Query<ChannelSortsQuery>,
    media_apis: MediaApis,
) -> Result<Json<Vec<ChannelSort>>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;
    let tab = parse_tab(&query.tab)?;

    Ok(Json(api.channel_sorts(&id, tab).await.map_err(error)?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channel/shelves",
        description = "Get the shelves of a channel's home page",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
        ),
        responses((status = 200, description = "The shelves", body = Vec<ApiChannelShelf>))
    )
)]
#[route("/channel/shelves", method = "GET")]
/// Gets the shelves of a channel's home page.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the id is invalid, or the source has no channel home pages
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channel_shelves_endpoint(
    query: web::Query<ChannelQuery>,
    media_apis: MediaApis,
) -> Result<Json<Vec<ApiChannelShelf>>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;

    Ok(Json(
        api.channel_shelves(&id)
            .await
            .map_err(error)?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channel/search",
        description = "Search a channel's videos",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
            ("query" = String, Query, description = "What to search for"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses((status = 200, description = "A page of what it finds", body = Value))
    )
)]
#[route("/channel/search", method = "GET")]
/// Searches a channel's videos: a page of what it finds.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the id is invalid, the query blank, or the source can't search
///   channels
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channel_search_endpoint(
    query: web::Query<ChannelSearchQuery>,
    media_apis: MediaApis,
) -> Result<Json<Page<ApiChannelItem>>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;
    let search = query.query.trim();
    if search.is_empty() {
        return Err(ErrorBadRequest("Invalid query: it's blank"));
    }

    let items = api
        .channel_search(
            &id,
            search,
            Some(query.offset.unwrap_or(0)),
            Some(query.limit.unwrap_or(DEFAULT_LIMIT)),
        )
        .await
        .map_err(error)?;

    Ok(page(items, ApiChannelItem::from))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/channel/about",
        description = "Get what a channel's about says: its description, links, when it \
            joined, its views, videos, and subscribers, and its banner",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id"),
            ("apiSource" = String, Query, description = "The channel's source"),
        ),
        responses((status = 200, description = "The channel's about", body = ChannelAbout))
    )
)]
#[route("/channel/about", method = "GET")]
/// Gets what a channel's about says.
///
/// # Errors
///
/// * 404 if the source has no video API or no such channel
/// * 400 if the id is invalid for the source
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn channel_about_endpoint(
    query: web::Query<ChannelQuery>,
    media_apis: MediaApis,
) -> Result<Json<ChannelAbout>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.channel_id, &source, "channelId")?;

    api.channel_about(&id)
        .await
        .map_err(error)?
        .map(Json)
        .ok_or_else(|| ErrorNotFound(format!("Channel '{id}' not found")))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/playlist",
        description = "Get a video playlist",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = String, Query, description = "The playlist's id"),
            ("apiSource" = String, Query, description = "The playlist's source"),
        ),
        responses((status = 200, description = "The playlist", body = ApiVideoPlaylist))
    )
)]
#[route("/playlist", method = "GET")]
/// Gets a video playlist.
///
/// # Errors
///
/// * 404 if the source has no video API or no such playlist
/// * 400 if the id is invalid for the source
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn playlist_endpoint(
    query: web::Query<PlaylistQuery>,
    media_apis: MediaApis,
) -> Result<Json<ApiVideoPlaylist>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.playlist_id, &source, "playlistId")?;

    api.video_playlist(&id)
        .await
        .map_err(error)?
        .map(|playlist| Json(playlist.into()))
        .ok_or_else(|| ErrorNotFound(format!("Playlist '{id}' not found")))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/playlists",
        description = "Get the video playlists in a source's library",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("apiSource" = String, Query, description = "The source"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses((status = 200, description = "A page of video playlists", body = Value))
    )
)]
#[route("/playlists", method = "GET")]
/// Lists the video playlists in a source's library.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source keeps no library
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn playlists_endpoint(
    query: web::Query<LibraryQuery>,
    media_apis: MediaApis,
) -> Result<Json<Page<ApiVideoPlaylist>>> {
    let (_, api) = video_api(&media_apis, &query.api_source)?;

    let playlists = api
        .video_playlists(
            Some(query.offset.unwrap_or(0)),
            Some(query.limit.unwrap_or(DEFAULT_LIMIT)),
        )
        .await
        .map_err(error)?;

    Ok(page(playlists, ApiVideoPlaylist::from))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        post,
        path = "/playlist",
        description = "Add a video playlist to a source's library",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = String, Query, description = "The playlist's id"),
            ("apiSource" = String, Query, description = "The playlist's source"),
        ),
        responses((status = 204, description = "Added"))
    )
)]
#[route("/playlist", method = "POST")]
/// Adds a video playlist to a source's library.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source keeps no library, or the id is invalid
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn add_playlist_endpoint(
    query: web::Query<PlaylistQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.playlist_id, &source, "playlistId")?;

    api.add_video_playlist(&id).await.map_err(error)?;

    Ok(HttpResponse::NoContent().finish())
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        delete,
        path = "/playlist",
        description = "Remove a video playlist from a source's library",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = String, Query, description = "The playlist's id"),
            ("apiSource" = String, Query, description = "The playlist's source"),
        ),
        responses((status = 204, description = "Removed"))
    )
)]
#[route("/playlist", method = "DELETE")]
/// Removes a video playlist from a source's library.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the source keeps no library, or the id is invalid
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn remove_playlist_endpoint(
    query: web::Query<PlaylistQuery>,
    media_apis: MediaApis,
) -> Result<HttpResponse> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.playlist_id, &source, "playlistId")?;

    api.remove_video_playlist(&id).await.map_err(error)?;

    Ok(HttpResponse::NoContent().finish())
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["VideoApi"],
        get,
        path = "/playlist/videos",
        description = "Get a video playlist's videos, in its order",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = String, Query, description = "The playlist's id"),
            ("apiSource" = String, Query, description = "The playlist's source"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses((status = 200, description = "A page of videos", body = Value))
    )
)]
#[route("/playlist/videos", method = "GET")]
/// Lists a video playlist's videos, in the playlist's order.
///
/// # Errors
///
/// * 404 if the source has no video API
/// * 400 if the id is invalid for the source
/// * 401 if the source needs signing in
/// * 500 if the source fails
pub async fn playlist_videos_endpoint(
    query: web::Query<PlaylistPageQuery>,
    media_apis: MediaApis,
) -> Result<Json<Page<ApiVideo>>> {
    let (source, api) = video_api(&media_apis, &query.api_source)?;
    let id = parse_id(&query.playlist_id, &source, "playlistId")?;

    let videos = api
        .video_playlist_items(
            &id,
            Some(query.offset.unwrap_or(0)),
            Some(query.limit.unwrap_or(DEFAULT_LIMIT)),
        )
        .await
        .map_err(error)?;

    Ok(page(videos, ApiVideo::from))
}

#[cfg(test)]
mod tests {
    use actix_web::http::StatusCode;
    use moosicbox_music_models::ApiSource;
    use pretty_assertions::assert_eq;

    use super::error;

    fn status(e: moosicbox_video_api::Error) -> StatusCode {
        error(e).as_response_error().status_code()
    }

    #[test_log::test]
    fn video_api_errors_become_http_statuses() {
        assert_eq!(
            status(moosicbox_video_api::Error::UnsupportedAction("videos")),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status(moosicbox_video_api::Error::Unauthorized),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(moosicbox_video_api::Error::Auth(
                moosicbox_api_auth::Error::Unauthorized
            )),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(moosicbox_video_api::Error::VideoApiNotFound(
                ApiSource::library()
            )),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(moosicbox_video_api::Error::Auth(
                moosicbox_api_auth::Error::MissingHandler("x")
            )),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            status(moosicbox_video_api::Error::Other(Box::new(
                std::io::Error::other("down")
            ))),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
