//! Data models for video catalogs: videos, the channels that publish them, and video
//! playlists.
//!
//! A video is its own type, never a fake music track: it has a channel instead of an album
//! and an artist, thumbnails instead of album covers, and a publish date. Everything that
//! plays (queues, sessions, file serving) takes a `MediaItem` from
//! `moosicbox_media_models`, which wraps either a music `Track` or a [`Video`].
//!
//! # Main Types
//!
//! * [`Video`] - A video with its channel, thumbnails, and sources
//! * [`Channel`] - A channel (the "artist" when videos are shown as audio)
//! * [`VideoPlaylist`] - A playlist of videos
//! * [`VideoSource`] - Where a video comes from: local storage or a source API
//! * [`channel`] - What a channel's page shows: its tabs ([`ChannelTab`]), sorts
//!   ([`ChannelSort`]), items, home shelves, and about
//! * [`api`] - The wire forms ([`api::ApiVideo`], [`api::ApiChannel`],
//!   [`api::ApiVideoPlaylist`])
//!
//! # Features
//!
//! * `db` - Conversions from `switchy_database` values and rows
//! * `openapi` - `utoipa` schemas for the wire forms

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::str::FromStr;

use moosicbox_date_utils::chrono::NaiveDateTime;
use moosicbox_json_utils::{ParseError, ToValueType};
use moosicbox_music_models::{ApiSource, ApiSources, FromStringApiSourceError, id::Id};
use serde::{Deserialize, Serialize};

/// Wire forms of the video types.
pub mod api;

/// A channel's tabs, sorts, items, shelves, and about.
pub mod channel;

pub use channel::{
    ChannelAbout, ChannelItem, ChannelLink, ChannelShelf, ChannelSort, ChannelTab, ChannelTabs,
    ParseChannelError,
};

/// Conversions from `switchy_database` values and rows.
#[cfg(feature = "db")]
pub mod db;

/// One size of an image: a video thumbnail, a channel avatar, or a banner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Thumbnail {
    /// Where the image is.
    pub url: String,
    /// Its width in pixels, when known.
    pub width: Option<u32>,
    /// Its height in pixels, when known.
    pub height: Option<u32>,
}

impl Thumbnail {
    /// A thumbnail at `url` of unknown size.
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            width: None,
            height: None,
        }
    }

    /// This thumbnail with its size.
    #[must_use]
    pub const fn with_size(mut self, width: u32, height: u32) -> Self {
        self.width = Some(width);
        self.height = Some(height);
        self
    }

    /// Its area in pixels, 0 when either dimension is unknown.
    #[must_use]
    pub fn area(&self) -> u64 {
        u64::from(self.width.unwrap_or(0)) * u64::from(self.height.unwrap_or(0))
    }
}

/// The largest of `thumbnails` (by area), or the first when none has a known size.
///
/// Sources list several sizes of one image; this picks the one to show as artwork.
#[must_use]
pub fn best_thumbnail(thumbnails: &[Thumbnail]) -> Option<&Thumbnail> {
    thumbnails
        .iter()
        .enumerate()
        // On equal areas the earlier one wins, so an all-unknown list gives the first.
        .max_by(|(a_index, a), (b_index, b)| a.area().cmp(&b.area()).then(b_index.cmp(a_index)))
        .map(|(_, thumbnail)| thumbnail)
}

/// `thumbnails` in the order to try them for a `width` x `height` box.
///
/// The smallest that covers the box (at least `width` wide and `height`
/// tall) comes first, so it is shrunk rather than enlarged. The rest follow
/// largest first, those of unknown size last, so a thumbnail that fails to
/// load falls back to the next best. Equal sizes keep the source's order.
#[must_use]
pub fn thumbnails_for_size(thumbnails: &[Thumbnail], width: u32, height: u32) -> Vec<&Thumbnail> {
    let covers = |thumbnail: &Thumbnail| {
        thumbnail.width.is_some_and(|w| w >= width) && thumbnail.height.is_some_and(|h| h >= height)
    };
    let mut ordered = thumbnails.iter().collect::<Vec<_>>();
    // Stable: equal sizes keep the source's order.
    ordered.sort_by_key(|thumbnail| std::cmp::Reverse(thumbnail.area()));
    let smallest = ordered
        .iter()
        .filter(|thumbnail| covers(thumbnail))
        .map(|thumbnail| thumbnail.area())
        .min();
    let index = smallest.and_then(|area| {
        ordered
            .iter()
            .position(|thumbnail| covers(thumbnail) && thumbnail.area() == area)
    });
    if let Some(index) = index {
        let smallest = ordered.remove(index);
        ordered.insert(0, smallest);
    }
    ordered
}

