//! What the `InnerTube` client reads out of `YouTube`'s responses: videos,
//! channels, and playlists as `YouTube` describes them, before they become
//! `moosicbox_video_models` types.
//!
//! These keep details the catalog types don't have (the relative publish
//! text, Shorts and members-only flags, the continuation token of a page) so
//! the provider can decide what to show and how to page.

use moosicbox_date_utils::chrono::NaiveDateTime;
use moosicbox_video_models::{ChannelSort, Chapter, Thumbnail};
use serde::{Deserialize, Serialize};

/// A channel as a video, playlist, or byline names it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtChannelRef {
    /// The channel id (`UC…`).
    pub id: String,
    /// The channel's name.
    pub name: String,
    /// The channel's handle (`@name`), when the response gives it.
    pub handle: Option<String>,
    /// The channel's avatar, when the response shows it beside the item.
    #[serde(default)]
    pub thumbnails: Vec<Thumbnail>,
}

/// Whether a video is, or will be, a live stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LiveStatus {
    /// An ordinary video (or a live stream that has ended).
    #[default]
    None,
    /// Live right now.
    Live,
    /// A scheduled live stream or premiere that hasn't started.
    Upcoming,
}

/// A video in a list: a search result, a channel upload, a playlist entry, or
/// a related video.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtVideo {
    /// The video id (11 characters).
    pub id: String,
    /// Its title.
    pub title: String,
    /// The channel that published it, when the list names it (a channel's own
    /// uploads don't).
    pub channel: Option<YtChannelRef>,
    /// Its length in seconds; `None` for a live or upcoming stream and when the
    /// list doesn't say.
    pub duration_secs: Option<u64>,
    /// Its thumbnail in the sizes offered.
    pub thumbnails: Vec<Thumbnail>,
    /// How many times it was viewed (or, live, how many are watching).
    pub view_count: Option<u64>,
    /// When it was published, as `YouTube` words it ("3 weeks ago",
    /// "Streamed 12 days ago"). Lists only give this relative form.
    pub published_text: Option<String>,
    /// Its description, or the snippet of it a list shows.
    pub description: Option<String>,
    /// Whether it is live or upcoming.
    pub live: LiveStatus,
    /// Whether it is a Short.
    pub is_short: bool,
    /// Whether only the channel's members can watch it.
    pub members_only: bool,
}

/// What kind of list a playlist is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlaylistKind {
    /// An ordinary playlist.
    #[default]
    Playlist,
    /// A podcast (a playlist the channel marked as one).
    Podcast,
    /// An automatic mix (`RD…`), which never ends.
    Mix,
}

/// A playlist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtPlaylist {
    /// The playlist id (`PL…`, `OLAK…`, `LL`, `WL`, …).
    pub id: String,
    /// Its title.
    pub title: String,
    /// What kind of list it is.
    pub kind: PlaylistKind,
    /// The channel that owns it, when the response names it.
    pub owner: Option<YtChannelRef>,
    /// How many videos it has, when the response says.
    pub video_count: Option<u32>,
    /// Its thumbnail in the sizes offered.
    pub thumbnails: Vec<Thumbnail>,
    /// Its description.
    pub description: Option<String>,
}

/// A channel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtChannel {
    /// The channel id (`UC…`).
    pub id: String,
    /// Its name.
    pub title: String,
    /// Its handle (`@name`).
    pub handle: Option<String>,
    /// Its description, or the snippet of it a list shows.
    pub description: Option<String>,
    /// Its avatar in the sizes offered.
    pub thumbnails: Vec<Thumbnail>,
    /// Its banner in the sizes offered.
    pub banner: Vec<Thumbnail>,
    /// How many subscribers it has (`YouTube` rounds this, "1.26M").
    pub subscriber_count: Option<u64>,
    /// How many videos it has.
    pub video_count: Option<u64>,
}

/// One result of a search or one item of a channel tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SearchItem {
    /// A video.
    Video(YtVideo),
    /// A channel.
    Channel(YtChannel),
    /// A playlist.
    Playlist(YtPlaylist),
}

impl SearchItem {
    /// The item's id: a video, channel, or playlist id.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Video(video) => &video.id,
            Self::Channel(channel) => &channel.id,
            Self::Playlist(playlist) => &playlist.id,
        }
    }
}

/// Which results a search returns.
///
/// The filters are `YouTube`'s own search `params` (protobuf, base64, as the
/// web client sends them).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SearchFilter {
    /// Everything: videos, channels, and playlists mixed.
    #[default]
    All,
    /// Videos only.
    Videos,
    /// Channels only.
    Channels,
    /// Playlists only.
    Playlists,
    /// Live streams only.
    Live,
}

