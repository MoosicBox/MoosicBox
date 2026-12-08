//! The `MoosicBox` media API registry.
//!
//! A source can offer music (a `MusicApi`), video (a `VideoApi`), or both.
//! [`MediaApis`] holds every source's APIs side by side, and is what a
//! profile's sources are stored as ([`profiles::PROFILES`]).
//!
//! * [`MediaApis::resolve_source`] turns a [`MediaRef`] into where its bytes
//!   come from, dispatching on its kind: a track to its source's `MusicApi`,
//!   a video to its source's `VideoApi`. An item listed by one source whose
//!   bytes are another's (a library item added from a source) is resolved in
//!   the source it came from
//! * [`MediaApis::search`] fans a search out to every source that searches,
//!   music and video alike
//! * [`MediaSource`] is one source's APIs, with the auth and settings they
//!   share

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use moosicbox_api_auth::ApiAuth;
use moosicbox_media_models::{MediaItem, Playable as _};
use moosicbox_music_api::{
    MusicApi, MusicApis, SourceToMusicApi as _, TrackOrId,
    models::{
        MediaKind, MediaQualityRequest, MediaRef, MediaStreamSource, SourceSetting,
        search::api::ApiSearchResultsResponse,
    },
};
use moosicbox_music_models::{ApiSource, ApiSources, PlaybackQuality};
use moosicbox_video_api::VideoApi;
use moosicbox_video_models::VideoOrId;

pub mod profiles;

#[cfg(any(test, feature = "test-utils"))]
pub mod test_utils;

/// Errors from the media API registry.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No API for the media kind is registered for the source.
    #[error("No {kind} API for source {api_source}")]
    ApiNotFound {
        /// The kind of media asked for.
        kind: MediaKind,
        /// The source asked for.
        api_source: ApiSource,
    },
    /// The source isn't registered at all.
    #[error("Source not found: {0}")]
    SourceNotFound(ApiSource),
    /// A music API call failed.
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// A video API call failed.
    #[error(transparent)]
    VideoApi(#[from] moosicbox_video_api::Error),
}

/// One source's APIs: its music API, its video API, or both.
#[derive(Clone)]
pub struct MediaSource {
    source: ApiSource,
    music: Option<Arc<Box<dyn MusicApi>>>,
    video: Option<Arc<Box<dyn VideoApi>>>,
}

impl std::fmt::Debug for MediaSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaSource")
            .field("source", &self.source)
            .field("music", &self.music.is_some())
            .field("video", &self.video.is_some())
            .finish()
    }
}

impl MediaSource {
    /// The source.
    #[must_use]
    pub const fn source(&self) -> &ApiSource {
        &self.source
    }

    /// The source's music API, if it offers music.
    #[must_use]
    pub const fn music(&self) -> Option<&Arc<Box<dyn MusicApi>>> {
        self.music.as_ref()
    }

    /// The source's video API, if it offers video.
    #[must_use]
    pub const fn video(&self) -> Option<&Arc<Box<dyn VideoApi>>> {
        self.video.as_ref()
    }

    /// The kinds of media the source offers.
    #[must_use]
    pub fn kinds(&self) -> BTreeSet<MediaKind> {
        let mut kinds = BTreeSet::new();
        if self.music.is_some() {
            kinds.insert(MediaKind::Track);
        }
        if self.video.is_some() {
            kinds.insert(MediaKind::Video);
        }
        kinds
    }

    /// How the source signs in. A source that offers both kinds signs in
    /// once: its music API's auth, or its video API's when the music API has
    /// none.
    #[must_use]
    pub fn auth(&self) -> Option<&ApiAuth> {
        self.music
            .as_ref()
            .and_then(|music| music.auth())
            .or_else(|| self.video.as_ref().and_then(|video| video.auth()))
    }

