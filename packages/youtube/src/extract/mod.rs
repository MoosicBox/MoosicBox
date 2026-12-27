//! Playable streams.
//!
//! The [`StreamExtractor`] trait resolves a video id into its formats, the
//! pure format selection ([`select`]) picks one, and the resolved-stream
//! cache ([`cache`]) keeps extractions until their URLs expire.
//!
//! The first backend runs yt-dlp (`ytdlp`, behind the `ytdlp` feature). A
//! native extractor can follow behind the same trait.

use std::time::Duration;

use async_trait::async_trait;
use moosicbox_youtube_models::{
    auth::{CookieSource, PoTokenConfig},
    config::YoutubeConfig,
    extract::{ExtractedVideo, ExtractorStatus},
};
use thiserror::Error;

use crate::innertube::auth::CookieJar;

pub mod cache;
pub mod select;
#[cfg(feature = "ytdlp")]
pub mod ytdlp;

pub use cache::StreamCache;
pub use select::select_format;

/// Resolves videos into playable formats.
#[async_trait]
pub trait StreamExtractor: Send + Sync {
    /// The extractor's name (`yt-dlp`).
    fn name(&self) -> &'static str;

    /// Whether the extractor can run, and its version.
    async fn status(&self) -> ExtractorStatus;

    /// Resolves `video_id` into its formats.
    ///
    /// # Errors
    ///
    /// * [`ExtractError::InvalidVideoId`] if `video_id` isn't an 11-character
    ///   `YouTube` id
    /// * Any other [`ExtractError`] the extraction fails with: the extractor
    ///   missing or timing out, the video not existing or not playable, or
    ///   output the extractor can't read
    async fn extract(
        &self,
        video_id: &str,
        context: &ExtractContext,
    ) -> Result<ExtractedVideo, ExtractError>;
}

/// The credentials and client choices an extraction runs with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractContext {
    /// The cookies to send, if any
    pub cookies: Option<CookieSource>,
    /// Where the PO token comes from
    pub po_token: PoTokenConfig,
    /// The `YouTube` clients to extract as, in order (empty: the extractor's
    /// default)
    pub player_clients: Vec<String>,
}

impl ExtractContext {
    /// The context `config` describes: its active cookies (none while the
    /// auth mode doesn't read them), PO token, and player clients.
    #[must_use]
    pub fn from_config(config: &YoutubeConfig) -> Self {
        Self {
            cookies: config.active_cookies().cloned(),
            po_token: config.po_token.clone(),
            player_clients: config.extraction.player_clients.clone(),
        }
    }
}

/// What an extraction run did with the cookies it was given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CookieReport {
    /// The jar as the extractor left it, when it was given one (yt-dlp
    /// rewrites its `--cookies` file with the cookies `YouTube` rotated)
    pub rewritten: Option<CookieJar>,
    /// Whether the extractor said the cookies no longer sign in
    pub cookies_rejected: bool,
}

/// Why a video isn't available to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableReason {
    /// Only the channel's members can watch it
    MembersOnly,
    /// It isn't available in the server's country
    RegionLocked,
    /// It is private
    Private,
    /// It was removed (by the uploader, for a violation, or with its channel)
    Removed,
    /// It is a live stream or premiere that hasn't started
    Upcoming,
    /// Some other reason the extractor gave
    Other,
}

impl UnavailableReason {
    /// A short description of the reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MembersOnly => "members only",
            Self::RegionLocked => "not available in this country",
            Self::Private => "private",
            Self::Removed => "removed",
            Self::Upcoming => "not started yet",
            Self::Other => "unavailable",
        }
    }
}

