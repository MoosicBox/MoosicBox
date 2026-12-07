//! The provider's library: the library's `YouTube` videos, channels, and
//! playlists, by their `YouTube` ids.
//!
//! Adding a `YouTube` item to the library (`moosicbox_library::video`) keeps
//! a library row linked to the item's `YouTube` id through `api_sources`.
//! The provider's `videos`, `channels`, and `video_playlists` list the
//! library's saved videos, saved channels, and playlists that came from
//! `YouTube`, as `YouTube` items: their ids are the `YouTube` ids, a video's
//! channel and a playlist's owner are `YouTube` channels, and their
//! `sources` keep the library id.
//!
//! [`Catalog`] is the provider as the library flows' source: it looks items
//! up through `InnerTube` (or in what a sync already fetched) and keeps no
//! library of its own, so a flow it runs never calls back into the
//! provider's `add_*`/`remove_*`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use moosicbox_library::db::video as library_db;
use moosicbox_music_api_models::{MediaQualityRequest, MediaStreamSource};
use moosicbox_music_models::{ApiSource, ApiSources, PlaybackQuality, id::Id};
use moosicbox_paging::PagingResult;
use moosicbox_video_api::{Error, VideoApi};
use moosicbox_video_models::{Channel, ChannelRef, Video, VideoOrId, VideoPlaylist, VideoSource};

use super::{YoutubeVideoApi, page_of};
use crate::API_SOURCE;

fn database_error(error: moosicbox_json_utils::database::DatabaseFetchError) -> Error {
    Error::Other(Box::new(error))
}

/// The `YouTube` id among `sources`.
fn youtube_id(sources: &ApiSources) -> Option<Id> {
    sources.get(&API_SOURCE).cloned()
}

/// `sources` with the library's `id` added (where the item is in the
/// library).
fn with_library_id(sources: &ApiSources, id: &Id) -> ApiSources {
    let mut sources = sources.clone();
    sources.remove_source(&ApiSource::library());
    sources.add_source(ApiSource::library(), id.clone());
    sources
}

/// Library channel ids → their `YouTube` channels, looked up once each.
struct Channels<'a> {
    db: &'a switchy_database::profiles::LibraryDatabase,
    known: BTreeMap<Id, Option<Id>>,
}

impl<'a> Channels<'a> {
    const fn new(db: &'a switchy_database::profiles::LibraryDatabase) -> Self {
        Self {
            db,
            known: BTreeMap::new(),
        }
    }

    /// The `YouTube` channel the library channel `channel` is, if it is one.
    async fn youtube(&mut self, channel: &ChannelRef) -> Result<Option<ChannelRef>, Error> {
        if !self.known.contains_key(&channel.id) {
            let id = match &channel.id {
                Id::Number(id) => library_db::get_channel(self.db, *id)
                    .await
                    .map_err(database_error)?
                    .and_then(|channel| youtube_id(&channel.sources)),
                Id::String(_) => None,
            };
            self.known.insert(channel.id.clone(), id);
        }
        Ok(self.known[&channel.id].clone().map(|id| ChannelRef {
            id,
            name: channel.name.clone(),
        }))
    }
}

/// The library video `video` as a `YouTube` video, if it came from `YouTube`.
async fn as_youtube_video(
    video: Video,
    channels: &mut Channels<'_>,
) -> Result<Option<Video>, Error> {
    let Some(id) = youtube_id(&video.sources) else {
        return Ok(None);
    };
    let channel = match &video.channel {
        Some(channel) => channels.youtube(channel).await?,
        None => None,
    };
    Ok(Some(Video {
        sources: with_library_id(&video.sources, &video.id),
        id,
        channel,
        source: VideoSource::Api(API_SOURCE.clone()),
        api_source: API_SOURCE.clone(),
        ..video
    }))
}

/// The library channel `channel` as a `YouTube` channel, if it came from
/// `YouTube`.
fn as_youtube_channel(channel: Channel) -> Option<Channel> {
    let id = youtube_id(&channel.sources)?;
    Some(Channel {
        sources: with_library_id(&channel.sources, &channel.id),
        id,
        source: VideoSource::Api(API_SOURCE.clone()),
        api_source: API_SOURCE.clone(),
        ..channel
    })
}

/// The library playlist `playlist` as a `YouTube` playlist, if it came from
/// `YouTube`.
async fn as_youtube_playlist(
    playlist: VideoPlaylist,
    channels: &mut Channels<'_>,
) -> Result<Option<VideoPlaylist>, Error> {
    let Some(id) = youtube_id(&playlist.sources) else {
        return Ok(None);
    };
    let owner = match &playlist.owner {
        Some(owner) => channels.youtube(owner).await?,
        None => None,
    };
    Ok(Some(VideoPlaylist {
        sources: with_library_id(&playlist.sources, &playlist.id),
        id,
        owner,
        source: VideoSource::Api(API_SOURCE.clone()),
        api_source: API_SOURCE.clone(),
        ..playlist
    }))
}

