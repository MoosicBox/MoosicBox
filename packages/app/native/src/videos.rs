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
    ActionVideos,
    channels::{self, ChannelPage, ChannelSection},
    downloads,
    formatting::format_stream_quality,
    media,
    video_library::{self, LibraryVideosFilter, VideoLibraryKind, video_library_button},
    video_page, video_playlists,
};
use moosicbox_media_models::{ApiMediaItem, MediaRef, Playable as _, StreamFormat};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use moosicbox_video_models::{
    ChannelAbout, ChannelSort, ChannelTab, ChannelTabs, Chapter,
    api::{ApiChannel, ApiChannelItem, ApiChannelShelf, ApiVideo, ApiVideoPage, ApiVideoPlaylist},
};
use switchy::http::models::Method;

use crate::{
    STATE, convert_state,
    routes::{CLIENT, RouteError, server_host, server_json, server_ok, titled},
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

/// Fetches the page of the channel's `tab` (the channel with `id` from
/// `source`) sorted as `sort` says, at `offset`, of at most `limit` items.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response, such
///   as when the source doesn't have the tab or can't sort it so
pub async fn fetch_channel_tab(
    source: &ApiSource,
    id: &Id,
    tab: ChannelTab,
    sort: Option<ChannelSort>,
    offset: u32,
    limit: u32,
) -> Result<Page<ApiChannelItem>, RouteError> {
    let host = server_host().await?;
    let mut request = CLIENT
        .get(&format!("{host}/video-api/channel/tab"))
        .query_param("channelId", &id.to_string())
        .query_param("apiSource", source.as_ref())
        .query_param("tab", tab.as_str())
        .query_param("offset", &offset.to_string())
        .query_param("limit", &limit.to_string());
    if let Some(sort) = sort {
        request = request.query_param("sort", sort.as_str());
    }
    server_json(request).await
}

/// Fetches the videos of a page of the channel's `tab`, and whether the tab
/// has more after them.
///
/// That's the page sorted as `sort` says, at `offset`, of at most `limit`
/// items (see [`fetch_channel_tab`]). A tab of playlists has no videos.
///
/// # Errors
///
/// * See [`fetch_channel_tab`]
pub async fn fetch_channel_tab_videos(
    source: &ApiSource,
    id: &Id,
    tab: ChannelTab,
    sort: Option<ChannelSort>,
    offset: u32,
    limit: u32,
) -> Result<(Vec<ApiVideo>, bool), RouteError> {
    let page = fetch_channel_tab(source, id, tab, sort, offset, limit).await?;
    let more = page.has_more() && !page.is_empty();
    let videos = page
        .into_items()
        .into_iter()
        .filter_map(|item| match item {
            ApiChannelItem::Video(video) => Some(video),
            ApiChannelItem::VideoPlaylist(_) | ApiChannelItem::Channel(_) => None,
        })
        .collect();
    Ok((videos, more))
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

/// The most videos of a channel's tab downloaded at once: walking a tab is
/// a page of a few dozen at a time, so its count is known in seconds.
const MAX_DOWNLOAD_ALL_CHANNEL_VIDEOS: usize = 500;

/// How long the videos counted to confirm downloading them all are kept for
/// the download that follows.
const COUNTED_DOWNLOAD_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// Videos counted to confirm downloading them all, and when.
struct CountedDownload {
    at: std::time::Instant,
    videos: CountedVideos,
}

/// The videos last counted to confirm downloading them all, by the query
/// naming them.
static COUNTED_DOWNLOADS: LazyLock<Mutex<BTreeMap<String, CountedDownload>>> =
    LazyLock::new(Mutex::default);

/// Every video of a video playlist, or of a channel's tab, downloaded at
/// once once confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadAll {
    /// The video playlist `id` of `source`.
    VideoPlaylist {
        /// Its source
        source: ApiSource,
        /// Its id there
        id: Id,
    },
    /// The channel `id`'s `tab` of `source`, sorted as `sort` says.
    ChannelTab {
        /// Its source
        source: ApiSource,
        /// The channel's id there
        id: Id,
        /// The tab
        tab: ChannelTab,
        /// How it's sorted
        sort: Option<ChannelSort>,
    },
}

/// The ids of the videos to download, and whether there are more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountedVideos {
    /// The videos' ids, in their list's order
    pub ids: Vec<Id>,
    /// Whether the list has more than these (more than are downloaded at
    /// once)
    pub more: bool,
}

