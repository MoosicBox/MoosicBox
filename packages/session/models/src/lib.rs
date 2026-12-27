#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![doc = include_str!("../README.md")]

//! Data models for session lifecycle, playback control, and client connections.

use std::{collections::BTreeMap, sync::LazyLock};

use moosicbox_audio_zone_models::{ApiPlayer, Player};
use moosicbox_json_utils::{ParseError, ToValueType, database::ToValue as _};
use moosicbox_media_models::{ApiMediaItem, MediaQualityRequest, MediaRef, Playable};
use moosicbox_music_models::PlaybackQuality;
use serde::{Deserialize, Serialize};
use strum_macros::{AsRefStr, EnumString};
use switchy_database::{AsId, DatabaseValue};

pub mod schedule;

pub use schedule::{
    CreateSessionSchedule, ScheduleAction, ScheduleDay, ScheduleRepeat, ScheduleRun,
    ScheduleRunResult, ScheduleTrigger, ScheduleWhen, SessionSchedule,
};

/// Request to create a new playback session.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct CreateSession {
    /// The name of the session.
    pub name: String,
    /// Optional audio zone ID for the session.
    pub audio_zone_id: Option<u64>,
    /// The playlist configuration.
    pub playlist: CreateSessionPlaylist,
    /// The quality the session's items are fetched at. Defaults to the best audio and no
    /// video.
    #[serde(default)]
    pub media_quality: MediaQualityRequest,
}

/// Playlist configuration for creating a session.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionPlaylist {
    /// The items the session's queue starts with, in order.
    pub items: Vec<ApiMediaItem>,
}

/// How a session repeats once a track, or its whole queue, finishes.
#[derive(
    Debug, Serialize, Deserialize, Clone, Copy, Default, PartialEq, Eq, EnumString, AsRefStr,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum RepeatMode {
    /// Stop after the last track.
    #[default]
    Off,
    /// Start the queue over after the last track.
    All,
    /// Play the current track over and over.
    One,
}

impl RepeatMode {
    /// The mode that follows this one when cycling: off, all, one, off.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

/// Whether a session plays its upcoming items in random order.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum Shuffle {
    /// Upcoming items play in queue order.
    #[default]
    Off,
    /// Upcoming items are shuffled.
    #[serde(rename_all = "camelCase")]
    On {
        /// The order the upcoming items had before they were shuffled (with
        /// items added since at the end), which turning shuffle off restores.
        unshuffled: Vec<MediaRef>,
    },
}

impl Shuffle {
    /// Whether shuffle is on.
    #[must_use]
    pub const fn is_on(&self) -> bool {
        matches!(self, Self::On { .. })
    }

    /// The order to restore when shuffle is turned off: each of `items` by its
    /// [`MediaRef`].
    #[must_use]
    pub fn on<'a>(items: impl IntoIterator<Item = &'a ApiMediaItem>) -> Self {
        Self::On {
            unshuffled: items.into_iter().map(Playable::media_ref).collect(),
        }
    }

    /// Puts `upcoming` back in the order the items had before they were
    /// shuffled. Items that order doesn't know keep their current order, after
    /// the rest. With shuffle off, `upcoming` stays as it is.
    #[must_use]
    pub fn unshuffle(&self, upcoming: Vec<ApiMediaItem>) -> Vec<ApiMediaItem> {
        let Self::On { unshuffled } = self else {
            return upcoming;
        };

        // Each item's queued copies, so duplicates are put back one each
        let mut copies: BTreeMap<MediaRef, Vec<usize>> = BTreeMap::new();
        for (index, item) in upcoming.iter().enumerate().rev() {
            copies.entry(item.media_ref()).or_default().push(index);
        }

        let mut slots: Vec<Option<ApiMediaItem>> = upcoming.into_iter().map(Some).collect();
        let mut restored: Vec<ApiMediaItem> = unshuffled
            .iter()
            .filter_map(|id| copies.get_mut(id)?.pop())
            .filter_map(|index| slots[index].take())
            .collect();
        restored.extend(slots.into_iter().flatten());
        restored
    }

    /// The stored form of this mode: the JSON of the mode when on, `NULL` when off.
    #[must_use]
    pub fn to_database_value(&self) -> DatabaseValue {
        match self {
            Self::Off => DatabaseValue::Null,
            Self::On { .. } => DatabaseValue::StringOpt(serde_json::to_string(self).ok()),
        }
    }

    /// Reads the mode back from its stored form (see [`Self::to_database_value`]),
    /// off when it's missing or unreadable.
    #[must_use]
    pub fn from_stored(stored: Option<&str>) -> Self {
        stored
            .and_then(|stored| serde_json::from_str(stored).ok())
            .unwrap_or_default()
    }
}

