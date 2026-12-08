//! Videos, channels and video playlists from the server's video sources.
//!
//! They live on the server (`/video-api/...`): these functions fetch them for
//! the pages and actions that need them, and these routes render the video,
//! channel and video playlist pages, which are laid out like album, artist
//! and album pages.
//!
//! A video's chapters come with its page, not with the lists it's played
//! from, so the app remembers the chapters of the videos whose pages it
//! fetched ([`remember_chapters`]), and fetches the page of a video that
//! starts playing without them ([`load_chapters`]): the player shows the
//! chapter it's in either way ([`with_known_chapters`]).

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{LazyLock, Mutex, PoisonError},
};

use hyperchad::{
    renderer::{Content, View},
    router::RouteRequest,
};
use moosicbox_app_native_ui::{
    ActionVideos, channels,
    formatting::format_stream_quality,
    media,
    video_library::{VideoLibraryKind, video_library_button},
    video_page, video_playlists,
};
use moosicbox_media_models::{ApiMediaItem, MediaRef, Playable as _, StreamFormat};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use moosicbox_video_models::{
    Chapter,
    api::{ApiChannel, ApiVideo, ApiVideoPage, ApiVideoPlaylist},
};
use switchy::http::models::Method;

use crate::{
    STATE, convert_state,
    routes::{CLIENT, ForServer as _, RouteError, server_host, server_json, server_ok, titled},
};

/// How many items to ask the server for at once.
const PAGE_LIMIT: u32 = 100;

/// The most videos of a playlist to load: more than anyone queues at once.
const MAX_PLAYLIST_VIDEOS: u32 = 2000;

/// How many ids one batch lookup asks for, so its URL stays short.
const LOOKUP_BATCH: usize = 100;

/// The videos a play or queue action acts on: the ones it carries, else
/// the ones its ids name, looked up at once ([`fetch_videos`]).
///
/// # Errors
///
/// * See [`fetch_videos`]
pub async fn action_videos(videos: &ActionVideos) -> Result<Vec<ApiVideo>, RouteError> {
    match videos {
        ActionVideos::Videos { videos } => Ok(videos.clone()),
        ActionVideos::Ids {
            video_ids,
            api_source,
        } => fetch_videos(api_source, video_ids).await,
    }
}

