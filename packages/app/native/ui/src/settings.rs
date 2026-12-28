//! Settings and configuration UI components.
//!
//! This module provides UI templates for managing application settings including
//! server connections, download locations, scan paths, and music API authentication.

#![allow(clippy::module_name_repetitions)]

use std::collections::BTreeMap;

use hyperchad::{
    actions::ActionType,
    template::{Containers, container},
    transformer::models::Selector,
};
use moosicbox_app_models::{
    AccountDetails, AuthMethod, Connection, ConnectionStatus, DownloadSettings, MusicApiSettings,
    ScanSettings, ServerSelection, TunnelSettings,
};
use moosicbox_auth_models::DeviceRights;
use moosicbox_scan_models::api::{ApiScanIssues, ApiScanPathEstimate, ApiScanPathRemoval};
use strum::{AsRefStr, EnumString};

use crate::{
    formatting::{classify_name, format_sample_rate},
    page,
    state::State,
};

/// Renders the settings page content.
///
/// Displays forms for managing this device's name, server connections,
/// download settings, scan settings, and music API authentication, and
/// which `version` of the app this is. The server's settings only show on a
/// device with full rights.
#[must_use]
pub fn settings_page_content(
    device_name: &str,
    connections: &Connections<'_>,
    music_api_settings: &[MusicApiSettings],
    version: &str,
) -> Containers {
    let server_settings = crate::rights::current() == DeviceRights::Full;

    container! {
        div padding=20 gap=10 {
            // Gapless, so the prompt takes no room until it's shown
            div {
                (crate::profile::profile_prompt_loader())
                section align-items=start {
                    div gap=16 width=100% {
                        form
                            hx-post="/settings/connection-name"
                            width=100%
                            max-width=560
                            direction=row
                            align-items=end
                            gap=8
                        {
                            div flex=1 {
                                (labeled("Name", &container! {
                                    input type=text name="name" value=(device_name) width=100%;
                                }))
                            }
                            button
                                type=submit
                                border-radius=5
                                background=#26292b
                                border="1, #3a3d40"
                                padding-x=10
                                padding-y=5
                            {
                                "Save"
                            }
                        }

                        div width=100% text-align=start {
                            h2 { "Connections" }
                        }

                        (connections_content(connections))

                        div
                            direction=row
                            justify-content=start
                            width=100%
                            gap=5
                        {
                            button
                                border-radius=5
                                background=#26292b
                                border="1, #3a3d40"
                                padding-x=10
                                padding-y=5
                                hx-post="/settings/new-connection"
                                hx-target=(Selector::Id(CONNECTIONS_ID.to_string()))
                            {
                                "New Connection"
                            }
                        }
                    }
                }
            }

            section hx-get="/settings/app" hx-trigger="load" {
                div #settings-app-section {}
            }

            @if server_settings {
                section hx-get="/settings/download-settings" hx-trigger="load" {
                    div #settings-download-settings-section {}
                }

                section hx-get="/settings/scan-settings" hx-trigger="load" {
                    div #settings-scan-settings-section {}
                }

                section hx-get=(TUNNEL_ROUTE) hx-trigger="load" {
                    div id=(TUNNEL_SETTINGS_ID) {}
                }
            }

            section {
                (crate::devices::devices_section_loader())
            }

            @if server_settings {
                section {
                    (music_api_settings_loader(music_api_settings))
                }

                (hidden_items())

                section {
                    (crate::backups::backups_section_loader())
                }

                section hx-get=(SERVER_DATA_ROUTE) hx-trigger="load" {
                    div id=(SERVER_DATA_ID) {}
                }
            }

            (reset())
            (about(version))
        }
    }
}

/// Renders a link to the hidden artists, albums and tracks.
fn hidden_items() -> Containers {
    container! {
        section #settings-hidden gap=10 {
            h2 { "Hidden" }
            div color=#aaa {
                "Artists, albums and tracks you hide stay out of your library, search and shuffle. The music files of what you remove from your library are listed there too, to let back in."
            }
            div direction=row {
                anchor
                    href=(crate::hidden::HIDDEN_ROUTE)
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    "See hidden items"
                }
            }
        }
    }
}

/// Where the settings ask to reset the app, and reset it.
pub const RESET_ROUTE: &str = "/settings/reset";

/// Renders a way to reset the app to how it was when first installed, which
/// asks first.
fn reset() -> Containers {
    container! {
        section #settings-reset gap=10 {
            h2 { "Reset" }
            div color=#aaa {
                "Forget your server connections and this app's settings, and set the app up again. Nothing on your servers changes."
            }
            div direction=row {
                (settings_danger_button("Reset the app…", RESET_ROUTE))
            }
        }
    }
}

/// Where the settings show what of the server's data can be cleared, ask
/// whether to clear some, and clear it.
pub const SERVER_DATA_ROUTE: &str = "/settings/server-data";

/// DOM element ID for the server data section.
pub const SERVER_DATA_ID: &str = "settings-server-data";

/// Something of the server's that the settings can clear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerData {
    /// Everything in the library: the artists, albums and tracks that were
    /// scanned or added from a music service.
    Library,
    /// The downloads that finished, failed or were cancelled.
    DownloadHistory,
    /// A profile other than the one in use, with its library and settings.
    Profile(String),
}

impl ServerData {
    /// Reads which data a request to [`SERVER_DATA_ROUTE`] is about from its
    /// `clear` and `profile` query values, or `None` if it isn't about any.
    #[must_use]
    pub fn from_query(clear: Option<&str>, profile: Option<&str>) -> Option<Self> {
        match (clear?, profile) {
            ("library", _) => Some(Self::Library),
            ("download-history", _) => Some(Self::DownloadHistory),
            ("profile", Some(profile)) => Some(Self::Profile(profile.to_string())),
            _ => None,
        }
    }

    /// Where to ask whether to clear this, and clear it.
    #[must_use]
    pub fn route(&self) -> String {
        match self {
            Self::Library => format!("{SERVER_DATA_ROUTE}?clear=library"),
            Self::DownloadHistory => format!("{SERVER_DATA_ROUTE}?clear=download-history"),
            Self::Profile(profile) => format!(
                "{SERVER_DATA_ROUTE}?clear=profile&profile={}",
                crate::albums::encode_query_value(profile)
            ),
        }
    }
}

/// Renders what of the server's data can be cleared, each of which asks first.
///
/// That's the library, the download history, and the server's profiles other
/// than the `active` one. `profiles` is all of them, or `None` where they
/// aren't known. `done` says what was just cleared.
#[must_use]
pub fn server_data_content(
    active: &str,
    profiles: Option<&[String]>,
    done: Option<&str>,
) -> Containers {
    let others = profiles.map(|profiles| {
        profiles
            .iter()
            .filter(|profile| *profile != active)
            .collect::<Vec<_>>()
    });

    container! {
        div id=(SERVER_DATA_ID) gap=10 {
            h2 { "Server Data" }
            div color=#aaa {
                "Clear what the server keeps for the profile " (active) ". Each asks first, and none of it can be undone."
            }
            @if let Some(done) = done {
                div color=#8c8 { (done) }
            }
            (server_data_row(
                "Library",
                "The artists, albums and tracks that were scanned or added from a music service. Scanning again brings back what's in your scan paths.",
                "Clear the library…",
                &ServerData::Library,
            ))
            (server_data_row(
                "Download history",
                "The downloads that finished, failed or were cancelled. The downloaded files stay.",
                "Clear download history…",
                &ServerData::DownloadHistory,
            ))
            h3 { "Other profiles" }
            @if let Some(others) = &others {
                @if others.is_empty() {
                    div color=#888 { "There are no other profiles. The one in use can't be deleted." }
                }
                @for profile in others {
                    (server_data_row(
                        profile,
                        "Its library, playlists, downloads and settings.",
                        "Delete…",
                        &ServerData::Profile((*profile).clone()),
                    ))
                }
            } @else {
                div color=#888 { "Couldn't get the server's profiles." }
            }
        }
    }
}

/// Renders one thing of the server's that can be cleared: its `name`, what
/// clearing it means, and a button labelled `action` that asks first.
fn server_data_row(name: &str, description: &str, action: &str, data: &ServerData) -> Containers {
    container! {
        div direction=row gap=10 align-items=center {
            div gap=2 flex=1 {
                div { (name) }
                div color=#888 { (description) }
            }
            (settings_danger_button(action, &data.route()))
        }
    }
}

/// Renders the dialog that asks whether to clear `data` on the server.
#[must_use]
pub fn confirm_clear_server_data(data: &ServerData) -> Containers {
    let (question, details, choice) = match data {
        ServerData::Library => (
            "Clear the library?".to_string(),
            "This deletes every artist, album and track in the server's library, including what you added from music services. Your music files, scan paths, playlists and liked tracks stay, and scanning again brings back what's in your scan paths.".to_string(),
            "Clear",
        ),
        ServerData::DownloadHistory => (
            "Clear the download history?".to_string(),
            "This forgets the downloads that finished, failed or were cancelled. The downloaded files stay, as do downloads still to come.".to_string(),
            "Clear",
        ),
        ServerData::Profile(profile) => (
            format!("Delete the profile {profile}?"),
            format!("This deletes {profile} from the server, with its library, playlists, downloads and settings. Apps using it will need to choose another profile. Your music files stay."),
            "Delete",
        ),
    };

    crate::confirm_dialog_with_details(
        &question,
        &details,
        vec![
            crate::DialogChoice::Dismiss("Cancel"),
            crate::DialogChoice::Delete(choice, data.route()),
        ],
    )
}

/// Renders the dialog that asks whether to reset the app, which then starts
/// setup again.
#[must_use]
pub fn confirm_reset() -> Containers {
    crate::confirm_dialog_with_details(
        "Reset the app?",
        "This forgets your server connections and this app's settings, then starts setup again. Your servers, their music, and your music service sign-ins aren't affected.",
        vec![
            crate::DialogChoice::Dismiss("Cancel"),
            crate::DialogChoice::DeleteThenGo("Reset", RESET_ROUTE.to_string(), "/setup"),
        ],
    )
}

/// `MoosicBox`'s website.
pub const WEBSITE_URL: &str = "https://moosicbox.com";
/// Where to report a problem with `MoosicBox`.
pub const ISSUES_URL: &str = "https://github.com/MoosicBox/MoosicBox/issues";

/// Renders which `version` of the app this is, and where to learn more
/// about `MoosicBox` or report a problem. The links open in the browser.
fn about(version: &str) -> Containers {
    container! {
        section #settings-about gap=10 {
            h2 { "About" }
            div #app-version { "Version " (version) }
            div direction=row gap=5 {
                "Website:"
                anchor href=(WEBSITE_URL) target="_blank" color=#8af { (WEBSITE_URL) }
            }
            div direction=row gap=5 {
                "Found a problem?"
                anchor href=(ISSUES_URL) target="_blank" color=#8af { "Report it" }
            }
        }
    }
}

