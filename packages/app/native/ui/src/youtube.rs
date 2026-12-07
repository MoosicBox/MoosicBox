//! The `YouTube` settings section.
//!
//! `YouTube` signs in like any other source, in its section of the music
//! services: the device sign-in (sign in with your phone, the primary way)
//! or, in cookies mode, the cookies form, whichever the auth mode calls
//! for, and its preferred audio format and sync interval are its settings
//! there. This section, shown under it, has what only `YouTube` has: how
//! requests are authenticated (the auth mode, a pasted or uploaded
//! `cookies.txt`, a browser's cookies, the PO token), where yt-dlp comes
//! from and whether it runs, and the account sync. It also finds the
//! browsers signed in to `YouTube` (on the server's computer, or on this
//! one when the server is elsewhere) and signs in with one.
//!
//! The forms post to the app's routes, which pass them to the server's
//! `/youtube` endpoints. A change of sign-in answers with every music
//! service's settings (the source's sign-in form follows the auth mode);
//! the rest answer with this section. The answers replace the sections by
//! their IDs.

#![allow(clippy::module_name_repetitions)]

use std::{collections::BTreeMap, fmt::Write as _, path::PathBuf};

use hyperchad::template::{Containers, container};
use moosicbox_date_utils::chrono::DateTime;
use moosicbox_youtube_models::{
    auth::{AuthMode, BrowserCookies, PoTokenConfig},
    detect::{BrowserLogin, DetectedBrowser},
    extract::ExtractorStatus,
    status::{AuthStatus, PoTokenKind, ProvisioningStatus, YoutubeStatus},
    sync::{SyncReport, SyncStatus},
    ytdlp::{ReleaseChannel, UpdateOutcome, YtDlpProvisioning},
};

use crate::settings::settings_button;

/// The id `YouTube`'s source has on the server.
pub const YOUTUBE_SOURCE_ID: &str = "Youtube";

/// DOM element ID for the `YouTube` settings section.
pub const YOUTUBE_SETTINGS_ID: &str = "settings-youtube-provider";

/// The URL of the route that renders the `YouTube` settings section on its
/// own (the music services' settings show it under `YouTube`'s).
pub const YOUTUBE_SETTINGS_URL: &str = "/settings/youtube";
/// The URL of the route that sets the auth mode (form field `mode`).
pub const YOUTUBE_AUTH_MODE_URL: &str = "/settings/youtube/auth-mode";
/// The URL of the route that signs in with a pasted `cookies.txt` (form
/// field `cookies`).
pub const YOUTUBE_COOKIES_URL: &str = "/settings/youtube/cookies";
/// The URL of the route that signs in with a `cookies.txt` the user picks.
pub const YOUTUBE_COOKIES_FILE_URL: &str = "/settings/youtube/cookies-file";
/// The URL of the route that signs in with a browser's cookies (form field
/// `browser`).
pub const YOUTUBE_BROWSER_COOKIES_URL: &str = "/settings/youtube/browser-cookies";
/// The URL of the route that finds the browsers signed in to `YouTube`.
pub const YOUTUBE_DETECT_BROWSERS_URL: &str = "/settings/youtube/detect-browsers";
/// The URL of the route that signs in with a detected browser (form fields
/// `browser` and `location`).
pub const YOUTUBE_USE_BROWSER_URL: &str = "/settings/youtube/use-browser";
/// The URL of the route that sets the PO token (form fields `kind` and
/// `value`).
pub const YOUTUBE_PO_TOKEN_URL: &str = "/settings/youtube/po-token";
/// The URL of the route that sets where yt-dlp comes from (form fields
/// `kind`, `path`, `channel`, and `autoUpdate`).
pub const YOUTUBE_PROVISIONING_URL: &str = "/settings/youtube/provisioning";
/// The URL of the route that checks for a new managed yt-dlp now.
pub const YOUTUBE_UPDATE_URL: &str = "/settings/youtube/provisioning/update";
/// The URL of the route that syncs the signed-in account now.
pub const YOUTUBE_SYNC_URL: &str = "/settings/youtube/sync";

/// What the `YouTube` settings section shows.
#[derive(Debug, Clone, Copy)]
pub struct YoutubeSettings<'a> {
    /// The provider's state: yt-dlp, its provisioning, and the sign-in
    pub status: &'a YoutubeStatus,
    /// The account sync, when the profile has a provider
    pub sync: Option<&'a SyncStatus>,
    /// Whether this app can pick a `cookies.txt` to upload
    pub can_upload_cookies: bool,
    /// The browsers a search for signed-in browsers found, when one ran
    pub browsers: Option<DetectedBrowsers<'a>>,
    /// What the last change did, like "Synced 3 videos"
    pub message: Option<&'a str>,
    /// Why the last change failed
    pub error: Option<&'a str>,
}

/// Where detected browsers are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserLocation {
    /// On the server's computer: the server reads the browser itself
    Server,
    /// On this computer: the app reads the browser and uploads its
    /// youtube.com cookies (the server is elsewhere)
    ThisComputer,
}

impl BrowserLocation {
    /// The location as the use-browser form sends it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Server => "SERVER",
            Self::ThisComputer => "THIS_COMPUTER",
        }
    }

    /// Where the browsers are, for the user.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Server => "Browsers on the server's computer",
            Self::ThisComputer => "Browsers on this computer",
        }
    }
}

/// The browsers a search for signed-in browsers found, and where.
#[derive(Debug, Clone, Copy)]
pub struct DetectedBrowsers<'a> {
    /// Where they are
    pub location: BrowserLocation,
    /// The browser profiles, signed in or not
    pub browsers: &'a [DetectedBrowser],
}

/// Renders why the section couldn't load, like a server without the
/// `/youtube` endpoints.
#[must_use]
pub fn youtube_settings_unavailable(message: &str) -> Containers {
    container! {
        div id=(YOUTUBE_SETTINGS_ID) color=#888 { (message) }
    }
}

