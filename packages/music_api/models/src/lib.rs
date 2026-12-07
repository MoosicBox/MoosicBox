//! Data models for music API requests and responses.
//!
//! This crate provides common data structures used across `MoosicBox` music APIs for querying
//! and retrieving music metadata including albums, artists, and tracks. It includes request
//! parameters for filtering and pagination, response models for search results, and types
//! for representing audio sources and quality levels.
//!
//! # Main Features
//!
//! * Request/response models for album, artist, and track queries
//! * Filtering and sorting criteria for music metadata
//! * Stream sources ([`MediaStreamSource`]: local files, remote URLs and segmented
//!   streams) with their container-aware [`StreamFormat`], and the
//!   [`MediaQualityRequest`] they are resolved at
//! * Image source location types
//! * Search result models with pagination support (behind `search` feature)
//!
//! # Examples
//!
//! Building an album query request:
//!
//! ```rust
//! use moosicbox_music_api_models::{AlbumsRequest, AlbumFilters};
//! use moosicbox_paging::PagingRequest;
//!
//! let request = AlbumsRequest {
//!     sources: None,
//!     sort: None,
//!     filters: Some(AlbumFilters {
//!         artist: Some("The Beatles".to_string()),
//!         ..Default::default()
//!     }),
//!     page: Some(PagingRequest {
//!         offset: 0,
//!         limit: 20,
//!     }),
//!     include_hidden: false,
//! };
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "search")]
pub mod search;

use std::time::SystemTime;

pub use moosicbox_media_models::{
    AudioCodec, AudioQualityTier, AudioStreamInfo, ContainerFormat, MediaKind, MediaOrigin,
    MediaQualityRequest, MediaRef, Playable, StreamFormat, VideoCodec, VideoPreference,
    VideoStreamInfo,
};
use moosicbox_music_models::{
    AlbumSort, AlbumSource, AlbumType, AudioFormat,
    id::{ApiId, Id},
};
use moosicbox_paging::PagingRequest;
pub use moosicbox_stream_utils_models::{Container as SegmentContainer, SegmentedStream};
use serde::{Deserialize, Serialize};
use strum_macros::{AsRefStr, EnumString};

/// Request parameters for fetching albums from the music API.
///
/// This structure contains optional filters, sorting, and pagination parameters
/// for querying albums from various sources.
#[derive(Default, Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AlbumsRequest {
    /// Optional list of album sources to query from
    pub sources: Option<Vec<AlbumSource>>,
    /// Optional sorting criteria for the results
    pub sort: Option<AlbumSort>,
    /// Optional filters to apply to the album query
    pub filters: Option<AlbumFilters>,
    /// Optional pagination parameters
    pub page: Option<PagingRequest>,
    /// Whether to list hidden albums, and the albums of hidden artists, too.
    /// Only library albums can be hidden.
    #[serde(default)]
    pub include_hidden: bool,
}

/// Filter criteria for album queries.
///
/// Allows filtering albums by various attributes including name, artist,
/// album type, and identifiers.
#[derive(Default, Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AlbumFilters {
    /// Filter by album name
    pub name: Option<String>,
    /// Filter by artist name
    pub artist: Option<String>,
    /// General search query across album attributes
    pub search: Option<String>,
    /// Filter by album type (e.g., LP, Single, EP)
    pub album_type: Option<AlbumType>,
    /// Filter by internal artist ID
    pub artist_id: Option<Id>,
    /// Filter by API-specific artist ID
    pub artist_api_id: Option<ApiId>,
}

/// Sorting criteria for artist queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum ArtistOrder {
    /// Sort by the date the artist was added to the library
    DateAdded,
}

impl std::fmt::Display for ArtistOrder {
    /// Formats the artist order as its string representation.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Sort direction for artist queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum ArtistOrderDirection {
    /// Sort in ascending order (A-Z, oldest first)
    Ascending,
    /// Sort in descending order (Z-A, newest first)
    Descending,
}

