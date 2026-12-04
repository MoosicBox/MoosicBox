//! Menus for a track, an album or an artist: what can be done with it, in
//! one place.
//!
//! A right-click opens them where the renderer supports it, and a "more"
//! button opens them everywhere. They show in the page's dialog slot, and
//! picking anything closes them.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    actions::{ActionEffect, ActionType},
    template::{Containers, IntoActionEffect, container},
};
use moosicbox_music_models::{
    ApiSource, TrackApiSource,
    api::{ApiAlbum, ApiArtist, ApiTrack},
    id::Id,
};

use crate::{
    Action, DIALOG_ID, DialogChoice, albums, artists::artist_page_url, dialog, dialog_button,
    playlists, public_img,
};

const ICON_SIZE: u16 = 16;

/// The action that opens `track`'s menu.
#[must_use]
pub fn show_track_menu(track: &ApiTrack) -> Action {
    Action::ShowTrackMenu {
        track_id: track.track_id.clone(),
        api_source: track.api_source.clone(),
    }
}

/// The action that opens `album`'s menu.
#[must_use]
pub fn show_album_menu(album: &ApiAlbum) -> Action {
    Action::ShowAlbumMenu {
        album_id: album.album_id.clone(),
        api_source: album.api_source.clone(),
    }
}

/// The action that opens the menu of the artist with `artist_id` from
/// `api_source`.
#[must_use]
pub fn show_artist_menu(artist_id: &Id, api_source: &ApiSource) -> Action {
    Action::ShowArtistMenu {
        artist_id: artist_id.clone(),
        api_source: api_source.clone(),
    }
}

/// Renders a track's menu: queue it, add it to a playlist, like it, download
/// it, or go to its album or artist. `liked` is whether it's liked.
#[must_use]
pub fn track_menu(track: &ApiTrack, liked: bool) -> Containers {
    let queue = |next| Action::QueueTracks {
        track_ids: vec![track.track_id.clone()],
        api_source: track.api_source.clone(),
        next,
    };
    let track_query = format!(
        "source={}&trackId={}",
        track.api_source,
        albums::encode_query_value(&track.track_id.to_string()),
    );
    let album_url = albums::album_page_url(
        &track.album_id.to_string(),
        false,
        Some(&track.api_source),
        Some(&track.track_source),
        track.sample_rate,
        track.bit_depth,
    );
    let artist_url = format!(
        "{}&source={}",
        artist_page_url(&track.artist_id.to_string()),
        track.api_source,
    );

    menu(
        &track.title,
        &format!("{} - {}", track.artist, track.album),
        &container! {
            (action_item("Play next", public_img!("next-button-white.svg"), queue(true)))
            (action_item("Add to queue", public_img!("plus-white.svg"), queue(false)))
            (get_item("Add to playlist", public_img!("playlist-white.svg"), &format!("/playlists/add?{track_query}")))
            @if liked {
                (delete_item("Unlike", public_img!("heart-filled-white.svg"), &playlists::liked_track_url(track)))
            } @else {
                (post_item("Like", public_img!("heart-white.svg"), &playlists::liked_track_url(track)))
            }
            @if let TrackApiSource::Api(source) = &track.track_source {
                (post_item("Download", public_img!("download-white.svg"), &format!(
                    "/download?source={source}&trackId={}",
                    albums::encode_query_value(&track.track_id.to_string()),
                )))
            }
            (link_item("Go to album", public_img!("album.svg"), &album_url))
            (link_item("Go to artist", public_img!("speaker-white.svg"), &artist_url))
        },
    )
}

/// Renders an album's menu: play or queue it, add it to a playlist,
/// download it, or go to its artist.
#[must_use]
pub fn album_menu(album: &ApiAlbum) -> Containers {
    let album_query = format!(
        "source={}&albumId={}",
        album.api_source,
        albums::encode_query_value(&album.album_id.to_string()),
    );
    let artist_url = format!(
        "{}&source={}",
        artist_page_url(&album.artist_id.to_string()),
        album.api_source,
    );

    menu(
        &album.title,
        &album.artist,
        &container! {
            (action_item("Play", public_img!("play-button-white.svg"), Action::PlayAlbum {
                album_id: album.album_id.clone(),
                api_source: album.api_source.clone(),
                version_source: None,
                sample_rate: None,
                bit_depth: None,
            }))
            (action_item("Play next", public_img!("next-button-white.svg"), Action::PlayAlbumNext {
                album_id: album.album_id.clone(),
                api_source: album.api_source.clone(),
                version_source: None,
                sample_rate: None,
                bit_depth: None,
            }))
            (action_item("Add to queue", public_img!("plus-white.svg"), Action::AddAlbumToQueue {
                album_id: album.album_id.clone(),
                api_source: album.api_source.clone(),
                version_source: None,
                sample_rate: None,
                bit_depth: None,
            }))
            (get_item("Add to playlist", public_img!("playlist-white.svg"), &format!("/playlists/add?{album_query}")))
            @if !album.api_source.is_library() {
                (post_item("Download", public_img!("download-white.svg"), &format!("/download?{album_query}")))
            }
            (link_item("Go to artist", public_img!("speaker-white.svg"), &artist_url))
        },
    )
}

