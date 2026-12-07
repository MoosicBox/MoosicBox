//! Browsers found signed in to `YouTube` on a machine
//! (`GET /youtube/auth/detected-browsers`, and the desktop apps' own
//! detection).
//!
//! Each browser profile yt-dlp can read is listed with whether it has a
//! signed-in youtube.com session: signed in (with the account when
//! `YouTube` says who it is), signed out, or unreadable (and why: Chrome's
//! app-bound encryption on Windows, a keyring without the key, ...).
//! Unreadable profiles are reported, never hidden. Nothing here carries a
//! cookie.

use serde::{Deserialize, Serialize};

use crate::{auth::BrowserCookies, innertube::YoutubeAccount};

/// A browser profile found on a machine and whether it is signed in to
/// `YouTube`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DetectedBrowser {
    /// The profile as yt-dlp reads it (`BROWSER[:PROFILE]`): what signing
    /// in with it passes on
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub browser: BrowserCookies,
    /// The browser's name, like "Firefox" or "Microsoft Edge"
    pub browser_name: String,
    /// The profile's name, like "default" or "Person 1" (`None` for a
    /// browser without profiles)
    pub profile_name: Option<String>,
    /// Whether it is signed in to `YouTube`
    pub login: BrowserLogin,
}

impl DetectedBrowser {
    /// The browser and profile, like "Firefox (default)", or "Opera" for a
    /// browser without profiles.
    #[must_use]
    pub fn label(&self) -> String {
        self.profile_name.as_ref().map_or_else(
            || self.browser_name.clone(),
            |profile| format!("{} ({profile})", self.browser_name),
        )
    }

    /// Whether the profile is signed in to `YouTube`.
    #[must_use]
    pub const fn is_signed_in(&self) -> bool {
        matches!(self.login, BrowserLogin::SignedIn { .. })
    }
}

/// Whether a browser profile is signed in to `YouTube`.
///
/// Serializes as `{"state": "SIGNED_IN", "account": {...}}`,
/// `{"state": "SIGNED_OUT", "reason": "NO_SESSION"}`, or
/// `{"state": "UNREADABLE", "reason": "APP_BOUND_ENCRYPTION", "message":
/// "..."}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "SCREAMING_SNAKE_CASE",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum BrowserLogin {
    /// It has an unexpired youtube.com session (`SAPISID` and the
    /// `__Secure-*PSID` cookies)
    SignedIn {
        /// Who it is signed in as, when `YouTube` said (it wasn't asked, or
        /// couldn't be reached, otherwise)
        account: Option<YoutubeAccount>,
    },
    /// It isn't signed in
    SignedOut {
        /// How that showed
        reason: SignedOutReason,
    },
    /// Its cookies couldn't be read
    Unreadable {
        /// Why
        reason: UnreadableReason,
        /// What went wrong, in yt-dlp's words where it said (never a cookie)
        message: String,
    },
}

/// How a browser profile showed it isn't signed in to `YouTube`.
///
/// (De)serializes as `NO_SESSION`, `SESSION_EXPIRED`, or `REJECTED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum SignedOutReason {
    /// It has no youtube.com session cookies
    NoSession,
    /// Its youtube.com session cookies expired
    SessionExpired,
    /// `YouTube` answered its cookies as signed out
    Rejected,
}

impl SignedOutReason {
    /// A sentence for the user saying why it isn't signed in.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoSession => "Not signed in to YouTube",
            Self::SessionExpired => "Its YouTube sign-in expired",
            Self::Rejected => "YouTube no longer accepts its sign-in",
        }
    }
}

/// Why a browser profile's cookies couldn't be read.
///
/// (De)serializes as `APP_BOUND_ENCRYPTION`, `NO_KEY`, `UNDECRYPTABLE`,
/// `DATABASE_LOCKED`, `EXTRACTOR_MISSING`, `TIMED_OUT`, or `FAILED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum UnreadableReason {
    /// Chrome (and other Chromium browsers) on Windows encrypt cookies with
    /// a key only the browser itself can use (app-bound encryption)
    AppBoundEncryption,
    /// The key that decrypts the browser's cookies couldn't be had (a
    /// locked or missing keyring, `KWallet`, or the macOS Keychain)
    NoKey,
    /// Some cookies couldn't be decrypted, and the youtube.com session may
    /// be among them
    Undecryptable,
    /// The cookie database couldn't be copied: the browser holds it (close
    /// the browser and try again)
    DatabaseLocked,
    /// yt-dlp, which reads the cookies, isn't installed
    ExtractorMissing,
    /// Reading took too long (a keyring may be waiting for a password)
    TimedOut,
    /// Something else went wrong
    Failed,
}