/// Renders the `YouTube` settings section.
#[must_use]
pub fn youtube_settings(settings: &YoutubeSettings<'_>) -> Containers {
    let status = settings.status;

    container! {
        div id=(YOUTUBE_SETTINGS_ID) gap=15 padding-y=10 {
            @if let Some(message) = settings.message {
                div color=#8c8 { (message) }
            }
            @if let Some(error) = settings.error {
                div color=#c66 { (error) }
            }
            (sign_in_section(&status.auth, settings.can_upload_cookies, settings.browsers))
            (po_token_section(&status.auth))
            @if let Some(sync) = settings.sync {
                (sync_section(sync))
            }
            (extractor_section(&status.extractor, &status.provisioning))
        }
    }
}

/// Renders a titled group of the section.
fn group(title: &str, content: &Containers) -> Containers {
    container! {
        div gap=8 {
            h3 { (title) }
            (content)
        }
    }
}

/// Renders a form field: its label, the field, and what it's for.
fn field(label: &str, input: &Containers, description: Option<&str>) -> Containers {
    container! {
        div gap=2 {
            div { (label) }
            (input)
            @if let Some(description) = description {
                div color=#888 { (description) }
            }
        }
    }
}

/// Renders a dropdown named `name` of `(value, label)` choices with
/// `selected` chosen.
fn choice(name: &str, selected: &str, choices: &[(&str, &str)]) -> Containers {
    container! {
        select name=(name) selected=(selected) {
            @for (value, label) in choices {
                option value=(*value) { (*label) }
            }
        }
    }
}

/// How an auth mode is named in the settings.
#[must_use]
pub const fn auth_mode_label(mode: AuthMode) -> &'static str {
    match mode {
        AuthMode::Anonymous => "Anonymous",
        AuthMode::Cookies => "Cookies (a cookies.txt)",
        AuthMode::BrowserCookies => "A browser's cookies",
        AuthMode::OAuth => "Sign in with your phone",
    }
}

/// The auth modes, in the order the dropdown lists them.
const AUTH_MODES: [AuthMode; 4] = [
    AuthMode::Anonymous,
    AuthMode::Cookies,
    AuthMode::BrowserCookies,
    AuthMode::OAuth,
];

/// Renders how requests are authenticated, and the ways to change it.
fn sign_in_section(
    auth: &AuthStatus,
    can_upload_cookies: bool,
    browsers: Option<DetectedBrowsers<'_>>,
) -> Containers {
    let modes = std::iter::once(("", "Default"))
        .chain(
            AUTH_MODES
                .iter()
                .map(|mode| (mode.as_str(), auth_mode_label(*mode))),
        )
        .collect::<Vec<_>>();

    group(
        "Sign-in",
        &container! {
            div color=#aaa {
                "Anonymous plays public videos. Signing in plays age-restricted videos, meets fewer bot checks, and syncs your liked videos, subscriptions and playlists. YouTube may restrict an account it sees used this way: consider one you don't mind losing."
            }
            div { "Signed in with: " (auth_mode_label(auth.mode)) }
            div color=#888 {
                @if auth.credentials_encrypted {
                    "Stored cookies and tokens are encrypted on the server."
                } @else {
                    "Stored cookies and tokens aren't encrypted: give the server a YOUTUBE_SECRET_KEY to encrypt them."
                }
            }
            form hx-post=(YOUTUBE_AUTH_MODE_URL) direction=row gap=5 align-items=end {
                (field(
                    "Auth mode",
                    &choice("mode", "", &modes),
                    Some("Cookies needs a cookies.txt first: paste it below, or upload it."),
                ))
                (settings_button("Save", None))
            }
            @if auth.mode == AuthMode::OAuth {
                div color=#888 {
                    "Signed in with your phone: your liked videos, subscriptions and playlists sync. Age-restricted videos still need a browser's cookies."
                }
            }
            (detected_browsers(browsers))
            @if auth.mode == AuthMode::BrowserCookies {
                (browser_cookies_form())
            } @else {
                (cookies_form(can_upload_cookies))
            }
        },
    )
}

/// Renders the search for browsers signed in to `YouTube`, and what it
/// found.
fn detected_browsers(browsers: Option<DetectedBrowsers<'_>>) -> Containers {
    container! {
        div gap=5 {
            div direction=row gap=10 align-items=center {
                (settings_button("Find signed-in browsers", Some(YOUTUBE_DETECT_BROWSERS_URL)))
                div color=#888 { "Use the YouTube account a browser is signed in to." }
            }
            @if let Some(found) = browsers {
                div { (found.location.label()) }
                @if found.browsers.is_empty() {
                    div color=#888 { "No browsers were found." }
                }
                @for browser in found.browsers {
                    (detected_browser(browser, found.location))
                }
            }
        }
    }
}

/// What a browser's login says, for the user.
fn login_text(login: &BrowserLogin) -> String {
    match login {
        BrowserLogin::SignedIn { account } => account
            .as_ref()
            .and_then(|account| account.display_name())
            .map_or_else(
                || "Signed in to YouTube".to_string(),
                |name| format!("Signed in as {name}"),
            ),
        BrowserLogin::SignedOut { reason } => reason.message().to_string(),
        BrowserLogin::Unreadable { reason, .. } => reason.message().to_string(),
    }
}

/// Renders one detected browser profile: whether it is signed in, why it
/// can't be read, and the button that signs in with it.
fn detected_browser(browser: &DetectedBrowser, location: BrowserLocation) -> Containers {
    let color = match &browser.login {
        BrowserLogin::SignedIn { .. } => "#8c8",
        BrowserLogin::SignedOut { .. } => "#888",
        BrowserLogin::Unreadable { .. } => "#c84",
    };

    container! {
        div gap=2 {
            div direction=row gap=10 align-items=center {
                div { (browser.label()) }
                div color=(color) { (login_text(&browser.login)) }
                @if browser.is_signed_in() {
                    form hx-post=(YOUTUBE_USE_BROWSER_URL) {
                        input type=hidden name="browser" value=(browser.browser.to_string());
                        input type=hidden name="location" value=(location.as_str());
                        (settings_button("Use this account", None))
                    }
                }
            }
            @if let BrowserLogin::Unreadable { message, .. } = &browser.login {
                div color=#888 { (message) }
            }
        }
    }
}

