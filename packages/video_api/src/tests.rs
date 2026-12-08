use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use async_trait::async_trait;
use moosicbox_music_api_models::search::api::{ApiGlobalSearchResult, ApiSearchResultsResponse};
use moosicbox_music_api_models::{MediaQualityRequest, MediaRef, MediaStreamSource, StreamFormat};
use moosicbox_music_models::{ApiSource, PlaybackQuality, id::Id};
use moosicbox_paging::{Page, PagingResponse, PagingResult};
use moosicbox_video_models::{
    Channel, ChannelAbout, ChannelItem, ChannelShelf, ChannelSort, ChannelTab, ChannelTabs,
    Thumbnail, Video, VideoArtworkKind, VideoOrId, VideoPlaylist, VideoSource,
    api::{ApiChannel, ApiVideo, ApiVideoPlaylist},
};
use pretty_assertions::assert_eq;

use crate::{CachedVideoApi, Error, VideoApi};

fn source() -> ApiSource {
    ApiSource::register("VideoApiTestSource", "Video API Test Source")
}

/// The artwork every fixture item has: one image named after it.
fn thumbnails(id: &str) -> Vec<Thumbnail> {
    vec![Thumbnail::new(format!("https://img.example/{id}.jpg")).with_size(320, 180)]
}

fn video(id: &str) -> Video {
    Video {
        id: Id::String(id.to_string()),
        title: format!("Video {id}"),
        thumbnails: thumbnails(id),
        source: VideoSource::Api(source()),
        api_source: source(),
        ..Video::default()
    }
}

fn channel(id: &str) -> Channel {
    Channel {
        id: Id::String(id.to_string()),
        title: format!("Channel {id}"),
        thumbnails: thumbnails(id),
        banner: Some(Thumbnail::new(format!(
            "https://img.example/{id}-banner.jpg"
        ))),
        source: VideoSource::Api(source()),
        api_source: source(),
        ..Channel::default()
    }
}

fn playlist(id: &str) -> VideoPlaylist {
    VideoPlaylist {
        id: Id::String(id.to_string()),
        title: format!("Playlist {id}"),
        thumbnails: thumbnails(id),
        source: VideoSource::Api(source()),
        api_source: source(),
        ..VideoPlaylist::default()
    }
}

fn id(id: &str) -> Id {
    Id::String(id.to_string())
}

/// Pages through `items` two at a time.
fn paged<T: Clone + Send + Sync + 'static>(
    items: Vec<T>,
    offset: u32,
    limit: u32,
) -> PagingResponse<T, Error> {
    let total = u32::try_from(items.len()).unwrap();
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
            Box::pin(async move { Ok(paged(items, offset, limit)) })
        },
    )
}

/// A video API with two videos, one channel, and one playlist, counting how
/// often each lookup reaches it.
#[derive(Default)]
struct FakeVideoApi {
    video_calls: Arc<AtomicU32>,
    channel_calls: Arc<AtomicU32>,
    playlist_calls: Arc<AtomicU32>,
    source_calls: Arc<AtomicU32>,
    artwork_calls: Arc<AtomicU32>,
    removed: Arc<std::sync::Mutex<Vec<Id>>>,
    added: Arc<std::sync::Mutex<Vec<Id>>>,
}

#[async_trait]
impl VideoApi for FakeVideoApi {
    fn source(&self) -> &ApiSource {
        static SOURCE: std::sync::LazyLock<ApiSource> = std::sync::LazyLock::new(source);
        &SOURCE
    }

    async fn video(&self, video_id: &Id) -> Result<Option<Video>, Error> {
        self.video_calls.fetch_add(1, Ordering::SeqCst);
        Ok(["v1", "v2"]
            .into_iter()
            .find(|x| id(x) == *video_id)
            .map(video))
    }

    async fn videos(
        &self,
        _video_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        Ok(paged(
            vec![video("v1"), video("v2")],
            offset.unwrap_or(0),
            limit.unwrap_or(2),
        ))
    }

    async fn add_video(&self, video_id: &Id) -> Result<(), Error> {
        self.added.lock().unwrap().push(video_id.clone());
        Ok(())
    }

    async fn remove_video(&self, video_id: &Id) -> Result<(), Error> {
        self.removed.lock().unwrap().push(video_id.clone());
        Ok(())
    }

    async fn channel(&self, channel_id: &Id) -> Result<Option<Channel>, Error> {
        self.channel_calls.fetch_add(1, Ordering::SeqCst);
        Ok((*channel_id == id("UC1")).then(|| channel("UC1")))
    }

