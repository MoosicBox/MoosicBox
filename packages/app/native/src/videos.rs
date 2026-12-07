//! Videos, channels and video playlists from the server's video sources.
//!
//! They live on the server (`/video-api/...`): these functions fetch them for
//! the pages and actions that need them, and these routes render the channel
//! and video playlist pages, which are laid out like artist and album pages.

use hyperchad::{renderer::View, router::RouteRequest};
use moosicbox_app_native_ui::{
    channels, formatting::format_stream_quality, media, video_playlists,
};
use moosicbox_media_models::{ApiMediaItem, StreamFormat};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use moosicbox_video_models::api::{ApiChannel, ApiVideo, ApiVideoPlaylist};
use switchy::http::models::Method;

use crate::{
    STATE, convert_state,
    routes::{CLIENT, ForServer as _, RouteError, server_host, server_json, titled},
};

/// How many items to ask the server for at once.
const PAGE_LIMIT: u32 = 100;

/// The most videos of a playlist to load: more than anyone queues at once.
const MAX_PLAYLIST_VIDEOS: u32 = 2000;

/// Fetches the videos with `ids` from `source`, in that order.
///
/// Each is fetched by its id: listing videos by ids is the user's library
/// on a source, which not every source keeps.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response, such
///   as when there's no such video
pub async fn fetch_videos(source: &ApiSource, ids: &[Id]) -> Result<Vec<ApiVideo>, RouteError> {
    let mut videos = Vec::with_capacity(ids.len());
    for id in ids {
        videos.push(fetch_video(source, id).await?);
    }
    Ok(videos)
}

/// Fetches the video with `id` from `source`.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response, such
///   as when there's no such video
pub async fn fetch_video(source: &ApiSource, id: &Id) -> Result<ApiVideo, RouteError> {
    let host = server_host().await?;
    server_json(
        CLIENT
            .get(&format!("{host}/video-api/video"))
            .query_param("videoId", &id.to_string())
            .query_param("apiSource", source.as_ref()),
    )
    .await
}

/// Fetches the channel with `id` from `source`.
async fn fetch_channel(host: &str, source: &ApiSource, id: &str) -> Result<ApiChannel, RouteError> {
    server_json(
        CLIENT
            .get(&format!("{host}/video-api/channel"))
            .query_param("channelId", id)
            .query_param("apiSource", source.as_ref()),
    )
    .await
}

/// Fetches the latest videos of the channel with `id` from `source`, newest
/// first.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch_channel_videos(
    source: &ApiSource,
    id: &Id,
) -> Result<Vec<ApiVideo>, RouteError> {
    let host = server_host().await?;
    let page: Page<ApiVideo> = server_json(
        CLIENT
            .get(&format!("{host}/video-api/channel/videos"))
            .query_param("channelId", &id.to_string())
            .query_param("apiSource", source.as_ref())
            .query_param("limit", &PAGE_LIMIT.to_string()),
    )
    .await?;

    Ok(page.into_items())
}

/// Fetches the video playlist with `id` from `source`.
async fn fetch_video_playlist(
    host: &str,
    source: &ApiSource,
    id: &str,
) -> Result<ApiVideoPlaylist, RouteError> {
    server_json(
        CLIENT
            .get(&format!("{host}/video-api/playlist"))
            .query_param("playlistId", id)
            .query_param("apiSource", source.as_ref()),
    )
    .await
}

/// Fetches the videos of the video playlist with `id` from `source`, in
/// order, page by page (up to [`MAX_PLAYLIST_VIDEOS`]).
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch_video_playlist_videos(
    source: &ApiSource,
    id: &Id,
) -> Result<Vec<ApiVideo>, RouteError> {
    let host = server_host().await?;
    let mut videos = vec![];

    loop {
        let offset = u32::try_from(videos.len()).unwrap_or(u32::MAX);
        let page: Page<ApiVideo> = server_json(
            CLIENT
                .get(&format!("{host}/video-api/playlist/videos"))
                .query_param("playlistId", &id.to_string())
                .query_param("apiSource", source.as_ref())
                .query_param("offset", &offset.to_string())
                .query_param("limit", &PAGE_LIMIT.to_string()),
        )
        .await?;
        let more = page.has_more();
        let items = page.into_items();
        let empty = items.is_empty();
        videos.extend(items);

        if !more || empty || videos.len() >= MAX_PLAYLIST_VIDEOS as usize {
            break;
        }
    }

    Ok(videos)
}