/// Renders the forms that sign in with a `cookies.txt`: pasted, or picked
/// from the device when this app `can_upload` one.
fn cookies_form(can_upload: bool) -> Containers {
    container! {
        form hx-post=(YOUTUBE_COOKIES_URL) gap=5 {
            (field(
                "cookies.txt",
                &container! {
                    textarea name="cookies" placeholder="# Netscape HTTP Cookie File" height=120 {}
                },
                Some("The Netscape cookies.txt of a youtube.com tab you are signed in on"),
            ))
            div direction=row gap=10 align-items=center {
                (settings_button("Sign in with cookies", None))
                @if can_upload {
                    (settings_button("Upload cookies.txt", Some(YOUTUBE_COOKIES_FILE_URL)))
                }
            }
        }
    }
}

/// Renders the form that reads a browser's cookies on the server's machine.
fn browser_cookies_form() -> Containers {
    container! {
        form hx-post=(YOUTUBE_BROWSER_COOKIES_URL) direction=row gap=5 align-items=end {
            (field(
                "Browser",
                &container! {
                    input type=text name="browser" placeholder="firefox";
                },
                Some("yt-dlp reads its cookies from the server's machine: BROWSER[+KEYRING][:PROFILE][::CONTAINER], like firefox or chrome:Profile 1. Only from that machine."),
            ))
            (settings_button("Sign in", None))
        }
    }
}

/// How a PO-token setting's kind is named in the settings.
const fn po_token_label(kind: PoTokenKind) -> &'static str {
    match kind {
        PoTokenKind::None => "None",
        PoTokenKind::Static => "A token",
        PoTokenKind::ProviderUrl => "A token provider",
    }
}

/// Renders the PO-token setting and the form that changes it.
fn po_token_section(auth: &AuthStatus) -> Containers {
    group(
        "PO token",
        &container! {
            div color=#aaa {
                "Some videos need a proof-of-origin token. A token provider (like bgutil's) makes them as needed; a fixed token expires."
            }
            div { "Using: " (po_token_label(auth.po_token)) }
            form hx-post=(YOUTUBE_PO_TOKEN_URL) direction=row gap=5 align-items=end {
                (field(
                    "PO token",
                    &choice("kind", "", &[
                        ("", "Default"),
                        ("NONE", po_token_label(PoTokenKind::None)),
                        ("STATIC", po_token_label(PoTokenKind::Static)),
                        ("PROVIDER_URL", po_token_label(PoTokenKind::ProviderUrl)),
                    ]),
                    None,
                ))
                (field(
                    "Token or provider URL",
                    &container! {
                        input type=text name="value" placeholder="http://127.0.0.1:4416";
                    },
                    None,
                ))
                (settings_button("Save", None))
            }
        },
    )
}

/// Formats seconds since the Unix epoch as a date and time in UTC, like
/// "December 07, 2026 14:05 UTC".
#[must_use]
pub fn format_timestamp(secs: u64) -> String {
    i64::try_from(secs)
        .ok()
        .and_then(|secs| DateTime::from_timestamp(secs, 0))
        .map_or_else(
            || "n/a".to_string(),
            |date| date.format("%B %d, %Y %H:%M UTC").to_string(),
        )
}

/// Describes how often the account syncs on its own.
fn sync_interval(interval_secs: Option<u64>) -> String {
    match interval_secs {
        None => "only when asked".to_string(),
        Some(secs) if secs % 3600 == 0 => match secs / 3600 {
            1 => "every hour".to_string(),
            hours => format!("every {hours} hours"),
        },
        Some(secs) if secs % 60 == 0 => format!("every {} minutes", secs / 60),
        Some(secs) => format!("every {secs} seconds"),
    }
}

/// Renders the account sync: when it last ran, how often it runs, and a
/// button that runs it now.
fn sync_section(sync: &SyncStatus) -> Containers {
    group(
        "Account sync",
        &container! {
            @if sync.signed_in {
                div color=#aaa {
                    "Your liked videos, subscriptions and playlists come into the library: what the account adds is added, and what it drops is removed, unless you saved it yourself."
                }
                div {
                    "Last synced: "
                    (sync.last_synced_at.map_or_else(|| "never".to_string(), format_timestamp))
                }
                div { "Syncs " (sync_interval(sync.interval_secs)) }
                div direction=row {
                    (settings_button("Sync now", Some(YOUTUBE_SYNC_URL)))
                }
            } @else {
                div color=#888 {
                    "Sign in with your phone, cookies, or a browser's cookies to sync your liked videos, subscriptions and playlists."
                }
            }
        },
    )
}

/// Describes what a sync did, like "Synced 3 new videos, 1 new channel and
/// no new playlists".
#[must_use]
pub fn sync_report_message(report: &SyncReport) -> String {
    let count = |added: u32, one: &str, many: &str| match added {
        0 => format!("no new {many}"),
        1 => format!("1 new {one}"),
        added => format!("{added} new {many}"),
    };
    let removed = report.videos.removed + report.channels.removed + report.playlists.removed;
    let failed = report.videos.failed + report.channels.failed + report.playlists.failed;
    let mut message = format!(
        "Synced {}, {} and {}",
        count(report.videos.added, "video", "videos"),
        count(report.channels.added, "channel", "channels"),
        count(report.playlists.added, "playlist", "playlists"),
    );
    if removed > 0 {
        let _ = write!(message, "; removed {removed} the account dropped");
    }
    if failed > 0 {
        let _ = write!(message, "; {failed} couldn't be added");
    }
    message
}

/// Describes what a check for a new managed yt-dlp did.
#[must_use]
pub fn update_outcome_message(outcome: &UpdateOutcome) -> String {
    let version = |install: &moosicbox_youtube_models::ytdlp::ManagedInstall| {
        install
            .version
            .clone()
            .unwrap_or_else(|| "a new version".to_string())
    };
    match outcome {
        UpdateOutcome::UpToDate { install } => {
            format!("yt-dlp {} is up to date", version(install))
        }
        UpdateOutcome::Installed { install } => format!("Installed yt-dlp {}", version(install)),
        UpdateOutcome::Updated { previous, install } => format!(
            "Updated yt-dlp from {} to {}",
            previous.as_deref().unwrap_or("an unknown version"),
            version(install)
        ),
    }
}