    async fn add_channel(&self, channel_id: &Id) -> Result<(), Error> {
        self.added.lock().unwrap().push(channel_id.clone());
        Ok(())
    }

    async fn remove_channel(&self, channel_id: &Id) -> Result<(), Error> {
        self.removed.lock().unwrap().push(channel_id.clone());
        Ok(())
    }

    async fn channel_videos(
        &self,
        _channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        Ok(paged(
            vec![video("v1"), video("v2")],
            offset.unwrap_or(0),
            limit.unwrap_or(1),
        ))
    }

    async fn channel_playlists(
        &self,
        _channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, Error> {
        Ok(paged(
            vec![playlist("PL1")],
            offset.unwrap_or(0),
            limit.unwrap_or(1),
        ))
    }

    async fn video_playlist(&self, playlist_id: &Id) -> Result<Option<VideoPlaylist>, Error> {
        self.playlist_calls.fetch_add(1, Ordering::SeqCst);
        Ok((*playlist_id == id("PL1")).then(|| playlist("PL1")))
    }

    async fn add_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        self.added.lock().unwrap().push(playlist_id.clone());
        Ok(())
    }

    async fn remove_video_playlist(&self, playlist_id: &Id) -> Result<(), Error> {
        self.removed.lock().unwrap().push(playlist_id.clone());
        Ok(())
    }

    async fn video_playlist_items(
        &self,
        _playlist_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        Ok(paged(
            vec![video("v2")],
            offset.unwrap_or(0),
            limit.unwrap_or(1),
        ))
    }

    fn supports_search(&self) -> bool {
        true
    }

    /// Finds a video, a channel, and a playlist this source has no lookups
    /// for (`s1`, `UCs`, and `PLs`).
    async fn search(
        &self,
        _query: &str,
        _offset: Option<u32>,
        _limit: Option<u32>,
    ) -> Result<ApiSearchResultsResponse, Error> {
        Ok(vec![
            ApiGlobalSearchResult::Video(ApiVideo::from(video("s1"))),
            ApiGlobalSearchResult::Channel(ApiChannel::from(channel("UCs"))),
            ApiGlobalSearchResult::VideoPlaylist(ApiVideoPlaylist::from(playlist("PLs"))),
        ]
        .into())
    }

    /// Counts the lookups that reach it, then looks the item up as the
    /// trait's default does.
    async fn artwork(&self, kind: VideoArtworkKind, id: &Id) -> Result<Vec<Thumbnail>, Error> {
        self.artwork_calls.fetch_add(1, Ordering::SeqCst);
        Ok(match kind {
            VideoArtworkKind::Video => self.video(id).await?.map(|x| x.thumbnails),
            VideoArtworkKind::Channel => self.channel(id).await?.map(|x| x.thumbnails),
            VideoArtworkKind::VideoPlaylist => self.video_playlist(id).await?.map(|x| x.thumbnails),
            VideoArtworkKind::ChannelBanner => self
                .channel(id)
                .await?
                .map(|x| x.banner.into_iter().collect()),
        }
        .unwrap_or_default())
    }

    /// One shelf of a video, a playlist, and a channel this source has no
    /// lookups for (`h1`, `PLh`, and `UCh`).
    async fn channel_shelves(&self, _channel_id: &Id) -> Result<Vec<ChannelShelf>, Error> {
        Ok(vec![ChannelShelf {
            title: Some("Featured".into()),
            items: vec![
                video("h1").into(),
                playlist("PLh").into(),
                channel("UCh").into(),
            ],
        }])
    }

    fn supports_channel_search(&self) -> bool {
        true
    }

    /// Finds a video this source has no lookup for (`q1`).
    async fn channel_search(
        &self,
        _channel_id: &Id,
        _query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<ChannelItem, Error> {
        Ok(paged(
            vec![video("q1").into()],
            offset.unwrap_or(0),
            limit.unwrap_or(1),
        ))
    }

    async fn video_source(
        &self,
        video: VideoOrId,
        _quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        self.source_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(MediaStreamSource::RemoteUrl {
            url: format!("https://example.com/{}", video.id()),
            format: StreamFormat::unknown_audio(),
            media: MediaRef::video(video.id().clone(), source()),
            headers: None,
            expires_at: None,
        }))
    }

    async fn video_size(
        &self,
        _video: VideoOrId,
        _source: &MediaStreamSource,
        _quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error> {
        Ok(Some(1234))
    }
}

/// A video API that only implements what's required.
struct MinimalVideoApi;

#[async_trait]
impl VideoApi for MinimalVideoApi {
    fn source(&self) -> &ApiSource {
        static SOURCE: std::sync::LazyLock<ApiSource> = std::sync::LazyLock::new(source);
        &SOURCE
    }

