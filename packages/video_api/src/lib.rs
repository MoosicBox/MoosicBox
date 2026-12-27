//! Video API abstraction layer for `MoosicBox`.
//!
//! [`VideoApi`] is to video catalogs what `MusicApi` is to music catalogs: a
//! source (such as `YouTube` or the library) implements it to offer its
//! videos, channels, and video playlists, to resolve where a video's bytes
//! come from, and to manage what the user keeps in their library. A source
//! can implement `VideoApi`, `MusicApi`, or both; the `MediaApis` registry
//! (`moosicbox_media_api`) holds them side by side.
//!
//! * [`VideoApi`] - the trait video sources implement
//! * [`CachedVideoApi`] - a caching wrapper for any video API
//! * [`Error`] - what video API calls fail with

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use moosicbox_api_auth::ApiAuth;
use moosicbox_music_api_models::{
    MediaQualityRequest, MediaStreamSource, SourceSetting,
    search::api::{ApiGlobalSearchResult, ApiSearchResultsResponse},
};
use moosicbox_music_models::{ApiSource, PlaybackQuality, id::Id};
use moosicbox_paging::{PagingResponse, PagingResult};
use moosicbox_video_models::{
    Channel, ChannelAbout, ChannelItem, ChannelShelf, ChannelSort, ChannelTab, ChannelTabs,
    Thumbnail, Video, VideoArtworkKind, VideoOrId, VideoPage, VideoPlaylist,
    api::{ApiChannel, ApiVideo, ApiVideoPlaylist},
};
use switchy_async::sync::{Mutex, RwLock};