/// How a provisioning's kind is named in the settings.
const fn provisioning_label(provisioning: &YtDlpProvisioning) -> &'static str {
    match provisioning {
        YtDlpProvisioning::System => "yt-dlp on the PATH",
        YtDlpProvisioning::Path { .. } => "yt-dlp at a path",
        YtDlpProvisioning::Managed { .. } => "Downloaded by MoosicBox",
    }
}

/// Renders whether yt-dlp runs, where it comes from, and the form that
/// changes that.
fn extractor_section(extractor: &ExtractorStatus, provisioning: &ProvisioningStatus) -> Containers {
    let managed = matches!(provisioning.provisioning, YtDlpProvisioning::Managed { .. });

    group(
        "yt-dlp",
        &container! {
            div color=#aaa {
                "YouTube's streams are found by yt-dlp. When YouTube changes, an outdated yt-dlp stops playing videos: keep it updated."
            }
            @if extractor.available {
                div {
                    (extractor.version.as_deref().map_or_else(
                        || format!("{} runs", extractor.name),
                        |version| format!("{} {version}", extractor.name),
                    ))
                }
            } @else {
                div color=#c66 { (format!("{} isn't available", extractor.name)) }
            }
            @if extractor.outdated {
                div color=#c84 { "It looks outdated: update it." }
            }
            @if let Some(error) = &extractor.error {
                div color=#c84 { (error) }
            }
            @if let Some(runtimes) = &extractor.js_runtimes {
                @if runtimes.is_empty() {
                    div color=#c84 { "No JavaScript runtime (like Deno) was found: most videos won't play." }
                } @else {
                    div color=#888 { "JavaScript runtime: " (runtimes.join(", ")) }
                }
            }
            div color=#888 {
                (provisioning_label(&provisioning.provisioning)) ": " (provisioning.program)
            }
            @if let Some(install) = &provisioning.managed {
                div color=#888 {
                    (format!(
                        "{} channel, checked for updates {}{}",
                        channel_label(install.channel),
                        format_timestamp(install.last_checked),
                        if provisioning.auto_updating { ", kept up to date" } else { "" },
                    ))
                }
            }
            @if managed {
                div direction=row {
                    (settings_button("Update now", Some(YOUTUBE_UPDATE_URL)))
                }
            }
            (provisioning_form(provisioning))
        },
    )
}

/// How a release channel is named in the settings.
const fn channel_label(channel: ReleaseChannel) -> &'static str {
    match channel {
        ReleaseChannel::Stable => "Stable",
        ReleaseChannel::Nightly => "Nightly",
    }
}

/// Renders the form that sets where yt-dlp comes from for the profile,
/// filled in with its own setting.
fn provisioning_form(provisioning: &ProvisioningStatus) -> Containers {
    let setting = provisioning.profile_setting.as_ref();
    let kind = setting.map_or("", YtDlpProvisioning::kind);
    let path = match setting {
        Some(YtDlpProvisioning::Path { path }) => path.display().to_string(),
        _ => String::new(),
    };
    let (channel, auto_update) = match setting {
        Some(YtDlpProvisioning::Managed {
            channel,
            auto_update,
            ..
        }) => (*channel, *auto_update),
        _ => (ReleaseChannel::Stable, true),
    };

    container! {
        form hx-post=(YOUTUBE_PROVISIONING_URL) gap=5 {
            div direction=row gap=5 align-items=end {
                (field(
                    "Where yt-dlp comes from",
                    &choice("kind", kind, &[
                        ("", "Default"),
                        ("SYSTEM", "On the PATH"),
                        ("PATH", "At a path"),
                        ("MANAGED", "Downloaded by MoosicBox"),
                    ]),
                    None,
                ))
                (field(
                    "Path",
                    &container! {
                        input type=text name="path" value=(path) placeholder="/usr/bin/yt-dlp";
                    },
                    None,
                ))
                (field(
                    "Channel",
                    &choice("channel", channel.as_str(), &[
                        ("STABLE", channel_label(ReleaseChannel::Stable)),
                        ("NIGHTLY", channel_label(ReleaseChannel::Nightly)),
                    ]),
                    None,
                ))
                (field(
                    "Updates",
                    &choice("autoUpdate", if auto_update { "true" } else { "false" }, &[
                        ("true", "Automatic"),
                        ("false", "Only when asked"),
                    ]),
                    None,
                ))
                (settings_button("Save", None))
            }
            div color=#888 {
                "Default leaves it to the server's config file and environment (yt-dlp on the PATH unless they say otherwise). A path is used as it is; downloading checks the release's checksum and keeps the old binary if anything fails. The path is only for \"At a path\", the channel and updates only for a download."
            }
        }
    }
}

