//! Audio zone management UI components.
//!
//! This module provides UI templates for choosing where playback goes, and for
//! creating, renaming and deleting audio zones and choosing their players.
//!
//! The panel keeps the common case simple, picking where to play, while
//! everything stays reachable: zones and their players, outputs a device
//! lost (grayed while something uses them), and offline devices (collapsed,
//! with a way to forget them).

#![allow(clippy::module_name_repetitions)]

use std::collections::BTreeSet;

use hyperchad::template::{Containers, container};
use moosicbox_audio_zone_models::{ApiAudioZoneWithSession, ApiPlayer};
use moosicbox_session_models::{ApiConnection, PlaybackTarget};

use crate::{AUDIO_ZONES_CONTENT_ID, albums::encode_query_value, confirm_delete_url, public_img};

const ICON_SIZE: u16 = 20;
const ACTIVE_BACKGROUND: &str = "#333";

/// Everything the outputs panel shows.
pub struct OutputsView<'a> {
    /// The audio zones.
    pub zones: &'a [ApiAudioZoneWithSession],
    /// Every connection the server knows, online or not, with its players.
    pub connections: &'a [ApiConnection],
    /// This app's own connection.
    pub own_connection_id: Option<&'a str>,
    /// Where playback goes now.
    pub target: Option<&'a PlaybackTarget>,
    /// Players something uses: a zone, a session, or the chosen target.
    /// These stay listed, grayed, when their device stops having them.
    pub used_players: &'a BTreeSet<u64>,
}

impl OutputsView<'_> {
    /// Whether to list `player`: an output its device has, or one it lost
    /// that something still uses, so it doesn't just vanish.
    fn lists(&self, player: &ApiPlayer) -> bool {
        player.available || self.used_players.contains(&player.player_id)
    }

    fn is_own(&self, connection: &ApiConnection) -> bool {
        self.own_connection_id == Some(connection.connection_id.as_str())
    }

    /// The online connections with outputs to list, this app's first.
    fn online(&self) -> Vec<&ApiConnection> {
        let mut online = self
            .connections
            .iter()
            .filter(|connection| connection.alive || self.is_own(connection))
            .filter(|connection| connection.players.iter().any(|player| self.lists(player)))
            .collect::<Vec<_>>();
        online.sort_by_key(|connection| !self.is_own(connection));
        online
    }

    fn offline(&self) -> Vec<&ApiConnection> {
        self.connections
            .iter()
            .filter(|connection| !connection.alive && !self.is_own(connection))
            .collect()
    }
}

/// Renders the outputs panel: this device's outputs, then other online
/// devices', then the audio zones, with offline devices tucked away at the
/// end. Picking an output or zone plays there.
#[must_use]
pub fn audio_zones(view: &OutputsView<'_>) -> Containers {
    let offline = view.offline();

    container! {
        div id=(AUDIO_ZONES_CONTENT_ID) gap=20 padding-y=10 {
            @for connection in view.online() {
                (device_outputs(connection, view))
            }
            div gap=10 {
                (heading(public_img!("speaker-white.svg"), "Zones"))
                @if view.zones.is_empty() {
                    div color=#888 { "Zones play on several outputs at once. Create one with New." }
                }
                @for zone in view.zones {
                    (zone_card(zone, view))
                }
            }
            @if !offline.is_empty() {
                (offline_devices(&offline))
            }
        }
    }
}

/// Renders a device's outputs under its name.
fn device_outputs(connection: &ApiConnection, view: &OutputsView<'_>) -> Containers {
    let title = if view.is_own(connection) {
        format!("This device ({})", connection.name)
    } else {
        connection.name.clone()
    };

    container! {
        div gap=5 {
            (heading(public_img!("speaker-white.svg"), &title))
            @for player in connection.players.iter().filter(|player| view.lists(player)) {
                (output_row(connection, player, view.target))
            }
        }
    }
}