impl DownloadAll {
    /// What a request names to download all of, from `source`: a video
    /// playlist (`videoPlaylistId`), or a channel's tab (`channelId`, `tab`,
    /// and `sort`). `None` when it names neither.
    ///
    /// # Errors
    ///
    /// * [`RouteError::MissingQueryParam`] if a `channelId` has no `tab`
    /// * [`RouteError::RouteFailed`] if the `tab` or `sort` isn't one
    /// * [`RouteError::ParseInt`] if an id isn't the source's
    pub fn from_request(
        req: &RouteRequest,
        source: &ApiSource,
    ) -> Result<Option<Self>, RouteError> {
        if let Some(id) = req.query.get("videoPlaylistId") {
            return Ok(Some(Self::VideoPlaylist {
                source: source.clone(),
                id: Id::try_from_str(id, source)?,
            }));
        }
        let Some(id) = req.query.get("channelId") else {
            return Ok(None);
        };
        let tab = param(req, "tab")?
            .parse::<ChannelTab>()
            .map_err(|e| RouteError::RouteFailed(e.into()))?;
        Ok(Some(Self::ChannelTab {
            source: source.clone(),
            id: Id::try_from_str(id, source)?,
            tab,
            sort: sort_param(req)?,
        }))
    }

    /// The query naming it to the download routes.
    #[must_use]
    pub fn query(&self) -> String {
        match self {
            Self::VideoPlaylist { source, id } => {
                downloads::video_playlist_download_query(id, source)
            }
            Self::ChannelTab {
                source,
                id,
                tab,
                sort,
            } => downloads::channel_tab_download_query(id, source, *tab, *sort),
        }
    }

    /// What it is, as a person names it: the playlist's title, or the
    /// channel's name and the tab (and its sort).
    ///
    /// # Errors
    ///
    /// * [`RouteError::MissingConnection`] if no server connection is
    ///   configured
    /// * [`RouteError::Reqwest`] if the request to the server fails
    /// * [`RouteError::RouteFailed`] if the server returns an error response
    pub async fn describe(&self) -> Result<String, RouteError> {
        let host = server_host().await?;
        Ok(match self {
            Self::VideoPlaylist { source, id } => {
                let playlist = fetch_video_playlist(&host, source, &id.to_string()).await?;
                format!("\u{201c}{}\u{201d}", playlist.title)
            }
            Self::ChannelTab {
                source,
                id,
                tab,
                sort,
            } => {
                let channel = fetch_channel(&host, source, &id.to_string()).await?;
                let sort = sort
                    .map(|sort| format!(" ({})", channels::sort_label(sort)))
                    .unwrap_or_default();
                format!(
                    "\u{201c}{}\u{201d}\u{2019}s {} tab{sort}",
                    channel.title,
                    channels::tab_label(*tab)
                )
            }
        })
    }

