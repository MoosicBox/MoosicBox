//! Fake music and video APIs for tests of code built on [`crate::MediaApis`].
//!
//! [`FakeMusicApi`] and [`FakeVideoApi`] serve what they're built with,
//! resolve every item they have to a `RemoteUrl` naming its source and id
//! (`music://<source>/<id>`, `video://<source>/<id>`) unless they're given
//! its streams, and record what they're asked to save, change, or resolve.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex, PoisonError},
};

use async_trait::async_trait;
use moosicbox_api_auth::ApiAuth;
use moosicbox_menu_models::AlbumVersion;
use moosicbox_music_api::{
    MusicApi, TrackOrId,
    models::{
        AlbumOrder, AlbumOrderDirection, AlbumsRequest, ArtistOrder, ArtistOrderDirection,
        MediaQualityRequest, MediaRef, MediaStreamSource, SourceSetting, StreamFormat, TrackOrder,
        TrackOrderDirection,
        search::api::{ApiGlobalSearchResult, ApiSearchResultsResponse},
    },
};
use moosicbox_music_models::{Album, AlbumType, ApiSource, Artist, PlaybackQuality, Track, id::Id};
use moosicbox_paging::{Page, PagingResponse, PagingResult};
use moosicbox_video_api::VideoApi;
use moosicbox_video_models::{
    Channel, ChannelAbout, ChannelItem, ChannelLink, ChannelShelf, ChannelSort, ChannelTab,
    ChannelTabs, Thumbnail, Video, VideoOrId, VideoPage, VideoPlaylist, VideoSource,
};

/// Pages through `items`.
fn paged<T: Clone + Send + Sync + 'static, E: Send + 'static>(
    items: Vec<T>,
    offset: Option<u32>,
    limit: Option<u32>,
) -> PagingResponse<T, E> {
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(100);
    let total = u32::try_from(items.len()).unwrap_or(u32::MAX);
    let page = items
        .iter()
        .skip(offset as usize)
        .take(limit as usize)
        .cloned()
        .collect();

    PagingResponse::new(
        Page::WithTotal {
            items: page,
            offset,
            limit,
            total,
        },
        move |offset, limit| {
            let items = items.clone();
            Box::pin(async move { Ok(paged(items, Some(offset), Some(limit))) })
        },
    )
}

fn search_failure() -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(std::io::Error::other("search failed"))
}

/// The size a fake API gives every stream.
pub const FAKE_STREAM_SIZE: u64 = 1234;

/// The streams a fake API resolves its items to, by item id, and the items
/// it was asked to resolve.
#[derive(Clone, Default)]
pub struct FakeStreams {
    streams: Arc<Mutex<BTreeMap<Id, VecDeque<MediaStreamSource>>>>,
    /// Every item id a stream was resolved for, in order.
    pub resolved: Arc<Mutex<Vec<Id>>>,
    /// Every stream reported refused by its upstream (a video's
    /// `refresh_video_source`), by URL, in order.
    pub refused: Arc<Mutex<Vec<String>>>,
}

impl FakeStreams {
    fn add(&self, id: Id, streams: Vec<MediaStreamSource>) {
        self.streams.lock().unwrap().insert(id, streams.into());
    }

    /// The next stream given for `id` (the last one repeats), else `default`.
    fn resolve(&self, id: &Id, default: impl FnOnce() -> MediaStreamSource) -> MediaStreamSource {
        self.resolved.lock().unwrap().push(id.clone());
        let mut streams = self.streams.lock().unwrap();
        match streams.get_mut(id) {
            Some(queue) if queue.len() > 1 => queue.pop_front().unwrap_or_else(default),
            Some(queue) => queue.front().cloned().unwrap_or_else(default),
            None => default(),
        }
    }

    /// The size of `stream`: a stream given with `with_streams` is sized as it is (a local
    /// file's length; a remote one's is unknown), any other is [`FAKE_STREAM_SIZE`].
    fn size(&self, stream: &MediaStreamSource) -> Option<u64> {
        if !self
            .streams
            .lock()
            .unwrap()
            .contains_key(&stream.media().id)
        {
            return Some(FAKE_STREAM_SIZE);
        }
        match stream {
            MediaStreamSource::LocalFilePath { path, .. } => {
                std::fs::metadata(path).ok().map(|metadata| metadata.len())
            }
            MediaStreamSource::RemoteUrl { .. } | MediaStreamSource::Segmented { .. } => None,
        }
    }

