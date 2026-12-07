//! Video playlist pages.
//!
//! A video playlist is a video source's "album": its page is laid out like
//! an album's ([`crate::albums::album_layout`]), with its thumbnail as the
//! cover, its owner as the artist, buttons to play or queue it, and a table
//! of its videos like an album's tracks.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    template::{Containers, container},
    transformer::models::Visibility,
};
use moosicbox_media_models::ApiMediaItem;
use moosicbox_video_models::api::{ApiVideo, ApiVideoPlaylist};

use crate::{
    Action, action_button,
    albums::{album_layout, media_table},
    formatting::{TimeFormat as _, tracks_summary},
    media, menus, page,
    playlists::{LikedItems, like_button},
    public_img,
    state::State,
};

/// Renders a video playlist's page content: its thumbnail, title, owner and
/// summary, the buttons that play or queue it, and its videos.
#[must_use]
pub fn video_playlist_page_content(
    playlist: &ApiVideoPlaylist,
    videos: &[ApiVideo],
    liked: &LikedItems,
) -> Containers {
    let size = crate::ALBUM_ART_SIZE;
    let owner_url = playlist
        .owner
        .as_ref()
        .map(|owner| media::channel_page_url(&owner.id, &playlist.api_source));
    let play = Action::PlayVideoPlaylist {
        playlist_id: playlist.playlist_id.clone(),
        api_source: playlist.api_source.clone(),
        position: 0,
    };
    let queue = |next| Action::QueueVideoPlaylist {
        playlist_id: playlist.playlist_id.clone(),
        api_source: playlist.api_source.clone(),
        next,
    };
    let details = container! {
        h1 { (playlist.title) }
        @if let (Some(owner), Some(url)) = (&playlist.owner, &owner_url) {
            anchor href=(url) {
                h2 { (owner.name) }
            }
        }
        div color=#aaa {
            (tracks_summary(videos.len(), videos.iter().map(|video| video.duration).sum()))
        }
        @if let Some(description) = &playlist.description {
            div color=#888 padding-top=5 { (description) }
        }
    };

    album_layout(
        &crate::back_link("/", "Home"),
        &container! {
            div width=(size) { (media::thumbnail_img(playlist.thumbnail(), size)) }
        },
        &details,
        &container! {
            (action_button("Play", public_img!("play-button.svg"), play))
            (action_button("Play next", public_img!("next-button.svg"), queue(true)))
            (action_button("Add to queue", public_img!("playlist.svg"), queue(false)))
        },
        &media_table(
            "Channel",
            &video_playlist_table_body(playlist, videos, liked),
        ),
    )
}

/// Renders a complete video playlist page within the application layout.
#[must_use]
pub fn video_playlist(
    state: &State,
    playlist: &ApiVideoPlaylist,
    videos: &[ApiVideo],
    liked: &LikedItems,
) -> Containers {
    page(state, &video_playlist_page_content(playlist, videos, liked))
}

/// Renders the rows of a video playlist's table, like an album's tracks:
/// the number (a play button while hovered), the title, the channel, the
/// time, and the video's actions.
#[must_use]
pub fn video_playlist_table_body(
    playlist: &ApiVideoPlaylist,
    videos: &[ApiVideo],
    liked: &LikedItems,
) -> Containers {
    container! {
        @for (position, video) in (0_u16..).zip(videos) {
            @let item = ApiMediaItem::Video(video.clone());
            @let channel_url = media::subtitle_page_url(&item);
            tr
                border-radius=5
                fx-context-menu=(menus::show_video_menu(video))
                fx-hover=fx {
                    set_background_self("#444");
                    set_visibility_child_class(Visibility::Hidden, "track-number");
                    set_visibility_child_class(Visibility::Visible, "play-button");
                }
            {
                td padding-x=10 min-height=50 {
                    span .track-number { (position + 1) }
                    button
                        .play-button
                        visibility=hidden
                        fx-click=(Action::PlayVideoPlaylist {
                            playlist_id: playlist.playlist_id.clone(),
                            api_source: playlist.api_source.clone(),
                            position,
                        })
                    {
                        @let icon_size = 12;
                        image
                            width=(icon_size)
                            height=(icon_size)
                            src=(public_img!("play-button-white.svg"));
                    }
                }
                td padding-x=10 min-height=50 { (video.title) }
                td padding-x=10 min-height=50 {
                    (media::optional_link(video.channel_name().unwrap_or_default(), channel_url.as_deref()))
                }
                td padding-x=10 min-height=50 {
                    (video.duration.into_formatted())
                }
                td padding-x=10 min-height=50 {
                    (video_actions(&item, liked.contains(video)))
                }
            }
        }
    }
}

