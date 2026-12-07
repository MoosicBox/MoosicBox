//! Menus for a track, a video, an album or an artist: what can be done with
//! it, in one place.
//!
//! A right-click opens them where the renderer supports it, and a "more"
//! button opens them everywhere. They show in the page's dialog slot, and
//! picking anything closes them.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    actions::{ActionEffect, ActionType},
    template::{Containers, IntoActionEffect, container},
};
use moosicbox_library_models::{HiddenKind, LibraryItemKind};
use moosicbox_media_models::ApiMediaItem;
use moosicbox_music_models::{
    ApiSource, TrackApiSource,
    api::{ApiAlbum, ApiArtist, ApiTrack},
    id::Id,
};
use moosicbox_video_models::api::ApiVideo;

use crate::{
    Action, DIALOG_ID, DialogChoice, albums, artists::artist_page_url, dialog, dialog_button,
    hidden, media, playlists, public_img, removal::RemovedItem, video_library,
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

/// The action that opens `video`'s menu.
#[must_use]
pub fn show_video_menu(video: &ApiVideo) -> Action {
    Action::ShowVideoMenu {
        video_id: video.video_id.clone(),
        api_source: video.api_source.clone(),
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
/// it, hide or remove it, or go to its album or artist. `liked` is whether
/// it's liked, and `hidden` whether it's hidden.
#[must_use]
pub fn track_menu(track: &ApiTrack, liked: bool, hidden: bool) -> Containers {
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
            (like_item(track, liked))
            @if let TrackApiSource::Api(source) = &track.track_source {
                (post_item("Download", public_img!("download-white.svg"), &format!(
                    "/download?source={source}&trackId={}",
                    albums::encode_query_value(&track.track_id.to_string()),
                )))
            }
            (hide_item(HiddenKind::Track, &track.track_id, &track.api_source, hidden))
            (remove_item(LibraryItemKind::Track, &track.track_id, &track.api_source, &track.title))
            (link_item("Go to album", public_img!("album.svg"), &album_url))
            (link_item("Go to artist", public_img!("speaker-white.svg"), &artist_url))
        },
    )
}

/// Renders a video's menu: play or queue it, add it to a playlist, like
/// it, add a source's video to the library, download it from where it comes
/// from, or go to its channel. `liked` is whether it's liked.
#[must_use]
pub fn video_menu(video: &ApiVideo, liked: bool) -> Containers {
    let item = ApiMediaItem::Video(video.clone());
    let download = media::video_origin(video).map(|(source, id)| {
        format!(
            "/download?source={source}&videoId={}",
            albums::encode_query_value(&id.to_string()),
        )
    });

    menu(
        &video.title,
        video.channel_name().unwrap_or("Video"),
        &container! {
            (action_item("Play", public_img!("play-button-white.svg"), Action::PlayVideos {
                video_ids: vec![video.video_id.clone()],
                api_source: video.api_source.clone(),
            }))
            (action_item("Play next", public_img!("next-button-white.svg"), media::queue_item(&item, true)))
            (action_item("Add to queue", public_img!("plus-white.svg"), media::queue_item(&item, false)))
            (get_item("Add to playlist", public_img!("playlist-white.svg"), &format!("/playlists/add?{}", media::item_query(video))))
            (like_item(video, liked))
            @if !video.api_source.is_library() {
                (post_item("Add to library", public_img!("album.svg"), &video_library::video_library_url(
                    video_library::VideoLibraryKind::Video,
                    &video.api_source,
                    &video.video_id,
                )))
            }
            @if let Some(download) = &download {
                (post_item("Download", public_img!("download-white.svg"), download))
            }
            @if let Some(url) = media::subtitle_page_url(&item) {
                (link_item("Go to channel", public_img!("speaker-white.svg"), &url))
            }
        },
    )
}

/// Renders the item that likes `item`, or unlikes it when `liked`.
fn like_item(item: &impl moosicbox_media_models::Playable, liked: bool) -> Containers {
    let url = playlists::liked_item_url(item);

    container! {
        @if liked {
            (delete_item("Unlike", public_img!("heart-filled-white.svg"), &url))
        } @else {
            (post_item("Like", public_img!("heart-white.svg"), &url))
        }
    }
}

/// Renders an album's menu: play or queue it, add it to a playlist,
/// download it, hide or remove it, or go to its artist. `hidden` is whether
/// it's hidden.
#[must_use]
pub fn album_menu(album: &ApiAlbum, hidden: bool) -> Containers {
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
            (hide_item(HiddenKind::Album, &album.album_id, &album.api_source, hidden))
            (remove_item(LibraryItemKind::Album, &album.album_id, &album.api_source, &album.title))
            (link_item("Go to artist", public_img!("speaker-white.svg"), &artist_url))
        },
    )
}