/// The library's saved `YouTube` videos, most recently added first.
///
/// # Errors
///
/// * If the library can't be read
pub async fn videos(
    api: &YoutubeVideoApi,
    offset: Option<u32>,
    limit: Option<u32>,
) -> PagingResult<Video, Error> {
    let db = api.youtube_auth().db();
    let mut channels = Channels::new(db);
    let mut videos = vec![];
    for video in library_db::get_first_videos(db, None)
        .await
        .map_err(database_error)?
    {
        if let Some(video) = as_youtube_video(video, &mut channels).await? {
            videos.push(video);
        }
    }
    Ok(page_of(videos, offset, limit))
}

/// The library's saved `YouTube` channels (subscriptions), most recently
/// added first.
///
/// # Errors
///
/// * If the library can't be read
pub async fn channels(
    api: &YoutubeVideoApi,
    offset: Option<u32>,
    limit: Option<u32>,
) -> PagingResult<Channel, Error> {
    let channels = library_db::get_first_channels(api.youtube_auth().db(), None)
        .await
        .map_err(database_error)?
        .into_iter()
        .filter_map(as_youtube_channel)
        .collect();
    Ok(page_of(channels, offset, limit))
}

/// The library's `YouTube` playlists, most recently added first.
///
/// # Errors
///
/// * If the library can't be read
pub async fn video_playlists(
    api: &YoutubeVideoApi,
    offset: Option<u32>,
    limit: Option<u32>,
) -> PagingResult<VideoPlaylist, Error> {
    let db = api.youtube_auth().db();
    let mut channels = Channels::new(db);
    let mut playlists = vec![];
    for playlist in library_db::get_first_video_playlists(db, None)
        .await
        .map_err(database_error)?
    {
        if let Some(playlist) = as_youtube_playlist(playlist, &mut channels).await? {
            playlists.push(playlist);
        }
    }
    Ok(page_of(playlists, offset, limit))
}

/// The provider as the source of the library's flows: `InnerTube` lookups,
/// first answered from items already fetched (a sync's lists), and no
/// library of its own.
pub struct Catalog<'a> {
    api: &'a YoutubeVideoApi,
    videos: BTreeMap<Id, Video>,
    channels: BTreeMap<Id, Channel>,
    playlists: BTreeMap<Id, VideoPlaylist>,
}

impl<'a> Catalog<'a> {
    /// `api`'s catalog, fetching everything.
    #[must_use]
    pub const fn new(api: &'a YoutubeVideoApi) -> Self {
        Self {
            api,
            videos: BTreeMap::new(),
            channels: BTreeMap::new(),
            playlists: BTreeMap::new(),
        }
    }

    /// This catalog answering lookups of `videos` without fetching them.
    #[must_use]
    pub fn with_videos(mut self, videos: impl IntoIterator<Item = Video>) -> Self {
        self.videos
            .extend(videos.into_iter().map(|x| (x.id.clone(), x)));
        self
    }

    /// This catalog answering lookups of `channels` without fetching them.
    #[must_use]
    pub fn with_channels(mut self, channels: impl IntoIterator<Item = Channel>) -> Self {
        self.channels
            .extend(channels.into_iter().map(|x| (x.id.clone(), x)));
        self
    }

    /// This catalog answering lookups of `playlists` without fetching them.
    #[must_use]
    pub fn with_playlists(mut self, playlists: impl IntoIterator<Item = VideoPlaylist>) -> Self {
        self.playlists
            .extend(playlists.into_iter().map(|x| (x.id.clone(), x)));
        self
    }
}

#[async_trait]
impl VideoApi for Catalog<'_> {
    fn source(&self) -> &ApiSource {
        &API_SOURCE
    }

    async fn video(&self, video_id: &Id) -> Result<Option<Video>, Error> {
        match self.videos.get(video_id) {
            Some(video) => Ok(Some(video.clone())),
            None => self.api.video(video_id).await,
        }
    }

    async fn channel(&self, channel_id: &Id) -> Result<Option<Channel>, Error> {
        match self.channels.get(channel_id) {
            Some(channel) => Ok(Some(channel.clone())),
            None => self.api.channel(channel_id).await,
        }
    }

    async fn channel_videos(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        self.api.channel_videos(channel_id, offset, limit).await
    }

    async fn channel_playlists(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, Error> {
        self.api.channel_playlists(channel_id, offset, limit).await
    }

    async fn video_playlist(&self, playlist_id: &Id) -> Result<Option<VideoPlaylist>, Error> {
        match self.playlists.get(playlist_id) {
            Some(playlist) => Ok(Some(playlist.clone())),
            None => self.api.video_playlist(playlist_id).await,
        }
    }

    async fn video_playlist_items(
        &self,
        playlist_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, Error> {
        self.api
            .video_playlist_items(playlist_id, offset, limit)
            .await
    }

    async fn video_source(
        &self,
        video: VideoOrId,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, Error> {
        self.api.video_source(video, quality).await
    }

    async fn video_size(
        &self,
        video: VideoOrId,
        source: &MediaStreamSource,
        quality: PlaybackQuality,
    ) -> Result<Option<u64>, Error> {
        self.api.video_size(video, source, quality).await
    }
}
