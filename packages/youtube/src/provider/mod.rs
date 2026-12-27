//! [`YoutubeVideoApi`]: `YouTube` as a `VideoApi` source.
//!
//! * Browsing and search go through the native `InnerTube` client: a video
//!   is the `player` endpoint's metadata, a channel its home tab's header, a
//!   playlist its browse page, and lists (a channel's uploads and playlists,
//!   a playlist's videos, search results) are continuation-paged windows.
//! * Streams come from the stream extractor through the profile's
//!   [`StreamCache`]: the selected format ([`select_format`]) becomes a
//!   `MediaStreamSource::RemoteUrl` with the format's headers and the URL's
//!   `expires_at` ([`stream`]).
//! * The user's videos, channels, and playlists are the library's `YouTube`
//!   ones: adding one runs the library's flow (`moosicbox_library::video`),
//!   which links it to its `YouTube` id through `api_sources`, and listing
//!   them shows the library's items by their `YouTube` ids ([`library`]).
//! * A signed-in account's liked videos, subscriptions, and playlists sync
//!   into the library, when asked or periodically ([`sync`]).
//!
//! The provider signs requests in through the profile's [`YoutubeAuth`],
//! the one the `/youtube` routes share ([`crate::auth::YoutubeAuths`]), so a
//! sign-in through either is seen by both. [`YoutubeVideoApis`] holds each
//! profile's provider for the routes that need it (account sync).

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
};

use async_trait::async_trait;
use moosicbox_api_auth::ApiAuth;
use moosicbox_music_api_models::{
    MediaQualityRequest, MediaStreamSource, SourceSetting,
    search::api::{ApiGlobalSearchResult, ApiSearchResultsResponse},
};
use moosicbox_music_models::{ApiSource, PlaybackQuality, id::Id};
use moosicbox_paging::{Page, PagingResponse, PagingResult};
use moosicbox_video_api::{Error, VideoApi};
use moosicbox_video_models::{
    Channel, ChannelAbout, ChannelItem, ChannelShelf, ChannelSort, ChannelTab, ChannelTabs,
    Thumbnail, Video, VideoArtworkKind, VideoOrId, VideoPage, VideoPlaylist,
};
use moosicbox_youtube_models::{
    auth::CookieSource,
    config::{PreferredAudioFormat, YoutubeConfig, YoutubeConfigLayer},
    innertube::{ChannelPage, Playability, SearchFilter, SearchItem},
};
use thiserror::Error;

use self::{
    library::Catalog,
    stream::{HttpStreamSizer, StreamSizer},
};
use crate::{
    API_SOURCE,
    auth::{YoutubeAuth, YoutubeAuthError},
    extract::{ExtractContext, ExtractError, StreamCache, is_video_id, select_format},
    innertube::{
        ClientContext, InnerTubeClient, InnerTubeError, convert,
        pacing::Sleeper,
        parse::ParseError,
        transport::{HttpTransport, Transport, TransportError},
        visitor::LibraryVisitorDataStore,
    },
};

pub mod library;
pub mod stream;
pub mod sync;

/// How many items a list's window holds when the caller doesn't say.
pub const DEFAULT_PAGE_SIZE: u32 = 50;

/// Where `YouTube` keeps video thumbnails (`{base}/vi/{id}/{name}.jpg`).
pub const DEFAULT_THUMBNAIL_URL: &str = "https://i.ytimg.com";

/// How many items a provider remembers of each kind (see [`Known`]) before
/// it starts over.
const MAX_KNOWN: usize = 10_000;

/// What a provider remembers of what it has listed, found, or looked up, by
/// key.
///
/// It is bounded by [`MAX_KNOWN`]: past it, it starts over (a forgotten
/// item is looked up again).
#[derive(Debug)]
struct Known<K, V>(Mutex<BTreeMap<K, V>>);

impl<K, V> Default for Known<K, V> {
    fn default() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }
}

impl<K: Ord, V: Clone> Known<K, V> {
    /// Remembers `value` for `key`.
    fn remember(&self, key: K, value: V) {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if known.len() >= MAX_KNOWN && !known.contains_key(&key) {
            known.clear();
        }
        known.insert(key, value);
    }

    /// What is remembered for `key`.
    fn get(&self, key: &K) -> Option<V> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }
}

/// The videos a provider has listed or found (search results, a channel's
/// or playlist's videos, related videos), by `YouTube` id, so a batch
/// lookup of them ([`VideoApi::lookup_videos`]) needs no request.
#[derive(Debug, Default)]
struct KnownVideos(Known<String, Video>);

impl KnownVideos {
    /// Remembers `videos`.
    fn remember<'a>(&self, videos: impl IntoIterator<Item = &'a Video>) {
        for video in videos {
            if let Some(id) = youtube_id(&video.id) {
                self.0.remember(id.to_string(), video.clone());
            }
        }
    }

    /// The video `id`, when it is remembered.
    fn get(&self, id: &Id) -> Option<Video> {
        self.0.get(&youtube_id(id)?.to_string())
    }
}

/// The artwork of the channels and playlists a provider has listed, found,
/// or looked up, so serving it never looks the item up again.
#[derive(Debug, Default)]
struct KnownArtwork(Known<(VideoArtworkKind, String), Vec<Thumbnail>>);

impl KnownArtwork {
    /// Remembers that the `kind` item `id` has `thumbnails`.
    fn remember(&self, kind: VideoArtworkKind, id: &Id, thumbnails: &[Thumbnail]) {
        if let Some(id) = youtube_id(id) {
            self.0.remember((kind, id.to_string()), thumbnails.to_vec());
        }
    }

    /// The artwork of the `kind` item `id`, when it is remembered.
    fn get(&self, kind: VideoArtworkKind, id: &Id) -> Option<Vec<Thumbnail>> {
        self.0.get(&(kind, youtube_id(id)?.to_string()))
    }

    /// Remembers the artwork of `channels`.
    fn remember_channels<'a>(&self, channels: impl IntoIterator<Item = &'a Channel>) {
        for channel in channels {
            self.remember(VideoArtworkKind::Channel, &channel.id, &channel.thumbnails);
        }
    }

    /// Remembers the artwork of `playlists`.
    fn remember_playlists<'a>(&self, playlists: impl IntoIterator<Item = &'a VideoPlaylist>) {
        for playlist in playlists {
            self.remember(
                VideoArtworkKind::VideoPlaylist,
                &playlist.id,
                &playlist.thumbnails,
            );
        }
    }
}