/// What a piece of video artwork belongs to: a video (its thumbnail), a
/// channel (its avatar or its banner), or a video playlist (its thumbnail).
///
/// The server serves each under its own path: `/files/videos/{id}/...`,
/// `/files/channels/{id}/...`, `/files/channel-banners/{id}/...`, and
/// `/files/video-playlists/{id}/...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum VideoArtworkKind {
    /// A video's thumbnail.
    Video,
    /// A channel's avatar.
    Channel,
    /// A video playlist's thumbnail.
    VideoPlaylist,
    /// A channel's banner: the wide image across the top of its page.
    ChannelBanner,
}

impl VideoArtworkKind {
    /// Every kind.
    pub const ALL: [Self; 4] = [
        Self::Video,
        Self::Channel,
        Self::VideoPlaylist,
        Self::ChannelBanner,
    ];

    /// The segment of the server's `/files` path its artwork is under:
    /// `videos`, `channels`, `video-playlists`, or `channel-banners`.
    #[must_use]
    pub const fn path_segment(self) -> &'static str {
        match self {
            Self::Video => "videos",
            Self::Channel => "channels",
            Self::VideoPlaylist => "video-playlists",
            Self::ChannelBanner => "channel-banners",
        }
    }
}

impl std::fmt::Display for VideoArtworkKind {
    /// Its path segment (see [`VideoArtworkKind::path_segment`]).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.path_segment())
    }
}

/// Where a video, channel, or video playlist comes from.
///
/// Serialized as `"LOCAL"` or `"API:<source id>"`, the same as a track's source.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VideoSource {
    /// Stored locally.
    #[default]
    Local,
    /// From a source API.
    Api(ApiSource),
}

impl VideoSource {
    /// The source API whose ids this source's items use: the library for
    /// [`VideoSource::Local`].
    #[must_use]
    pub fn api_source(&self) -> ApiSource {
        match self {
            Self::Local => ApiSource::library(),
            Self::Api(source) => source.clone(),
        }
    }

    /// Whether the item is stored locally.
    #[must_use]
    pub const fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }
}

/// A string that isn't `LOCAL` or `API:<registered source>`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Invalid video source: '{0}'")]
pub struct ParseVideoSourceError(pub String);

impl FromStr for VideoSource {
    type Err = ParseVideoSourceError;

    /// Parses `LOCAL` or `API:<source id>`.
    ///
    /// # Errors
    ///
    /// * If the string is neither `LOCAL` nor `API:<id>`
    /// * If `<id>` isn't a registered [`ApiSource`]
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.split_once(':') {
            Some(("API", source)) => {
                Ok(Self::Api(source.parse().map_err(
                    |_: FromStringApiSourceError| ParseVideoSourceError(value.into()),
                )?))
            }
            None if value == "LOCAL" => Ok(Self::Local),
            _ => Err(ParseVideoSourceError(value.into())),
        }
    }
}

impl TryFrom<&str> for VideoSource {
    type Error = ParseVideoSourceError;

    /// Parses `LOCAL` or `API:<source id>`.
    ///
    /// # Errors
    ///
    /// * See [`VideoSource::from_str`]
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl std::fmt::Display for VideoSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local => f.write_str("LOCAL"),
            Self::Api(source) => write!(f, "API:{source}"),
        }
    }
}

impl Serialize for VideoSource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for VideoSource {
    /// Deserializes `"LOCAL"` or `"API:<source id>"`.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a valid video source (see [`VideoSource::from_str`])
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

impl From<ApiSource> for VideoSource {
    /// The source API's own items; the library's are [`VideoSource::Local`].
    fn from(value: ApiSource) -> Self {
        if value.is_library() {
            Self::Local
        } else {
            Self::Api(value)
        }
    }
}

impl From<&ApiSource> for VideoSource {
    fn from(value: &ApiSource) -> Self {
        value.clone().into()
    }
}

impl From<VideoSource> for ApiSource {
    fn from(value: VideoSource) -> Self {
        value.api_source()
    }
}

impl ToValueType<VideoSource> for &serde_json::Value {
    /// Reads a video source from a JSON string.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a valid video source
    fn to_value_type(self) -> Result<VideoSource, ParseError> {
        self.as_str()
            .ok_or_else(|| ParseError::ConvertType("VideoSource".into()))?
            .parse()
            .map_err(|e: ParseVideoSourceError| ParseError::ConvertType(e.to_string()))
    }
}

#[cfg(feature = "openapi")]
impl utoipa::PartialSchema for VideoSource {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        <String as utoipa::PartialSchema>::schema()
    }
}

#[cfg(feature = "openapi")]
impl utoipa::ToSchema for VideoSource {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("VideoSource")
    }
}

/// A reference to a channel: enough to name it, link to it, and show its
/// avatar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ChannelRef {
    /// The channel's id in the video's source.
    pub id: Id,
    /// The channel's name.
    pub name: String,
    /// The channel's avatar in the sizes the source offers, when the source
    /// shows it next to the video.
    #[serde(default)]
    pub thumbnails: Vec<Thumbnail>,
}