/// Target destination for playback output.
#[derive(
    Debug, Serialize, Deserialize, Clone, EnumString, AsRefStr, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(tag = "type")]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum PlaybackTarget {
    /// Audio zone playback target.
    #[serde(rename_all = "camelCase")]
    AudioZone {
        /// The audio zone ID.
        audio_zone_id: u64,
    },
    /// Connection-specific output target.
    #[serde(rename_all = "camelCase")]
    ConnectionOutput {
        /// The connection ID.
        connection_id: String,
        /// The output ID within the connection.
        output_id: String,
    },
}

const DEFAULT_AUDIO_ZONE: PlaybackTarget = PlaybackTarget::AudioZone { audio_zone_id: 0 };
static DEFAULT_CONNECTION_OUTPUT: LazyLock<PlaybackTarget> =
    LazyLock::new(|| PlaybackTarget::ConnectionOutput {
        connection_id: String::new(),
        output_id: String::new(),
    });

impl PlaybackTarget {
    /// Returns a default playback target based on the type string.
    ///
    /// Returns `Some(PlaybackTarget)` for recognized type strings, or `None` if the type is unknown.
    ///
    /// # Examples
    ///
    /// ```
    /// use moosicbox_session_models::PlaybackTarget;
    ///
    /// let target = PlaybackTarget::default_from_str("AUDIO_ZONE");
    /// assert!(matches!(target, Some(PlaybackTarget::AudioZone { audio_zone_id: 0 })));
    ///
    /// assert!(PlaybackTarget::default_from_str("UNKNOWN").is_none());
    /// ```
    pub fn default_from_str(r#type: &str) -> Option<Self> {
        if DEFAULT_AUDIO_ZONE.as_ref() == r#type {
            Some(DEFAULT_AUDIO_ZONE)
        } else if DEFAULT_CONNECTION_OUTPUT.as_ref() == r#type {
            Some(DEFAULT_CONNECTION_OUTPUT.clone())
        } else {
            None
        }
    }
}

/// Default implementation for `PlaybackTarget`.
impl Default for PlaybackTarget {
    /// Returns the default playback target (`AudioZone` with ID 0).
    fn default() -> Self {
        Self::AudioZone { audio_zone_id: 0 }
    }
}

/// Converts an `ApiPlaybackTarget` to a `PlaybackTarget`.
impl From<ApiPlaybackTarget> for PlaybackTarget {
    /// Converts an `ApiPlaybackTarget` into its internal representation.
    fn from(value: ApiPlaybackTarget) -> Self {
        match value {
            ApiPlaybackTarget::AudioZone { audio_zone_id } => Self::AudioZone { audio_zone_id },
            ApiPlaybackTarget::ConnectionOutput {
                connection_id,
                output_id,
            } => Self::ConnectionOutput {
                connection_id,
                output_id,
            },
        }
    }
}

/// Request to update an existing playback session.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSession {
    /// The session ID to update.
    pub session_id: u64,
    /// The playback profile.
    pub profile: String,
    /// The playback target destination.
    pub playback_target: PlaybackTarget,
    /// Whether to start playback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play: Option<bool>,
    /// Whether to stop playback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<bool>,
    /// New name for the session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether the session is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    /// Whether playback is currently playing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playing: Option<bool>,
    /// Playlist position index.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<u16>,
    /// Seek position in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seek: Option<f64>,
    /// Volume level (0.0 to 1.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    /// Updated playlist data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist: Option<UpdateSessionPlaylist>,
    /// The format players produce: what the session's audio is transcoded to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<PlaybackQuality>,
    /// The quality the session's items are fetched at from their sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_quality: Option<MediaQualityRequest>,
    /// How the session repeats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<RepeatMode>,
    /// Whether the session shuffles its upcoming items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffle: Option<Shuffle>,
    /// Whether the player is waiting for audio: the current track is loading,
    /// or playback ran out of audio and is catching up. Only reported, never
    /// stored with the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffering: Option<bool>,
}

