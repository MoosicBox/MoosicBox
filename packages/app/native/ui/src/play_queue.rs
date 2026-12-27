//! Play queue UI components.
//!
//! This module provides UI templates for displaying the current play queue,
//! including playback history, the current item, and the upcoming ones.
//! Tracks and videos show alike through `Playable`: a video's channel takes
//! the artist's place and its thumbnail the cover's.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    actions::{ActionType, Target},
    template::{Containers, container},
    transformer::models::LayoutOverflow,
};
use moosicbox_media_models::{ApiMediaItem, MediaRef, Playable as _};

use crate::{Action, FOOTER_HEIGHT, OnClick, media, public_img, state::State};

/// Renders a single item in the play queue: its artwork, its title (with a
/// track's album) and its subtitle (a track's artist, a video's channel).
///
/// Clicking the cover plays the queue from this item, and the cross removes
/// it. Upcoming items move up and down among themselves. The current item
/// can't be removed, and played items are dimmed. `last` is the queue's last
/// position.
fn render_play_queue_item(
    state: &State,
    item: &ApiMediaItem,
    position: u16,
    current: u16,
    last: u16,
) -> Containers {
    let Some(connection) = &state.connection else {
        return container! {};
    };

    let title = match item {
        ApiMediaItem::Track(track) => container! { (track.title) " - " (track.album) },
        ApiMediaItem::Video(video) => container! { (video.title) },
    };
    let title_url = media::item_page_url(item);
    let subtitle_url = media::subtitle_page_url(item);
    let cover_size = 50;
    let icon_size = 20;
    let media_ref = item.media_ref();

    container! {
        div
            direction=row
            gap=10
            align-items=center
            opacity=[(position < current).then_some(0.5)]
        {
            button
                .also-shows
                width=(cover_size)
                height=(cover_size)
                fx-click=(Action::PlayQueuePosition { position, item: media_ref.clone() })
            {
                (media::artwork_img(&connection.api_url, item, cover_size))
            }
            div flex=1 gap=2 {
                div font-weight=500 { (media::optional_link_to(&title, title_url.as_deref())) }
                div color=(crate::MUTED_TEXT) font-size=13 {
                    (media::optional_link(item.subtitle().unwrap_or_default(), subtitle_url.as_deref()))
                }
            }
            @if position > current + 1 {
                (move_button(public_img!("chevron-up-white.svg"), &media_ref, position, position - 1))
            }
            @if position > current && position < last {
                (move_button(public_img!("chevron-down-white.svg"), &media_ref, position, position + 1))
            }
            @if position != current {
                button
                    width=(icon_size)
                    height=(icon_size)
                    fx-click=(Action::RemoveFromQueue { position, item: media_ref.clone() })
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

/// DOM element ID of the upcoming queue `item` at `position`, which it can be
/// dragged by.
#[must_use]
pub fn queue_item_id(position: u16, item: &MediaRef) -> String {
    let item = item
        .to_string()
        .replace(|x: char| !x.is_ascii_alphanumeric(), "-");
    format!("queue-item-{position}-{item}")
}

/// The queue position a [`queue_item_id`] names.
#[must_use]
pub fn queue_item_position(id: &str) -> Option<u16> {
    let (position, _) = id.strip_prefix("queue-item-")?.split_once('-')?;
    position.parse().ok()
}

/// Wraps an upcoming queue item so it can be dragged onto another upcoming
/// item, which moves it there.
fn draggable_queue_item(position: u16, item: &MediaRef, markup: &Containers) -> Containers {
    crate::draggable(
        &queue_item_id(position, item),
        &Action::DropInQueue { to: position },
        markup,
    )
}

/// Renders a button that moves the `item` at `from` in the queue to `to`.
fn move_button(icon: &str, item: &MediaRef, from: u16, to: u16) -> Containers {
    let icon_size = 20;

    container! {
        button width=(icon_size) height=(icon_size) fx-click=(Action::MoveInQueue { from, to, item: item.clone() }) {
            image width=(icon_size) height=(icon_size) src=(icon);
        }
    }
}

/// DOM element ID for where the play queue's current item starts.
pub const PLAY_QUEUE_CURRENT_ID: &str = "play-queue-current";
/// DOM element ID for the play queue panel's items, which a change to the
/// queue replaces while the panel stays open.
pub const PLAY_QUEUE_CONTENT_ID: &str = "play-queue-content";

/// Renders the play queue panel, hidden until it's opened.
///
/// Displays the current playback queue including played history, the current
/// item, and upcoming items with interactive controls.
#[must_use]
pub fn play_queue(state: &State) -> Containers {
    container! {
        div
            #play-queue
            width=calc(min(500, 35%))
            height=calc(100% - FOOTER_HEIGHT - 80)
            visibility=hidden
            background=#282a2b
            border-top-left-radius=10
            border-bottom-left-radius=10
            position=absolute
            bottom=(FOOTER_HEIGHT + 10)
            right=0
            fx-click-outside=fx { hide_self() }
        {
            (play_queue_content(state))
        }
    }
}

/// Renders the play queue panel's items: played history, the current
/// item and the upcoming ones.
#[must_use]
pub fn play_queue_content(state: &State) -> Containers {
    let (queue, current) = state
        .player
        .playback
        .as_ref()
        .map_or((&[][..], 0), |x| (x.items.as_slice(), x.position));

    let positioned = || (0..).zip(queue);
    let history = positioned().take_while(|(position, _)| *position < current);
    let mut upcoming = positioned()
        .skip_while(|(position, _)| *position <= current)
        .peekable();
    let current_item = queue.get(usize::from(current));
    let last = u16::try_from(queue.len().saturating_sub(1)).unwrap_or(u16::MAX);

    container! {
        div id=(PLAY_QUEUE_CONTENT_ID) height=100% overflow-y=auto {
            div padding=20 gap=10 {
                // The buttons wrap below the title: the panel is narrow.
                div gap=10 {
                    h1 font-size=24 { "Play queue" }
                    div direction=row overflow-x=(LayoutOverflow::Wrap { grid: false }) gap=5 {
                        @if current_item.is_some() {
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
                @for (position, item) in history {
                    (render_play_queue_item(state, item, position, current, last))
                }
                @if let Some(item) = current_item {
                    div id=(PLAY_QUEUE_CURRENT_ID) direction=row white-space=preserve color=(crate::MUTED_TEXT) font-size=13 margin-top=6 {
                        @if let Some((name, url)) = media::playing_from(item) {
                            "Playing from: "
                            anchor href=(url) { (name) }
                        }
                    }
                    (render_play_queue_item(state, item, current, current, last))
                }
                @if upcoming.peek().is_some() {
                    div { "Next up:" }
                }
                @for (position, item) in upcoming {
                    (draggable_queue_item(position, &item.media_ref(), &render_play_queue_item(state, item, position, current, last)))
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
                background=#26292b
                border="1, #3a3d40"
                padding-x=8
                padding-y=4
                font-size=13
                fx-click=(action)
            {
                (label)
            }
        },
        OnClick::Get(route) => container! {
            button
                border-radius=5
                background=#26292b
                border="1, #3a3d40"
                padding-x=8
                padding-y=4
                font-size=13
                hx-get=(route)
            {
                (label)
            }
        },
        OnClick::Post(route) => container! {
            button
                border-radius=5
                background=#26292b
                border="1, #3a3d40"
                padding-x=8
                padding-y=4
                font-size=13
                hx-post=(route)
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
        let item = ApiMediaItem::from(ApiTrack::default()).media_ref();
        assert_eq!(queue_item_position(&queue_item_id(7, &item)), Some(7));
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

        let item = ApiMediaItem::from(ApiTrack::default()).media_ref();
        let draggable = |position| html.contains(&queue_item_id(position, &item));
        assert!(!draggable(0), "played tracks stay put");
        assert!(!draggable(1), "the current track stays put");
        assert!(draggable(2) && draggable(3));
    }

    #[test_log::test]
    fn test_a_queued_video_shows_like_a_track() {
        let video = moosicbox_video_models::api::ApiVideo {
            video_id: moosicbox_music_models::id::Id::String("v".into()),
            title: "A Video".into(),
            channel: Some(moosicbox_video_models::ChannelRef::new(
                moosicbox_music_models::id::Id::String("c".into()),
                "A Channel",
            )),
            thumbnails: vec![moosicbox_video_models::Thumbnail::new(
                "https://i.example/v.jpg",
            )],
            api_source: moosicbox_music_models::ApiSource::library(),
            ..Default::default()
        };
        let track = ApiTrack {
            title: "A Song".into(),
            album: "An Album".into(),
            artist: "An Artist".into(),
            ..ApiTrack::default()
        };
        let state = |position| State {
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
                    position,
                    seek: 0.0,
                    volume: 1.0,
                    items: vec![track.clone().into(), video.clone().into()],
                    repeat: moosicbox_session_models::RepeatMode::default(),
                    shuffle: false,
                    buffering: false,
                }),
            },
            ..State::default()
        };

        let html: String = play_queue_content(&state(0))
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(html.contains("A Song") && html.contains("An Album") && html.contains("An Artist"));
        assert!(
            html.contains("A Video") && html.contains("A Channel"),
            "{html}"
        );
        assert!(
            html.contains("http://host/files/videos/v/") && !html.contains("i.example"),
            "{html}"
        );
        assert!(
            html.contains(&queue_item_id(1, &video.media_ref())),
            "the video can be dragged"
        );

        // Playing the video, it plays from its channel
        let html: String = play_queue_content(&state(1))
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(html.contains("Playing from: "), "{html}");
        assert!(
            html.contains("/channels?channelId=c&amp;source=Library"),
            "{html}"
        );
        assert!(html.contains("Now playing"), "{html}");
    }
}