impl std::fmt::Display for ArtistOrderDirection {
    /// Formats the artist order direction as its string representation.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Sorting criteria for album queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum AlbumOrder {
    /// Sort by the date the album was added to the library
    DateAdded,
}

impl std::fmt::Display for AlbumOrder {
    /// Formats the album order as its string representation.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Sort direction for album queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum AlbumOrderDirection {
    /// Sort in ascending order (A-Z, oldest first)
    Ascending,
    /// Sort in descending order (Z-A, newest first)
    Descending,
}

impl std::fmt::Display for AlbumOrderDirection {
    /// Formats the album order direction as its string representation.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Sorting criteria for track queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum TrackOrder {
    /// Sort by the date the track was added to the library
    DateAdded,
}

impl std::fmt::Display for TrackOrder {
    /// Formats the track order as its string representation.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Sort direction for track queries.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum TrackOrderDirection {
    /// Sort in ascending order (A-Z, oldest first)
    Ascending,
    /// Sort in descending order (Z-A, newest first)
    Descending,
}

impl std::fmt::Display for TrackOrderDirection {
    /// Formats the track order direction as its string representation.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// The format of a segmented stream whose audio is in `codec`: the container its segments
/// are packaged in (fragmented MP4, MPEG-TS), holding that audio.
#[must_use]
pub const fn segmented_stream_format(stream: &SegmentedStream, codec: AudioCodec) -> StreamFormat {
    let container = match stream.container {
        SegmentContainer::Mp4 => ContainerFormat::Mp4,
        SegmentContainer::MpegTs => ContainerFormat::MpegTs,
    };
    StreamFormat::audio(container, codec)
}

/// Where a playable item's bytes come from, and what they are.
///
/// A local file, a remote URL, or a stream of remote segments. Each carries the
/// container-aware [`StreamFormat`] of what it serves (audio, video, or both) and the
/// [`MediaRef`] of the item it plays.
#[derive(Clone, Debug)]
pub enum MediaStreamSource {
    /// A file on the local filesystem
    LocalFilePath {
        /// Filesystem path to the file
        path: String,
        /// What the file holds
        format: StreamFormat,
        /// The item it plays
        media: MediaRef,
    },
    /// A resource behind a URL
    RemoteUrl {
        /// URL to fetch the bytes from
        url: String,
        /// What the resource holds
        format: StreamFormat,
        /// The item it plays
        media: MediaRef,
        /// Optional HTTP headers to include in the request
        headers: Option<Vec<(String, String)>>,
        /// When the URL stops working, for short-lived (signed) URLs. Past it the source
        /// has to be resolved again rather than reused.
        expires_at: Option<SystemTime>,
    },
    /// Several remote resources read in order as one stream, such as a DASH or HLS
    /// stream
    Segmented {
        /// The segments, and how they're packaged
        stream: SegmentedStream,
        /// What the stream holds
        format: StreamFormat,
        /// The item it plays
        media: MediaRef,
        /// Optional HTTP headers to include in each segment's request
        headers: Option<Vec<(String, String)>>,
    },
}

impl MediaStreamSource {
    /// What this source holds.
    #[must_use]
    pub const fn format(&self) -> StreamFormat {
        match self {
            Self::LocalFilePath { format, .. }
            | Self::RemoteUrl { format, .. }
            | Self::Segmented { format, .. } => *format,
        }
    }

    /// The item this source plays.
    #[must_use]
    pub const fn media(&self) -> &MediaRef {
        match self {
            Self::LocalFilePath { media, .. }
            | Self::RemoteUrl { media, .. }
            | Self::Segmented { media, .. } => media,
        }
    }

    /// The `AudioFormat` this source's bytes already are, when they can be served as that
    /// output without transcoding (see [`StreamFormat::as_audio_format`]).
    #[must_use]
    pub fn audio_format(&self) -> Option<AudioFormat> {
        self.format().as_audio_format()
    }