/// Errors that can occur when using a video API.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The video API for the specified source was not found.
    #[error("Video API for source not found: {0}")]
    VideoApiNotFound(ApiSource),
    /// The requested action is not supported.
    #[error("Unsupported Action: {0}")]
    UnsupportedAction(&'static str),
    /// Authentication failed or is required.
    #[error("Unauthorized")]
    Unauthorized,
    /// Authentication failed.
    #[error(transparent)]
    Auth(#[from] moosicbox_api_auth::Error),
    /// The item can't be played, whoever asks again: it is private, blocked in this country,
    /// or gone. Nothing is wrong with the source.
    #[error(transparent)]
    Unavailable(Box<dyn std::error::Error + Send + Sync>),
    /// Other error occurred.
    #[error(transparent)]
    Other(#[from] Box<dyn std::error::Error + Send + Sync>),
}

/// Core trait for video API implementations.
///
/// The catalog methods every source has (a video, channel, or playlist by id,
/// a channel's videos, a playlist's videos, and a video's stream) are
/// required. Listing and changing what the user keeps (`videos`, `channels`,
/// `video_playlists`, and the `add_*`/`remove_*` methods), a channel's
/// playlists, and search are optional: their defaults fail with
/// [`Error::UnsupportedAction`], and [`VideoApi::supports_library`] and
/// [`VideoApi::supports_search`] say whether a source offers them.
///
/// A channel's page is its tabs ([`VideoApi::channel_tabs`]), each a list
/// ([`VideoApi::channel_tab_items`]) a source may sort
/// ([`VideoApi::channel_sorts`]), its home page's shelves
/// ([`VideoApi::channel_shelves`]), a search of its videos
/// ([`VideoApi::channel_search`]), and its about
/// ([`VideoApi::channel_about`]). By default a channel has a Videos and a
/// Playlists tab (its [`VideoApi::channel_videos`] and
/// [`VideoApi::channel_playlists`]) in one order, no home page, no search,
/// and an about of what the channel says of itself; a source opts into more
/// by overriding them and [`VideoApi::supports_channel_search`] and
/// [`VideoApi::supports_channel_about`].
#[async_trait]
pub trait VideoApi: Send + Sync {
    /// Returns the API source for this implementation.
    #[must_use]
    fn source(&self) -> &ApiSource;

    /// Retrieves a video by ID.
    ///
    /// # Errors
    ///
    /// * If the video could not be retrieved
    async fn video(&self, video_id: &Id) -> Result<Option<Video>, Error>;

    /// Retrieves several videos by ID at once: the ones of `video_ids` the
    /// source has, in that order (an id it doesn't have is left out).
    ///
    /// This is the batch lookup the play and queue actions use. By default
    /// each is looked up with [`Self::video`], all at once; a source that
    /// can answer several in one request, or already knows them, overrides
    /// it.
    ///
    /// # Errors
    ///
    /// * If a video could not be retrieved
    async fn lookup_videos(&self, video_ids: &[Id]) -> Result<Vec<Video>, Error> {
        switchy_async::future::join_all(video_ids.iter().map(|id| self.video(id)))
            .await
            .into_iter()
            .filter_map(Result::transpose)
            .collect()
    }

    /// Retrieves what a video's page shows: the video in full (with its
    /// chapters), its channel's subscriber count, and related videos.
    /// `None` when there's no such video.
    ///
    /// By default it is the video alone ([`VideoPage::of`]: its chapters, or
    /// the ones its description lists, and no related videos); a source that
    /// has a watch page of its own overrides it.
    ///
    /// # Errors
    ///
    /// * If the video could not be retrieved
    async fn video_page(&self, video_id: &Id) -> Result<Option<VideoPage>, Error> {
        Ok(self.video(video_id).await?.map(VideoPage::of))
    }

    /// Retrieves the videos the user keeps, or the ones with `video_ids`.
    ///
    /// # Errors
    ///
    /// * If the source doesn't keep videos
    /// * If the videos could not be retrieved
    async fn videos(
        &self,
        video_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        let _ = (video_ids, offset, limit);
        Err(Error::UnsupportedAction("videos"))
    }

    /// Adds a video to the user's videos.
    ///
    /// # Errors
    ///
    /// * If the source doesn't keep videos
    /// * If the video could not be added
    async fn add_video(&self, video_id: &Id) -> Result<(), Error> {
        let _ = video_id;
        Err(Error::UnsupportedAction("add_video"))
    }

    /// Removes a video from the user's videos.
    ///
    /// # Errors
    ///
    /// * If the source doesn't keep videos
    /// * If the video could not be removed
    async fn remove_video(&self, video_id: &Id) -> Result<(), Error> {
        let _ = video_id;
        Err(Error::UnsupportedAction("remove_video"))
    }

    /// The video this API keeps as a downloaded file of `source`'s video
    /// `video_id`, if it keeps one whose file is there. Such a video plays
    /// from its file rather than from `source`.
    ///
    /// # Errors
    ///
    /// * If looking it up fails
    async fn downloaded_video(
        &self,
        source: &ApiSource,
        video_id: &Id,
    ) -> Result<Option<Video>, Error> {
        let _ = (source, video_id);
        Ok(None)
    }

    /// Retrieves the videos the user downloaded (kept as files), most
    /// recently added first.
    ///
    /// # Errors
    ///
    /// * If the source keeps no downloads
    /// * If the videos could not be retrieved
    async fn downloaded_videos(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        let _ = (offset, limit);
        Err(Error::UnsupportedAction("downloaded_videos"))
    }

    /// Returns whether this API keeps downloaded videos
    /// ([`Self::downloaded_video`] and [`Self::downloaded_videos`]).
    #[must_use]
    fn supports_downloads(&self) -> bool {
        false
    }

    /// Retrieves a channel by ID.
    ///
    /// # Errors
    ///
    /// * If the channel could not be retrieved
    async fn channel(&self, channel_id: &Id) -> Result<Option<Channel>, Error>;

    /// Retrieves the channels the user keeps (such as their subscriptions).
    ///
    /// # Errors
    ///
    /// * If the source doesn't keep channels
    /// * If the channels could not be retrieved
    async fn channels(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Channel, Error> {
        let _ = (offset, limit);
        Err(Error::UnsupportedAction("channels"))
    }

    /// Adds a channel to the user's channels.
    ///
    /// # Errors
    ///
    /// * If the source doesn't keep channels
    /// * If the channel could not be added
    async fn add_channel(&self, channel_id: &Id) -> Result<(), Error> {
        let _ = channel_id;
        Err(Error::UnsupportedAction("add_channel"))
    }

    /// Removes a channel from the user's channels.
    ///
    /// # Errors
    ///
    /// * If the source doesn't keep channels
    /// * If the channel could not be removed
    async fn remove_channel(&self, channel_id: &Id) -> Result<(), Error> {
        let _ = channel_id;
        Err(Error::UnsupportedAction("remove_channel"))
    }

    /// Retrieves a channel's videos, newest first.
    ///
    /// # Errors
    ///
    /// * If the channel's videos could not be retrieved
    async fn channel_videos(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error>;

    /// Retrieves a channel's playlists.
    ///
    /// # Errors
    ///
    /// * If the source doesn't list channels' playlists
    /// * If the channel's playlists could not be retrieved
    async fn channel_playlists(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, Error> {
        let _ = (channel_id, offset, limit);
        Err(Error::UnsupportedAction("channel_playlists"))
    }

    /// What the page of the channel `channel_id` can show: its tabs, in
    /// order, and whether it can be searched and has an about.
    ///
    /// By default it's a Videos and a Playlists tab, with search and about
    /// as [`Self::supports_channel_search`] and
    /// [`Self::supports_channel_about`] say. A source whose channels have
    /// other tabs, or tabs that differ from one channel to the next,
    /// overrides it.
    ///
    /// # Errors
    ///
    /// * If the channel's tabs could not be retrieved
    async fn channel_tabs(&self, channel_id: &Id) -> Result<ChannelTabs, Error> {
        let _ = channel_id;
        Ok(ChannelTabs {
            tabs: vec![ChannelTab::Videos, ChannelTab::Playlists],
            search: self.supports_channel_search(),
            about: self.supports_channel_about(),
        })
    }

    /// Retrieves the `offset`/`limit` window of a channel's `tab`, sorted as
    /// `sort` says (the tab's own order when `None`).
    ///
    /// By default the Videos tab is [`Self::channel_videos`] and the
    /// Playlists tab [`Self::channel_playlists`], in their own order.
    ///
    /// # Errors
    ///
    /// * If the source doesn't have the tab, or can't sort it as asked
    /// * If the tab's items could not be retrieved
    async fn channel_tab_items(
        &self,
        channel_id: &Id,
        tab: ChannelTab,
        sort: Option<ChannelSort>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<ChannelItem, Error> {
        if sort.is_some() {
            return Err(Error::UnsupportedAction("channel_tab_items sorted"));
        }
        match tab {
            ChannelTab::Videos => Ok(self
                .channel_videos(channel_id, offset, limit)
                .await?
                .map(ChannelItem::Video)),
            ChannelTab::Playlists => Ok(self
                .channel_playlists(channel_id, offset, limit)
                .await?
                .map(ChannelItem::VideoPlaylist)),
            ChannelTab::Home | ChannelTab::Shorts | ChannelTab::Live | ChannelTab::Podcasts => {
                Err(Error::UnsupportedAction("channel_tab_items"))
            }
        }
    }

    /// The orders a channel's `tab` can be sorted in, the first being the
    /// order it has without a sort; empty (the default) when it has only its
    /// own.
    ///
    /// # Errors
    ///
    /// * If the tab's sorts could not be retrieved
    async fn channel_sorts(
        &self,
        channel_id: &Id,
        tab: ChannelTab,
    ) -> Result<Vec<ChannelSort>, Error> {
        let _ = (channel_id, tab);
        Ok(vec![])
    }

    /// Retrieves the shelves of a channel's home page.
    ///
    /// # Errors
    ///
    /// * If the source has no channel home pages (the default)
    /// * If the shelves could not be retrieved
    async fn channel_shelves(&self, channel_id: &Id) -> Result<Vec<ChannelShelf>, Error> {
        let _ = channel_id;
        Err(Error::UnsupportedAction("channel_shelves"))
    }

    /// Searches a channel's videos (and playlists) for `query`: the
    /// `offset`/`limit` window of what it finds.
    ///
    /// # Errors
    ///
    /// * If the source can't search channels (the default; see
    ///   [`Self::supports_channel_search`])
    /// * If the search failed
    async fn channel_search(
        &self,
        channel_id: &Id,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<ChannelItem, Error> {
        let _ = (channel_id, query, offset, limit);
        Err(Error::UnsupportedAction("channel_search"))
    }

    /// Retrieves what a channel's about says. `None` when there's no such
    /// channel.
    ///
    /// By default it's what the channel says of itself
    /// ([`ChannelAbout::of`]); a source with more to say (links, when it
    /// joined, its views) overrides it, and
    /// [`Self::supports_channel_about`].
    ///
    /// # Errors
    ///
    /// * If the channel could not be retrieved
    async fn channel_about(&self, channel_id: &Id) -> Result<Option<ChannelAbout>, Error> {
        Ok(self
            .channel(channel_id)
            .await?
            .as_ref()
            .map(ChannelAbout::of))
    }

    /// Returns whether this API searches channels
    /// ([`Self::channel_search`]).
    #[must_use]
    fn supports_channel_search(&self) -> bool {
        false
    }

    /// Returns whether this API's channels have an about worth a tab of its
    /// own ([`Self::channel_about`]).
    #[must_use]
    fn supports_channel_about(&self) -> bool {
        false
    }

    /// Retrieves a video playlist by ID.
    ///
    /// # Errors
    ///
    /// * If the playlist could not be retrieved
    async fn video_playlist(&self, playlist_id: &Id) -> Result<Option<VideoPlaylist>, Error>;

    /// Retrieves the video playlists the user keeps.
    ///
    /// # Errors
    ///
    /// * If the source doesn't keep video playlists
    /// * If the playlists could not be retrieved
    async fn video_playlists(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, Error> {
        let _ = (offset, limit);
        Err(Error::UnsupportedAction("video_playlists"))
    }

    /// Retrieves a video playlist's videos, in the playlist's order.
    ///
    /// # Errors
    ///
    /// * If the playlist's videos could not be retrieved
    async fn video_playlist_items(
        &self,
        playlist_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error>;

    /// Adds a video playlist to the user's playlists.
    ///
    /// # Errors
    ///
    /// * If the source doesn't keep video playlists
    /// * If the playlist could not be added
    async fn add_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        let _ = playlist_id;
        Err(Error::UnsupportedAction("add_video_playlist"))
    }

    /// Removes a video playlist from the user's playlists.
    ///
    /// # Errors
    ///
    /// * If the source doesn't keep video playlists
    /// * If the playlist could not be removed
    async fn remove_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        let _ = playlist_id;
        Err(Error::UnsupportedAction("remove_video_playlist"))
    }

    /// Resolves where a video's bytes come from at `quality`.
    ///
    /// The source picks the best stream it offers at or below
    /// `quality.audio`, with video as `quality.video` asks
    /// (`VideoPreference::None` asks for audio only, falling back to a muxed
    /// stream whose audio gets demuxed). A short-lived URL carries its
    /// `expires_at`. Returns `None` when the video has no playable stream.
    ///
    /// # Errors
    ///
    /// * If the video or its stream could not be retrieved
    async fn video_source(
        &self,
        video: VideoOrId,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error>;

    /// Resolves a video's stream again after its upstream refused `refused` (a stream
    /// this API resolved, answered with `401`, `403`, or `410`).
    ///
    /// A source that caches its stream URLs must not hand the refused one out again: it
    /// drops it and resolves the video afresh (`YouTube` extracts it again, once). By
    /// default the video is resolved again with [`Self::video_source`].
    ///
    /// # Errors
    ///
    /// * If the video or its stream could not be retrieved, or the source gave up on it
    ///   (a stream refused even after a fresh resolution)
    async fn refresh_video_source(
        &self,
        video: VideoOrId,
        refused: &MediaStreamSource,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        let _ = refused;
        self.video_source(video, quality).await
    }

    /// Retrieves the size in bytes of a video's `source` served at `quality`.
    ///
    /// # Errors
    ///
    /// * If the size could not be retrieved
    async fn video_size(
        &self,
        video: VideoOrId,
        source: &MediaStreamSource,
        quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error>;

    /// Returns the authentication handler for this API, if any.
    fn auth(&self) -> Option<&ApiAuth> {
        None
    }

    /// The settings this source offers, with their current values.
    ///
    /// # Errors
    ///
    /// * If the settings can't be read
    async fn settings(&self) -> Result<Vec<SourceSetting>, Error> {
        Ok(vec![])
    }

    /// Saves new values for this source's settings, by name.
    ///
    /// # Errors
    ///
    /// * If the source has no settings, or the values are invalid
    /// * If saving them fails
    async fn set_settings(&self, values: BTreeMap<String, String>) -> Result<(), Error> {
        let _ = values;
        Err(Error::UnsupportedAction("set_settings"))
    }

    /// Returns whether this API keeps the user's videos, channels, and
    /// playlists (the listing and `add_*`/`remove_*` methods).
    #[must_use]
    fn supports_library(&self) -> bool {
        false
    }

    /// Returns whether this API supports search.
    #[must_use]
    fn supports_search(&self) -> bool {
        false
    }

    /// Searches for videos, channels, and video playlists matching the
    /// query.
    ///
    /// # Errors
    ///
    /// * If search is not supported or failed
    async fn search(
        &self,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> Result<ApiSearchResultsResponse, Error> {
        let _ = (query, offset, limit);
        Err(Error::UnsupportedAction("search"))
    }

    /// The artwork of the video, channel, or video playlist `id` (as
    /// `kind` says), in every size the source offers it. Empty when it has
    /// none, or no such item exists.
    ///
    /// By default the item is looked up ([`Self::video`],
    /// [`Self::channel`], or [`Self::video_playlist`]) for its thumbnails
    /// (a channel's banner for [`VideoArtworkKind::ChannelBanner`]).
    /// A source that knows its artwork's URLs without a lookup overrides
    /// this.
    ///
    /// # Errors
    ///
    /// * If the item could not be looked up
    async fn artwork(&self, kind: VideoArtworkKind, id: &Id) -> Result<Vec<Thumbnail>, Error> {
        Ok(match kind {
            VideoArtworkKind::Video => self.video(id).await?.map(|video| video.thumbnails),
            VideoArtworkKind::Channel => self.channel(id).await?.map(|channel| channel.thumbnails),
            VideoArtworkKind::VideoPlaylist => self
                .video_playlist(id)
                .await?
                .map(|playlist| playlist.thumbnails),
            VideoArtworkKind::ChannelBanner => self
                .channel(id)
                .await?
                .map(|channel| channel.banner.into_iter().collect()),
        }
        .unwrap_or_default())
    }

    /// The avatar of the account this source is signed in as, in every size
    /// the source offers it. Empty when it isn't signed in, doesn't know
    /// the account yet, or has no accounts (the default).
    ///
    /// # Errors
    ///
    /// * If the account's avatar could not be retrieved
    async fn account_artwork(&self) -> Result<Vec<Thumbnail>, Error> {
        Ok(vec![])
    }

    /// Forgets any videos, channels, and playlists this API keeps in memory.
    /// Without a cache it does nothing.
    async fn clear_cache(&self) {}

    /// Wraps this API with caching for videos, channels, and playlists.
    #[must_use]
    fn cached(self) -> impl VideoApi
    where
        Self: Sized,
    {
        CachedVideoApi::new(self)
    }
}

type Cache<T> = Arc<RwLock<BTreeMap<Id, Option<T>>>>;

/// Artwork remembered by what it belongs to and its id.
type ArtworkCache = Arc<RwLock<BTreeMap<(VideoArtworkKind, Id), Vec<Thumbnail>>>>;

/// A caching wrapper for video API implementations.
///
/// Remembers videos, channels, and video playlists by id (including ids the
/// source doesn't have), from lookups and from the pages it lists, and the
/// artwork of everything it has listed or found (search results included),
/// so serving an item's artwork never looks it up again. Adding
/// one to or removing one from the user's library forgets it, so a source
/// whose lookups depend on the library (the library source itself) is asked
/// again. Streams are never cached: they
/// expire, and file serving keeps them only as long as they last.
pub struct CachedVideoApi<T: VideoApi> {
    inner: T,
    caches: Caches,
}

impl<T: VideoApi> CachedVideoApi<T> {
    /// Creates a new cached video API wrapping the given API.
    #[must_use]
    pub fn new(api: T) -> Self {
        Self {
            inner: api,
            caches: Caches {
                videos: Arc::new(RwLock::new(BTreeMap::new())),
                channels: Arc::new(RwLock::new(BTreeMap::new())),
                playlists: Arc::new(RwLock::new(BTreeMap::new())),
                artwork: Arc::new(RwLock::new(BTreeMap::new())),
            },
        }
    }

    /// The wrapped API.
    #[must_use]
    pub const fn inner(&self) -> &T {
        &self.inner
    }

    /// Clears all cached data.
    pub async fn clear_cache(&self) {
        self.caches.videos.write().await.clear();
        self.caches.channels.write().await.clear();
        self.caches.playlists.write().await.clear();
        self.caches.artwork.write().await.clear();
    }

    /// The artwork of `kind` `id` this cache already has: remembered from a
    /// search, or from a video, channel, or playlist it holds.
    async fn known_artwork(&self, kind: VideoArtworkKind, id: &Id) -> Option<Vec<Thumbnail>> {
        if let Some(thumbnails) = self.caches.artwork.read().await.get(&(kind, id.clone())) {
            return Some(thumbnails.clone());
        }
        match kind {
            VideoArtworkKind::Video => self
                .caches
                .videos
                .read()
                .await
                .get(id)
                .map(|video| video.as_ref().map_or_default(|x| x.thumbnails.clone())),
            VideoArtworkKind::Channel => self
                .caches
                .channels
                .read()
                .await
                .get(id)
                .map(|channel| channel.as_ref().map_or_default(|x| x.thumbnails.clone())),
            VideoArtworkKind::VideoPlaylist => self
                .caches
                .playlists
                .read()
                .await
                .get(id)
                .map(|playlist| playlist.as_ref().map_or_default(|x| x.thumbnails.clone())),
            VideoArtworkKind::ChannelBanner => {
                self.caches.channels.read().await.get(id).map(|channel| {
                    channel
                        .as_ref()
                        .and_then(|x| x.banner.clone())
                        .into_iter()
                        .collect()
                })
            }
        }
    }

    /// Remembers the artwork of the videos, channels, and playlists in
    /// search `results`.
    async fn remember_artwork(&self, results: &ApiSearchResultsResponse) {
        let mut artwork = self.caches.artwork.write().await;
        for result in &results.results {
            let (key, thumbnails) = match result {
                ApiGlobalSearchResult::Video(ApiVideo {
                    video_id,
                    thumbnails,
                    ..
                }) => ((VideoArtworkKind::Video, video_id), thumbnails),
                ApiGlobalSearchResult::Channel(ApiChannel {
                    channel_id,
                    thumbnails,
                    ..
                }) => ((VideoArtworkKind::Channel, channel_id), thumbnails),
                ApiGlobalSearchResult::VideoPlaylist(ApiVideoPlaylist {
                    playlist_id,
                    thumbnails,
                    ..
                }) => ((VideoArtworkKind::VideoPlaylist, playlist_id), thumbnails),
                ApiGlobalSearchResult::Artist(_)
                | ApiGlobalSearchResult::Album(_)
                | ApiGlobalSearchResult::Track(_) => continue,
            };
            artwork.insert((key.0, key.1.clone()), thumbnails.clone());
        }
    }

    async fn cached<V: Clone + Send + Sync, F, Fut>(
        cache: &Cache<V>,
        id: &Id,
        fetch: F,
    ) -> Result<Option<V>, Error>
    where
        F: FnOnce() -> Fut + Send,
        Fut: std::future::Future<Output = Result<Option<V>, Error>> + Send,
    {
        if let Some(value) = cache.read().await.get(id) {
            return Ok(value.clone());
        }

        let value = fetch().await?;
        cache.write().await.insert(id.clone(), value.clone());

        Ok(value)
    }

    async fn forget<V: Send + Sync>(cache: &Cache<V>, id: &Id) {
        cache.write().await.remove(id);
    }
}

/// The caches a [`CachedVideoApi`] fills from the pages it lists.
#[derive(Clone)]
struct Caches {
    videos: Cache<Video>,
    channels: Cache<Channel>,
    playlists: Cache<VideoPlaylist>,
    artwork: ArtworkCache,
}

/// An item a listed page fills the caches with.
trait Remembered: Clone + Send + Sync + 'static {
    /// Remembers `items` in `caches`, each by its id.
    fn remember<'a>(
        caches: &'a Caches,
        items: &'a [Self],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;
}

impl Remembered for Video {
    fn remember<'a>(
        caches: &'a Caches,
        items: &'a [Self],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let mut videos = caches.videos.write().await;
            for video in items {
                videos.insert(video.id.clone(), Some(video.clone()));
            }
        })
    }
}

impl Remembered for Channel {
    fn remember<'a>(
        caches: &'a Caches,
        items: &'a [Self],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let mut channels = caches.channels.write().await;
            for channel in items {
                channels.insert(channel.id.clone(), Some(channel.clone()));
            }
        })
    }
}

impl Remembered for VideoPlaylist {
    fn remember<'a>(
        caches: &'a Caches,
        items: &'a [Self],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let mut playlists = caches.playlists.write().await;
            for playlist in items {
                playlists.insert(playlist.id.clone(), Some(playlist.clone()));
            }
        })
    }
}