/// Renders placeholders that reload the settings sections from the server.
///
/// For when the server's answers change, such as after choosing a profile.
/// Where those sections aren't shown, the placeholders don't apply.
#[must_use]
pub fn reload_server_sections() -> Containers {
    container! {
        div #settings-scan-settings-section hx-get="/settings/scan-settings" hx-trigger="load" {}
        (music_api_settings_loader(&[]))
        (crate::backups::backups_section_loader())
        div id=(SERVER_DATA_ID) hx-get=(SERVER_DATA_ROUTE) hx-trigger="load" {}
    }
}

/// DOM element ID for the app settings section.
pub const APP_SETTINGS_ID: &str = "settings-app-section";

/// Renders the settings for the app itself. `close_to_tray` is `None`
/// where there's no system tray. `autoplay_related` is whether related
/// videos play when the queue ends on a video.
#[must_use]
pub fn app_settings_content(
    close_to_tray: Option<bool>,
    show_all_audio_outputs: bool,
    autoplay_related: bool,
) -> Containers {
    container! {
        div id=(APP_SETTINGS_ID) gap=10 {
            h2 { "App" }
            @if let Some(close_to_tray) = close_to_tray {
                (setting_switch(
                    "Keep running in the system tray when the window closes",
                    APP_SETTINGS_ROUTE,
                    "closeToTray",
                    close_to_tray,
                ))
            }
            (setting_switch(
                "Show all of this computer's audio outputs, including aliases of the same device",
                APP_SETTINGS_ROUTE,
                "showAllAudioOutputs",
                show_all_audio_outputs,
            ))
            (crate::video_page::autoplay_related_switch(autoplay_related))
            (navigation_side_choice())
        }
    }
}

/// Renders the choice of the side the navigation opens from on narrow
/// screens. The chosen side follows the UI state, so it shows at once.
fn navigation_side_choice() -> Containers {
    use hyperchad::template::if_ui_state;
    use moosicbox_app_models::NavigationSide;

    // Left is chosen until right is
    let option = |side: NavigationSide, label: &str| {
        let (on, off) = ("#2a5", "#111");
        let (right, left) = if side == NavigationSide::Right {
            (on, off)
        } else {
            (off, on)
        };
        container! {
            button
                hx-post={(crate::NAVIGATION_SETTINGS_ROUTE)"?side="(side.ui_state())}
                fx-click=(ActionType::set_ui_state(crate::NAVIGATION_SIDE_STATE, side.ui_state()))
                border-radius=5
                background=(if_ui_state(crate::NAVIGATION_SIDE_STATE, NavigationSide::Right.ui_state())
                    .then::<hyperchad::color::Color>(right)
                    .or_else(left))
                border="2, #222"
                padding-x=10
                padding-y=5
            {
                (label)
            }
        }
    };
    container! {
        div direction=row gap=10 align-items=center {
            div { "Open the menu on small screens from the" }
            div direction=row gap=6 {
                (option(NavigationSide::Left, "Left"))
                (option(NavigationSide::Right, "Right"))
            }
        }
    }
}

/// Where the app's own settings are shown and changed.
const APP_SETTINGS_ROUTE: &str = "/settings/app";

/// Renders an on/off switch for the setting `name`, which posts the other
/// value to `route` as `name`.
pub(crate) fn setting_switch(label: &str, route: &str, name: &str, on: bool) -> Containers {
    container! {
        div direction=row gap=10 align-items=center {
            div { (label) }
            button
                .also-shows
                hx-post={(route)"?"(name)"="(!on)}
                border-radius=5
                background=(if on { "#2a5" } else { "#111" })
                border="2, #222"
                padding-x=10
                padding-y=5
            {
                (if on { "On" } else { "Off" })
            }
        }
    }
}

/// Renders the scan settings section content.
///
/// Displays the list of configured scan paths with delete controls, a
/// switch for scanning folders again when their files change where the
/// server has it, and the files scans left out, `issues`, if there are any.
#[must_use]
pub fn scan_settings_content(
    scan_settings: &ScanSettings,
    issues: &ApiScanIssues,
    can_pick: bool,
) -> Containers {
    container! {
        div #settings-scan-settings-section {
            h2 { "Scan Settings" }
            h3 { "Scan paths:" }
            @if scan_settings.scan_paths.is_empty() {
                "No scan paths"
            } @else {
                ul {
                    @for path in &scan_settings.scan_paths {
                        li {
                            (path)
                            form hx-delete=(SCAN_PATH_ROUTE) {
                                input type=hidden name="path" value=(path);
                                button
                                    type=submit
                                    border-radius=5
                                    background=#26292b
                                    border="1, #3a3d40"
                                    padding-x=10
                                    padding-y=5
                                {
                                    "Delete"
                                }
                            }
                        }
                    }
                }
            }
            (add_path_form(&AddPath {
                route: SCAN_PATH_ROUTE,
                pick_route: can_pick.then_some("/settings/scan/pick-folder"),
                name: "path",
                placeholder: "/path/to/music",
                label: "Add folder",
            }))
            @if let Some(on) = scan_settings.auto_scan {
                (setting_switch(
                    "Scan folders again when their files change",
                    AUTO_SCAN_ROUTE,
                    "autoScan",
                    on,
                ))
            }
            @if !issues.issues.is_empty() {
                h3 { "Left out of the library:" }
                ul {
                    @for issue in &issues.issues {
                        li {
                            (issue.path)
                            div color=#888 { (issue.reason) }
                        }
                    }
                }
                @if issues.total > issues.issues.len() as u64 {
                    (format!("and {} more", issues.total - issues.issues.len() as u64))
                }
            }
        }
    }
}

/// The most files scans left out that the scan settings list.
pub const MAX_SCAN_ISSUES: usize = 50;

/// Where scan paths are added and deleted.
pub const SCAN_PATH_ROUTE: &str = "/settings/scan/scan-path";

/// Where whether folders are scanned again when their files change is
/// changed.
pub const AUTO_SCAN_ROUTE: &str = "/settings/scan/auto-scan";

/// Where the tunnel settings are shown, turned on and off, and given
/// another tunnel server.
pub const TUNNEL_ROUTE: &str = "/settings/tunnel";

/// DOM element ID for the tunnel settings section.
pub const TUNNEL_SETTINGS_ID: &str = "settings-tunnel-section";

/// Renders the tunnel settings section.
///
/// Shows what the server's tunnel is doing, a switch to turn it on and off,
/// and the tunnel server it uses, which can be changed. `tunnel` is `None`
/// for a server without a tunnel, which shows nothing. `error` says why the
/// last change didn't work.
#[must_use]
pub fn tunnel_settings_content(tunnel: Option<&TunnelSettings>, error: Option<&str>) -> Containers {
    container! {
        div id=(TUNNEL_SETTINGS_ID) gap=10 {
            @if let Some(tunnel) = tunnel {
                h2 { "Tunnel" }
                div color=#aaa {
                    "The tunnel lets your apps reach this server from anywhere through a tunnel server, without opening ports on your network."
                }
                div { "Status: " (tunnel_status(tunnel)) }
                (setting_switch("Use the tunnel", TUNNEL_ROUTE, "enabled", tunnel.enabled))
                form hx-post=(TUNNEL_ROUTE) direction=row gap=5 align-items=center {
                    div { "Tunnel server:" }
                    input
                        type=text
                        name="url"
                        value=(tunnel.server_url.as_deref().unwrap_or_default())
                        placeholder="wss://tunnel.example.com/ws"
                        flex=1;
                    (settings_button("Save", None))
                }
                @if let Some(error) = error {
                    div color=#c66 { (error) }
                }
            }
        }
    }
}

/// Says what the tunnel is doing, in a few words.
fn tunnel_status(tunnel: &TunnelSettings) -> String {
    match tunnel {
        TunnelSettings { enabled: false, .. } => "Off".to_string(),
        TunnelSettings {
            configured: false,
            server_url: None,
            ..
        } => "No tunnel server is set".to_string(),
        TunnelSettings {
            configured: false, ..
        } => "Can't reach the tunnel server".to_string(),
        TunnelSettings {
            connected: false, ..
        } => "Connecting…".to_string(),
        TunnelSettings {
            remote_client_count: Some(1),
            ..
        } => "Connected, with 1 app using it".to_string(),
        TunnelSettings {
            remote_client_count: Some(count),
            ..
        } => format!("Connected, with {count} apps using it"),
        TunnelSettings {
            remote_client_count: None,
            ..
        } => "Connected".to_string(),
    }
}

/// Renders the dialog that asks whether to add the music folder at `path`
/// anyway, now that counting it showed it's very large.
#[must_use]
pub fn confirm_large_scan_path(path: &str, estimate: &ApiScanPathEstimate) -> Containers {
    let size = crate::formatting::format_size(estimate.bytes);
    let holds = if estimate.complete {
        format!("{} files ({size})", estimate.files)
    } else {
        format!("more than {} files ({size} counted so far)", estimate.files)
    };

    crate::confirm_dialog_with_details(
        "This folder is very large",
        &format!(
            "{path} holds {holds}, {} of them music. Scanning it could take a long time and add files you didn't mean to. Choosing just the folder your music is in is usually better.",
            estimate.music_files,
        ),
        vec![
            crate::DialogChoice::Dismiss("Cancel"),
            crate::DialogChoice::Post(
                "Add anyway",
                format!(
                    "{SCAN_PATH_ROUTE}?path={}&confirmed=true",
                    crate::albums::encode_query_value(path)
                ),
            ),
        ],
    )
}

/// Renders the dialog that asks whether to delete the scan path at `path`,
/// saying what happens to its tracks. `removal` is `None` when the server
/// doesn't say, such as an older one.
#[must_use]
pub fn confirm_delete_scan_path(path: &str, removal: Option<&ApiScanPathRemoval>) -> Containers {
    let what_happens = match removal {
        Some(ApiScanPathRemoval { tracks: 0, .. }) => {
            "No tracks leave the library with it.".to_string()
        }
        Some(ApiScanPathRemoval {
            tracks,
            purge_after_days,
        }) => {
            let leaves = if *tracks == 1 { "leaves" } else { "leave" };
            let tracks = crate::formatting::counted(*tracks, "track", "tracks");
            let purged = match purge_after_days {
                0 => "They're back once you add the folder again.".to_string(),
                days => format!(
                    "Unless you add the folder again within {}, they're deleted from the library for good, along with their likes and places in playlists.",
                    crate::formatting::counted(u64::from(*days), "day", "days"),
                ),
            };
            format!("{tracks} {leaves} the library now. {purged}")
        }
        None => "Its tracks may leave the library, and later be deleted from it along with their likes and places in playlists.".to_string(),
    };

    crate::confirm_dialog_with_details(
        "Delete this scan path?",
        &format!(
            "MoosicBox won't scan {path} any more. {what_happens} The music files stay on disk."
        ),
        vec![
            crate::DialogChoice::Dismiss("Cancel"),
            crate::DialogChoice::Delete(
                "Delete",
                format!(
                    "{SCAN_PATH_ROUTE}?path={}&confirmed=true",
                    crate::albums::encode_query_value(path)
                ),
            ),
        ],
    )
}