/// The thumbnails `YouTube` keeps for every video, by name, with their
/// sizes: only its 16:9 ones (the `hqdefault` and `sddefault` sizes are 4:3,
/// with the picture letterboxed). `mqdefault` always exists; a video
/// uploaded in low resolution has no `hq720` or `maxresdefault`.
const VIDEO_THUMBNAILS: [(&str, u32, u32); 3] = [
    ("mqdefault", 320, 180),
    ("hq720", 1280, 720),
    ("maxresdefault", 1280, 720),
];

/// The thumbnails of the video `id`, kept at `base` (see
/// [`DEFAULT_THUMBNAIL_URL`]), known without asking `YouTube`.
#[must_use]
pub fn video_thumbnails(base: &str, id: &str) -> Vec<Thumbnail> {
    let base = base.trim_end_matches('/');
    VIDEO_THUMBNAILS
        .iter()
        .map(|(name, width, height)| {
            Thumbnail::new(format!("{base}/vi/{id}/{name}.jpg")).with_size(*width, *height)
        })
        .collect()
}

/// The setting that picks the preferred audio-only format.
pub const PREFERRED_AUDIO_FORMAT_SETTING: &str = "preferredAudioFormat";

/// The setting that sets how often a signed-in account syncs.
pub const SYNC_INTERVAL_SETTING: &str = "syncIntervalSecs";

/// Why a [`YoutubeVideoApi`] couldn't be built.
#[derive(Debug, Error)]
pub enum YoutubeVideoApiError {
    /// The `InnerTube` HTTP client couldn't be built
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// The stream sizer's HTTP client couldn't be built
    #[error("The YouTube stream HTTP client couldn't be built: {0}")]
    Http(String),
}

/// Configures a [`YoutubeVideoApi`].
pub struct YoutubeVideoApiBuilder {
    auth: YoutubeAuth,
    streams: Arc<StreamCache>,
    transport: Option<Arc<dyn Transport>>,
    sleeper: Option<Arc<dyn Sleeper>>,
    base_url: Option<String>,
    context: Option<ClientContext>,
    sizer: Option<Arc<dyn StreamSizer>>,
    sync_sleeper: Option<Arc<dyn Sleeper>>,
    thumbnail_url: Option<String>,
}

impl YoutubeVideoApiBuilder {
    /// Where video thumbnails are kept, instead of
    /// [`DEFAULT_THUMBNAIL_URL`].
    #[must_use]
    pub fn thumbnail_url(mut self, thumbnail_url: impl Into<String>) -> Self {
        self.thumbnail_url = Some(thumbnail_url.into());
        self
    }

    /// Sends `InnerTube` requests through `transport` instead of
    /// `switchy_http`.
    #[must_use]
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Paces `InnerTube` requests (and backs off) through `sleeper` instead
    /// of the runtime's timer.
    #[must_use]
    pub fn sleeper(mut self, sleeper: Arc<dyn Sleeper>) -> Self {
        self.sleeper = Some(sleeper);
        self
    }

    /// The `InnerTube` endpoints' base URL.
    #[must_use]
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// The `InnerTube` client identity (version, `hl`, `gl`, `User-Agent`).
    #[must_use]
    pub fn context(mut self, context: ClientContext) -> Self {
        self.context = Some(context);
        self
    }

    /// Sizes streams the extraction doesn't size through `sizer` instead of
    /// `switchy_http`.
    #[must_use]
    pub fn stream_sizer(mut self, sizer: Arc<dyn StreamSizer>) -> Self {
        self.sizer = Some(sizer);
        self
    }

    /// Waits between periodic account syncs through `sleeper` instead of the
    /// runtime's timer.
    #[must_use]
    pub fn sync_sleeper(mut self, sleeper: Arc<dyn Sleeper>) -> Self {
        self.sync_sleeper = Some(sleeper);
        self
    }

    /// Builds the provider. Its `InnerTube` requests are paced as the
    /// profile's settings say now (the defaults when they can't be read),
    /// and its `visitorData` is kept in the profile's `youtube_config`.
    ///
    /// # Errors
    ///
    /// * If no transport was given and the `InnerTube` HTTP client can't be
    ///   built
    /// * If no stream sizer was given and its HTTP client can't be built
    pub async fn build(self) -> Result<YoutubeVideoApi, YoutubeVideoApiError> {
        let pacing = match self.auth.config().await {
            Ok(config) => config.pacing,
            Err(e) => {
                log::warn!("YouTube settings can't be read, pacing with the defaults: {e}");
                YoutubeConfig::default().pacing
            }
        };
        let mut client = InnerTubeClient::builder()
            .credentials(Arc::new(self.auth.clone()))
            .visitor_store(Arc::new(LibraryVisitorDataStore::new(
                self.auth.db().clone(),
            )))
            .pacing(pacing);
        if let Some(transport) = self.transport {
            client = client.transport(transport);
        }
        if let Some(sleeper) = self.sleeper {
            client = client.sleeper(sleeper);
        }
        if let Some(base_url) = self.base_url {
            client = client.base_url(base_url);
        }
        if let Some(context) = self.context {
            client = client.context(context);
        }
        let sizer: Arc<dyn StreamSizer> = match self.sizer {
            Some(sizer) => sizer,
            None => Arc::new(
                HttpStreamSizer::new(HttpTransport::DEFAULT_TIMEOUT)
                    .map_err(|e| YoutubeVideoApiError::Http(e.to_string()))?,
            ),
        };

        Ok(YoutubeVideoApi {
            inner: Arc::new(Inner {
                auth: self.auth,
                client: client.build()?,
                streams: self.streams,
                sizer,
                stream_context: Mutex::new(None),
                sync_sleeper: self
                    .sync_sleeper
                    .unwrap_or_else(|| Arc::new(crate::innertube::pacing::RuntimeSleeper)),
                periodic_sync: Mutex::new(None),
                thumbnail_url: self
                    .thumbnail_url
                    .unwrap_or_else(|| DEFAULT_THUMBNAIL_URL.to_string()),
                known_artwork: KnownArtwork::default(),
                known_videos: KnownVideos::default(),
                lists_session: Mutex::new(None),
            }),
        })
    }
}