impl ChannelRef {
    /// A reference to the channel `id` named `name`, without an avatar.
    #[must_use]
    pub fn new(id: impl Into<Id>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            thumbnails: vec![],
        }
    }

    /// This reference with the channel's avatar.
    #[must_use]
    pub fn with_thumbnails(mut self, thumbnails: Vec<Thumbnail>) -> Self {
        self.thumbnails = thumbnails;
        self
    }

    /// The avatar to show (see [`best_thumbnail`]).
    #[must_use]
    pub fn thumbnail(&self) -> Option<&Thumbnail> {
        best_thumbnail(&self.thumbnails)
    }
}

/// A chapter of a video: a titled part starting `start` seconds in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Chapter {
    /// Its title.
    pub title: String,
    /// Where it starts, in seconds from the video's start.
    pub start: f64,
    /// A frame of it in the sizes the source offers, when it has one.
    #[serde(default)]
    pub thumbnails: Vec<Thumbnail>,
}

impl Chapter {
    /// A chapter titled `title` starting `start` seconds in, without a
    /// thumbnail.
    #[must_use]
    pub fn new(title: impl Into<String>, start: f64) -> Self {
        Self {
            title: title.into(),
            start,
            thumbnails: vec![],
        }
    }
}

/// The fewest timestamps a description lists for them to be chapters, as
/// video sites require.
pub const MIN_DESCRIPTION_CHAPTERS: usize = 3;

/// Seconds from a clock time, the way descriptions write a moment of a
/// video: `7:45`, `01:23:31` (the first part one or two digits, the rest
/// two and under 60). `None` for anything else.
#[must_use]
pub fn clock_seconds(text: &str) -> Option<u64> {
    let parts = text.split(':').collect::<Vec<_>>();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    parts
        .iter()
        .enumerate()
        .try_fold(0_u64, |total, (index, part)| {
            let digits = if index == 0 { 1..=2 } else { 2..=2 };
            if !digits.contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let value = part.parse::<u64>().ok()?;
            // Minutes after hours, and seconds, are under 60
            if index > 0 && value >= 60 {
                return None;
            }
            Some(total * 60 + value)
        })
}

/// The chapter a description line names: a clock time (optionally in
/// brackets) at the start or the end of the line, and the rest of the line
/// as the title, without the punctuation that separates them.
fn description_chapter(line: &str) -> Option<Chapter> {
    const SEPARATORS: &[char] = &['-', '–', '—', ':', '|', '·', '•', ' ', '\t'];
    let unbracket = |word: &str| {
        word.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']'))
            .to_string()
    };
    let line = line.trim();
    let (first, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let (start, title) = if let Some(start) = clock_seconds(&unbracket(first)) {
        (start, rest)
    } else {
        let (rest, last) = line.rsplit_once(char::is_whitespace)?;
        (clock_seconds(&unbracket(last))?, rest)
    };
    let title = title.trim_matches(SEPARATORS);
    #[allow(clippy::cast_precision_loss)]
    (!title.is_empty()).then(|| Chapter::new(title, start as f64))
}

/// The chapters a description lists, one per line as `0:00 Intro` (or
/// `Intro - 0:00`), the way video sites read them.
///
/// They count only when there are at least [`MIN_DESCRIPTION_CHAPTERS`],
/// the first starts at `0:00`, and each starts after the one before: a
/// description that merely mentions some times has no chapters.
#[must_use]
pub fn chapters_from_description(description: &str) -> Vec<Chapter> {
    let chapters = description
        .lines()
        .filter_map(description_chapter)
        .collect::<Vec<_>>();
    let valid = chapters.len() >= MIN_DESCRIPTION_CHAPTERS
        && chapters[0].start == 0.0
        && chapters
            .windows(2)
            .all(|pair| pair[0].start < pair[1].start);
    if valid { chapters } else { vec![] }
}

/// The chapter of `chapters` (in order) that `position` seconds is in.
#[must_use]
pub fn chapter_at(chapters: &[Chapter], position: f64) -> Option<&Chapter> {
    chapters
        .iter()
        .take_while(|chapter| chapter.start <= position)
        .last()
}