/// Fetches the videos with `ids` from `source`, in that order, in one
/// request (`/video-api/videos?videoIds=`, a batch lookup every source
/// answers) per [`LOOKUP_BATCH`] ids.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response, or
///   doesn't have one of the videos
pub async fn fetch_videos(source: &ApiSource, ids: &[Id]) -> Result<Vec<ApiVideo>, RouteError> {
    let host = server_host().await?;
    let mut videos = Vec::with_capacity(ids.len());
    for batch in ids.chunks(LOOKUP_BATCH) {
        let joined = batch
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let page: Page<ApiVideo> = server_json(
            CLIENT
                .get(&format!("{host}/video-api/videos"))
                .query_param("videoIds", &joined)
                .query_param("apiSource", source.as_ref()),
        )
        .await?;
        videos.extend(page.into_items());
    }
    let missing = ids
        .iter()
        .filter(|id| !videos.iter().any(|video| video.video_id == **id))
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(RouteError::RouteFailed(
            format!("{source} has no video {}", missing.join(", ")).into(),
        ));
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

/// Fetches what the page of the video with `id` from `source` shows.
///
/// That's the video in full (with its chapters), its channel's subscriber
/// count, and related videos. Its chapters are remembered
/// ([`remember_chapters`]).
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response, such
///   as when there's no such video
pub async fn fetch_video_page(source: &ApiSource, id: &Id) -> Result<ApiVideoPage, RouteError> {
    let host = server_host().await?;
    let page: ApiVideoPage = server_json(
        CLIENT
            .get(&format!("{host}/video-api/video/page"))
            .query_param("videoId", &id.to_string())
            .query_param("apiSource", source.as_ref()),
    )
    .await?;
    remember_chapters(&page.video);
    Ok(page)
}

/// The most videos whose chapters are remembered: the oldest is forgotten
/// first.
const REMEMBERED_CHAPTERS: usize = 256;

/// The chapters of the videos whose pages were fetched, oldest first
/// (empty for a video without any).
#[derive(Default)]
struct KnownChapters {
    chapters: BTreeMap<MediaRef, Vec<Chapter>>,
    order: VecDeque<MediaRef>,
}

impl KnownChapters {
    /// Remembers `chapters` as `video`'s, forgetting the oldest video's
    /// when there are too many.
    fn insert(&mut self, video: MediaRef, chapters: Vec<Chapter>) {
        if self.chapters.insert(video.clone(), chapters).is_none() {
            self.order.push_back(video);
        }
        while self.order.len() > REMEMBERED_CHAPTERS {
            if let Some(oldest) = self.order.pop_front() {
                self.chapters.remove(&oldest);
            }
        }
    }
}

static KNOWN_CHAPTERS: LazyLock<Mutex<KnownChapters>> = LazyLock::new(Mutex::default);

/// Remembers `video`'s chapters (none, when it has none), so the player
/// shows the chapter it's in however it was queued.
pub fn remember_chapters(video: &ApiVideo) {
    KNOWN_CHAPTERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(video.media_ref(), video.chapters.clone());
}

/// Claims fetching `video`'s chapters: answers `false` when they're known
/// (it has some, or its page was fetched or is being fetched), else marks
/// them known as none until its page answers, so it's fetched once however
/// many updates ask at the same time.
fn claim_chapters(video: &ApiVideo) -> bool {
    if !video.chapters.is_empty() {
        return false;
    }
    let mut known = KNOWN_CHAPTERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if known.chapters.contains_key(&video.media_ref()) {
        return false;
    }
    known.insert(video.media_ref(), vec![]);
    true
}

/// `items` with the chapters remembered for the videos that came without
/// theirs.
#[must_use]
pub fn with_known_chapters(mut items: Vec<ApiMediaItem>) -> Vec<ApiMediaItem> {
    let known = KNOWN_CHAPTERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    for item in &mut items {
        if let ApiMediaItem::Video(video) = item
            && video.chapters.is_empty()
            && let Some(chapters) = known.chapters.get(&video.media_ref())
        {
            video.chapters.clone_from(chapters);
        }
    }
    items
}

/// Fetches the chapters of `video`, playing without them, once: from its
/// page. Answers whether it has some (the player then shows them).
pub async fn load_chapters(video: &ApiVideo) -> bool {
    if !claim_chapters(video) {
        return false;
    }
    match fetch_video_page(&video.api_source, &video.video_id).await {
        Ok(page) => !page.video.chapters.is_empty(),
        Err(e) => {
            log::debug!(
                "load_chapters: no page for {} video {}: {e:?}",
                video.api_source,
                video.video_id
            );
            false
        }
    }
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
        let page = fetch_video_playlist_page(&host, source, id, offset, PAGE_LIMIT).await?;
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

/// The page a request asks for: its `offset` (0 when not given) and
/// `limit` (`default` when not given), at most [`PAGE_LIMIT`].
fn page_params(req: &RouteRequest, default: u32) -> Result<(u32, u32), RouteError> {
    let number = |name| req.query.get(name).map(|x| x.parse::<u32>()).transpose();
    Ok((
        number("offset")?.unwrap_or(0),
        number("limit")?.unwrap_or(default).clamp(1, PAGE_LIMIT),
    ))
}

/// Fetches the page of `kind` (`videos` or `playlists`) of the channel with
/// `id` from `source` at `offset`, of at most `limit` items. A source that
/// doesn't list channels' playlists has none.
async fn fetch_channel_page<T: serde::de::DeserializeOwned>(
    source: &ApiSource,
    id: &str,
    kind: &str,
    offset: u32,
    limit: u32,
) -> Result<Page<T>, RouteError> {
    let host = server_host().await?;
    let response = CLIENT
        .get(&format!("{host}/video-api/channel/{kind}"))
        .query_param("channelId", id)
        .query_param("apiSource", source.as_ref())
        .query_param("offset", &offset.to_string())
        .query_param("limit", &limit.to_string())
        .for_server()
        .send()
        .await?;
    if !response.status().is_success() {
        log::debug!(
            "fetch_channel_page: no {kind} from {source}: {}",
            response.status()
        );
        return Ok(Page::WithHasMore {
            items: vec![],
            offset,
            limit,
            has_more: false,
        });
    }
    Ok(response.json().await?)
}

/// Fetches the page of the videos of the video playlist with `id` from
/// `source` at `offset`, of at most `limit` videos.
async fn fetch_video_playlist_page(
    host: &str,
    source: &ApiSource,
    id: &Id,
    offset: u32,
    limit: u32,
) -> Result<Page<ApiVideo>, RouteError> {
    server_json(
        CLIENT
            .get(&format!("{host}/video-api/playlist/videos"))
            .query_param("playlistId", &id.to_string())
            .query_param("apiSource", source.as_ref())
            .query_param("offset", &offset.to_string())
            .query_param("limit", &limit.to_string()),
    )
    .await
}

/// Handles a video's page: the video `videoId` from `source`, with its
/// chapters and the videos related to it.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `videoId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::ParseInt`] if `videoId` isn't a library id
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response, such
///   as when there's no such video
pub async fn video_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let source = source_param(&req)?;
    let id = Id::try_from_str(param(&req, "videoId")?, &source)?;
    let page = fetch_video_page(&source, &id).await?;
    let liked = liked_items("video_route").await.contains(&page.video);
    let autoplay_related = STATE.autoplay_related().await.unwrap_or_else(|e| {
        log::warn!("video_route: couldn't read the autoplay setting: {e:?}");
        false
    });

    Ok(titled(
        video_page::video_page(
            &convert_state(&STATE).await,
            &host,
            &page,
            liked,
            autoplay_related,
        ),
        &page.video.title,
    ))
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
        channels::channel(&convert_state(&STATE).await, &host, &channel),
        &channel.title,
    ))
}