    /// The URLs of the streams reported refused by their upstream, in order.
    #[must_use]
    pub fn refused_urls(&self) -> Vec<String> {
        self.refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// How many times a stream was resolved for `id`.
    #[must_use]
    pub fn resolutions(&self, id: &Id) -> usize {
        self.resolved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|x| *x == id)
            .count()
    }
}

/// A fake music API.
#[derive(Clone)]
pub struct FakeMusicApi {
    source: ApiSource,
    tracks: Vec<Track>,
    /// What the next track lookups fail with.
    track_failures: Arc<Mutex<VecDeque<u16>>>,
    artists: Vec<Artist>,
    albums: Vec<Album>,
    auth: Option<ApiAuth>,
    settings: Vec<SourceSetting>,
    search: Option<Result<Vec<ApiGlobalSearchResult>, ()>>,
    /// Every settings save, in order.
    pub saved_settings: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
    /// The streams its tracks resolve to, and what was resolved.
    pub streams: FakeStreams,
}

impl FakeMusicApi {
    /// A music API for `source` without tracks, auth, settings, or search.
    #[must_use]
    pub fn new(source: ApiSource) -> Self {
        Self {
            source,
            tracks: vec![],
            track_failures: Arc::new(Mutex::new(VecDeque::new())),
            artists: vec![],
            albums: vec![],
            auth: None,
            settings: vec![],
            search: None,
            saved_settings: Arc::new(Mutex::new(vec![])),
            streams: FakeStreams::default(),
        }
    }

    /// Has `tracks`.
    #[must_use]
    pub fn with_tracks(mut self, tracks: Vec<Track>) -> Self {
        self.tracks = tracks;
        self
    }

    /// Answers its first track lookups with these HTTP statuses, one each.
    #[must_use]
    pub fn with_track_failures(mut self, statuses: impl IntoIterator<Item = u16>) -> Self {
        self.track_failures = Arc::new(Mutex::new(statuses.into_iter().collect()));
        self
    }

    /// Has `artists`.
    #[must_use]
    pub fn with_artists(mut self, artists: Vec<Artist>) -> Self {
        self.artists = artists;
        self
    }

    /// Has `albums`.
    #[must_use]
    pub fn with_albums(mut self, albums: Vec<Album>) -> Self {
        self.albums = albums;
        self
    }

    /// Resolves track `id` to `streams`, one per resolution (the last one
    /// repeats), instead of its `music://` URL.
    #[must_use]
    pub fn with_streams(self, id: impl Into<Id>, streams: Vec<MediaStreamSource>) -> Self {
        self.streams.add(id.into(), streams);
        self
    }

    /// Signs in with `auth`.
    #[must_use]
    pub fn with_auth(mut self, auth: ApiAuth) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Offers `settings`.
    #[must_use]
    pub fn with_settings(mut self, settings: Vec<SourceSetting>) -> Self {
        self.settings = settings;
        self
    }

    /// Searches, finding `results` for any query.
    #[must_use]
    pub fn with_search(mut self, results: Vec<ApiGlobalSearchResult>) -> Self {
        self.search = Some(Ok(results));
        self
    }

    /// Searches, failing every search.
    #[must_use]
    pub fn with_failing_search(mut self) -> Self {
        self.search = Some(Err(()));
        self
    }

    /// Boxes this API the way registries hold it.
    #[must_use]
    pub fn boxed(self) -> Arc<Box<dyn MusicApi>> {
        Arc::new(Box::new(self))
    }
}

#[async_trait]
impl MusicApi for FakeMusicApi {
    fn source(&self) -> &ApiSource {
        &self.source
    }

    async fn artists(
        &self,
        _offset: Option<u32>,
        _limit: Option<u32>,
        _order: Option<ArtistOrder>,
        _order_direction: Option<ArtistOrderDirection>,
    ) -> PagingResult<Artist, moosicbox_music_api::Error> {
        Ok(PagingResponse::empty())
    }

    async fn artist(&self, artist_id: &Id) -> Result<Option<Artist>, moosicbox_music_api::Error> {
        Ok(self.artists.iter().find(|x| &x.id == artist_id).cloned())
    }

    async fn add_artist(&self, _artist_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(())
    }

    async fn remove_artist(&self, _artist_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(())
    }

    async fn albums(
        &self,
        _request: &AlbumsRequest,
    ) -> PagingResult<Album, moosicbox_music_api::Error> {
        Ok(PagingResponse::empty())
    }

