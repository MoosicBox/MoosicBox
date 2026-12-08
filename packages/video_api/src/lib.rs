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
    Channel, Thumbnail, Video, VideoArtworkKind, VideoOrId, VideoPage, VideoPlaylist,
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
    /// [`Self::channel`], or [`Self::video_playlist`]) for its thumbnails.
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
    videos: Cache<Video>,
    channels: Cache<Channel>,
    playlists: Cache<VideoPlaylist>,
    artwork: ArtworkCache,
}

impl<T: VideoApi> CachedVideoApi<T> {
    /// Creates a new cached video API wrapping the given API.
    #[must_use]
    pub fn new(api: T) -> Self {
        Self {
            inner: api,
            videos: Arc::new(RwLock::new(BTreeMap::new())),
            channels: Arc::new(RwLock::new(BTreeMap::new())),
            playlists: Arc::new(RwLock::new(BTreeMap::new())),
            artwork: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    /// The wrapped API.
    #[must_use]
    pub const fn inner(&self) -> &T {
        &self.inner
    }

    /// Clears all cached data.
    pub async fn clear_cache(&self) {
        self.videos.write().await.clear();
        self.channels.write().await.clear();
        self.playlists.write().await.clear();
        self.artwork.write().await.clear();
    }

    /// The artwork of `kind` `id` this cache already has: remembered from a
    /// search, or from a video, channel, or playlist it holds.
    async fn known_artwork(&self, kind: VideoArtworkKind, id: &Id) -> Option<Vec<Thumbnail>> {
        if let Some(thumbnails) = self.artwork.read().await.get(&(kind, id.clone())) {
            return Some(thumbnails.clone());
        }
        match kind {
            VideoArtworkKind::Video => self.videos.read().await.get(id).map(|video| {
                video
                    .as_ref()
                    .map(|x| x.thumbnails.clone())
                    .unwrap_or_default()
            }),
            VideoArtworkKind::Channel => self.channels.read().await.get(id).map(|channel| {
                channel
                    .as_ref()
                    .map(|x| x.thumbnails.clone())
                    .unwrap_or_default()
            }),
            VideoArtworkKind::VideoPlaylist => {
                self.playlists.read().await.get(id).map(|playlist| {
                    playlist
                        .as_ref()
                        .map(|x| x.thumbnails.clone())
                        .unwrap_or_default()
                })
            }
        }
    }

    /// Remembers the artwork of the videos, channels, and playlists in
    /// search `results`.
    async fn remember_artwork(&self, results: &ApiSearchResultsResponse) {
        let mut artwork = self.artwork.write().await;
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

/// Wraps a page of items so that it, and every page fetched after it, fills
/// `cache` by each item's id.
fn caching_pages<V: Clone + Send + Sync + 'static>(
    response: PagingResponse<V, Error>,
    cache: Cache<V>,
    id: fn(&V) -> &Id,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = PagingResponse<V, Error>> + Send>> {
    Box::pin(async move {
        {
            let mut entries = cache.write().await;
            for item in response.items() {
                entries.insert(id(item).clone(), Some(item.clone()));
            }
        }

        let fetch = response.fetch;
        PagingResponse {
            page: response.page,
            fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
                let fetch = fetch.clone();
                let cache = cache.clone();

                Box::pin(async move {
                    let page = (fetch.lock().await)(offset, limit).await?;
                    Ok(caching_pages(page, cache, id).await)
                })
            }))),
        }
    })
}

const fn video_id(video: &Video) -> &Id {
    &video.id
}

const fn channel_id(channel: &Channel) -> &Id {
    &channel.id
}

const fn playlist_id(playlist: &VideoPlaylist) -> &Id {
    &playlist.id
}

#[async_trait]
impl<T: VideoApi> VideoApi for CachedVideoApi<T> {
    fn source(&self) -> &ApiSource {
        self.inner.source()
    }

    async fn video(&self, video_id: &Id) -> Result<Option<Video>, Error> {
        Self::cached(&self.videos, video_id, || self.inner.video(video_id)).await
    }

    async fn lookup_videos(&self, video_ids: &[Id]) -> Result<Vec<Video>, Error> {
        let missing = {
            let cache = self.videos.read().await;
            video_ids
                .iter()
                .filter(|id| !cache.contains_key(id))
                .cloned()
                .collect::<Vec<_>>()
        };
        if !missing.is_empty() {
            let found = self.inner.lookup_videos(&missing).await?;
            let mut cache = self.videos.write().await;
            for id in &missing {
                cache.insert(id.clone(), None);
            }
            for video in found {
                cache.insert(video.id.clone(), Some(video));
            }
        }
        let cache = self.videos.read().await;
        Ok(video_ids
            .iter()
            .filter_map(|id| cache.get(id).cloned().flatten())
            .collect())
    }

    /// Not cached (related videos and counts change), but the video and its
    /// related videos are remembered like a listing's.
    async fn video_page(&self, video_id: &Id) -> Result<Option<VideoPage>, Error> {
        let page = self.inner.video_page(video_id).await?;
        let mut cache = self.videos.write().await;
        match &page {
            Some(page) => {
                cache.insert(video_id.clone(), Some(page.video.clone()));
                for related in &page.related {
                    cache
                        .entry(related.id.clone())
                        .or_insert_with(|| Some(related.clone()));
                }
            }
            None => {
                cache.insert(video_id.clone(), None);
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
        Ok(caching_pages(videos, self.videos.clone(), video_id).await)
    }

    async fn add_video(&self, video_id: &Id) -> Result<(), Error> {
        Self::forget(&self.videos, video_id).await;
        self.inner.add_video(video_id).await
    }

    async fn remove_video(&self, video_id: &Id) -> Result<(), Error> {
        Self::forget(&self.videos, video_id).await;
        self.inner.remove_video(video_id).await
    }

    async fn channel(&self, channel_id: &Id) -> Result<Option<Channel>, Error> {
        Self::cached(&self.channels, channel_id, || {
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
        Ok(caching_pages(channels, self.channels.clone(), channel_id).await)
    }

    async fn add_channel(&self, channel_id: &Id) -> Result<(), Error> {
        Self::forget(&self.channels, channel_id).await;
        self.inner.add_channel(channel_id).await
    }

    async fn remove_channel(&self, channel_id: &Id) -> Result<(), Error> {
        Self::forget(&self.channels, channel_id).await;
        self.inner.remove_channel(channel_id).await
    }

    async fn channel_videos(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        let videos = self.inner.channel_videos(channel_id, offset, limit).await?;
        Ok(caching_pages(videos, self.videos.clone(), video_id).await)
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
        Ok(caching_pages(playlists, self.playlists.clone(), playlist_id).await)
    }

    async fn video_playlist(&self, playlist_id: &Id) -> Result<Option<VideoPlaylist>, Error> {
        Self::cached(&self.playlists, playlist_id, || {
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
        Ok(caching_pages(playlists, self.playlists.clone(), playlist_id).await)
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
        Ok(caching_pages(videos, self.videos.clone(), video_id).await)
    }

    async fn add_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        Self::forget(&self.playlists, playlist_id).await;
        self.inner.add_video_playlist(playlist_id).await
    }

    async fn remove_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        Self::forget(&self.playlists, playlist_id).await;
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
        self.artwork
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