/// Renders an artist's menu: play or shuffle their albums and singles, queue
/// them, hide or remove the artist, or go to the artist's page. `hidden` is
/// whether the artist is hidden.
#[must_use]
pub fn artist_menu(artist: &ApiArtist, hidden: bool) -> Containers {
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
            (hide_item(HiddenKind::Artist, &artist.artist_id, &artist.api_source, hidden))
            (remove_item(LibraryItemKind::Artist, &artist.artist_id, &artist.api_source, &artist.title))
            (link_item("Go to artist", public_img!("speaker-white.svg"), &artist_url))
        },
    )
}

/// Renders the item that hides the item of `kind` with `id`, or unhides it
/// when `hidden`. Only library items can be hidden; others get no item.
fn hide_item(kind: HiddenKind, id: &Id, source: &ApiSource, hidden: bool) -> Containers {
    let url = hidden::hidden_item_url(kind, id);

    container! {
        @if hidden::can_hide(source) {
            @if hidden {
                (delete_item("Unhide", public_img!("eye-white.svg"), &url))
            } @else {
                (post_item("Hide", public_img!("eye-off-white.svg"), &url))
            }
        }
    }
}

/// Renders the item that asks whether to remove the item of `kind` with
/// `id`, titled `title`, from the library. Only library items can be
/// removed; others get no item.
fn remove_item(kind: LibraryItemKind, id: &Id, source: &ApiSource, title: &str) -> Containers {
    let item = RemovedItem { kind, id, title };

    container! {
        @if source.is_library() {
            (get_item("Remove from library…", public_img!("trash-white.svg"), &item.confirm_url(false)))
        }
    }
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

        let unliked = render(&track_menu(&track, false, false));
        assert!(unliked.contains("Song") && unliked.contains("Like"));
        assert!(unliked.contains("/playlists/add?source=Library&amp;trackId=5"));
        assert!(render(&track_menu(&track, true, false)).contains("Unlike"));
    }

    #[test_log::test]
    fn test_video_menu_plays_queues_likes_and_links_to_the_channel() {
        let video = ApiVideo {
            video_id: Id::String("abc".into()),
            title: "Clip".into(),
            channel: Some(moosicbox_video_models::ChannelRef {
                id: Id::String("chan".into()),
                name: "A Channel".into(),
            }),
            api_source: ApiSource::library(),
            ..ApiVideo::default()
        };

        let html = render(&video_menu(&video, false));
        assert!(
            html.contains("Clip") && html.contains("A Channel"),
            "{html}"
        );
        for label in ["Play", "Play next", "Add to queue", "Add to playlist"] {
            assert!(html.contains(label), "missing {label}");
        }
        assert!(html.contains("PlayVideos") && html.contains("QueueVideos"));
        assert!(html.contains("/playlists/add?source=Library&amp;videoId=abc"));
        assert!(html.contains("hx-post=\"/liked-items?type=VIDEO&amp;source=Library&amp;id=abc\""));
        assert!(html.contains("/channels?channelId=chan&amp;source=Library"));
        assert!(!html.contains("/hidden"), "videos aren't hidden");

        let liked = render(&video_menu(&video, true));
        assert!(liked.contains("Unlike"), "{liked}");

        let no_channel = render(&video_menu(
            &ApiVideo {
                channel: None,
                ..video
            },
            false,
        ));
        assert!(!no_channel.contains("Go to channel"), "{no_channel}");
        // A downloaded library video is in the library, from nowhere
        assert!(!html.contains("Add to library"), "{html}");
        assert!(!html.contains("Download"), "{html}");
    }

    #[test_log::test]
    fn test_a_source_video_is_added_to_the_library_and_downloaded() {
        let youtube = ApiSource::register("Youtube", "YouTube");
        let video = ApiVideo {
            video_id: Id::String("a-b_c".into()),
            title: "Clip".into(),
            source: moosicbox_video_models::VideoSource::Api(youtube.clone()),
            api_source: youtube.clone(),
            ..ApiVideo::default()
        };

        let html = render(&video_menu(&video, false));
        assert!(
            html.contains("hx-post=\"/video-library?kind=VIDEO&amp;source=Youtube&amp;id=a-b_c\""),
            "{html}"
        );
        assert!(
            html.contains("hx-post=\"/download?source=Youtube&amp;videoId=a-b_c\""),
            "{html}"
        );

        // A library video added from YouTube downloads from there
        let added = ApiVideo {
            video_id: Id::Number(9),
            api_source: ApiSource::library(),
            sources: moosicbox_music_models::ApiSources::default()
                .with_source(youtube, Id::String("a-b_c".into())),
            ..video
        };
        let html = render(&video_menu(&added, false));
        assert!(!html.contains("Add to library"), "{html}");
        assert!(
            html.contains("hx-post=\"/download?source=Youtube&amp;videoId=a-b_c\""),
            "{html}"
        );
    }

    #[test_log::test]
    fn test_library_albums_have_nothing_to_download() {
        let album = ApiAlbum {
            album_id: Id::Number(3),
            title: "Record".into(),
            api_source: ApiSource::library(),
            ..ApiAlbum::default()
        };

        let html = render(&album_menu(&album, false));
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

        let html = render(&artist_menu(&artist, false));
        assert!(html.contains("Band"));
        for label in ["Play", "Shuffle", "Play next", "Add to queue"] {
            assert!(html.contains(label), "missing {label}");
        }
        assert!(html.contains("QueueArtist"));
        assert!(html.contains("/artists?artistId=4&amp;source=Library"));
    }

    #[test_log::test]
    fn test_library_items_hide_and_unhide_from_their_menus() {
        let track = ApiTrack {
            track_id: Id::Number(5),
            api_source: ApiSource::library(),
            ..ApiTrack::default()
        };
        let album = ApiAlbum {
            album_id: Id::Number(3),
            api_source: ApiSource::library(),
            ..ApiAlbum::default()
        };
        let artist = ApiArtist {
            artist_id: Id::Number(4),
            api_source: ApiSource::library(),
            ..ApiArtist::default()
        };

        for (menu, url) in [
            (
                track_menu(&track, false, false),
                "/hidden?kind=TRACK&amp;id=5",
            ),
            (album_menu(&album, false), "/hidden?kind=ALBUM&amp;id=3"),
            (artist_menu(&artist, false), "/hidden?kind=ARTIST&amp;id=4"),
        ] {
            let html = render(&menu);
            assert!(html.contains(">Hide<") && html.contains(url), "{html}");
            assert!(!html.contains("Unhide"));
        }

        let html = render(&album_menu(&album, true));
        assert!(html.contains("Unhide") && !html.contains(">Hide<"));
    }

    #[test_log::test]
    fn test_library_items_can_be_removed_from_their_menus() {
        let album = ApiAlbum {
            album_id: Id::Number(3),
            title: "Record".into(),
            api_source: ApiSource::library(),
            ..ApiAlbum::default()
        };

        let html = render(&album_menu(&album, false));
        assert!(html.contains("Remove from library"));
        assert!(
            html.contains("hx-get=\"/library-items?kind=ALBUM&amp;id=3&amp;title=Record\""),
            "{html}"
        );

        let streamed = ApiAlbum {
            api_source: ApiSource::register("Remove", "Remove"),
            ..album
        };
        assert!(!render(&album_menu(&streamed, false)).contains("/library-items"));
    }

    #[test_log::test]
    fn test_streaming_items_can_t_be_hidden() {
        let album = ApiAlbum {
            album_id: Id::Number(3),
            api_source: ApiSource::register("Hide", "Hide"),
            ..ApiAlbum::default()
        };

        assert!(!render(&album_menu(&album, false)).contains("/hidden"));
    }
}