    async fn album(&self, album_id: &Id) -> Result<Option<Album>, moosicbox_music_api::Error> {
        Ok(self.albums.iter().find(|x| &x.id == album_id).cloned())
    }

    async fn album_versions(
        &self,
        _album_id: &Id,
        _offset: Option<u32>,
        _limit: Option<u32>,
    ) -> PagingResult<AlbumVersion, moosicbox_music_api::Error> {
        Ok(PagingResponse::empty())
    }

    async fn artist_albums(
        &self,
        _artist_id: &Id,
        _album_type: Option<AlbumType>,
        _offset: Option<u32>,
        _limit: Option<u32>,
        _order: Option<AlbumOrder>,
        _order_direction: Option<AlbumOrderDirection>,
    ) -> PagingResult<Album, moosicbox_music_api::Error> {
        Ok(PagingResponse::empty())
    }

    async fn add_album(&self, _album_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(())
    }

    async fn remove_album(&self, _album_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(())
    }

    async fn tracks(
        &self,
        track_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
        _order: Option<TrackOrder>,
        _order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<Track, moosicbox_music_api::Error> {
        let tracks = track_ids.map_or_else(
            || self.tracks.clone(),
            |ids| {
                ids.iter()
                    .filter_map(|id| self.tracks.iter().find(|x| &x.id == id).cloned())
                    .collect()
            },
        );
        Ok(paged(tracks, offset, limit))
    }

    async fn track(&self, track_id: &Id) -> Result<Option<Track>, moosicbox_music_api::Error> {
        let failure = self
            .track_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        if let Some(status) = failure {
            return Err(moosicbox_music_api::Error::HttpStatus {
                status,
                source: format!("the API answered with {status}").into(),
            });
        }
        Ok(self.tracks.iter().find(|x| &x.id == track_id).cloned())
    }

    async fn album_tracks(
        &self,
        album_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
        _order: Option<TrackOrder>,
        _order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<Track, moosicbox_music_api::Error> {
        let tracks = self
            .tracks
            .iter()
            .filter(|x| &x.album_id == album_id)
            .cloned()
            .collect();
        Ok(paged(tracks, offset, limit))
    }

    async fn add_track(&self, _track_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(())
    }

    async fn remove_track(&self, _track_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        Ok(())
    }

    async fn media_source(
        &self,
        track: TrackOrId,
        _quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, moosicbox_music_api::Error> {
        if !self.tracks.iter().any(|x| &x.id == track.id()) {
            return Ok(None);
        }
        Ok(Some(self.streams.resolve(track.id(), || {
            MediaStreamSource::RemoteUrl {
                url: format!("music://{}/{}", self.source, track.id()),
                format: StreamFormat::unknown_audio(),
                media: MediaRef::track(track.id().clone(), self.source.clone()),
                headers: None,
                expires_at: None,
            }
        })))
    }

    async fn media_size(
        &self,
        _track: TrackOrId,
        source: &MediaStreamSource,
        _quality: PlaybackQuality,
    ) -> Result<Option<u64>, moosicbox_music_api::Error> {
        Ok(self.streams.size(source))
    }

    fn auth(&self) -> Option<&ApiAuth> {
        self.auth.as_ref()
    }

    async fn settings(&self) -> Result<Vec<SourceSetting>, moosicbox_music_api::Error> {
        Ok(self.settings.clone())
    }

    async fn set_settings(
        &self,
        values: BTreeMap<String, String>,
    ) -> Result<(), moosicbox_music_api::Error> {
        if self.settings.is_empty() {
            return Err(moosicbox_music_api::Error::UnsupportedAction(
                "set_settings",
            ));
        }
        self.saved_settings.lock().unwrap().push(values);
        Ok(())
    }

    fn supports_search(&self) -> bool {
        self.search.is_some()
    }

    async fn search(
        &self,
        _query: &str,
        _offset: Option<u32>,
        _limit: Option<u32>,
    ) -> Result<ApiSearchResultsResponse, moosicbox_music_api::Error> {
        match &self.search {
            Some(Ok(results)) => Ok(results.clone().into()),
            Some(Err(())) => Err(moosicbox_music_api::Error::Other(search_failure())),
            None => Err(moosicbox_music_api::Error::UnsupportedAction("search")),
        }
    }
}

/// What a [`FakeVideoApi`] was asked to add to or remove from its library,
/// by kind, as `"add:<id>"` or `"remove:<id>"`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LibraryChanges {
    /// Video changes.
    pub videos: Vec<String>,
    /// Channel changes.
    pub channels: Vec<String>,
    /// Video playlist changes.
    pub playlists: Vec<String>,
}

/// A fake video API.
#[derive(Clone)]
pub struct FakeVideoApi {
    source: ApiSource,
    videos: Vec<Video>,
    channels: Vec<Channel>,
    playlists: Vec<(VideoPlaylist, Vec<Id>)>,
    related: Vec<(Id, Vec<Id>)>,
    library: bool,
    auth: Option<ApiAuth>,
    settings: Vec<SourceSetting>,
    search: Option<Result<Vec<ApiGlobalSearchResult>, ()>>,
    account_artwork: Vec<Thumbnail>,
    channel_pages: bool,
    downloads: bool,
    /// Every settings save, in order.
    pub saved_settings: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
    /// What it was asked to add and remove.
    pub changes: Arc<Mutex<LibraryChanges>>,
    kept: Arc<Mutex<BTreeSet<Id>>>,
    /// The streams its videos resolve to, and what was resolved.
    pub streams: FakeStreams,
}

impl FakeVideoApi {
    /// A video API for `source` with nothing in it.
    #[must_use]
    pub fn new(source: ApiSource) -> Self {
        Self {
            source,
            videos: vec![],
            channels: vec![],
            playlists: vec![],
            related: vec![],
            library: false,
            auth: None,
            settings: vec![],
            search: None,
            account_artwork: vec![],
            channel_pages: false,
            downloads: false,
            saved_settings: Arc::new(Mutex::new(vec![])),
            changes: Arc::new(Mutex::new(LibraryChanges::default())),
            kept: Arc::new(Mutex::new(BTreeSet::new())),
            streams: FakeStreams::default(),
        }
    }

    /// Keeps downloads: its videos that are local files (whose source is
    /// [`VideoSource::Local`]) are the downloaded copies of the videos their
    /// `sources` name.
    #[must_use]
    pub const fn with_downloads(mut self) -> Self {
        self.downloads = true;
        self
    }

    /// Is signed in as an account whose avatar is `thumbnails`.
    #[must_use]
    pub fn with_account_artwork(mut self, thumbnails: Vec<Thumbnail>) -> Self {
        self.account_artwork = thumbnails;
        self
    }

    /// Resolves video `id` to `streams`, one per resolution (the last one
    /// repeats), instead of its `video://` URL.
    #[must_use]
    pub fn with_streams(self, id: impl Into<Id>, streams: Vec<MediaStreamSource>) -> Self {
        self.streams.add(id.into(), streams);
        self
    }

    /// Has `videos`. Every channel's videos are the videos whose channel it is.
    #[must_use]
    pub fn with_videos(mut self, videos: Vec<Video>) -> Self {
        self.videos = videos;
        self
    }

    /// Has `channels`.
    #[must_use]
    pub fn with_channels(mut self, channels: Vec<Channel>) -> Self {
        self.channels = channels;
        self
    }

    /// Has `playlist`, holding the videos with `items`' ids in that order.
    /// A playlist belongs to its owner channel's playlists.
    #[must_use]
    pub fn with_playlist(mut self, playlist: VideoPlaylist, items: Vec<Id>) -> Self {
        self.playlists.push((playlist, items));
        self
    }

    /// Relates the videos with `related`'s ids, in that order, to the video
    /// `video_id`: its page shows them.
    #[must_use]
    pub fn with_related(mut self, video_id: impl Into<Id>, related: Vec<Id>) -> Self {
        self.related.push((video_id.into(), related));
        self
    }

    /// Keeps a library: its videos, channels, and playlists are the ones
    /// added and not removed since.
    #[must_use]
    pub const fn with_library(mut self) -> Self {
        self.library = true;
        self
    }

    /// Signs in with `auth`.
    #[must_use]
    pub fn with_auth(mut self, auth: ApiAuth) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Offers `settings`.
    #[must_use]
    pub fn with_settings(mut self, settings: Vec<SourceSetting>) -> Self {
        self.settings = settings;
        self
    }

    /// Searches, finding `results` for any query.
    #[must_use]
    pub fn with_search(mut self, results: Vec<ApiGlobalSearchResult>) -> Self {
        self.search = Some(Ok(results));
        self
    }

    /// Searches, failing every search.
    #[must_use]
    pub fn with_failing_search(mut self) -> Self {
        self.search = Some(Err(()));
        self
    }

    /// Gives its channels pages like `YouTube`'s (without it, they have
    /// the trait's default Videos and Playlists tabs):
    ///
    /// * the tabs Home, Videos, Shorts, Live, and Playlists, a search, and an
    ///   about
    /// * Videos are its channel's videos that aren't Shorts or live, Shorts
    ///   its Shorts, and Live its live videos; each sorts Latest (its own
    ///   order) and Oldest (by publish date) and Popular (by views)
    /// * the home page is a "Videos" shelf of the first four videos and a
    ///   "Playlists" shelf of its playlists (the ones not empty)
    /// * a search finds the videos whose titles have the query (ignoring
    ///   case)
    /// * the about is what the channel says of itself, with its videos'
    ///   views summed, a link to `https://example.com/<id>`, and joined when
    ///   its first video was published
    #[must_use]
    pub const fn with_channel_pages(mut self) -> Self {
        self.channel_pages = true;
        self
    }

    /// Boxes this API the way registries hold it.
    #[must_use]
    pub fn boxed(self) -> Arc<Box<dyn VideoApi>> {
        Arc::new(Box::new(self))
    }

    /// The videos of the channel `channel_id`.
    fn channel_videos_of(&self, channel_id: &Id) -> Vec<Video> {
        self.videos
            .iter()
            .filter(|x| x.channel.as_ref().is_some_and(|c| &c.id == channel_id))
            .cloned()
            .collect()
    }

    /// The playlists the channel `channel_id` owns.
    fn channel_playlists_of(&self, channel_id: &Id) -> Vec<VideoPlaylist> {
        self.playlists
            .iter()
            .map(|(playlist, _)| playlist)
            .filter(|x| x.owner.as_ref().is_some_and(|o| &o.id == channel_id))
            .cloned()
            .collect()
    }

    /// The channel's `tab` (see [`FakeVideoApi::with_channel_pages`]),
    /// sorted.
    fn channel_tab_of(
        &self,
        channel_id: &Id,
        tab: ChannelTab,
        sort: Option<ChannelSort>,
    ) -> Result<Vec<ChannelItem>, moosicbox_video_api::Error> {
        let videos = self.channel_videos_of(channel_id);
        let mut tab_videos = match tab {
            ChannelTab::Videos => videos
                .into_iter()
                .filter(|x| !x.is_short && !x.is_live)
                .collect::<Vec<_>>(),
            ChannelTab::Shorts => videos.into_iter().filter(|x| x.is_short).collect(),
            ChannelTab::Live => videos.into_iter().filter(|x| x.is_live).collect(),
            ChannelTab::Playlists if sort.is_none() => {
                return Ok(self
                    .channel_playlists_of(channel_id)
                    .into_iter()
                    .map(ChannelItem::VideoPlaylist)
                    .collect());
            }
            ChannelTab::Home if sort.is_none() => {
                return Ok(self
                    .channel_shelves_of(channel_id)
                    .into_iter()
                    .flat_map(|shelf| shelf.items)
                    .collect());
            }
            ChannelTab::Home | ChannelTab::Playlists | ChannelTab::Podcasts => {
                return Err(moosicbox_video_api::Error::UnsupportedAction(
                    "channel_tab_items",
                ));
            }
        };
        // Its own order is its first sort's, Latest
        match sort {
            None | Some(ChannelSort::Latest) => {
                tab_videos.sort_by_key(|a| std::cmp::Reverse(a.published_at));
            }
            Some(ChannelSort::Oldest) => {
                tab_videos.sort_by_key(|a| a.published_at);
            }
            Some(ChannelSort::Popular) => {
                tab_videos.sort_by_key(|a| std::cmp::Reverse(a.view_count));
            }
        }
        Ok(tab_videos.into_iter().map(ChannelItem::Video).collect())
    }

    /// The channel's home page (see [`FakeVideoApi::with_channel_pages`]).
    fn channel_shelves_of(&self, channel_id: &Id) -> Vec<ChannelShelf> {
        let videos = self
            .channel_videos_of(channel_id)
            .into_iter()
            .take(4)
            .map(ChannelItem::Video)
            .collect::<Vec<_>>();
        let playlists = self
            .channel_playlists_of(channel_id)
            .into_iter()
            .map(ChannelItem::VideoPlaylist)
            .collect::<Vec<_>>();
        [("Videos", videos), ("Playlists", playlists)]
            .into_iter()
            .filter(|(_, items)| !items.is_empty())
            .map(|(title, items)| ChannelShelf {
                title: Some(title.to_string()),
                items,
            })
            .collect()
    }

    const fn require_library(
        &self,
        action: &'static str,
    ) -> Result<(), moosicbox_video_api::Error> {
        if self.library {
            Ok(())
        } else {
            Err(moosicbox_video_api::Error::UnsupportedAction(action))
        }
    }

    fn kept<T: Clone>(&self, items: &[T], id: impl Fn(&T) -> &Id) -> Vec<T> {
        let kept = self.kept.lock().unwrap();
        items
            .iter()
            .filter(|item| kept.contains(id(item)))
            .cloned()
            .collect()
    }

    fn change(
        &self,
        action: &'static str,
        id: &Id,
        add: bool,
        list: impl Fn(&mut LibraryChanges) -> &mut Vec<String>,
    ) -> Result<(), moosicbox_video_api::Error> {
        self.require_library(action)?;
        {
            let mut kept = self.kept.lock().unwrap();
            if add {
                kept.insert(id.clone());
            } else {
                kept.remove(id);
            }
        }
        list(&mut self.changes.lock().unwrap())
            .push(format!("{}:{id}", if add { "add" } else { "remove" }));
        Ok(())
    }
}

#[async_trait]
impl VideoApi for FakeVideoApi {
    fn source(&self) -> &ApiSource {
        &self.source
    }

    async fn video(&self, video_id: &Id) -> Result<Option<Video>, moosicbox_video_api::Error> {
        Ok(self.videos.iter().find(|x| &x.id == video_id).cloned())
    }

    /// The video alone ([`VideoPage::of`]), its channel's subscribers, and
    /// the videos related to it ([`FakeVideoApi::with_related`]).
    async fn video_page(
        &self,
        video_id: &Id,
    ) -> Result<Option<VideoPage>, moosicbox_video_api::Error> {
        let Some(video) = self.video(video_id).await? else {
            return Ok(None);
        };
        let subscribers = video.channel.as_ref().and_then(|channel| {
            self.channels
                .iter()
                .find(|x| x.id == channel.id)
                .and_then(|x| x.subscriber_count)
        });
        let related = self
            .related
            .iter()
            .find(|(id, _)| id == video_id)
            .map_or_default(|(_, related)| {
                related
                    .iter()
                    .filter_map(|id| self.videos.iter().find(|x| &x.id == id).cloned())
                    .collect()
            });
        Ok(Some(VideoPage {
            channel_subscriber_count: subscribers,
            related,
            ..VideoPage::of(video)
        }))
    }

    async fn videos(
        &self,
        video_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        self.require_library("videos")?;
        let videos = video_ids.map_or_else(
            || self.kept(&self.videos, |x| &x.id),
            |ids| {
                self.videos
                    .iter()
                    .filter(|x| ids.contains(&x.id))
                    .cloned()
                    .collect()
            },
        );
        Ok(paged(videos, offset, limit))
    }

    async fn add_video(&self, video_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        self.change("add_video", video_id, true, |x| &mut x.videos)
    }

    async fn remove_video(&self, video_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        self.change("remove_video", video_id, false, |x| &mut x.videos)
    }

    async fn channel(
        &self,
        channel_id: &Id,
    ) -> Result<Option<Channel>, moosicbox_video_api::Error> {
        Ok(self.channels.iter().find(|x| &x.id == channel_id).cloned())
    }

    async fn channels(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Channel, moosicbox_video_api::Error> {
        self.require_library("channels")?;
        Ok(paged(self.kept(&self.channels, |x| &x.id), offset, limit))
    }

    async fn add_channel(&self, channel_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        self.change("add_channel", channel_id, true, |x| &mut x.channels)
    }

    async fn remove_channel(&self, channel_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        self.change("remove_channel", channel_id, false, |x| &mut x.channels)
    }

    async fn channel_videos(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        let videos = self
            .videos
            .iter()
            .filter(|x| x.channel.as_ref().is_some_and(|c| &c.id == channel_id))
            .cloned()
            .collect();
        Ok(paged(videos, offset, limit))
    }

    async fn channel_playlists(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, moosicbox_video_api::Error> {
        let playlists = self
            .playlists
            .iter()
            .map(|(playlist, _)| playlist)
            .filter(|x| x.owner.as_ref().is_some_and(|o| &o.id == channel_id))
            .cloned()
            .collect();
        Ok(paged(playlists, offset, limit))
    }

    async fn channel_tabs(
        &self,
        channel_id: &Id,
    ) -> Result<ChannelTabs, moosicbox_video_api::Error> {
        if !self.channel_pages {
            return Ok(ChannelTabs {
                tabs: vec![ChannelTab::Videos, ChannelTab::Playlists],
                search: false,
                about: false,
            });
        }
        let _ = channel_id;
        Ok(ChannelTabs {
            tabs: vec![
                ChannelTab::Home,
                ChannelTab::Videos,
                ChannelTab::Shorts,
                ChannelTab::Live,
                ChannelTab::Playlists,
            ],
            search: true,
            about: true,
        })
    }

    async fn channel_tab_items(
        &self,
        channel_id: &Id,
        tab: ChannelTab,
        sort: Option<ChannelSort>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<ChannelItem, moosicbox_video_api::Error> {
        if !self.channel_pages {
            return match (tab, sort) {
                (ChannelTab::Videos, None) => Ok(self
                    .channel_videos(channel_id, offset, limit)
                    .await?
                    .map(ChannelItem::Video)),
                (ChannelTab::Playlists, None) => Ok(self
                    .channel_playlists(channel_id, offset, limit)
                    .await?
                    .map(ChannelItem::VideoPlaylist)),
                _ => Err(moosicbox_video_api::Error::UnsupportedAction(
                    "channel_tab_items",
                )),
            };
        }
        Ok(paged(
            self.channel_tab_of(channel_id, tab, sort)?,
            offset,
            limit,
        ))
    }

    async fn channel_sorts(
        &self,
        _channel_id: &Id,
        tab: ChannelTab,
    ) -> Result<Vec<ChannelSort>, moosicbox_video_api::Error> {
        Ok(
            if self.channel_pages
                && matches!(
                    tab,
                    ChannelTab::Videos | ChannelTab::Shorts | ChannelTab::Live
                )
            {
                ChannelSort::ALL.to_vec()
            } else {
                vec![]
            },
        )
    }

    async fn channel_shelves(
        &self,
        channel_id: &Id,
    ) -> Result<Vec<ChannelShelf>, moosicbox_video_api::Error> {
        if !self.channel_pages {
            return Err(moosicbox_video_api::Error::UnsupportedAction(
                "channel_shelves",
            ));
        }
        Ok(self.channel_shelves_of(channel_id))
    }

    async fn channel_search(
        &self,
        channel_id: &Id,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<ChannelItem, moosicbox_video_api::Error> {
        if !self.channel_pages {
            return Err(moosicbox_video_api::Error::UnsupportedAction(
                "channel_search",
            ));
        }
        let query = query.to_lowercase();
        let found = self
            .channel_videos_of(channel_id)
            .into_iter()
            .filter(|x| x.title.to_lowercase().contains(&query))
            .map(ChannelItem::Video)
            .collect();
        Ok(paged(found, offset, limit))
    }

    async fn channel_about(
        &self,
        channel_id: &Id,
    ) -> Result<Option<ChannelAbout>, moosicbox_video_api::Error> {
        let Some(channel) = self.channel(channel_id).await? else {
            return Ok(None);
        };
        if !self.channel_pages {
            return Ok(Some(ChannelAbout::of(&channel)));
        }
        Ok(Some(ChannelAbout {
            links: vec![ChannelLink {
                title: "Website".into(),
                url: format!("https://example.com/{channel_id}"),
            }],
            joined_at: self
                .channel_videos_of(channel_id)
                .iter()
                .filter_map(|x| x.published_at)
                .min(),
            view_count: Some(
                self.channel_videos_of(channel_id)
                    .iter()
                    .filter_map(|x| x.view_count)
                    .sum(),
            ),
            ..ChannelAbout::of(&channel)
        }))
    }

    fn supports_channel_search(&self) -> bool {
        self.channel_pages
    }

    fn supports_channel_about(&self) -> bool {
        self.channel_pages
    }

    async fn video_playlist(
        &self,
        playlist_id: &Id,
    ) -> Result<Option<VideoPlaylist>, moosicbox_video_api::Error> {
        Ok(self
            .playlists
            .iter()
            .find(|(x, _)| &x.id == playlist_id)
            .map(|(x, _)| x.clone()))
    }

    async fn video_playlists(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, moosicbox_video_api::Error> {
        self.require_library("video_playlists")?;
        let playlists = self
            .playlists
            .iter()
            .map(|(x, _)| x.clone())
            .collect::<Vec<_>>();
        Ok(paged(self.kept(&playlists, |x| &x.id), offset, limit))
    }

    async fn video_playlist_items(
        &self,
        playlist_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        let items = self
            .playlists
            .iter()
            .find(|(x, _)| &x.id == playlist_id)
            .map_or_default(|(_, items)| {
                items
                    .iter()
                    .filter_map(|id| self.videos.iter().find(|x| &x.id == id).cloned())
                    .collect()
            });
        Ok(paged(items, offset, limit))
    }

    async fn add_video_playlist(&self, playlist_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        self.change("add_video_playlist", playlist_id, true, |x| {
            &mut x.playlists
        })
    }

    async fn remove_video_playlist(
        &self,
        playlist_id: &Id,
    ) -> Result<(), moosicbox_video_api::Error> {
        self.change("remove_video_playlist", playlist_id, false, |x| {
            &mut x.playlists
        })
    }

    async fn video_source(
        &self,
        video: VideoOrId,
        _quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, moosicbox_video_api::Error> {
        if !self.videos.iter().any(|x| &x.id == video.id()) {
            return Ok(None);
        }
        Ok(Some(self.streams.resolve(video.id(), || {
            MediaStreamSource::RemoteUrl {
                url: format!("video://{}/{}", self.source, video.id()),
                format: StreamFormat::unknown_audio(),
                media: MediaRef::video(video.id().clone(), self.source.clone()),
                headers: None,
                expires_at: None,
            }
        })))
    }

    async fn refresh_video_source(
        &self,
        video: VideoOrId,
        refused: &MediaStreamSource,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, moosicbox_video_api::Error> {
        let url = match refused {
            MediaStreamSource::LocalFilePath { path, .. } => path.clone(),
            MediaStreamSource::RemoteUrl { url, .. } => url.clone(),
            MediaStreamSource::Segmented { stream, .. } => stream
                .segments
                .first()
                .map_or_default(|segment| segment.url.clone()),
        };
        self.streams.refused.lock().unwrap().push(url);
        self.video_source(video, quality).await
    }

    async fn video_size(
        &self,
        _video: VideoOrId,
        source: &MediaStreamSource,
        _quality: PlaybackQuality,
    ) -> Result<Option<u64>, moosicbox_video_api::Error> {
        Ok(self.streams.size(source))
    }

    fn auth(&self) -> Option<&ApiAuth> {
        self.auth.as_ref()
    }

    async fn settings(&self) -> Result<Vec<SourceSetting>, moosicbox_video_api::Error> {
        Ok(self.settings.clone())
    }

    async fn set_settings(
        &self,
        values: BTreeMap<String, String>,
    ) -> Result<(), moosicbox_video_api::Error> {
        if self.settings.is_empty() {
            return Err(moosicbox_video_api::Error::UnsupportedAction(
                "set_settings",
            ));
        }
        self.saved_settings.lock().unwrap().push(values);
        Ok(())
    }

    fn supports_library(&self) -> bool {
        self.library
    }

    async fn downloaded_video(
        &self,
        source: &ApiSource,
        video_id: &Id,
    ) -> Result<Option<Video>, moosicbox_video_api::Error> {
        Ok(self
            .videos
            .iter()
            .filter(|video| self.downloads && video.source == VideoSource::Local)
            .find(|video| video.sources.get(source) == Some(video_id))
            .cloned())
    }

    async fn downloaded_videos(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        if !self.downloads {
            return Err(moosicbox_video_api::Error::UnsupportedAction(
                "downloaded_videos",
            ));
        }
        let downloaded = self
            .videos
            .iter()
            .filter(|video| video.source == VideoSource::Local)
            .cloned()
            .collect();
        Ok(paged(downloaded, offset, limit))
    }

    fn supports_downloads(&self) -> bool {
        self.downloads
    }

    fn supports_search(&self) -> bool {
        self.search.is_some()
    }

    async fn search(
        &self,
        _query: &str,
        _offset: Option<u32>,
        _limit: Option<u32>,
    ) -> Result<ApiSearchResultsResponse, moosicbox_video_api::Error> {
        match &self.search {
            Some(Ok(results)) => Ok(results.clone().into()),
            Some(Err(())) => Err(moosicbox_video_api::Error::Other(search_failure())),
            None => Err(moosicbox_video_api::Error::UnsupportedAction("search")),
        }
    }

    async fn account_artwork(&self) -> Result<Vec<Thumbnail>, moosicbox_video_api::Error> {
        Ok(self.account_artwork.clone())
    }
}
