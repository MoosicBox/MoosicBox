//! The media layer above music tracks: everything `MoosicBox` can play.
//!
//! Catalogs stay domain-specific (`Track`, `Album`, `Artist` for music; `Video`,
//! `Channel`, `VideoPlaylist` for video). Everything that *plays* (queues, sessions,
//! playlists, history, the player, file serving, downloads) takes a [`MediaItem`]: a
//! `Track` or a `Video`, with [`Playable`] giving every path the little it needs (title,
//! subtitle, artwork, duration) whatever the kind.
//!
//! # Main Types
//!
//! * [`MediaItem`] / [`ApiMediaItem`] - a playable item, and its wire form tagged with
//!   `"type": "TRACK"` or `"type": "VIDEO"`
//! * [`MediaKind`], [`MediaRef`], [`MediaOrigin`] - what an item is and where to resolve it
//! * [`Playable`] - what every playback path reads from an item
//! * [`stream::StreamFormat`] - a container with its audio and video streams
//! * [`quality::MediaQualityRequest`] - the quality to resolve a source at
//!
//! # Features
//!
//! * `db` - Conversions from `switchy_database` values
//! * `openapi` - `utoipa` schemas
//! * `aac`, `flac`, `mp3`, `opus` - map those `AudioFormat`s to and from stream formats

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::str::FromStr;

use moosicbox_json_utils::{ParseError, ToValueType};
use moosicbox_music_models::{
    ApiSource, FromStringApiSourceError, Track, TrackApiSource, api::ApiTrack, id::Id,
};
use moosicbox_video_models::{
    Video, VideoArtworkKind, VideoSource,
    api::{ApiChannel, ApiVideo, ApiVideoPlaylist},
};
use serde::{Deserialize, Serialize};
use strum_macros::{AsRefStr, EnumString};

pub use quality::{AudioQualityTier, MediaQualityRequest, VideoPreference};
pub use stream::{
    AudioCodec, AudioStreamInfo, ContainerFormat, StreamFormat, VideoCodec, VideoStreamInfo,
};

/// What quality to resolve a source at.
pub mod quality;

/// Container-aware stream descriptions.
pub mod stream;

/// Conversions from `switchy_database` values.
#[cfg(feature = "db")]
pub mod db;

/// The kinds of playable media.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    EnumString,
    AsRefStr,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum MediaKind {
    /// A music track.
    #[default]
    Track,
    /// A video.
    Video,
}

impl MediaKind {
    /// Every kind.
    pub const ALL: [Self; 2] = [Self::Track, Self::Video];
}

impl std::fmt::Display for MediaKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Where an item's id belongs: the library, or a source API.
///
/// Serialized as `"LOCAL"` or `"API:<source id>"`, like `TrackApiSource`, which it
/// replaces in playable paths (`Track` keeps its `TrackApiSource`).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MediaOrigin {
    /// The library.
    #[default]
    Local,
    /// A source API.
    Api(ApiSource),
}

impl MediaOrigin {
    /// The source API to resolve the item with: the library for [`MediaOrigin::Local`].
    #[must_use]
    pub fn api_source(&self) -> ApiSource {
        match self {
            Self::Local => ApiSource::library(),
            Self::Api(source) => source.clone(),
        }
    }

    /// Whether the item is the library's.
    #[must_use]
    pub const fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }
}

/// A string that isn't `LOCAL` or `API:<registered source>`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Invalid media origin: '{0}'")]
pub struct ParseMediaOriginError(pub String);

impl FromStr for MediaOrigin {
    type Err = ParseMediaOriginError;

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
                    |_: FromStringApiSourceError| ParseMediaOriginError(value.into()),
                )?))
            }
            None if value == "LOCAL" => Ok(Self::Local),
            _ => Err(ParseMediaOriginError(value.into())),
        }
    }
}

impl std::fmt::Display for MediaOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local => f.write_str("LOCAL"),
            Self::Api(source) => write!(f, "API:{source}"),
        }
    }
}

impl Serialize for MediaOrigin {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for MediaOrigin {
    /// Deserializes `"LOCAL"` or `"API:<source id>"`.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a valid origin (see [`MediaOrigin::from_str`])
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl ToValueType<MediaOrigin> for &serde_json::Value {
    /// Reads an origin from a JSON string.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a valid origin
    fn to_value_type(self) -> Result<MediaOrigin, ParseError> {
        self.as_str()
            .ok_or_else(|| ParseError::ConvertType("MediaOrigin".into()))?
            .parse()
            .map_err(|e: ParseMediaOriginError| ParseError::ConvertType(e.to_string()))
    }
}

#[cfg(feature = "openapi")]
impl utoipa::PartialSchema for MediaOrigin {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        <String as utoipa::PartialSchema>::schema()
    }
}

#[cfg(feature = "openapi")]
impl utoipa::ToSchema for MediaOrigin {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("MediaOrigin")
    }
}

