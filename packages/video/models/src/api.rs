//! Wire forms of the video types, as the HTTP and WebSocket APIs send them.
//!
//! Like `ApiTrack`, the ids are named for their kind (`videoId`, `channelId`,
//! `playlistId`). Thumbnails are sent as they are: they are the sources' own public image
//! URLs.

use moosicbox_date_utils::chrono::NaiveDateTime;
use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
use serde::{Deserialize, Serialize};

use crate::{
    Channel, ChannelItem, ChannelRef, ChannelShelf, Chapter, Thumbnail, Video, VideoPage,
    VideoPlaylist, VideoSource, best_thumbnail,
};

/// A video on the wire.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
// Flags as sources report them and the wire sends them: `isLive` (also a
// library column) predates the rest, and a source sets each on its own.
#[allow(clippy::struct_excessive_bools)]
pub struct ApiVideo {
    /// The video's id in [`ApiVideo::api_source`].
    pub video_id: Id,
    /// Its title.
    pub title: String,
    /// Its length in seconds.
    pub duration: f64,
    /// The channel that published it.
    pub channel: Option<ChannelRef>,
    /// When it was published.
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub published_at: Option<NaiveDateTime>,
    /// Its description.
    pub description: Option<String>,
    /// Its thumbnail in the sizes the source offers.
    pub thumbnails: Vec<Thumbnail>,
    /// How many times it has been viewed.
    pub view_count: Option<u64>,
    /// Whether it is a live stream.
    pub is_live: bool,
    /// Where it comes from.
    pub source: VideoSource,
    /// The source API [`ApiVideo::video_id`] belongs to.
    pub api_source: ApiSource,
    /// Its ids in every source that has it.
    pub sources: ApiSources,
    /// When it was published as the source words it relative to now (see
    /// [`Video::published_text`]).
    #[serde(default)]
    pub published_text: Option<String>,
    /// How many likes it has.
    #[serde(default)]
    pub like_count: Option<u64>,
    /// Whether it is a live stream or premiere that hasn't started.
    #[serde(default)]
    pub is_upcoming: bool,
    /// Whether it is a short.
    #[serde(default)]
    pub is_short: bool,
    /// Whether only the channel's members can watch it.
    #[serde(default)]
    pub members_only: bool,
    /// Its tags.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Its category.
    #[serde(default)]
    pub category: Option<String>,
    /// Its chapters, in order.
    #[serde(default)]
    pub chapters: Vec<Chapter>,
}

impl ApiVideo {
    /// The thumbnail to show as artwork.
    #[must_use]
    pub fn thumbnail(&self) -> Option<&Thumbnail> {
        best_thumbnail(&self.thumbnails)
    }

    /// The channel's name, if the video has a channel.
    #[must_use]
    pub fn channel_name(&self) -> Option<&str> {
        self.channel.as_ref().map(|channel| channel.name.as_str())
    }

    /// The chapter `position` seconds is in (see [`crate::chapter_at`]).
    #[must_use]
    pub fn chapter_at(&self, position: f64) -> Option<&Chapter> {
        crate::chapter_at(&self.chapters, position)
    }
}

impl From<Video> for ApiVideo {
    fn from(value: Video) -> Self {
        Self {
            video_id: value.id,
            title: value.title,
            duration: value.duration,
            channel: value.channel,
            published_at: value.published_at,
            description: value.description,
            thumbnails: value.thumbnails,
            view_count: value.view_count,
            is_live: value.is_live,
            source: value.source,
            api_source: value.api_source,
            sources: value.sources,
            published_text: value.published_text,
            like_count: value.like_count,
            is_upcoming: value.is_upcoming,
            is_short: value.is_short,
            members_only: value.members_only,
            keywords: value.keywords,
            category: value.category,
            chapters: value.chapters,
        }
    }
}

impl From<ApiVideo> for Video {
    fn from(value: ApiVideo) -> Self {
        Self {
            id: value.video_id,
            title: value.title,
            duration: value.duration,
            channel: value.channel,
            published_at: value.published_at,
            description: value.description,
            thumbnails: value.thumbnails,
            view_count: value.view_count,
            is_live: value.is_live,
            source: value.source,
            api_source: value.api_source,
            sources: value.sources,
            published_text: value.published_text,
            like_count: value.like_count,
            is_upcoming: value.is_upcoming,
            is_short: value.is_short,
            members_only: value.members_only,
            keywords: value.keywords,
            category: value.category,
            chapters: value.chapters,
        }
    }
}