impl Remembered for ChannelItem {
    /// Remembers each item as its kind's: a channel's tab or a shelf
    /// mixes them. A channel a shelf features is only its avatar: a lookup
    /// of the channel (its page) has more than a shelf shows.
    fn remember<'a>(
        caches: &'a Caches,
        items: &'a [Self],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let mut videos = vec![];
            let mut playlists = vec![];
            for item in items {
                match item {
                    Self::Video(video) => videos.push(video.clone()),
                    Self::VideoPlaylist(playlist) => playlists.push(playlist.clone()),
                    Self::Channel(channel) => {
                        caches.artwork.write().await.insert(
                            (VideoArtworkKind::Channel, channel.id.clone()),
                            channel.thumbnails.clone(),
                        );
                    }
                }
            }
            Video::remember(caches, &videos).await;
            VideoPlaylist::remember(caches, &playlists).await;
        })
    }
}

/// Wraps a page of items so that it, and every page fetched after it, fills
/// `caches` by each item's id.
fn caching_pages<V: Remembered>(
    response: PagingResponse<V, Error>,
    caches: Caches,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = PagingResponse<V, Error>> + Send>> {
    Box::pin(async move {
        V::remember(&caches, response.items()).await;

        let fetch = response.fetch;
        PagingResponse {
            page: response.page,
            fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
                let fetch = fetch.clone();
                let caches = caches.clone();

                Box::pin(async move {
                    let page = (fetch.lock().await)(offset, limit).await?;
                    Ok(caching_pages(page, caches).await)
                })
            }))),
        }
    })
}