impl UpdateSession {
    /// Checks if any playback-related fields have been updated.
    ///
    /// Returns `true` if any playback field (play, stop, active, playing, position, volume,
    /// seek, playlist, repeat, or the media quality the players resolve sources at) is set.
    #[must_use]
    pub const fn playback_updated(&self) -> bool {
        self.play.is_some()
            || self.stop.is_some()
            || self.active.is_some()
            || self.playing.is_some()
            || self.position.is_some()
            || self.volume.is_some()
            || self.seek.is_some()
            || self.playlist.is_some()
            || self.repeat.is_some()
            || self.media_quality.is_some()
    }
}

/// Converts an `ApiUpdateSession` to an `UpdateSession`.
impl From<ApiUpdateSession> for UpdateSession {
    /// Converts an `ApiUpdateSession` into its internal representation.
    fn from(value: ApiUpdateSession) -> Self {
        Self {
            session_id: value.session_id,
            profile: value.profile,
            playback_target: value.playback_target.into(),
            play: value.play,
            stop: value.stop,
            name: value.name,
            active: value.active,
            playing: value.playing,
            position: value.position,
            seek: value.seek,
            volume: value.volume,
            playlist: value.playlist.map(Into::into),
            quality: value.quality,
            media_quality: value.media_quality,
            repeat: value.repeat,
            shuffle: value.shuffle,
            buffering: value.buffering,
        }
    }
}

/// Converts an `UpdateSession` to an `ApiUpdateSession`.
impl From<UpdateSession> for ApiUpdateSession {
    /// Converts an `UpdateSession` into its API representation.
    fn from(value: UpdateSession) -> Self {
        Self {
            session_id: value.session_id,
            profile: value.profile,
            playback_target: value.playback_target.into(),
            play: value.play,
            stop: value.stop,
            name: value.name,
            active: value.active,
            playing: value.playing,
            position: value.position,
            seek: value.seek,
            volume: value.volume,
            playlist: value.playlist.map(Into::into),
            quality: value.quality,
            media_quality: value.media_quality,
            repeat: value.repeat,
            shuffle: value.shuffle,
            buffering: value.buffering,
        }
    }
}

/// Updated playlist data for a session.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionPlaylist {
    /// The session playlist ID.
    pub session_playlist_id: u64,
    /// The session's whole queue, in order.
    pub items: Vec<ApiMediaItem>,
}

/// Converts an `UpdateSessionPlaylist` to an `ApiUpdateSessionPlaylist`.
impl From<UpdateSessionPlaylist> for ApiUpdateSessionPlaylist {
    /// Converts an `UpdateSessionPlaylist` into its API representation.
    fn from(value: UpdateSessionPlaylist) -> Self {
        Self {
            session_playlist_id: value.session_playlist_id,
            items: value.items,
        }
    }
}

/// Converts an `ApiUpdateSessionPlaylist` to an `UpdateSessionPlaylist`.
impl From<ApiUpdateSessionPlaylist> for UpdateSessionPlaylist {
    /// Converts an `ApiUpdateSessionPlaylist` into its internal representation.
    fn from(value: ApiUpdateSessionPlaylist) -> Self {
        Self {
            session_playlist_id: value.session_playlist_id,
            items: value.items,
        }
    }
}

/// API representation of playback target destination.
#[derive(Debug, Serialize, Deserialize, Clone, EnumString, AsRefStr, PartialEq, Eq)]
#[serde(tag = "type")]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum ApiPlaybackTarget {
    /// Audio zone playback target.
    #[serde(rename_all = "camelCase")]
    AudioZone {
        /// The audio zone ID.
        audio_zone_id: u64,
    },
    /// Connection-specific output target.
    #[serde(rename_all = "camelCase")]
    ConnectionOutput {
        /// The connection ID.
        connection_id: String,
        /// The output ID within the connection.
        output_id: String,
    },
}

/// Default implementation for `ApiPlaybackTarget`.
impl Default for ApiPlaybackTarget {
    /// Returns the default API playback target (`AudioZone` with ID 0).
    fn default() -> Self {
        Self::AudioZone { audio_zone_id: 0 }
    }
}