impl From<ApiSource> for MediaOrigin {
    /// The library's items are [`MediaOrigin::Local`]; any other source's are its own.
    fn from(value: ApiSource) -> Self {
        if value.is_library() {
            Self::Local
        } else {
            Self::Api(value)
        }
    }
}

impl From<&ApiSource> for MediaOrigin {
    fn from(value: &ApiSource) -> Self {
        value.clone().into()
    }
}

impl From<MediaOrigin> for ApiSource {
    fn from(value: MediaOrigin) -> Self {
        value.api_source()
    }
}

impl From<TrackApiSource> for MediaOrigin {
    fn from(value: TrackApiSource) -> Self {
        match value {
            TrackApiSource::Local => Self::Local,
            TrackApiSource::Api(source) => Self::Api(source),
        }
    }
}

impl From<MediaOrigin> for TrackApiSource {
    fn from(value: MediaOrigin) -> Self {
        match value {
            MediaOrigin::Local => Self::Local,
            MediaOrigin::Api(source) => Self::Api(source),
        }
    }
}

impl From<VideoSource> for MediaOrigin {
    fn from(value: VideoSource) -> Self {
        match value {
            VideoSource::Local => Self::Local,
            VideoSource::Api(source) => Self::Api(source),
        }
    }
}

impl From<MediaOrigin> for VideoSource {
    fn from(value: MediaOrigin) -> Self {
        match value {
            MediaOrigin::Local => Self::Local,
            MediaOrigin::Api(source) => Self::Api(source),
        }
    }
}

/// Which item: its kind, its id, and the origin that id belongs to. Enough to resolve the
/// item's metadata or stream from the right source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MediaRef {
    /// What the item is.
    pub kind: MediaKind,
    /// Its id in [`MediaRef::origin`].
    pub id: Id,
    /// Where the id belongs.
    pub origin: MediaOrigin,
}

impl MediaRef {
    /// A reference to the `kind` item `id` of `origin`.
    #[must_use]
    pub fn new(kind: MediaKind, id: impl Into<Id>, origin: impl Into<MediaOrigin>) -> Self {
        Self {
            kind,
            id: id.into(),
            origin: origin.into(),
        }
    }

    /// A reference to track `id` of `origin`.
    #[must_use]
    pub fn track(id: impl Into<Id>, origin: impl Into<MediaOrigin>) -> Self {
        Self::new(MediaKind::Track, id, origin)
    }

    /// A reference to video `id` of `origin`.
    #[must_use]
    pub fn video(id: impl Into<Id>, origin: impl Into<MediaOrigin>) -> Self {
        Self::new(MediaKind::Video, id, origin)
    }

    /// The source API to resolve the item with.
    #[must_use]
    pub fn api_source(&self) -> ApiSource {
        self.origin.api_source()
    }
}

impl std::fmt::Display for MediaRef {
    /// `<kind>:<origin>:<id>`, such as `TRACK:LOCAL:17` or `VIDEO:API:YouTube:abc`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}:{}", self.kind, self.origin, self.id)
    }
}

/// An item's artwork, named by what it belongs to. The server serves every
/// kind (see [`ArtworkRef::server_path`]), so clients never fetch an image
/// from where a source keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ArtworkRef {
    /// The cover of an album (`/files/albums/{id}/...`).
    #[serde(rename_all = "camelCase")]
    AlbumCover {
        /// The album's id in `api_source`.
        album_id: Id,
        /// The source the album id belongs to.
        api_source: ApiSource,
    },
    /// A video's thumbnail, a channel's avatar or banner, or a video
    /// playlist's thumbnail (`/files/videos/{id}/...`,
    /// `/files/channels/{id}/...`, `/files/channel-banners/{id}/...`, or
    /// `/files/video-playlists/{id}/...`).
    #[serde(rename_all = "camelCase")]
    Video {
        /// What the artwork belongs to.
        kind: VideoArtworkKind,
        /// Its id in `api_source`.
        id: Id,
        /// The source the id belongs to.
        api_source: ApiSource,
    },
    /// The avatar of the account `api_source` is signed in as
    /// (`/files/account/...`).
    #[serde(rename_all = "camelCase")]
    Account {
        /// The source signed in to.
        api_source: ApiSource,
    },
}

impl ArtworkRef {
    /// The thumbnail of the video `id` from `api_source`.
    #[must_use]
    pub fn video(id: impl Into<Id>, api_source: impl Into<ApiSource>) -> Self {
        Self::Video {
            kind: VideoArtworkKind::Video,
            id: id.into(),
            api_source: api_source.into(),
        }
    }

    /// The avatar of the channel `id` from `api_source`.
    #[must_use]
    pub fn channel(id: impl Into<Id>, api_source: impl Into<ApiSource>) -> Self {
        Self::Video {
            kind: VideoArtworkKind::Channel,
            id: id.into(),
            api_source: api_source.into(),
        }
    }