/// A form that adds a path to a settings list, typed in or, where the host
/// has one, chosen with the system folder picker.
struct AddPath<'a> {
    route: &'a str,
    pick_route: Option<&'a str>,
    name: &'a str,
    placeholder: &'a str,
    label: &'a str,
}

/// Renders a form that adds a path to a settings list.
fn add_path_form(add: &AddPath<'_>) -> Containers {
    container! {
        form hx-post=(add.route) direction=row gap=5 padding-top=10 {
            input type=text name=(add.name) placeholder=(add.placeholder) flex=1;
            (settings_button(add.label, None))
            @if let Some(pick_route) = add.pick_route {
                (settings_button("Choose folder…", Some(pick_route)))
            }
        }
    }
}

/// Renders a settings button: a submit button, or one that posts to
/// `route`.
pub(crate) fn settings_button(label: &str, route: Option<&str>) -> Containers {
    route.map_or_else(
        || {
            container! {
                button
                    type=submit
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    (label)
                }
            }
        },
        |route| {
            container! {
                button
                    type=button
                    hx-post=(route)
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    (label)
                }
            }
        },
    )
}

/// Renders a settings button that sends `DELETE` to `route`, for stopping
/// or turning down something that's waiting, such as a pairing.
pub(crate) fn settings_delete_button(label: &str, route: &str) -> Containers {
    container! {
        button
            type=button
            hx-delete=(route)
            border-radius=5
            background=#26292b
            border="1, #3a3d40"
            padding-x=10
            padding-y=5
        {
            (label)
        }
    }
}

/// Renders a settings button for something that can't be taken back, such
/// as deleting or resetting, which gets `route` to ask first.
pub(crate) fn settings_danger_button(label: &str, route: &str) -> Containers {
    container! {
        button
            type=button
            hx-get=(route)
            border-radius=5
            background=#111
            border="2, #722"
            padding-x=10
            padding-y=5
        {
            (label)
        }
    }
}

