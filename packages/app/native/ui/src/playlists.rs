//! Saved playlists.
//!
//! The playlists page lists the saved playlists and creates new ones. A
//! playlist's page plays, queues, renames and deletes it, and plays, removes
//! or reorders its tracks: by dragging them, or with their up and down
//! buttons. Tracks get into playlists from album pages and the play queue.
//!
//! Liked tracks show the same way, and a heart on each album track likes or
//! unlikes it.

#![allow(clippy::module_name_repetitions)]

use std::collections::BTreeSet;

use hyperchad::template::{Containers, container};
use moosicbox_media_models::{ApiMediaItem, Playable};
use moosicbox_music_models::api::ApiTrack;
use moosicbox_playlist_models::ApiPlaylist;

use crate::{
    Action, DialogChoice, OnClick, TrackList, action_button, albums, back_link, confirm_delete_url,
    dialog, dialog_button, draggable,
    formatting::{TimeFormat as _, tracks_summary},
    menus, page, public_img,
    state::State,
};

/// DOM element ID for the playlists page content: the list of playlists, one
/// playlist, or the liked tracks.
pub const PLAYLISTS_ID: &str = "playlists";

const ICON_SIZE: u16 = 16;
const COVER_SIZE: u16 = 40;

/// The URL of the page for the playlist with `id`.
#[must_use]
pub fn playlist_url(id: u64) -> String {
    format!("/playlists?playlistId={id}")
}

/// The URL of the route for the track at `position` in the playlist with `id`.
#[must_use]
pub fn playlist_track_url(id: u64, position: usize) -> String {
    format!("/playlists/tracks?playlistId={id}&position={position}")
}

/// Renders the playlists page.
#[must_use]
pub fn playlists_page(state: &State, playlists: &[ApiPlaylist]) -> Containers {
    page(state, &playlists_content(playlists))
}

/// Renders the list of playlists, with a form to create one.
#[must_use]
pub fn playlists_content(playlists: &[ApiPlaylist]) -> Containers {
    container! {
        div id=(PLAYLISTS_ID) padding-x=30 padding-y=15 gap=15 {
            h1 { "Playlists" }
            (new_playlist_form("/playlists"))
            @if playlists.is_empty() {
                div color=#888 {
                    "No playlists yet. Create one here, or save the play queue as one."
                }
            }
            @for playlist in playlists {
                (playlist_row(playlist))
            }
        }
    }
}

/// Renders a playlist in the list: a play button and a link to its page.
fn playlist_row(playlist: &ApiPlaylist) -> Containers {
    container! {
        div
            direction=row
            gap=10
            align-items=center
            padding=10
            border-radius=10
            background=#181818
        {
            (icon_button(
                public_img!("play-button-white.svg"),
                Action::PlayTrackList { list: TrackList::Playlist { id: playlist.id }, position: 0 },
            ))
            anchor href=(playlist_url(playlist.id)) flex=1 gap=3 {
                div { (playlist.name) }
                div color=#888 {
                    (tracks_summary(playlist.item_count as usize, playlist.duration))
                }
            }
        }
    }
}

/// Renders a playlist's page.
#[must_use]
pub fn playlist_page(
    state: &State,
    host: &str,
    playlist: &ApiPlaylist,
    items: &[ApiMediaItem],
) -> Containers {
    page(state, &playlist_content(host, playlist, items))
}

/// Renders a playlist: its name, which edits in place, its actions, and its
/// tracks.
#[must_use]
pub fn playlist_content(host: &str, playlist: &ApiPlaylist, items: &[ApiMediaItem]) -> Containers {
    let url = playlist_url(playlist.id);
    let confirm_delete =
        confirm_delete_url(&format!("Delete the playlist \"{}\"?", playlist.name), &url);

    track_list(
        host,
        TrackList::Playlist { id: playlist.id },
        items,
        &container! {
            (back_link("/playlists", "Playlists"))
            input
                type=text
                name="name"
                value=(playlist.name)
                font-size=24
                max-width=500
                hx-patch=(url)
                hx-trigger="change";
        },
        &action_button(
            "Delete",
            public_img!("trash.svg"),
            OnClick::Get(confirm_delete),
        ),
        "This playlist is empty. Add tracks from an album's page.",
        |position, _| playlist_track_url(playlist.id, position),
    )
}

/// Renders the liked tracks page.
#[must_use]
pub fn liked_tracks_page(state: &State, host: &str, items: &[ApiMediaItem]) -> Containers {
    page(state, &liked_tracks_content(host, items))
}