/// A channel on the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiChannel {
    /// The channel's id in [`ApiChannel::api_source`].
    pub channel_id: Id,
    /// Its name.
    pub title: String,
    /// Its handle.
    pub handle: Option<String>,
    /// Its description.
    pub description: Option<String>,
    /// Its avatar in the sizes the source offers.
    pub thumbnails: Vec<Thumbnail>,
    /// Its banner image.
    pub banner: Option<Thumbnail>,
    /// How many subscribers it has.
    pub subscriber_count: Option<u64>,
    /// Where it comes from.
    pub source: VideoSource,
    /// The source API [`ApiChannel::channel_id`] belongs to.
    pub api_source: ApiSource,
    /// Its ids in every source that has it.
    pub sources: ApiSources,
    /// How many videos it has published.
    #[serde(default)]
    pub video_count: Option<u64>,
}

impl ApiChannel {
    /// The avatar to show (see [`best_thumbnail`]).
    #[must_use]
    pub fn thumbnail(&self) -> Option<&Thumbnail> {
        best_thumbnail(&self.thumbnails)
    }
}

impl From<Channel> for ApiChannel {
    fn from(value: Channel) -> Self {
        Self {
            channel_id: value.id,
            title: value.title,
            handle: value.handle,
            description: value.description,
            thumbnails: value.thumbnails,
            banner: value.banner,
            subscriber_count: value.subscriber_count,
            source: value.source,
            api_source: value.api_source,
            sources: value.sources,
            video_count: value.video_count,
        }
    }
}

impl From<ApiChannel> for Channel {
    fn from(value: ApiChannel) -> Self {
        Self {
            id: value.channel_id,
            title: value.title,
            handle: value.handle,
            description: value.description,
            thumbnails: value.thumbnails,
            banner: value.banner,
            subscriber_count: value.subscriber_count,
            source: value.source,
            api_source: value.api_source,
            sources: value.sources,
            video_count: value.video_count,
        }
    }
}

/// A video playlist on the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiVideoPlaylist {
    /// The playlist's id in [`ApiVideoPlaylist::api_source`].
    pub playlist_id: Id,
    /// Its title.
    pub title: String,
    /// Its description.
    pub description: Option<String>,
    /// The channel that owns it.
    pub owner: Option<ChannelRef>,
    /// How many videos it has.
    pub item_count: Option<u32>,
    /// Its thumbnail in the sizes the source offers.
    pub thumbnails: Vec<Thumbnail>,
    /// Where it comes from.
    pub source: VideoSource,
    /// The source API [`ApiVideoPlaylist::playlist_id`] belongs to.
    pub api_source: ApiSource,
    /// Its ids in every source that has it.
    pub sources: ApiSources,
}

impl ApiVideoPlaylist {
    /// The thumbnail to show (see [`best_thumbnail`]).
    #[must_use]
    pub fn thumbnail(&self) -> Option<&Thumbnail> {
        best_thumbnail(&self.thumbnails)
    }
}

impl From<VideoPlaylist> for ApiVideoPlaylist {
    fn from(value: VideoPlaylist) -> Self {
        Self {
            playlist_id: value.id,
            title: value.title,
            description: value.description,
            owner: value.owner,
            item_count: value.item_count,
            thumbnails: value.thumbnails,
            source: value.source,
            api_source: value.api_source,
            sources: value.sources,
        }
    }
}

impl From<ApiVideoPlaylist> for VideoPlaylist {
    fn from(value: ApiVideoPlaylist) -> Self {
        Self {
            id: value.playlist_id,
            title: value.title,
            description: value.description,
            owner: value.owner,
            item_count: value.item_count,
            thumbnails: value.thumbnails,
            source: value.source,
            api_source: value.api_source,
            sources: value.sources,
        }
    }
}

/// A video's page on the wire (see [`VideoPage`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiVideoPage {
    /// The video.
    pub video: ApiVideo,
    /// How many subscribers its channel has.
    pub channel_subscriber_count: Option<u64>,
    /// Videos related to it.
    pub related: Vec<ApiVideo>,
}