/// Renders the download settings section content.
///
/// Displays configured download locations with controls to delete or set as default.
#[must_use]
pub fn download_settings_content(
    download_settings: &DownloadSettings,
    can_pick: bool,
) -> Containers {
    container! {
        div #settings-download-settings-section {
            h2 { "Download Settings" }
            h3 { "Download locations:" }
            @if download_settings.download_locations.is_empty() {
                "No download locations"
            } @else {
                ul {
                    @for (_id, location) in &download_settings.download_locations {
                        @let is_default = download_settings.default_download_location.as_ref().is_some_and(|x| x == location);

                        li {
                            (location)
                            form hx-delete="/settings/downloads/download-location" {
                                input type=hidden name="location" value=(location);
                                button
                                    type=submit
                                    border-radius=5
                                    background=#26292b
                                    border="1, #3a3d40"
                                    padding-x=10
                                    padding-y=5
                                {
                                    "Delete"
                                }
                            }
                            @if !is_default {
                                form hx-post="/settings/downloads/default-download-location" {
                                    input type=hidden name="location" value=(location);
                                    button
                                        type=submit
                                        border-radius=5
                                        background=#26292b
                                        border="1, #3a3d40"
                                        padding-x=10
                                        padding-y=5
                                    {
                                        "Set as default"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            (add_path_form(&AddPath {
                route: "/settings/downloads/download-location",
                pick_route: can_pick.then_some("/settings/downloads/pick-location"),
                name: "location",
                placeholder: "/path/to/downloads",
                label: "Add location",
            }))
            @if let Some(on) = download_settings.download_album_cover {
                (setting_switch(
                    "Download album covers",
                    DOWNLOAD_COVERS_ROUTE,
                    "downloadAlbumCover",
                    on,
                ))
            }
            @if let Some(on) = download_settings.download_artist_cover {
                (setting_switch(
                    "Download artist pictures",
                    DOWNLOAD_COVERS_ROUTE,
                    "downloadArtistCover",
                    on,
                ))
            }
        }
    }
}

/// Where whether downloads include covers is changed.
pub const DOWNLOAD_COVERS_ROUTE: &str = "/settings/downloads/covers";

/// Renders the music API settings section.
///
/// Displays all configured music API services with their authentication and scan settings.
#[must_use]
pub fn music_api_settings_section(
    settings: &[MusicApiSettings],
    error: Option<&str>,
) -> Containers {
    music_api_settings_section_with_extras(settings, error, &BTreeMap::new())
}

/// Renders the music API settings section, with the settings only a service
/// has (like `YouTube`'s auth modes, yt-dlp and account sync) under its
/// common ones, from `extras` by the service's id.
#[must_use]
pub fn music_api_settings_section_with_extras(
    settings: &[MusicApiSettings],
    error: Option<&str>,
    extras: &BTreeMap<String, Containers>,
) -> Containers {
    container! {
        div #settings-music-api-settings-section gap=10 {
            @if let Some(error) = error {
                div color=#c66 { (error) }
            } @else if settings.is_empty() {
                div color=#888 { "This server has no services to sign in to" }
            }
            @for settings in settings {
                (music_api_service(settings, extras.get(&settings.id)))
            }
        }
    }
}

/// The route that answers with the music services section.
pub const MUSIC_API_SETTINGS_ROUTE: &str = "/settings/music-api-settings";

/// Renders where a page loads the music services section into.
///
/// It shows the services in `settings` until the section the server
/// answers with replaces this element. The answer has no trigger of its own, so the
/// section loads once, and what changes inside it later (such as the
/// browsers a search in `YouTube`'s section found) stays.
#[must_use]
pub fn music_api_settings_loader(settings: &[MusicApiSettings]) -> Containers {
    container! {
        div
            #settings-music-api-settings-section
            hx-get=(MUSIC_API_SETTINGS_ROUTE)
            hx-trigger="load"
            gap=10
        {
            @for settings in settings {
                (music_api_service(settings, None))
            }
        }
    }
}

/// Renders one music service's settings, with the settings only it has
/// (`extra`) under its common ones.
fn music_api_service(settings: &MusicApiSettings, extra: Option<&Containers>) -> Containers {
    container! {
        section {
            h2 { (settings.name) }
            (music_api_settings_content(settings, None))
            @if let Some(extra) = extra {
                (extra)
            }
        }
    }
}

/// Renders where a music service's sign-in is, for the settings in `id`.
fn auth_state_status(settings: &MusicApiSettings, id: &str) -> Containers {
    container! {
        @match &settings.auth_state {
            moosicbox_app_models::AuthState::Validating => { div { "Validating credentials..." } }
            moosicbox_app_models::AuthState::Expired => { div { "Stored credentials expired. Please log in again." } }
            moosicbox_app_models::AuthState::Failed { message } => { div { (message) } }
            moosicbox_app_models::AuthState::AwaitingAuthorization { url, needs_pasted_url } => {
                @if *needs_pasted_url {
                    (awaiting_pasted_url(settings, url, id))
                } @else {
                    (awaiting_authorization(&settings.name, url))
                }
            }
            moosicbox_app_models::AuthState::NotConfigured
            | moosicbox_app_models::AuthState::AuthenticationRequired
            | moosicbox_app_models::AuthState::Authenticated => {}
        }
    }
}

/// Renders that a music service is signed in, and as whom where it says,
/// with a way to sign out of services that have a sign-in. The sign-out
/// answers with the settings in `id`.
fn signed_in(settings: &MusicApiSettings, id: &str) -> Containers {
    container! {
        div gap=5 {
            div direction=row gap=10 align-items=center {
                @if let Some(account) = &settings.account {
                    div { "Signed in as " (account) }
                } @else {
                    div { "Signed in" }
                }
                @if settings.auth_method.is_some() {
                    button
                        type=button
                        hx-delete={"/media-api/auth?apiSource="(settings.id)}
                        hx-target=(Selector::Id(id.to_string()))
                        border-radius=5
                        background=#26292b
                        border="1, #3a3d40"
                        padding-x=10
                        padding-y=5
                    {
                        "Sign out"
                    }
                }
            }
            @for (label, value) in account_details(&settings.account_details) {
                (account_detail(label, &value))
            }
        }
    }
}

/// What a music service says about the signed-in account, as labeled
/// values, leaving out what it doesn't say.
fn account_details(details: &AccountDetails) -> Vec<(&'static str, String)> {
    // In the order track qualities show theirs
    let best_quality = [
        details.max_sample_rate.map(format_sample_rate),
        details
            .max_bit_depth
            .map(|bit_depth| format!("{bit_depth}-bit")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    [
        ("Subscription", details.subscription.clone()),
        ("Status", details.status.clone()),
        ("Country", details.country.clone()),
        (
            "Best quality",
            (!best_quality.is_empty()).then(|| best_quality.join(" ")),
        ),
    ]
    .into_iter()
    .filter_map(|(label, value)| value.map(|value| (label, value)))
    .collect()
}

/// Renders one labeled value about a signed-in account.
fn account_detail(label: &str, value: &str) -> Containers {
    container! {
        div direction=row gap=5 {
            span color=#888 { (label) ":" }
            span { (value) }
        }
    }
}

/// Whether a music service signs in in its own section rather than in its
/// part of the music services: `YouTube`, whose section (shown under its
/// part) has its sign-in.
#[cfg(feature = "youtube")]
fn signs_in_elsewhere(settings: &MusicApiSettings) -> bool {
    settings.id == crate::youtube::YOUTUBE_SOURCE_ID
}

/// Without `YouTube`, every music service signs in in its part.
#[cfg(not(feature = "youtube"))]
const fn signs_in_elsewhere(_settings: &MusicApiSettings) -> bool {
    false
}

/// Renders the music API settings section content.
///
/// Displays authentication forms, scan controls, and status information for a
/// music API, with `error` explaining a failed sign-in. A service that signs
/// in in its own section (`YouTube`) shows no sign-in here.
#[must_use]
pub fn music_api_settings_content(settings: &MusicApiSettings, error: Option<&str>) -> Containers {
    let elsewhere = signs_in_elsewhere(settings);

    container! {
        @let id = format!("settings-{}", classify_name(&settings.id));
        div id=(id) {
            @if !elsewhere {
                (auth_state_status(settings, &id))
            }
            @if elsewhere || settings.auth_method.is_none() || settings.logged_in {
                div gap=10 {
                    @if settings.logged_in && !elsewhere {
                        (signed_in(settings, &id))
                    }
                    @if settings.supports_scan {
                        // One per music service, so each needs its own ID
                        @let scan_button_id = format!("run-scan-button-{}", classify_name(&settings.id));
                        @if settings.scan_enabled {
                            button
                                type=button
                                hx-post={"/music-api/scan?apiSource="(settings.id)}
                                hx-target=(Selector::Id(id.clone()))
                                id=(scan_button_id)
                                border-radius=5
                                background=#26292b
                                border="1, #3a3d40"
                                padding-x=10
                                padding-y=5
                            {
                                "Run Scan"
                            }
                        } @else {
                            button
                                type=button
                                hx-post={"/music-api/enable-scan-origin?apiSource="(settings.id)}
                                hx-target=(Selector::Id(id.clone()))
                                id=(scan_button_id)
                                border-radius=5
                                background=#26292b
                                border="1, #3a3d40"
                                padding-x=10
                                padding-y=5
                            {
                                "Enable scan origin"
                            }
                        }
                        (scan_error_message(&settings.id, None))
                    }
                }
            } @else if let Some(auth_method) = &settings.auth_method {
                form
                    hx-post={"/media-api/auth?apiSource="(settings.id)}
                    hx-target=(Selector::Id(id.clone()))
                {
                    @match auth_method {
                        AuthMethod::UsernamePassword => {
                            input type=hidden name="type" value="username-password";
                            input type=text name="username" placeholder="Username";
                            input type=password name="password" placeholder="Password";
                            button
                                type=submit
                                border-radius=5
                                background=#26292b
                                border="1, #3a3d40"
                                padding-x=10
                                padding-y=5
                            {
                                "Login"
                            }
                        }
                        AuthMethod::Secret { instructions, fields } => {
                            (secret_auth_fields(instructions.as_deref(), fields))
                        }
                        AuthMethod::Poll => {
                            input type=hidden name="type" value="poll";
                            button
                                type=submit
                                border-radius=5
                                background=#26292b
                                border="1, #3a3d40"
                                padding-x=10
                                padding-y=5
                            {
                                @if matches!(
                                    settings.auth_state,
                                    moosicbox_app_models::AuthState::AwaitingAuthorization { .. }
                                ) {
                                    "Get a new sign-in link"
                                } @else {
                                    "Sign in"
                                }
                            }
                        }
                    }
                    (auth_error_message(&settings.id, error))
                }
            }
            (source_settings_form(settings, &id))
        }
    }
}

/// Renders a sign-in form of labelled secret fields, such as a pasted cookies
/// file: a multiline field is a text area, a secret one hides what's typed.
fn secret_auth_fields(
    instructions: Option<&str>,
    fields: &[moosicbox_app_models::ApiSecretField],
) -> Containers {
    container! {
        div gap=5 padding-y=5 {
            input type=hidden name="type" value="secret";
            @if let Some(instructions) = instructions {
                div color=#aaa { (instructions) }
            }
            @for field in fields {
                div gap=2 {
                    div {
                        (field.label)
                        @if !field.required {
                            span color=#888 { " (optional)" }
                        }
                    }
                    @if field.multiline {
                        textarea
                            name=(field.name)
                            placeholder=(field.placeholder.clone().unwrap_or_default())
                            height=120
                        {}
                    } @else if field.secret {
                        input
                            type=password
                            name=(field.name)
                            placeholder=(field.placeholder.clone().unwrap_or_default());
                    } @else {
                        input
                            type=text
                            name=(field.name)
                            placeholder=(field.placeholder.clone().unwrap_or_default());
                    }
                    @if let Some(description) = &field.description {
                        div color=#888 { (description) }
                    }
                }
            }
            div direction=row {
                button
                    type=submit
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    "Sign in"
                }
            }
        }
    }
}

/// Renders the settings a music service offers, saved together, answering
/// with the music service's settings in `id`. A secret's saved value is never
/// shown: left blank, it's kept.
fn source_settings_form(settings: &MusicApiSettings, id: &str) -> Containers {
    if settings.settings.is_empty() {
        return vec![];
    }

    container! {
        form
            hx-post={"/media-api/settings?apiSource="(settings.id)}
            hx-target=(Selector::Id(id.to_string()))
            gap=5
            padding-y=5
        {
            @for setting in &settings.settings {
                div gap=2 {
                    div { (setting.label) }
                    @if setting.secret {
                        input
                            type=password
                            name=(setting.name)
                            placeholder=(if setting.is_set { "Saved (leave blank to keep)" } else { "" });
                    } @else if !setting.choices.is_empty() {
                        (setting_choice(setting))
                    } @else {
                        input
                            type=text
                            name=(setting.name)
                            value=(setting.value.clone().unwrap_or_default());
                    }
                    @if let Some(description) = &setting.description {
                        div color=#888 { (description) }
                    }
                }
            }
            div direction=row {
                button
                    type=submit
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    "Save"
                }
            }
            (source_settings_error(&settings.id, None))
        }
    }
}

/// Renders a setting that takes one of its choices as a dropdown, with
/// "Default" (no value of its own) first.
fn setting_choice(setting: &moosicbox_app_models::SourceSetting) -> Containers {
    container! {
        select name=(setting.name) selected=(setting.value.clone().unwrap_or_default()) {
            option value="" { "Default" }
            @for choice in &setting.choices {
                option value=(choice) { (choice) }
            }
        }
    }
}

/// Renders why saving a music service's settings failed, or an empty
/// container for it.
#[must_use]
pub fn source_settings_error(id: &str, message: Option<&str>) -> Containers {
    container! {
        div id={"settings-source-error-"(classify_name(id))} color=#c66 {
            @if let Some(message) = message {
                (message)
            }
        }
    }
}

/// Renders where to approve `MoosicBox` for a music service, checking back
/// every couple of seconds until the sign-in completes.
fn awaiting_authorization(name: &str, url: &str) -> Containers {
    container! {
        div gap=5 {
            (format!("Open this link to sign in to {name}:"))
            anchor href=(url) target="_blank" color=#8af { (url) }
            div hx-get="/settings/music-api-settings" hx-trigger="load delay:2s" {}
        }
    }
}

/// Renders where to sign in to a music service whose sign-in finishes by
/// pasting the address of the page it lands on. It doesn't check back on its
/// own, which would clear a half-pasted address; the paste answers with the
/// settings in `id`, or why it failed in the sign-in form's error, which is
/// shown with it.
fn awaiting_pasted_url(settings: &MusicApiSettings, url: &str, id: &str) -> Containers {
    container! {
        div gap=5 {
            (format!("Open this link to sign in to {}:", settings.name))
            anchor href=(url) target="_blank" color=#8af { (url) }
            form
                hx-post={"/media-api/auth?apiSource="(settings.id)}
                hx-target=(Selector::Id(id.to_string()))
                gap=5
            {
                div color=#aaa {
                    "Once you've signed in, copy the address of the page you land on from your browser's address bar, even if the page says it wasn't found, and paste it here:"
                }
                input type=hidden name="type" value="pasted-url";
                div direction=row gap=5 {
                    input type=text name="url" placeholder="https://" flex=1;
                    button
                        type=submit
                        border-radius=5
                        background=#26292b
                        border="1, #3a3d40"
                        padding-x=10
                        padding-y=5
                    {
                        "Finish signing in"
                    }
                }
            }
        }
    }
}

/// Renders a scan error message container.
///
/// Displays an error message if provided, or an empty container for dynamic updates.
#[must_use]
pub fn scan_error_message<T: AsRef<str>>(id: T, message: Option<&str>) -> Containers {
    let id = id.as_ref();
    container! {
        div id={"settings-scan-error-"(classify_name(id))} {
            @if let Some(message) = message {
                (message)
            }
        }
    }
}

/// Renders an authentication error message container.
///
/// Displays an error message if provided, or an empty container for dynamic updates.
#[must_use]
pub fn auth_error_message<T: AsRef<str>>(id: T, message: Option<&str>) -> Containers {
    let id = id.as_ref();
    container! {
        div id={"settings-auth-error-"(classify_name(id))} {
            @if let Some(message) = message {
                (message)
            }
        }
    }
}

/// The status the Connections section shows before it's told one.
static UNCONFIGURED: ConnectionStatus = ConnectionStatus::Unconfigured;

/// Where a connection is selected: the saved one by its `name`, or the
/// built-in server with `builtin=true`.
pub const SELECT_CONNECTION_ROUTE: &str = "/settings/select-connection";

/// DOM element ID for the Connections section.
pub const CONNECTIONS_ID: &str = "settings-connections";

/// DOM element ID for the status of the server the app is connected to.
pub const CONNECTION_SUMMARY_STATUS_ID: &str = "settings-connection-status";

/// What the Connections section shows: the servers the app can connect to,
/// and the one it's connected to.
#[derive(Debug, Clone, Copy)]
pub struct Connections<'a> {
    /// The saved connections.
    pub saved: &'a [Connection],
    /// Which server the app is set to connect to.
    pub selected: Option<&'a ServerSelection>,
    /// The server built into the app, when it has one.
    pub built_in: Option<&'a Connection>,
    /// The connection the app is using.
    pub active: Option<&'a Connection>,
    /// The status of the connection the app is using.
    pub status: &'a ConnectionStatus,
}

impl<'a> Connections<'a> {
    /// The `saved` connections, with `selected` selected, in an app without
    /// a built-in server that isn't connected yet.
    #[must_use]
    pub const fn new(saved: &'a [Connection], selected: Option<&'a ServerSelection>) -> Self {
        Self {
            saved,
            selected,
            built_in: None,
            active: None,
            status: &UNCONFIGURED,
        }
    }

    /// With the server built into the app, when it has one.
    #[must_use]
    pub const fn with_built_in(mut self, built_in: Option<&'a Connection>) -> Self {
        self.built_in = built_in;
        self
    }

    /// With the connection the app is using, and its `status`.
    #[must_use]
    pub const fn with_active(
        mut self,
        active: Option<&'a Connection>,
        status: &'a ConnectionStatus,
    ) -> Self {
        self.active = active;
        self.status = status;
        self
    }

    /// Whether the built-in server is the selected one.
    fn built_in_selected(&self) -> bool {
        self.selected == Some(&ServerSelection::BuiltIn)
    }

    /// Whether the saved connection `name` is the selected one.
    fn is_selected(&self, name: &str) -> bool {
        self.selected
            .is_some_and(|selected| selected.is_named(name))
    }

    /// Whether to offer the built-in server in place of another server
    /// the app can't reach.
    fn offers_built_in(&self) -> bool {
        self.built_in.is_some()
            && !self.built_in_selected()
            && matches!(self.status, ConnectionStatus::Failed { .. })
    }
}

/// Renders the Connections section: what the app is connected to, then
/// the built-in server, when the app has one, and the saved connections.
#[must_use]
pub fn connections_content(connections: &Connections<'_>) -> Containers {
    container! {
        div id=(CONNECTIONS_ID) gap=10 width=100% {
            (connection_summary(connections))
            @if let Some(built_in) = connections.built_in {
                (built_in_connection_card(built_in, connections.built_in_selected()))
            }
            @for connection in connections.saved {
                (connection_card(connection, connections.is_selected(&connection.name)))
            }
        }
    }
}

/// A connection card's border: green when it's the `current` one.
const fn connection_card_border(current: bool) -> (i32, &'static str) {
    (1, if current { "#4c4" } else { "#2c2f31" })
}

/// Renders what the app is connected to: its name, what kind of server it
/// is, and its status.
fn connection_summary(connections: &Connections<'_>) -> Containers {
    let (name, kind) = connections.active.map_or_else(
        || {
            (
                "No server",
                "Add a server below to connect to it".to_string(),
            )
        },
        |active| {
            let kind = if connections.built_in_selected() {
                "Built-in server on this device".to_string()
            } else {
                active.api_url.clone()
            };
            (active.name.as_str(), kind)
        },
    );

    container! {
        div
            width=100%
            max-width=560
            gap=6
            padding=16
            border-radius=10
            background=#1f2224
            border="1, #2c2f31"
        {
            div color=(crate::MUTED_TEXT) font-size=12 { "Connected to" }
            div font-size=16 font-weight=600 { (name) }
            div color=(crate::MUTED_TEXT) overflow-x=hidden text-overflow=ellipsis { (kind) }
            (connection_summary_status(connections))
        }
    }
}

/// Renders the status of the server the app is connected to, with a way to
/// reconnect, and to the built-in server when another can't be reached.
#[must_use]
pub fn connection_summary_status(connections: &Connections<'_>) -> Containers {
    let (color, label) = crate::connection_status_style(connections.status);
    let label = match (connections.status, connections.active) {
        (ConnectionStatus::Failed { .. }, Some(active)) => format!("Can't reach {}", active.name),
        _ => label.to_string(),
    };

    container! {
        div
            id=(CONNECTION_SUMMARY_STATUS_ID)
            direction=row
            align-items=center
            gap=8
            margin-top=4
        {
            (crate::status_dot(color))
            div flex=1 { (label) }
            @if connections.offers_built_in() {
                (connect_button("Use built-in server", &built_in_select_url()))
            }
            @if connections.selected.is_some() {
                (settings_button("Reconnect", Some("/connection/reconnect")))
            }
        }
    }
}

/// Where the built-in server is selected.
fn built_in_select_url() -> String {
    format!("{SELECT_CONNECTION_ROUTE}?builtin=true")
}

/// Renders a button that connects to a server by `url`, and shows the
/// connections again.
fn connect_button(label: &str, url: &str) -> Containers {
    container! {
        button
            type=button
            border-radius=5
            background=#26292b
            border="1, #3a3d40"
            padding-x=10
            padding-y=5
            hx-post=(url)
            hx-target=(Selector::Id(CONNECTIONS_ID.to_string()))
        {
            (label)
        }
    }
}

/// The badge on the card of the server the app is connected to.
fn connected_badge() -> Containers {
    container! {
        div color=#4c4 font-size=12 font-weight=600 { "Connected" }
    }
}

/// Renders the built-in server's card. It can be connected to, but there's
/// nothing to change or delete.
fn built_in_connection_card(built_in: &Connection, current: bool) -> Containers {
    container! {
        div
            width=100%
            max-width=560
            gap=6
            padding=16
            border-radius=10
            background=#1f2224
            border=(connection_card_border(current))
        {
            @if current {
                (connected_badge())
            }
            div font-weight=600 { (built_in.name) }
            div color=(crate::MUTED_TEXT) { "Built-in server on this device" }
            @if !current {
                div direction=row justify-content=end width=100% {
                    (connect_button("Connect", &built_in_select_url()))
                }
            }
        }
    }
}

/// Renders a saved connection's card, with its details to change, and ways
/// to connect to it and delete it.
fn connection_card(connection: &Connection, current: bool) -> Containers {
    let connection_input = |input, placeholder| connection_input(connection, input, placeholder);
    let select_url = format!(
        "{SELECT_CONNECTION_ROUTE}?name={}",
        crate::albums::encode_query_value(&connection.name)
    );

    container! {
        form
            hx-patch={"/settings/connections?name="(connection.name)}
            hx-target=(Selector::Id(CONNECTIONS_ID.to_string()))
            width=100%
            gap=10
            padding=16
            border-radius=10
            background=#1f2224
            max-width=560
            border=(connection_card_border(current))
        {
            @if current {
                (connected_badge())
            }
            (labeled("Name", &connection_input(ConnectionInput::Name, Some("New connection"))))
            (labeled("API URL", &connection_input(ConnectionInput::ApiUrl, None)))
            (labeled("Profile", &container! {
                div direction=row align-items=center gap=5 {
                    (connection_profile_field(connection, ServerProfiles::Unknown))
                }
            }))
            (connection_sign_in(connection, None))
            div
                direction=row
                justify-content=end
                gap=5
                width=100%
            {
                @if !current {
                    (connect_button("Connect", &select_url))
                }
                button
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                    hx-get=(crate::confirm_delete_url(
                        &format!("Delete the connection \"{}\"?", connection.name),
                        &format!("/settings/connections?name={}", crate::albums::encode_query_value(&connection.name)),
                    ))
                {
                    "Delete"
                }
                button
                    type=submit
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    "Save"
                }
            }
        }
    }
}

/// `field` under its `label`, the way the settings forms lay out a field.
fn labeled(label: &str, field: &Containers) -> Containers {
    container! {
        div gap=4 {
            div color=(crate::MUTED_TEXT) font-size=12 { (label) }
            (field)
        }
    }
}

/// Connection form input field types.
#[derive(Copy, Clone, Debug, PartialEq, Eq, EnumString, AsRefStr)]
#[strum(serialize_all = "kebab-case")]
pub enum ConnectionInput {
    /// Connection name field.
    Name,
    /// API URL field.
    ApiUrl,
    /// Server profile field.
    Profile,
}

/// A stable, unique ID fragment for a connection's controls.
///
/// Connection names are unique persistence keys. Encode them rather than using
/// list positions, so retained controls keep their identity after reordering.
fn connection_scope(connection: &Connection) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    connection
        .name
        .bytes()
        .flat_map(|byte| {
            [
                char::from(HEX[usize::from(byte >> 4)]),
                char::from(HEX[usize::from(byte & 0x0f)]),
            ]
        })
        .collect()
}