/// Converts a `PlaybackTarget` to an `ApiPlaybackTarget`.
impl From<PlaybackTarget> for ApiPlaybackTarget {
    /// Converts a `PlaybackTarget` into its API representation.
    fn from(value: PlaybackTarget) -> Self {
        match value {
            PlaybackTarget::AudioZone { audio_zone_id } => Self::AudioZone { audio_zone_id },
            PlaybackTarget::ConnectionOutput {
                connection_id,
                output_id,
            } => Self::ConnectionOutput {
                connection_id,
                output_id,
            },
        }
    }
}

/// API request to update an existing playback session.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ApiUpdateSession {
    /// The session ID to update.
    pub session_id: u64,
    /// The playback profile.
    pub profile: String,
    /// The playback target destination.
    pub playback_target: ApiPlaybackTarget,
    /// Whether to start playback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play: Option<bool>,
    /// Whether to stop playback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<bool>,
    /// New name for the session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether the session is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    /// Whether playback is currently playing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playing: Option<bool>,
    /// Playlist position index.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<u16>,
    /// Seek position in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seek: Option<f64>,
    /// Volume level (0.0 to 1.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    /// Updated playlist data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist: Option<ApiUpdateSessionPlaylist>,
    /// The format players produce: what the session's audio is transcoded to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<PlaybackQuality>,
    /// The quality the session's items are fetched at from their sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_quality: Option<MediaQualityRequest>,
    /// How the session repeats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<RepeatMode>,
    /// Whether the session shuffles its upcoming items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffle: Option<Shuffle>,
    /// Whether the player is waiting for audio: the current track is loading,
    /// or playback ran out of audio and is catching up. Only reported, never
    /// stored with the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffering: Option<bool>,
}

impl ApiUpdateSession {
    /// Whether the session plays from this update on, when the update says: one that starts it
    /// (`play`) or stops it (`stop`) does, as much as one that sets `playing`.
    #[must_use]
    pub const fn sets_playing(&self) -> Option<bool> {
        match (self.stop, self.play) {
            (Some(true), _) => Some(false),
            (_, Some(true)) => Some(true),
            _ => self.playing,
        }
    }
}

/// API representation of updated playlist data for a session.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ApiUpdateSessionPlaylist {
    /// The session playlist ID.
    pub session_playlist_id: u64,
    /// The session's whole queue, in order.
    pub items: Vec<ApiMediaItem>,
}

/// Request to delete a playback session.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSession {
    /// The session ID to delete.
    pub session_id: u64,
}

/// A playback session.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    /// The session ID.
    pub id: u64,
    /// The session name.
    pub name: String,
    /// Whether the session is active.
    pub active: bool,
    /// Whether playback is currently playing.
    pub playing: bool,
    /// Current playlist position index.
    pub position: Option<u16>,
    /// Current seek position in seconds.
    pub seek: Option<f64>,
    /// Current volume level (0.0 to 1.0).
    pub volume: Option<f64>,
    /// The playback target destination.
    pub playback_target: Option<PlaybackTarget>,
    /// How the session repeats.
    #[serde(default)]
    pub repeat: RepeatMode,
    /// Whether the session shuffles its upcoming items.
    #[serde(default)]
    pub shuffle: Shuffle,
    /// The quality the session's items are fetched at from their sources.
    #[serde(default)]
    pub media_quality: MediaQualityRequest,
    /// The session's playlist.
    pub playlist: SessionPlaylist,
    /// The session's sleep timer and scheduled start, if it has them.
    #[serde(default)]
    pub schedules: Vec<SessionSchedule>,
    /// The latest runs of the session's schedules, the latest first.
    #[serde(default)]
    pub schedule_runs: Vec<ScheduleRun>,
}

/// Reads a session's [`MediaQualityRequest`] from its `audio_quality` and `video_quality`
/// columns. A missing, `NULL`, or unknown value is the default (the best audio, no video).
///
/// # Errors
///
/// * If either column holds something other than text
pub fn media_quality_from_row(
    row: &switchy_database::Row,
) -> Result<MediaQualityRequest, ParseError> {
    let default = MediaQualityRequest::default();
    Ok(MediaQualityRequest {
        audio: row
            .to_value::<Option<String>>("audio_quality")?
            .and_then(|x| x.parse().ok())
            .unwrap_or(default.audio),
        video: row
            .to_value::<Option<String>>("video_quality")?
            .and_then(|x| x.parse().ok())
            .unwrap_or(default.video),
    })
}