impl UnreadableReason {
    /// A sentence for the user saying why the browser can't be used.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::AppBoundEncryption => {
                "Can't be read: this browser encrypts its cookies so only it can read them (app-bound encryption)"
            }
            Self::NoKey => {
                "Can't be read: the key to its cookies couldn't be had from the system keyring"
            }
            Self::Undecryptable => "Can't be read: some of its cookies couldn't be decrypted",
            Self::DatabaseLocked => {
                "Can't be read while the browser is open: close it and try again"
            }
            Self::ExtractorMissing => "Can't be read: yt-dlp isn't installed",
            Self::TimedOut => {
                "Can't be read: reading its cookies took too long (is a keyring waiting for a password?)"
            }
            Self::Failed => "Can't be read",
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn detected(profile_name: Option<&str>, login: BrowserLogin) -> DetectedBrowser {
        DetectedBrowser {
            browser: "firefox:/home/me/.mozilla/firefox/abc.default"
                .parse()
                .unwrap(),
            browser_name: "Firefox".to_string(),
            profile_name: profile_name.map(ToString::to_string),
            login,
        }
    }

    #[test]
    fn labels_name_the_browser_and_profile() {
        let signed_out = BrowserLogin::SignedOut {
            reason: SignedOutReason::NoSession,
        };
        assert_eq!(
            detected(Some("default"), signed_out.clone()).label(),
            "Firefox (default)"
        );
        assert_eq!(detected(None, signed_out).label(), "Firefox");
    }

    #[test]
    fn detections_serialize_tagged_by_state() {
        let signed_in = detected(
            Some("default"),
            BrowserLogin::SignedIn {
                account: Some(YoutubeAccount {
                    name: Some("Me".to_string()),
                    handle: Some("@me".to_string()),
                    photo_url: None,
                }),
            },
        );
        assert!(signed_in.is_signed_in());
        let value = serde_json::to_value(&signed_in).unwrap();
        assert_eq!(
            value,
            json!({
                "browser": "firefox:/home/me/.mozilla/firefox/abc.default",
                "browserName": "Firefox",
                "profileName": "default",
                "login": {
                    "state": "SIGNED_IN",
                    "account": {"name": "Me", "handle": "@me", "photoUrl": null},
                },
            })
        );
        assert_eq!(
            serde_json::from_value::<DetectedBrowser>(value).unwrap(),
            signed_in
        );

        for (login, expected) in [
            (
                BrowserLogin::SignedOut {
                    reason: SignedOutReason::SessionExpired,
                },
                json!({"state": "SIGNED_OUT", "reason": "SESSION_EXPIRED"}),
            ),
            (
                BrowserLogin::Unreadable {
                    reason: UnreadableReason::AppBoundEncryption,
                    message: "12 cookies could not be decrypted".to_string(),
                },
                json!({
                    "state": "UNREADABLE",
                    "reason": "APP_BOUND_ENCRYPTION",
                    "message": "12 cookies could not be decrypted",
                }),
            ),
        ] {
            let browser = detected(None, login);
            assert!(!browser.is_signed_in());
            assert_eq!(serde_json::to_value(&browser).unwrap()["login"], expected);
        }
    }

    #[test]
    fn every_reason_has_a_message() {
        for reason in [
            SignedOutReason::NoSession,
            SignedOutReason::SessionExpired,
            SignedOutReason::Rejected,
        ] {
            assert_ne!(reason.message(), "");
        }
        for reason in [
            UnreadableReason::AppBoundEncryption,
            UnreadableReason::NoKey,
            UnreadableReason::Undecryptable,
            UnreadableReason::DatabaseLocked,
            UnreadableReason::ExtractorMissing,
            UnreadableReason::TimedOut,
            UnreadableReason::Failed,
        ] {
            assert!(reason.message().starts_with("Can't be read"), "{reason:?}");
        }
    }
}