/// What's known about the profiles a connection's server has.
#[derive(Debug, Clone, Copy)]
pub enum ServerProfiles<'a> {
    /// Not asked yet: the field asks the server.
    Unknown,
    /// The profiles the server has.
    Known(&'a [String]),
    /// The server couldn't be asked.
    Unavailable,
}

/// Renders a connection's profile field.
///
/// It's a dropdown of the server's profiles once they're known, else a text
/// field. A field that doesn't know the profiles yet asks the server for them
/// and replaces itself.
#[must_use]
pub fn connection_profile_field(
    connection: &Connection,
    profiles: ServerProfiles<'_>,
) -> Containers {
    let id = format!("connection-profile-field-{}", connection_scope(connection));
    let current = connection.profile.as_deref().unwrap_or_default();

    match profiles {
        ServerProfiles::Known(profiles) => container! {
            div id=(id) direction=row gap=5 align-items=center {
                @if profiles.is_empty() {
                    // The field still sends a profile, so saving keeps it
                    input type=hidden name="profile" value=(current);
                    div color=#888 { "No profiles yet" }
                } @else {
                    select name="profile" selected=(current) {
                        // "Default" is only a choice where the server has it
                        @if profiles.iter().any(|x| x == crate::server::DEFAULT_PROFILE) {
                            option value="" {
                                (format!("Default ({})", crate::server::DEFAULT_PROFILE))
                            }
                        }
                        @for profile in profiles {
                            option value=(profile) { (profile) }
                        }
                    }
                }
                input
                    type=text
                    name="new-profile"
                    placeholder="New profile"
                    width=120
                    hx-post=(format!(
                        "/settings/connection-profiles?name={}",
                        crate::albums::encode_query_value(&connection.name)
                    ))
                    hx-trigger="change";
            }
        },
        ServerProfiles::Unknown => container! {
            div
                id=(id)
                hx-get=(format!(
                    "/settings/connection-profiles?name={}",
                    crate::albums::encode_query_value(&connection.name)
                ))
                hx-trigger="load"
            {
                (connection_input(connection, ConnectionInput::Profile, Some("master")))
            }
        },
        ServerProfiles::Unavailable => container! {
            div id=(id) {
                (connection_input(connection, ConnectionInput::Profile, Some("master")))
            }
        },
    }
}

/// Whether a connection is signed in to its server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignIn {
    /// It has an access token.
    SignedIn,
    /// The server turned the app away: it needs an access token.
    Required,
    /// The server doesn't need one.
    NotNeeded,
    /// This app is pairing with the server, showing `user_code` until a
    /// signed-in device approves it.
    Pairing {
        /// The code to approve, such as `BCDF-GHJK`.
        user_code: String,
    },
    /// Pairing didn't work, for the reason given.
    PairingFailed(String),
    /// This app asks for a setup code or a sign-in link, as there's no
    /// signed-in device to approve it.
    EnterCode,
}

/// Where pairing with a connection's server starts (`POST`) and is cancelled
/// (`DELETE`), by the connection's `name`.
///
/// `GET` asks for a setup code or a
/// sign-in link instead, which `POST` takes as the form field `code`.
pub const CONNECTION_PAIR_ROUTE: &str = "/settings/connection-pair";

