//! What a channel's page shows beyond the channel itself.
//!
//! That's its tabs, the orders a tab's list can be sorted in, the items of
//! a tab (videos, playlists, or channels), its home page's shelves, and its
//! about.
//!
//! These are generic: a source offers the tabs and sorts it has, and says
//! which (see `VideoApi::channel_tabs`); the library's channels have their
//! videos and playlists.

use std::str::FromStr;

use moosicbox_date_utils::chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::{Channel, Thumbnail, Video, VideoPlaylist};

/// A tab of a channel's page: a list of what the channel published.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ChannelTab {
    /// The home page: featured shelves.
    #[default]
    Home,
    /// Its videos.
    Videos,
    /// Its Shorts.
    Shorts,
    /// Its past, current, and upcoming live streams.
    Live,
    /// Its podcasts (playlists).
    Podcasts,
    /// The playlists it made or saved.
    Playlists,
}

impl ChannelTab {
    /// Every tab, in the order a page shows them.
    pub const ALL: [Self; 6] = [
        Self::Home,
        Self::Videos,
        Self::Shorts,
        Self::Live,
        Self::Podcasts,
        Self::Playlists,
    ];

    /// The tab as a query value: `HOME`, `VIDEOS`, `SHORTS`, `LIVE`,
    /// `PODCASTS`, or `PLAYLISTS` (as it serializes).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Home => "HOME",
            Self::Videos => "VIDEOS",
            Self::Shorts => "SHORTS",
            Self::Live => "LIVE",
            Self::Podcasts => "PODCASTS",
            Self::Playlists => "PLAYLISTS",
        }
    }

    /// Whether the tab lists playlists rather than videos.
    #[must_use]
    pub const fn lists_playlists(self) -> bool {
        matches!(self, Self::Podcasts | Self::Playlists)
    }
}

impl std::fmt::Display for ChannelTab {
    /// Its query value (see [`ChannelTab::as_str`]).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A value that names no channel tab or sort.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Unknown channel {kind}: '{value}'")]
pub struct ParseChannelError {
    /// What it was meant to be: `tab` or `sort`.
    pub kind: &'static str,
    /// The value.
    pub value: String,
}

impl FromStr for ChannelTab {
    type Err = ParseChannelError;

    /// Parses a query value ([`ChannelTab::as_str`]), ignoring case.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|tab| tab.as_str().eq_ignore_ascii_case(value))
            .ok_or_else(|| ParseChannelError {
                kind: "tab",
                value: value.to_string(),
            })
    }
}

/// The order a channel tab's list is sorted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ChannelSort {
    /// Newest first.
    Latest,
    /// Most viewed first.
    Popular,
    /// Oldest first.
    Oldest,
}

impl ChannelSort {
    /// Every sort.
    pub const ALL: [Self; 3] = [Self::Latest, Self::Popular, Self::Oldest];

    /// The sort as a query value: `LATEST`, `POPULAR`, or `OLDEST` (as it
    /// serializes).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Latest => "LATEST",
            Self::Popular => "POPULAR",
            Self::Oldest => "OLDEST",
        }
    }
}

impl std::fmt::Display for ChannelSort {
    /// Its query value (see [`ChannelSort::as_str`]).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ChannelSort {
    type Err = ParseChannelError;

    /// Parses a query value ([`ChannelSort::as_str`]), ignoring case.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|sort| sort.as_str().eq_ignore_ascii_case(value))
            .ok_or_else(|| ParseChannelError {
                kind: "sort",
                value: value.to_string(),
            })
    }
}

/// What a channel's page can show, as its source has it: the tabs (in
/// order), and whether it can be searched and has an about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ChannelTabs {
    /// The tabs it has.
    pub tabs: Vec<ChannelTab>,
    /// Whether its videos can be searched.
    pub search: bool,
    /// Whether it has an about.
    pub about: bool,
}

/// One item of a channel's tab, search, or home shelf.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChannelItem {
    /// A video.
    Video(Video),
    /// A video playlist.
    VideoPlaylist(VideoPlaylist),
    /// A channel (such as one a shelf features).
    Channel(Channel),
}

impl ChannelItem {
    /// The video, if it's one.
    #[must_use]
    pub const fn as_video(&self) -> Option<&Video> {
        match self {
            Self::Video(video) => Some(video),
            Self::VideoPlaylist(_) | Self::Channel(_) => None,
        }
    }

    /// The video, if it's one.
    #[must_use]
    pub fn into_video(self) -> Option<Video> {
        match self {
            Self::Video(video) => Some(video),
            Self::VideoPlaylist(_) | Self::Channel(_) => None,
        }
    }
}

impl From<Video> for ChannelItem {
    fn from(value: Video) -> Self {
        Self::Video(value)
    }
}