    /// The thumbnail of the video playlist `id` from `api_source`.
    #[must_use]
    pub fn video_playlist(id: impl Into<Id>, api_source: impl Into<ApiSource>) -> Self {
        Self::Video {
            kind: VideoArtworkKind::VideoPlaylist,
            id: id.into(),
            api_source: api_source.into(),
        }
    }

    /// The banner of the channel `id` from `api_source`.
    #[must_use]
    pub fn channel_banner(id: impl Into<Id>, api_source: impl Into<ApiSource>) -> Self {
        Self::Video {
            kind: VideoArtworkKind::ChannelBanner,
            id: id.into(),
            api_source: api_source.into(),
        }
    }

    /// `channel`'s banner, if it has one.
    #[must_use]
    pub fn of_channel_banner(channel: &ApiChannel) -> Option<Self> {
        channel
            .banner
            .as_ref()
            .map(|_| Self::channel_banner(channel.channel_id.clone(), channel.api_source.clone()))
    }

    /// `channel`'s avatar, if it has one.
    #[must_use]
    pub fn of_channel(channel: &ApiChannel) -> Option<Self> {
        (!channel.thumbnails.is_empty())
            .then(|| Self::channel(channel.channel_id.clone(), channel.api_source.clone()))
    }

    /// `playlist`'s thumbnail, if it has one.
    #[must_use]
    pub fn of_video_playlist(playlist: &ApiVideoPlaylist) -> Option<Self> {
        (!playlist.thumbnails.is_empty()).then(|| {
            Self::video_playlist(playlist.playlist_id.clone(), playlist.api_source.clone())
        })
    }

    /// Where the server serves this artwork at `width` x `height` pixels:
    /// its path from the server's root, with the `source` query, like
    /// `/files/videos/abc/160x160?source=Youtube`. A client adds its own
    /// query (its profile) after it with `&`.
    #[must_use]
    pub fn server_path(&self, width: u16, height: u16) -> String {
        let (segment, id, api_source) = match self {
            Self::AlbumCover {
                album_id,
                api_source,
            } => ("albums", Some(album_id), api_source),
            Self::Video {
                kind,
                id,
                api_source,
            } => (kind.path_segment(), Some(id), api_source),
            Self::Account { api_source } => ("account", None, api_source),
        };
        let id = id.map_or_else(String::new, |id| {
            format!("{}/", encode_path_segment(&id.to_string()))
        });
        format!(
            "/files/{segment}/{id}{width}x{height}?source={}",
            encode_path_segment(api_source.as_ref()),
        )
    }
}

/// `value` with every byte but URL-safe ones (letters, digits, `-`, `.`,
/// `_`, and `~`) percent-encoded, so it is one path segment or query value.
fn encode_path_segment(value: &str) -> String {
    use std::fmt::Write as _;

    value
        .bytes()
        .fold(String::with_capacity(value.len()), |mut encoded, byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                encoded.push(char::from(byte));
            } else {
                let _ = write!(encoded, "%{byte:02X}");
            }
            encoded
        })
}

/// What every playback path reads from an item, whatever its kind.
pub trait Playable {
    /// Which item this is.
    fn media_ref(&self) -> MediaRef;

    /// Its title.
    fn title(&self) -> &str;

    /// Its length in seconds.
    fn duration(&self) -> f64;

    /// The line under the title: the artist for a track, the channel for a video.
    fn subtitle(&self) -> Option<&str>;

    /// Its artwork: the album cover for a track, the thumbnail for a video.
    fn artwork(&self) -> Option<ArtworkRef>;

    /// Its stream's format, when the catalog knows it. A track describes its file; a video
    /// says nothing, since sources offer it in many formats.
    fn stream_format(&self) -> Option<StreamFormat>;
}

fn non_empty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

/// A track's stream format from its audio properties.
fn track_stream_format(
    format: Option<moosicbox_music_models::AudioFormat>,
    sample_rate: Option<u32>,
    channels: Option<u8>,
    bit_depth: Option<u8>,
    bitrate: Option<u32>,
) -> Option<StreamFormat> {
    let format = StreamFormat::from_audio_format(format?)?;
    Some(format.with_audio(AudioStreamInfo {
        codec: format.audio_codec().unwrap_or_default(),
        sample_rate,
        channels,
        bit_depth,
        bitrate,
    }))
}

