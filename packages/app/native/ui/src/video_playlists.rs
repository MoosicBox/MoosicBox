//! Video playlist pages.
//!
//! A video playlist is a video source's "album": its page is laid out like
//! an album's ([`crate::albums::album_layout`]), with its thumbnail as the
//! cover, its owner as the artist, buttons to play or queue it (and to add
//! a source's playlist to the library or download it), and a table of its
//! videos like an album's tracks: each with its thumbnail, channel, publish
//! date and length. The table loads a page of videos at a time, as they
//! scroll into view.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    template::{Containers, container},
    transformer::models::Visibility,
};
use moosicbox_media_models::ApiMediaItem;
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use moosicbox_video_models::api::{ApiVideo, ApiVideoPlaylist};

use crate::{
    Action, OnClick, action_button,
    albums::{album_layout, encode_query_value, media_table_with_columns},
    downloads::{
        ROW_DOWNLOAD_ICON_SIZE, VideoDownloads, confirm_download_url, video_download_icon_for,
        video_playlist_download_query,
    },
    formatting::TimeFormat as _,
    media, menus, page,
    playlists::{LikedItems, like_button},
    public_img,
    state::State,
    video_library::{VideoLibraryKind, video_library_button},
};

/// How many videos each page of a video playlist's table loads.
pub const VIDEO_PLAYLIST_PAGE_SIZE: u32 = 100;

/// Edge length of a video row's thumbnail.
const ROW_THUMBNAIL_SIZE: u16 = 40;

/// The URL of the route that renders the rows of the page of the videos of
/// the video playlist with `playlist_id` from `source` at `offset`, of at
/// most `limit` videos.
#[must_use]
pub fn video_playlist_videos_url(
    playlist_id: &Id,
    source: &ApiSource,
    offset: u32,
    limit: u32,
) -> String {
    format!(
        "/video-playlists/videos?playlistId={}&source={source}&offset={offset}&limit={limit}",
        encode_query_value(&playlist_id.to_string()),
    )
}

/// Describes how many videos a playlist has, like "12 videos".
#[must_use]
pub fn videos_summary(count: u32) -> String {
    if count == 1 {
        "1 video".to_string()
    } else {
        format!("{count} videos")
    }
}

/// Renders a video playlist's page content.
///
/// That's its thumbnail, title, owner and summary, the buttons that play,
/// queue, save or download all of it (confirming how many), and the first
/// page of its `videos`, each showing where its download is (from
/// `downloads`).
#[must_use]
pub fn video_playlist_page_content(
    host: &str,
    playlist: &ApiVideoPlaylist,
    videos: &Page<ApiVideo>,
    liked: &LikedItems,
    downloads: &VideoDownloads,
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
    let count = playlist.item_count.or_else(|| videos.total());
    let from_source = !playlist.api_source.is_library();
    let details = container! {
        h1 { (playlist.title) }
        @if let (Some(owner), Some(url)) = (&playlist.owner, &owner_url) {
            anchor href=(url) {
                h2 { (owner.name) }
            }
        }
        @if let Some(count) = count {
            div color=#aaa { (videos_summary(count)) }
        }
        @if let Some(description) = &playlist.description {
            div color=#888 padding-top=5 { (description) }
        }
    };

    album_layout(
        &crate::back_link("/", "Home"),
        &container! {
            div width=(size) { (media::video_playlist_thumbnail_img(host, playlist, size)) }
        },
        &details,
        &container! {
            (action_button("Play", public_img!("play-button.svg"), play))
            (action_button("Play next", public_img!("next-button.svg"), queue(true)))
            (action_button("Add to queue", public_img!("playlist.svg"), queue(false)))
            @if from_source {
                (action_button("Download all", public_img!("download.svg"), OnClick::Get(
                    confirm_download_url(&video_playlist_download_query(
                        &playlist.playlist_id,
                        &playlist.api_source,
                    )),
                )))
                (video_library_button(
                    VideoLibraryKind::VideoPlaylist,
                    &playlist.api_source,
                    &playlist.playlist_id,
                    false,
                ))
            }
        },
        &media_table_with_columns(
            &["#", "Title", "Channel", "Published", "Time", ""],
            &video_playlist_rows(host, playlist, videos, liked, downloads),
        ),
    )
}

/// Renders a complete video playlist page within the application layout.
#[must_use]
pub fn video_playlist(
    state: &State,
    host: &str,
    playlist: &ApiVideoPlaylist,
    videos: &Page<ApiVideo>,
    liked: &LikedItems,
    downloads: &VideoDownloads,
) -> Containers {
    page(
        state,
        &video_playlist_page_content(host, playlist, videos, liked, downloads),
    )
}