impl SearchFilter {
    /// The search request's `params` for this filter; `None` for
    /// [`Self::All`].
    #[must_use]
    pub const fn params(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Videos => Some("EgIQAQ%3D%3D"),
            Self::Channels => Some("EgIQAg%3D%3D"),
            Self::Playlists => Some("EgIQAw%3D%3D"),
            Self::Live => Some("EgJAAQ%3D%3D"),
        }
    }
}

/// A tab of a channel's page (the generic one: a video source's tabs).
pub use moosicbox_video_models::ChannelTab;

/// The browse `params` of a channel's search: `browse` with them and a
/// `query` searches the channel's videos.
pub const CHANNEL_SEARCH_PARAMS: &str = "EgZzZWFyY2jyBgQKAloA";

/// How `YouTube` names a [`ChannelTab`]: the browse `params` that open it,
/// and the last segment of its URL (`/@name/videos`), which a channel's tab
/// list links to.
pub trait ChannelTabParams {
    /// The browse request's `params` for this tab.
    #[must_use]
    fn params(self) -> &'static str;

    /// The last segment of the tab's URL: `featured`, `videos`, `shorts`,
    /// `streams`, `podcasts`, or `playlists`.
    #[must_use]
    fn url_segment(self) -> &'static str;
}

impl ChannelTabParams for ChannelTab {
    fn params(self) -> &'static str {
        match self {
            Self::Home => "EghmZWF0dXJlZPIGBAoCMgA%3D",
            Self::Videos => "EgZ2aWRlb3PyBgQKAjoA",
            Self::Shorts => "EgZzaG9ydHPyBgUKA5oBAA%3D%3D",
            Self::Live => "EgdzdHJlYW1z8gYECgJ6AA%3D%3D",
            Self::Podcasts => "Eghwb2RjYXN0c_IGBQoDugEA",
            Self::Playlists => "EglwbGF5bGlzdHPyBgoKCEIGCgIQaCIA",
        }
    }

    fn url_segment(self) -> &'static str {
        match self {
            Self::Home => "featured",
            Self::Videos => "videos",
            Self::Shorts => "shorts",
            Self::Live => "streams",
            Self::Podcasts => "podcasts",
            Self::Playlists => "playlists",
        }
    }
}

/// A sort chip of a channel tab ("Latest", "Popular", "Oldest"): the
/// continuation token that reloads the tab sorted that way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtSortChip {
    /// The order it sorts in.
    pub sort: ChannelSort,
    /// The continuation token of the tab's first page sorted that way.
    pub token: String,
    /// Whether the tab is sorted that way already.
    pub selected: bool,
}

/// A shelf of a channel's home page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtShelf {
    /// Its title (a featured video has none).
    pub title: Option<String>,
    /// Its items.
    pub items: Vec<SearchItem>,
}

/// One page of a list and the token that fetches the next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemsPage<T> {
    /// The page's items.
    pub items: Vec<T>,
    /// The continuation token of the next page; `None` on the last page.
    pub continuation: Option<String>,
}

impl<T> Default for ItemsPage<T> {
    fn default() -> Self {
        Self {
            items: vec![],
            continuation: None,
        }
    }
}

impl<T> ItemsPage<T> {
    /// A page of `items`, followed by the page `continuation` fetches.
    #[must_use]
    pub const fn new(items: Vec<T>, continuation: Option<String>) -> Self {
        Self {
            items,
            continuation,
        }
    }
}

/// The first page of a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResults {
    /// `YouTube`'s estimate of how many results there are.
    pub estimated_results: Option<u64>,
    /// The first page of results.
    pub page: ItemsPage<SearchItem>,
}

/// A channel tab: the channel and the tab's first page, with what the
/// channel's page shows around it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelPage {
    /// The channel.
    pub channel: YtChannel,
    /// The tab's first page (on [`ChannelTab::Home`], every shelf's items
    /// flattened).
    pub page: ItemsPage<SearchItem>,
    /// The tabs the channel has, in order (the ones `ChannelTab` names).
    #[serde(default)]
    pub tabs: Vec<ChannelTab>,
    /// The tab's sort chips, when it has them.
    #[serde(default)]
    pub sorts: Vec<YtSortChip>,
    /// On [`ChannelTab::Home`], its shelves.
    #[serde(default)]
    pub shelves: Vec<YtShelf>,
    /// The continuation token of the channel's about (the header's "more").
    #[serde(default)]
    pub about_continuation: Option<String>,
}

/// A playlist and its first page of videos.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistPage {
    /// The playlist.
    pub playlist: YtPlaylist,
    /// Its first page of videos.
    pub page: ItemsPage<YtVideo>,
}

/// The playlist a watch page plays from, with its queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistPanel {
    /// The playlist.
    pub playlist: YtPlaylist,
    /// The videos the panel lists.
    pub videos: Vec<YtVideo>,
    /// Where the watched video is in [`Self::videos`].
    pub current_index: Option<u32>,
}