/// Renders a connection's sign-in state.
///
/// Signed in, it offers to sign out. Otherwise it offers to pair this app
/// with the server, which shows a code to approve from a device that's
/// already signed in, and checks back every few seconds until it is. Without
/// such a device, it takes a setup code or a sign-in link instead. When
/// the server turned the app away, it also takes an access token or a magic
/// link from the server. Without a `state`, it asks the app which applies and
/// replaces itself.
#[must_use]
pub fn connection_sign_in(connection: &Connection, state: Option<SignIn>) -> Containers {
    let id = format!("connection-sign-in-{}", connection_scope(connection));
    let name = crate::albums::encode_query_value(&connection.name);
    let url = format!("/settings/connection-sign-in?name={name}");
    let pair_url = format!("{CONNECTION_PAIR_ROUTE}?name={name}");

    match state {
        None => container! { div id=(id) hx-get=(url) hx-trigger="load" {} },
        Some(SignIn::NotNeeded) => container! {
            div id=(id) direction=row gap=10 align-items=center {
                div color=#888 { "Not signed in" }
                (settings_button("Pair this app", Some(&pair_url)))
            }
        },
        Some(SignIn::Pairing { user_code }) => container! {
            div id=(id) gap=5 {
                (pairing_code(&user_code))
                div direction=row gap=10 {
                    (settings_delete_button("Cancel", &pair_url))
                    (enter_code_button(&pair_url))
                }
                div hx-get=(url) hx-trigger="load delay:3s" {}
            }
        },
        Some(SignIn::PairingFailed(message)) => container! {
            div id=(id) direction=row gap=10 align-items=center {
                div color=#c66 { (message) }
                (settings_button("Try again", Some(&pair_url)))
                (enter_code_button(&pair_url))
            }
        },
        Some(SignIn::EnterCode) => container! {
            div id=(id) gap=5 {
                (enter_code(&pair_url))
                div direction=row {
                    (settings_delete_button("Cancel", &pair_url))
                }
            }
        },
        Some(SignIn::SignedIn) => container! {
            div id=(id) direction=row gap=10 align-items=center {
                div color=#aaa { "Signed in" }
                button
                    type=button
                    hx-delete=(url)
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    "Sign out"
                }
            }
        },
        Some(SignIn::Required) => container! {
            div id=(id) gap=5 {
                div color=#c84 { "This server needs you to sign in." }
                div direction=row {
                    (settings_button("Pair this app", Some(&pair_url)))
                }
                form hx-post=(url) direction=row gap=5 {
                    input type=password name="token" placeholder="Access token or magic link" flex=1;
                    (settings_button("Sign in", None))
                }
            }
        },
    }
}

/// Renders the code this app shows while it pairs, and where to approve it.
#[must_use]
pub fn pairing_code(user_code: &str) -> Containers {
    container! {
        div gap=5 {
            div color=#aaa {
                "On a device that's already signed in to this server, open Settings, then Devices, and approve this app if it shows this code:"
            }
            div font-size=24 font-weight=bold { (user_code) }
        }
    }
}

/// Renders the button that asks for a setup code or a sign-in link with a
/// `GET` of `route`, for someone without a signed-in device.
#[must_use]
pub(crate) fn enter_code_button(route: &str) -> Containers {
    container! {
        button
            type=button
            hx-get=(route)
            border-radius=5
            background=#26292b
            border="1, #3a3d40"
            padding-x=10
            padding-y=5
        {
            "No signed-in device?"
        }
    }
}

/// Renders the form for a setup code or a sign-in link, which it posts to
/// `route`, and where to get one.
#[must_use]
pub(crate) fn enter_code(route: &str) -> Containers {
    container! {
        div gap=5 {
            div color=#aaa {
                "On the server's computer, run this command and enter the link it prints:"
            }
            div font-weight=bold { "moosicbox-server sign-in-link" }
            div color=#aaa { "Or enter the setup code from the server's log." }
            form hx-post=(route) direction=row gap=5 {
                input type=text name="code" placeholder="Sign-in link or setup code" flex=1;
                (settings_button("Sign in", None))
            }
        }
    }
}

/// Renders an input field for connection configuration.
///
/// Creates a text input element with the current connection value pre-filled.
fn connection_input(
    connection: &Connection,
    input: ConnectionInput,
    placeholder: Option<&str>,
) -> Containers {
    let id = format!(
        "connection-{}-{}",
        input.as_ref(),
        connection_scope(connection)
    );
    container! {
        @let name = input.as_ref();
        @let value = match input {
            ConnectionInput::Name => connection.name.clone(),
            ConnectionInput::ApiUrl => connection.api_url.clone(),
            ConnectionInput::Profile => connection.profile.clone().unwrap_or_default(),
        };
        input
            type=text
            placeholder=[placeholder]
            value=(value)
            id=(id)
            name=(name)
            width=100%;
    }
}