/// Renders the liked tracks, most recently liked first.
#[must_use]
pub fn liked_tracks_content(host: &str, items: &[ApiMediaItem]) -> Containers {
    track_list(
        host,
        TrackList::Liked,
        items,
        &container! { h1 { "Liked Tracks" } },
        &container! {},
        "Tracks you like show up here. Like one with its heart on an album's page.",
        |_, track| format!("{}&from=liked", liked_track_url(track)),
    )
}

/// Renders a page of items from `list`: the `header`, a summary, buttons to
/// play and queue them followed by `button`, and the tracks, each removed
/// by a `DELETE` to its `remove_url` (by its position among all the items).
///
/// Only tracks have rows until the list renders items through `Playable`
/// (spec/media Phase 7); videos count in the summary and keep their positions.
fn track_list(
    host: &str,
    list: TrackList,
    items: &[ApiMediaItem],
    header: &Containers,
    button: &Containers,
    empty: &str,
    remove_url: impl Fn(usize, &ApiTrack) -> String,
) -> Containers {
    let duration = items.iter().map(Playable::duration).sum();
    let tracks = items
        .iter()
        .enumerate()
        .filter_map(|(position, item)| Some((position, item.as_track()?)))
        .collect::<Vec<_>>();

    container! {
        div id=(PLAYLISTS_ID) padding-x=30 padding-y=15 gap=15 {
            (header)
            div color=#aaa { (tracks_summary(items.len(), duration)) }
            div direction=row gap=8 {
                (action_button(
                    "Play",
                    public_img!("play-button.svg"),
                    Action::PlayTrackList { list, position: 0 },
                ))
                (action_button(
                    "Play next",
                    public_img!("next-button.svg"),
                    Action::QueueTrackList { list, next: true },
                ))
                (action_button(
                    "Add to queue",
                    public_img!("playlist.svg"),
                    Action::QueueTrackList { list, next: false },
                ))
                (button)
            }
            @if items.is_empty() {
                div color=#888 { (empty) }
            }
            div gap=5 {
                @for (position, track) in tracks {
                    @let row = track_row(host, list, position, items.len(), track, &remove_url(position, track));
                    @if let TrackList::Playlist { id } = list {
                        (draggable(
                            &playlist_track_id(position),
                            &Action::DropInPlaylist { playlist_id: id, to: action_position(position) },
                            &row,
                        ))
                    } @else {
                        (row)
                    }
                }
            }
        }
    }
}

/// DOM element ID of the track at `position` in a playlist's page, which it
/// can be dragged by.
#[must_use]
pub fn playlist_track_id(position: usize) -> String {
    format!("playlist-track-{position}")
}

/// The playlist position a [`playlist_track_id`] names.
#[must_use]
pub fn playlist_track_position(id: &str) -> Option<u16> {
    id.strip_prefix("playlist-track-")?.parse().ok()
}

/// `position` as an action names it.
fn action_position(position: usize) -> u16 {
    u16::try_from(position).unwrap_or(u16::MAX)
}

/// Renders a track in a list of `count` tracks, with buttons to play the
/// list from it and to remove it. A playlist's tracks also move up and down.
fn track_row(
    host: &str,
    list: TrackList,
    position: usize,
    count: usize,
    track: &ApiTrack,
    remove_url: &str,
) -> Containers {
    let move_to = |playlist_id, to| Action::MoveInPlaylist {
        playlist_id,
        from: action_position(position),
        to: action_position(to),
    };

    let album_page_url = albums::album_page_url(
        &track.album_id.to_string(),
        false,
        Some(&track.api_source),
        Some(&track.track_source),
        track.sample_rate,
        track.bit_depth,
    );

    container! {
        div direction=row gap=10 align-items=center fx-context-menu=(menus::show_track_menu(track)) {
            (icon_button(
                public_img!("play-button-white.svg"),
                Action::PlayTrackList { list, position: action_position(position) },
            ))
            anchor href=(album_page_url) width=(COVER_SIZE) height=(COVER_SIZE) {
                (albums::album_cover_img_from_track(host, track, COVER_SIZE))
            }
            div flex=1 gap=3 {
                div direction=row gap=5 align-items=center {
                    (track.title)
                    (albums::explicit_badge(track.explicit, 14))
                }
                div color=#888 { (track.artist) " - " (track.album) }
            }
            div color=#888 { (track.duration.into_formatted()) }
            @if let TrackList::Playlist { id } = list {
                @if position > 0 {
                    (icon_button(public_img!("chevron-up-white.svg"), move_to(id, position - 1)))
                }
                @if position + 1 < count {
                    (icon_button(public_img!("chevron-down-white.svg"), move_to(id, position + 1)))
                }
            }
            (icon_button(public_img!("more-options-white.svg"), menus::show_track_menu(track)))
            button width=(ICON_SIZE) height=(ICON_SIZE) hx-delete=(remove_url) {
                image width=(ICON_SIZE) height=(ICON_SIZE) src=(public_img!("cross-white.svg"));
            }
        }
    }
}

