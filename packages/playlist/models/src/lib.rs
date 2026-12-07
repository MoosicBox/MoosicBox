//! Models for saved playlists.
//!
//! A saved playlist is a named, ordered list of media items (tracks and videos)
//! from any source, kept by the server until it's deleted.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_media_models::ApiMediaItem;
use serde::{Deserialize, Serialize};

/// A saved playlist, without its items.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiPlaylist {
    /// The playlist ID.
    pub id: u64,
    /// The playlist name.
    pub name: String,
    /// How many items the playlist has.
    pub item_count: u32,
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
    /// The items the playlist starts with, in order.
    #[serde(default)]
    pub items: Vec<ApiMediaItem>,
}

/// The body of a request to rename a playlist.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UpdatePlaylist {
    /// The playlist's new name.
    pub name: String,
}

/// The body of a request to add items to the end of a playlist.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AddPlaylistItems {
    /// The items to add, in order.
    pub items: Vec<ApiMediaItem>,
}