    async fn video(&self, _video_id: &Id) -> Result<Option<Video>, Error> {
        Ok(None)
    }

    async fn channel(&self, _channel_id: &Id) -> Result<Option<Channel>, Error> {
        Ok(None)
    }

    async fn channel_videos(
        &self,
        _channel_id: &Id,
        _offset: Option<u32>,
        _limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        Ok(PagingResponse::empty())
    }

    async fn video_playlist(&self, _playlist_id: &Id) -> Result<Option<VideoPlaylist>, Error> {
        Ok(None)
    }

    async fn video_playlist_items(
        &self,
        _playlist_id: &Id,
        _offset: Option<u32>,
        _limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        Ok(PagingResponse::empty())
    }

    async fn video_source(
        &self,
        _video: VideoOrId,
        _quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        Ok(None)
    }

    async fn video_size(
        &self,
        _video: VideoOrId,
        _source: &MediaStreamSource,
        _quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error> {
        Ok(None)
    }
}

#[allow(clippy::needless_pass_by_value)]
fn unsupported<T>(result: Result<T, Error>) -> Option<&'static str> {
    match result {
        Err(Error::UnsupportedAction(action)) => Some(action),
        _ => None,
    }
}

#[test_log::test(switchy_async::test)]
async fn optional_methods_are_unsupported_by_default() {
    let api = MinimalVideoApi;
    let some = id("x");

    assert_eq!(
        unsupported(api.videos(None, None, None).await),
        Some("videos")
    );
    assert_eq!(unsupported(api.add_video(&some).await), Some("add_video"));
    assert_eq!(
        unsupported(api.remove_video(&some).await),
        Some("remove_video")
    );
    assert_eq!(
        unsupported(api.channels(None, None).await),
        Some("channels")
    );
    assert_eq!(
        unsupported(api.add_channel(&some).await),
        Some("add_channel")
    );
    assert_eq!(
        unsupported(api.remove_channel(&some).await),
        Some("remove_channel")
    );
    assert_eq!(
        unsupported(api.channel_playlists(&some, None, None).await),
        Some("channel_playlists")
    );
    assert_eq!(
        unsupported(api.video_playlists(None, None).await),
        Some("video_playlists")
    );
    assert_eq!(
        unsupported(api.add_video_playlist(&some).await),
        Some("add_video_playlist")
    );
    assert_eq!(
        unsupported(api.remove_video_playlist(&some).await),
        Some("remove_video_playlist")
    );
    assert_eq!(
        unsupported(api.search("query", None, None).await),
        Some("search")
    );
    assert_eq!(
        unsupported(api.set_settings(BTreeMap::new()).await),
        Some("set_settings")
    );
    assert_eq!(api.settings().await.unwrap(), vec![]);
    assert!(api.auth().is_none());
    assert!(!api.supports_library());
    assert!(!api.supports_search());
}

#[test_log::test(switchy_async::test)]
async fn a_cached_api_looks_each_video_up_once() {
    let fake = FakeVideoApi::default();
    let calls = fake.video_calls.clone();
    let api = CachedVideoApi::new(fake);

    assert_eq!(api.video(&id("v1")).await.unwrap(), Some(video("v1")));
    assert_eq!(api.video(&id("v1")).await.unwrap(), Some(video("v1")));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test_log::test(switchy_async::test)]
async fn a_cached_api_remembers_what_the_source_does_not_have() {
    let fake = FakeVideoApi::default();
    let calls = fake.video_calls.clone();
    let api = CachedVideoApi::new(fake);

    assert_eq!(api.video(&id("missing")).await.unwrap(), None);
    assert_eq!(api.video(&id("missing")).await.unwrap(), None);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test_log::test(switchy_async::test)]
async fn a_cached_api_looks_each_channel_and_playlist_up_once() {
    let fake = FakeVideoApi::default();
    let channel_calls = fake.channel_calls.clone();
    let playlist_calls = fake.playlist_calls.clone();
    let api = CachedVideoApi::new(fake);

    for _ in 0..2 {
        assert_eq!(api.channel(&id("UC1")).await.unwrap(), Some(channel("UC1")));
        assert_eq!(
            api.video_playlist(&id("PL1")).await.unwrap(),
            Some(playlist("PL1"))
        );
    }

    assert_eq!(channel_calls.load(Ordering::SeqCst), 1);
    assert_eq!(playlist_calls.load(Ordering::SeqCst), 1);
}

#[test_log::test(switchy_async::test)]
async fn listed_videos_and_later_pages_fill_the_cache() {
    let fake = FakeVideoApi::default();
    let calls = fake.video_calls.clone();
    let api = CachedVideoApi::new(fake);

    // The first page holds v1; v2 comes with the next page
    let first = api
        .channel_videos(&id("UC1"), Some(0), Some(1))
        .await
        .unwrap();
    assert_eq!(first.items(), [video("v1")]);
    let next = (first.fetch.lock().await)(1, 1).await.unwrap();
    assert_eq!(next.items(), [video("v2")]);

    assert_eq!(api.video(&id("v1")).await.unwrap(), Some(video("v1")));
    assert_eq!(api.video(&id("v2")).await.unwrap(), Some(video("v2")));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test_log::test(switchy_async::test)]
async fn listed_playlists_fill_the_cache() {
    let fake = FakeVideoApi::default();
    let calls = fake.playlist_calls.clone();
    let api = CachedVideoApi::new(fake);

    api.channel_playlists(&id("UC1"), None, None).await.unwrap();

    assert_eq!(
        api.video_playlist(&id("PL1")).await.unwrap(),
        Some(playlist("PL1"))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test_log::test(switchy_async::test)]
async fn removing_from_the_library_forgets_the_cached_item() {
    let fake = FakeVideoApi::default();
    let video_calls = fake.video_calls.clone();
    let channel_calls = fake.channel_calls.clone();
    let playlist_calls = fake.playlist_calls.clone();
    let removed = fake.removed.clone();
    let api = CachedVideoApi::new(fake);

    api.video(&id("v1")).await.unwrap();
    api.channel(&id("UC1")).await.unwrap();
    api.video_playlist(&id("PL1")).await.unwrap();

    api.remove_video(&id("v1")).await.unwrap();
    api.remove_channel(&id("UC1")).await.unwrap();
    api.remove_video_playlist(&id("PL1")).await.unwrap();

    api.video(&id("v1")).await.unwrap();
    api.channel(&id("UC1")).await.unwrap();
    api.video_playlist(&id("PL1")).await.unwrap();

    assert_eq!(video_calls.load(Ordering::SeqCst), 2);
    assert_eq!(channel_calls.load(Ordering::SeqCst), 2);
    assert_eq!(playlist_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        *removed.lock().unwrap(),
        vec![id("v1"), id("UC1"), id("PL1")]
    );
}

#[test_log::test(switchy_async::test)]
async fn adding_to_the_library_forgets_the_cached_item() {
    let fake = FakeVideoApi::default();
    let video_calls = fake.video_calls.clone();
    let channel_calls = fake.channel_calls.clone();
    let playlist_calls = fake.playlist_calls.clone();
    let added = fake.added.clone();
    let api = CachedVideoApi::new(fake);

    // Remembered misses: the source didn't have them yet
    assert_eq!(api.video(&id("v9")).await.unwrap(), None);
    assert_eq!(api.channel(&id("UC9")).await.unwrap(), None);
    assert_eq!(api.video_playlist(&id("PL9")).await.unwrap(), None);

    api.add_video(&id("v9")).await.unwrap();
    api.add_channel(&id("UC9")).await.unwrap();
    api.add_video_playlist(&id("PL9")).await.unwrap();

    // Asked again rather than answered with the remembered miss
    api.video(&id("v9")).await.unwrap();
    api.channel(&id("UC9")).await.unwrap();
    api.video_playlist(&id("PL9")).await.unwrap();

    assert_eq!(video_calls.load(Ordering::SeqCst), 2);
    assert_eq!(channel_calls.load(Ordering::SeqCst), 2);
    assert_eq!(playlist_calls.load(Ordering::SeqCst), 2);
    assert_eq!(*added.lock().unwrap(), vec![id("v9"), id("UC9"), id("PL9")]);
}

#[test_log::test(switchy_async::test)]
async fn clearing_the_cache_through_the_trait_looks_items_up_again() {
    let fake = FakeVideoApi::default();
    let calls = fake.video_calls.clone();
    let api = CachedVideoApi::new(fake);

    api.videos(None, None, None).await.unwrap();
    api.video(&id("v2")).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    VideoApi::clear_cache(&api).await;
    api.video(&id("v2")).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test_log::test(switchy_async::test)]
async fn streams_are_never_cached() {
    let fake = FakeVideoApi::default();
    let calls = fake.source_calls.clone();
    let api = fake.cached();

    for _ in 0..2 {
        let stream = api
            .video_source(id("v1").into(), MediaQualityRequest::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stream.media(), &MediaRef::video(id("v1"), source()));
    }

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        api.video_size(
            id("v1").into(),
            &api.video_source(id("v1").into(), MediaQualityRequest::default())
                .await
                .unwrap()
                .unwrap(),
            PlaybackQuality::default(),
        )
        .await
        .unwrap(),
        Some(1234)
    );
}

#[test_log::test(switchy_async::test)]
async fn a_refused_stream_is_resolved_again_by_default_and_never_cached() {
    let fake = FakeVideoApi::default();
    let calls = fake.source_calls.clone();
    let api = fake.cached();
    let refused = api
        .video_source(id("v1").into(), MediaQualityRequest::default())
        .await
        .unwrap()
        .unwrap();

    // The default resolves the video again, through the cache to the source
    let renewed = api
        .refresh_video_source(id("v1").into(), &refused, MediaQualityRequest::default())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(renewed.media(), &MediaRef::video(id("v1"), source()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test_log::test(switchy_async::test)]
async fn a_cached_api_passes_the_rest_through() {
    let api = CachedVideoApi::new(MinimalVideoApi);

    assert_eq!(api.source(), &source());
    assert!(api.inner().auth().is_none());
    assert!(api.auth().is_none());
    assert!(!api.supports_library());
    assert!(!api.supports_search());
    assert_eq!(api.settings().await.unwrap(), vec![]);
    assert_eq!(
        unsupported(api.search("q", None, None).await),
        Some("search")
    );
    assert_eq!(
        unsupported(api.add_video(&id("v")).await),
        Some("add_video")
    );
    assert_eq!(
        unsupported(api.add_channel(&id("c")).await),
        Some("add_channel")
    );
    assert_eq!(
        unsupported(api.add_video_playlist(&id("p")).await),
        Some("add_video_playlist")
    );
    assert_eq!(
        unsupported(api.channels(None, None).await),
        Some("channels")
    );
    assert_eq!(
        unsupported(api.video_playlists(None, None).await),
        Some("video_playlists")
    );
    assert_eq!(
        unsupported(api.set_settings(BTreeMap::new()).await),
        Some("set_settings")
    );
    assert_eq!(
        api.video_playlist_items(&id("p"), None, None)
            .await
            .unwrap()
            .into_items(),
        vec![]
    );
}

#[test_log::test]
fn errors_say_what_failed() {
    assert_eq!(
        Error::VideoApiNotFound(source()).to_string(),
        "Video API for source not found: Video API Test Source"
    );
    assert_eq!(
        Error::UnsupportedAction("search").to_string(),
        "Unsupported Action: search"
    );
    assert_eq!(Error::Unauthorized.to_string(), "Unauthorized");
    assert_eq!(
        Error::from(moosicbox_api_auth::Error::Unauthorized).to_string(),
        "Unauthorized"
    );
}

#[test_log::test(switchy_async::test)]
async fn artwork_is_looked_up_with_the_item_by_default() {
    let api = MinimalVideoApi;
    assert_eq!(api.account_artwork().await.unwrap(), vec![]);
    assert_eq!(
        CachedVideoApi::new(MinimalVideoApi)
            .account_artwork()
            .await
            .unwrap(),
        vec![]
    );
    for kind in VideoArtworkKind::ALL {
        assert_eq!(api.artwork(kind, &id("x")).await.unwrap(), vec![]);
    }

    let fake = FakeVideoApi::default();
    let video_calls = fake.video_calls.clone();
    // FakeVideoApi's artwork counts, then defers to the same lookups.
    assert_eq!(
        fake.artwork(VideoArtworkKind::Video, &id("v1"))
            .await
            .unwrap(),
        thumbnails("v1")
    );
    assert_eq!(
        fake.artwork(VideoArtworkKind::Channel, &id("UC1"))
            .await
            .unwrap(),
        thumbnails("UC1")
    );
    assert_eq!(
        fake.artwork(VideoArtworkKind::VideoPlaylist, &id("PL1"))
            .await
            .unwrap(),
        thumbnails("PL1")
    );
    assert_eq!(
        fake.artwork(VideoArtworkKind::Video, &id("missing"))
            .await
            .unwrap(),
        vec![]
    );
    assert_eq!(video_calls.load(Ordering::SeqCst), 2);
}

#[test_log::test(switchy_async::test)]
async fn the_artwork_of_search_results_needs_no_lookup() {
    let fake = FakeVideoApi::default();
    let artwork_calls = fake.artwork_calls.clone();
    let api = CachedVideoApi::new(fake);

    api.search("anything", None, None).await.unwrap();

    for (kind, item) in [
        (VideoArtworkKind::Video, "s1"),
        (VideoArtworkKind::Channel, "UCs"),
        (VideoArtworkKind::VideoPlaylist, "PLs"),
    ] {
        assert_eq!(
            api.artwork(kind, &id(item)).await.unwrap(),
            thumbnails(item)
        );
    }
    assert_eq!(artwork_calls.load(Ordering::SeqCst), 0);
}

#[test_log::test(switchy_async::test)]
async fn the_artwork_of_cached_items_needs_no_lookup() {
    let fake = FakeVideoApi::default();
    let artwork_calls = fake.artwork_calls.clone();
    let video_calls = fake.video_calls.clone();
    let api = CachedVideoApi::new(fake);

    api.channel_videos(&id("UC1"), Some(0), Some(2))
        .await
        .unwrap();
    api.channel(&id("UC1")).await.unwrap();
    api.video_playlist(&id("PL1")).await.unwrap();
    // A lookup of an item the source doesn't have is remembered too.
    api.video(&id("missing")).await.unwrap();

    assert_eq!(
        api.artwork(VideoArtworkKind::Video, &id("v2"))
            .await
            .unwrap(),
        thumbnails("v2")
    );
    assert_eq!(
        api.artwork(VideoArtworkKind::Channel, &id("UC1"))
            .await
            .unwrap(),
        thumbnails("UC1")
    );
    assert_eq!(
        api.artwork(VideoArtworkKind::VideoPlaylist, &id("PL1"))
            .await
            .unwrap(),
        thumbnails("PL1")
    );
    assert_eq!(
        api.artwork(VideoArtworkKind::Video, &id("missing"))
            .await
            .unwrap(),
        vec![]
    );
    assert_eq!(artwork_calls.load(Ordering::SeqCst), 0);
    assert_eq!(video_calls.load(Ordering::SeqCst), 1);
}

#[test_log::test(switchy_async::test)]
async fn artwork_the_cache_lacks_is_asked_for_once() {
    let fake = FakeVideoApi::default();
    let artwork_calls = fake.artwork_calls.clone();
    let api = CachedVideoApi::new(fake);

    for _ in 0..2 {
        assert_eq!(
            api.artwork(VideoArtworkKind::Video, &id("v1"))
                .await
                .unwrap(),
            thumbnails("v1")
        );
        assert_eq!(
            api.artwork(VideoArtworkKind::Channel, &id("nobody"))
                .await
                .unwrap(),
            vec![]
        );
    }
    assert_eq!(artwork_calls.load(Ordering::SeqCst), 2);

    VideoApi::clear_cache(&api).await;
    api.artwork(VideoArtworkKind::Video, &id("v1"))
        .await
        .unwrap();
    assert_eq!(artwork_calls.load(Ordering::SeqCst), 3);
}

#[test_log::test(switchy_async::test)]
async fn a_batch_lookup_finds_each_video_in_order_and_leaves_out_missing_ones() {
    let fake = FakeVideoApi::default();
    let calls = fake.video_calls.clone();
    let videos = fake
        .lookup_videos(&[id("v2"), id("missing"), id("v1")])
        .await
        .unwrap();
    assert_eq!(videos, vec![video("v2"), video("v1")]);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(fake.lookup_videos(&[]).await.unwrap(), vec![]);
}

/// A video API whose video lookups fail.
struct FailingVideoApi;

#[async_trait]
impl VideoApi for FailingVideoApi {
    fn source(&self) -> &ApiSource {
        static SOURCE: std::sync::LazyLock<ApiSource> = std::sync::LazyLock::new(source);
        &SOURCE
    }

    async fn video(&self, _video_id: &Id) -> Result<Option<Video>, Error> {
        Err(Error::Other("the source is down".into()))
    }

    async fn channel(&self, _channel_id: &Id) -> Result<Option<Channel>, Error> {
        Ok(None)
    }

    async fn channel_videos(
        &self,
        _channel_id: &Id,
        _offset: Option<u32>,
        _limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        Ok(PagingResponse::empty())
    }

    async fn video_playlist(&self, _playlist_id: &Id) -> Result<Option<VideoPlaylist>, Error> {
        Ok(None)
    }

    async fn video_playlist_items(
        &self,
        _playlist_id: &Id,
        _offset: Option<u32>,
        _limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        Ok(PagingResponse::empty())
    }

    async fn video_source(
        &self,
        _video: VideoOrId,
        _quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        Ok(None)
    }

    async fn video_size(
        &self,
        _video: VideoOrId,
        _source: &MediaStreamSource,
        _quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error> {
        Ok(None)
    }
}

#[test_log::test(switchy_async::test)]
async fn a_failed_lookup_fails_the_batch_and_the_page() {
    let error = FailingVideoApi
        .lookup_videos(&[id("v1"), id("v2")])
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "the source is down");
    assert!(FailingVideoApi.video_page(&id("v1")).await.is_err());
}

#[test_log::test(switchy_async::test)]
async fn a_cached_batch_lookup_asks_the_source_only_for_what_it_lacks() {
    let fake = FakeVideoApi::default();
    let calls = fake.video_calls.clone();
    let api = CachedVideoApi::new(fake);

    // v1 is known from a lookup; missing is known not to exist.
    api.video(&id("v1")).await.unwrap();
    api.video(&id("missing")).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let videos = api
        .lookup_videos(&[id("v2"), id("missing"), id("v1")])
        .await
        .unwrap();
    assert_eq!(videos, vec![video("v2"), video("v1")]);
    assert_eq!(calls.load(Ordering::SeqCst), 3, "only v2 was looked up");

    // Everything is known now.
    api.lookup_videos(&[id("v1"), id("v2")]).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test_log::test(switchy_async::test)]
async fn a_video_page_is_the_video_alone_by_default() {
    let fake = FakeVideoApi::default();
    let page = fake.video_page(&id("v1")).await.unwrap().unwrap();
    assert_eq!(page.video, video("v1"));
    assert_eq!(page.related, vec![]);
    assert_eq!(page.channel_subscriber_count, None);
    assert_eq!(fake.video_page(&id("missing")).await.unwrap(), None);
}

#[test_log::test(switchy_async::test)]
async fn a_cached_video_page_is_asked_again_but_remembers_the_video() {
    let fake = FakeVideoApi::default();
    let calls = fake.video_calls.clone();
    let api = CachedVideoApi::new(fake);

    assert!(api.video_page(&id("v1")).await.unwrap().is_some());
    assert!(api.video_page(&id("v1")).await.unwrap().is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2, "pages aren't cached");
    // ...but the video it showed is.
    assert_eq!(api.video(&id("v1")).await.unwrap(), Some(video("v1")));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    assert_eq!(api.video_page(&id("missing")).await.unwrap(), None);
    assert_eq!(api.video(&id("missing")).await.unwrap(), None);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test_log::test(switchy_async::test)]
async fn a_channel_has_a_videos_and_a_playlists_tab_and_nothing_more_by_default() {
    let api = MinimalVideoApi;
    let some = id("UC1");

    assert_eq!(
        api.channel_tabs(&some).await.unwrap(),
        ChannelTabs {
            tabs: vec![ChannelTab::Videos, ChannelTab::Playlists],
            search: false,
            about: false,
        }
    );
    assert_eq!(
        api.channel_sorts(&some, ChannelTab::Videos).await.unwrap(),
        vec![]
    );
    for tab in [
        ChannelTab::Home,
        ChannelTab::Shorts,
        ChannelTab::Live,
        ChannelTab::Podcasts,
    ] {
        assert_eq!(
            unsupported(api.channel_tab_items(&some, tab, None, None, None).await),
            Some("channel_tab_items"),
            "{tab}"
        );
    }
    assert_eq!(
        unsupported(
            api.channel_tab_items(
                &some,
                ChannelTab::Videos,
                Some(ChannelSort::Popular),
                None,
                None
            )
            .await
        ),
        Some("channel_tab_items sorted")
    );
    assert_eq!(
        unsupported(api.channel_shelves(&some).await),
        Some("channel_shelves")
    );
    assert_eq!(
        unsupported(api.channel_search(&some, "query", None, None).await),
        Some("channel_search")
    );
    assert_eq!(api.channel_about(&some).await.unwrap(), None);
    assert!(!api.supports_channel_search());
    assert!(!api.supports_channel_about());
}

#[test_log::test(switchy_async::test)]
async fn the_default_tabs_are_the_channels_videos_and_playlists_and_its_about_its_own() {
    let fake = FakeVideoApi::default();
    let uc1 = id("UC1");

    let videos = fake
        .channel_tab_items(&uc1, ChannelTab::Videos, None, Some(0), Some(2))
        .await
        .unwrap();
    assert_eq!(
        videos.items(),
        [video("v1").into(), video("v2").into()] as [ChannelItem; 2]
    );
    let playlists = fake
        .channel_tab_items(&uc1, ChannelTab::Playlists, None, Some(0), Some(2))
        .await
        .unwrap();
    assert_eq!(playlists.items(), [ChannelItem::from(playlist("PL1"))]);

    // The source searches, so its tabs say so
    assert!(fake.channel_tabs(&uc1).await.unwrap().search);
    assert_eq!(
        fake.channel_about(&uc1).await.unwrap(),
        Some(ChannelAbout::of(&channel("UC1")))
    );
}

#[test_log::test(switchy_async::test)]
async fn a_cached_api_remembers_what_channel_tabs_shelves_and_searches_list() {
    let fake = FakeVideoApi::default();
    let video_calls = fake.video_calls.clone();
    let channel_calls = fake.channel_calls.clone();
    let playlist_calls = fake.playlist_calls.clone();
    let artwork_calls = fake.artwork_calls.clone();
    let api = CachedVideoApi::new(fake);
    let uc1 = id("UC1");

    let first = api
        .channel_tab_items(&uc1, ChannelTab::Videos, None, Some(0), Some(1))
        .await
        .unwrap();
    assert_eq!(first.items(), [ChannelItem::from(video("v1"))]);
    // A later page fills the cache too
    let next = (first.fetch.lock().await)(1, 1).await.unwrap();
    assert_eq!(next.items(), [ChannelItem::from(video("v2"))]);
    let shelves = api.channel_shelves(&uc1).await.unwrap();
    assert_eq!(shelves[0].items.len(), 3);
    let found = api.channel_search(&uc1, "q", None, None).await.unwrap();
    assert_eq!(found.items(), [ChannelItem::from(video("q1"))]);

    for video_id in ["v1", "v2", "h1", "q1"] {
        assert_eq!(
            api.video(&id(video_id)).await.unwrap(),
            Some(video(video_id))
        );
    }
    assert_eq!(
        api.video_playlist(&id("PLh")).await.unwrap(),
        Some(playlist("PLh"))
    );
    assert_eq!(
        api.artwork(VideoArtworkKind::Video, &id("h1"))
            .await
            .unwrap(),
        thumbnails("h1")
    );
    // A channel a shelf features is its avatar, not its page: looking the
    // channel up still asks the source
    assert_eq!(
        api.artwork(VideoArtworkKind::Channel, &id("UCh"))
            .await
            .unwrap(),
        thumbnails("UCh")
    );
    assert_eq!(video_calls.load(Ordering::SeqCst), 0);
    assert_eq!(channel_calls.load(Ordering::SeqCst), 0);
    assert_eq!(playlist_calls.load(Ordering::SeqCst), 0);
    assert_eq!(artwork_calls.load(Ordering::SeqCst), 0);
    assert_eq!(api.channel(&id("UCh")).await.unwrap(), None);
    assert_eq!(channel_calls.load(Ordering::SeqCst), 1);

    // What it can't cache passes through
    assert!(api.supports_channel_search());
    assert!(!api.supports_channel_about());
    assert_eq!(
        api.channel_tabs(&uc1).await.unwrap().tabs,
        [ChannelTab::Videos, ChannelTab::Playlists]
    );
    assert_eq!(
        api.channel_sorts(&uc1, ChannelTab::Videos).await.unwrap(),
        vec![]
    );
    assert_eq!(
        api.channel_about(&uc1).await.unwrap(),
        Some(ChannelAbout::of(&channel("UC1")))
    );
}

#[test_log::test(switchy_async::test)]
async fn a_channels_banner_is_its_artwork_too() {
    let fake = FakeVideoApi::default();
    let banner = vec![Thumbnail::new("https://img.example/UC1-banner.jpg")];
    assert_eq!(
        fake.artwork(VideoArtworkKind::ChannelBanner, &id("UC1"))
            .await
            .unwrap(),
        banner
    );

    // A looked up channel's banner needs no lookup of its own
    let artwork_calls = fake.artwork_calls.clone();
    let api = CachedVideoApi::new(fake);
    api.channel(&id("UC1")).await.unwrap();
    assert_eq!(
        api.artwork(VideoArtworkKind::ChannelBanner, &id("UC1"))
            .await
            .unwrap(),
        banner
    );
    assert_eq!(artwork_calls.load(Ordering::SeqCst), 1);

    // A channel without one has none
    let banner_of_minimal = MinimalVideoApi
        .artwork(VideoArtworkKind::ChannelBanner, &id("UC1"))
        .await
        .unwrap();
    assert_eq!(banner_of_minimal, vec![]);
}