impl From<VideoPlaylist> for ChannelItem {
    fn from(value: VideoPlaylist) -> Self {
        Self::VideoPlaylist(value)
    }
}

impl From<Channel> for ChannelItem {
    fn from(value: Channel) -> Self {
        Self::Channel(value)
    }
}

/// A shelf of a channel's home page: a titled row of items.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelShelf {
    /// Its title, when it has one (a featured video has none).
    pub title: Option<String>,
    /// Its items.
    pub items: Vec<ChannelItem>,
}

/// A link a channel's about lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ChannelLink {
    /// What it's called, like "Donations".
    pub title: String,
    /// Where it goes.
    pub url: String,
}

/// What a channel's about says.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ChannelAbout {
    /// Its whole description.
    pub description: Option<String>,
    /// The links it lists.
    pub links: Vec<ChannelLink>,
    /// When it joined (the date the source shows, at midnight).
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub joined_at: Option<NaiveDateTime>,
    /// How many times its videos were viewed in all.
    pub view_count: Option<u64>,
    /// How many videos it has.
    pub video_count: Option<u64>,
    /// How many subscribers it has.
    pub subscriber_count: Option<u64>,
    /// The country it's in, as the source names it.
    pub country: Option<String>,
    /// Its address on the source.
    pub url: Option<String>,
    /// Its banner.
    pub banner: Option<Thumbnail>,
}

impl ChannelAbout {
    /// The about a source that has no more to say gives `channel`: its
    /// description, counts, and banner.
    #[must_use]
    pub fn of(channel: &Channel) -> Self {
        Self {
            description: channel.description.clone(),
            video_count: channel.video_count,
            subscriber_count: channel.subscriber_count,
            banner: channel.banner.clone(),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test_log::test]
    fn tabs_and_sorts_round_trip_as_query_values() {
        for tab in ChannelTab::ALL {
            assert_eq!(tab.to_string().parse::<ChannelTab>().unwrap(), tab);
            assert_eq!(
                serde_json::to_string(&tab).unwrap(),
                format!("\"{}\"", tab.as_str())
            );
        }
        for sort in ChannelSort::ALL {
            assert_eq!(sort.to_string().parse::<ChannelSort>().unwrap(), sort);
            assert_eq!(
                serde_json::to_string(&sort).unwrap(),
                format!("\"{}\"", sort.as_str())
            );
        }
        assert_eq!("videos".parse::<ChannelTab>().unwrap(), ChannelTab::Videos);
        assert_eq!(
            "Popular".parse::<ChannelSort>().unwrap(),
            ChannelSort::Popular
        );
    }

    #[test_log::test]
    fn unknown_tabs_and_sorts_are_errors_that_name_the_value() {
        assert_eq!(
            "posts".parse::<ChannelTab>().unwrap_err().to_string(),
            "Unknown channel tab: 'posts'"
        );
        assert_eq!(
            "".parse::<ChannelSort>().unwrap_err().to_string(),
            "Unknown channel sort: ''"
        );
    }

    #[test_log::test]
    fn only_podcasts_and_playlists_list_playlists() {
        let playlists = ChannelTab::ALL
            .into_iter()
            .filter(|tab| tab.lists_playlists())
            .collect::<Vec<_>>();
        assert_eq!(playlists, [ChannelTab::Podcasts, ChannelTab::Playlists]);
    }

    #[test_log::test]
    fn items_are_tagged_by_kind_and_give_up_their_videos() {
        let video = Video {
            title: "A video".into(),
            ..Video::default()
        };
        let item = ChannelItem::from(video.clone());
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["type"], "VIDEO");
        assert_eq!(serde_json::from_value::<ChannelItem>(json).unwrap(), item);
        assert_eq!(item.as_video(), Some(&video));
        assert_eq!(item.into_video(), Some(video));

        let playlist = ChannelItem::from(VideoPlaylist::default());
        assert_eq!(
            serde_json::to_value(&playlist).unwrap()["type"],
            "VIDEO_PLAYLIST"
        );
        assert_eq!(playlist.as_video(), None);
        assert_eq!(ChannelItem::from(Channel::default()).into_video(), None);
    }

    #[test_log::test]
    fn a_channels_own_about_is_its_description_counts_and_banner() {
        let channel = Channel {
            description: Some("About us".into()),
            video_count: Some(12),
            subscriber_count: Some(3400),
            banner: Some(Thumbnail::new("https://img/banner.jpg")),
            ..Channel::default()
        };
        assert_eq!(
            ChannelAbout::of(&channel),
            ChannelAbout {
                description: Some("About us".into()),
                video_count: Some(12),
                subscriber_count: Some(3400),
                banner: Some(Thumbnail::new("https://img/banner.jpg")),
                ..ChannelAbout::default()
            }
        );
    }
}
