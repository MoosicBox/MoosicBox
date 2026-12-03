//! Models for saved playlists.
//!
//! A saved playlist is a named, ordered list of tracks from any music source,
//! kept by the server until it's deleted.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_music_models::api::ApiTrack;
use serde::{Deserialize, Serialize};

/// A saved playlist, without its tracks.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiPlaylist {
    /// The playlist ID.
    pub id: u64,
    /// The playlist name.
    pub name: String,
    /// How many tracks the playlist has.
    pub track_count: u32,
    /// The playlist's total length, in seconds.
    pub duration: f64,
}

/// The body of a request to create a playlist.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreatePlaylist {
    /// The new playlist's name.
    pub name: String,
    /// The tracks the playlist starts with.
    #[serde(default)]
    pub tracks: Vec<ApiTrack>,
}

/// The body of a request to rename a playlist.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UpdatePlaylist {
    /// The playlist's new name.
    pub name: String,
}

/// The body of a request to add tracks to the end of a playlist.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AddPlaylistTracks {
    /// The tracks to add, in order.
    pub tracks: Vec<ApiTrack>,
}