    /// Whether the source searches, through either API.
    #[must_use]
    pub fn supports_search(&self) -> bool {
        self.music
            .as_ref()
            .is_some_and(|music| music.supports_search())
            || self
                .video
                .as_ref()
                .is_some_and(|video| video.supports_search())
    }

    /// The settings the source offers: its music API's, then its video
    /// API's that the music API doesn't also offer (by name).
    ///
    /// # Errors
    ///
    /// * If either API fails to read its settings
    pub async fn settings(&self) -> Result<Vec<SourceSetting>, Error> {
        let mut settings = match &self.music {
            Some(music) => music.settings().await?,
            None => vec![],
        };
        if let Some(video) = &self.video {
            for setting in video.settings().await? {
                if !settings.iter().any(|x| x.name == setting.name) {
                    settings.push(setting);
                }
            }
        }
        Ok(settings)
    }

    /// Saves new values for the source's settings, by name: each API gets
    /// the values of the settings it offers. Values naming no setting go to
    /// the music API (or the video API without one), which decides whether
    /// they're valid.
    ///
    /// # Errors
    ///
    /// * If the source has no settings, or an API rejects its values
    /// * If saving them fails
    pub async fn set_settings(&self, values: BTreeMap<String, String>) -> Result<(), Error> {
        match (&self.music, &self.video) {
            (Some(music), Some(video)) => {
                let video_names = video
                    .settings()
                    .await?
                    .into_iter()
                    .map(|x| x.name)
                    .collect::<BTreeSet<_>>();
                let music_names = music
                    .settings()
                    .await?
                    .into_iter()
                    .map(|x| x.name)
                    .collect::<BTreeSet<_>>();
                let (video_values, music_values): (BTreeMap<_, _>, BTreeMap<_, _>) =
                    values.into_iter().partition(|(name, _)| {
                        video_names.contains(name) && !music_names.contains(name)
                    });

                if !music_values.is_empty() || video_values.is_empty() {
                    music.set_settings(music_values).await?;
                }
                if !video_values.is_empty() {
                    video.set_settings(video_values).await?;
                }
                Ok(())
            }
            (Some(music), None) => Ok(music.set_settings(values).await?),
            (None, Some(video)) => Ok(video.set_settings(values).await?),
            (None, None) => Err(Error::SourceNotFound(self.source.clone())),
        }
    }

    /// Searches the source: its music API's results, then its video API's.
    /// An API that doesn't search is skipped.
    ///
    /// # Errors
    ///
    /// * If the source doesn't search
    /// * If either API's search fails
    pub async fn search(
        &self,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> Result<ApiSearchResultsResponse, Error> {
        let music = self.music.as_ref().filter(|music| music.supports_search());
        let video = self.video.as_ref().filter(|video| video.supports_search());

        let (music, video) = futures::join!(
            async {
                match music {
                    Some(music) => music.search(query, offset, limit).await.map(Some),
                    None => Ok(None),
                }
            },
            async {
                match video {
                    Some(video) => video.search(query, offset, limit).await.map(Some),
                    None => Ok(None),
                }
            },
        );

        match (music?, video?) {
            (Some(mut music), Some(video)) => {
                music.results.extend(video.results);
                music.position = music.position.max(video.position);
                Ok(music)
            }
            (Some(results), None) | (None, Some(results)) => Ok(results),
            (None, None) => Err(moosicbox_music_api::Error::UnsupportedAction("search").into()),
        }
    }
}

#[derive(Default)]
struct Registry {
    music: MusicApis,
    video: BTreeMap<ApiSource, Arc<Box<dyn VideoApi>>>,
}

/// Every source's music and video APIs, by source.
#[derive(Clone, Default)]
pub struct MediaApis(Arc<Registry>);

impl std::fmt::Debug for MediaApis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.sources()).finish()
    }
}

impl MediaApis {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry of these music and video APIs.
    #[must_use]
    pub fn from_apis(
        music: impl IntoIterator<Item = Arc<Box<dyn MusicApi>>>,
        video: impl IntoIterator<Item = Arc<Box<dyn VideoApi>>>,
    ) -> Self {
        let mut apis = Self::new();
        for api in music {
            apis.add_music(api);
        }
        for api in video {
            apis.add_video(api);
        }
        apis
    }