/// The stored form of a session's [`MediaQualityRequest`]: its `audio_quality` and
/// `video_quality` column values.
#[must_use]
pub fn media_quality_to_database_values(
    quality: MediaQualityRequest,
) -> [(&'static str, DatabaseValue); 2] {
    [
        (
            "audio_quality",
            DatabaseValue::String(quality.audio.to_string()),
        ),
        (
            "video_quality",
            DatabaseValue::String(quality.video.to_string()),
        ),
    ]
}

/// Converts a database row into a `Session`.
impl ToValueType<Session> for &switchy_database::Row {
    /// Converts this database row into a `Session`.
    ///
    /// # Errors
    ///
    /// Returns `ParseError` if:
    /// * Required database columns are missing
    /// * Database column values have invalid or incompatible types
    fn to_value_type(self) -> Result<Session, ParseError> {
        let playback_target_type: Option<String> = self.to_value("playback_target")?;
        let playback_target_type =
            playback_target_type.and_then(|x| PlaybackTarget::default_from_str(&x));

        Ok(Session {
            id: self.to_value("id")?,
            name: self.to_value("name")?,
            active: self.to_value("active")?,
            playing: self.to_value("playing")?,
            position: self.to_value("position")?,
            #[allow(clippy::cast_precision_loss)]
            seek: self.to_value::<Option<i64>>("seek")?.map(|x| x as f64),
            volume: self.to_value("volume")?,
            repeat: self
                .to_value::<Option<String>>("repeat_mode")?
                .and_then(|x| x.parse().ok())
                .unwrap_or_default(),
            shuffle: Shuffle::from_stored(self.to_value::<Option<String>>("shuffle")?.as_deref()),
            media_quality: media_quality_from_row(self)?,
            playback_target: match playback_target_type {
                Some(PlaybackTarget::AudioZone { .. }) => Some(PlaybackTarget::AudioZone {
                    audio_zone_id: self.to_value("audio_zone_id")?,
                }),
                Some(PlaybackTarget::ConnectionOutput { .. }) => {
                    Some(PlaybackTarget::ConnectionOutput {
                        connection_id: self.to_value("connection_id")?,
                        output_id: self.to_value("output_id")?,
                    })
                }
                None => None,
            },
            ..Default::default()
        })
    }
}

/// Converts a `Session` ID to a database value.
impl AsId for Session {
    /// Returns the session ID as a database value.
    fn as_id(&self) -> DatabaseValue {
        #[allow(clippy::cast_possible_wrap)]
        DatabaseValue::Int64(self.id as i64)
    }
}

/// API representation of a playback session.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiSession {
    /// The session ID.
    pub session_id: u64,
    /// The session name.
    pub name: String,
    /// Whether the session is active.
    pub active: bool,
    /// Whether playback is currently playing.
    pub playing: bool,
    /// Current playlist position index.
    pub position: Option<u16>,
    /// Current seek position in seconds.
    pub seek: Option<f64>,
    /// Current volume level (0.0 to 1.0).
    pub volume: Option<f64>,
    /// The playback target destination.
    pub playback_target: Option<PlaybackTarget>,
    /// How the session repeats.
    #[serde(default)]
    pub repeat: RepeatMode,
    /// Whether the session shuffles its upcoming items.
    #[serde(default)]
    pub shuffle: Shuffle,
    /// The quality the session's items are fetched at from their sources.
    #[serde(default)]
    pub media_quality: MediaQualityRequest,
    /// The session's playlist.
    pub playlist: ApiSessionPlaylist,
    /// The session's sleep timer and scheduled start, if it has them.
    #[serde(default)]
    pub schedules: Vec<SessionSchedule>,
    /// The latest runs of the session's schedules, the latest first.
    #[serde(default)]
    pub schedule_runs: Vec<ScheduleRun>,
}

impl ApiSession {
    /// The session's schedule that does `action`, if it has one.
    #[must_use]
    pub fn schedule(&self, action: ScheduleAction) -> Option<&SessionSchedule> {
        self.schedules
            .iter()
            .find(|schedule| schedule.action == action)
    }
}