/// Which tracks are liked.
#[derive(Debug, Clone, Default)]
pub struct LikedTracks(BTreeSet<(String, String)>);

impl LikedTracks {
    /// The set of the liked tracks among the liked `items`.
    #[must_use]
    pub fn new(items: &[ApiMediaItem]) -> Self {
        Self(
            items
                .iter()
                .filter_map(ApiMediaItem::as_track)
                .map(Self::key)
                .collect(),
        )
    }

    /// Whether `track` is liked.
    #[must_use]
    pub fn contains(&self, track: &ApiTrack) -> bool {
        self.0.contains(&Self::key(track))
    }

    fn key(track: &ApiTrack) -> (String, String) {
        (track.api_source.to_string(), track.track_id.to_string())
    }
}

/// The URL of the route that likes or unlikes `track`.
#[must_use]
pub fn liked_track_url(track: &ApiTrack) -> String {
    format!(
        "/liked-tracks?source={}&trackId={}",
        track.api_source,
        albums::encode_query_value(&track.track_id.to_string()),
    )
}

/// Renders the heart that likes `track`, or unlikes it when `liked`. The
/// route answers with the heart in its new state, so it toggles in place.
#[must_use]
pub fn like_button(track: &ApiTrack, liked: bool) -> Containers {
    let id = format!(
        "like-{}",
        format!("{}-{}", track.api_source, track.track_id)
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
    );
    let url = liked_track_url(track);

    if liked {
        container! {
            button id=(id) width=(ICON_SIZE) height=(ICON_SIZE) hx-delete=(url) {
                image width=(ICON_SIZE) height=(ICON_SIZE) src=(public_img!("heart-filled-white.svg"));
            }
        }
    } else {
        container! {
            button id=(id) width=(ICON_SIZE) height=(ICON_SIZE) hx-post=(url) {
                image width=(ICON_SIZE) height=(ICON_SIZE) src=(public_img!("heart-white.svg"));
            }
        }
    }
}

/// Renders the dialog that adds tracks to a playlist. `tracks` is the query
/// naming them, like `source=LIBRARY&albumId=3`: each playlist adds them to
/// itself, and the form creates a playlist with them.
#[must_use]
pub fn add_to_playlist_dialog(playlists: &[ApiPlaylist], tracks: &str) -> Containers {
    dialog(&container! {
        h2 { "Add to playlist" }
        div gap=5 max-height=300 overflow-y=auto {
            @for playlist in playlists {
                button
                    direction=row
                    gap=10
                    padding-x=10
                    padding-y=8
                    border-radius=5
                    background=#181818
                    hx-post=(format!("/playlists/tracks?playlistId={}&{tracks}", playlist.id))
                {
                    div flex=1 { (playlist.name) }
                    div color=#888 {
                        (tracks_summary(playlist.item_count as usize, playlist.duration))
                    }
                }
            }
        }
        (new_playlist_form(&format!("/playlists?{tracks}")))
        div direction=row justify-content=end {
            (dialog_button(DialogChoice::Dismiss("Cancel")))
        }
    })
}

/// Renders a form that creates a playlist by posting its name to `route`.
fn new_playlist_form(route: &str) -> Containers {
    container! {
        form hx-post=(route) direction=row gap=5 max-width=500 {
            input type=text name="name" placeholder="New playlist name" flex=1;
            button
                type=submit
                border-radius=5
                background=#111
                border="2, #222"
                padding-x=10
                padding-y=5
            {
                "Create"
            }
        }
    }
}