    /// Adds (or replaces) the music API for its source.
    pub fn add_music(&mut self, api: Arc<Box<dyn MusicApi>>) {
        let mut music = self.0.music.clone();
        music.add_source(api);
        self.0 = Arc::new(Registry {
            music,
            video: self.0.video.clone(),
        });
    }

    /// Adds (or replaces) the video API for its source.
    pub fn add_video(&mut self, api: Arc<Box<dyn VideoApi>>) {
        let mut video = self.0.video.clone();
        video.insert(api.source().clone(), api);
        self.0 = Arc::new(Registry {
            music: self.0.music.clone(),
            video,
        });
    }

    /// The music APIs, by source.
    #[must_use]
    pub fn music_apis(&self) -> MusicApis {
        self.0.music.clone()
    }

    /// The music API for `source`, if it offers music.
    #[must_use]
    pub fn music(&self, source: &ApiSource) -> Option<Arc<Box<dyn MusicApi>>> {
        self.0.music.get(source)
    }

    /// The video API for `source`, if it offers video.
    #[must_use]
    pub fn video(&self, source: &ApiSource) -> Option<Arc<Box<dyn VideoApi>>> {
        self.0.video.get(source).cloned()
    }

    /// The video APIs, in source order.
    pub fn video_apis(&self) -> impl Iterator<Item = &Arc<Box<dyn VideoApi>>> {
        self.0.video.values()
    }

    /// Every registered source, in order.
    #[must_use]
    pub fn sources(&self) -> BTreeSet<ApiSource> {
        self.0
            .music
            .iter()
            .map(|api| api.source().clone())
            .chain(self.0.video.keys().cloned())
            .collect()
    }

    /// `source`'s APIs, if it's registered.
    #[must_use]
    pub fn source(&self, source: &ApiSource) -> Option<MediaSource> {
        let music = self.music(source);
        let video = self.video(source);
        (music.is_some() || video.is_some()).then(|| MediaSource {
            source: source.clone(),
            music,
            video,
        })
    }

    /// Every source's APIs, in source order.
    #[must_use]
    pub fn media_sources(&self) -> Vec<MediaSource> {
        self.sources()
            .iter()
            .filter_map(|source| self.source(source))
            .collect()
    }

    /// The item `media` refers to, asked of its source's API for its kind.
    /// Returns `None` when the source has no such item.
    ///
    /// # Errors
    ///
    /// * [`Error::ApiNotFound`] if the source has no API for the media's kind
    /// * If the API fails to fetch the item
    pub async fn item(&self, media: &MediaRef) -> Result<Option<MediaItem>, Error> {
        let source = media.api_source();
        Ok(match media.kind {
            MediaKind::Track => self
                .music(&source)
                .ok_or(Error::ApiNotFound {
                    kind: MediaKind::Track,
                    api_source: source,
                })?
                .track(&media.id)
                .await?
                .map(MediaItem::Track),
            MediaKind::Video => self
                .video(&source)
                .ok_or(Error::ApiNotFound {
                    kind: MediaKind::Video,
                    api_source: source,
                })?
                .video(&media.id)
                .await?
                .map(MediaItem::Video),
        })
    }

    /// The downloaded copy of `media` a video API keeps (the library's), when
    /// `media` is a source's video that was downloaded and its file is there.
    ///
    /// # Errors
    ///
    /// * If an API fails to look the copy up
    pub async fn downloaded_copy(&self, media: &MediaRef) -> Result<Option<MediaItem>, Error> {
        let source = media.api_source();
        if media.kind != MediaKind::Video || source.is_library() {
            return Ok(None);
        }
        for api in self.video_apis().filter(|api| api.supports_downloads()) {
            if let Some(video) = api.downloaded_video(&source, &media.id).await? {
                return Ok(Some(MediaItem::Video(video)));
            }
        }
        Ok(None)
    }