/// Renders an output: a button that plays there, or, when its device no
/// longer has it, a grayed entry saying so.
fn output_row(
    connection: &ApiConnection,
    player: &ApiPlayer,
    target: Option<&PlaybackTarget>,
) -> Containers {
    if !player.available {
        return unavailable(&player.name);
    }

    let output = PlaybackTarget::ConnectionOutput {
        connection_id: connection.connection_id.clone(),
        output_id: player.audio_output_id.clone(),
    };
    target_button(&player.name, &output, target)
}

/// Renders an output its device no longer has.
fn unavailable(name: &str) -> Containers {
    container! {
        div direction=row gap=5 align-items=center padding=5 opacity=0.5 {
            image width=(ICON_SIZE) height=(ICON_SIZE) src=(public_img!("audio-off-white.svg"));
            (name)
            div color=#888 { "Not available" }
        }
    }
}

/// Renders an audio zone: its target button, rename field and delete button,
/// its players, and a way to change them.
fn zone_card(zone: &ApiAudioZoneWithSession, view: &OutputsView<'_>) -> Containers {
    let target = PlaybackTarget::AudioZone {
        audio_zone_id: zone.id,
    };
    let zone_url = format!("/audio-zones?id={}", zone.id);
    let confirm_delete = confirm_delete_url(
        &format!("Delete the audio zone \"{}\"?", zone.name),
        &zone_url,
    );

    container! {
        div gap=5 padding=10 border-radius=10 background=#181818 {
            div direction=row gap=10 align-items=center {
                div flex=1 { (target_button(&zone.name, &target, view.target)) }
                input
                    type=text
                    name="name"
                    value=(zone.name)
                    width=150
                    hx-patch=(zone_url)
                    hx-trigger="change";
                button hx-get=(confirm_delete) width=(ICON_SIZE) height=(ICON_SIZE) {
                    image
                        width=(ICON_SIZE)
                        height=(ICON_SIZE)
                        src=(public_img!("trash-white.svg"));
                }
            }
            @if zone.players.is_empty() {
                div color=#888 { "No players yet, so this zone plays nowhere." }
            }
            @for player in &zone.players {
                @let device = device_name(view.connections, player.player_id);
                @let label = format!("{device} - {}", player.name);
                @if player.available {
                    div direction=row gap=5 align-items=center padding-x=5 {
                        image width=(ICON_SIZE) height=(ICON_SIZE) src=(public_img!("audio-white.svg"));
                        (label)
                    }
                } @else {
                    (unavailable(&label))
                }
            }
            div direction=row {
                button
                    hx-get=(format!("/audio-zones/edit-players?id={}", zone.id))
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    "Edit players"
                }
            }
        }
    }
}

/// The name of the device that has the player `player_id`.
fn device_name(connections: &[ApiConnection], player_id: u64) -> &str {
    connections
        .iter()
        .find(|connection| connection.players.iter().any(|p| p.player_id == player_id))
        .map_or("Unknown device", |connection| connection.name.as_str())
}

/// DOM element ID for the offline devices list, collapsed at first.
pub const OFFLINE_DEVICES_ID: &str = "offline-devices";

/// Renders the offline devices, collapsed behind a toggle, each with a way
/// to forget it.
fn offline_devices(offline: &[&ApiConnection]) -> Containers {
    container! {
        div gap=5 {
            button
                direction=row
                gap=5
                align-items=center
                color=#aaa
                fx-click=fx { element_by_id(OFFLINE_DEVICES_ID).toggle_display() }
            {
                image width=(ICON_SIZE) height=(ICON_SIZE) src=(public_img!("chevron-down-white.svg"));
                (format!("Offline devices ({})", offline.len()))
            }
            div id=(OFFLINE_DEVICES_ID) hidden=(true) gap=5 {
                @for connection in offline {
                    div direction=row gap=10 align-items=center padding-x=5 {
                        div flex=1 color=#888 {
                            (connection.name)
                            " - "
                            (outputs_count(connection.players.len()))
                        }
                        button
                            hx-get=(confirm_delete_url(
                                &format!("Forget \"{}\"? It comes back if it connects again.", connection.name),
                                &format!(
                                    "/audio-zones/devices?connectionId={}",
                                    encode_query_value(&connection.connection_id)
                                ),
                            ))
                            border-radius=5
                            background=#26292b
                            border="1, #3a3d40"
                            padding-x=10
                            padding-y=5
                        {
                            "Forget"
                        }
                    }
                }
            }
        }
    }
}