/// Renders the rows of a page of a video playlist's `videos`, like an
/// album's tracks.
///
/// Each has the number (a play button while hovered), the thumbnail and
/// title, the channel, when it was published, the time, and the video's
/// actions. While there are more, a last row loads the next page once
/// revealed, and is replaced by its rows.
#[must_use]
pub fn video_playlist_rows(
    host: &str,
    playlist: &ApiVideoPlaylist,
    videos: &Page<ApiVideo>,
    liked: &LikedItems,
    downloads: &VideoDownloads,
) -> Containers {
    let offset = videos.offset();
    let next = offset.saturating_add(u32::try_from(videos.len()).unwrap_or(u32::MAX));
    let more = videos.has_more() && !videos.is_empty() && next > offset;

    container! {
        @for (position, video) in (offset..).zip(videos.iter()) {
            (video_row(host, playlist, u16::try_from(position).unwrap_or(u16::MAX), video, liked.contains(video), downloads))
        }
        @if more {
            tr
                hx-get=(video_playlist_videos_url(
                    &playlist.playlist_id,
                    &playlist.api_source,
                    next,
                    videos.limit().clamp(1, VIDEO_PLAYLIST_PAGE_SIZE),
                ))
                hx-trigger="revealed"
                hx-swap="this"
            {
                td padding-x=10 min-height=50 color=#888 { "…" }
            }
        }
    }
}

/// Renders the row of `video`, at `position` in `playlist`.
fn video_row(
    host: &str,
    playlist: &ApiVideoPlaylist,
    position: u16,
    video: &ApiVideo,
    liked: bool,
    downloads: &VideoDownloads,
) -> Containers {
    let item = ApiMediaItem::Video(video.clone());
    let channel_url = media::subtitle_page_url(&item);
    let published = media::video_published(video).unwrap_or_default();

    container! {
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
                div direction=row align-items=center {
                    span .track-number { (u32::from(position) + 1) }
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
            }
            td padding-x=10 min-height=50 {
                anchor href=(media::video_url(video)) direction=row gap=10 align-items=center {
                    div width=(ROW_THUMBNAIL_SIZE) height=(ROW_THUMBNAIL_SIZE) {
                        (media::artwork_img(host, video, ROW_THUMBNAIL_SIZE))
                    }
                    (video.title)
                }
            }
            td padding-x=10 min-height=50 {
                (media::optional_link(video.channel_name().unwrap_or_default(), channel_url.as_deref()))
            }
            td padding-x=10 min-height=50 color=#aaa { (published) }
            td padding-x=10 min-height=50 {
                (video.duration.into_formatted())
            }
            td padding-x=10 min-height=50 {
                (video_actions(video, liked, downloads))
            }
        }
    }
}