    /// Counts its videos, keeping them for the download a confirmation
    /// asks for ([`Self::take_video_ids`]).
    ///
    /// # Errors
    ///
    /// * [`RouteError::MissingConnection`] if no server connection is
    ///   configured
    /// * [`RouteError::Reqwest`] if a request to the server fails
    /// * [`RouteError::RouteFailed`] if the server returns an error response
    pub async fn video_ids(&self) -> Result<CountedVideos, RouteError> {
        let counted = match self {
            Self::VideoPlaylist { source, id } => {
                let videos = fetch_video_playlist_videos(source, id).await?;
                CountedVideos {
                    more: videos.len() >= MAX_PLAYLIST_VIDEOS as usize,
                    ids: videos.into_iter().map(|video| video.video_id).collect(),
                }
            }
            Self::ChannelTab {
                source,
                id,
                tab,
                sort,
            } => {
                let mut ids = vec![];
                let more = loop {
                    let offset = u32::try_from(ids.len()).unwrap_or(u32::MAX);
                    let (videos, more) =
                        fetch_channel_tab_videos(source, id, *tab, *sort, offset, PAGE_LIMIT)
                            .await?;
                    let empty = videos.is_empty();
                    ids.extend(videos.into_iter().map(|video| video.video_id));
                    if ids.len() >= MAX_DOWNLOAD_ALL_CHANNEL_VIDEOS {
                        let more = more || ids.len() > MAX_DOWNLOAD_ALL_CHANNEL_VIDEOS;
                        ids.truncate(MAX_DOWNLOAD_ALL_CHANNEL_VIDEOS);
                        break more;
                    }
                    if !more || empty {
                        break false;
                    }
                };
                CountedVideos { ids, more }
            }
        };
        COUNTED_DOWNLOADS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                self.query(),
                CountedDownload {
                    at: std::time::Instant::now(),
                    videos: counted.clone(),
                },
            );
        Ok(counted)
    }

    /// Its videos as last counted to confirm downloading them (within
    /// [`COUNTED_DOWNLOAD_TTL`]), else counted now (see
    /// [`Self::video_ids`]).
    ///
    /// # Errors
    ///
    /// * See [`Self::video_ids`]
    pub async fn take_video_ids(&self) -> Result<CountedVideos, RouteError> {
        let counted = COUNTED_DOWNLOADS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.query())
            .filter(|counted| counted.at.elapsed() < COUNTED_DOWNLOAD_TTL);
        if let Some(counted) = counted {
            return Ok(counted.videos);
        }
        let counted = self.video_ids().await?;
        // Counted for this download, not kept for another
        COUNTED_DOWNLOADS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.query());
        Ok(counted)
    }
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

/// Fetches what the page of the channel with `id` from `source` can show:
/// its tabs, and whether it has a search and an about.
async fn fetch_channel_tabs(
    host: &str,
    source: &ApiSource,
    id: &Id,
) -> Result<ChannelTabs, RouteError> {
    server_json(
        CLIENT
            .get(&format!("{host}/video-api/channel/tabs"))
            .query_param("channelId", &id.to_string())
            .query_param("apiSource", source.as_ref()),
    )
    .await
}

/// Fetches the orders the channel's `tab` can be sorted in; none when they
/// can't be had (the tab shows in its own order).
async fn fetch_channel_sorts(
    host: &str,
    source: &ApiSource,
    id: &Id,
    tab: ChannelTab,
) -> Vec<ChannelSort> {
    let sorts = server_json(
        CLIENT
            .get(&format!("{host}/video-api/channel/sorts"))
            .query_param("channelId", &id.to_string())
            .query_param("apiSource", source.as_ref())
            .query_param("tab", tab.as_str()),
    )
    .await;
    sorts.unwrap_or_else(|e| {
        log::warn!("fetch_channel_sorts: no sorts of {source} channel {id}'s {tab}: {e:?}");
        vec![]
    })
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
    let downloads = crate::downloads::video_downloads(&host).await;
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
            &downloads,
        ),
        &page.video.title,
    ))
}

/// The channel `channelId` from `source` a request names.
fn channel_params(req: &RouteRequest) -> Result<(ApiSource, Id), RouteError> {
    let source = source_param(req)?;
    let id = Id::try_from_str(param(req, "channelId")?, &source)?;
    Ok((source, id))
}

/// The sort a request asks for (`sort`), if any.
fn sort_param(req: &RouteRequest) -> Result<Option<ChannelSort>, RouteError> {
    req.query
        .get("sort")
        .map(|sort| sort.parse::<ChannelSort>())
        .transpose()
        .map_err(|e| RouteError::RouteFailed(e.into()))
}

/// The link back to where the channel `id`'s page was opened from (past
/// its own tabs and sorts), or home.
fn channel_back_link(id: &Id) -> hyperchad::template::Containers {
    let page = media::channel_page_url(id, &ApiSource::library());
    // The channel's pages, whatever their source, tab, or sort
    let own = page
        .split_once("&source=")
        .map_or(page.as_str(), |(own, _)| own)
        .to_string();
    let same = |url: &str| url == own || url.starts_with(&format!("{own}&"));
    crate::navigation::came_from(&own, same).map_or_else(
        || moosicbox_app_native_ui::back_link("/", "Home"),
        |shown| moosicbox_app_native_ui::back_link(&shown.url, &shown.title),
    )
}