/// `videos` as queue items.
#[must_use]
pub fn items(videos: Vec<ApiVideo>) -> Vec<ApiMediaItem> {
    videos.into_iter().map(Into::into).collect()
}

/// The `source` query parameter, parsed.
fn source_param(req: &RouteRequest) -> Result<ApiSource, RouteError> {
    let source = req
        .query
        .get("source")
        .ok_or(RouteError::MissingQueryParam("source"))?;
    Ok(ApiSource::try_from(source.as_str())?)
}

/// A required query parameter.
fn param<'a>(req: &'a RouteRequest, name: &'static str) -> Result<&'a str, RouteError> {
    req.query
        .get(name)
        .map(String::as_str)
        .ok_or(RouteError::MissingQueryParam(name))
}

/// Handles a channel's page: the channel `channelId` from `source`.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `channelId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn channel_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let source = source_param(&req)?;
    let id = param(&req, "channelId")?;
    let channel = fetch_channel(&host, &source, id).await?;

    Ok(titled(
        channels::channel(&convert_state(&STATE).await, &channel),
        &channel.title,
    ))
}

/// Handles a channel page's videos section, for the channel `channelId`
/// from `source`.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `channelId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::ParseInt`] if `channelId` isn't a library id
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn channel_videos_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let source = source_param(&req)?;
    let id = Id::try_from_str(param(&req, "channelId")?, &source)?;
    let videos = fetch_channel_videos(&source, &id).await?;

    Ok(channels::channel_videos(&videos).into())
}

/// Handles a channel page's playlists section, for the channel `channelId`
/// from `source`. A source that doesn't list channels' playlists has none to
/// show.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `channelId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
pub async fn channel_playlists_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let source = source_param(&req)?;
    let id = param(&req, "channelId")?;
    let response = CLIENT
        .get(&format!("{host}/video-api/channel/playlists"))
        .query_param("channelId", id)
        .query_param("apiSource", source.as_ref())
        .query_param("limit", &PAGE_LIMIT.to_string())
        .for_server()
        .send()
        .await?;
    let playlists: Vec<ApiVideoPlaylist> = if response.status().is_success() {
        let page: Page<ApiVideoPlaylist> = response.json().await?;
        page.into_items()
    } else {
        log::debug!(
            "channel_playlists_route: no playlists from {source}: {}",
            response.status()
        );
        vec![]
    };

    Ok(channels::channel_playlists(&playlists).into())
}

/// Handles what a video plays as, like "YouTube Opus 160k": the format of
/// the stream the video `videoId` from `source` plays from, named after the
/// `origin` source its stream comes from (none for a local file). A video
/// whose stream can't be told is just a video.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `videoId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` or `origin` is not a
///   known source
/// * [`RouteError::MissingConnection`] if no server connection is configured
pub async fn video_quality_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let source = source_param(&req)?;
    let id = param(&req, "videoId")?;
    let origin = req
        .query
        .get("origin")
        .map(|origin| ApiSource::try_from(origin.as_str()))
        .transpose()?;
    let host = server_host().await?;

    let format: Result<StreamFormat, _> = server_json(
        CLIENT
            .get(&format!("{host}/video-api/video/stream-format"))
            .query_param("videoId", id)
            .query_param("apiSource", source.as_ref()),
    )
    .await;
    let quality = match format {
        Ok(format) => Some(format_stream_quality(origin.as_ref(), &format)),
        Err(e) => {
            log::debug!("video_quality_route: no stream format for {source} video {id}: {e:?}");
            None
        }
    };

    Ok(media::video_quality(quality.as_deref()).into())
}

/// Handles a video playlist's page: the playlist `playlistId` from `source`.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `playlistId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn video_playlist_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let source = source_param(&req)?;
    let id = param(&req, "playlistId")?;
    let playlist = fetch_video_playlist(&host, &source, id).await?;
    let videos = fetch_video_playlist_videos(&source, &playlist.playlist_id).await?;
    let liked = crate::playlists::fetch_liked_items()
        .await
        .unwrap_or_else(|e| {
            log::warn!("video_playlist_route: couldn't load the liked items: {e:?}");
            moosicbox_app_native_ui::playlists::LikedItems::default()
        });

    Ok(titled(
        video_playlists::video_playlist(&convert_state(&STATE).await, &playlist, &videos, &liked),
        &playlist.title,
    ))
}