impl Playable for Track {
    fn media_ref(&self) -> MediaRef {
        MediaRef::track(self.id.clone(), &self.api_source)
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn duration(&self) -> f64 {
        self.duration
    }

    fn subtitle(&self) -> Option<&str> {
        non_empty(&self.artist)
    }

    fn artwork(&self) -> Option<ArtworkRef> {
        self.artwork.as_ref().map(|_| ArtworkRef::AlbumCover {
            album_id: self.album_id.clone(),
            api_source: self.api_source.clone(),
        })
    }

    fn stream_format(&self) -> Option<StreamFormat> {
        track_stream_format(
            self.format,
            self.sample_rate,
            self.channels,
            self.bit_depth,
            self.audio_bitrate,
        )
    }
}

impl Playable for ApiTrack {
    fn media_ref(&self) -> MediaRef {
        MediaRef::track(self.track_id.clone(), &self.api_source)
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn duration(&self) -> f64 {
        self.duration
    }

    fn subtitle(&self) -> Option<&str> {
        non_empty(&self.artist)
    }

    fn artwork(&self) -> Option<ArtworkRef> {
        self.contains_cover.then(|| ArtworkRef::AlbumCover {
            album_id: self.album_id.clone(),
            api_source: self.api_source.clone(),
        })
    }

    fn stream_format(&self) -> Option<StreamFormat> {
        track_stream_format(
            self.format,
            self.sample_rate,
            self.channels,
            self.bit_depth,
            self.audio_bitrate,
        )
    }
}

impl Playable for Video {
    fn media_ref(&self) -> MediaRef {
        MediaRef::video(self.id.clone(), &self.api_source)
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn duration(&self) -> f64 {
        self.duration
    }

    fn subtitle(&self) -> Option<&str> {
        self.channel_name().and_then(non_empty)
    }

    fn artwork(&self) -> Option<ArtworkRef> {
        self.thumbnail()
            .map(|_| ArtworkRef::video(self.id.clone(), self.api_source.clone()))
    }

    fn stream_format(&self) -> Option<StreamFormat> {
        None
    }
}

impl Playable for ApiVideo {
    fn media_ref(&self) -> MediaRef {
        MediaRef::video(self.video_id.clone(), &self.api_source)
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn duration(&self) -> f64 {
        self.duration
    }

    fn subtitle(&self) -> Option<&str> {
        self.channel_name().and_then(non_empty)
    }

    fn artwork(&self) -> Option<ArtworkRef> {
        self.thumbnail()
            .map(|_| ArtworkRef::video(self.video_id.clone(), self.api_source.clone()))
    }

    fn stream_format(&self) -> Option<StreamFormat> {
        None
    }
}

/// Something playable.
///
/// Only serializable: `Track`'s own `Deserialize` reads a different shape than it
/// writes, so stored and sent items are [`ApiMediaItem`]s.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MediaItem {
    /// A music track.
    Track(Track),
    /// A video.
    Video(Video),
}

impl MediaItem {
    /// What the item is.
    #[must_use]
    pub const fn kind(&self) -> MediaKind {
        match self {
            Self::Track(_) => MediaKind::Track,
            Self::Video(_) => MediaKind::Video,
        }
    }

    /// Its id.
    #[must_use]
    pub const fn id(&self) -> &Id {
        match self {
            Self::Track(track) => &track.id,
            Self::Video(video) => &video.id,
        }
    }

    /// The track, if this is one.
    #[must_use]
    pub const fn as_track(&self) -> Option<&Track> {
        match self {
            Self::Track(track) => Some(track),
            Self::Video(_) => None,
        }
    }

    /// The video, if this is one.
    #[must_use]
    pub const fn as_video(&self) -> Option<&Video> {
        match self {
            Self::Video(video) => Some(video),
            Self::Track(_) => None,
        }
    }

    fn playable(&self) -> &dyn Playable {
        match self {
            Self::Track(track) => track,
            Self::Video(video) => video,
        }
    }
}

impl Playable for MediaItem {
    fn media_ref(&self) -> MediaRef {
        self.playable().media_ref()
    }

    fn title(&self) -> &str {
        self.playable().title()
    }

    fn duration(&self) -> f64 {
        self.playable().duration()
    }

    fn subtitle(&self) -> Option<&str> {
        self.playable().subtitle()
    }

    fn artwork(&self) -> Option<ArtworkRef> {
        self.playable().artwork()
    }

    fn stream_format(&self) -> Option<StreamFormat> {
        self.playable().stream_format()
    }
}

impl From<Track> for MediaItem {
    fn from(value: Track) -> Self {
        Self::Track(value)
    }
}

impl From<Video> for MediaItem {
    fn from(value: Video) -> Self {
        Self::Video(value)
    }
}

impl From<ApiMediaItem> for MediaItem {
    fn from(value: ApiMediaItem) -> Self {
        match value {
            ApiMediaItem::Track(track) => Self::Track(track.into()),
            ApiMediaItem::Video(video) => Self::Video(video.into()),
        }
    }
}

/// Something playable, on the wire and in storage: `{"type": "TRACK", ...ApiTrack}` or
/// `{"type": "VIDEO", ...ApiVideo}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ApiMediaItem {
    /// A music track.
    Track(ApiTrack),
    /// A video.
    Video(ApiVideo),
}

impl ApiMediaItem {
    /// What the item is.
    #[must_use]
    pub const fn kind(&self) -> MediaKind {
        match self {
            Self::Track(_) => MediaKind::Track,
            Self::Video(_) => MediaKind::Video,
        }
    }

    /// Its id.
    #[must_use]
    pub const fn id(&self) -> &Id {
        match self {
            Self::Track(track) => &track.track_id,
            Self::Video(video) => &video.video_id,
        }
    }

