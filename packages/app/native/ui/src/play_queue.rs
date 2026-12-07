//! Play queue UI components.
//!
//! This module provides UI templates for displaying the current play queue,
//! including playback history, current track, and upcoming tracks.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    actions::{ActionType, Target},
    template::{Containers, container},
    transformer::models::LayoutOverflow,
};
use moosicbox_music_models::api::ApiTrack;

use crate::{Action, OnClick, public_img, state::State};

/// Renders a single track in the play queue.
///
/// Clicking the cover plays the queue from this track, and the cross removes
/// it. Upcoming tracks move up and down among themselves. The current track
/// can't be removed, and played tracks are dimmed. `last` is the queue's last
/// position.
fn render_play_queue_item(
    state: &State,
    track: &ApiTrack,
    position: u16,
    current: u16,
    last: u16,
) -> Containers {
    let Some(connection) = &state.connection else {
        return container! {};
    };

    let album_page_url = crate::albums::album_page_url(
        &track.album_id.to_string(),
        false,
        Some(&track.api_source),
        Some(&track.track_source),
        track.sample_rate,
        track.bit_depth,
    );
    let artist_page_url = crate::artists::artist_page_url(&track.artist_id.to_string());
    let cover_size = 50;
    let icon_size = 20;

    container! {
        div
            direction=row
            gap=10
            align-items=center
            opacity=[(position < current).then_some(0.5)]
        {
            button
                width=(cover_size)
                height=(cover_size)
                fx-click=(Action::PlayQueuePosition { position })
            {
                (crate::albums::album_cover_img_from_track(&connection.api_url, track, cover_size))
            }
            div flex=1 {
                anchor href=(album_page_url) { (track.title) " - " (track.album) }
                anchor href=(artist_page_url) { (track.artist) }
            }
            @if position > current + 1 {
                (move_button(public_img!("chevron-up-white.svg"), position, position - 1))
            }
            @if position > current && position < last {
                (move_button(public_img!("chevron-down-white.svg"), position, position + 1))
            }
            @if position != current {
                button
                    width=(icon_size)
                    height=(icon_size)
                    fx-click=(Action::RemoveFromQueue { position })
                {
                    image
                        width=(icon_size)
                        height=(icon_size)
                        src=(public_img!("cross-white.svg"));
                }
            }
        }
    }
}

/// DOM element ID of the upcoming queue track at `position`, which it can be
/// dragged by.
#[must_use]
pub fn queue_item_id(position: u16) -> String {
    format!("queue-item-{position}")
}

/// The queue position a [`queue_item_id`] names.
#[must_use]
pub fn queue_item_position(id: &str) -> Option<u16> {
    id.strip_prefix("queue-item-")?.parse().ok()
}

/// Wraps an upcoming queue track so it can be dragged onto another upcoming
/// track, which moves it there.
fn draggable_queue_item(position: u16, item: &Containers) -> Containers {
    crate::draggable(
        &queue_item_id(position),
        &Action::DropInQueue { to: position },
        item,
    )
}

/// Renders a button that moves the track at `from` in the queue to `to`.
fn move_button(icon: &str, from: u16, to: u16) -> Containers {
    let icon_size = 20;

    container! {
        button width=(icon_size) height=(icon_size) fx-click=(Action::MoveInQueue { from, to }) {
            image width=(icon_size) height=(icon_size) src=(icon);
        }
    }
}

/// DOM element ID for where the play queue's current track starts.
pub const PLAY_QUEUE_CURRENT_ID: &str = "play-queue-current";
/// DOM element ID for the play queue panel's tracks, which a change to the
/// queue replaces while the panel stays open.
pub const PLAY_QUEUE_CONTENT_ID: &str = "play-queue-content";

/// Renders the play queue panel, hidden until it's opened.
///
/// Displays the current playback queue including played history, current track,
/// and upcoming tracks with interactive controls.
#[must_use]
pub fn play_queue(state: &State) -> Containers {
    container! {
        div
            #play-queue
            width=calc(min(500, 30%))
            height=calc(100% - 200)
            visibility=hidden
            background=#282a2b
            border-top-left-radius=10
            border-bottom-left-radius=10
            position=absolute
            bottom=170
            right=0
            fx-click-outside=fx { hide_self() }
        {
            (play_queue_content(state))
        }
    }
}