#[async_trait]
impl<T: VideoApi> VideoApi for CachedVideoApi<T> {
    fn source(&self) -> &ApiSource {
        self.inner.source()
    }

    async fn video(&self, video_id: &Id) -> Result<Option<Video>, Error> {
        Self::cached(&self.caches.videos, video_id, || self.inner.video(video_id)).await
    }

    async fn lookup_videos(&self, video_ids: &[Id]) -> Result<Vec<Video>, Error> {
        let missing = {
            let cache = self.caches.videos.read().await;
            video_ids
                .iter()
                .filter(|id| !cache.contains_key(id))
                .cloned()
                .collect::<Vec<_>>()
        };
        if !missing.is_empty() {
            let found = self.inner.lookup_videos(&missing).await?;
            let mut cache = self.caches.videos.write().await;
            for id in &missing {
                cache.insert(id.clone(), None);
            }
            for video in found {
                cache.insert(video.id.clone(), Some(video));
            }
        }
        let cache = self.caches.videos.read().await;
        Ok(video_ids
            .iter()
            .filter_map(|id| cache.get(id).cloned().flatten())
            .collect())
    }

    /// Not cached (related videos and counts change), but the video and its
    /// related videos are remembered like a listing's.
    async fn video_page(&self, video_id: &Id) -> Result<Option<VideoPage>, Error> {
        let page = self.inner.video_page(video_id).await?;
        {
            let mut cache = self.caches.videos.write().await;
            cache.insert(
                video_id.clone(),
                page.as_ref().map(|page| page.video.clone()),
            );
            for related in page.iter().flat_map(|page| &page.related) {
                cache
                    .entry(related.id.clone())
                    .or_insert_with(|| Some(related.clone()));
            }
        }
        Ok(page)
    }