    /// The source API its id belongs to.
    #[must_use]
    pub const fn api_source(&self) -> &ApiSource {
        match self {
            Self::Track(track) => &track.api_source,
            Self::Video(video) => &video.api_source,
        }
    }

    /// The track, if this is one.
    #[must_use]
    pub const fn as_track(&self) -> Option<&ApiTrack> {
        match self {
            Self::Track(track) => Some(track),
            Self::Video(_) => None,
        }
    }

    /// The video, if this is one.
    #[must_use]
    pub const fn as_video(&self) -> Option<&ApiVideo> {
        match self {
            Self::Video(video) => Some(video),
            Self::Track(_) => None,
        }
    }

    fn playable(&self) -> &dyn Playable {
        match self {
            Self::Track(track) => track,
            Self::Video(video) => video,
        }
    }
}

impl Playable for ApiMediaItem {
    fn media_ref(&self) -> MediaRef {
        self.playable().media_ref()
    }

    fn title(&self) -> &str {
        self.playable().title()
    }

    fn duration(&self) -> f64 {
        self.playable().duration()
    }

    fn subtitle(&self) -> Option<&str> {
        self.playable().subtitle()
    }

    fn artwork(&self) -> Option<ArtworkRef> {
        self.playable().artwork()
    }

    fn stream_format(&self) -> Option<StreamFormat> {
        self.playable().stream_format()
    }
}

impl From<ApiTrack> for ApiMediaItem {
    fn from(value: ApiTrack) -> Self {
        Self::Track(value)
    }
}

impl From<ApiVideo> for ApiMediaItem {
    fn from(value: ApiVideo) -> Self {
        Self::Video(value)
    }
}

impl From<MediaItem> for ApiMediaItem {
    fn from(value: MediaItem) -> Self {
        match value {
            MediaItem::Track(track) => Self::Track(track.into()),
            MediaItem::Video(video) => Self::Video(video.into()),
        }
    }
}

impl From<Track> for ApiMediaItem {
    fn from(value: Track) -> Self {
        Self::Track(value.into())
    }
}

impl From<Video> for ApiMediaItem {
    fn from(value: Video) -> Self {
        Self::Video(value.into())
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    #[cfg(feature = "flac")]
    use moosicbox_music_models::{ApiSources, AudioFormat};
    use moosicbox_video_models::{ChannelRef, Thumbnail};
    use pretty_assertions::assert_eq;

    use super::*;

    fn tidal() -> ApiSource {
        ApiSource::register("MediaModelsTidal", "Tidal")
    }

    fn youtube() -> ApiSource {
        ApiSource::register("MediaModelsYouTube", "YouTube")
    }

    #[cfg(feature = "flac")]
    fn track() -> Track {
        let tidal = tidal();
        Track {
            id: Id::Number(42),
            number: 2,
            title: "Song".into(),
            duration: 180.5,
            album: "Album".into(),
            album_id: Id::Number(7),
            artist: "Artist".into(),
            artist_id: Id::Number(3),
            artwork: Some("cover".into()),
            format: Some(AudioFormat::Flac),
            bit_depth: Some(24),
            audio_bitrate: Some(2_304_000),
            sample_rate: Some(96_000),
            channels: Some(2),
            track_source: TrackApiSource::Api(tidal.clone()),
            api_source: tidal.clone(),
            sources: ApiSources::default().with_source(tidal, Id::Number(42)),
            ..Track::default()
        }
    }

    fn video() -> Video {
        let youtube = youtube();
        Video {
            id: Id::String("abc".into()),
            title: "Clip".into(),
            duration: 61.0,
            channel: Some(ChannelRef::new("UC1", "Channel")),
            thumbnails: vec![
                Thumbnail::new("small").with_size(120, 90),
                Thumbnail::new("large").with_size(1280, 720),
            ],
            source: VideoSource::Api(youtube.clone()),
            api_source: youtube,
            ..Video::default()
        }
    }

    #[test_log::test]
    fn kinds_name_themselves() {
        for (kind, name) in [(MediaKind::Track, "TRACK"), (MediaKind::Video, "VIDEO")] {
            assert_eq!(kind.to_string(), name);
            assert_eq!(name.parse::<MediaKind>().unwrap(), kind);
            assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{name}\""));
            assert_eq!(
                serde_json::from_str::<MediaKind>(&format!("\"{name}\"")).unwrap(),
                kind
            );
        }
        assert_eq!(MediaKind::ALL, [MediaKind::Track, MediaKind::Video]);
        assert!("EPISODE".parse::<MediaKind>().is_err());
    }

