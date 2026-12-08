//! Models for the `YouTube` provider, `moosicbox_youtube`.
//!
//! These are the types other crates (the server's config file, the settings
//! UI, the app) need without pulling in the provider itself.
//!
//! # Main Types
//!
//! * [`config::YoutubeConfig`] - The provider's effective settings
//! * [`config::YoutubeConfigLayer`] - One source's settings (config file,
//!   environment, or database), merged in that order
//! * [`auth::AuthMode`], [`auth::CookieSource`], [`auth::PoTokenConfig`],
//!   [`auth::OAuthTokens`] - How requests are authenticated
//! * [`ytdlp::YtDlpProvisioning`] - Where the yt-dlp binary comes from
//! * [`innertube`] - Videos, channels, and playlists as the `InnerTube` client
//!   reads them (search results, channel tabs, playlists, watch pages, and
//!   player metadata)
//! * [`extract`] - What a stream extractor resolves a video into: its
//!   formats ([`extract::ExtractedFormat`], each a
//!   `moosicbox_media_models::StreamFormat`), when their URLs expire, and
//!   the extractor's status
//! * [`ytdlp::ManagedInstall`], [`ytdlp::UpdateOutcome`] - A managed yt-dlp
//!   install and what an update check did
//! * [`auth::SignInMethod`] - How the settings UI signs in for an auth mode
//! * [`oauth`] - The OAuth device flow's wire format
//! * [`status`] - What `/youtube/status` and `/youtube/provisioning` report
//! * [`sync`] - What a sync of a signed-in account's library did
//! * [`detect`] - Browser profiles found on a machine and whether they're
//!   signed in to `YouTube`
//!
//! # Features
//!
//! * `openapi` - `utoipa` schemas

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod auth;
pub mod config;
pub mod detect;
pub mod extract;
pub mod health;
pub mod innertube;
pub mod oauth;
pub mod status;
pub mod sync;
pub mod ytdlp;

/// The id of `YouTube`'s API source (`ApiSource`): its videos, channels,
/// and playlists' `source`.
pub const API_SOURCE_ID: &str = "Youtube";

/// How `YouTube`'s API source is shown.
pub const API_SOURCE_NAME: &str = "YouTube";

/// Implements `utoipa`'s schema traits for a type that (de)serializes as a
/// string.
#[cfg(feature = "openapi")]
macro_rules! string_schema {
    ($type:ty, $name:literal) => {
        impl utoipa::PartialSchema for $type {
            fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
                <String as utoipa::PartialSchema>::schema()
            }
        }

        impl utoipa::ToSchema for $type {
            fn name() -> std::borrow::Cow<'static, str> {
                std::borrow::Cow::Borrowed($name)
            }
        }
    };
}

#[cfg(feature = "openapi")]
string_schema!(auth::AuthMode, "YoutubeAuthMode");
#[cfg(feature = "openapi")]
string_schema!(auth::BrowserCookies, "YoutubeBrowserCookies");
#[cfg(feature = "openapi")]
string_schema!(auth::PoTokenConfig, "YoutubePoTokenConfig");

#[cfg(all(test, feature = "openapi"))]
mod openapi_tests {
    use utoipa::{PartialSchema as _, ToSchema as _};

    use crate::{auth, config, ytdlp};

    #[test]
    fn every_config_type_has_a_schema() {
        assert_eq!(auth::AuthMode::name(), "YoutubeAuthMode");
        assert_eq!(auth::BrowserCookies::name(), "YoutubeBrowserCookies");
        assert_eq!(auth::PoTokenConfig::name(), "YoutubePoTokenConfig");
        assert_eq!(
            serde_json::to_value(auth::AuthMode::schema()).unwrap()["type"],
            "string"
        );

        let layer = serde_json::to_value(config::YoutubeConfigLayer::schema()).unwrap();
        for field in [
            "authMode",
            "cookies",
            "poToken",
            "preferredAudioFormat",
            "ytdlp",
            "extractTimeoutSecs",
            "maxConcurrentExtractions",
            "playerClients",
            "minRequestIntervalMs",
            "maxRetries",
            "syncIntervalSecs",
        ] {
            assert!(
                layer["properties"].get(field).is_some(),
                "{field} missing from {layer}"
            );
        }

        let provisioning = serde_json::to_string(&ytdlp::YtDlpProvisioning::schema()).unwrap();
        for name in [
            "SYSTEM",
            "PATH",
            "MANAGED",
            "updateIntervalSecs",
            "autoUpdate",
        ] {
            assert!(
                provisioning.contains(name),
                "{name} missing from {provisioning}"
            );
        }
        let cookies = serde_json::to_string(&auth::CookieSource::schema()).unwrap();
        for name in ["NETSCAPE", "FILE", "BROWSER", "contents", "path", "browser"] {
            assert!(cookies.contains(name), "{name} missing from {cookies}");
        }
    }
}