/// Renders a video row's actions: like it, play it next, add it to the queue
/// or a playlist, or open its menu.
fn video_actions(item: &ApiMediaItem, liked: bool) -> Containers {
    let icon_size = 16;

    container! {
        div direction=row gap=10 justify-content=end {
            (like_button(item, liked))
            button width=(icon_size) height=(icon_size) fx-click=(media::queue_item(item, true)) {
                image width=(icon_size) height=(icon_size) src=(public_img!("next-button-white.svg"));
            }
            button width=(icon_size) height=(icon_size) fx-click=(media::queue_item(item, false)) {
                image width=(icon_size) height=(icon_size) src=(public_img!("plus-white.svg"));
            }
            button
                width=(icon_size)
                height=(icon_size)
                hx-get=(format!("/playlists/add?{}", media::item_query(item)))
            {
                image width=(icon_size) height=(icon_size) src=(public_img!("playlist-white.svg"));
            }
            button width=(icon_size) height=(icon_size) fx-click=(media::show_item_menu(item)) {
                image width=(icon_size) height=(icon_size) src=(public_img!("more-options-white.svg"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::{ApiSource, id::Id};
    use moosicbox_video_models::{ChannelRef, Thumbnail};

    use super::*;

    fn html(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn playlist() -> ApiVideoPlaylist {
        ApiVideoPlaylist {
            playlist_id: Id::String("PL1".into()),
            title: "A Playlist".into(),
            description: Some("Some videos".into()),
            owner: Some(ChannelRef {
                id: Id::String("UC1".into()),
                name: "A Channel".into(),
            }),
            item_count: Some(2),
            thumbnails: vec![Thumbnail::new("https://i.example/pl.jpg")],
            api_source: ApiSource::library(),
            ..ApiVideoPlaylist::default()
        }
    }

    fn video(id: &str, duration: f64) -> ApiVideo {
        ApiVideo {
            video_id: Id::String(id.into()),
            title: format!("Video {id}"),
            duration,
            channel: Some(ChannelRef {
                id: Id::String("UC1".into()),
                name: "A Channel".into(),
            }),
            api_source: ApiSource::library(),
            ..ApiVideo::default()
        }
    }

    #[test_log::test]
    fn the_page_is_laid_out_like_an_albums() {
        let videos = [video("a", 60.0), video("b", 90.0)];
        let html = html(&video_playlist_page_content(
            &playlist(),
            &videos,
            &LikedItems::new(&[videos[1].clone().into()]),
        ));

        assert!(html.contains("A Playlist") && html.contains("Some videos"));
        assert!(html.contains("https://i.example/pl.jpg"), "{html}");
        assert!(
            html.contains("/channels?channelId=UC1&amp;source=Library"),
            "{html}"
        );
        assert!(html.contains("2 tracks (2:30)"), "{html}");
        assert!(html.contains("Video a") && html.contains("Video b"));
        assert!(html.contains("Channel"), "the creator column: {html}");
        // Each row plays the playlist from itself
        assert!(html.contains("position\\&quot;:0}"), "{html}");
        assert!(html.contains("position\\&quot;:1}"), "{html}");
        assert!(html.contains("QueueVideoPlaylist") && html.contains("QueueVideos"));
        assert!(
            html.contains("/playlists/add?source=Library&amp;videoId=b"),
            "{html}"
        );
        assert_eq!(
            html.matches("heart-filled-white.svg").count(),
            1,
            "the liked video's heart: {html}"
        );
    }

    #[test_log::test]
    fn a_playlist_without_an_owner_links_to_no_channel() {
        let html = html(&video_playlist_page_content(
            &ApiVideoPlaylist {
                owner: None,
                ..playlist()
            },
            &[],
            &LikedItems::default(),
        ));

        assert!(html.contains("A Playlist"));
        assert!(!html.contains("/channels?"), "{html}");
        assert!(html.contains("0 tracks"), "{html}");
    }
}
