//! What this app's device may do on the server, and leaving out of a page
//! what it may not.
//!
//! The templates render everything. [`limit`] then takes away the controls
//! that need more rights than the device has, by what they'd do: their
//! [`Action`]s and the routes of the app they request. An action or route
//! that isn't known here to need less needs full rights. The server checks
//! everything itself, so this is only for what shows.

use std::sync::RwLock;

use hyperchad::{
    actions::{ActionEffect, ActionType},
    transformer::{Container, Element, Input, models::Route},
};
use moosicbox_auth_models::DeviceRights;

use crate::Action;

static RIGHTS: RwLock<DeviceRights> = RwLock::new(DeviceRights::Full);

/// The class of a control that also shows something, like the name it
/// changes: without the rights to use it, it still shows that.
pub const ALSO_SHOWS_CLASS: &str = "also-shows";

/// Sets what this device may do on the server.
///
/// # Panics
///
/// * If the lock is poisoned
pub fn set(rights: DeviceRights) {
    *RIGHTS.write().unwrap() = rights;
}

/// What this device may do on the server.
///
/// # Panics
///
/// * If the lock is poisoned
#[must_use]
pub fn current() -> DeviceRights {
    *RIGHTS.read().unwrap()
}

/// What a device with `rights` may do, for people.
#[must_use]
pub const fn label(rights: DeviceRights) -> &'static str {
    match rights {
        DeviceRights::ListenOnly => "Listen only",
        DeviceRights::Player => "Player",
        DeviceRights::Full => "Full",
    }
}

/// Requests of the app that change nothing on the server: they're about the
/// app itself. A route ending in `*` stands for all that start with it.
const APP_ONLY: &[&str] = &[
    "/connection/*",
    "/playback-sessions/select",
    "/search",
    "/settings/app",
    "/settings/connection*",
    "/settings/navigation",
    "/settings/new-connection",
    "/settings/reset",
    "/settings/select-connection",
    "/setup/*",
];

/// Requests that control playback, queues and playlists.
const PLAYER: &[&str] = &[
    "/liked-items",
    "/playback-quality",
    "/playback-sessions",
    "/playback-sessions/start",
    "/playback-target",
    "/playlists",
    "/playlists/add",
    "/playlists/tracks",
    "/settings/autoplay-related",
    "/sleep-timer",
    "/video-quality",
];

/// Pages, parts and dialogs that are only of use with player rights.
const PLAYER_PAGES: &[&str] = &["/playback-quality", "/playlists/add", "/video-quality"];

/// Pages, parts and dialogs that are only of use with full rights.
const FULL_PAGES: &[&str] = &[
    "/audio-zones/edit-players",
    "/download/confirm",
    "/downloads",
    "/excluded-files",
    "/hidden",
    "/library-items",
    "/settings/backups*",
    "/settings/devices/pending",
    "/settings/download-settings",
    "/settings/music-api-settings",
    "/settings/scan-settings",
    "/settings/server-data",
    "/settings/tunnel",
    "/settings/youtube*",
];

fn is_in(path: &str, routes: &[&str]) -> bool {
    routes.iter().any(|route| {
        route
            .strip_suffix('*')
            .map_or(*route == path, |start| path.starts_with(start))
    })
}

/// The rights that going to `url` in the app needs.
fn required_for_page(url: &str) -> DeviceRights {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    if path == "/confirm-delete" {
        // Asks before a `DELETE` of its `url`, whose slashes and `?` are
        // percent-encoded
        let deletes = query.split('&').find_map(|x| x.strip_prefix("url="));
        return deletes.map_or(DeviceRights::Full, |url| {
            required_for_change(&url.replace("%2F", "/").replace("%3F", "?"))
        });
    }
    if is_in(path, FULL_PAGES) {
        DeviceRights::Full
    } else if is_in(path, PLAYER_PAGES) {
        DeviceRights::Player
    } else {
        DeviceRights::ListenOnly
    }
}

/// Whether going to `url` in the app is of use to this device.
///
/// # Panics
///
/// * If the lock is poisoned
#[must_use]
pub fn may_open(url: &str) -> bool {
    required_for_page(url) <= current()
}

/// The rights that a request to `url` in the app that isn't a `GET` needs.
fn required_for_change(url: &str) -> DeviceRights {
    let path = url.split('?').next().unwrap_or(url);
    if is_in(path, APP_ONLY) {
        DeviceRights::ListenOnly
    } else if is_in(path, PLAYER) {
        DeviceRights::Player
    } else {
        DeviceRights::Full
    }
}