/// Renders a small button showing only an icon.
fn icon_button(icon: &str, action: Action) -> Containers {
    container! {
        button width=(ICON_SIZE) height=(ICON_SIZE) fx-click=(action) {
            image width=(ICON_SIZE) height=(ICON_SIZE) src=(icon);
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::id::Id;

    use super::*;

    fn render(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn playlist() -> ApiPlaylist {
        ApiPlaylist {
            id: 7,
            name: "Road trip".into(),
            item_count: 2,
            duration: 150.0,
        }
    }

    #[test_log::test]
    fn test_playlist_tracks_remove_by_position() {
        let tracks = [1, 2].map(|id| {
            ApiTrack {
                track_id: Id::Number(id),
                title: format!("Track {id}"),
                ..ApiTrack::default()
            }
            .into()
        });
        let html = render(&playlist_content("http://host", &playlist(), &tracks));

        assert!(html.contains("Track 1") && html.contains("Track 2"));
        assert!(html.contains("/playlists/tracks?playlistId=7&amp;position=0"));
        assert!(html.contains("/playlists/tracks?playlistId=7&amp;position=1"));
    }

    #[test_log::test]
    fn test_a_video_keeps_its_position_without_a_row() {
        let video = moosicbox_video_models::api::ApiVideo {
            video_id: Id::String("v".into()),
            title: "A video".into(),
            duration: 50.0,
            ..Default::default()
        };
        let track = ApiTrack {
            track_id: Id::Number(1),
            title: "Track 1".into(),
            duration: 100.0,
            ..ApiTrack::default()
        };
        let html = render(&playlist_content(
            "http://host",
            &playlist(),
            &[video.into(), track.into()],
        ));

        // The track is the second item, and both count
        assert!(html.contains("Track 1"));
        assert!(!html.contains("A video"));
        assert!(html.contains("/playlists/tracks?playlistId=7&amp;position=1"));
        assert!(!html.contains("/playlists/tracks?playlistId=7&amp;position=0"));
        assert!(html.contains("2 tracks"));
    }

    #[test_log::test]
    fn test_playlist_tracks_drag_and_move_within_the_playlist() {
        let tracks = [1, 2, 3].map(|id| {
            ApiTrack {
                track_id: Id::Number(id),
                ..ApiTrack::default()
            }
            .into()
        });
        let html = render(&playlist_content("http://host", &playlist(), &tracks));

        assert!((0..3).all(|position| html.contains(&playlist_track_id(position))));
        assert!(html.contains("DropInPlaylist"));
        // The first track only moves down and the last only up
        assert_eq!(html.matches("chevron-up-white.svg").count(), 2);
        assert_eq!(html.matches("chevron-down-white.svg").count(), 2);
        assert_eq!(playlist_track_position(&playlist_track_id(2)), Some(2));
        assert_eq!(playlist_track_position("queue-item-2"), None);
    }

    #[test_log::test]
    fn test_liked_tracks_keep_their_order() {
        let track = ApiTrack {
            track_id: Id::Number(5),
            ..ApiTrack::default()
        };
        let html = render(&liked_tracks_content(
            "http://host",
            &[track.clone().into(), track.into()],
        ));

        assert!(!html.contains(&playlist_track_id(0)));
        assert!(!html.contains("MoveInPlaylist"));
    }

    #[test_log::test]
    fn test_like_button_toggles_by_route_method() {
        let track = ApiTrack {
            track_id: Id::Number(5),
            api_source: moosicbox_music_models::ApiSource::library(),
            ..ApiTrack::default()
        };
        let liked = render(&like_button(&track, true));
        let unliked = render(&like_button(&track, false));

        assert!(liked.contains("hx-delete=\"/liked-tracks?source=Library&amp;trackId=5\""));
        assert!(liked.contains("heart-filled-white.svg"));
        assert!(unliked.contains("hx-post=\"/liked-tracks?source=Library&amp;trackId=5\""));
        assert!(LikedTracks::new(&[track.clone().into()]).contains(&track));
        // A liked video isn't a liked track
        let video = moosicbox_video_models::api::ApiVideo {
            video_id: Id::Number(5),
            api_source: moosicbox_music_models::ApiSource::library(),
            ..Default::default()
        };
        assert!(!LikedTracks::new(&[video.into()]).contains(&track));
        assert!(!LikedTracks::default().contains(&track));
    }

    #[test_log::test]
    fn test_liked_tracks_unlike_and_rerender_the_list() {
        let track = ApiTrack {
            track_id: Id::Number(5),
            title: "Liked".into(),
            api_source: moosicbox_music_models::ApiSource::library(),
            ..ApiTrack::default()
        };
        let html = render(&liked_tracks_content("http://host", &[track.into()]));

        assert!(html.contains("Liked Tracks") && html.contains("Liked"));
        assert!(html.contains("/liked-tracks?source=Library&amp;trackId=5&amp;from=liked"));
    }

    #[test_log::test]
    fn test_add_dialog_posts_the_tracks_to_each_playlist_or_a_new_one() {
        let html = render(&add_to_playlist_dialog(
            &[playlist()],
            "source=LIBRARY&albumId=3",
        ));

        assert!(html.contains("/playlists/tracks?playlistId=7&amp;source=LIBRARY&amp;albumId=3"));
        assert!(html.contains("/playlists?source=LIBRARY&amp;albumId=3"));
        assert!(html.contains("2 tracks (2:30)"));
    }
}