/// A video.
///
/// Nothing here describes how it is streamed: a source can offer one video in many
/// formats, so the stream format belongs to the resolved stream (`MediaStreamSource`), not
/// to the catalog entry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
// Flags as sources report them and the wire sends them: `isLive` (also a
// library column) predates the rest, and a source sets each on its own.
#[allow(clippy::struct_excessive_bools)]
pub struct Video {
    /// The video's id in [`Video::api_source`].
    pub id: Id,
    /// Its title.
    pub title: String,
    /// Its length in seconds (0 for a live stream that hasn't ended).
    pub duration: f64,
    /// The channel that published it; shown as the artist when played as audio.
    pub channel: Option<ChannelRef>,
    /// When it was published.
    pub published_at: Option<NaiveDateTime>,
    /// Its description.
    pub description: Option<String>,
    /// Its thumbnail in the sizes the source offers.
    pub thumbnails: Vec<Thumbnail>,
    /// How many times it has been viewed, when the source says.
    pub view_count: Option<u64>,
    /// Whether it is a live stream.
    pub is_live: bool,
    /// Where it comes from.
    pub source: VideoSource,
    /// The source API [`Video::id`] belongs to.
    pub api_source: ApiSource,
    /// Its ids in every source that has it.
    pub sources: ApiSources,
    /// When it was published as the source words it relative to now ("3
    /// weeks ago"), when that is all a list says. [`Video::published_at`] is
    /// then the approximate date it works out to.
    #[serde(default)]
    pub published_text: Option<String>,
    /// How many likes it has, when the source says.
    #[serde(default)]
    pub like_count: Option<u64>,
    /// Whether it is a live stream or premiere that hasn't started.
    #[serde(default)]
    pub is_upcoming: bool,
    /// Whether it is a short (vertical, under a few minutes).
    #[serde(default)]
    pub is_short: bool,
    /// Whether only the channel's members can watch it.
    #[serde(default)]
    pub members_only: bool,
    /// Its tags.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Its category ("Film & Animation"), when the source says.
    #[serde(default)]
    pub category: Option<String>,
    /// Its chapters, in order; empty when it has none or the source didn't
    /// say.
    #[serde(default)]
    pub chapters: Vec<Chapter>,
}

impl Video {
    /// The thumbnail to show as artwork (see [`best_thumbnail`]).
    #[must_use]
    pub fn thumbnail(&self) -> Option<&Thumbnail> {
        best_thumbnail(&self.thumbnails)
    }

    /// The chapter `position` seconds is in (see [`chapter_at`]).
    #[must_use]
    pub fn chapter_at(&self, position: f64) -> Option<&Chapter> {
        chapter_at(&self.chapters, position)
    }

    /// The channel's name, if the video has a channel.
    #[must_use]
    pub fn channel_name(&self) -> Option<&str> {
        self.channel.as_ref().map(|channel| channel.name.as_str())
    }
}

/// A channel: who publishes videos.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    /// The channel's id in [`Channel::api_source`].
    pub id: Id,
    /// Its name.
    pub title: String,
    /// Its handle (such as `@name`), when it has one.
    pub handle: Option<String>,
    /// Its description.
    pub description: Option<String>,
    /// Its avatar in the sizes the source offers.
    pub thumbnails: Vec<Thumbnail>,
    /// Its banner image.
    pub banner: Option<Thumbnail>,
    /// How many subscribers it has, when the source says.
    pub subscriber_count: Option<u64>,
    /// Where it comes from.
    pub source: VideoSource,
    /// The source API [`Channel::id`] belongs to.
    pub api_source: ApiSource,
    /// Its ids in every source that has it.
    pub sources: ApiSources,
    /// How many videos it has published, when the source says.
    #[serde(default)]
    pub video_count: Option<u64>,
}

impl Channel {
    /// A reference to this channel, with its avatar.
    #[must_use]
    pub fn channel_ref(&self) -> ChannelRef {
        ChannelRef::new(self.id.clone(), self.title.clone())
            .with_thumbnails(self.thumbnails.clone())
    }

    /// The avatar to show (see [`best_thumbnail`]).
    #[must_use]
    pub fn thumbnail(&self) -> Option<&Thumbnail> {
        best_thumbnail(&self.thumbnails)
    }
}

/// A playlist of videos.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoPlaylist {
    /// The playlist's id in [`VideoPlaylist::api_source`].
    pub id: Id,
    /// Its title.
    pub title: String,
    /// Its description.
    pub description: Option<String>,
    /// The channel that owns it, when it has one.
    pub owner: Option<ChannelRef>,
    /// How many videos it has, when the source says.
    pub item_count: Option<u32>,
    /// Its thumbnail in the sizes the source offers.
    pub thumbnails: Vec<Thumbnail>,
    /// Where it comes from.
    pub source: VideoSource,
    /// The source API [`VideoPlaylist::id`] belongs to.
    pub api_source: ApiSource,
    /// Its ids in every source that has it.
    pub sources: ApiSources,
}

impl VideoPlaylist {
    /// The thumbnail to show (see [`best_thumbnail`]).
    #[must_use]
    pub fn thumbnail(&self) -> Option<&Thumbnail> {
        best_thumbnail(&self.thumbnails)
    }
}