fn outputs_count(count: usize) -> String {
    if count == 1 {
        "1 output".to_string()
    } else {
        format!("{count} outputs")
    }
}

/// Renders the dialog that chooses a zone's players, grouped by device:
/// online devices first, offline ones dimmed. Outputs a device lost are
/// listed only while the zone still has them.
#[must_use]
pub fn zone_players_dialog(zone: &ApiAudioZoneWithSession, view: &OutputsView<'_>) -> Containers {
    let in_zone = |player: &ApiPlayer| zone.players.iter().any(|p| p.player_id == player.player_id);
    let mut devices = view.connections.iter().collect::<Vec<_>>();
    devices.sort_by_key(|connection| (!connection.alive, !view.is_own(connection)));

    crate::dialog(&container! {
        h2 { (format!("Players in {}", zone.name)) }
        div gap=15 max-height=400 overflow-y=auto {
            @for connection in devices {
                @let players = connection
                    .players
                    .iter()
                    .filter(|player| player.available || in_zone(player))
                    .collect::<Vec<_>>();
                @if !players.is_empty() {
                    div gap=5 opacity=[(!connection.alive).then_some(0.5)] {
                        div color=#aaa {
                            (connection.name)
                            @if !connection.alive { " (offline)" }
                        }
                        @for player in players {
                            (zone_player_toggle(zone.id, player, in_zone(player)))
                        }
                    }
                }
            }
        }
        div direction=row justify-content=end {
            (crate::dialog_button(crate::DialogChoice::Dismiss("Done")))
        }
    })
}

/// Renders a toggle adding a player to a zone, or removing it.
fn zone_player_toggle(zone_id: u64, player: &ApiPlayer, in_zone: bool) -> Containers {
    let url = format!(
        "/audio-zones/players?id={zone_id}&playerId={}&enabled={}",
        player.player_id, !in_zone
    );

    container! {
        button direction=row gap=5 align-items=center hx-post=(url) {
            image
                width=(ICON_SIZE)
                height=(ICON_SIZE)
                src=(if in_zone {
                    public_img!("checkmark-white.svg")
                } else {
                    public_img!("audio-off-white.svg")
                });
            (player.name)
            @if !player.available {
                div color=#888 { "Not available" }
            }
        }
    }
}

/// Renders a button that makes `target` the playback target, highlighted
/// while it is the current one.
fn target_button(
    name: &str,
    target: &PlaybackTarget,
    playback_target: Option<&PlaybackTarget>,
) -> Containers {
    let active = playback_target == Some(target);

    container! {
        button
            .also-shows
            direction=row
            gap=5
            align-items=center
            padding=5
            border-radius=5
            background=[active.then_some(ACTIVE_BACKGROUND)]
            hx-post=(playback_target_url(target))
        {
            image
                width=(ICON_SIZE)
                height=(ICON_SIZE)
                src=(public_img!("audio-white.svg"));
            (name)
            @if active {
                image width=(ICON_SIZE) height=(ICON_SIZE) src=(public_img!("checkmark-white.svg"));
            }
        }
    }
}

/// Renders a section heading with an icon.
fn heading(icon: &str, title: &str) -> Containers {
    container! {
        h2 direction=row gap=5 align-items=center {
            image width=(ICON_SIZE) height=(ICON_SIZE) src=(icon);
            (title)
        }
    }
}