impl std::fmt::Display for UnavailableReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why an extraction failed.
///
/// Messages are the extractor's own reasons. They never include cookies or
/// tokens.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExtractError {
    /// The id isn't an 11-character `YouTube` video id
    #[error("'{0}' is not a YouTube video id")]
    InvalidVideoId(String),
    /// The extractor's program couldn't be found
    #[error("The stream extractor '{program}' is not installed")]
    NotInstalled {
        /// The program that was looked for
        program: String,
    },
    /// The extractor's program couldn't be started
    #[error("The stream extractor couldn't start: {0}")]
    Spawn(String),
    /// The extraction ran too long and was stopped
    #[error("The stream extraction timed out after {}s", after.as_secs_f64())]
    Timeout {
        /// How long it ran
        after: Duration,
    },
    /// The video doesn't exist
    #[error("YouTube video not found: {message}")]
    NotFound {
        /// The extractor's reason
        message: String,
    },
    /// `YouTube` wants proof this isn't a bot: sign in with cookies, or add a
    /// PO token
    #[error(
        "YouTube asked to confirm this isn't a bot (sign in with cookies or configure a PO token): {message}"
    )]
    BotCheck {
        /// The extractor's reason
        message: String,
    },
    /// The video is age restricted and needs a signed-in, adult account
    #[error("This YouTube video is age restricted (sign in with cookies): {message}")]
    AgeRestricted {
        /// The extractor's reason
        message: String,
    },
    /// The video exists but can't be played
    #[error("This YouTube video is {reason}: {message}")]
    Unavailable {
        /// Why
        reason: UnavailableReason,
        /// The extractor's reason
        message: String,
    },
    /// `YouTube` is rate limiting the server
    #[error("YouTube rate limited the extraction: {message}")]
    RateLimited {
        /// The extractor's reason
        message: String,
    },
    /// The extractor no longer keeps up with `YouTube`: it failed to solve
    /// `YouTube`'s challenges, or `YouTube` refused the URLs it extracted
    /// even after a fresh extraction (spec/youtube Phase 0)
    #[error("The stream extractor is possibly outdated: {message}")]
    Outdated {
        /// What happened
        message: String,
    },
    /// The extractor's output isn't what it should be
    #[error("The stream extractor's output is invalid: {0}")]
    InvalidOutput(String),
    /// A setting can't be passed to the extractor (the message never repeats
    /// a token)
    #[error("Invalid YouTube extraction setting: {0}")]
    InvalidSetting(String),
    /// The cookies couldn't be prepared for the extractor
    #[error("The YouTube cookies couldn't be used: {0}")]
    Cookies(String),
    /// None of the video's formats can be played as requested
    #[error("YouTube video {video_id} has no format that can be played")]
    NoPlayableFormat {
        /// The video
        video_id: String,
    },
    /// The extraction failed for a reason not classified above
    #[error("The stream extraction failed{}: {message}", exit_code.map_or_default(|code| format!(" (exit code {code})")))]
    Failed {
        /// The extractor's exit code
        exit_code: Option<i32>,
        /// The extractor's error output
        message: String,
    },
}

impl ExtractError {
    /// Whether it is the video that can't be played, so that asking again doesn't help and
    /// other videos may play.
    #[must_use]
    pub const fn is_about_video(&self) -> bool {
        matches!(
            self,
            Self::InvalidVideoId(_)
                | Self::NotFound { .. }
                | Self::AgeRestricted { .. }
                | Self::Unavailable { .. }
                | Self::NoPlayableFormat { .. }
        )
    }

    /// Whether signing in (cookies) could make the video playable.
    #[must_use]
    pub const fn needs_auth(&self) -> bool {
        matches!(
            self,
            Self::BotCheck { .. }
                | Self::AgeRestricted { .. }
                | Self::Unavailable {
                    reason: UnavailableReason::MembersOnly | UnavailableReason::Private,
                    ..
                }
        )
    }
}

/// Whether `id` is a `YouTube` video id: 11 characters of `A-Z`, `a-z`,
/// `0-9`, `-`, and `_`.
#[must_use]
pub fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[cfg(test)]
mod tests {
    use moosicbox_youtube_models::{
        auth::{AuthMode, BrowserCookies},
        config::YoutubeConfigLayer,
    };
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn video_ids_are_eleven_url_safe_characters() {
        // Ids may start with `-`: they are passed as a watch URL, never as
        // an argument of their own.
        for id in ["SkVqJ1SGeL0", "jNQXAC9IVRw", "a-b_c-d_e-f", "--version00"] {
            assert!(is_video_id(id), "{id}");
        }
        for id in [
            "",
            "SkVqJ1SGeL",
            "SkVqJ1SGeL0x",
            "SkVqJ1SGe/0",
            "https://a.b",
            "SkVqJ1SGéL",
        ] {
            assert!(!is_video_id(id), "{id}");
        }
    }