/// Handles a channel's page: the channel `channelId` from `source`.
///
/// It's open on the tab `tab` (sorted as `sort` says) or its about
/// (`tab=ABOUT`), or on what a search for `q` found; on its first tab when
/// none is asked for, or the channel doesn't have it. Its back link returns
/// to the page it was opened from.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `channelId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::RouteFailed`] if `tab` or `sort` isn't one, or the server
///   returns an error response (such as when there's no such channel)
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn channel_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let (source, id) = channel_params(&req)?;
    let asked = ChannelSection::from_query(
        req.query.get("tab").map(String::as_str),
        req.query.get("q").map(String::as_str),
    )
    .map_err(|e| RouteError::RouteFailed(e.into()))?;
    let sort = sort_param(&req)?;
    let channel = fetch_channel(&host, &source, &id.to_string()).await?;
    let tabs = fetch_channel_tabs(&host, &source, &id).await?;
    let section = asked
        .filter(|section| section.is_offered(&tabs))
        .unwrap_or_else(|| ChannelSection::first(&tabs));
    let back = channel_back_link(&id);

    Ok(titled(
        channels::channel(
            &convert_state(&STATE).await,
            &host,
            &ChannelPage {
                channel: &channel,
                tabs: &tabs,
                section: &section,
                sort: section.tab().and(sort),
            },
            &back,
        ),
        &channel.title,
    ))
}

/// Handles a page of a channel's tab: the tab `tab` of the channel
/// `channelId` from `source`, sorted as `sort` says, at `offset`, of at
/// most `limit` items. The first page brings the tab's sorts.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `channelId`, `source` or `tab` is
///   missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::RouteFailed`] if `tab` or `sort` isn't one, or the server
///   returns an error response (such as when the source doesn't have the
///   tab)
/// * [`RouteError::ParseInt`] if `channelId` isn't a library id, or a page
///   number is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn channel_tab_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let (source, id) = channel_params(&req)?;
    let tab = param(&req, "tab")?
        .parse::<ChannelTab>()
        .map_err(|e| RouteError::RouteFailed(e.into()))?;
    let sort = sort_param(&req)?;
    let (offset, limit) = page_params(&req, channels::CHANNEL_PAGE_SIZE)?;
    let items = fetch_channel_tab(&source, &id, tab, sort, offset, limit).await?;
    let sorts = if offset == 0 {
        fetch_channel_sorts(&host, &source, &id, tab).await
    } else {
        vec![]
    };

    let downloads = crate::downloads::video_downloads(&host).await;

    Ok(
        channels::channel_tab_items(&host, &id, &source, tab, sort, &sorts, &items, &downloads)
            .into(),
    )
}

/// Handles a channel's home page: the shelves of the channel `channelId`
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
pub async fn channel_home_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let (source, id) = channel_params(&req)?;
    let shelves: Vec<ApiChannelShelf> = server_json(
        CLIENT
            .get(&format!("{host}/video-api/channel/shelves"))
            .query_param("channelId", &id.to_string())
            .query_param("apiSource", source.as_ref()),
    )
    .await?;

    let downloads = crate::downloads::video_downloads(&host).await;

    Ok(channels::channel_shelves(&host, &shelves, &downloads).into())
}

/// Handles a channel's about: what the channel `channelId` from `source`
/// says of itself.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `channelId` or `source` is missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::ParseInt`] if `channelId` isn't a library id
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response,
///   such as when there's no such channel
pub async fn channel_about_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let (source, id) = channel_params(&req)?;
    let about: ChannelAbout = server_json(
        CLIENT
            .get(&format!("{host}/video-api/channel/about"))
            .query_param("channelId", &id.to_string())
            .query_param("apiSource", source.as_ref()),
    )
    .await?;

    Ok(channels::channel_about(&about).into())
}

