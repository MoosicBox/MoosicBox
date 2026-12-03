//! Saved playlists.
//!
//! The playlists page lists the saved playlists and creates new ones. A
//! playlist's page plays, queues, renames and deletes it, and plays or removes
//! its tracks. Tracks get into playlists from album pages and the play queue.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_music_models::api::ApiTrack;
use moosicbox_playlist_models::ApiPlaylist;

use crate::{
    Action, DialogChoice, OnClick, action_button, albums, back_link, confirm_delete_url, dialog,
    dialog_button,
    formatting::{TimeFormat as _, tracks_summary},
    page, public_img,
    state::State,
};

/// DOM element ID for the playlists page content: the list of playlists, or
/// one playlist.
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
                Action::PlayPlaylist { playlist_id: playlist.id, position: 0 },
            ))
            anchor href=(playlist_url(playlist.id)) flex=1 gap=3 {
                div { (playlist.name) }
                div color=#888 {
                    (tracks_summary(playlist.track_count as usize, playlist.duration))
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
    tracks: &[ApiTrack],
) -> Containers {
    page(state, &playlist_content(host, playlist, tracks))
}

/// Renders a playlist: its name, which edits in place, its actions, and its
/// tracks.
#[must_use]
pub fn playlist_content(host: &str, playlist: &ApiPlaylist, tracks: &[ApiTrack]) -> Containers {
    let url = playlist_url(playlist.id);
    let confirm_delete =
        confirm_delete_url(&format!("Delete the playlist \"{}\"?", playlist.name), &url);
    let duration = tracks.iter().map(|track| track.duration).sum();

    container! {
        div id=(PLAYLISTS_ID) padding-x=30 padding-y=15 gap=15 {
            (back_link("/playlists", "Playlists"))
            input
                type=text
                name="name"
                value=(playlist.name)
                font-size=24
                max-width=500
                hx-patch=(url)
                hx-trigger="change";
            div color=#aaa { (tracks_summary(tracks.len(), duration)) }
            div direction=row gap=8 {
                (action_button("Play", public_img!("play-button.svg"), Action::PlayPlaylist {
                    playlist_id: playlist.id,
                    position: 0,
                }))
                (action_button("Play next", public_img!("next-button.svg"), Action::QueuePlaylist {
                    playlist_id: playlist.id,
                    next: true,
                }))
                (action_button("Add to queue", public_img!("playlist.svg"), Action::QueuePlaylist {
                    playlist_id: playlist.id,
                    next: false,
                }))
                (action_button("Delete", public_img!("trash.svg"), OnClick::Get(confirm_delete)))
            }
            @if tracks.is_empty() {
                div color=#888 { "This playlist is empty. Add tracks from an album's page." }
            }
            div gap=5 {
                @for (position, track) in tracks.iter().enumerate() {
                    (track_row(host, playlist.id, position, track))
                }
            }
        }
    }
}

/// Renders one of a playlist's tracks, with buttons to play from it and to
/// remove it.
fn track_row(host: &str, playlist_id: u64, position: usize, track: &ApiTrack) -> Containers {
    let album_page_url = albums::album_page_url(
        &track.album_id.to_string(),
        false,
        Some(&track.api_source),
        Some(&track.track_source),
        track.sample_rate,
        track.bit_depth,
    );

    container! {
        div direction=row gap=10 align-items=center {
            (icon_button(
                public_img!("play-button-white.svg"),
                Action::PlayPlaylist {
                    playlist_id,
                    position: u16::try_from(position).unwrap_or(u16::MAX),
                },
            ))
            anchor href=(album_page_url) width=(COVER_SIZE) height=(COVER_SIZE) {
                (albums::album_cover_img_from_track(host, track, COVER_SIZE))
            }
            div flex=1 gap=3 {
                div { (track.title) }
                div color=#888 { (track.artist) " - " (track.album) }
            }
            div color=#888 { (track.duration.into_formatted()) }
            button
                width=(ICON_SIZE)
                height=(ICON_SIZE)
                hx-delete=(playlist_track_url(playlist_id, position))
            {
                image width=(ICON_SIZE) height=(ICON_SIZE) src=(public_img!("cross-white.svg"));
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
                        (tracks_summary(playlist.track_count as usize, playlist.duration))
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
            track_count: 2,
            duration: 150.0,
        }
    }

    #[test_log::test]
    fn test_playlist_tracks_remove_by_position() {
        let tracks = [1, 2].map(|id| ApiTrack {
            track_id: Id::Number(id),
            title: format!("Track {id}"),
            ..ApiTrack::default()
        });
        let html = render(&playlist_content("http://host", &playlist(), &tracks));

        assert!(html.contains("Track 1") && html.contains("Track 2"));
        assert!(html.contains("/playlists/tracks?playlistId=7&amp;position=0"));
        assert!(html.contains("/playlists/tracks?playlistId=7&amp;position=1"));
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