/// Renders the play queue panel's tracks: played history, the current
/// track and the upcoming ones.
///
/// Only tracks have rows until the queue renders items through `Playable`
/// (spec/media Phase 7); every item keeps its position.
#[must_use]
pub fn play_queue_content(state: &State) -> Containers {
    let (queue, current) = state
        .player
        .playback
        .as_ref()
        .map_or((&[][..], 0), |x| (x.items.as_slice(), x.position));

    let positioned = || {
        (0..)
            .zip(queue)
            .filter_map(|(position, item)| Some((position, item.as_track()?)))
    };
    let history = positioned().take_while(|(position, _)| *position < current);
    let mut upcoming = positioned()
        .skip_while(|(position, _)| *position <= current)
        .peekable();
    let current_track = queue
        .get(usize::from(current))
        .and_then(|item| item.as_track());
    let last = u16::try_from(queue.len().saturating_sub(1)).unwrap_or(u16::MAX);

    container! {
        div id=(PLAY_QUEUE_CONTENT_ID) overflow-y=auto {
            div padding=20 gap=10 {
                // The buttons wrap below the title: the panel is narrow.
                div gap=10 {
                    h1 { "Play queue" }
                    div direction=row overflow-x=(LayoutOverflow::Wrap { grid: false }) gap=5 {
                        @if current_track.is_some() {
                            (queue_button("Now playing", ActionType::scroll_into_view_by_id(Target::literal(PLAY_QUEUE_CURRENT_ID))))
                        }
                        @if !queue.is_empty() {
                            (queue_button("Save as playlist", OnClick::Get("/playlists/add?queue=true".into())))
                        }
                        @if queue.len() > 1 {
                            (queue_button("Shuffle", Action::ShuffleQueue))
                            (queue_button("Clear", Action::ClearQueue))
                        }
                    }
                }
                @for (position, track) in history {
                    (render_play_queue_item(state, track, position, current, last))
                }
                @if let Some(track) = current_track {
                    div id=(PLAY_QUEUE_CURRENT_ID) direction=row {
                        "Playing from: "
                        anchor href=(
                            crate::albums::album_page_url(
                                &track.album_id.to_string(),
                                false,
                                Some(&track.api_source),
                                Some(&track.track_source),
                                track.sample_rate,
                                track.bit_depth
                            )
                        ) {
                            (track.album)
                        }
                    }
                    (render_play_queue_item(state, track, current, current, last))
                }
                @if upcoming.peek().is_some() {
                    div { "Next up:" }
                }
                @for (position, track) in upcoming {
                    (draggable_queue_item(position, &render_play_queue_item(state, track, position, current, last)))
                }
            }
        }
    }
}

/// Renders one of the play queue's header buttons.
fn queue_button(label: &str, on_click: impl Into<OnClick>) -> Containers {
    match on_click.into() {
        OnClick::Action(action) => container! {
            button
                border-radius=5
                background=#111
                border="2, #222"
                padding-x=10
                padding-y=5
                fx-click=(action)
            {
                (label)
            }
        },
        OnClick::Get(route) => container! {
            button
                border-radius=5
                background=#111
                border="2, #222"
                padding-x=10
                padding-y=5
                hx-get=(route)
            {
                (label)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::api::ApiTrack;

    use super::*;
    use crate::state::{PlaybackState, PlayerState};

    #[test_log::test]
    fn test_queue_item_ids_name_their_position() {
        assert_eq!(queue_item_position(&queue_item_id(7)), Some(7));
        assert_eq!(queue_item_position("something-else"), None);
    }

    #[test_log::test]
    fn test_only_upcoming_tracks_can_be_dragged() {
        let state = State {
            connection: Some(moosicbox_app_models::Connection {
                name: "Test".into(),
                api_url: "http://host".into(),
                profile: None,
                token: None,
            }),
            player: PlayerState {
                playback: Some(PlaybackState {
                    session_id: 1,
                    playing: true,
                    position: 1,
                    seek: 0.0,
                    volume: 1.0,
                    items: vec![ApiTrack::default().into(); 4],
                    repeat: moosicbox_session_models::RepeatMode::default(),
                    shuffle: false,
                    buffering: false,
                }),
            },
            ..State::default()
        };
        let html: String = play_queue(&state).iter().map(ToString::to_string).collect();

        assert!(!html.contains(&queue_item_id(0)), "played tracks stay put");
        assert!(
            !html.contains(&queue_item_id(1)),
            "the current track stays put"
        );
        assert!(html.contains(&queue_item_id(2)) && html.contains(&queue_item_id(3)));
    }
}