    /// Resolves where `media`'s bytes come from at `quality`.
    ///
    /// A source's video that was downloaded plays from its file (see
    /// [`Self::downloaded_copy`]). Otherwise the item is fetched from its
    /// source (see [`Self::item`]) and resolved with
    /// [`Self::resolve_item_source`]. Returns `None` when there is no such
    /// item, or no playable stream for it.
    ///
    /// # Errors
    ///
    /// * [`Error::ApiNotFound`] if a source on the way has no API for the
    ///   media's kind
    /// * If an API fails to fetch the item or resolve its stream
    pub async fn resolve_source(
        &self,
        media: &MediaRef,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        // A copy that can't be looked up or played leaves the source to play it
        match self.downloaded_copy(media).await {
            Ok(Some(copy)) => match self.resolve_item_source(&copy, quality).await {
                Ok(Some(stream)) => return Ok(Some(stream)),
                Ok(None) => log::debug!("resolve_source: {media}'s download doesn't play"),
                Err(e) => log::warn!("resolve_source: {media}'s download doesn't play: {e}"),
            },
            Ok(None) => {}
            Err(e) => log::warn!("resolve_source: no download of {media} found: {e}"),
        }
        match self.item(media).await? {
            Some(item) => self.resolve_item_source(&item, quality).await,
            None => Ok(None),
        }
    }

    /// Resolves where `item`'s bytes come from at `quality`, asking the API
    /// for its kind: a track's `MusicApi::media_source`, or a video's
    /// `VideoApi::video_source`.
    ///
    /// The bytes come from the source the item is from (a track's
    /// `track_source`, a video's `source`). When that is not the source that
    /// listed it (a library item added from a source, which keeps no stream of
    /// its own), the item is resolved by its id in that source, taken from its
    /// `sources`. Returns `None` when the item has no id there, or that source
    /// has no playable stream for it.
    ///
    /// # Errors
    ///
    /// * [`Error::ApiNotFound`] if the source has no API for the item's kind
    /// * If an API fails to fetch the item or resolve its stream
    pub async fn resolve_item_source(
        &self,
        item: &MediaItem,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        let listed_by = item.media_ref().api_source();
        let origin = bytes_origin(item);
        if origin != listed_by {
            let Some(id) = item_sources(item).get(&origin) else {
                return Ok(None);
            };
            let media = MediaRef::new(item.kind(), id.clone(), origin.clone());
            // The item as its own source knows it, resolved there (never
            // redirected again: an item is its own source's)
            return match self.item(&media).await? {
                Some(item) if bytes_origin(&item) == origin => {
                    self.resolve_own_source(item, quality).await
                }
                Some(_) | None => Ok(None),
            };
        }
        self.resolve_own_source(item.clone(), quality).await
    }

    /// Resolves `item` with the API of the source that listed it.
    async fn resolve_own_source(
        &self,
        item: MediaItem,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        let source = item.media_ref().api_source();
        match item {
            MediaItem::Track(track) => {
                let api = self.music(&source).ok_or(Error::ApiNotFound {
                    kind: MediaKind::Track,
                    api_source: source,
                })?;
                Ok(api
                    .media_source(TrackOrId::Track(Box::new(track)), quality)
                    .await?)
            }
            MediaItem::Video(video) => {
                let api = self.video(&source).ok_or(Error::ApiNotFound {
                    kind: MediaKind::Video,
                    api_source: source,
                })?;
                Ok(api
                    .video_source(VideoOrId::Video(Box::new(video)), quality)
                    .await?)
            }
        }
    }