/// Converts a `Session` to an `ApiSession`.
impl From<Session> for ApiSession {
    /// Converts a `Session` into its API representation.
    fn from(value: Session) -> Self {
        Self {
            session_id: value.id,
            name: value.name,
            active: value.active,
            playing: value.playing,
            position: value.position,
            seek: value.seek,
            volume: value.volume,
            playback_target: value.playback_target,
            repeat: value.repeat,
            shuffle: value.shuffle,
            media_quality: value.media_quality,
            playlist: value.playlist.into(),
            schedules: value.schedules,
            schedule_runs: value.schedule_runs,
        }
    }
}

/// A session's playlist.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionPlaylist {
    /// The playlist ID.
    pub id: u64,
    /// The items in the playlist, in order.
    pub items: Vec<ApiMediaItem>,
}

/// Converts a database row into a `SessionPlaylist`.
impl ToValueType<SessionPlaylist> for &switchy_database::Row {
    /// Converts this database row into a `SessionPlaylist`.
    ///
    /// # Errors
    ///
    /// Returns `ParseError` if:
    /// * Required database columns are missing
    /// * Database column values have invalid or incompatible types
    fn to_value_type(self) -> Result<SessionPlaylist, ParseError> {
        Ok(SessionPlaylist {
            id: self.to_value("id")?,
            ..Default::default()
        })
    }
}

/// Wrapper for session playlist items.
#[derive(Debug)]
pub struct SessionPlaylistItems(
    /// The items in the session playlist, in order.
    pub Vec<ApiMediaItem>,
);

/// Converts a `SessionPlaylist` ID to a database value.
impl AsId for SessionPlaylist {
    /// Returns the session playlist ID as a database value.
    fn as_id(&self) -> DatabaseValue {
        #[allow(clippy::cast_possible_wrap)]
        DatabaseValue::Int64(self.id as i64)
    }
}

/// An item a session played, and when it started.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiPlayedItem {
    /// When the item started playing, as an RFC 3339 timestamp.
    pub played_at: String,
    /// The item that played.
    pub item: ApiMediaItem,
}

/// API representation of a session's playlist.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiSessionPlaylist {
    /// The session playlist ID.
    pub session_playlist_id: u64,
    /// The items in the playlist, in order.
    pub items: Vec<ApiMediaItem>,
}

/// Converts a `SessionPlaylist` to an `ApiSessionPlaylist`.
impl From<SessionPlaylist> for ApiSessionPlaylist {
    /// Converts a `SessionPlaylist` into its API representation.
    fn from(value: SessionPlaylist) -> Self {
        Self {
            session_playlist_id: value.id,
            items: value.items,
        }
    }
}

/// Request to register a new connection.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct RegisterConnection {
    /// The connection ID.
    pub connection_id: String,
    /// The connection name.
    pub name: String,
    /// Players available in this connection.
    pub players: Vec<RegisterPlayer>,
}

/// A client connection.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    /// The connection ID.
    pub id: String,
    /// The connection name.
    pub name: String,
    /// Creation timestamp.
    pub created: String,
    /// Last update timestamp.
    pub updated: String,
    /// Players available in this connection.
    pub players: Vec<Player>,
}

/// Converts a database row into a `Connection`.
impl ToValueType<Connection> for &switchy_database::Row {
    /// Converts this database row into a `Connection`.
    ///
    /// # Errors
    ///
    /// Returns `ParseError` if:
    /// * Required database columns are missing
    /// * Database column values have invalid or incompatible types
    fn to_value_type(self) -> Result<Connection, ParseError> {
        Ok(Connection {
            id: self.to_value("id")?,
            name: self.to_value("name")?,
            created: self.to_value("created")?,
            updated: self.to_value("updated")?,
            ..Default::default()
        })
    }
}

/// Converts a `Connection` ID to a database value.
impl AsId for Connection {
    /// Returns the connection ID as a database value.
    fn as_id(&self) -> DatabaseValue {
        DatabaseValue::String(self.id.clone())
    }
}

/// API representation of a client connection.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiConnection {
    /// The connection ID.
    pub connection_id: String,
    /// The connection name.
    pub name: String,
    /// Whether the connection is currently alive.
    pub alive: bool,
    /// Players available in this connection.
    pub players: Vec<ApiPlayer>,
}