pub(crate) struct Inner {
    auth: YoutubeAuth,
    client: InnerTubeClient,
    streams: Arc<StreamCache>,
    sizer: Arc<dyn StreamSizer>,
    /// The sign-in ([`YoutubeAuth::session_epoch`]) and extraction context
    /// (without a pasted jar's contents, which rotate) the stream cache's
    /// entries were made with.
    stream_context: Mutex<Option<(u64, ExtractContext)>>,
    sync_sleeper: Arc<dyn Sleeper>,
    periodic_sync: Mutex<Option<sync::PeriodicSync>>,
    /// Where video thumbnails are kept (see [`DEFAULT_THUMBNAIL_URL`]).
    thumbnail_url: String,
    /// The artwork of the channels and playlists listed, found, or looked
    /// up so far.
    known_artwork: KnownArtwork,
    /// The videos listed or found so far.
    known_videos: KnownVideos,
    /// The sign-in ([`YoutubeAuth::session_epoch`]) the client's cached
    /// list cursors were fetched with.
    lists_session: Mutex<Option<u64>>,
}

/// `YouTube` as a `VideoApi` source (source `Youtube`). Cheap to clone:
/// clones share the client, the stream cache, and the sign-in.
#[derive(Clone)]
pub struct YoutubeVideoApi {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for YoutubeVideoApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YoutubeVideoApi")
            .field("auth", &self.inner.auth)
            .field("client", &self.inner.client)
            .field("streams", &self.inner.streams)
            .finish_non_exhaustive()
    }
}

/// A `video_api` error for an `InnerTube` failure: signing in is
/// [`Error::Unauthorized`].
pub(crate) fn innertube_error(error: InnerTubeError) -> Error {
    match error {
        InnerTubeError::NotSignedIn => Error::Unauthorized,
        error => Error::Other(Box::new(error)),
    }
}

/// A `video_api` error for a failed extraction: a video that can't be played is
/// [`Error::Unavailable`].
fn extract_error(error: ExtractError) -> Error {
    if error.is_about_video() {
        Error::Unavailable(Box::new(error))
    } else {
        Error::Other(Box::new(error))
    }
}

/// Whether `error` says the item doesn't exist: `YouTube` answering `400`
/// (an id it can't read) or `404`, or an error alert ("The playlist does not
/// exist.").
const fn is_not_found(error: &InnerTubeError) -> bool {
    matches!(
        error,
        InnerTubeError::Http {
            status: 400 | 404,
            ..
        } | InnerTubeError::Parse(ParseError::Alert(_))
    )
}

/// The `YouTube` id an id names: ids are strings.
fn youtube_id(id: &Id) -> Option<&str> {
    match id {
        Id::String(id) if !id.is_empty() => Some(id),
        Id::String(_) | Id::Number(_) => None,
    }
}

/// The `YouTube` video id of `video`: the id of a `YouTube` video, or the
/// `YouTube` id among another source's (such as the library's) `sources`.
fn video_youtube_id(video: &VideoOrId) -> Option<String> {
    match video {
        VideoOrId::Id(id) => youtube_id(id).map(ToString::to_string),
        VideoOrId::Video(video) => {
            let id = if video.api_source == *API_SOURCE {
                Some(&video.id)
            } else {
                video.sources.get(&API_SOURCE)
            };
            id.and_then(youtube_id).map(ToString::to_string)
        }
    }
}

fn window(offset: Option<u32>, limit: Option<u32>) -> (u32, u32) {
    (offset.unwrap_or(0), limit.unwrap_or(DEFAULT_PAGE_SIZE))
}

/// A page of `items`, `offset`/`limit` at a time (all of them without a
/// limit), with the total known.
pub(crate) fn page_of<T: Clone + Send + Sync + 'static>(
    items: Vec<T>,
    offset: Option<u32>,
    limit: Option<u32>,
) -> PagingResponse<T, Error> {
    // Without a limit, the whole list is one page (at least one item long,
    // so walking the rest of the pages ends).
    let all = u32::try_from(items.len()).unwrap_or(u32::MAX).max(1);
    let items = Arc::new(items);
    let (offset, limit) = (offset.unwrap_or(0), limit.unwrap_or(all));
    PagingResponse::new(slice(&items, offset, limit), move |offset, limit| {
        let items = items.clone();
        Box::pin(async move { Ok(page_of_shared(items, offset, limit)) })
    })
}

fn page_of_shared<T: Clone + Send + Sync + 'static>(
    items: Arc<Vec<T>>,
    offset: u32,
    limit: u32,
) -> PagingResponse<T, Error> {
    PagingResponse::new(slice(&items, offset, limit), move |offset, limit| {
        let items = items.clone();
        Box::pin(async move { Ok(page_of_shared(items, offset, limit)) })
    })
}

fn slice<T: Clone>(items: &[T], offset: u32, limit: u32) -> Page<T> {
    Page::WithTotal {
        items: items
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .cloned()
            .collect(),
        offset,
        limit,
        total: u32::try_from(items.len()).unwrap_or(u32::MAX),
    }
}

fn setting_error(message: String) -> Error {
    Error::Other(message.into())
}

/// The stream `extracted` (`video_id`'s extraction) plays at `quality`: its
/// selected format ([`select_format`]) as a remote URL, or `None` when no
/// format can be streamed directly (live streams and premieres). A fresh
/// format's URL is only answered once it works
/// ([`stream::availability_wait`]): googlevideo refuses it for a few
/// seconds after some extractions, which would look like an outdated
/// extractor.
async fn selected_source(
    video_id: &str,
    extracted: &moosicbox_youtube_models::extract::ExtractedVideo,
    config: &YoutubeConfig,
    quality: MediaQualityRequest,
) -> Option<MediaStreamSource> {
    let Some(format) = select_format(&extracted.formats, quality, config.preferred_audio_format)
    else {
        log::info!(
            "video_source: YouTube video {video_id} has no format the server can stream \
             directly ({}); live streams and premieres aren't supported",
            stream::unplayable_reason(extracted)
        );
        return None;
    };
    log::debug!(
        "video_source: YouTube video {video_id} plays format {} ({:?})",
        format.format_id,
        format.format
    );
    if let Some(wait) = stream::availability_wait(format, switchy_time::now()) {
        log::debug!(
            "video_source: YouTube video {video_id}'s format {} works in {} ms; waiting",
            format.format_id,
            wait.as_millis()
        );
        switchy_async::time::sleep(wait).await;
    }
    Some(stream::remote_url(video_id, extracted, format))
}