    #[test_log::test]
    fn origins_read_and_write_like_track_sources() {
        let tidal = tidal();
        for (origin, text) in [
            (MediaOrigin::Local, "LOCAL"),
            (MediaOrigin::Api(tidal), "API:MediaModelsTidal"),
        ] {
            assert_eq!(origin.to_string(), text);
            assert_eq!(text.parse::<MediaOrigin>().unwrap(), origin);
            let json = serde_json::to_string(&origin).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            assert_eq!(serde_json::from_str::<MediaOrigin>(&json).unwrap(), origin);
            assert_eq!(
                ToValueType::<MediaOrigin>::to_value_type(&serde_json::json!(text)).unwrap(),
                origin
            );
            // The same strings as TrackApiSource's.
            let track_source = TrackApiSource::from(origin.clone());
            assert_eq!(track_source.to_string(), text);
            assert_eq!(MediaOrigin::from(track_source), origin);
            let video_source = VideoSource::from(origin.clone());
            assert_eq!(video_source.to_string(), text);
            assert_eq!(MediaOrigin::from(video_source), origin);
        }
        for invalid in ["API:NeverRegisteredMedia", "local", "API", "TIDAL", ""] {
            assert_eq!(
                invalid.parse::<MediaOrigin>(),
                Err(ParseMediaOriginError(invalid.into())),
                "{invalid}"
            );
        }
        assert!(serde_json::from_str::<MediaOrigin>("{}").is_err());
        assert_eq!(
            ToValueType::<MediaOrigin>::to_value_type(&serde_json::json!(null)),
            Err(ParseError::ConvertType("MediaOrigin".into()))
        );
    }

    #[test_log::test]
    fn the_library_is_the_local_origin() {
        let tidal = tidal();
        assert_eq!(MediaOrigin::from(ApiSource::library()), MediaOrigin::Local);
        assert_eq!(MediaOrigin::from(&tidal), MediaOrigin::Api(tidal.clone()));
        assert_eq!(ApiSource::from(MediaOrigin::Local), ApiSource::library());
        assert_eq!(ApiSource::from(MediaOrigin::Api(tidal.clone())), tidal);
        assert!(MediaOrigin::Local.is_local());
        assert!(!MediaOrigin::Api(tidal).is_local());
    }