    async fn videos(
        &self,
        video_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        let videos = self.inner.videos(video_ids, offset, limit).await?;
        Ok(caching_pages(videos, self.caches.clone()).await)
    }

    async fn add_video(&self, video_id: &Id) -> Result<(), Error> {
        Self::forget(&self.caches.videos, video_id).await;
        self.inner.add_video(video_id).await
    }

    async fn remove_video(&self, video_id: &Id) -> Result<(), Error> {
        Self::forget(&self.caches.videos, video_id).await;
        self.inner.remove_video(video_id).await
    }

    async fn channel(&self, channel_id: &Id) -> Result<Option<Channel>, Error> {
        Self::cached(&self.caches.channels, channel_id, || {
            self.inner.channel(channel_id)
        })
        .await
    }

    async fn channels(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Channel, Error> {
        let channels = self.inner.channels(offset, limit).await?;
        Ok(caching_pages(channels, self.caches.clone()).await)
    }

    async fn add_channel(&self, channel_id: &Id) -> Result<(), Error> {
        Self::forget(&self.caches.channels, channel_id).await;
        self.inner.add_channel(channel_id).await
    }

    async fn remove_channel(&self, channel_id: &Id) -> Result<(), Error> {
        Self::forget(&self.caches.channels, channel_id).await;
        self.inner.remove_channel(channel_id).await
    }

    async fn channel_videos(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        let videos = self.inner.channel_videos(channel_id, offset, limit).await?;
        Ok(caching_pages(videos, self.caches.clone()).await)
    }

    async fn channel_playlists(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, Error> {
        let playlists = self
            .inner
            .channel_playlists(channel_id, offset, limit)
            .await?;
        Ok(caching_pages(playlists, self.caches.clone()).await)
    }

    /// Not cached: a source answers it from what it knows of the channel.
    async fn channel_tabs(&self, channel_id: &Id) -> Result<ChannelTabs, Error> {
        self.inner.channel_tabs(channel_id).await
    }

    async fn channel_tab_items(
        &self,
        channel_id: &Id,
        tab: ChannelTab,
        sort: Option<ChannelSort>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<ChannelItem, Error> {
        let items = self
            .inner
            .channel_tab_items(channel_id, tab, sort, offset, limit)
            .await?;
        Ok(caching_pages(items, self.caches.clone()).await)
    }

    async fn channel_sorts(
        &self,
        channel_id: &Id,
        tab: ChannelTab,
    ) -> Result<Vec<ChannelSort>, Error> {
        self.inner.channel_sorts(channel_id, tab).await
    }

    /// Not cached (a channel's home page changes), but its items are
    /// remembered like a listing's.
    async fn channel_shelves(&self, channel_id: &Id) -> Result<Vec<ChannelShelf>, Error> {
        let shelves = self.inner.channel_shelves(channel_id).await?;
        for shelf in &shelves {
            ChannelItem::remember(&self.caches, &shelf.items).await;
        }
        Ok(shelves)
    }

    async fn channel_search(
        &self,
        channel_id: &Id,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<ChannelItem, Error> {
        let items = self
            .inner
            .channel_search(channel_id, query, offset, limit)
            .await?;
        Ok(caching_pages(items, self.caches.clone()).await)
    }

    async fn channel_about(&self, channel_id: &Id) -> Result<Option<ChannelAbout>, Error> {
        self.inner.channel_about(channel_id).await
    }

    fn supports_channel_search(&self) -> bool {
        self.inner.supports_channel_search()
    }

    fn supports_channel_about(&self) -> bool {
        self.inner.supports_channel_about()
    }

    async fn video_playlist(&self, playlist_id: &Id) -> Result<Option<VideoPlaylist>, Error> {
        Self::cached(&self.caches.playlists, playlist_id, || {
            self.inner.video_playlist(playlist_id)
        })
        .await
    }

    async fn video_playlists(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, Error> {
        let playlists = self.inner.video_playlists(offset, limit).await?;
        Ok(caching_pages(playlists, self.caches.clone()).await)
    }

    async fn video_playlist_items(
        &self,
        playlist_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        let videos = self
            .inner
            .video_playlist_items(playlist_id, offset, limit)
            .await?;
        Ok(caching_pages(videos, self.caches.clone()).await)
    }

    async fn add_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        Self::forget(&self.caches.playlists, playlist_id).await;
        self.inner.add_video_playlist(playlist_id).await
    }

    async fn remove_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        Self::forget(&self.caches.playlists, playlist_id).await;
        self.inner.remove_video_playlist(playlist_id).await
    }

    async fn video_source(
        &self,
        video: VideoOrId,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        self.inner.video_source(video, quality).await
    }

    async fn refresh_video_source(
        &self,
        video: VideoOrId,
        refused: &MediaStreamSource,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        self.inner
            .refresh_video_source(video, refused, quality)
            .await
    }

    async fn video_size(
        &self,
        video: VideoOrId,
        source: &MediaStreamSource,
        quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error> {
        self.inner.video_size(video, source, quality).await
    }

    fn auth(&self) -> Option<&ApiAuth> {
        self.inner.auth()
    }

    /// Not cached: a video is downloaded, or its file removed, at any time.
    async fn downloaded_video(
        &self,
        source: &ApiSource,
        video_id: &Id,
    ) -> Result<Option<Video>, Error> {
        self.inner.downloaded_video(source, video_id).await
    }

    async fn downloaded_videos(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        let videos = self.inner.downloaded_videos(offset, limit).await?;
        Ok(caching_pages(videos, self.caches.clone()).await)
    }

    fn supports_downloads(&self) -> bool {
        self.inner.supports_downloads()
    }

    async fn settings(&self) -> Result<Vec<SourceSetting>, Error> {
        self.inner.settings().await
    }

    async fn set_settings(&self, values: BTreeMap<String, String>) -> Result<(), Error> {
        self.inner.set_settings(values).await
    }

    fn supports_library(&self) -> bool {
        self.inner.supports_library()
    }

    fn supports_search(&self) -> bool {
        self.inner.supports_search()
    }

    async fn search(
        &self,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> Result<ApiSearchResultsResponse, Error> {
        let results = self.inner.search(query, offset, limit).await?;
        self.remember_artwork(&results).await;
        Ok(results)
    }

    async fn artwork(&self, kind: VideoArtworkKind, id: &Id) -> Result<Vec<Thumbnail>, Error> {
        if let Some(thumbnails) = self.known_artwork(kind, id).await {
            return Ok(thumbnails);
        }
        let thumbnails = self.inner.artwork(kind, id).await?;
        self.caches
            .artwork
            .write()
            .await
            .insert((kind, id.clone()), thumbnails.clone());
        Ok(thumbnails)
    }

    async fn account_artwork(&self) -> Result<Vec<Thumbnail>, Error> {
        self.inner.account_artwork().await
    }

    async fn clear_cache(&self) {
        Self::clear_cache(self).await;
        self.inner.clear_cache().await;
    }

    fn cached(self) -> impl VideoApi
    where
        Self: Sized,
    {
        self
    }
}

#[cfg(test)]
mod tests;
