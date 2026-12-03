//! Audio zone management UI components.
//!
//! This module provides UI templates for choosing where playback goes, and for
//! creating, renaming and deleting audio zones and choosing their players.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_audio_zone_models::{ApiAudioZoneWithSession, ApiPlayer};
use moosicbox_session_models::{ApiConnection, PlaybackTarget};

use crate::{AUDIO_ZONES_CONTENT_ID, albums::encode_query_value, confirm_delete_url, public_img};

const ICON_SIZE: u16 = 20;
const ACTIVE_BACKGROUND: &str = "#333";

/// Renders the audio zones list content.
///
/// Lists each connection's players and every audio zone. Picking one makes it
/// the playback target, which stays highlighted. Zones can be renamed,
/// deleted, and given players from any connection.
#[must_use]
pub fn audio_zones(
    zones: &[ApiAudioZoneWithSession],
    connections: &[ApiConnection],
    playback_target: Option<&PlaybackTarget>,
) -> Containers {
    container! {
        div id=(AUDIO_ZONES_CONTENT_ID) gap=20 padding-y=10 {
            @for connection in connections.iter().filter(|x| !x.players.is_empty()) {
                div gap=5 {
                    (heading(public_img!("speaker-white.svg"), &format!("{} players", connection.name)))
                    @for player in &connection.players {
                        @let target = PlaybackTarget::ConnectionOutput {
                            connection_id: connection.connection_id.clone(),
                            output_id: player.audio_output_id.clone(),
                        };
                        (target_button(&player.name, &target, playback_target))
                    }
                }
            }
            div gap=10 {
                (heading(public_img!("speaker-white.svg"), "Zones"))
                @if zones.is_empty() {
                    "No audio zones"
                }
                @for zone in zones {
                    (zone_card(zone, connections, playback_target))
                }
            }
        }
    }
}

/// Renders an audio zone: its target button, rename field, delete button,
/// and a toggle for each player it can play on.
fn zone_card(
    zone: &ApiAudioZoneWithSession,
    connections: &[ApiConnection],
    playback_target: Option<&PlaybackTarget>,
) -> Containers {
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
                div flex=1 { (target_button(&zone.name, &target, playback_target)) }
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
            @for connection in connections {
                @for player in &connection.players {
                    @let in_zone = zone.players.iter().any(|x| x.player_id == player.player_id);
                    (zone_player_toggle(zone.id, connection, player, in_zone))
                }
            }
        }
    }
}

/// Renders a player as a toggle for membership in an audio zone. Players of
/// connections that are gone are dimmed.
fn zone_player_toggle(
    zone_id: u64,
    connection: &ApiConnection,
    player: &ApiPlayer,
    in_zone: bool,
) -> Containers {
    let url = format!(
        "/audio-zones/players?id={zone_id}&playerId={}&enabled={}",
        player.player_id, !in_zone
    );

    container! {
        button
            direction=row
            gap=5
            align-items=center
            opacity=[(!connection.alive).then_some(0.5)]
            hx-post=(url)
        {
            image
                width=(ICON_SIZE)
                height=(ICON_SIZE)
                src=(if in_zone {
                    public_img!("audio-white.svg")
                } else {
                    public_img!("audio-off-white.svg")
                });
            (connection.name) " - " (player.name)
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
            direction=row
            gap=5
            align-items=center
            padding=5
            border-radius=5
            background=(if active { ACTIVE_BACKGROUND } else { "transparent" })
            hx-post=(playback_target_url(target))
        {
            image
                width=(ICON_SIZE)
                height=(ICON_SIZE)
                src=(public_img!("audio-white.svg"));
            (name)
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