/// What a video's page shows: the video in full (with its chapters), how
/// many subscribers its channel has, and the videos related to it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoPage {
    /// The video.
    pub video: Video,
    /// How many subscribers its channel has, when the source says.
    pub channel_subscriber_count: Option<u64>,
    /// Videos related to it, as the source suggests them; empty when the
    /// source suggests none.
    pub related: Vec<Video>,
}

impl VideoPage {
    /// The page of `video` alone: its chapters are the ones it has, else the
    /// ones its description lists ([`chapters_from_description`]).
    #[must_use]
    pub fn of(mut video: Video) -> Self {
        if video.chapters.is_empty() {
            video.chapters = video
                .description
                .as_deref()
                .map(chapters_from_description)
                .unwrap_or_default();
        }
        Self {
            video,
            channel_subscriber_count: None,
            related: vec![],
        }
    }
}

/// A video, or just its id.
#[derive(Debug, Clone, PartialEq)]
pub enum VideoOrId {
    /// The whole video.
    Video(Box<Video>),
    /// Only its id.
    Id(Id),
}

impl VideoOrId {
    /// The video's id.
    #[must_use]
    pub fn id(&self) -> &Id {
        match self {
            Self::Video(video) => &video.id,
            Self::Id(id) => id,
        }
    }

    /// The video, if this is one.
    #[must_use]
    pub fn video(&self) -> Option<&Video> {
        match self {
            Self::Video(video) => Some(video),
            Self::Id(_) => None,
        }
    }

    /// The video, if this is one.
    #[must_use]
    pub fn into_video(self) -> Option<Video> {
        match self {
            Self::Video(video) => Some(*video),
            Self::Id(_) => None,
        }
    }
}

impl From<Id> for VideoOrId {
    fn from(value: Id) -> Self {
        Self::Id(value)
    }
}

impl From<&Id> for VideoOrId {
    fn from(value: &Id) -> Self {
        Self::Id(value.clone())
    }
}

impl From<Video> for VideoOrId {
    fn from(value: Video) -> Self {
        Self::Video(Box::new(value))
    }
}