fn auth_error(error: YoutubeAuthError) -> Error {
    Error::Other(Box::new(error))
}

impl YoutubeVideoApi {
    /// A builder for the provider of the profile `auth` signs in, resolving
    /// streams through `streams` (the profile's cache over its extractor).
    #[must_use]
    pub fn builder(auth: YoutubeAuth, streams: Arc<StreamCache>) -> YoutubeVideoApiBuilder {
        YoutubeVideoApiBuilder {
            auth,
            streams,
            transport: None,
            sleeper: None,
            base_url: None,
            context: None,
            sizer: None,
            sync_sleeper: None,
            thumbnail_url: None,
        }
    }

    /// The profile's sign-in.
    #[must_use]
    pub fn youtube_auth(&self) -> &YoutubeAuth {
        &self.inner.auth
    }

    /// The `InnerTube` client.
    #[must_use]
    pub fn client(&self) -> &InnerTubeClient {
        &self.inner.client
    }

    /// The stream cache.
    #[must_use]
    pub fn streams(&self) -> &Arc<StreamCache> {
        &self.inner.streams
    }

    /// The profile's effective settings and the extraction context they
    /// describe. The stream cache is cleared when the context changed since
    /// the last extraction (another sign-in, other cookies, another PO token,
    /// other player clients). A pasted jar whose rotated cookies were saved
    /// is the same session: its streams stay.
    ///
    /// # Errors
    ///
    /// * If the profile's settings can't be read or are invalid
    pub async fn extract_context(&self) -> Result<(YoutubeConfig, ExtractContext), Error> {
        let config = self.inner.auth.config().await.map_err(auth_error)?;
        let context = ExtractContext::from_config(&config);
        let mut session = context.clone();
        if let Some(CookieSource::Netscape { contents }) = &mut session.cookies {
            // Rotations change the stored jar; a new jar is a new sign-in.
            contents.clear();
        }
        let session = (self.inner.auth.session_epoch(), session);
        let changed = {
            let mut last = self
                .inner
                .stream_context
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let changed = last.as_ref().is_some_and(|last| *last != session);
            *last = Some(session);
            changed
        };
        if changed {
            log::debug!("The YouTube extraction settings changed; dropping cached streams");
            self.inner.streams.clear();
        }
        Ok((config, context))
    }

    /// The `InnerTube` client, its cached list cursors forgotten when the
    /// sign-in changed since they were fetched: another session's lists
    /// (a private playlist, or one only signed out) aren't this one's.
    fn lists_client(&self) -> &InnerTubeClient {
        let session = self.inner.auth.session_epoch();
        let changed = {
            let mut last = self
                .inner
                .lists_session
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            last.replace(session).is_some_and(|last| last != session)
        };
        if changed {
            log::debug!("The YouTube sign-in changed; dropping cached list cursors");
            self.inner.client.cursors().clear();
        }
        &self.inner.client
    }

    /// The home page of the channel `channel_id` (kept a while by the
    /// client, so a channel's page asks for it once), its channel's avatar
    /// and banner remembered. `None` when there's no such channel.
    async fn channel_home(&self, channel_id: &Id) -> Result<Option<ChannelPage>, Error> {
        let Some(id) = youtube_id(channel_id) else {
            return Ok(None);
        };
        match self.lists_client().channel_home(id).await {
            Ok(page) => {
                let channel = convert::channel(&page.channel);
                self.inner.known_artwork.remember_channels([&channel]);
                self.inner.known_artwork.remember(
                    VideoArtworkKind::ChannelBanner,
                    &channel.id,
                    &page.channel.banner,
                );
                Ok(Some(page))
            }
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(innertube_error(e)),
        }
    }

    /// A channel's tab, search, or shelf item as a catalog item, remembered
    /// (a video for batch lookups, a channel's or playlist's artwork).
    fn channel_item(&self, item: &SearchItem) -> ChannelItem {
        match item {
            SearchItem::Video(video) => {
                let mut video = convert::video(video);
                // A channel's featured video comes without its thumbnails,
                // which every video has by its id
                if video.thumbnails.is_empty()
                    && let Some(id) = youtube_id(&video.id).filter(|id| is_video_id(id))
                {
                    video.thumbnails = video_thumbnails(&self.inner.thumbnail_url, id);
                }
                self.inner.known_videos.remember([&video]);
                ChannelItem::Video(video)
            }
            SearchItem::Channel(channel) => {
                let channel = convert::channel(channel);
                self.inner.known_artwork.remember_channels([&channel]);
                ChannelItem::Channel(channel)
            }
            SearchItem::Playlist(playlist) => {
                let playlist = convert::playlist(playlist);
                self.inner.known_artwork.remember_playlists([&playlist]);
                ChannelItem::VideoPlaylist(playlist)
            }
        }
    }

    /// A page of a channel's items as catalog items: it, and every page
    /// fetched after it, remembered ([`Self::channel_item`]).
    fn channel_items(
        &self,
        page: moosicbox_paging::PagingResponse<SearchItem, InnerTubeError>,
    ) -> PagingResponse<ChannelItem, Error> {
        let api = self.clone();
        page.map(move |item| api.channel_item(&item))
            .map_err(innertube_error)
    }