    /// When this source's URL stops working, if it does.
    #[must_use]
    pub const fn expires_at(&self) -> Option<SystemTime> {
        match self {
            Self::RemoteUrl { expires_at, .. } => *expires_at,
            Self::LocalFilePath { .. } | Self::Segmented { .. } => None,
        }
    }

    /// Whether this source's URL has stopped working by `now`.
    #[must_use]
    pub fn is_expired_at(&self, now: SystemTime) -> bool {
        self.expires_at()
            .is_some_and(|expires_at| expires_at <= now)
    }
}

/// A setting a music source offers, such as a client it signs in with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SourceSetting {
    /// What the setting is saved as.
    pub name: String,
    /// What the setting is called.
    pub label: String,
    /// What the setting does.
    pub description: Option<String>,
    /// Its value. A secret's value is never given out: see `is_set`.
    pub value: Option<String>,
    /// Whether the value is secret.
    pub secret: bool,
    /// Whether the setting has a value.
    pub is_set: bool,
    /// The values it takes, when it takes only these (a client shows a
    /// choice of them); empty when it takes any text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
}

/// Source location for album/artist cover images.
///
/// Specifies where cover art can be retrieved from, either locally or remotely.
#[derive(Debug, Clone)]
pub enum ImageCoverSource {
    /// Cover image stored on the local filesystem
    LocalFilePath(String),
    /// Cover image accessible via remote URL
    RemoteUrl {
        /// URL to fetch the image
        url: String,
        /// Optional HTTP headers for the request
        headers: Option<Vec<(String, String)>>,
    },
}

/// Predefined size options for cover images.
///
/// Defines standard image dimensions for different use cases, from thumbnails to full resolution.
#[derive(Clone, Copy, Debug)]
pub enum ImageCoverSize {
    /// Maximum resolution (1280px)
    Max,
    /// Large size (640px)
    Large,
    /// Medium size (320px)
    Medium,
    /// Small size (160px)
    Small,
    /// Thumbnail size (80px)
    Thumbnail,
}

impl std::fmt::Display for ImageCoverSize {
    /// Formats the image cover size as its pixel dimension value.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let num: u16 = (*self).into();
        f.write_str(&num.to_string())
    }
}

impl From<ImageCoverSize> for u16 {
    /// Converts an image cover size to its pixel dimension value.
    ///
    /// Returns the maximum dimension in pixels for each size tier.
    fn from(value: ImageCoverSize) -> Self {
        match value {
            ImageCoverSize::Max => 1280,
            ImageCoverSize::Large => 640,
            ImageCoverSize::Medium => 320,
            ImageCoverSize::Small => 160,
            ImageCoverSize::Thumbnail => 80,
        }
    }
}

impl From<u16> for ImageCoverSize {
    /// Converts a pixel dimension to the appropriate image cover size tier.
    ///
    /// Selects the size tier based on the pixel value:
    /// * 0-80px: Thumbnail
    /// * 81-160px: Small
    /// * 161-320px: Medium
    /// * 321-640px: Large
    /// * 641+px: Max
    fn from(value: u16) -> Self {
        match value {
            0..=80 => Self::Thumbnail,
            81..=160 => Self::Small,
            161..=320 => Self::Medium,
            321..=640 => Self::Large,
            _ => Self::Max,
        }
    }
}

/// Trait for converting between string representations and ID types.
///
/// This trait allows converting IDs to and from string format for serialization
/// and deserialization purposes.
pub trait FromId {
    /// Converts the ID to its string representation.
    #[must_use]
    fn as_string(&self) -> String;

    /// Parses a string into an ID.
    ///
    /// # Panics
    ///
    /// Panics if the string cannot be parsed into the ID type (implementation-dependent).
    #[must_use]
    fn into_id(str: &str) -> Self;
}

impl FromId for String {
    /// Returns a clone of the string ID.
    fn as_string(&self) -> String {
        self.clone()
    }