/// Converts a `Connection` to an `ApiConnection`.
impl From<Connection> for ApiConnection {
    /// Converts a `Connection` into its API representation.
    fn from(value: Connection) -> Self {
        Self {
            connection_id: value.id,
            name: value.name,
            alive: false,
            players: value.players.into_iter().map(Into::into).collect(),
        }
    }
}

/// Player registration data.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RegisterPlayer {
    /// The audio output ID for the player.
    pub audio_output_id: String,
    /// The player name.
    pub name: String,
}

#[cfg(test)]
mod tests {
    use moosicbox_media_models::{MediaKind, MediaOrigin};
    use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};
    use moosicbox_video_models::api::ApiVideo;
    use pretty_assertions::assert_eq;

    use super::*;

    fn youtube() -> ApiSource {
        ApiSource::register("YouTube", "YouTube")
    }

    fn track(id: u64) -> ApiMediaItem {
        ApiTrack {
            track_id: Id::Number(id),
            api_source: ApiSource::library(),
            ..ApiTrack::default()
        }
        .into()
    }

    fn video(id: &str) -> ApiMediaItem {
        ApiVideo {
            video_id: Id::String(id.to_string()),
            api_source: youtube(),
            ..ApiVideo::default()
        }
        .into()
    }

    fn refs(items: &[ApiMediaItem]) -> Vec<MediaRef> {
        items.iter().map(Playable::media_ref).collect()
    }

    #[test]
    fn shuffle_survives_being_stored() {
        let on = Shuffle::on(&[track(3), video("a"), track(1), track(3)]);

        let stored = on.to_database_value();
        assert_eq!(Shuffle::from_stored(stored.as_str()), on);

        assert_eq!(Shuffle::Off.to_database_value(), DatabaseValue::Null);
        assert_eq!(Shuffle::from_stored(None), Shuffle::Off);
        assert_eq!(Shuffle::from_stored(Some("not json")), Shuffle::Off);
    }

    #[test]
    fn shuffle_is_stored_by_media_ref() {
        let on = Shuffle::on(&[track(3), video("a")]);
        assert_eq!(
            on.to_database_value().as_str(),
            Some(
                r#"{"type":"ON","unshuffled":[{"kind":"TRACK","id":3,"origin":"LOCAL"},{"kind":"VIDEO","id":"a","origin":"API:YouTube"}]}"#
            )
        );

        // A source that isn't registered can't be read back: shuffle is off
        assert_eq!(
            Shuffle::from_stored(Some(
                r#"{"type":"ON","unshuffled":[{"kind":"TRACK","id":3,"origin":"API:NotASource"}]}"#
            )),
            Shuffle::Off
        );
        // Neither can the old track-keyed form
        assert_eq!(
            Shuffle::from_stored(Some(
                r#"{"type":"ON","unshuffled":[{"trackId":3,"apiSource":"Library"}]}"#
            )),
            Shuffle::Off
        );
    }

    #[test]
    fn unshuffle_restores_the_order_and_keeps_unknown_items_last() {
        let on = Shuffle::on(&[track(1), video("b"), track(2), track(1), video("c")]);

        // Track 2 was removed; track 9 and video "z" were never shuffled. A video
        // and a track with the same id are different items.
        let upcoming = vec![
            track(9),
            video("c"),
            track(1),
            video("z"),
            video("b"),
            track(1),
        ];
        assert_eq!(
            refs(&on.unshuffle(upcoming.clone())),
            refs(&[
                track(1),
                video("b"),
                track(1),
                video("c"),
                track(9),
                video("z"),
            ]),
        );
        assert_eq!(
            refs(&Shuffle::Off.unshuffle(upcoming.clone())),
            refs(&upcoming)
        );
    }

    #[test]
    fn a_session_playlist_carries_tracks_and_videos_tagged() {
        let playlist = ApiUpdateSessionPlaylist {
            session_playlist_id: 4,
            items: vec![track(1), video("a")],
        };
        let json = serde_json::to_value(&playlist).unwrap();
        assert_eq!(json["sessionPlaylistId"], 4);
        assert_eq!(json["items"][0]["type"], "TRACK");
        assert_eq!(json["items"][0]["trackId"], 1);
        assert_eq!(json["items"][1]["type"], "VIDEO");
        assert_eq!(json["items"][1]["videoId"], "a");
        assert_eq!(json.get("tracks"), None);

        let back: ApiUpdateSessionPlaylist = serde_json::from_value(json).unwrap();
        assert_eq!(back, playlist);
        assert_eq!(UpdateSessionPlaylist::from(back).items, playlist.items);

        // The old untagged track list isn't accepted
        assert!(
            serde_json::from_str::<ApiUpdateSessionPlaylist>(
                r#"{"sessionPlaylistId":4,"tracks":[]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn an_update_carries_the_media_quality() {
        use moosicbox_media_models::{AudioQualityTier, VideoPreference};

        let quality = MediaQualityRequest::audio_only(AudioQualityTier::Lossless)
            .with_video(VideoPreference::MaxHeight(720));
        let update = ApiUpdateSession {
            session_id: 1,
            profile: "master".into(),
            media_quality: Some(quality),
            ..ApiUpdateSession::default()
        };
        let json = serde_json::to_value(&update).unwrap();
        assert_eq!(
            json["mediaQuality"],
            serde_json::json!({"audio": "LOSSLESS", "video": "MAX_HEIGHT:720"})
        );
        let back: ApiUpdateSession = serde_json::from_value(json).unwrap();
        assert_eq!(UpdateSession::from(back).media_quality, Some(quality));

        // Leaving it out leaves it alone
        let json = serde_json::to_value(ApiUpdateSession::default()).unwrap();
        assert_eq!(json.get("mediaQuality"), None);
        let back: ApiUpdateSession = serde_json::from_value(json).unwrap();
        assert_eq!(back.media_quality, None);
    }

    #[test]
    fn a_session_defaults_to_the_best_audio_without_video() {
        let session: ApiSession = serde_json::from_value(serde_json::json!({
            "sessionId": 1,
            "name": "s",
            "active": false,
            "playing": false,
            "position": null,
            "seek": null,
            "volume": null,
            "playbackTarget": null,
            "playlist": {"sessionPlaylistId": 1, "items": []},
        }))
        .unwrap();
        assert_eq!(session.media_quality, MediaQualityRequest::default());
    }

    #[test]
    fn media_quality_is_stored_by_name() {
        use moosicbox_media_models::{AudioQualityTier, VideoPreference};

        let quality = MediaQualityRequest::audio_only(AudioQualityTier::HiRes)
            .with_video(VideoPreference::Best);
        assert_eq!(
            media_quality_to_database_values(quality),
            [
                ("audio_quality", DatabaseValue::String("HI_RES".into())),
                ("video_quality", DatabaseValue::String("BEST".into())),
            ]
        );

        let row = |audio: DatabaseValue, video: DatabaseValue| switchy_database::Row {
            columns: vec![
                ("audio_quality".into(), audio),
                ("video_quality".into(), video),
            ],
        };
        assert_eq!(
            media_quality_from_row(&row(
                DatabaseValue::String("HI_RES".into()),
                DatabaseValue::String("BEST".into())
            ))
            .unwrap(),
            quality
        );
        // Unknown or missing values are the default
        assert_eq!(
            media_quality_from_row(&row(
                DatabaseValue::String("FLAC_HI_RES".into()),
                DatabaseValue::Null
            ))
            .unwrap(),
            MediaQualityRequest::default()
        );
        assert_eq!(
            media_quality_from_row(&switchy_database::Row { columns: vec![] }).unwrap(),
            MediaQualityRequest::default()
        );
        assert!(
            media_quality_from_row(&row(DatabaseValue::Int64(1), DatabaseValue::Null)).is_err()
        );
    }

    #[test]
    fn played_items_name_the_item() {
        let played = ApiPlayedItem {
            played_at: "2026-12-06T00:00:00".into(),
            item: video("a"),
        };
        let json = serde_json::to_value(&played).unwrap();
        assert_eq!(json["item"]["type"], "VIDEO");
        assert_eq!(json.get("track"), None);
        assert_eq!(
            serde_json::from_value::<ApiPlayedItem>(json).unwrap(),
            played
        );
        assert_eq!(played.item.kind(), MediaKind::Video);
        assert_eq!(played.item.media_ref().origin, MediaOrigin::Api(youtube()));
    }
}