/// Handles a page of what a search of a channel's videos found.
///
/// That's the channel `channelId` from `source` searched for `q`, at
/// `offset`, of at most `limit` items. The first page also marks the search
/// in the page's tab bar, in place of the one there. A blank `q` (the form
/// sent empty) asks for something to search for.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `channelId`, `source` or `q` is
///   missing
/// * [`RouteError::FromStringApiSource`] if `source` is not a known source
/// * [`RouteError::ParseInt`] if `channelId` isn't a library id, or a page
///   number is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response,
///   such as when the source can't search channels
pub async fn channel_search_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let (source, id) = channel_params(&req)?;
    let query = param(&req, "q")?.trim().to_string();
    if query.is_empty() {
        return Ok(channels::channel_search_prompt().into());
    }
    let (offset, limit) = page_params(&req, channels::CHANNEL_PAGE_SIZE)?;
    let items: Page<ApiChannelItem> = server_json(
        CLIENT
            .get(&format!("{host}/video-api/channel/search"))
            .query_param("channelId", &id.to_string())
            .query_param("apiSource", source.as_ref())
            .query_param("query", &query)
            .query_param("offset", &offset.to_string())
            .query_param("limit", &limit.to_string()),
    )
    .await?;
    let downloads = crate::downloads::video_downloads(&host).await;
    let results = channels::channel_search_results(&host, &id, &source, &query, &items, &downloads);
    let mut content = Content::builder();
    content.primary(results);
    if offset == 0 {
        let tabs = fetch_channel_tabs(&host, &source, &id).await?;
        content.fragments(channels::channel_tab_bar(
            &id,
            &source,
            &tabs,
            &ChannelSection::Search(query),
        ));
    }

    Ok(content.build())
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
    let downloads = crate::downloads::video_downloads(&host).await;

    Ok(titled(
        video_playlists::video_playlist(
            &convert_state(&STATE).await,
            &host,
            &playlist,
            &videos,
            &liked,
            &downloads,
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

    let downloads = crate::downloads::video_downloads(&host).await;

    Ok(video_playlists::video_playlist_rows(&host, &playlist, &videos, &liked, &downloads).into())
}

/// Fetches a page of the library's videos at `offset`, of at most `limit`
/// videos: every one it keeps, or the downloaded ones, as `filter` says.
async fn fetch_library_videos(
    host: &str,
    filter: LibraryVideosFilter,
    offset: u32,
    limit: u32,
) -> Result<Page<ApiVideo>, RouteError> {
    let request = CLIENT
        .get(&format!("{host}/video-api/videos"))
        .query_param("apiSource", ApiSource::library().as_ref())
        .query_param("offset", &offset.to_string())
        .query_param("limit", &limit.to_string());
    server_json(match filter {
        LibraryVideosFilter::All => request,
        LibraryVideosFilter::Downloaded => request.query_param("downloaded", "true"),
    })
    .await
}

/// Handles the page of the library's videos (Library → Videos): every one
/// it keeps, or with `downloaded=true` the downloaded ones, which play from
/// their files.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn library_videos_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let filter = LibraryVideosFilter::from_query(req.query.get("downloaded").map(String::as_str));
    let videos =
        fetch_library_videos(&host, filter, 0, video_library::LIBRARY_VIDEOS_PAGE_SIZE).await?;
    let downloads = crate::downloads::video_downloads(&host).await;

    Ok(titled(
        video_library::library_videos(
            &convert_state(&STATE).await,
            &host,
            &videos,
            filter,
            &downloads,
        ),
        "Videos",
    ))
}

/// Handles a page of the rows of the library's videos (see
/// [`library_videos_route`]) at `offset`, of at most `limit` videos.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::ParseInt`] if a page number is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn library_videos_page_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = server_host().await?;
    let filter = LibraryVideosFilter::from_query(req.query.get("downloaded").map(String::as_str));
    let (offset, limit) = page_params(&req, video_library::LIBRARY_VIDEOS_PAGE_SIZE)?;
    let videos = fetch_library_videos(&host, filter, offset, limit).await?;
    let downloads = crate::downloads::video_downloads(&host).await;

    Ok(video_library::library_video_rows(&host, &videos, filter, &downloads).into())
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