    /// Resolves `refused` (a stream an API resolved, whose upstream refused it with
    /// `401`, `403`, or `410`) again at `quality`, asking the API that resolved it (the
    /// one for its [`MediaStreamSource::media`]): a video's
    /// `VideoApi::refresh_video_source`, which hands out a fresh stream rather than a
    /// cached one, or a track's `MusicApi::media_source`. Returns `None` when there is no
    /// playable stream for it anymore.
    ///
    /// # Errors
    ///
    /// * [`Error::ApiNotFound`] if the stream's source has no API for its kind
    /// * If the API fails to resolve it, or gives up on it
    pub async fn refresh_refused_source(
        &self,
        refused: &MediaStreamSource,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        let media = refused.media();
        let source = media.api_source();
        match media.kind {
            MediaKind::Track => {
                let api = self.music(&source).ok_or(Error::ApiNotFound {
                    kind: MediaKind::Track,
                    api_source: source,
                })?;
                Ok(api
                    .media_source(TrackOrId::Id(media.id.clone()), quality)
                    .await?)
            }
            MediaKind::Video => {
                let api = self.video(&source).ok_or(Error::ApiNotFound {
                    kind: MediaKind::Video,
                    api_source: source,
                })?;
                Ok(api
                    .refresh_video_source(VideoOrId::Id(media.id.clone()), refused, quality)
                    .await?)
            }
        }
    }

    /// The size in bytes of `stream` served at `quality`, asking the API that
    /// resolved it (the one for its [`MediaStreamSource::media`]).
    ///
    /// # Errors
    ///
    /// * [`Error::ApiNotFound`] if the stream's source has no API for its kind
    /// * If the API fails to size the stream
    pub async fn media_size(
        &self,
        stream: &MediaStreamSource,
        quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error> {
        let media = stream.media();
        let source = media.api_source();
        match media.kind {
            MediaKind::Track => {
                let api = self.music(&source).ok_or(Error::ApiNotFound {
                    kind: MediaKind::Track,
                    api_source: source,
                })?;
                Ok(api
                    .media_size(TrackOrId::Id(media.id.clone()), stream, quality)
                    .await?)
            }
            MediaKind::Video => {
                let api = self.video(&source).ok_or(Error::ApiNotFound {
                    kind: MediaKind::Video,
                    api_source: source,
                })?;
                Ok(api
                    .video_size(VideoOrId::Id(media.id.clone()), stream, quality)
                    .await?)
            }
        }
    }

    /// Searches every source that searches (or only `sources`), music and
    /// video alike, at once. Each source's results are its music results
    /// then its video results.
    ///
    /// # Errors
    ///
    /// * If any source's search fails
    pub async fn search(
        &self,
        query: &str,
        sources: Option<&[ApiSource]>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> Result<BTreeMap<ApiSource, ApiSearchResultsResponse>, Error> {
        let searched = self
            .media_sources()
            .into_iter()
            .filter(MediaSource::supports_search)
            .filter(|x| sources.is_none_or(|sources| sources.contains(x.source())))
            .collect::<Vec<_>>();

        let results = futures::future::join_all(
            searched
                .iter()
                .map(|source| source.search(query, offset, limit)),
        )
        .await;

        searched
            .into_iter()
            .zip(results)
            .map(|(source, results)| Ok((source.source, results?)))
            .collect()
    }
}

/// The source an item's bytes come from: a track's `track_source`, a video's
/// `source` (the library for local files).
fn bytes_origin(item: &MediaItem) -> ApiSource {
    match item {
        MediaItem::Track(track) => track.track_source.clone().into(),
        MediaItem::Video(video) => video.source.clone().into(),
    }
}

/// The item's ids in other sources.
const fn item_sources(item: &MediaItem) -> &ApiSources {
    match item {
        MediaItem::Track(track) => &track.sources,
        MediaItem::Video(video) => &video.sources,
    }
}

impl From<MusicApis> for MediaApis {
    fn from(music: MusicApis) -> Self {
        Self(Arc::new(Registry {
            music,
            video: BTreeMap::new(),
        }))
    }
}

#[cfg(test)]
mod tests;