    /// Runs a library flow (`moosicbox_library::video`) with the provider's
    /// catalog as the source: the library links the item to its `YouTube` id,
    /// and nothing calls back into the provider's own library methods.
    async fn with_library(
        &self,
        add: impl AsyncFnOnce(&Catalog<'_>) -> Result<(), moosicbox_library::video::LibraryVideoError>,
    ) -> Result<(), Error> {
        add(&Catalog::new(self)).await.map_err(Into::into)
    }

    /// The settings the provider offers: the preferred audio-only format and
    /// the account sync interval, with the profile's own values.
    ///
    /// # Errors
    ///
    /// * If the stored settings can't be read
    pub async fn source_settings(&self) -> Result<Vec<SourceSetting>, Error> {
        let stored = self.inner.auth.stored().await.map_err(auth_error)?;
        let format = stored
            .settings
            .preferred_audio_format
            .map(|x| x.as_str().to_string());
        let interval = stored.settings.sync_interval_secs.map(|x| x.to_string());
        Ok(vec![
            SourceSetting {
                name: PREFERRED_AUDIO_FORMAT_SETTING.to_string(),
                label: "Preferred audio format".to_string(),
                description: Some(
                    "AUTO (Opus, which beats AAC at every bitrate YouTube serves), OPUS, or AAC"
                        .to_string(),
                ),
                is_set: format.is_some(),
                choices: PreferredAudioFormat::ALL
                    .iter()
                    .map(|format| format.as_str().to_string())
                    .collect(),
                value: format,
                secret: false,
            },
            SourceSetting {
                name: SYNC_INTERVAL_SETTING.to_string(),
                label: "Account sync interval (seconds)".to_string(),
                description: Some(format!(
                    "How often a signed-in account's liked videos, subscriptions, and \
                     playlists sync into the library; empty syncs only when asked (at least \
                     {} s)",
                    moosicbox_youtube_models::config::MIN_SYNC_INTERVAL.as_secs()
                )),
                is_set: interval.is_some(),
                choices: vec![],
                value: interval,
                secret: false,
            },
        ])
    }

    /// Saves new values of the settings [`Self::source_settings`] lists, by
    /// name. An empty value clears a setting, so lower layers (the
    /// environment, the config file, the default) show through.
    ///
    /// # Errors
    ///
    /// * If a name isn't one of the settings, or a value doesn't parse
    /// * If the merged settings would be invalid (an interval below the
    ///   minimum), in which case nothing is saved
    /// * If the settings can't be read or saved
    pub async fn save_source_settings(
        &self,
        values: &BTreeMap<String, String>,
    ) -> Result<YoutubeConfig, Error> {
        let mut settings: YoutubeConfigLayer =
            self.inner.auth.stored().await.map_err(auth_error)?.settings;
        for (name, value) in values {
            let value = value.trim();
            match name.as_str() {
                PREFERRED_AUDIO_FORMAT_SETTING => {
                    settings.preferred_audio_format = (!value.is_empty())
                        .then(|| value.parse::<PreferredAudioFormat>())
                        .transpose()
                        .map_err(|e| setting_error(format!("Invalid {name}: {e}")))?;
                }
                SYNC_INTERVAL_SETTING => {
                    settings.sync_interval_secs = (!value.is_empty())
                        .then(|| value.parse::<u64>())
                        .transpose()
                        .map_err(|e| setting_error(format!("Invalid {name}: {e}")))?;
                }
                _ => return Err(setting_error(format!("Unknown YouTube setting '{name}'"))),
            }
        }
        self.inner
            .auth
            .save_settings(settings)
            .await
            .map_err(auth_error)
    }
}

#[async_trait]
impl VideoApi for YoutubeVideoApi {
    fn source(&self) -> &ApiSource {
        &API_SOURCE
    }

    async fn video(&self, video_id: &Id) -> Result<Option<Video>, Error> {
        let Some(id) = youtube_id(video_id).filter(|id| is_video_id(id)) else {
            return Ok(None);
        };
        match self.inner.client.player(id).await {
            Ok(response) => Ok(match (response.playability, response.details) {
                (Playability::Unavailable { .. }, _) | (_, None) => None,
                (_, Some(details)) => Some(convert::video_details(&details)),
            }),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(innertube_error(e)),
        }
    }

    /// The videos this provider has listed or found are answered as they
    /// were listed; the rest are looked up (`player`), all at once.
    async fn lookup_videos(&self, video_ids: &[Id]) -> Result<Vec<Video>, Error> {
        let lookups = video_ids.iter().map(|id| async move {
            match self.inner.known_videos.get(id) {
                Some(video) => Ok(Some(video)),
                None => self.video(id).await,
            }
        });
        switchy_async::future::join_all(lookups)
            .await
            .into_iter()
            .filter_map(Result::transpose)
            .collect()
    }

    /// The watch page (`next`) and the video's metadata (`player`), asked
    /// for at once: the watch page has the chapters, likes, channel, and
    /// related videos, the metadata the duration, thumbnails, exact publish
    /// time, tags, and category (see [`convert::video_page`]). Without the
    /// metadata the watch page alone is the page.
    async fn video_page(&self, video_id: &Id) -> Result<Option<VideoPage>, Error> {
        let Some(id) = youtube_id(video_id).filter(|id| is_video_id(id)) else {
            return Ok(None);
        };
        let (watch, player) = switchy_async::futures::future::join(
            self.inner.client.watch(id, None),
            self.inner.client.player(id),
        )
        .await;
        let details = match player {
            Ok(response) => match (response.playability, response.details) {
                (Playability::Unavailable { .. }, None) => return Ok(None),
                (_, details) => details,
            },
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => {
                log::warn!("video_page: YouTube video {id}'s metadata failed: {e}");
                None
            }
        };
        let page = match watch {
            Ok(watch) => convert::video_page(&watch, details.as_ref()),
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => return Err(innertube_error(e)),
        };
        self.inner
            .known_videos
            .remember(std::iter::once(&page.video).chain(&page.related));
        Ok(Some(page))
    }

    async fn videos(
        &self,
        video_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        match video_ids {
            Some(video_ids) => Ok(page_of(self.lookup_videos(video_ids).await?, offset, limit)),
            None => library::videos(self, offset, limit).await,
        }
    }

    async fn add_video(&self, video_id: &Id) -> Result<(), Error> {
        self.with_library(async |catalog| {
            moosicbox_library::video::add_video(catalog, self.inner.auth.db(), video_id)
                .await
                .map(|_| ())
        })
        .await
    }