    /// Converts a string slice to a `String` ID.
    fn into_id(str: &str) -> Self {
        str.to_string()
    }
}

impl FromId for u64 {
    /// Converts the `u64` ID to its string representation.
    fn as_string(&self) -> String {
        self.to_string()
    }

    /// Parses a string slice into a `u64` ID.
    ///
    /// # Panics
    ///
    /// Panics if the string cannot be parsed as a valid `u64` integer.
    fn into_id(str: &str) -> Self {
        str.parse::<Self>().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use moosicbox_stream_utils_models::Segment;

    use super::*;

    fn remote(expires_at: Option<SystemTime>) -> MediaStreamSource {
        MediaStreamSource::RemoteUrl {
            url: "https://example.com/a".to_string(),
            format: StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus),
            media: MediaRef::video("a", MediaOrigin::Local),
            headers: None,
            expires_at,
        }
    }

    #[test]
    fn sources_say_what_they_hold_and_play() {
        let local = MediaStreamSource::LocalFilePath {
            path: "/music/a.flac".to_string(),
            format: StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac),
            media: MediaRef::track(7, MediaOrigin::Local),
        };
        assert_eq!(local.format().container, ContainerFormat::Flac);
        assert_eq!(local.media(), &MediaRef::track(7, MediaOrigin::Local));
        assert_eq!(local.expires_at(), None);
        let remote = remote(None);
        assert_eq!(remote.format().audio_codec(), Some(AudioCodec::Opus));
        assert_eq!(remote.media().kind, MediaKind::Video);
        // Opus in WebM is no AudioFormat file.
        assert_eq!(remote.audio_format(), None);
    }

    #[test]
    fn only_remote_urls_expire() {
        let now = SystemTime::now();
        let hour = Duration::from_secs(3600);
        assert!(!remote(None).is_expired_at(now));
        assert!(!remote(Some(now + hour)).is_expired_at(now));
        assert!(remote(Some(now)).is_expired_at(now));
        assert!(remote(Some(now)).is_expired_at(now + hour));
        assert_eq!(remote(Some(now)).expires_at(), Some(now));
        let segmented = MediaStreamSource::Segmented {
            stream: SegmentedStream {
                container: SegmentContainer::Mp4,
                init: None,
                segments: vec![Segment::new("0.mp4")],
            },
            format: StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Flac),
            media: MediaRef::track(1, MediaOrigin::Local),
            headers: None,
        };
        assert_eq!(segmented.expires_at(), None);
        assert!(!segmented.is_expired_at(now + hour));
    }

    #[test]
    fn segmented_streams_are_their_segments_container() {
        let stream = |container| SegmentedStream {
            container,
            init: None,
            segments: vec![],
        };
        assert_eq!(
            segmented_stream_format(&stream(SegmentContainer::Mp4), AudioCodec::Flac),
            StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Flac)
        );
        assert_eq!(
            segmented_stream_format(&stream(SegmentContainer::MpegTs), AudioCodec::Aac),
            StreamFormat::audio(ContainerFormat::MpegTs, AudioCodec::Aac)
        );
    }

    #[test]
    fn a_setting_lists_its_choices_only_when_it_has_some() {
        let setting = SourceSetting {
            name: "format".to_string(),
            label: "Format".to_string(),
            description: None,
            value: None,
            secret: false,
            is_set: false,
            choices: vec![],
        };
        let json = serde_json::to_value(&setting).unwrap();
        assert!(json.get("choices").is_none(), "{json}");
        // An older server's settings have no choices
        assert_eq!(
            serde_json::from_value::<SourceSetting>(json).unwrap(),
            setting
        );

        let choice = SourceSetting {
            choices: vec!["A".to_string(), "B".to_string()],
            ..setting
        };
        let json = serde_json::to_value(&choice).unwrap();
        assert_eq!(json["choices"], serde_json::json!(["A", "B"]));
        assert_eq!(
            serde_json::from_value::<SourceSetting>(json).unwrap(),
            choice
        );
    }
}