/// A watch page (`next`): the video, related videos, and the playlist it plays
/// from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchPage {
    /// The video, with its full description and channel. The watch page has
    /// no duration; [`PlayerResponse`] does.
    pub video: YtVideo,
    /// When it was published (the date `YouTube` shows, at midnight).
    pub published_at: Option<NaiveDateTime>,
    /// How many subscribers its channel has.
    pub channel_subscriber_count: Option<u64>,
    /// How many likes it has, when public.
    pub like_count: Option<u64>,
    /// Its chapters: the player bar's markers, else the timestamps its
    /// description lists.
    pub chapters: Vec<Chapter>,
    /// Related videos.
    pub related: ItemsPage<YtVideo>,
    /// The playlist, when the page was opened with one.
    pub playlist: Option<PlaylistPanel>,
}

/// Whether a video can be played, from the `player` endpoint's
/// `playabilityStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Playability {
    /// Playable.
    Ok,
    /// Playable, but the response only carries metadata: the web client
    /// needs the player's signature timestamp to return streams ("The page
    /// needs to be reloaded."). Streams come from the extractor anyway.
    MetadataOnly {
        /// `YouTube`'s reason.
        reason: Option<String>,
    },
    /// Only viewers who confirm their age (signed in) can watch it.
    AgeRestricted {
        /// `YouTube`'s reason.
        reason: Option<String>,
    },
    /// `YouTube` wants a signed-in viewer (a bot check or a private video).
    LoginRequired {
        /// `YouTube`'s reason.
        reason: Option<String>,
    },
    /// Only the channel's members can watch it.
    MembersOnly {
        /// `YouTube`'s reason.
        reason: Option<String>,
    },
    /// Not available in the requesting country.
    RegionLocked {
        /// `YouTube`'s reason.
        reason: Option<String>,
        /// The countries (ISO 3166-1 alpha-2) it is available in.
        available_countries: Vec<String>,
    },
    /// A live stream or premiere that hasn't started.
    Upcoming {
        /// `YouTube`'s reason ("This live event will begin in …").
        reason: Option<String>,
        /// When it is scheduled to start (UTC).
        starts_at: Option<NaiveDateTime>,
    },
    /// Not playable for another reason.
    Unplayable {
        /// `YouTube`'s reason.
        reason: Option<String>,
    },
    /// The video doesn't exist or was removed (no metadata either).
    Unavailable {
        /// `YouTube`'s reason.
        reason: Option<String>,
    },
    /// A status this client doesn't know.
    Other {
        /// The `playabilityStatus.status` value.
        status: String,
        /// `YouTube`'s reason.
        reason: Option<String>,
    },
}

impl Playability {
    /// Whether the video can be played (possibly through the extractor):
    /// [`Self::Ok`] or [`Self::MetadataOnly`].
    #[must_use]
    pub const fn is_playable(&self) -> bool {
        matches!(self, Self::Ok | Self::MetadataOnly { .. })
    }

    /// `YouTube`'s reason, when it gave one.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Ok => None,
            Self::MetadataOnly { reason }
            | Self::AgeRestricted { reason }
            | Self::LoginRequired { reason }
            | Self::MembersOnly { reason }
            | Self::RegionLocked { reason, .. }
            | Self::Upcoming { reason, .. }
            | Self::Unplayable { reason }
            | Self::Unavailable { reason }
            | Self::Other { reason, .. } => reason.as_deref(),
        }
    }
}

/// Who can find a video.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Visibility {
    /// Anyone: it is listed in search and on its channel.
    #[default]
    Public,
    /// Anyone with the link.
    Unlisted,
    /// Only its owner and who they share it with.
    Private,
}

/// A video's metadata from the `player` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoDetails {
    /// The video, with its full description, channel, and exact view count.
    pub video: YtVideo,
    /// When it was published (UTC).
    pub published_at: Option<NaiveDateTime>,
    /// When its live stream started or is scheduled to start (UTC).
    pub live_start: Option<NaiveDateTime>,
    /// Its tags.
    pub keywords: Vec<String>,
    /// Its category ("Film & Animation").
    pub category: Option<String>,
    /// The countries (ISO 3166-1 alpha-2) it is available in; empty when the
    /// response doesn't say.
    pub available_countries: Vec<String>,
    /// Whether `YouTube` considers it family safe.
    pub is_family_safe: bool,
    /// Whether it is, or was, a live stream.
    pub is_live_content: bool,
    /// Who can find it.
    pub visibility: Visibility,
    /// How many likes it has, when public.
    pub like_count: Option<u64>,
}

/// The `player` endpoint's answer: playability, and metadata unless the video
/// doesn't exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerResponse {
    /// Whether it can be played.
    pub playability: Playability,
    /// Its metadata; `None` when [`Playability::Unavailable`].
    pub details: Option<VideoDetails>,
}