    async fn remove_video(&self, video_id: &Id) -> Result<(), Error> {
        self.with_library(async |catalog| {
            moosicbox_library::video::remove_video(catalog, self.inner.auth.db(), video_id)
                .await
                .map(|_| ())
        })
        .await
    }

    async fn channel(&self, channel_id: &Id) -> Result<Option<Channel>, Error> {
        Ok(self
            .channel_home(channel_id)
            .await?
            .map(|page| convert::channel(&page.channel)))
    }

    async fn channels(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Channel, Error> {
        let channels = library::channels(self, offset, limit).await?;
        self.inner.known_artwork.remember_channels(channels.items());
        Ok(channels)
    }

    async fn add_channel(&self, channel_id: &Id) -> Result<(), Error> {
        self.with_library(async |catalog| {
            moosicbox_library::video::add_channel(catalog, self.inner.auth.db(), channel_id)
                .await
                .map(|_| ())
        })
        .await
    }

    async fn remove_channel(&self, channel_id: &Id) -> Result<(), Error> {
        self.with_library(async |catalog| {
            moosicbox_library::video::remove_channel(catalog, self.inner.auth.db(), channel_id)
                .await
                .map(|_| ())
        })
        .await
    }

    async fn channel_videos(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        let Some(id) = youtube_id(channel_id) else {
            return Ok(page_of(vec![], offset, limit));
        };
        let (offset, limit) = window(offset, limit);
        let videos = self
            .lists_client()
            .channel_videos_paged(id, offset, limit)
            .await
            .map_err(innertube_error)?
            .map(|video| convert::video(&video))
            .map_err(innertube_error);
        self.inner.known_videos.remember(videos.items());
        Ok(videos)
    }

    async fn channel_playlists(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, Error> {
        let Some(id) = youtube_id(channel_id) else {
            return Ok(page_of(vec![], offset, limit));
        };
        let (offset, limit) = window(offset, limit);
        let playlists = self
            .lists_client()
            .channel_playlists_paged(id, offset, limit)
            .await
            .map_err(innertube_error)?
            .map(|playlist| convert::playlist(&playlist))
            .map_err(innertube_error);
        self.inner
            .known_artwork
            .remember_playlists(playlists.items());
        Ok(playlists)
    }

    /// The tabs the channel's home page lists (the ones `ChannelTab`
    /// names), its search, and its about (what its header's "more" opens,
    /// else what its header says: see [`Self::channel_about`]).
    async fn channel_tabs(&self, channel_id: &Id) -> Result<ChannelTabs, Error> {
        Ok(self
            .channel_home(channel_id)
            .await?
            .map_or_default(|page| ChannelTabs {
                tabs: page.tabs,
                search: true,
                about: true,
            }))
    }

    /// A tab's items, sorted by its chip for `sort` (a sort the tab has no
    /// chip for is unsupported).
    async fn channel_tab_items(
        &self,
        channel_id: &Id,
        tab: ChannelTab,
        sort: Option<ChannelSort>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<ChannelItem, Error> {
        let Some(id) = youtube_id(channel_id) else {
            return Ok(page_of(vec![], offset, limit));
        };
        if let Some(sort) = sort
            && !self.channel_sorts(channel_id, tab).await?.contains(&sort)
        {
            log::debug!("The channel {id}'s {tab} tab can't be sorted {sort}");
            return Err(Error::UnsupportedAction("channel_tab_items sorted"));
        }
        let (offset, limit) = window(offset, limit);
        let page = self
            .lists_client()
            .channel_sorted_paged(id, tab, sort, offset, limit)
            .await
            .map_err(innertube_error)?;
        Ok(self.channel_items(page))
    }

    async fn channel_sorts(
        &self,
        channel_id: &Id,
        tab: ChannelTab,
    ) -> Result<Vec<ChannelSort>, Error> {
        let Some(id) = youtube_id(channel_id) else {
            return Ok(vec![]);
        };
        self.lists_client()
            .channel_sorts(id, tab)
            .await
            .map_err(innertube_error)
    }

    async fn channel_shelves(&self, channel_id: &Id) -> Result<Vec<ChannelShelf>, Error> {
        Ok(self.channel_home(channel_id).await?.map_or_default(|page| {
            page.shelves
                .iter()
                .map(|shelf| ChannelShelf {
                    title: shelf.title.clone(),
                    items: shelf
                        .items
                        .iter()
                        .map(|item| self.channel_item(item))
                        .collect(),
                })
                .collect()
        }))
    }

    async fn channel_search(
        &self,
        channel_id: &Id,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<ChannelItem, Error> {
        let Some(id) = youtube_id(channel_id) else {
            return Ok(page_of(vec![], offset, limit));
        };
        let (offset, limit) = window(offset, limit);
        let page = self
            .lists_client()
            .channel_search_paged(id, query, offset, limit)
            .await
            .map_err(innertube_error)?;
        Ok(self.channel_items(page))
    }

    /// The about its header's "more" opens, with the channel's banner; a
    /// channel without one has what its header says.
    async fn channel_about(&self, channel_id: &Id) -> Result<Option<ChannelAbout>, Error> {
        let Some(home) = self.channel_home(channel_id).await? else {
            return Ok(None);
        };
        let channel = convert::channel(&home.channel);
        let about = match youtube_id(channel_id) {
            Some(id) => self
                .lists_client()
                .channel_about(id)
                .await
                .map_err(innertube_error)?,
            None => None,
        };
        Ok(Some(match about {
            Some(about) => ChannelAbout {
                description: about.description.or_else(|| channel.description.clone()),
                video_count: about.video_count.or(channel.video_count),
                subscriber_count: about.subscriber_count.or(channel.subscriber_count),
                banner: channel.banner.clone(),
                ..about
            },
            None => ChannelAbout::of(&channel),
        }))
    }

    fn supports_channel_search(&self) -> bool {
        true
    }

    fn supports_channel_about(&self) -> bool {
        true
    }

    async fn video_playlist(&self, playlist_id: &Id) -> Result<Option<VideoPlaylist>, Error> {
        let Some(id) = youtube_id(playlist_id) else {
            return Ok(None);
        };
        match self.inner.client.playlist(id).await {
            Ok(page) => {
                let playlist = convert::playlist(&page.playlist);
                self.inner.known_artwork.remember_playlists([&playlist]);
                Ok(Some(playlist))
            }
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(innertube_error(e)),
        }
    }

    async fn video_playlists(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, Error> {
        let playlists = library::video_playlists(self, offset, limit).await?;
        self.inner
            .known_artwork
            .remember_playlists(playlists.items());
        Ok(playlists)
    }

    /// The signed-in account's photo, once the settings looked the account
    /// up (never asks `YouTube`).
    async fn account_artwork(&self) -> Result<Vec<Thumbnail>, Error> {
        Ok(self
            .inner
            .auth
            .current_account()
            .and_then(|account| account.photo_url)
            .map_or_default(|url| vec![Thumbnail::new(url)]))
    }

    /// A video's thumbnails are known from its id (see [`video_thumbnails`]);
    /// a channel's avatar and banner and a playlist's thumbnail are the ones
    /// this provider has listed, found (searches), or looked up already, or
    /// looked up.
    async fn artwork(&self, kind: VideoArtworkKind, id: &Id) -> Result<Vec<Thumbnail>, Error> {
        if kind != VideoArtworkKind::Video
            && let Some(thumbnails) = self.inner.known_artwork.get(kind, id)
        {
            return Ok(thumbnails);
        }
        match kind {
            VideoArtworkKind::Video => Ok(youtube_id(id)
                .filter(|id| is_video_id(id))
                .map_or_default(|id| video_thumbnails(&self.inner.thumbnail_url, id))),
            VideoArtworkKind::Channel => Ok(self
                .channel(id)
                .await?
                .map_or_default(|channel| channel.thumbnails)),
            VideoArtworkKind::VideoPlaylist => Ok(self
                .video_playlist(id)
                .await?
                .map_or_default(|playlist| playlist.thumbnails)),
            // Looking the channel up remembers its banner in every size
            VideoArtworkKind::ChannelBanner => Ok(self
                .channel_home(id)
                .await?
                .map_or_default(|page| page.channel.banner)),
        }
    }

    async fn video_playlist_items(
        &self,
        playlist_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        let Some(id) = youtube_id(playlist_id) else {
            return Ok(page_of(vec![], offset, limit));
        };
        let (offset, limit) = window(offset, limit);
        let videos = self
            .lists_client()
            .playlist_videos_paged(id, offset, limit)
            .await
            .map_err(innertube_error)?
            .map(|video| convert::video(&video))
            .map_err(innertube_error);
        self.inner.known_videos.remember(videos.items());
        Ok(videos)
    }

    async fn add_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        self.with_library(async |catalog| {
            moosicbox_library::video::add_video_playlist(catalog, self.inner.auth.db(), playlist_id)
                .await
                .map(|_| ())
        })
        .await
    }

    async fn remove_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        self.with_library(async |catalog| {
            moosicbox_library::video::remove_video_playlist(
                catalog,
                self.inner.auth.db(),
                playlist_id,
            )
            .await
            .map(|_| ())
        })
        .await
    }

    async fn video_source(
        &self,
        video: VideoOrId,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        let Some(video_id) = video_youtube_id(&video).filter(|id| is_video_id(id)) else {
            log::debug!("video_source: {:?} has no YouTube video id", video.id());
            return Ok(None);
        };
        let (config, context) = self.extract_context().await?;
        let extracted = self
            .inner
            .streams
            .resolve(&video_id, &context)
            .await
            .map_err(extract_error)?;
        Ok(selected_source(&video_id, &extracted, &config, quality).await)
    }

    /// googlevideo refused `refused`'s URL: the stream cache drops the
    /// extraction it came from and extracts the video again, once
    /// ([`StreamCache::report_forbidden_url`]). A URL refused again after
    /// that is an error ([`crate::extract::ExtractError::Outdated`]: the
    /// extractor is possibly outdated, which `/youtube/status` reports).
    async fn refresh_video_source(
        &self,
        video: VideoOrId,
        refused: &MediaStreamSource,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        let MediaStreamSource::RemoteUrl { url, .. } = refused else {
            return self.video_source(video, quality).await;
        };
        let Some(video_id) = video_youtube_id(&video).filter(|id| is_video_id(id)) else {
            log::debug!(
                "refresh_video_source: {:?} has no YouTube video id",
                video.id()
            );
            return Ok(None);
        };
        log::debug!("refresh_video_source: googlevideo refused YouTube video {video_id}'s stream");
        let (config, context) = self.extract_context().await?;
        let extracted = self
            .inner
            .streams
            .report_forbidden_url(&video_id, url, &context)
            .await
            .map_err(extract_error)?;
        Ok(selected_source(&video_id, &extracted, &config, quality).await)
    }

    async fn video_size(
        &self,
        video: VideoOrId,
        source: &MediaStreamSource,
        quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error> {
        let _ = quality;
        let MediaStreamSource::RemoteUrl { url, headers, .. } = source else {
            return Ok(None);
        };
        if let Some(size) = video_youtube_id(&video)
            .and_then(|id| self.inner.streams.peek(&id))
            .and_then(|extracted| stream::extracted_size(&extracted, url))
        {
            return Ok(Some(size));
        }
        self.inner
            .sizer
            .size(url, headers.as_deref().unwrap_or_default())
            .await
            .map_err(|e| Error::Other(Box::new(e)))
    }

    fn auth(&self) -> Option<&ApiAuth> {
        Some(self.inner.auth.api_auth())
    }

    async fn settings(&self) -> Result<Vec<SourceSetting>, Error> {
        self.source_settings().await
    }

    async fn set_settings(&self, values: BTreeMap<String, String>) -> Result<(), Error> {
        self.save_source_settings(&values).await.map(|_| ())
    }

    fn supports_library(&self) -> bool {
        true
    }

    fn supports_search(&self) -> bool {
        true
    }

    async fn search(
        &self,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> Result<ApiSearchResultsResponse, Error> {
        let (offset, limit) = window(offset, limit);
        let page = self
            .lists_client()
            .search_paged(query, SearchFilter::All, offset, limit)
            .await
            .map_err(innertube_error)?;
        let results = page
            .page
            .into_items()
            .into_iter()
            .map(|item| match item {
                SearchItem::Video(video) => {
                    let video = convert::video(&video);
                    self.inner.known_videos.remember([&video]);
                    ApiGlobalSearchResult::Video(video.into())
                }
                SearchItem::Channel(channel) => {
                    let channel = convert::channel(&channel);
                    self.inner.known_artwork.remember_channels([&channel]);
                    ApiGlobalSearchResult::Channel(channel.into())
                }
                SearchItem::Playlist(playlist) => {
                    let playlist = convert::playlist(&playlist);
                    self.inner.known_artwork.remember_playlists([&playlist]);
                    ApiGlobalSearchResult::VideoPlaylist(playlist.into())
                }
            })
            .collect::<Vec<_>>();
        Ok(ApiSearchResultsResponse {
            position: offset.saturating_add(u32::try_from(results.len()).unwrap_or(u32::MAX)),
            results,
        })
    }
}

/// Each profile's [`YoutubeVideoApi`], for the routes that act on the
/// provider itself (account sync). Cheap to clone: clones share the
/// registry.
#[derive(Debug, Clone, Default)]
pub struct YoutubeVideoApis {
    profiles: Arc<Mutex<BTreeMap<String, YoutubeVideoApi>>>,
}

impl YoutubeVideoApis {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `api` as `profile`'s provider (replacing an earlier one).
    pub fn insert(&self, profile: impl Into<String>, api: YoutubeVideoApi) {
        self.profiles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(profile.into(), api);
    }

    /// `profile`'s provider, if one is registered.
    #[must_use]
    pub fn get(&self, profile: &str) -> Option<YoutubeVideoApi> {
        self.profiles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(profile)
            .cloned()
    }

    /// Every registered profile and its provider, by profile name.
    #[must_use]
    pub fn all(&self) -> Vec<(String, YoutubeVideoApi)> {
        self.profiles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(profile, api)| (profile.clone(), api.clone()))
            .collect()
    }

    /// A handle on the registry that doesn't keep it alive.
    #[cfg(feature = "ytdlp")]
    pub(crate) fn downgrade(&self) -> std::sync::Weak<Mutex<BTreeMap<String, YoutubeVideoApi>>> {
        Arc::downgrade(&self.profiles)
    }

    /// The registry `weak` is a handle on, if it is still alive.
    #[cfg(feature = "ytdlp")]
    pub(crate) fn upgrade(
        weak: &std::sync::Weak<Mutex<BTreeMap<String, YoutubeVideoApi>>>,
    ) -> Option<Self> {
        weak.upgrade().map(|profiles| Self { profiles })
    }

    /// Forgets `profile`'s provider (the profile was removed), stopping its
    /// periodic sync. Returns it.
    pub fn remove(&self, profile: &str) -> Option<YoutubeVideoApi> {
        let api = self
            .profiles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(profile);
        if let Some(api) = &api {
            api.stop_periodic_sync();
        }
        api
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::ApiSources;
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn not_found_answers_are_told_apart_from_failures() {
        for (error, not_found) in [
            (
                InnerTubeError::Http {
                    status: 404,
                    message: None,
                },
                true,
            ),
            (
                InnerTubeError::Http {
                    status: 400,
                    message: Some("Request contains an invalid argument.".into()),
                },
                true,
            ),
            (
                InnerTubeError::Parse(ParseError::Alert("The playlist does not exist.".into())),
                true,
            ),
            (
                InnerTubeError::Http {
                    status: 500,
                    message: None,
                },
                false,
            ),
            (InnerTubeError::RateLimited { retries: 3 }, false),
            (InnerTubeError::NotSignedIn, false),
            (
                InnerTubeError::Parse(ParseError::Missing {
                    endpoint: "browse",
                    what: "channel metadata",
                }),
                false,
            ),
        ] {
            assert_eq!(is_not_found(&error), not_found, "{error}");
        }
        assert!(matches!(
            innertube_error(InnerTubeError::NotSignedIn),
            Error::Unauthorized
        ));
        assert!(matches!(
            innertube_error(InnerTubeError::RateLimited { retries: 1 }),
            Error::Other(_)
        ));
    }

    #[test]
    fn videos_are_resolved_by_their_youtube_id() {
        let id = |id: &str| Id::String(id.to_string());
        assert_eq!(
            video_youtube_id(&VideoOrId::Id(id("SkVqJ1SGeL0"))).as_deref(),
            Some("SkVqJ1SGeL0")
        );
        assert_eq!(video_youtube_id(&VideoOrId::Id(Id::Number(7))), None);
        assert_eq!(video_youtube_id(&VideoOrId::Id(id(""))), None);

        // A library video plays by the YouTube id among its sources.
        let library = Video {
            id: Id::Number(3),
            api_source: ApiSource::library(),
            sources: ApiSources::default().with_source(API_SOURCE.clone(), id("SkVqJ1SGeL0")),
            ..Video::default()
        };
        assert_eq!(
            video_youtube_id(&library.clone().into()).as_deref(),
            Some("SkVqJ1SGeL0")
        );
        assert_eq!(
            video_youtube_id(
                &Video {
                    sources: ApiSources::default(),
                    ..library
                }
                .into()
            ),
            None
        );
        assert_eq!(
            video_youtube_id(
                &Video {
                    id: id("jNQXAC9IVRw"),
                    api_source: API_SOURCE.clone(),
                    ..Video::default()
                }
                .into()
            )
            .as_deref(),
            Some("jNQXAC9IVRw")
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn pages_of_known_items_have_a_total_and_fetch_further_windows() {
        let page = page_of(vec![1, 2, 3, 4, 5], Some(1), Some(2));
        assert_eq!(page.items(), [2, 3]);
        assert_eq!(page.total(), Some(5));
        assert!(page.has_more());
        let next = (page.fetch.lock().await)(3, 5).await.unwrap();
        assert_eq!(next.items(), [4, 5]);
        assert!(!next.has_more());
        assert_eq!(
            page_of(vec![1, 2], None, None)
                .with_rest_of_items_in_batches()
                .await
                .unwrap(),
            [1, 2]
        );
        assert_eq!(window(None, None), (0, DEFAULT_PAGE_SIZE));
        assert_eq!(window(Some(5), Some(7)), (5, 7));
    }
}
