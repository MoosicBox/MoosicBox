//! `YouTube` provider for `MoosicBox`: videos, channels, and playlists from
//! `YouTube`, played as audio.
//!
//! The provider browses `YouTube` through its `InnerTube` API and resolves
//! playable streams with a pluggable extractor (yt-dlp first). Everything is
//! modeled as video (`moosicbox_video_models`), with audio-only presentation
//! for now. See `spec/youtube/` for the plan.
//!
//! # `InnerTube`
//!
//! [`innertube::InnerTubeClient`] is a native client for `YouTube`'s own JSON
//! API: search, channel and playlist browsing, watch pages, player metadata,
//! and a signed-in account's feeds, with continuation paging mapped onto
//! `moosicbox_paging` and configurable request pacing.
//!
//! # Configuration
//!
//! Settings ([`YoutubeConfig`]) layer the config file, the environment
//! ([`config::env_layer`], `YOUTUBE_*` variables), and the profile database
//! ([`db`], the `youtube_config` table), later layers winning field by field.
//! [`config::load_config`] reads and merges all three.
//!
//! # Features
//!
//! * `api` - The `/youtube` HTTP endpoints
//! * `db` - Settings and credentials persisted in the profile database
//! * `openapi` - `utoipa` schemas
//! * `ytdlp` - The yt-dlp stream extractor backend

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::sync::LazyLock;

use moosicbox_music_models::ApiSource;

pub use moosicbox_youtube_models as models;
pub use moosicbox_youtube_models::config::{YoutubeConfig, YoutubeConfigLayer};

/// Loading the provider's settings from the config file, the environment, and
/// the database.
pub mod config;

/// Persistence of settings and credentials in the profile database.
#[cfg(feature = "db")]
pub mod db;

/// The native `InnerTube` client.
pub mod innertube;

/// The API source of `YouTube` videos, channels, and playlists: id `Youtube`,
/// shown as `YouTube`.
pub static API_SOURCE: LazyLock<ApiSource> =
    LazyLock::new(|| ApiSource::register("Youtube", "YouTube"));

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn the_api_source_is_registered_as_youtube() {
        let source = API_SOURCE.clone();

        assert_eq!(source.to_string(), "Youtube");
        assert_eq!(source.to_string_display(), "YouTube");
        assert_eq!("Youtube".parse::<ApiSource>().unwrap(), source);
        assert_eq!(ApiSource::register("Youtube", "Other name"), source);
        assert!(!source.is_library());
        assert!(ApiSource::all().any(|registered| registered == source));
    }
}