impl From<&Video> for VideoOrId {
    fn from(value: &Video) -> Self {
        Self::Video(Box::new(value.clone()))
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
    use pretty_assertions::assert_eq;

    use super::*;

    fn youtube() -> ApiSource {
        ApiSource::register("VideoModelsYouTube", "YouTube")
    }

    #[test_log::test]
    fn video_source_round_trips_as_a_track_source_string() {
        let source = youtube();
        for (value, text) in [
            (VideoSource::Local, "LOCAL"),
            (VideoSource::Api(source), "API:VideoModelsYouTube"),
        ] {
            assert_eq!(value.to_string(), text);
            assert_eq!(text.parse::<VideoSource>().unwrap(), value);
            assert_eq!(VideoSource::try_from(text).unwrap(), value);
            let json = serde_json::to_string(&value).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            assert_eq!(serde_json::from_str::<VideoSource>(&json).unwrap(), value);
            assert_eq!(
                ToValueType::<VideoSource>::to_value_type(&serde_json::json!(text)).unwrap(),
                value
            );
        }
    }

    #[test_log::test]
    fn invalid_video_sources_are_errors_that_name_the_value() {
        for text in ["API:NeverRegisteredVideo", "local", "API", "YT:abc", ""] {
            let error = text.parse::<VideoSource>().unwrap_err();
            assert_eq!(error, ParseVideoSourceError(text.into()), "{text}");
            assert!(
                serde_json::from_str::<VideoSource>(&format!("\"{text}\""))
                    .unwrap_err()
                    .to_string()
                    .contains(&format!("'{text}'")),
                "{text}"
            );
        }
        assert!(serde_json::from_str::<VideoSource>("1").is_err());
        assert_eq!(
            ToValueType::<VideoSource>::to_value_type(&serde_json::json!(1)),
            Err(ParseError::ConvertType("VideoSource".into()))
        );
        assert!(ToValueType::<VideoSource>::to_value_type(&serde_json::json!("API:Nope")).is_err());
    }

    #[test_log::test]
    fn video_sources_map_to_api_sources() {
        let source = youtube();
        assert_eq!(
            VideoSource::from(source.clone()),
            VideoSource::Api(source.clone())
        );
        assert_eq!(VideoSource::from(&ApiSource::library()), VideoSource::Local);
        assert_eq!(ApiSource::from(VideoSource::Local), ApiSource::library());
        assert_eq!(ApiSource::from(VideoSource::Api(source.clone())), source);
        assert!(VideoSource::Local.is_local());
        assert!(!VideoSource::Api(source).is_local());
    }

    #[test_log::test]
    fn the_best_thumbnail_is_the_largest() {
        let small = Thumbnail::new("small").with_size(120, 90);
        let large = Thumbnail::new("large").with_size(1280, 720);
        let unknown = Thumbnail::new("unknown");
        assert_eq!(
            best_thumbnail(&[small.clone(), large.clone(), unknown.clone()]),
            Some(&large)
        );
        assert_eq!(
            best_thumbnail(&[unknown.clone(), small.clone()]),
            Some(&small)
        );
        // Without sizes, the first is as good as any.
        assert_eq!(
            best_thumbnail(&[unknown.clone(), Thumbnail::new("other")]),
            Some(&unknown)
        );
        // Equal sizes keep the source's order.
        let same = Thumbnail::new("same").with_size(1280, 720);
        assert_eq!(best_thumbnail(&[large.clone(), same]), Some(&large));
        assert_eq!(best_thumbnail(&[]), None);
        assert_eq!(unknown.area(), 0);
        assert_eq!(large.area(), 921_600);
    }

    fn urls<'a>(thumbnails: &[&'a Thumbnail]) -> Vec<&'a str> {
        thumbnails
            .iter()
            .map(|thumbnail| thumbnail.url.as_str())
            .collect()
    }

    #[test_log::test]
    fn the_smallest_thumbnail_covering_the_box_comes_first() {
        let thumbnails = [
            Thumbnail::new("unknown"),
            Thumbnail::new("small").with_size(120, 90),
            Thumbnail::new("wide").with_size(1280, 720),
            Thumbnail::new("medium").with_size(320, 180),
            Thumbnail::new("large").with_size(640, 360),
        ];
        // 160x160 needs 160 rows: the medium one (320x180) is the smallest
        // that covers it; the rest follow largest first.
        assert_eq!(
            urls(&thumbnails_for_size(&thumbnails, 160, 160)),
            ["medium", "wide", "large", "small", "unknown"]
        );
        // Exactly the box's size covers it.
        assert_eq!(
            urls(&thumbnails_for_size(&thumbnails, 640, 360))[0],
            "large"
        );
        // A tall box needs a thumbnail tall enough, not just wide enough.
        assert_eq!(urls(&thumbnails_for_size(&thumbnails, 300, 400))[0], "wide");
    }

    #[test_log::test]
    fn without_a_covering_thumbnail_the_largest_comes_first() {
        let thumbnails = [
            Thumbnail::new("small").with_size(120, 90),
            Thumbnail::new("large").with_size(640, 360),
            Thumbnail::new("unknown"),
        ];
        assert_eq!(
            urls(&thumbnails_for_size(&thumbnails, 2000, 2000)),
            ["large", "small", "unknown"]
        );
        // Of unknown sizes only, the source's order stays.
        let unknown = [Thumbnail::new("a"), Thumbnail::new("b")];
        assert_eq!(urls(&thumbnails_for_size(&unknown, 10, 10)), ["a", "b"]);
        assert_eq!(thumbnails_for_size(&[], 10, 10), Vec::<&Thumbnail>::new());
    }

    #[test_log::test]
    fn equal_covering_sizes_keep_the_sources_order() {
        let thumbnails = [
            Thumbnail::new("first").with_size(320, 180),
            Thumbnail::new("second").with_size(320, 180),
        ];
        assert_eq!(
            urls(&thumbnails_for_size(&thumbnails, 100, 100)),
            ["first", "second"]
        );
    }

    #[test_log::test]
    fn video_artwork_kinds_name_their_files_paths() {
        assert_eq!(
            VideoArtworkKind::ALL.map(VideoArtworkKind::path_segment),
            ["videos", "channels", "video-playlists", "channel-banners"]
        );
        assert_eq!(
            VideoArtworkKind::VideoPlaylist.to_string(),
            "video-playlists"
        );
        assert_eq!(
            serde_json::to_string(&VideoArtworkKind::VideoPlaylist).unwrap(),
            "\"VIDEO_PLAYLIST\""
        );
    }

    fn video() -> Video {
        let source = youtube();
        Video {
            id: Id::String("dQw4w9WgXcQ".into()),
            title: "A Video".into(),
            duration: 212.0,
            channel: Some(
                ChannelRef::new("UCuAXFkgsw1L7xaCfnd5JJOw", "A Channel")
                    .with_thumbnails(vec![Thumbnail::new("avatar").with_size(68, 68)]),
            ),
            published_at: Some(
                moosicbox_date_utils::chrono::parse_date_time("2009-10-25T06:57:33Z").unwrap(),
            ),
            description: Some("About it".into()),
            thumbnails: vec![
                Thumbnail::new("https://i.ytimg.com/vi/x/default.jpg").with_size(120, 90),
                Thumbnail::new("https://i.ytimg.com/vi/x/maxresdefault.jpg").with_size(1280, 720),
            ],
            view_count: Some(1_500_000_000),
            is_live: false,
            source: VideoSource::Api(source.clone()),
            api_source: source.clone(),
            sources: ApiSources::default().with_source(source, Id::String("dQw4w9WgXcQ".into())),
            published_text: Some("16 years ago".into()),
            like_count: Some(18_000_000),
            is_upcoming: false,
            is_short: false,
            members_only: false,
            keywords: vec!["music".into()],
            category: Some("Music".into()),
            chapters: vec![Chapter::new("Intro", 0.0), Chapter::new("Chorus", 43.0)],
        }
    }

    #[test_log::test]
    fn a_video_serializes_camel_case_and_round_trips() {
        let video = video();
        let json = serde_json::to_value(&video).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "id": "dQw4w9WgXcQ",
                "title": "A Video",
                "duration": 212.0,
                "channel": {
                    "id": "UCuAXFkgsw1L7xaCfnd5JJOw",
                    "name": "A Channel",
                    "thumbnails": [{"url": "avatar", "width": 68, "height": 68}],
                },
                "publishedAt": "2009-10-25T06:57:33",
                "description": "About it",
                "thumbnails": [
                    {"url": "https://i.ytimg.com/vi/x/default.jpg", "width": 120, "height": 90},
                    {"url": "https://i.ytimg.com/vi/x/maxresdefault.jpg", "width": 1280, "height": 720},
                ],
                "viewCount": 1_500_000_000_u64,
                "isLive": false,
                "source": "API:VideoModelsYouTube",
                "apiSource": "VideoModelsYouTube",
                "sources": [{"source": "VideoModelsYouTube", "id": "dQw4w9WgXcQ"}],
                "publishedText": "16 years ago",
                "likeCount": 18_000_000_u64,
                "isUpcoming": false,
                "isShort": false,
                "membersOnly": false,
                "keywords": ["music"],
                "category": "Music",
                "chapters": [
                    {"title": "Intro", "start": 0.0, "thumbnails": []},
                    {"title": "Chorus", "start": 43.0, "thumbnails": []},
                ],
            })
        );
        assert_eq!(serde_json::from_value::<Video>(json).unwrap(), video);
        assert_eq!(
            video.channel.as_ref().unwrap().thumbnail().unwrap().url,
            "avatar"
        );
        assert_eq!(video.thumbnail().unwrap().width, Some(1280));
        assert_eq!(video.channel_name(), Some("A Channel"));
        assert_eq!(Video::default().channel_name(), None);
        assert_eq!(Video::default().thumbnail(), None);
    }

    #[test_log::test]
    fn channels_and_playlists_round_trip() {
        let source = youtube();
        let channel = Channel {
            id: Id::String("UC1".into()),
            title: "A Channel".into(),
            handle: Some("@achannel".into()),
            description: None,
            thumbnails: vec![Thumbnail::new("avatar").with_size(88, 88)],
            banner: Some(Thumbnail::new("banner").with_size(2560, 424)),
            subscriber_count: Some(42),
            source: VideoSource::Api(source.clone()),
            api_source: source.clone(),
            sources: ApiSources::default(),
            video_count: Some(145),
        };
        let json = serde_json::to_string(&channel).unwrap();
        assert!(json.contains("\"videoCount\":145"), "{json}");
        assert_eq!(serde_json::from_str::<Channel>(&json).unwrap(), channel);
        assert_eq!(
            channel.channel_ref(),
            ChannelRef::new("UC1", "A Channel")
                .with_thumbnails(vec![Thumbnail::new("avatar").with_size(88, 88)])
        );
        assert_eq!(channel.thumbnail().unwrap().url, "avatar");

        let playlist = VideoPlaylist {
            id: Id::String("PL1".into()),
            title: "A Playlist".into(),
            description: Some("Videos".into()),
            owner: Some(channel.channel_ref()),
            item_count: Some(3),
            thumbnails: vec![],
            source: VideoSource::Api(source.clone()),
            api_source: source,
            sources: ApiSources::default(),
        };
        let json = serde_json::to_string(&playlist).unwrap();
        assert!(json.contains("\"itemCount\":3"), "{json}");
        assert_eq!(
            serde_json::from_str::<VideoPlaylist>(&json).unwrap(),
            playlist
        );
        assert_eq!(playlist.thumbnail(), None);
    }

    #[test_log::test]
    fn video_or_id_gives_the_id_either_way() {
        let video = video();
        let id = Id::String("abc".into());
        assert_eq!(VideoOrId::from(&id).id(), &id);
        assert_eq!(VideoOrId::from(id.clone()).video(), None);
        assert_eq!(VideoOrId::from(id).into_video(), None);
        assert_eq!(VideoOrId::from(&video).id(), &video.id);
        assert_eq!(VideoOrId::from(&video).video(), Some(&video));
        assert_eq!(VideoOrId::from(video.clone()).into_video(), Some(video));
    }

    #[test_log::test]
    fn older_wire_forms_without_the_newer_fields_still_read() {
        let video = serde_json::from_value::<Video>(serde_json::json!({
            "id": "abc",
            "title": "Old",
            "duration": 1.0,
            "channel": {"id": "UC1", "name": "A Channel"},
            "publishedAt": null,
            "description": null,
            "thumbnails": [],
            "viewCount": null,
            "isLive": false,
            "source": "LOCAL",
            "apiSource": "Library",
            "sources": [],
        }))
        .unwrap();
        assert_eq!(video.channel, Some(ChannelRef::new("UC1", "A Channel")));
        assert_eq!(video.chapters, vec![]);
        assert_eq!(video.published_text, None);
        assert!(!video.is_short && !video.is_upcoming && !video.members_only);
    }

    fn starts(chapters: &[Chapter]) -> Vec<(&str, f64)> {
        chapters
            .iter()
            .map(|chapter| (chapter.title.as_str(), chapter.start))
            .collect()
    }

    #[test_log::test]
    fn descriptions_list_chapters_one_per_line() {
        let description = "Join us!\n\n--\n\n00:00 Intro\n00:11 User Interface\n\
                           2:21 - Modeling\n(1:03:15) Geometry Nodes\nRigging | 1:05:04\n\n\
                           Follow us: https://example.com/a:b 12:00pm";
        assert_eq!(
            starts(&chapters_from_description(description)),
            [
                ("Intro", 0.0),
                ("User Interface", 11.0),
                ("Modeling", 141.0),
                ("Geometry Nodes", 3795.0),
                ("Rigging", 3904.0),
            ]
        );
    }

    #[test_log::test]
    fn descriptions_that_merely_mention_times_have_no_chapters() {
        // Too few
        assert_eq!(chapters_from_description("0:00 Intro\n1:00 End"), vec![]);
        // Not from the start
        assert_eq!(chapters_from_description("0:05 A\n1:00 B\n2:00 C"), vec![]);
        // Out of order
        assert_eq!(chapters_from_description("0:00 A\n2:00 B\n1:00 C"), vec![]);
        // A time without a title isn't a chapter
        assert_eq!(chapters_from_description("0:00\n1:00 B\n2:00 C"), vec![]);
        // Not clock times
        assert_eq!(
            chapters_from_description("0:00 A\n1:0 B\n123:00 C\n2:00 D"),
            vec![]
        );
        assert_eq!(chapters_from_description(""), vec![]);
    }

    #[test_log::test]
    fn the_chapter_at_a_position_is_the_last_one_started() {
        let video = Video {
            chapters: vec![
                Chapter::new("Intro", 0.0),
                Chapter::new("Middle", 30.0),
                Chapter::new("End", 90.0),
            ],
            ..Video::default()
        };
        assert_eq!(video.chapter_at(0.0).unwrap().title, "Intro");
        assert_eq!(video.chapter_at(29.9).unwrap().title, "Intro");
        assert_eq!(video.chapter_at(30.0).unwrap().title, "Middle");
        assert_eq!(video.chapter_at(500.0).unwrap().title, "End");
        assert_eq!(chapter_at(&video.chapters[1..], 10.0), None);
        assert_eq!(Video::default().chapter_at(10.0), None);

        // A video on the wire knows its chapter the same way
        let api = api::ApiVideo::from(video);
        assert_eq!(api.chapter_at(45.0).unwrap().title, "Middle");
        assert_eq!(api::ApiVideo::default().chapter_at(45.0), None);
    }

    #[test_log::test]
    fn clock_times_are_minutes_or_hours_and_two_digit_parts() {
        assert_eq!(clock_seconds("0:00"), Some(0));
        assert_eq!(clock_seconds("7:45"), Some(465));
        assert_eq!(clock_seconds("01:23:31"), Some(5011));
        for not_a_time in [
            "7",
            "7:5",
            "123:45",
            "1:2:3",
            "a:bc",
            "1:23:45:67",
            "",
            ":",
            "9:99",
            "1:60:00",
        ] {
            assert_eq!(clock_seconds(not_a_time), None, "{not_a_time}");
        }
    }

    #[test_log::test]
    fn a_video_page_of_a_video_alone_reads_its_descriptions_chapters() {
        let page = VideoPage::of(Video {
            description: Some("0:00 A\n0:10 B\n0:20 C".into()),
            ..Video::default()
        });
        assert_eq!(
            starts(&page.video.chapters),
            [("A", 0.0), ("B", 10.0), ("C", 20.0)]
        );
        assert_eq!(page.related, vec![]);
        assert_eq!(page.channel_subscriber_count, None);

        // Chapters the video has win over its description's.
        let page = VideoPage::of(Video {
            description: Some("0:00 A\n0:10 B\n0:20 C".into()),
            chapters: vec![Chapter::new("Own", 0.0)],
            ..Video::default()
        });
        assert_eq!(starts(&page.video.chapters), [("Own", 0.0)]);
        assert_eq!(VideoPage::of(Video::default()).video.chapters, vec![]);
    }
}