/// Renders an artist's menu: play or shuffle their albums and singles, queue
/// them, or go to the artist's page.
#[must_use]
pub fn artist_menu(artist: &ApiArtist) -> Containers {
    let play = |shuffle| Action::PlayArtist {
        artist_id: artist.artist_id.clone(),
        api_source: artist.api_source.clone(),
        shuffle,
    };
    let queue = |next| Action::QueueArtist {
        artist_id: artist.artist_id.clone(),
        api_source: artist.api_source.clone(),
        next,
    };
    let artist_url = format!(
        "{}&source={}",
        artist_page_url(&artist.artist_id.to_string()),
        artist.api_source,
    );

    menu(
        &artist.title,
        "Artist",
        &container! {
            (action_item("Play", public_img!("play-button-white.svg"), play(false)))
            (action_item("Shuffle", public_img!("playlist-white.svg"), play(true)))
            (action_item("Play next", public_img!("next-button-white.svg"), queue(true)))
            (action_item("Add to queue", public_img!("plus-white.svg"), queue(false)))
            (link_item("Go to artist", public_img!("speaker-white.svg"), &artist_url))
        },
    )
}

/// Renders a menu titled `title` over `subtitle`, with `items` and a way to
/// close it.
fn menu(title: &str, subtitle: &str, items: &Containers) -> Containers {
    dialog(&container! {
        div gap=3 {
            h2 { (title) }
            div color=#888 { (subtitle) }
        }
        div gap=2 min-width=260 { (items) }
        div direction=row justify-content=end {
            (dialog_button(DialogChoice::Dismiss("Close")))
        }
    })
}

/// The effect of picking a menu item that runs `action`: close the menu,
/// then run it.
fn close_then(action: impl IntoActionEffect) -> Vec<ActionEffect> {
    vec![
        ActionType::hide_by_id(DIALOG_ID).into(),
        action.into_action_effect(),
    ]
}

/// Renders a menu item that runs an app action.
fn action_item(label: &str, icon: &str, action: Action) -> Containers {
    container! {
        button direction=row gap=10 align-items=center padding=8 border-radius=5 fx-click=(close_then(action)) {
            (item_content(label, icon))
        }
    }
}

/// Renders a menu item that loads `route`, which answers with what replaces
/// the menu, like another dialog.
fn get_item(label: &str, icon: &str, route: &str) -> Containers {
    container! {
        button direction=row gap=10 align-items=center padding=8 border-radius=5 hx-get=(route) {
            (item_content(label, icon))
        }
    }
}

/// Renders a menu item that posts to `route` and closes the menu. The route
/// answers with fragments that update the page.
fn post_item(label: &str, icon: &str, route: &str) -> Containers {
    container! {
        button direction=row gap=10 align-items=center padding=8 border-radius=5 hx-post=(route) fx-click=(ActionType::hide_by_id(DIALOG_ID)) {
            (item_content(label, icon))
        }
    }
}

/// Renders a menu item that sends a `DELETE` to `route` and closes the menu.
fn delete_item(label: &str, icon: &str, route: &str) -> Containers {
    container! {
        button direction=row gap=10 align-items=center padding=8 border-radius=5 hx-delete=(route) fx-click=(ActionType::hide_by_id(DIALOG_ID)) {
            (item_content(label, icon))
        }
    }
}

/// Renders a menu item that goes to `href` and closes the menu.
fn link_item(label: &str, icon: &str, href: &str) -> Containers {
    container! {
        anchor href=(href) direction=row gap=10 align-items=center padding=8 border-radius=5 fx-click=(ActionType::hide_by_id(DIALOG_ID)) {
            (item_content(label, icon))
        }
    }
}

fn item_content(label: &str, icon: &str) -> Containers {
    container! {
        image width=(ICON_SIZE) height=(ICON_SIZE) src=(icon);
        div { (label) }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::{ApiSource, id::Id};

    use super::*;

    fn render(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    #[test_log::test]
    fn test_track_menu_offers_like_or_unlike() {
        let track = ApiTrack {
            track_id: Id::Number(5),
            title: "Song".into(),
            api_source: ApiSource::library(),
            ..ApiTrack::default()
        };

        let unliked = render(&track_menu(&track, false));
        assert!(unliked.contains("Song") && unliked.contains("Like"));
        assert!(unliked.contains("/playlists/add?source=Library&amp;trackId=5"));
        assert!(render(&track_menu(&track, true)).contains("Unlike"));
    }

    #[test_log::test]
    fn test_library_albums_have_nothing_to_download() {
        let album = ApiAlbum {
            album_id: Id::Number(3),
            title: "Record".into(),
            api_source: ApiSource::library(),
            ..ApiAlbum::default()
        };

        let html = render(&album_menu(&album));
        assert!(html.contains("Record") && html.contains("Add to playlist"));
        assert!(!html.contains("Download"));
    }

    #[test_log::test]
    fn test_artist_menu_plays_queues_and_links_to_the_artist() {
        let artist = ApiArtist {
            artist_id: Id::Number(4),
            title: "Band".into(),
            api_source: ApiSource::library(),
            ..ApiArtist::default()
        };

        let html = render(&artist_menu(&artist));
        assert!(html.contains("Band"));
        for label in ["Play", "Shuffle", "Play next", "Add to queue"] {
            assert!(html.contains(label), "missing {label}");
        }
        assert!(html.contains("QueueArtist"));
        assert!(html.contains("/artists?artistId=4&amp;source=Library"));
    }
}