/// Renders a video row's actions: like it, play it next, add it to the queue
/// or a playlist, download it (or where its download is, from
/// `downloads`), or open its menu.
fn video_actions(video: &ApiVideo, liked: bool, downloads: &VideoDownloads) -> Containers {
    let item = &ApiMediaItem::Video(video.clone());
    let icon_size = ROW_DOWNLOAD_ICON_SIZE;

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
            (video_download_icon_for(video, downloads, icon_size))
            button width=(icon_size) height=(icon_size) fx-click=(media::show_item_menu(item)) {
                image width=(icon_size) height=(icon_size) src=(public_img!("more-options-white.svg"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
            owner: Some(ChannelRef::new("UC1", "A Channel")),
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
            channel: Some(ChannelRef::new("UC1", "A Channel")),
            published_at: moosicbox_date_utils::chrono::parse_date_time("2023-11-02").ok(),
            thumbnails: vec![Thumbnail::new(format!("https://i.example/{id}.jpg"))],
            api_source: ApiSource::library(),
            ..ApiVideo::default()
        }
    }

    fn page(videos: Vec<ApiVideo>, offset: u32, has_more: bool) -> Page<ApiVideo> {
        Page::WithHasMore {
            items: videos,
            offset,
            limit: VIDEO_PLAYLIST_PAGE_SIZE,
            has_more,
        }
    }

    #[test_log::test]
    fn the_page_is_laid_out_like_an_albums() {
        let videos = vec![video("a", 60.0), video("b", 90.0)];
        let liked = LikedItems::new(&[videos[1].clone().into()]);
        let html = html(&video_playlist_page_content(
            "http://host",
            &playlist(),
            &page(videos, 0, false),
            &liked,
            &VideoDownloads::default(),
        ));

        assert!(html.contains("A Playlist") && html.contains("Some videos"));
        assert!(
            html.contains("http://host/files/video-playlists/PL1/200x200?source=Library&amp;"),
            "the thumbnail from the server: {html}"
        );
        assert!(!html.contains("i.example"), "{html}");
        assert!(
            html.contains("/channels?channelId=UC1&amp;source=Library"),
            "{html}"
        );
        assert!(html.contains("2 videos"), "{html}");
        assert!(html.contains("Video a") && html.contains("Video b"));
        for column in ["Channel", "Published", "Time"] {
            assert!(html.contains(column), "the {column} column: {html}");
        }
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
        // A library playlist is in the library already, and its videos'
        // files are where they're from
        assert!(!html.contains("/video-library"), "{html}");
        assert!(!html.contains("/download"), "{html}");
        assert!(!html.contains("revealed"), "every video: {html}");
    }

    #[test_log::test]
    fn rows_show_each_videos_thumbnail_channel_date_and_length() {
        let html = html(&video_playlist_rows(
            "http://host",
            &playlist(),
            &page(vec![video("a", 61.0)], 0, false),
            &LikedItems::default(),
            &VideoDownloads::default(),
        ));

        assert!(
            html.contains("http://host/files/videos/a/40x40?source=Library&amp;"),
            "the thumbnail from the server: {html}"
        );
        assert!(!html.contains("i.example"), "{html}");
        assert!(html.contains("A Channel"), "{html}");
        assert!(html.contains("November 02, 2023"), "{html}");
        assert!(html.contains("1:01"), "{html}");
    }

    #[test_log::test]
    fn a_page_with_more_loads_the_next_once_revealed() {
        let first = html(&video_playlist_rows(
            "http://host",
            &playlist(),
            &page(vec![video("a", 1.0), video("b", 1.0)], 0, true),
            &LikedItems::default(),
            &VideoDownloads::default(),
        ));
        assert!(
            first.contains(
                "/video-playlists/videos?playlistId=PL1&amp;source=Library&amp;offset=2&amp;limit=100"
            ),
            "{first}"
        );
        assert!(first.contains("hx-trigger=\"revealed\""), "{first}");

        // A later page numbers its rows on from where it starts
        let later = html(&video_playlist_rows(
            "http://host",
            &playlist(),
            &page(vec![video("c", 1.0)], 2, false),
            &LikedItems::default(),
            &VideoDownloads::default(),
        ));
        assert!(later.contains("position\\&quot;:2}"), "{later}");
        assert!(later.contains(">3<"), "{later}");
        assert!(!later.contains("revealed"), "{later}");
    }

    #[test_log::test]
    fn a_source_playlist_can_be_saved_and_downloaded() {
        let youtube = ApiSource::register("Youtube", "YouTube");
        let html = html(&video_playlist_page_content(
            "http://host",
            &ApiVideoPlaylist {
                playlist_id: Id::String("PL-1".into()),
                api_source: youtube,
                ..playlist()
            },
            &page(vec![], 0, false),
            &LikedItems::default(),
            &VideoDownloads::default(),
        ));

        assert!(
            html.contains("/video-library?kind=VIDEO_PLAYLIST&amp;source=Youtube&amp;id=PL-1"),
            "{html}"
        );
        // Downloading all of it asks to confirm how many first
        assert!(
            html.contains("hx-get=\"/download/confirm?source=Youtube&amp;videoPlaylistId=PL-1\""),
            "{html}"
        );
        assert!(html.contains("Download all"), "{html}");
    }

    #[test_log::test]
    fn a_playlist_without_an_owner_links_to_no_channel() {
        let html = html(&video_playlist_page_content(
            "http://host",
            &ApiVideoPlaylist {
                owner: None,
                item_count: None,
                description: None,
                ..playlist()
            },
            &page(vec![], 0, false),
            &LikedItems::default(),
            &VideoDownloads::default(),
        ));

        assert!(html.contains("A Playlist"));
        assert!(!html.contains("/channels?"), "{html}");
        assert!(!html.contains("videos"), "no count to tell: {html}");
    }

    #[test_log::test]
    fn the_summary_counts_videos() {
        assert_eq!(videos_summary(0), "0 videos");
        assert_eq!(videos_summary(1), "1 video");
        assert_eq!(videos_summary(320), "320 videos");
    }
}