fn required_for_route(route: &Route) -> DeviceRights {
    match route {
        Route::Get { route, .. } => required_for_page(route),
        Route::Post { route, .. }
        | Route::Put { route, .. }
        | Route::Delete { route, .. }
        | Route::Patch { route, .. } => required_for_change(route),
    }
}

impl Action {
    /// The rights that doing this needs.
    #[must_use]
    pub const fn required_rights(&self) -> DeviceRights {
        match self {
            Self::RefreshVisualization
            | Self::ShowSpectrum { .. }
            | Self::ShowVideoMenu { .. }
            | Self::ShowTrackMenu { .. }
            | Self::ShowAlbumMenu { .. }
            | Self::ShowArtistMenu { .. } => DeviceRights::ListenOnly,
            Self::Download { .. } => DeviceRights::Full,
            Self::TogglePlayback
            | Self::PreviousTrack
            | Self::NextTrack
            | Self::SetVolume
            | Self::ToggleMute
            | Self::PlayOnChosenTarget
            | Self::PlayOnSessionTarget
            | Self::SeekCurrentTrackPercent
            | Self::PlayAlbum { .. }
            | Self::AddAlbumToQueue { .. }
            | Self::PlayAlbumNext { .. }
            | Self::PlayAlbumStartingAtTrackId { .. }
            | Self::PlayArtist { .. }
            | Self::QueueArtist { .. }
            | Self::PlayTracks { .. }
            | Self::QueueTracks { .. }
            | Self::PlayTrackList { .. }
            | Self::QueueTrackList { .. }
            | Self::PlayVideos { .. }
            | Self::PlayVideoFrom { .. }
            | Self::QueueVideos { .. }
            | Self::PlayChannel { .. }
            | Self::QueueChannel { .. }
            | Self::PlayVideoPlaylist { .. }
            | Self::QueueVideoPlaylist { .. }
            | Self::DropInQueue { .. }
            | Self::MoveInQueue { .. }
            | Self::DropInPlaylist { .. }
            | Self::MoveInPlaylist { .. }
            | Self::PlayQueuePosition { .. }
            | Self::RemoveFromQueue { .. }
            | Self::ClearQueue
            | Self::ShuffleQueue
            | Self::ToggleShuffle
            | Self::CycleRepeat => DeviceRights::Player,
        }
    }
}

/// The most that any of `rights` needs.
fn most(rights: impl Iterator<Item = DeviceRights>) -> DeviceRights {
    rights.max().unwrap_or(DeviceRights::ListenOnly)
}

fn required_for_effects(effects: &[ActionEffect]) -> DeviceRights {
    most(effects.iter().map(|x| required_for_action(&x.action)))
}

fn required_for_action(action: &ActionType) -> DeviceRights {
    match action {
        ActionType::Custom { action } => {
            Action::try_from(action).map_or(DeviceRights::Full, |x| x.required_rights())
        }
        ActionType::Navigate { url } => required_for_page(url),
        ActionType::Event { action, .. } | ActionType::Parameterized { action, .. } => {
            required_for_action(action)
        }
        ActionType::Multi(actions) => most(actions.iter().map(required_for_action)),
        ActionType::MultiEffect(effects) => required_for_effects(effects),
        ActionType::Logic(logic) => {
            required_for_effects(&logic.actions).max(required_for_effects(&logic.else_actions))
        }
        ActionType::NoOp
        | ActionType::Let { .. }
        | ActionType::Style { .. }
        | ActionType::UiState { .. }
        | ActionType::Input(_)
        | ActionType::Log { .. } => DeviceRights::ListenOnly,
    }
}

/// Takes the controls that need more than `rights` out of `container`.
/// Returns whether there's anything left of it to show.
///
/// A control goes away, except for one that also shows something
/// ([`ALSO_SHOWS_CLASS`]), which stays as plain content. Anything else, like
/// the part of a page that a menu opens from, only no longer reacts.
#[must_use]
pub fn limit(container: &mut Container, rights: DeviceRights) -> bool {
    if rights == DeviceRights::Full {
        return true;
    }

    let route_allowed = container
        .route
        .as_ref()
        .is_none_or(|route| required_for_route(route) <= rights);
    let actions = container.actions.len();
    container
        .actions
        .retain(|action| required_for_action(&action.effect.action) <= rights);
    let link_allowed = match &container.element {
        Element::Anchor {
            href: Some(href), ..
        } => required_for_page(href) <= rights,
        _ => true,
    };

    if !route_allowed || !link_allowed || container.actions.len() < actions {
        let also_shows = container.classes.iter().any(|x| x == ALSO_SHOWS_CLASS);
        match &container.element {
            Element::Input {
                input: Input::Text { value, .. },
                ..
            } if also_shows => {
                let value = value.clone().unwrap_or_default();
                container.children = vec![Container {
                    element: Element::Text { value },
                    ..Container::default()
                }];
                container.element = Element::Div;
            }
            Element::Button { .. } if also_shows => container.element = Element::Div,
            Element::Anchor { .. }
            | Element::Button { .. }
            | Element::Form { .. }
            | Element::Input { .. }
            | Element::Select { .. }
            | Element::Textarea { .. } => return false,
            _ => {}
        }
        container.route = container.route.take().filter(|_| route_allowed);
        container.cursor = None;
    }

    let had_children = !container.children.is_empty();
    container.children.retain_mut(|child| limit(child, rights));

    // A list item was there for the control in it
    !(had_children
        && container.children.is_empty()
        && matches!(container.element, Element::ListItem))
}

