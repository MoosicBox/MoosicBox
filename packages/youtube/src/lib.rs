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
//! # Streams
//!
//! [`extract::StreamExtractor`] resolves a video into its formats (yt-dlp
//! first: `extract::ytdlp`, behind the `ytdlp` feature),
//! [`extract::select_format`] picks the one to play for a
//! `MediaQualityRequest`, and [`extract::StreamCache`] keeps extractions
//! until their URLs expire and re-extracts once when googlevideo answers
//! `403`.
//!
//! yt-dlp comes from the `PATH`, an explicit path, or a managed,
//! checksum-verified download that updates itself
//! (`extract::ytdlp::provision`).
//!
//! # Auth
//!
//! [`auth::YoutubeAuth`] signs a profile in as its auth mode says: anonymous,
//! the OAuth device flow (`Poll`, `YouTube`'s TV sign-in: the primary one,
//! approved on a phone), a pasted or uploaded `cookies.txt` (the shared
//! `Secret` form), or cookies yt-dlp reads from a local browser. It exposes the mode's `moosicbox_api_auth::ApiAuth`, gives
//! `InnerTube` requests their credentials, and keeps cookies and tokens
//! encrypted at rest with the server's secret key ([`secrets`]).
//!
//! # Provider
//!
//! `YoutubeVideoApi` (feature `video-api`) is the `VideoApi` source:
//! browsing and search over `InnerTube`, streams resolved through the
//! profile's [`extract::StreamCache`] into `MediaStreamSource::RemoteUrl`s
//! with their expiry, the user's videos, channels, and playlists kept in the
//! library (linked by their `YouTube` ids through `api_sources`), and a
//! signed-in account's library synced into it (`provider::sync`).
//!
//! # Server setup
//!
//! `profiles::YoutubeProfiles` (features `video-api` and `ytdlp`) is what a
//! server keeps across its profiles: the yt-dlp provisioner, the shared
//! sign-ins, and each profile's provider, set up with its config-file
//! settings and its periodic account sync.
//!
//! # Configuration
//!
//! Settings ([`YoutubeConfig`]) layer the config file, the environment
//! ([`config::env_layer`], `YOUTUBE_*` variables), and the profile database
//! (`db`, the `youtube_config` table), later layers winning field by field.
//! `config::load_config` reads and merges all three.
//!
//! # Features
//!
//! * `api` - The `/youtube` HTTP endpoints (`api::bind_services`: extractor
//!   status, yt-dlp provisioning, signing in and out, browser detection,
//!   and account sync); needs `db`, `detect`, `video-api`, and `ytdlp`
//! * `detect` - Finding the local browsers signed in to `YouTube`
//!   (`detect::BrowserDetector`: their profiles, whether each is signed in,
//!   and its account); needs `ytdlp`
//! * `db` - Settings and credentials persisted in the profile database
//!   (encrypted at rest), and the auth modes (`auth`)
//! * `openapi` - `utoipa` schemas
//! * `video-api` - The `VideoApi` provider (`YoutubeVideoApi`), its
//!   library, and account sync; needs `db`
//! * `ytdlp` - The yt-dlp stream extractor backend

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::sync::LazyLock;

use moosicbox_music_models::ApiSource;

pub use moosicbox_youtube_models as models;
pub use moosicbox_youtube_models::config::{YoutubeConfig, YoutubeConfigLayer};

#[cfg(feature = "api")]
pub mod api;

#[cfg(feature = "db")]
pub mod auth;

pub mod config;

#[cfg(feature = "db")]
pub mod db;

#[cfg(feature = "detect")]
pub mod detect;

pub mod extract;

pub mod innertube;

#[cfg(feature = "video-api")]
pub mod provider;

#[cfg(all(feature = "video-api", feature = "ytdlp"))]
pub mod profiles;

#[cfg(feature = "db")]
pub mod secrets;

#[cfg(feature = "video-api")]
pub use provider::{YoutubeVideoApi, YoutubeVideoApis};

/// The API source of `YouTube` videos, channels, and playlists: id `Youtube`,
/// shown as `YouTube`.
pub static API_SOURCE: LazyLock<ApiSource> = LazyLock::new(|| {
    ApiSource::register(
        moosicbox_youtube_models::API_SOURCE_ID,
        moosicbox_youtube_models::API_SOURCE_NAME,
    )
});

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