/// Why a submitted `YouTube` settings form can't be saved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormError {
    /// A field's value isn't one of its choices
    #[error("Choose {0}")]
    Unknown(&'static str),
    /// A field the choice needs is empty
    #[error("Enter {0}")]
    Missing(&'static str),
    /// A field's value doesn't parse
    #[error("{0}")]
    Invalid(String),
}

/// The value of the form field `name`, trimmed, if it's filled in.
fn form_value<'a>(form: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    form.get(name)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

/// The auth mode the auth mode form asks for: `None` (from "Default") clears
/// the profile's own.
///
/// # Errors
///
/// * [`FormError::Unknown`] if `mode` isn't an auth mode
pub fn auth_mode_from_form(form: &BTreeMap<String, String>) -> Result<Option<AuthMode>, FormError> {
    form_value(form, "mode")
        .map(|mode| mode.parse().map_err(|_| FormError::Unknown("an auth mode")))
        .transpose()
}

/// The browser profile the browser cookies form names.
///
/// # Errors
///
/// * [`FormError::Missing`] if `browser` is empty
/// * [`FormError::Invalid`] if it isn't a `--cookies-from-browser` value
pub fn browser_cookies_from_form(
    form: &BTreeMap<String, String>,
) -> Result<BrowserCookies, FormError> {
    form_value(form, "browser")
        .ok_or(FormError::Missing("a browser"))?
        .parse()
        .map_err(
            |e: moosicbox_youtube_models::auth::ParseBrowserCookiesError| {
                FormError::Invalid(e.to_string())
            },
        )
}

/// The browser profile and its location the use-browser form names.
///
/// # Errors
///
/// * [`FormError::Missing`] if `browser` is empty
/// * [`FormError::Invalid`] if it isn't a `--cookies-from-browser` value
/// * [`FormError::Unknown`] if `location` isn't a location
pub fn use_browser_from_form(
    form: &BTreeMap<String, String>,
) -> Result<(BrowserCookies, BrowserLocation), FormError> {
    let browser = browser_cookies_from_form(form)?;
    let location = match form_value(form, "location") {
        Some("SERVER") => BrowserLocation::Server,
        Some("THIS_COMPUTER") => BrowserLocation::ThisComputer,
        _ => return Err(FormError::Unknown("where the browser is")),
    };
    Ok((browser, location))
}

/// The `cookies.txt` the cookies form pasted.
///
/// # Errors
///
/// * [`FormError::Missing`] if `cookies` is empty
pub fn cookies_from_form(form: &BTreeMap<String, String>) -> Result<String, FormError> {
    form_value(form, "cookies")
        .map(ToString::to_string)
        .ok_or(FormError::Missing("a cookies.txt"))
}

/// The PO-token setting the PO-token form asks for: `None` (from
/// "Default") clears the profile's own.
///
/// # Errors
///
/// * [`FormError::Unknown`] if `kind` isn't a PO-token kind
/// * [`FormError::Missing`] if a token or provider has no `value`
/// * [`FormError::Invalid`] if the value isn't a token or a provider URL
pub fn po_token_from_form(
    form: &BTreeMap<String, String>,
) -> Result<Option<PoTokenConfig>, FormError> {
    let value = form_value(form, "value");
    let config = match form_value(form, "kind") {
        None => return Ok(None),
        Some("NONE") => "NONE".to_string(),
        Some("STATIC") => format!("STATIC:{}", value.ok_or(FormError::Missing("a token"))?),
        Some("PROVIDER_URL") => format!(
            "PROVIDER_URL:{}",
            value.ok_or(FormError::Missing("a provider URL"))?
        ),
        Some(_) => return Err(FormError::Unknown("a PO token setting")),
    };
    config.parse().map(Some).map_err(
        |e: moosicbox_youtube_models::auth::ParsePoTokenConfigError| {
            FormError::Invalid(e.to_string())
        },
    )
}

/// Where the provisioning form says yt-dlp comes from: `None` (from
/// "Default") clears the profile's own. A download keeps the default update
/// interval.
///
/// # Errors
///
/// * [`FormError::Unknown`] if `kind` or `channel` isn't one of its choices
/// * [`FormError::Missing`] if "At a path" has no `path`
pub fn provisioning_from_form(
    form: &BTreeMap<String, String>,
) -> Result<Option<YtDlpProvisioning>, FormError> {
    Ok(Some(match form_value(form, "kind") {
        None => return Ok(None),
        Some("SYSTEM") => YtDlpProvisioning::System,
        Some("PATH") => YtDlpProvisioning::Path {
            path: PathBuf::from(form_value(form, "path").ok_or(FormError::Missing("a path"))?),
        },
        Some("MANAGED") => {
            let channel = form_value(form, "channel")
                .map(|channel| {
                    channel
                        .parse::<ReleaseChannel>()
                        .map_err(|_| FormError::Unknown("a release channel"))
                })
                .transpose()?
                .unwrap_or_default();
            let mut provisioning = YtDlpProvisioning::managed(channel);
            if let YtDlpProvisioning::Managed { auto_update, .. } = &mut provisioning {
                *auto_update = form_value(form, "autoUpdate") != Some("false");
            }
            provisioning
        }
        Some(_) => return Err(FormError::Unknown("where yt-dlp comes from")),
    }))
}

#[cfg(test)]
mod tests {
    use moosicbox_youtube_models::{
        detect::{SignedOutReason, UnreadableReason},
        innertube::YoutubeAccount,
        status::{CookieKind, YoutubeStatus},
        sync::SyncCounts,
        ytdlp::ManagedInstall,
    };
    use pretty_assertions::assert_eq;

    use super::*;

    fn html(containers: &Containers) -> String {
        containers.iter().map(ToString::to_string).collect()
    }

    fn form(fields: &[(&str, &str)]) -> BTreeMap<String, String> {
        fields
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    fn auth(mode: AuthMode) -> AuthStatus {
        AuthStatus {
            mode,
            cookies: None,
            cookies_active: false,
            oauth: None,
            po_token: PoTokenKind::None,
            sign_in: mode.sign_in_method(),
            account_client: None,
            credentials_encrypted: true,
            health: moosicbox_youtube_models::health::AuthHealth::Ok,
        }
    }

    fn status(mode: AuthMode) -> YoutubeStatus {
        YoutubeStatus {
            extractor: ExtractorStatus {
                name: "yt-dlp".to_string(),
                available: true,
                version: Some("2026.11.23".to_string()),
                outdated: false,
                js_runtimes: Some(vec!["deno-2.5.6".to_string()]),
                error: None,
            },
            provisioning: ProvisioningStatus {
                provisioning: YtDlpProvisioning::System,
                profile_setting: None,
                program: "yt-dlp".to_string(),
                managed: None,
                auto_updating: false,
            },
            auth: auth(mode),
        }
    }

    fn settings(status: &YoutubeStatus) -> YoutubeSettings<'_> {
        YoutubeSettings {
            status,
            sync: None,
            can_upload_cookies: false,
            browsers: None,
            message: None,
            error: None,
        }
    }

    #[test_log::test]
    fn shows_the_yt_dlp_that_runs_and_how_requests_sign_in() {
        let status = status(AuthMode::Anonymous);
        let html = html(&youtube_settings(&settings(&status)));

        assert!(html.contains(YOUTUBE_SETTINGS_ID), "{html}");
        assert!(html.contains("yt-dlp 2026.11.23"), "{html}");
        assert!(html.contains("JavaScript runtime: deno-2.5.6"), "{html}");
        assert!(html.contains("yt-dlp on the PATH: yt-dlp"), "{html}");
        assert!(html.contains("Signed in with: Anonymous"), "{html}");
        assert!(html.contains("encrypted on the server"), "{html}");
        for url in [
            YOUTUBE_AUTH_MODE_URL,
            YOUTUBE_PO_TOKEN_URL,
            YOUTUBE_PROVISIONING_URL,
        ] {
            assert!(html.contains(url), "{url}: {html}");
        }
        // Not managed: nothing to update, no upload without a file picker
        // (pasting works), and no sync without a provider
        assert!(!html.contains(YOUTUBE_UPDATE_URL), "{html}");
        assert!(!html.contains(YOUTUBE_COOKIES_FILE_URL), "{html}");
        assert!(html.contains(YOUTUBE_COOKIES_URL), "{html}");
        assert!(!html.contains("Account sync"), "{html}");
    }

    #[test_log::test]
    fn a_missing_or_outdated_yt_dlp_says_so() {
        let mut status = status(AuthMode::Anonymous);
        status.extractor = ExtractorStatus {
            name: "yt-dlp".to_string(),
            available: false,
            version: None,
            outdated: true,
            js_runtimes: Some(vec![]),
            error: Some("yt-dlp isn't installed".to_string()),
        };
        status.auth.credentials_encrypted = false;
        let html = html(&youtube_settings(&settings(&status)));

        assert!(html.contains("yt-dlp isn't available"), "{html}");
        assert!(html.contains("It looks outdated"), "{html}");
        assert!(html.contains("yt-dlp isn't installed"), "{html}");
        assert!(html.contains("No JavaScript runtime"), "{html}");
        assert!(html.contains("YOUTUBE_SECRET_KEY"), "{html}");
    }

    #[test_log::test]
    fn a_managed_yt_dlp_can_be_updated_now() {
        let mut status = status(AuthMode::Anonymous);
        let managed = YtDlpProvisioning::managed(ReleaseChannel::Nightly);
        status.provisioning = ProvisioningStatus {
            provisioning: managed.clone(),
            profile_setting: Some(managed),
            program: "/data/youtube/yt-dlp/nightly/yt-dlp".to_string(),
            managed: Some(ManagedInstall {
                channel: ReleaseChannel::Nightly,
                asset: "yt-dlp_linux".to_string(),
                sha256: "00".to_string(),
                version: Some("2026.12.01".to_string()),
                installed_at: 1_796_000_000,
                last_checked: 1_796_000_000,
            }),
            auto_updating: true,
        };
        let html = html(&youtube_settings(&settings(&status)));

        assert!(html.contains(YOUTUBE_UPDATE_URL), "{html}");
        assert!(html.contains("Update now"), "{html}");
        assert!(
            html.contains("Nightly channel, checked for updates"),
            "{html}"
        );
        assert!(html.contains("kept up to date"), "{html}");
        assert!(
            html.contains("Downloaded by MoosicBox: /data/youtube"),
            "{html}"
        );
        // The form shows the profile's own setting
        assert!(
            html.contains("<select name=\"kind\" sx-selected=\"MANAGED\""),
            "{html}"
        );
        assert!(
            html.contains("<select name=\"channel\" sx-selected=\"NIGHTLY\""),
            "{html}"
        );
    }

    #[test_log::test]
    fn each_auth_mode_offers_its_own_way_in() {
        let cookies = status(AuthMode::Cookies);
        let html_cookies = html(&youtube_settings(&YoutubeSettings {
            can_upload_cookies: true,
            ..settings(&cookies)
        }));
        assert!(
            html_cookies.contains(YOUTUBE_COOKIES_FILE_URL),
            "{html_cookies}"
        );
        assert!(
            html_cookies.contains("Upload cookies.txt"),
            "{html_cookies}"
        );
        assert!(!html_cookies.contains(YOUTUBE_BROWSER_COOKIES_URL));

        let browser = status(AuthMode::BrowserCookies);
        let html_browser = html(&youtube_settings(&YoutubeSettings {
            can_upload_cookies: true,
            ..settings(&browser)
        }));
        assert!(
            html_browser.contains(YOUTUBE_BROWSER_COOKIES_URL),
            "{html_browser}"
        );
        assert!(!html_browser.contains(YOUTUBE_COOKIES_FILE_URL));

        assert!(!html_browser.contains(YOUTUBE_COOKIES_URL));

        let oauth = status(AuthMode::OAuth);
        let html_oauth = html(&youtube_settings(&settings(&oauth)));
        assert!(
            html_oauth.contains("Age-restricted videos still need a browser"),
            "{html_oauth}"
        );
        assert!(
            html_oauth.contains("Signed in with: Sign in with your phone"),
            "{html_oauth}"
        );
        // Cookies can still replace the phone's sign-in
        assert!(html_oauth.contains(YOUTUBE_COOKIES_URL), "{html_oauth}");
        assert!(!html_oauth.contains("experimental"), "{html_oauth}");
    }

    #[test_log::test]
    fn the_sync_shows_when_it_ran_and_runs_now() {
        let status = status(AuthMode::Cookies);
        let signed_in = SyncStatus {
            signed_in: true,
            interval_secs: Some(7200),
            last_synced_at: Some(1_796_652_300),
        };
        let html_signed_in = html(&youtube_settings(&YoutubeSettings {
            sync: Some(&signed_in),
            message: Some("Synced 1 new video"),
            ..settings(&status)
        }));
        assert!(html_signed_in.contains("Account sync"), "{html_signed_in}");
        assert!(
            html_signed_in.contains("Last synced: December 07, 2026 14:05 UTC"),
            "{html_signed_in}"
        );
        assert!(
            html_signed_in.contains("Syncs every 2 hours"),
            "{html_signed_in}"
        );
        assert!(
            html_signed_in.contains(YOUTUBE_SYNC_URL),
            "{html_signed_in}"
        );
        assert!(
            html_signed_in.contains("Synced 1 new video"),
            "{html_signed_in}"
        );

        let anonymous = SyncStatus::default();
        let html_anonymous = html(&youtube_settings(&YoutubeSettings {
            sync: Some(&anonymous),
            error: Some("It failed"),
            ..settings(&status)
        }));
        assert!(
            html_anonymous.contains("Sign in with cookies"),
            "{html_anonymous}"
        );
        assert!(
            !html_anonymous.contains(YOUTUBE_SYNC_URL),
            "{html_anonymous}"
        );
        assert!(html_anonymous.contains("It failed"), "{html_anonymous}");
    }

    #[test_log::test]
    fn sync_intervals_and_timestamps_read_naturally() {
        assert_eq!(sync_interval(None), "only when asked");
        assert_eq!(sync_interval(Some(3600)), "every hour");
        assert_eq!(sync_interval(Some(86_400)), "every 24 hours");
        assert_eq!(sync_interval(Some(900)), "every 15 minutes");
        assert_eq!(sync_interval(Some(301)), "every 301 seconds");
        assert_eq!(format_timestamp(0), "January 01, 1970 00:00 UTC");
        assert_eq!(format_timestamp(u64::MAX), "n/a");
    }

    #[test_log::test]
    fn reports_what_a_sync_and_an_update_did() {
        let counts = |added, removed, failed| SyncCounts {
            seen: 10,
            added,
            removed,
            failed,
        };
        let report = SyncReport {
            videos: counts(3, 1, 0),
            channels: counts(1, 0, 2),
            playlists: counts(0, 0, 0),
            synced_at: 0,
        };
        assert_eq!(
            sync_report_message(&report),
            "Synced 3 new videos, 1 new channel and no new playlists; removed 1 the account dropped; 2 couldn't be added"
        );
        assert_eq!(
            sync_report_message(&SyncReport::default()),
            "Synced no new videos, no new channels and no new playlists"
        );

        let install = ManagedInstall {
            channel: ReleaseChannel::Stable,
            asset: "yt-dlp_linux".to_string(),
            sha256: "00".to_string(),
            version: Some("2026.12.01".to_string()),
            installed_at: 0,
            last_checked: 0,
        };
        assert_eq!(
            update_outcome_message(&UpdateOutcome::UpToDate {
                install: install.clone()
            }),
            "yt-dlp 2026.12.01 is up to date"
        );
        assert_eq!(
            update_outcome_message(&UpdateOutcome::Installed {
                install: install.clone()
            }),
            "Installed yt-dlp 2026.12.01"
        );
        assert_eq!(
            update_outcome_message(&UpdateOutcome::Updated {
                previous: Some("2026.11.23".to_string()),
                install,
            }),
            "Updated yt-dlp from 2026.11.23 to 2026.12.01"
        );
    }

    #[test_log::test]
    fn the_auth_mode_form_sets_or_clears_the_mode() {
        assert_eq!(
            auth_mode_from_form(&form(&[("mode", "COOKIES")])),
            Ok(Some(AuthMode::Cookies))
        );
        assert_eq!(
            auth_mode_from_form(&form(&[("mode", "OAUTH")])),
            Ok(Some(AuthMode::OAuth))
        );
        assert_eq!(auth_mode_from_form(&form(&[("mode", "")])), Ok(None));
        assert_eq!(auth_mode_from_form(&form(&[])), Ok(None));
        assert_eq!(
            auth_mode_from_form(&form(&[("mode", "PASSWORD")])),
            Err(FormError::Unknown("an auth mode"))
        );
    }

    #[test_log::test]
    fn the_browser_form_names_a_browser_profile() {
        assert_eq!(
            browser_cookies_from_form(&form(&[("browser", " firefox ")]))
                .unwrap()
                .to_string(),
            "firefox"
        );
        assert_eq!(
            browser_cookies_from_form(&form(&[("browser", "")])),
            Err(FormError::Missing("a browser"))
        );
        assert!(matches!(
            browser_cookies_from_form(&form(&[("browser", "+gnomekeyring")])),
            Err(FormError::Invalid(_))
        ));
    }

    #[test_log::test]
    fn the_use_browser_form_names_a_browser_and_where_it_is() {
        assert_eq!(
            use_browser_from_form(&form(&[
                ("browser", "chromium:Profile 1"),
                ("location", "THIS_COMPUTER"),
            ])),
            Ok((
                "chromium:Profile 1".parse().unwrap(),
                BrowserLocation::ThisComputer
            ))
        );
        assert_eq!(
            use_browser_from_form(&form(&[("browser", "firefox"), ("location", "SERVER")]))
                .unwrap()
                .1,
            BrowserLocation::Server
        );
        assert_eq!(
            use_browser_from_form(&form(&[("browser", "firefox"), ("location", "MARS")])),
            Err(FormError::Unknown("where the browser is"))
        );
        assert_eq!(
            use_browser_from_form(&form(&[("location", "SERVER")])),
            Err(FormError::Missing("a browser"))
        );
    }

    fn detected(label: &str, browser: &str, login: BrowserLogin) -> DetectedBrowser {
        DetectedBrowser {
            browser: browser.parse().unwrap(),
            browser_name: label.to_string(),
            profile_name: Some("Default".to_string()),
            login,
        }
    }

    #[test_log::test]
    fn detected_browsers_are_listed_with_a_button_for_the_signed_in_ones() {
        let status = status(AuthMode::Anonymous);
        // Before a search: only the button
        let html_before = html(&youtube_settings(&settings(&status)));
        assert!(
            html_before.contains(YOUTUBE_DETECT_BROWSERS_URL),
            "{html_before}"
        );
        assert!(
            html_before.contains("Find signed-in browsers"),
            "{html_before}"
        );
        assert!(
            !html_before.contains(YOUTUBE_USE_BROWSER_URL),
            "{html_before}"
        );

        let browsers = [
            detected(
                "Firefox",
                "firefox:/home/me/.mozilla/firefox/abc.default",
                BrowserLogin::SignedIn {
                    account: Some(YoutubeAccount {
                        name: Some("Me".to_string()),
                        handle: Some("@me".to_string()),
                        photo_url: None,
                    }),
                },
            ),
            detected(
                "Chromium",
                "chromium:Default",
                BrowserLogin::SignedOut {
                    reason: SignedOutReason::SessionExpired,
                },
            ),
            detected(
                "Google Chrome",
                "chrome:Default",
                BrowserLogin::Unreadable {
                    reason: UnreadableReason::AppBoundEncryption,
                    message: "12 of its cookies couldn't be decrypted".to_string(),
                },
            ),
        ];
        let html_found = html(&youtube_settings(&YoutubeSettings {
            browsers: Some(DetectedBrowsers {
                location: BrowserLocation::ThisComputer,
                browsers: &browsers,
            }),
            ..settings(&status)
        }));
        assert!(
            html_found.contains("Browsers on this computer"),
            "{html_found}"
        );
        assert!(html_found.contains("Firefox (Default)"), "{html_found}");
        assert!(html_found.contains("Signed in as @me"), "{html_found}");
        assert!(
            html_found.contains("Its YouTube sign-in expired"),
            "{html_found}"
        );
        // Unreadable browsers are listed with why, not hidden
        assert!(html_found.contains("app-bound encryption"), "{html_found}");
        assert!(
            html_found.contains("12 of its cookies couldn't be decrypted"),
            "{html_found}"
        );
        // Only the signed-in one can be used, and the form says where it is
        assert_eq!(
            html_found.matches(YOUTUBE_USE_BROWSER_URL).count(),
            1,
            "{html_found}"
        );
        assert!(
            html_found.contains("value=\"firefox:/home/me/.mozilla/firefox/abc.default\""),
            "{html_found}"
        );
        assert!(
            html_found.contains("value=\"THIS_COMPUTER\""),
            "{html_found}"
        );

        let html_none = html(&youtube_settings(&YoutubeSettings {
            browsers: Some(DetectedBrowsers {
                location: BrowserLocation::Server,
                browsers: &[],
            }),
            ..settings(&status)
        }));
        assert!(
            html_none.contains("Browsers on the server's computer"),
            "{html_none}"
        );
        assert!(html_none.contains("No browsers were found."), "{html_none}");
    }

    #[test_log::test]
    fn the_cookies_form_pastes_a_jar() {
        assert_eq!(
            cookies_from_form(&form(&[(
                "cookies",
                "# Netscape HTTP Cookie File\n.youtube.com\n"
            )])),
            Ok("# Netscape HTTP Cookie File\n.youtube.com".to_string())
        );
        assert_eq!(
            cookies_from_form(&form(&[("cookies", "  \n")])),
            Err(FormError::Missing("a cookies.txt"))
        );
        assert_eq!(
            cookies_from_form(&form(&[])),
            Err(FormError::Missing("a cookies.txt"))
        );
    }

    #[test_log::test]
    fn the_po_token_form_sets_or_clears_the_token() {
        assert_eq!(po_token_from_form(&form(&[("kind", "")])), Ok(None));
        assert_eq!(
            po_token_from_form(&form(&[("kind", "NONE"), ("value", "ignored")])),
            Ok(Some(PoTokenConfig::None))
        );
        assert_eq!(
            po_token_from_form(&form(&[("kind", "STATIC"), ("value", "tok")])),
            Ok(Some(PoTokenConfig::Static("tok".to_string())))
        );
        assert_eq!(
            po_token_from_form(&form(&[
                ("kind", "PROVIDER_URL"),
                ("value", "http://127.0.0.1:4416")
            ])),
            Ok(Some(PoTokenConfig::ProviderUrl(
                "http://127.0.0.1:4416".parse().unwrap()
            )))
        );
        assert_eq!(
            po_token_from_form(&form(&[("kind", "STATIC")])),
            Err(FormError::Missing("a token"))
        );
        assert_eq!(
            po_token_from_form(&form(&[("kind", "PROVIDER_URL"), ("value", " ")])),
            Err(FormError::Missing("a provider URL"))
        );
        assert!(matches!(
            po_token_from_form(&form(&[("kind", "PROVIDER_URL"), ("value", "ftp://x")])),
            Err(FormError::Invalid(_))
        ));
        assert_eq!(
            po_token_from_form(&form(&[("kind", "MAGIC")])),
            Err(FormError::Unknown("a PO token setting"))
        );
    }

    #[test_log::test]
    fn the_provisioning_form_says_where_yt_dlp_comes_from() {
        assert_eq!(provisioning_from_form(&form(&[("kind", "")])), Ok(None));
        assert_eq!(
            provisioning_from_form(&form(&[("kind", "SYSTEM"), ("path", "/ignored")])),
            Ok(Some(YtDlpProvisioning::System))
        );
        assert_eq!(
            provisioning_from_form(&form(&[("kind", "PATH"), ("path", "/opt/yt-dlp")])),
            Ok(Some(YtDlpProvisioning::Path {
                path: PathBuf::from("/opt/yt-dlp")
            }))
        );
        assert_eq!(
            provisioning_from_form(&form(&[("kind", "PATH"), ("path", "")])),
            Err(FormError::Missing("a path"))
        );
        assert_eq!(
            provisioning_from_form(&form(&[
                ("kind", "MANAGED"),
                ("channel", "NIGHTLY"),
                ("autoUpdate", "false")
            ])),
            Ok(Some(YtDlpProvisioning::Managed {
                channel: ReleaseChannel::Nightly,
                auto_update: false,
                update_interval: moosicbox_youtube_models::ytdlp::DEFAULT_UPDATE_INTERVAL,
            }))
        );
        assert_eq!(
            provisioning_from_form(&form(&[("kind", "MANAGED")])),
            Ok(Some(YtDlpProvisioning::managed(ReleaseChannel::Stable)))
        );
        assert_eq!(
            provisioning_from_form(&form(&[("kind", "MANAGED"), ("channel", "BETA")])),
            Err(FormError::Unknown("a release channel"))
        );
        assert_eq!(
            provisioning_from_form(&form(&[("kind", "CURL")])),
            Err(FormError::Unknown("where yt-dlp comes from"))
        );
    }

    #[test_log::test]
    fn the_cookie_kind_doesnt_change_what_is_shown() {
        let mut status = status(AuthMode::Cookies);
        status.auth.cookies = Some(CookieKind::Netscape);
        status.auth.cookies_active = true;
        let html = html(&youtube_settings(&settings(&status)));
        assert!(
            html.contains("Signed in with: Cookies (a cookies.txt)"),
            "{html}"
        );
    }
}