    #[test_log::test]
    fn refs_name_kind_id_and_origin() {
        let tidal = tidal();
        let track = MediaRef::track(42_u64, &tidal);
        assert_eq!(
            track,
            MediaRef {
                kind: MediaKind::Track,
                id: Id::Number(42),
                origin: MediaOrigin::Api(tidal.clone()),
            }
        );
        assert_eq!(track.api_source(), tidal);
        assert_eq!(track.to_string(), "TRACK:API:MediaModelsTidal:42");
        let json = serde_json::to_value(&track).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"kind": "TRACK", "id": 42, "origin": "API:MediaModelsTidal"})
        );
        assert_eq!(serde_json::from_value::<MediaRef>(json).unwrap(), track);

        let video = MediaRef::video("abc", ApiSource::library());
        assert_eq!(video.origin, MediaOrigin::Local);
        assert_eq!(video.api_source(), ApiSource::library());
        assert_eq!(video.to_string(), "VIDEO:LOCAL:abc");
        // Refs order by kind, then id, then origin, so they key BTreeMaps.
        assert!(track < video);
        assert_eq!(
            MediaRef::new(
                MediaKind::Video,
                Id::String("abc".into()),
                MediaOrigin::Local
            ),
            video
        );
    }

    #[cfg(feature = "flac")]
    #[test_log::test]
    fn a_track_plays_with_its_artist_and_album_cover() {
        let track = track();
        let api = ApiTrack::from(track.clone());
        for playable in [&track as &dyn Playable, &api] {
            assert_eq!(playable.media_ref(), MediaRef::track(42_u64, tidal()));
            assert_eq!(playable.title(), "Song");
            assert_eq!(playable.duration(), 180.5);
            assert_eq!(playable.subtitle(), Some("Artist"));
            assert_eq!(
                playable.artwork(),
                Some(ArtworkRef::AlbumCover {
                    album_id: Id::Number(7),
                    api_source: tidal(),
                })
            );
            assert_eq!(
                playable.stream_format(),
                Some(
                    StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac).with_audio(
                        AudioStreamInfo {
                            codec: AudioCodec::Flac,
                            sample_rate: Some(96_000),
                            channels: Some(2),
                            bit_depth: Some(24),
                            bitrate: Some(2_304_000),
                        }
                    )
                )
            );
        }
    }

    #[cfg(feature = "flac")]
    #[test_log::test]
    fn a_track_without_artist_cover_or_format_says_so() {
        let track = Track {
            artwork: None,
            artist: String::new(),
            format: None,
            ..track()
        };
        let api = ApiTrack::from(track.clone());
        for playable in [&track as &dyn Playable, &api] {
            assert_eq!(playable.subtitle(), None);
            assert_eq!(playable.artwork(), None);
            assert_eq!(playable.stream_format(), None);
        }
        // The source format names no stream.
        let source = Track {
            format: Some(AudioFormat::Source),
            ..track
        };
        assert_eq!(source.stream_format(), None);
        // A library track is local.
        let library = Track {
            api_source: ApiSource::library(),
            ..Track::default()
        };
        assert_eq!(library.media_ref().origin, MediaOrigin::Local);
    }

    #[test_log::test]
    fn a_video_plays_with_its_channel_and_thumbnail() {
        let video = video();
        let api = ApiVideo::from(video.clone());
        for playable in [&video as &dyn Playable, &api] {
            assert_eq!(playable.media_ref(), MediaRef::video("abc", youtube()));
            assert_eq!(playable.title(), "Clip");
            assert_eq!(playable.duration(), 61.0);
            assert_eq!(playable.subtitle(), Some("Channel"));
            assert_eq!(
                playable.artwork(),
                Some(ArtworkRef::video("abc", youtube()))
            );
            assert_eq!(playable.stream_format(), None);
        }
        let bare = Video {
            channel: Some(ChannelRef::default()),
            thumbnails: vec![],
            ..video
        };
        assert_eq!(bare.subtitle(), None);
        assert_eq!(bare.artwork(), None);
        assert_eq!(Video::default().subtitle(), None);
    }

    #[cfg(feature = "flac")]
    #[test_log::test]
    fn items_tag_their_kind() {
        let track = track();
        let video = video();
        let api_track = ApiTrack::from(track.clone());
        let api_video = ApiVideo::from(video.clone());

        // The wire form is the inner type's fields plus "type".
        let mut expected = serde_json::to_value(&api_track).unwrap();
        expected
            .as_object_mut()
            .unwrap()
            .insert("type".into(), "TRACK".into());
        let item = ApiMediaItem::from(api_track);
        assert_eq!(serde_json::to_value(&item).unwrap(), expected);
        assert_eq!(
            serde_json::from_value::<ApiMediaItem>(expected).unwrap(),
            item
        );

        let mut expected = serde_json::to_value(&api_video).unwrap();
        expected
            .as_object_mut()
            .unwrap()
            .insert("type".into(), "VIDEO".into());
        let item = ApiMediaItem::from(api_video);
        assert_eq!(serde_json::to_value(&item).unwrap(), expected);
        assert_eq!(
            serde_json::from_value::<ApiMediaItem>(expected).unwrap(),
            item
        );

        // The domain form serializes tagged too.
        let json = serde_json::to_value(MediaItem::from(video)).unwrap();
        assert_eq!(json["type"], "VIDEO");
        assert_eq!(json["id"], "abc");
        let json = serde_json::to_value(MediaItem::from(track)).unwrap();
        assert_eq!(json["type"], "TRACK");
        assert_eq!(json["id"], 42);
    }

    #[test_log::test]
    fn untagged_or_unknown_items_are_errors() {
        let untagged = serde_json::to_value(ApiTrack::default()).unwrap();
        let error = serde_json::from_value::<ApiMediaItem>(untagged).unwrap_err();
        assert!(
            error.to_string().contains("missing field `type`"),
            "{error}"
        );
        let error =
            serde_json::from_str::<ApiMediaItem>(r#"{"type":"EPISODE","id":1}"#).unwrap_err();
        assert!(error.to_string().contains("EPISODE"), "{error}");
        // A video's fields under the track tag don't make a track.
        let mut video = serde_json::to_value(ApiVideo::from(video())).unwrap();
        video
            .as_object_mut()
            .unwrap()
            .insert("type".into(), "TRACK".into());
        assert!(serde_json::from_value::<ApiMediaItem>(video).is_err());
    }

    #[cfg(feature = "flac")]
    #[test_log::test]
    fn items_convert_between_domain_and_wire_forms() {
        let track = track();
        let video = video();

        let item = MediaItem::from(track.clone());
        assert_eq!(item.kind(), MediaKind::Track);
        assert_eq!(item.id(), &Id::Number(42));
        assert_eq!(item.as_track(), Some(&track));
        assert_eq!(item.as_video(), None);
        assert_eq!(item.title(), "Song");
        assert_eq!(item.media_ref(), track.media_ref());
        assert_eq!(item.subtitle(), Some("Artist"));
        assert_eq!(item.duration(), 180.5);
        assert_eq!(item.artwork(), track.artwork());
        assert_eq!(item.stream_format(), track.stream_format());
        let api = ApiMediaItem::from(item);
        assert_eq!(api, ApiMediaItem::from(track.clone()));
        assert_eq!(api.kind(), MediaKind::Track);
        assert_eq!(api.id(), &Id::Number(42));
        assert_eq!(api.api_source(), &tidal());
        assert_eq!(api.as_track(), Some(&ApiTrack::from(track.clone())));
        assert_eq!(api.as_video(), None);
        assert_eq!(api.media_ref(), track.media_ref());
        assert_eq!(api.title(), "Song");
        assert_eq!(api.duration(), 180.5);
        assert_eq!(api.subtitle(), Some("Artist"));
        assert_eq!(api.artwork(), track.artwork());
        assert_eq!(api.stream_format(), track.stream_format());
        // Through the wire form a track keeps what ApiTrack carries (not its file).
        let MediaItem::Track(back) = MediaItem::from(api) else {
            panic!("not a track");
        };
        assert_eq!(back.title, track.title);
        assert_eq!(back.file, None);

        let item = MediaItem::from(video.clone());
        assert_eq!(item.kind(), MediaKind::Video);
        assert_eq!(item.id(), &Id::String("abc".into()));
        assert_eq!(item.as_video(), Some(&video));
        assert_eq!(item.as_track(), None);
        assert_eq!(item.subtitle(), Some("Channel"));
        let api = ApiMediaItem::from(item.clone());
        assert_eq!(api, ApiMediaItem::from(video.clone()));
        assert_eq!(api.kind(), MediaKind::Video);
        assert_eq!(api.id(), &Id::String("abc".into()));
        assert_eq!(api.api_source(), &youtube());
        assert_eq!(api.as_video(), Some(&ApiVideo::from(video)));
        assert_eq!(api.as_track(), None);
        assert_eq!(MediaItem::from(api), item);
    }

    #[test_log::test]
    fn artwork_is_served_by_the_server_under_what_it_belongs_to() {
        let youtube = youtube();
        assert_eq!(
            ArtworkRef::AlbumCover {
                album_id: Id::Number(7),
                api_source: ApiSource::library(),
            }
            .server_path(160, 160),
            "/files/albums/7/160x160?source=Library"
        );
        assert_eq!(
            ArtworkRef::video("a-b_c", youtube.clone()).server_path(320, 180),
            format!("/files/videos/a-b_c/320x180?source={youtube}")
        );
        assert_eq!(
            ArtworkRef::channel("UC1", youtube.clone()).server_path(88, 88),
            format!("/files/channels/UC1/88x88?source={youtube}")
        );
        assert_eq!(
            ArtworkRef::channel_banner("UC1", youtube.clone()).server_path(1060, 176),
            format!("/files/channel-banners/UC1/1060x176?source={youtube}")
        );
        let channel = ApiChannel {
            channel_id: Id::String("UC1".into()),
            api_source: youtube.clone(),
            ..ApiChannel::default()
        };
        assert_eq!(ArtworkRef::of_channel_banner(&channel), None);
        assert_eq!(
            ArtworkRef::of_channel_banner(&ApiChannel {
                banner: Some(moosicbox_video_models::Thumbnail::new("https://banner")),
                ..channel
            }),
            Some(ArtworkRef::channel_banner("UC1", youtube.clone()))
        );
        assert_eq!(
            ArtworkRef::Account {
                api_source: youtube.clone()
            }
            .server_path(96, 96),
            format!("/files/account/96x96?source={youtube}")
        );
        // Ids are one path segment, whatever they hold.
        assert_eq!(
            ArtworkRef::video_playlist("a/b c?", youtube.clone()).server_path(1, 2),
            format!("/files/video-playlists/a%2Fb%20c%3F/1x2?source={youtube}")
        );
    }

    #[test_log::test]
    fn channels_and_playlists_have_artwork_only_with_thumbnails() {
        let youtube = youtube();
        let mut channel = ApiChannel {
            channel_id: Id::String("UC1".into()),
            api_source: youtube.clone(),
            ..ApiChannel::default()
        };
        assert_eq!(ArtworkRef::of_channel(&channel), None);
        channel.thumbnails = vec![Thumbnail::new("avatar")];
        assert_eq!(
            ArtworkRef::of_channel(&channel),
            Some(ArtworkRef::channel("UC1", youtube.clone()))
        );
        let mut playlist = ApiVideoPlaylist {
            playlist_id: Id::String("PL1".into()),
            api_source: youtube.clone(),
            ..ApiVideoPlaylist::default()
        };
        assert_eq!(ArtworkRef::of_video_playlist(&playlist), None);
        playlist.thumbnails = vec![Thumbnail::new("thumbnail")];
        assert_eq!(
            ArtworkRef::of_video_playlist(&playlist),
            Some(ArtworkRef::video_playlist("PL1", youtube))
        );
    }

    #[test_log::test]
    fn artwork_refs_are_tagged() {
        let cover = ArtworkRef::AlbumCover {
            album_id: Id::Number(7),
            api_source: ApiSource::library(),
        };
        let json = serde_json::to_value(&cover).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"type": "ALBUM_COVER", "albumId": 7, "apiSource": "Library"})
        );
        assert_eq!(serde_json::from_value::<ArtworkRef>(json).unwrap(), cover);
        let thumbnail = ArtworkRef::video_playlist("PL1", ApiSource::library());
        let json = serde_json::to_value(&thumbnail).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "VIDEO",
                "kind": "VIDEO_PLAYLIST",
                "id": "PL1",
                "apiSource": "Library",
            })
        );
        assert_eq!(
            serde_json::from_value::<ArtworkRef>(json).unwrap(),
            thumbnail
        );
    }
}