    #[test]
    fn the_context_follows_the_config() {
        let cookies = CookieSource::Browser {
            browser: BrowserCookies::new("firefox"),
        };
        let config = YoutubeConfig::from_layer(YoutubeConfigLayer {
            cookies: Some(cookies.clone()),
            po_token: Some(PoTokenConfig::Static("token".into())),
            player_clients: Some(vec!["tv".into(), "web_safari".into()]),
            ..YoutubeConfigLayer::default()
        })
        .unwrap();
        assert_eq!(
            ExtractContext::from_config(&config),
            ExtractContext {
                cookies: Some(cookies.clone()),
                po_token: PoTokenConfig::Static("token".into()),
                player_clients: vec!["tv".into(), "web_safari".into()],
            }
        );

        // Anonymous keeps the jar stored but doesn't send it.
        let anonymous = YoutubeConfig::from_layer(YoutubeConfigLayer {
            auth_mode: Some(AuthMode::Anonymous),
            cookies: Some(cookies),
            ..YoutubeConfigLayer::default()
        })
        .unwrap();
        assert_eq!(
            ExtractContext::from_config(&anonymous),
            ExtractContext::default()
        );
    }

    #[test]
    fn errors_say_whether_they_are_about_the_video() {
        let message = String::from("reason");
        for (error, is_about_video) in [
            (
                ExtractError::Unavailable {
                    reason: UnavailableReason::Private,
                    message: message.clone(),
                },
                true,
            ),
            (
                ExtractError::AgeRestricted {
                    message: message.clone(),
                },
                true,
            ),
            (
                ExtractError::NoPlayableFormat {
                    video_id: "SkVqJ1SGeL0".into(),
                },
                true,
            ),
            (
                ExtractError::RateLimited {
                    message: message.clone(),
                },
                false,
            ),
            (ExtractError::BotCheck { message }, false),
            (
                ExtractError::Timeout {
                    after: Duration::from_secs(60),
                },
                false,
            ),
        ] {
            assert_eq!(error.is_about_video(), is_about_video, "{error}");
        }
    }

    #[test]
    fn errors_say_whether_signing_in_helps() {
        let message = String::from("reason");
        for (error, needs_auth) in [
            (
                ExtractError::BotCheck {
                    message: message.clone(),
                },
                true,
            ),
            (
                ExtractError::AgeRestricted {
                    message: message.clone(),
                },
                true,
            ),
            (
                ExtractError::Unavailable {
                    reason: UnavailableReason::MembersOnly,
                    message: message.clone(),
                },
                true,
            ),
            (
                ExtractError::Unavailable {
                    reason: UnavailableReason::Private,
                    message: message.clone(),
                },
                true,
            ),
            (
                ExtractError::Unavailable {
                    reason: UnavailableReason::RegionLocked,
                    message: message.clone(),
                },
                false,
            ),
            (ExtractError::NotFound { message }, false),
            (
                ExtractError::Timeout {
                    after: Duration::from_secs(60),
                },
                false,
            ),
        ] {
            assert_eq!(error.needs_auth(), needs_auth, "{error}");
        }
    }

    #[test]
    fn errors_explain_themselves() {
        assert_eq!(
            ExtractError::Timeout {
                after: Duration::from_millis(1_500)
            }
            .to_string(),
            "The stream extraction timed out after 1.5s"
        );
        assert_eq!(
            ExtractError::Failed {
                exit_code: Some(2),
                message: "boom".into()
            }
            .to_string(),
            "The stream extraction failed (exit code 2): boom"
        );
        assert_eq!(
            ExtractError::Failed {
                exit_code: None,
                message: "killed".into()
            }
            .to_string(),
            "The stream extraction failed: killed"
        );
        assert_eq!(
            ExtractError::Unavailable {
                reason: UnavailableReason::RegionLocked,
                message: "JP only".into()
            }
            .to_string(),
            "This YouTube video is not available in this country: JP only"
        );
    }
}