/// Renders the complete settings page within the application layout.
#[must_use]
pub fn settings(
    state: &State,
    device_name: &str,
    connections: &Connections<'_>,
    music_api_settings: &[MusicApiSettings],
    version: &str,
) -> Containers {
    page(
        state,
        &settings_page_content(device_name, connections, music_api_settings, version),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use hyperchad::transformer::Container;

    use super::*;

    fn ids(node: &Container, found: &mut Vec<String>) {
        found.extend(node.str_id.clone());
        for child in &node.children {
            ids(child, found);
        }
    }

    #[test]
    fn a_signed_in_music_service_says_which_account() {
        let settings = |account: Option<&str>| MusicApiSettings {
            id: "Qobuz".to_string(),
            name: "Qobuz".to_string(),
            logged_in: true,
            account: account.map(ToString::to_string),
            account_details: AccountDetails::default(),
            auth_state: moosicbox_app_models::AuthState::Authenticated,
            supports_scan: false,
            scan_enabled: false,
            run_scan_endpoint: None,
            auth_method: Some(AuthMethod::UsernamePassword),
            settings: vec![],
        };
        let markup = |settings| {
            format!(
                "{:?}",
                Container {
                    children: music_api_settings_content(&settings, None),
                    ..Container::default()
                }
            )
        };

        let known = markup(settings(Some("me@example.com")));
        assert!(known.contains("me@example.com"), "{known}");
        assert!(known.contains("Sign out"), "{known}");

        let unknown = markup(settings(None));
        assert!(unknown.contains("Signed in"), "{unknown}");
        assert!(!unknown.contains("Subscription"), "{unknown}");
    }

    #[test]
    fn a_signed_in_music_service_shows_what_it_says_about_the_account() {
        let details = AccountDetails {
            subscription: Some("Studio".to_string()),
            country: Some("FR".to_string()),
            status: None,
            max_bit_depth: Some(24),
            max_sample_rate: Some(192_000),
        };

        assert_eq!(
            account_details(&details),
            vec![
                ("Subscription", "Studio".to_string()),
                ("Country", "FR".to_string()),
                ("Best quality", "192 kHz 24-bit".to_string()),
            ]
        );

        let markup = format!(
            "{:?}",
            Container {
                children: signed_in(
                    &MusicApiSettings {
                        id: "Qobuz".to_string(),
                        name: "Qobuz".to_string(),
                        logged_in: true,
                        account: Some("me@example.com".to_string()),
                        account_details: details,
                        auth_state: moosicbox_app_models::AuthState::Authenticated,
                        supports_scan: false,
                        scan_enabled: false,
                        run_scan_endpoint: None,
                        auth_method: Some(AuthMethod::UsernamePassword),
                        settings: vec![],
                    },
                    "settings-qobuz",
                ),
                ..Container::default()
            }
        );
        assert!(markup.contains("Studio"), "{markup}");
        assert!(markup.contains("192 kHz"), "{markup}");
        assert!(!markup.contains("Status"), "{markup}");
    }

    #[test]
    fn a_quality_limit_shows_what_the_service_says_of_it() {
        let details = AccountDetails {
            max_sample_rate: Some(44_100),
            ..AccountDetails::default()
        };

        assert_eq!(
            account_details(&details),
            vec![("Best quality", "44.1 kHz".to_string())]
        );
    }

    fn tunnel_markup(tunnel: Option<&TunnelSettings>, error: Option<&str>) -> String {
        format!(
            "{:?}",
            Container {
                children: tunnel_settings_content(tunnel, error),
                ..Container::default()
            }
        )
    }

    #[test]
    fn the_tunnel_switch_turns_it_the_other_way() {
        let on = TunnelSettings {
            configured: true,
            server_url: Some("wss://tunnel.example.com/ws".to_string()),
            enabled: true,
            connected: true,
            remote_client_count: Some(2),
        };
        let markup = tunnel_markup(Some(&on), None);
        assert!(
            markup.contains("/settings/tunnel?enabled=false"),
            "{markup}"
        );
        assert!(markup.contains("wss://tunnel.example.com/ws"), "{markup}");
        assert!(
            markup.contains("Connected, with 2 apps using it"),
            "{markup}"
        );

        let off = TunnelSettings {
            enabled: false,
            connected: false,
            ..on
        };
        let markup = tunnel_markup(Some(&off), None);
        assert!(markup.contains("/settings/tunnel?enabled=true"), "{markup}");
    }

    #[test]
    fn the_tunnel_status_says_what_it_is_doing() {
        let tunnel = TunnelSettings {
            configured: true,
            server_url: Some("wss://tunnel.example.com/ws".to_string()),
            enabled: true,
            connected: false,
            remote_client_count: None,
        };
        assert_eq!(tunnel_status(&tunnel), "Connecting…");
        assert_eq!(
            tunnel_status(&TunnelSettings {
                connected: true,
                ..tunnel.clone()
            }),
            "Connected"
        );
        assert_eq!(
            tunnel_status(&TunnelSettings {
                connected: true,
                remote_client_count: Some(1),
                ..tunnel.clone()
            }),
            "Connected, with 1 app using it"
        );
        assert_eq!(
            tunnel_status(&TunnelSettings {
                enabled: false,
                ..tunnel.clone()
            }),
            "Off"
        );
        assert_eq!(
            tunnel_status(&TunnelSettings {
                configured: false,
                ..tunnel.clone()
            }),
            "Can't reach the tunnel server"
        );
        assert_eq!(
            tunnel_status(&TunnelSettings {
                configured: false,
                server_url: None,
                ..tunnel
            }),
            "No tunnel server is set"
        );
    }

    #[test]
    fn a_server_without_a_tunnel_shows_no_tunnel_settings() {
        let markup = tunnel_markup(None, None);
        assert!(markup.contains(TUNNEL_SETTINGS_ID), "{markup}");
        assert!(!markup.contains(TUNNEL_ROUTE), "{markup}");
    }

    #[test]
    fn a_tunnel_server_that_didnt_work_says_why() {
        let markup = tunnel_markup(
            Some(&TunnelSettings::default()),
            Some("'x' must start with ws:// or wss://"),
        );
        assert!(markup.contains("must start with ws://"), "{markup}");
    }

    #[test]
    fn cover_downloads_switch_where_the_server_has_the_setting() {
        let markup = |album, artist| {
            format!(
                "{:?}",
                Container {
                    children: download_settings_content(
                        &DownloadSettings {
                            download_locations: vec![],
                            default_download_location: None,
                            download_album_cover: album,
                            download_artist_cover: artist,
                        },
                        false,
                    ),
                    ..Container::default()
                }
            )
        };

        let with = markup(Some(true), Some(false));
        assert!(
            with.contains("/settings/downloads/covers?downloadAlbumCover=false"),
            "{with}"
        );
        assert!(
            with.contains("/settings/downloads/covers?downloadArtistCover=true"),
            "{with}"
        );

        let without = markup(None, None);
        assert!(!without.contains(DOWNLOAD_COVERS_ROUTE), "{without}");
    }

    #[test]
    fn auto_scan_switch_where_the_server_has_the_setting() {
        let markup = |auto_scan| {
            format!(
                "{:?}",
                Container {
                    children: scan_settings_content(
                        &ScanSettings {
                            scan_paths: vec!["/music".to_string()],
                            auto_scan,
                        },
                        &ApiScanIssues::default(),
                        false,
                    ),
                    ..Container::default()
                }
            )
        };

        let off = markup(Some(false));
        assert!(
            off.contains("/settings/scan/auto-scan?autoScan=true"),
            "{off}"
        );
        let on = markup(Some(true));
        assert!(
            on.contains("/settings/scan/auto-scan?autoScan=false"),
            "{on}"
        );

        let without = markup(None);
        assert!(!without.contains(AUTO_SCAN_ROUTE), "{without}");
    }

    #[test]
    fn files_left_out_of_scans_are_listed_with_why() {
        let markup = |count, total| {
            let issues = (0..count)
                .map(|i| moosicbox_scan_models::api::ApiScanIssue {
                    path: format!("/music/{i}.flac"),
                    kind: moosicbox_scan_models::api::ApiScanIssueKind::Failed,
                    reason: "No stream marker".to_string(),
                })
                .collect();
            let issues = ApiScanIssues { issues, total };
            let settings = ScanSettings {
                scan_paths: vec!["/music".to_string()],
                auto_scan: None,
            };
            format!(
                "{:?}",
                Container {
                    children: scan_settings_content(&settings, &issues, false),
                    ..Container::default()
                }
            )
        };

        assert!(!markup(0, 0).contains("Left out"));

        let one = markup(1, 1);
        assert!(one.contains("/music/0.flac"), "{one}");
        assert!(one.contains("No stream marker"), "{one}");
        assert!(!one.contains(" more"), "{one}");

        let many = markup(2, 5);
        assert!(many.contains("and 3 more"), "{many}");
    }

    #[test]
    fn a_very_large_folder_is_added_only_once_confirmed() {
        let dialog = format!(
            "{:?}",
            Container {
                children: confirm_large_scan_path(
                    "/home/me",
                    &ApiScanPathEstimate {
                        files: 100_001,
                        music_files: 12,
                        bytes: 2_000_000_000,
                        complete: false,
                    },
                ),
                ..Container::default()
            }
        );

        assert!(dialog.contains("more than 100001 files"), "{dialog}");
        assert!(
            dialog.contains("/settings/scan/scan-path?path=%2Fhome%2Fme&confirmed=true"),
            "{dialog}"
        );
    }

    #[test]
    fn deleting_a_scan_path_asks_and_says_what_leaves_the_library() {
        let dialog = |removal: Option<(u64, u32)>| {
            let removal = removal.map(|(tracks, purge_after_days)| ApiScanPathRemoval {
                tracks,
                purge_after_days,
            });
            format!(
                "{:?}",
                Container {
                    children: confirm_delete_scan_path("/my music", removal.as_ref()),
                    ..Container::default()
                }
            )
        };

        let some = dialog(Some((1234, 30)));
        assert!(
            some.contains("1,234 tracks leave the library now"),
            "{some}"
        );
        assert!(some.contains("within 30 days"), "{some}");
        assert!(
            some.contains("/settings/scan/scan-path?path=%2Fmy%20music&confirmed=true"),
            "{some}"
        );
        let kept = dialog(Some((1, 0)));
        assert!(kept.contains("1 track leaves"), "{kept}");
        assert!(!kept.contains("deleted from the library"), "{kept}");
        assert!(dialog(Some((0, 30))).contains("No tracks leave"));
        assert!(dialog(None).contains("may leave the library"));
    }

    fn connections_markup(connections: &Connections<'_>) -> String {
        format!(
            "{:?}",
            Container {
                children: connections_content(connections),
                ..Container::default()
            }
        )
    }

    fn lan(name: &str) -> Connection {
        Connection {
            name: name.to_string(),
            api_url: "http://192.168.1.156:8500".to_string(),
            profile: None,
            token: None,
        }
    }

    fn built_in() -> Connection {
        Connection {
            name: "This device".to_string(),
            api_url: "http://127.0.0.1:41234".to_string(),
            profile: None,
            token: None,
        }
    }

    #[test]
    fn the_built_in_server_is_listed_first_and_cant_be_changed() {
        let saved = [lan("Home")];
        let built_in = built_in();
        let markup = connections_markup(
            &Connections::new(&saved, Some(&ServerSelection::BuiltIn))
                .with_built_in(Some(&built_in))
                .with_active(Some(&built_in), &ConnectionStatus::Ready),
        );

        assert!(markup.contains("Connected to"), "{markup}");
        assert!(
            markup.contains("Built-in server on this device"),
            "{markup}"
        );
        // Listed before the saved connections, and connected
        let built_in_at = markup.find("This device").unwrap();
        let home_at = markup.find("Home").unwrap();
        assert!(built_in_at < home_at, "{markup}");
        let connected_at = markup.find("\"Connected\"").unwrap();
        assert!(connected_at < home_at, "{markup}");
        // Only the saved connection has details to change or delete
        assert_eq!(markup.matches("\"Delete\"").count(), 1, "{markup}");
        assert!(!markup.contains("127.0.0.1:41234"), "{markup}");
        // And it's the one there is to connect to
        assert!(
            markup.contains("/settings/select-connection?name=Home"),
            "{markup}"
        );
        assert!(!markup.contains("builtin=true"), "{markup}");
        assert!(!markup.contains("\"Select\""), "{markup}");
    }

    #[test]
    fn an_unreachable_server_stays_selected_with_a_way_to_the_built_in_one() {
        let saved = [lan("Home")];
        let built_in = built_in();
        let selected = ServerSelection::Named("Home".to_string());
        let failed = ConnectionStatus::Failed {
            message: "refused".to_string(),
        };
        let markup = connections_markup(
            &Connections::new(&saved, Some(&selected))
                .with_built_in(Some(&built_in))
                .with_active(Some(&saved[0]), &failed),
        );

        assert!(markup.contains("Can't reach Home"), "{markup}");
        assert!(markup.contains("192.168.1.156:8500"), "{markup}");
        assert!(markup.contains("Use built-in server"), "{markup}");
        assert!(
            markup.contains("/settings/select-connection?builtin=true"),
            "{markup}"
        );
        assert!(markup.contains("Reconnect"), "{markup}");
        // Home's card is the connected one: there's no connecting to it
        assert!(
            !markup.contains("/settings/select-connection?name=Home"),
            "{markup}"
        );
    }

    #[test]
    fn without_a_built_in_server_only_saved_connections_are_listed() {
        let saved = [lan("Home"), lan("Office")];
        let selected = ServerSelection::Named("Home".to_string());
        let failed = ConnectionStatus::Failed {
            message: "refused".to_string(),
        };
        let markup = connections_markup(
            &Connections::new(&saved, Some(&selected)).with_active(Some(&saved[0]), &failed),
        );

        assert!(!markup.contains("This device"), "{markup}");
        assert!(!markup.contains("Use built-in server"), "{markup}");
        assert!(
            markup.contains("/settings/select-connection?name=Office"),
            "{markup}"
        );

        let nothing = connections_markup(&Connections::new(&[], None));
        assert!(nothing.contains("No server"), "{nothing}");
        assert!(!nothing.contains("Reconnect"), "{nothing}");
    }

    #[test]
    fn resetting_asks_first_then_starts_setup_again() {
        let page = format!(
            "{:?}",
            Container {
                children: settings_page_content("", &Connections::new(&[], None), &[], "1.2.3"),
                ..Container::default()
            }
        );
        assert!(page.contains(RESET_ROUTE), "{page}");
        assert!(page.contains("1.2.3"), "{page}");

        let dialog = format!(
            "{:?}",
            Container {
                children: confirm_reset(),
                ..Container::default()
            }
        );
        assert!(dialog.contains("Cancel"), "{dialog}");
        assert!(dialog.contains("/setup"), "{dialog}");
    }

    #[test]
    fn server_data_is_cleared_after_asking_and_never_the_profile_in_use() {
        let render = |children| {
            format!(
                "{:?}",
                Container {
                    children,
                    ..Container::default()
                }
            )
        };

        let page = render(settings_page_content(
            "",
            &Connections::new(&[], None),
            &[],
            "1.2.3",
        ));
        assert!(page.contains(SERVER_DATA_ROUTE), "{page}");
        // Choosing another profile shows that profile's
        let reload = render(reload_server_sections());
        assert!(reload.contains(SERVER_DATA_ROUTE), "{reload}");

        let profiles = ["home".to_string(), "guest & co".to_string()];
        let section = render(server_data_content("home", Some(&profiles), None));
        assert!(section.contains(&ServerData::Library.route()), "{section}");
        assert!(
            section.contains(&ServerData::DownloadHistory.route()),
            "{section}"
        );
        let guest = ServerData::Profile("guest & co".to_string());
        assert!(section.contains(&guest.route()), "{section}");
        let home = ServerData::Profile("home".to_string());
        assert!(!section.contains(&home.route()), "{section}");

        let alone = render(server_data_content("home", Some(&profiles[..1]), None));
        assert!(alone.contains("no other profiles"), "{alone}");
        let unknown = render(server_data_content(
            "home",
            None,
            Some("Cleared the library"),
        ));
        assert!(unknown.contains("Couldn't get"), "{unknown}");
        assert!(unknown.contains("Cleared the library"), "{unknown}");

        let dialog = render(confirm_clear_server_data(&guest));
        assert!(dialog.contains("Cancel"), "{dialog}");
        assert!(dialog.contains(&guest.route()), "{dialog}");
    }

    #[test]
    fn server_data_is_read_back_from_its_route() {
        for data in [
            ServerData::Library,
            ServerData::DownloadHistory,
            ServerData::Profile("guest".to_string()),
        ] {
            let route = data.route();
            let query = route.split_once('?').unwrap().1;
            let value = |name: &str| {
                query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
            };
            assert_eq!(
                ServerData::from_query(value("clear"), value("profile")),
                Some(data)
            );
        }
        assert_eq!(ServerData::from_query(None, None), None);
        assert_eq!(ServerData::from_query(Some("profile"), None), None);
        assert_eq!(ServerData::from_query(Some("everything"), None), None);
    }

    #[test]
    fn a_sign_in_finished_by_pasting_shows_where_to_paste_and_waits() {
        let settings = MusicApiSettings {
            id: "Tidal".to_string(),
            name: "Tidal".to_string(),
            logged_in: false,
            account: None,
            account_details: AccountDetails::default(),
            auth_state: moosicbox_app_models::AuthState::AwaitingAuthorization {
                url: "https://example.com/sign-in".to_string(),
                needs_pasted_url: true,
            },
            supports_scan: true,
            scan_enabled: false,
            run_scan_endpoint: None,
            auth_method: Some(AuthMethod::Poll),
            settings: vec![],
        };
        let markup = format!(
            "{:?}",
            Container {
                children: music_api_settings_content(&settings, None),
                ..Container::default()
            }
        );

        assert!(markup.contains("pasted-url"), "{markup}");
        assert!(markup.contains("Finish signing in"), "{markup}");
        // It doesn't reload itself, which would clear a half-pasted address
        assert!(!markup.contains("load delay"), "{markup}");
        // Shown beside the sign-in form, with no ID the two share
        let root = Container {
            children: music_api_settings_content(&settings, None),
            ..Container::default()
        };
        let mut found = Vec::new();
        ids(&root, &mut found);
        let unique: BTreeSet<_> = found.iter().collect();
        assert_eq!(unique.len(), found.len(), "duplicate IDs in {found:?}");
        assert!(found.iter().any(|id| id == "settings-auth-error-tidal"));
    }

    #[test]
    fn a_secret_form_sign_in_renders_each_labelled_field() {
        let field = |name: &str, label: &str| moosicbox_app_models::ApiSecretField {
            name: name.to_string(),
            label: label.to_string(),
            description: None,
            placeholder: None,
            multiline: false,
            secret: true,
            required: true,
        };
        let settings = MusicApiSettings {
            id: "Example".to_string(),
            name: "Example".to_string(),
            logged_in: false,
            account: None,
            account_details: AccountDetails::default(),
            auth_state: moosicbox_app_models::AuthState::NotConfigured,
            supports_scan: false,
            scan_enabled: false,
            run_scan_endpoint: None,
            auth_method: Some(AuthMethod::Secret {
                instructions: Some("Paste a cookies.txt from a signed-in browser".to_string()),
                fields: vec![
                    moosicbox_app_models::ApiSecretField {
                        multiline: true,
                        placeholder: Some("# Netscape HTTP Cookie File".to_string()),
                        description: Some("Exported with a cookies.txt extension".to_string()),
                        ..field("cookies", "Cookies")
                    },
                    moosicbox_app_models::ApiSecretField {
                        required: false,
                        ..field("api_key", "API key")
                    },
                    moosicbox_app_models::ApiSecretField {
                        secret: false,
                        ..field("region", "Region")
                    },
                ],
            }),
            settings: vec![],
        };
        let markup = format!(
            "{:?}",
            Container {
                children: music_api_settings_content(&settings, None),
                ..Container::default()
            }
        );

        assert!(
            markup.contains("/media-api/auth?apiSource=Example"),
            "{markup}"
        );
        assert!(markup.contains("\"secret\""), "{markup}");
        assert!(
            markup.contains("Paste a cookies.txt from a signed-in browser"),
            "{markup}"
        );
        assert!(markup.contains("Textarea"), "{markup}");
        assert!(markup.contains("# Netscape HTTP Cookie File"), "{markup}");
        assert!(
            markup.contains("Exported with a cookies.txt extension"),
            "{markup}"
        );
        assert!(markup.contains("(optional)"), "{markup}");
        assert!(markup.contains("Password"), "{markup}");
        assert!(markup.contains("\"region\""), "{markup}");
    }

    #[cfg(feature = "youtube")]
    #[test]
    fn youtube_signs_in_in_its_own_section_and_keeps_its_settings_here() {
        let setting = moosicbox_app_models::SourceSetting {
            name: "syncInterval".to_string(),
            label: "Sync interval".to_string(),
            description: None,
            value: Some("3600".to_string()),
            secret: false,
            is_set: true,
            choices: vec![],
        };
        let youtube = |logged_in, auth_state| MusicApiSettings {
            id: crate::youtube::YOUTUBE_SOURCE_ID.to_string(),
            name: "YouTube".to_string(),
            logged_in,
            account: Some("Me".to_string()),
            account_details: AccountDetails::default(),
            auth_state,
            supports_scan: false,
            scan_enabled: false,
            run_scan_endpoint: None,
            auth_method: Some(AuthMethod::Poll),
            settings: vec![setting.clone()],
        };
        for settings in [
            youtube(false, moosicbox_app_models::AuthState::NotConfigured),
            youtube(
                false,
                moosicbox_app_models::AuthState::AwaitingAuthorization {
                    url: "https://www.google.com/device?user_code=ABC".to_string(),
                    needs_pasted_url: false,
                },
            ),
            youtube(true, moosicbox_app_models::AuthState::Authenticated),
        ] {
            let markup = settings_html(&music_api_settings_content(&settings, None));
            assert!(!markup.contains("/media-api/auth"), "{markup}");
            assert!(!markup.contains("Signed in as"), "{markup}");
            assert!(!markup.contains("google.com/device"), "{markup}");
            assert!(
                markup.contains("/media-api/settings?apiSource=Youtube"),
                "{markup}"
            );
            assert!(markup.contains("Sync interval"), "{markup}");
        }
    }

    #[test]
    fn a_music_service_s_settings_are_a_form_that_never_shows_secrets() {
        let settings = MusicApiSettings {
            id: "Tidal".to_string(),
            name: "Tidal".to_string(),
            logged_in: true,
            account: None,
            account_details: AccountDetails::default(),
            auth_state: moosicbox_app_models::AuthState::Authenticated,
            supports_scan: false,
            scan_enabled: false,
            run_scan_endpoint: None,
            auth_method: Some(AuthMethod::Poll),
            settings: vec![
                moosicbox_app_models::SourceSetting {
                    name: "client_id".to_string(),
                    label: "Client ID".to_string(),
                    description: Some("What to sign in with".to_string()),
                    value: Some("the-client".to_string()),
                    secret: false,
                    is_set: true,
                    choices: vec![],
                },
                moosicbox_app_models::SourceSetting {
                    name: "client_secret".to_string(),
                    label: "Client secret".to_string(),
                    description: None,
                    value: None,
                    secret: true,
                    is_set: true,
                    choices: vec![],
                },
            ],
        };
        let markup = format!(
            "{:?}",
            Container {
                children: music_api_settings_content(&settings, None),
                ..Container::default()
            }
        );

        assert!(
            markup.contains("/media-api/settings?apiSource=Tidal"),
            "{markup}"
        );
        assert!(markup.contains("the-client"), "{markup}");
        assert!(markup.contains("Saved (leave blank to keep)"), "{markup}");
        assert!(markup.contains("What to sign in with"), "{markup}");
    }

    fn settings_html(containers: &Containers) -> String {
        containers.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_service_shows_its_own_settings_under_its_sign_in() {
        let service = |id: &str| MusicApiSettings {
            id: id.to_string(),
            name: id.to_string(),
            logged_in: false,
            account: None,
            account_details: AccountDetails::default(),
            auth_state: moosicbox_app_models::AuthState::NotConfigured,
            supports_scan: false,
            scan_enabled: false,
            run_scan_endpoint: None,
            auth_method: None,
            settings: vec![],
        };
        let extras = BTreeMap::from([(
            "Youtube".to_string(),
            container! { div id="youtube-extra" { "yt-dlp" } },
        )]);
        let html = settings_html(&music_api_settings_section_with_extras(
            &[service("Tidal"), service("Youtube")],
            None,
            &extras,
        ));

        assert_eq!(html.matches("youtube-extra").count(), 1, "{html}");
        // Under YouTube's own section, after Tidal's
        let position = |text: &str| html.find(text).unwrap();
        assert!(
            position("youtube-extra") > position("\"settings-youtube\""),
            "{html}"
        );
        assert!(
            position("\"settings-youtube\"") > position("\"settings-tidal\""),
            "{html}"
        );
    }

    #[test]
    fn a_setting_with_choices_is_a_dropdown_of_them() {
        let settings = MusicApiSettings {
            id: "Youtube".to_string(),
            name: "YouTube".to_string(),
            logged_in: false,
            account: None,
            account_details: AccountDetails::default(),
            auth_state: moosicbox_app_models::AuthState::NotConfigured,
            supports_scan: false,
            scan_enabled: false,
            run_scan_endpoint: None,
            auth_method: None,
            settings: vec![moosicbox_app_models::SourceSetting {
                name: "preferredAudioFormat".to_string(),
                label: "Preferred audio format".to_string(),
                description: None,
                value: Some("OPUS".to_string()),
                secret: false,
                is_set: true,
                choices: vec!["AUTO".to_string(), "OPUS".to_string(), "AAC".to_string()],
            }],
        };
        let html = settings_html(&music_api_settings_content(&settings, None));

        assert!(
            html.contains("<select name=\"preferredAudioFormat\" sx-selected=\"OPUS\""),
            "{html}"
        );
        for value in ["", "AUTO", "OPUS", "AAC"] {
            assert!(
                html.contains(&format!("value=\"{value}\"")),
                "{value}: {html}"
            );
        }
        assert!(html.contains("Default"), "{html}");
        // Not a text field as well
        assert!(
            !html.contains("type=\"text\" name=\"preferredAudioFormat\""),
            "{html}"
        );
    }

    #[test]
    fn an_app_without_a_signed_in_device_can_enter_a_code() {
        let connection = Connection {
            name: "My server".to_string(),
            api_url: "http://server:8000".to_string(),
            profile: None,
            token: None,
        };
        let html = |state| {
            connection_sign_in(&connection, Some(state))
                .iter()
                .map(ToString::to_string)
                .collect::<String>()
        };

        for state in [
            SignIn::Pairing {
                user_code: "BCDF-GHJK".to_string(),
            },
            SignIn::PairingFailed("Nope".to_string()),
        ] {
            let html = html(state);
            assert!(
                html.contains(r#"hx-get="/settings/connection-pair?name=My%20server""#),
                "{html}"
            );
        }

        let html = html(SignIn::EnterCode);
        assert!(html.contains("moosicbox-server sign-in-link"), "{html}");
        assert!(html.contains(r#"name="code""#), "{html}");
        // Checking back would clear what's typed
        assert!(!html.contains("hx-trigger"), "{html}");
    }

    #[test]
    fn music_services_that_scan_have_unique_ids() {
        let service = |id: &str, scan_enabled| MusicApiSettings {
            id: id.to_string(),
            name: id.to_string(),
            logged_in: false,
            account: None,
            account_details: AccountDetails::default(),
            auth_state: moosicbox_app_models::AuthState::NotConfigured,
            supports_scan: true,
            scan_enabled,
            run_scan_endpoint: None,
            auth_method: None,
            settings: vec![],
        };
        let root = Container {
            children: music_api_settings_section(
                &[
                    service("Library", true),
                    service("Tidal", true),
                    service("Qobuz", false),
                ],
                None,
            ),
            ..Container::default()
        };

        let mut found = Vec::new();
        ids(&root, &mut found);
        let unique: BTreeSet<_> = found.iter().collect();
        assert_eq!(unique.len(), found.len(), "duplicate IDs in {found:?}");
        assert!(found.iter().any(|id| id == "run-scan-button-library"));
    }
}