/// The guide (side menu): whether the session is signed in, and the
/// subscribed channels it lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Guide {
    /// Whether the request was signed in.
    pub signed_in: bool,
    /// The subscribed channels (signed in only).
    pub subscriptions: Vec<YtChannel>,
}

/// The account a signed-in session belongs to, as the account menu
/// (`account/account_menu`) names it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct YoutubeAccount {
    /// The account's name.
    pub name: Option<String>,
    /// Its channel's handle (`@name`), when it has a channel.
    pub handle: Option<String>,
    /// Its avatar's URL (the largest the menu offers).
    pub photo_url: Option<String>,
}

impl YoutubeAccount {
    /// How to name the account to the user: its handle, else its name.
    #[must_use]
    pub fn display_name(&self) -> Option<&str> {
        self.handle.as_deref().or(self.name.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn accounts_are_named_by_handle_then_name() {
        let mut account = YoutubeAccount {
            name: Some("Me".to_string()),
            handle: Some("@me".to_string()),
            photo_url: None,
        };
        assert_eq!(account.display_name(), Some("@me"));
        account.handle = None;
        assert_eq!(account.display_name(), Some("Me"));
        assert_eq!(YoutubeAccount::default().display_name(), None);
    }

    #[test]
    fn search_filters_carry_the_web_clients_params() {
        assert_eq!(SearchFilter::All.params(), None);
        assert_eq!(SearchFilter::Videos.params(), Some("EgIQAQ%3D%3D"));
        assert_eq!(SearchFilter::Channels.params(), Some("EgIQAg%3D%3D"));
        assert_eq!(SearchFilter::Playlists.params(), Some("EgIQAw%3D%3D"));
        assert_eq!(SearchFilter::Live.params(), Some("EgJAAQ%3D%3D"));
    }

    #[test]
    fn channel_tabs_carry_distinct_params_and_url_segments() {
        let params = ChannelTab::ALL
            .iter()
            .map(|tab| tab.params())
            .chain([CHANNEL_SEARCH_PARAMS])
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(params.len(), ChannelTab::ALL.len() + 1);
        let segments = ChannelTab::ALL
            .iter()
            .map(|tab| tab.url_segment())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(segments.len(), ChannelTab::ALL.len());
        assert_eq!(ChannelTab::Videos.params(), "EgZ2aWRlb3PyBgQKAjoA");
        assert_eq!(
            ChannelTab::Playlists.params(),
            "EglwbGF5bGlzdHPyBgoKCEIGCgIQaCIA"
        );
        assert_eq!(ChannelTab::Live.url_segment(), "streams");
        assert_eq!(ChannelTab::Home.url_segment(), "featured");
    }

    #[test]
    fn search_items_serialize_tagged_by_type() {
        let item = SearchItem::Playlist(YtPlaylist {
            id: "PL1".into(),
            title: "List".into(),
            kind: PlaylistKind::Podcast,
            ..YtPlaylist::default()
        });
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["type"], "PLAYLIST");
        assert_eq!(json["kind"], "PODCAST");
        assert_eq!(json["videoCount"], serde_json::Value::Null);
        assert_eq!(item.id(), "PL1");
        assert_eq!(serde_json::from_value::<SearchItem>(json).unwrap(), item);

        assert_eq!(
            SearchItem::Video(YtVideo {
                id: "v".into(),
                ..YtVideo::default()
            })
            .id(),
            "v"
        );
        assert_eq!(
            SearchItem::Channel(YtChannel {
                id: "UC".into(),
                ..YtChannel::default()
            })
            .id(),
            "UC"
        );
    }

    #[test]
    fn playability_reports_playable_states_and_reasons() {
        assert!(Playability::Ok.is_playable());
        assert!(Playability::MetadataOnly { reason: None }.is_playable());
        assert_eq!(Playability::Ok.reason(), None);

        let locked = Playability::RegionLocked {
            reason: Some("Video unavailable".into()),
            available_countries: vec!["JP".into()],
        };
        assert!(!locked.is_playable());
        assert_eq!(locked.reason(), Some("Video unavailable"));

        let other = Playability::Other {
            status: "NEW".into(),
            reason: None,
        };
        assert!(!other.is_playable());
        assert_eq!(
            serde_json::to_value(&other).unwrap(),
            serde_json::json!({"type": "OTHER", "status": "NEW", "reason": null})
        );
    }

    #[test]
    fn items_pages_default_to_an_empty_last_page() {
        let page = ItemsPage::<YtVideo>::default();
        assert_eq!(page.items, vec![]);
        assert_eq!(page.continuation, None);
        assert_eq!(
            ItemsPage::new(vec![1], Some("t".into())),
            ItemsPage {
                items: vec![1],
                continuation: Some("t".into())
            }
        );
    }
}