#[cfg(test)]
mod tests {
    use hyperchad::template::{Containers, container};

    use super::*;

    /// What `containers` look like to a device with `rights`.
    fn shown(containers: Containers, rights: DeviceRights) -> String {
        containers
            .into_iter()
            .filter_map(|mut x| limit(&mut x, rights).then(|| x.to_string()))
            .collect()
    }

    /// Which levels see `containers` with `text` in them.
    fn who_sees(containers: &Containers, text: &str) -> Vec<DeviceRights> {
        DeviceRights::ALL
            .into_iter()
            .filter(|rights| shown(containers.clone(), *rights).contains(text))
            .collect()
    }

    const PLAYERS: [DeviceRights; 2] = [DeviceRights::Player, DeviceRights::Full];

    #[test_log::test]
    fn controls_show_to_who_may_use_them() {
        let playback = container! { button fx-click=(Action::NextTrack) { "Next" } };
        assert_eq!(who_sees(&playback, "Next"), PLAYERS);

        let playlist = container! { button hx-post="/playlists/tracks?playlistId=1" { "Add" } };
        assert_eq!(who_sees(&playlist, "Add"), PLAYERS);

        let settings = container! {
            form hx-post="/settings/tunnel" { button type=submit { "Save" } }
        };
        assert_eq!(who_sees(&settings, "Save"), [DeviceRights::Full]);

        let app = container! { button hx-post="/connection/reconnect" { "Retry" } };
        assert_eq!(who_sees(&app, "Retry"), DeviceRights::ALL);

        let link = container! { ul { li { anchor href="/hidden" { "Hidden" } } } };
        assert_eq!(who_sees(&link, "Hidden"), [DeviceRights::Full]);
        assert!(!shown(link, DeviceRights::Player).contains("<li"));
    }

    #[test_log::test]
    fn what_isnt_known_needs_full_rights() {
        let request = container! { button hx-delete="/something-new" { "Go" } };
        assert_eq!(who_sees(&request, "Go"), [DeviceRights::Full]);

        let action = container! {
            button fx-click=(ActionType::Custom { action: "new".to_string() }) { "Go" }
        };
        assert_eq!(who_sees(&action, "Go"), [DeviceRights::Full]);
    }

    #[test_log::test]
    fn asking_whether_to_delete_needs_what_deleting_needs() {
        for (url, rights) in [
            ("/playlists?id=1", DeviceRights::Player),
            ("/settings/connections?name=a", DeviceRights::ListenOnly),
            ("/audio-zones?id=1", DeviceRights::Full),
        ] {
            let ask = crate::confirm_delete_url("Delete \"a & url=b\"?", url);
            assert_eq!(required_for_page(&ask), rights, "{url}");
        }
    }

    #[test_log::test]
    fn an_action_inside_another_counts() {
        let playback = container! {
            button fx-click=(vec![
                ActionEffect::from(ActionType::hide_by_id("dialog")),
                ActionType::from(Action::ClearQueue).into(),
            ]) { "Clear" }
        };
        assert_eq!(who_sees(&playback, "Clear"), PLAYERS);
    }

    #[test_log::test]
    fn what_a_control_shows_stays_without_the_control() {
        let name = container! {
            input .also-shows type=text name="name" value="My list" hx-patch="/playlists?id=1";
        };
        let html = shown(name.clone(), DeviceRights::ListenOnly);
        assert!(
            html.contains("My list") && !html.contains("<input"),
            "{html}"
        );
        assert!(shown(name, DeviceRights::Player).contains("<input"));
    }

    #[test_log::test]
    fn content_stays_but_no_longer_reacts() {
        let item = container! {
            div fx-drop=(Action::DropInQueue { to: 1 }) { "Track" }
        };
        assert!(shown(item.clone(), DeviceRights::Player).contains("DropInQueue"));
        let html = shown(item, DeviceRights::ListenOnly);
        assert!(
            html.contains("Track") && !html.contains("DropInQueue"),
            "{html}"
        );
    }
}