impl From<VideoPage> for ApiVideoPage {
    fn from(value: VideoPage) -> Self {
        Self {
            video: value.video.into(),
            channel_subscriber_count: value.channel_subscriber_count,
            related: value.related.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<ApiVideoPage> for VideoPage {
    fn from(value: ApiVideoPage) -> Self {
        Self {
            video: value.video.into(),
            channel_subscriber_count: value.channel_subscriber_count,
            related: value.related.into_iter().map(Into::into).collect(),
        }
    }
}

/// One item of a channel's tab, search, or home shelf on the wire (see
/// [`ChannelItem`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ApiChannelItem {
    /// A video.
    Video(ApiVideo),
    /// A video playlist.
    VideoPlaylist(ApiVideoPlaylist),
    /// A channel.
    Channel(ApiChannel),
}

impl ApiChannelItem {
    /// The video, if it's one.
    #[must_use]
    pub const fn as_video(&self) -> Option<&ApiVideo> {
        match self {
            Self::Video(video) => Some(video),
            Self::VideoPlaylist(_) | Self::Channel(_) => None,
        }
    }
}

impl From<ChannelItem> for ApiChannelItem {
    fn from(value: ChannelItem) -> Self {
        match value {
            ChannelItem::Video(video) => Self::Video(video.into()),
            ChannelItem::VideoPlaylist(playlist) => Self::VideoPlaylist(playlist.into()),
            ChannelItem::Channel(channel) => Self::Channel(channel.into()),
        }
    }
}

impl From<ApiChannelItem> for ChannelItem {
    fn from(value: ApiChannelItem) -> Self {
        match value {
            ApiChannelItem::Video(video) => Self::Video(video.into()),
            ApiChannelItem::VideoPlaylist(playlist) => Self::VideoPlaylist(playlist.into()),
            ApiChannelItem::Channel(channel) => Self::Channel(channel.into()),
        }
    }
}

/// A shelf of a channel's home page on the wire (see [`ChannelShelf`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiChannelShelf {
    /// Its title, when it has one.
    pub title: Option<String>,
    /// Its items.
    pub items: Vec<ApiChannelItem>,
}

impl From<ChannelShelf> for ApiChannelShelf {
    fn from(value: ChannelShelf) -> Self {
        Self {
            title: value.title,
            items: value.items.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<ApiChannelShelf> for ChannelShelf {
    fn from(value: ApiChannelShelf) -> Self {
        Self {
            title: value.title,
            items: value.items.into_iter().map(Into::into).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_date_utils::chrono::parse_date_time;
    use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
    use pretty_assertions::assert_eq;

    use super::*;

    fn source() -> ApiSource {
        ApiSource::register("VideoApiModelsYouTube", "YouTube")
    }

    #[test_log::test]
    fn api_channels_and_playlists_show_their_largest_thumbnail() {
        let thumbnails = vec![
            Thumbnail::new("small").with_size(88, 88),
            Thumbnail::new("large").with_size(800, 800),
        ];
        let channel = ApiChannel {
            thumbnails: thumbnails.clone(),
            ..ApiChannel::default()
        };
        let playlist = ApiVideoPlaylist {
            thumbnails,
            ..ApiVideoPlaylist::default()
        };

        assert_eq!(channel.thumbnail().map(|x| x.url.as_str()), Some("large"));
        assert_eq!(playlist.thumbnail().map(|x| x.url.as_str()), Some("large"));
        assert_eq!(ApiChannel::default().thumbnail(), None);
        assert_eq!(ApiVideoPlaylist::default().thumbnail(), None);
    }

    #[test_log::test]
    fn an_api_video_names_its_id_and_converts_both_ways() {
        let source = source();
        let video = Video {
            id: Id::String("abc".into()),
            title: "A Video".into(),
            duration: 61.5,
            channel: Some(ChannelRef::new("UC1", "A Channel")),
            published_at: Some(parse_date_time("2024-10-24T12:30:45Z").unwrap()),
            description: None,
            thumbnails: vec![Thumbnail::new("t").with_size(320, 180)],
            view_count: None,
            is_live: true,
            source: VideoSource::Api(source.clone()),
            api_source: source.clone(),
            sources: ApiSources::default().with_source(source, Id::String("abc".into())),
            published_text: Some("2 months ago".into()),
            like_count: Some(3),
            is_upcoming: false,
            is_short: true,
            members_only: true,
            keywords: vec!["k".into()],
            category: Some("Gaming".into()),
            chapters: vec![Chapter::new("Start", 0.0)],
        };
        let api = ApiVideo::from(video.clone());
        let json = serde_json::to_value(&api).unwrap();
        assert_eq!(json["videoId"], "abc");
        assert_eq!(json["publishedText"], "2 months ago");
        assert_eq!(json["isShort"], true);
        assert_eq!(json["membersOnly"], true);
        assert_eq!(json["chapters"][0]["title"], "Start");
        assert_eq!(json["publishedAt"], "2024-10-24T12:30:45");
        assert_eq!(json["isLive"], true);
        assert!(json.get("id").is_none());
        assert_eq!(serde_json::from_value::<ApiVideo>(json).unwrap(), api);
        assert_eq!(api.thumbnail().unwrap().url, "t");
        assert_eq!(api.channel_name(), Some("A Channel"));
        assert_eq!(Video::from(api), video);
        assert_eq!(ApiVideo::default().channel_name(), None);
    }

    #[test_log::test]
    fn channel_items_and_shelves_go_over_the_wire_by_kind_and_come_back() {
        let video = Video {
            id: Id::String("v1".into()),
            title: "A Video".into(),
            ..Video::default()
        };
        let shelf = ChannelShelf {
            title: Some("Featured".into()),
            items: vec![
                ChannelItem::Video(video.clone()),
                ChannelItem::VideoPlaylist(VideoPlaylist {
                    id: Id::String("PL1".into()),
                    ..VideoPlaylist::default()
                }),
                ChannelItem::Channel(Channel {
                    id: Id::String("UC1".into()),
                    ..Channel::default()
                }),
            ],
        };

        let api = ApiChannelShelf::from(shelf.clone());
        let json = serde_json::to_value(&api).unwrap();
        assert_eq!(json["title"], "Featured");
        assert_eq!(json["items"][0]["type"], "VIDEO");
        assert_eq!(json["items"][0]["videoId"], "v1");
        assert_eq!(json["items"][1]["type"], "VIDEO_PLAYLIST");
        assert_eq!(json["items"][1]["playlistId"], "PL1");
        assert_eq!(json["items"][2]["type"], "CHANNEL");
        assert_eq!(json["items"][2]["channelId"], "UC1");
        assert_eq!(
            serde_json::from_value::<ApiChannelShelf>(json).unwrap(),
            api
        );
        assert_eq!(api.items[0].as_video(), Some(&ApiVideo::from(video)));
        assert_eq!(api.items[1].as_video(), None);
        assert_eq!(ChannelShelf::from(api), shelf);
    }

    #[test_log::test]
    fn api_channels_and_playlists_convert_both_ways() {
        let source = source();
        let channel = Channel {
            id: Id::String("UC1".into()),
            title: "A Channel".into(),
            handle: Some("@a".into()),
            description: Some("d".into()),
            thumbnails: vec![Thumbnail::new("a")],
            banner: None,
            subscriber_count: Some(7),
            source: VideoSource::Api(source.clone()),
            api_source: source,
            sources: ApiSources::default(),
            video_count: Some(12),
        };
        let api = ApiChannel::from(channel.clone());
        let json = serde_json::to_value(&api).unwrap();
        assert_eq!(json["channelId"], "UC1");
        assert_eq!(json["subscriberCount"], 7);
        assert_eq!(json["videoCount"], 12);
        assert_eq!(serde_json::from_value::<ApiChannel>(json).unwrap(), api);
        assert_eq!(Channel::from(api), channel);

        let playlist = VideoPlaylist {
            id: Id::String("PL1".into()),
            title: "A Playlist".into(),
            description: None,
            owner: Some(channel.channel_ref()),
            item_count: Some(12),
            thumbnails: vec![],
            source: VideoSource::Local,
            api_source: ApiSource::library(),
            sources: ApiSources::default(),
        };
        let api = ApiVideoPlaylist::from(playlist.clone());
        let json = serde_json::to_value(&api).unwrap();
        assert_eq!(json["playlistId"], "PL1");
        assert_eq!(json["source"], "LOCAL");
        assert_eq!(
            serde_json::from_value::<ApiVideoPlaylist>(json).unwrap(),
            api
        );
        assert_eq!(VideoPlaylist::from(api), playlist);
    }

    #[test_log::test]
    fn a_video_page_converts_both_ways() {
        let page = VideoPage {
            video: Video {
                id: Id::String("v".into()),
                chapters: vec![Chapter::new("A", 0.0)],
                ..Video::default()
            },
            channel_subscriber_count: Some(1_260_000),
            related: vec![Video {
                id: Id::String("r".into()),
                ..Video::default()
            }],
        };
        let api = ApiVideoPage::from(page.clone());
        let json = serde_json::to_value(&api).unwrap();
        assert_eq!(json["video"]["videoId"], "v");
        assert_eq!(json["channelSubscriberCount"], 1_260_000);
        assert_eq!(json["related"][0]["videoId"], "r");
        assert_eq!(serde_json::from_value::<ApiVideoPage>(json).unwrap(), api);
        assert_eq!(VideoPage::from(api), page);
    }
}