/// Handles a page of a channel page's videos section, for the channel
/// `channelId` from `source`, at `offset`, of at most `limit` videos.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `channelId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::ParseInt`] if `channelId` isn't a library id, or a page
///   number is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
pub async fn channel_videos_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let source = source_param(&req)?;
    let id = Id::try_from_str(param(&req, "channelId")?, &source)?;
    let (offset, limit) = page_params(&req, channels::CHANNEL_PAGE_SIZE)?;
    let videos =
        fetch_channel_page::<ApiVideo>(&source, &id.to_string(), "videos", offset, limit).await?;

    Ok(channels::channel_videos(&host, &id, &source, &videos).into())
}

/// Handles a page of a channel page's playlists section, for the channel
/// `channelId` from `source`, at `offset`, of at most `limit` playlists. A
/// source that doesn't list channels' playlists has none to show.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `channelId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::ParseInt`] if `channelId` isn't a library id, or a page
///   number is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
pub async fn channel_playlists_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let source = source_param(&req)?;
    let id = Id::try_from_str(param(&req, "channelId")?, &source)?;
    let (offset, limit) = page_params(&req, channels::CHANNEL_PAGE_SIZE)?;
    let playlists = fetch_channel_page::<ApiVideoPlaylist>(
        &source,
        &id.to_string(),
        "playlists",
        offset,
        limit,
    )
    .await?;

    Ok(channels::channel_playlists(&host, &id, &source, &playlists).into())
}

/// Handles what a video plays as, like "`YouTube` Opus 160k".
///
/// That's the format of the stream the video `videoId` from `source` plays
/// from, named after the `origin` source its stream comes from (none for a
/// local file). A video whose stream can't be told is just a video.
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

/// The liked items, or none when they can't be loaded (`context` says what
/// for, in the log).
async fn liked_items(context: &str) -> moosicbox_app_native_ui::playlists::LikedItems {
    crate::playlists::fetch_liked_items()
        .await
        .unwrap_or_else(|e| {
            log::warn!("{context}: couldn't load the liked items: {e:?}");
            moosicbox_app_native_ui::playlists::LikedItems::default()
        })
}

/// Handles a video playlist's page: the playlist `playlistId` from `source`,
/// with the first page of its videos.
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
    let videos = fetch_video_playlist_page(
        &host,
        &source,
        &playlist.playlist_id,
        0,
        video_playlists::VIDEO_PLAYLIST_PAGE_SIZE,
    )
    .await?;
    let liked = liked_items("video_playlist_route").await;

    Ok(titled(
        video_playlists::video_playlist(
            &convert_state(&STATE).await,
            &host,
            &playlist,
            &videos,
            &liked,
        ),
        &playlist.title,
    ))
}

/// Handles a page of a video playlist's rows: the videos of the playlist
/// `playlistId` from `source` at `offset`, of at most `limit` videos.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `playlistId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::ParseInt`] if `playlistId` isn't a library id, or a page
///   number is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn video_playlist_videos_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let source = source_param(&req)?;
    let id = Id::try_from_str(param(&req, "playlistId")?, &source)?;
    let (offset, limit) = page_params(&req, video_playlists::VIDEO_PLAYLIST_PAGE_SIZE)?;
    let videos = fetch_video_playlist_page(&host, &source, &id, offset, limit).await?;
    let liked = liked_items("video_playlist_videos_route").await;
    // The rows are in the playlist's page; only its id and source matter
    let playlist = ApiVideoPlaylist {
        playlist_id: id,
        api_source: source,
        ..ApiVideoPlaylist::default()
    };

    Ok(video_playlists::video_playlist_rows(&host, &playlist, &videos, &liked).into())
}

/// Handles adding (`POST`) the `kind` item `id` from `source` to the
/// library, or removing it (`DELETE`), answering with the button that does
/// the other, in place of any on the page.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST or
///   DELETE
/// * [`RouteError::MissingQueryParam`] if `kind`, `source` or `id` is missing
/// * [`RouteError::StrumParse`] if `kind` isn't a video library kind
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn video_library_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post | Method::Delete) {
        return Err(RouteError::UnsupportedMethod);
    }
    let in_library = matches!(req.method, Method::Post);
    let kind = param(&req, "kind")?.parse::<VideoLibraryKind>()?;
    let source = source_param(&req)?;
    let id = param(&req, "id")?;
    let host = server_host().await?;

    server_ok(
        CLIENT
            .request(req.method, &format!("{host}/video-api/{}", kind.endpoint()))
            .query_param(kind.id_param(), id)
            .query_param("apiSource", source.as_ref()),
    )
    .await?;

    let id = Id::try_from_str(id, &source)?;
    Ok(Content::builder()
        .with_fragments(video_library_button(kind, &source, &id, in_library))
        .build())
}
