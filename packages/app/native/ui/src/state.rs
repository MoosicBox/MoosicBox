//! Application state models.
//!
//! This module defines the core state structures for the `MoosicBox` application,
//! including connection information and player state.

#![allow(clippy::module_name_repetitions)]

use moosicbox_app_models::Connection;
pub use moosicbox_app_models::ConnectionStatus;
use moosicbox_media_models::ApiMediaItem;
use moosicbox_music_models::api::ApiTrack;
use moosicbox_session_models::RepeatMode;
use serde::{Deserialize, Serialize};

/// Represents the current playback state of a music session.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub struct PlaybackState {
    /// The unique identifier for this playback session.
    pub session_id: u64,
    /// Whether the session is currently playing.
    pub playing: bool,
    /// The current item's position in the queue.
    pub position: u16,
    /// The current seek position within the item in seconds.
    pub seek: f64,
    /// The current volume level (0.0 to 1.0).
    pub volume: f64,
    /// The items (tracks and videos) in the session's queue.
    pub items: Vec<ApiMediaItem>,
    /// How the session repeats.
    pub repeat: RepeatMode,
    /// Whether the session shuffles its upcoming tracks.
    #[serde(default)]
    pub shuffle: bool,
    /// Whether the player is waiting for audio: the current track is
    /// loading, or playback ran out of audio.
    #[serde(default)]
    pub buffering: bool,
}

impl PlaybackState {
    /// The item at the current position, if there is one.
    #[must_use]
    pub fn current_item(&self) -> Option<&ApiMediaItem> {
        self.items.get(usize::from(self.position))
    }

    /// The current item if it is a track, for what only tracks have: an
    /// album's track list marks it, and its lyrics show.
    #[must_use]
    pub fn current_track(&self) -> Option<&ApiTrack> {
        self.current_item().and_then(ApiMediaItem::as_track)
    }
}

/// Represents the state of the music player.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub struct PlayerState {
    /// The current playback state, if any.
    pub playback: Option<PlaybackState>,
}

/// Root application state containing connection and player information.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub struct State {
    /// The current server connection, if established.
    pub connection: Option<Connection>,
    /// Observable lifecycle state of the server connection.
    pub connection_status: ConnectionStatus,
    /// The current player state.
    pub player: PlayerState,
    /// Why the `YouTube` sign-in stopped working, when it did: the app asks
    /// to sign in again.
    #[cfg(feature = "youtube")]
    #[serde(default)]
    pub youtube_reconnect: Option<moosicbox_youtube_models::health::ReconnectReason>,
}

impl std::fmt::Display for State {
    /// # Panics
    ///
    /// * Panics if the state cannot be serialized to JSON
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&serde_json::to_string(self).unwrap())
    }
}

impl core::str::FromStr for State {
    type Err = serde_json::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.try_into()
    }
}

impl<'a> TryFrom<&'a str> for State {
    type Error = serde_json::Error;

    /// # Errors
    ///
    /// * Returns an error if the string is not valid JSON or does not match the `State` schema
    fn try_from(value: &'a str) -> Result<Self, Self::Error> {
        serde_json::from_str(value)
    }
}
