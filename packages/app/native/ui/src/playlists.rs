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
use moosicbox_media_models::{ApiMediaItem, MediaRef, Playable};
use moosicbox_playlist_models::ApiPlaylist;

use crate::{
    Action, DialogChoice, OnClick, TrackList, action_button, albums, back_link, confirm_delete_url,
    dialog, dialog_button, draggable,
    formatting::{TimeFormat as _, tracks_summary},
    media, page, public_img,
    state::State,
};

/// DOM element ID for the playlists page content: the list of playlists, one
/// playlist, or the liked items.
pub const PLAYLISTS_ID: &str = "playlists";

const ICON_SIZE: u16 = 16;
const COVER_SIZE: u16 = 40;

/// The URL of the page for the playlist with `id`.
#[must_use]
pub fn playlist_url(id: u64) -> String {
    format!("/playlists?playlistId={id}")
}

/// The URL of the route for the item at `position` in the playlist with `id`.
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
/// items.
#[must_use]
pub fn playlist_content(host: &str, playlist: &ApiPlaylist, items: &[ApiMediaItem]) -> Containers {
    let url = playlist_url(playlist.id);
    let confirm_delete =
        confirm_delete_url(&format!("Delete the playlist \"{}\"?", playlist.name), &url);

    item_list(
        host,
        TrackList::Playlist { id: playlist.id },
        items,
        &container! {
            (back_link("/playlists", "Playlists"))
            input
                .also-shows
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

/// Renders the liked items page.
///
/// Like the rest of the app, it calls everything that plays a track: videos
/// are presented as audio (spec/media M5).
#[must_use]
pub fn liked_items_page(state: &State, host: &str, items: &[ApiMediaItem]) -> Containers {
    page(state, &liked_items_content(host, items))
}

/// Renders the liked items, most recently liked first.
#[must_use]
pub fn liked_items_content(host: &str, items: &[ApiMediaItem]) -> Containers {
    item_list(
        host,
        TrackList::Liked,
        items,
        &container! { h1 { "Liked Tracks" } },
        &container! {},
        "Tracks you like show up here. Like one with its heart on an album's page.",
        |_, item| format!("{}&from=liked", liked_item_url(item)),
    )
}

/// Renders a page of items from `list`: the `header`, a summary, buttons to
/// play and queue them followed by `button`, and the items, each removed by
/// a `DELETE` to its `remove_url` (by its position among all the items).
fn item_list(
    host: &str,
    list: TrackList,
    items: &[ApiMediaItem],
    header: &Containers,
    button: &Containers,
    empty: &str,
    remove_url: impl Fn(usize, &ApiMediaItem) -> String,
) -> Containers {
    let duration = items.iter().map(Playable::duration).sum();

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
                @for (position, item) in items.iter().enumerate() {
                    @let row = item_row(host, list, position, items.len(), item, &remove_url(position, item));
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

/// DOM element ID of the item at `position` in a playlist's page, which it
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

/// Renders an item in a list of `count` items, with buttons to play the
/// list from it and to remove it. A playlist's items also move up and down.
fn item_row(
    host: &str,
    list: TrackList,
    position: usize,
    count: usize,
    item: &ApiMediaItem,
    remove_url: &str,
) -> Containers {
    let move_to = |playlist_id, to| Action::MoveInPlaylist {
        playlist_id,
        from: action_position(position),
        to: action_position(to),
    };
    let explicit = item.as_track().is_some_and(|track| track.explicit);

    container! {
        div direction=row gap=10 align-items=center fx-context-menu=(media::show_item_menu(item)) {
            (icon_button(
                public_img!("play-button-white.svg"),
                Action::PlayTrackList { list, position: action_position(position) },
            ))
            (media::artwork_link(host, item, COVER_SIZE))
            div flex=1 gap=3 {
                div direction=row gap=5 align-items=center {
                    (media::optional_link(item.title(), media::item_page_url(item).as_deref()))
                    (albums::explicit_badge(explicit, 14))
                }
                div color=#888 { (media::details(item)) }
            }
            div color=#888 { (item.duration().into_formatted()) }
            @if let TrackList::Playlist { id } = list {
                @if position > 0 {
                    (icon_button(public_img!("chevron-up-white.svg"), move_to(id, position - 1)))
                }
                @if position + 1 < count {
                    (icon_button(public_img!("chevron-down-white.svg"), move_to(id, position + 1)))
                }
            }
            (icon_button(public_img!("more-options-white.svg"), media::show_item_menu(item)))
            button width=(ICON_SIZE) height=(ICON_SIZE) hx-delete=(remove_url) {
                image width=(ICON_SIZE) height=(ICON_SIZE) src=(public_img!("cross-white.svg"));
            }
        }
    }
}

/// Which items (tracks and videos) are liked.
#[derive(Debug, Clone, Default)]
pub struct LikedItems(BTreeSet<MediaRef>);

impl LikedItems {
    /// The set of the liked `items`.
    #[must_use]
    pub fn new(items: &[ApiMediaItem]) -> Self {
        Self(items.iter().map(Playable::media_ref).collect())
    }

    /// Whether `item` is liked.
    #[must_use]
    pub fn contains(&self, item: &impl Playable) -> bool {
        self.0.contains(&item.media_ref())
    }
}

/// The URL of the route that likes or unlikes `item`.
#[must_use]
pub fn liked_item_url(item: &impl Playable) -> String {
    let media = item.media_ref();
    format!(
        "/liked-items?type={}&source={}&id={}",
        media.kind,
        media.api_source(),
        albums::encode_query_value(&media.id.to_string()),
    )
}

/// Renders the heart that likes `item`, or unlikes it when `liked`. The
/// route answers with the heart in its new state, so it toggles in place.
#[must_use]
pub fn like_button(item: &impl Playable, liked: bool) -> Containers {
    let id = media::media_element_id("like", &item.media_ref());
    let url = liked_item_url(item);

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

/// Renders the dialog that adds items to a playlist.
///
/// `tracks` is the query naming them, like `source=LIBRARY&albumId=3` or
/// `source=YouTube&videoId=a`: each playlist adds them to itself, and the
/// form creates a playlist with them.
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
                background=#26292b
                border="1, #3a3d40"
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
    use moosicbox_music_models::{api::ApiTrack, id::Id};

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
    fn test_a_video_has_a_row_like_a_track() {
        let video = moosicbox_video_models::api::ApiVideo {
            video_id: Id::String("v".into()),
            title: "A video".into(),
            duration: 50.0,
            channel: Some(moosicbox_video_models::ChannelRef::new("c", "A Channel")),
            thumbnails: vec![moosicbox_video_models::Thumbnail::new(
                "https://i.example/v.jpg",
            )],
            api_source: moosicbox_music_models::ApiSource::library(),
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

        assert!(html.contains("Track 1"));
        assert!(
            html.contains("A video") && html.contains("A Channel"),
            "{html}"
        );
        assert!(
            html.contains("http://host/files/videos/v/") && !html.contains("i.example"),
            "its thumbnail: {html}"
        );
        assert!(
            html.contains("/channels?channelId=c&amp;source=Library"),
            "{html}"
        );
        assert!(html.contains("ShowVideoMenu"), "{html}");
        assert!(html.contains("/playlists/tracks?playlistId=7&amp;position=0"));
        assert!(html.contains("/playlists/tracks?playlistId=7&amp;position=1"));
        assert!(html.contains("2 tracks (2:30)"), "{html}");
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
        let html = render(&liked_items_content(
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

        assert!(
            liked.contains("hx-delete=\"/liked-items?type=TRACK&amp;source=Library&amp;id=5\""),
            "{liked}"
        );
        assert!(liked.contains("heart-filled-white.svg"));
        assert!(
            unliked.contains("hx-post=\"/liked-items?type=TRACK&amp;source=Library&amp;id=5\"")
        );
        assert!(LikedItems::new(&[track.clone().into()]).contains(&track));
        assert!(!LikedItems::default().contains(&track));
    }

    #[test_log::test]
    fn test_videos_are_liked_apart_from_tracks_with_their_id() {
        let video = moosicbox_video_models::api::ApiVideo {
            video_id: Id::Number(5),
            api_source: moosicbox_music_models::ApiSource::library(),
            ..Default::default()
        };
        let track = ApiTrack {
            track_id: Id::Number(5),
            api_source: moosicbox_music_models::ApiSource::library(),
            ..ApiTrack::default()
        };
        let liked = LikedItems::new(&[video.clone().into()]);

        assert!(liked.contains(&video));
        assert!(!liked.contains(&track));
        let html = render(&like_button(&video, false));
        assert!(
            html.contains("hx-post=\"/liked-items?type=VIDEO&amp;source=Library&amp;id=5\""),
            "{html}"
        );
        assert!(html.contains("like-video-library-5"), "{html}");
    }

    #[test_log::test]
    fn test_liked_items_unlike_and_rerender_the_list() {
        let track = ApiTrack {
            track_id: Id::Number(5),
            title: "Liked".into(),
            api_source: moosicbox_music_models::ApiSource::library(),
            ..ApiTrack::default()
        };
        let html = render(&liked_items_content("http://host", &[track.into()]));

        assert!(html.contains("Liked Tracks") && html.contains("Liked"));
        assert!(
            html.contains("/liked-items?type=TRACK&amp;source=Library&amp;id=5&amp;from=liked")
        );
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