/// Builds the URL that makes `target` the playback target.
#[must_use]
pub fn playback_target_url(target: &PlaybackTarget) -> String {
    match target {
        PlaybackTarget::AudioZone { audio_zone_id } => {
            format!("/playback-target?audioZoneId={audio_zone_id}")
        }
        PlaybackTarget::ConnectionOutput {
            connection_id,
            output_id,
        } => format!(
            "/playback-target?connectionId={}&outputId={}",
            encode_query_value(connection_id),
            encode_query_value(output_id),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(player_id: u64, name: &str, available: bool) -> ApiPlayer {
        ApiPlayer {
            player_id,
            audio_output_id: format!("cpal:{name}"),
            name: name.into(),
            playing: false,
            available,
        }
    }

    fn connection(id: &str, alive: bool, players: Vec<ApiPlayer>) -> ApiConnection {
        ApiConnection {
            connection_id: id.into(),
            name: format!("{id} device"),
            alive,
            players,
        }
    }

    fn render(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn panel(
        zones: &[ApiAudioZoneWithSession],
        connections: &[ApiConnection],
        used: &[u64],
    ) -> String {
        let used = used.iter().copied().collect::<BTreeSet<_>>();
        render(&audio_zones(&OutputsView {
            zones,
            connections,
            own_connection_id: Some("laptop"),
            target: None,
            used_players: &used,
        }))
    }

    #[test]
    fn this_device_comes_first_and_offline_devices_are_tucked_away() {
        let html = panel(
            &[],
            &[
                connection("desk", true, vec![player(1, "Desk Speakers", true)]),
                connection("old", false, vec![player(2, "Old Output", true)]),
                connection("laptop", true, vec![player(3, "Laptop Speakers", true)]),
            ],
            &[],
        );

        let own = html
            .find("This device (laptop device)")
            .expect("own device");
        let desk = html.find("desk device").expect("other online device");
        let offline = html.find("Offline devices (1)").expect("offline section");
        assert!(own < desk && desk < offline);
        assert!(
            !html.contains("Old Output"),
            "offline outputs aren't offered"
        );
    }

    #[test]
    fn lost_outputs_stay_grayed_only_while_something_uses_them() {
        let connections = [connection(
            "laptop",
            true,
            vec![
                player(1, "Speakers", true),
                player(2, "Headphones", false),
                player(3, "Old Alias", false),
            ],
        )];

        let html = panel(&[], &connections, &[2]);
        assert!(html.contains("Headphones") && html.contains("Not available"));
        assert!(
            !html.contains("Old Alias"),
            "unused lost outputs stay hidden"
        );
    }

    #[test]
    fn zones_list_only_their_own_players() {
        let connections = [connection(
            "laptop",
            true,
            vec![player(1, "Speakers", true), player(2, "Headphones", true)],
        )];
        let zones = [ApiAudioZoneWithSession {
            id: 7,
            session_id: 1,
            name: "Kitchen".into(),
            players: vec![player(1, "Speakers", true)],
        }];

        let html = panel(&zones, &connections, &[1]);
        assert_eq!(html.matches("laptop device - Speakers").count(), 1);
        assert!(!html.contains("laptop device - Headphones"));
        assert!(html.contains("/audio-zones/edit-players?id=7"));
    }

    #[test]
    fn playback_target_url_identifies_zones_and_outputs() {
        assert_eq!(
            playback_target_url(&PlaybackTarget::AudioZone { audio_zone_id: 3 }),
            "/playback-target?audioZoneId=3"
        );
        assert_eq!(
            playback_target_url(&PlaybackTarget::ConnectionOutput {
                connection_id: "abc 1".to_string(),
                output_id: "out/2".to_string(),
            }),
            "/playback-target?connectionId=abc%201&outputId=out%2F2"
        );
    }
}
