//! Channel pages.
//!
//! A channel is a video source's "artist": its page is laid out like an
//! artist's ([`crate::artists::artist_layout`]), with its avatar as the cover,
//! buttons to play, shuffle or queue its latest videos (and to add a
//! source's channel to the library), and sections for its videos and its
//! playlists, each loaded from the server once the page shows, a page at a
//! time as they scroll into view.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    template::{Containers, container},
    transformer::models::LayoutOverflow,
};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use moosicbox_video_models::api::{ApiChannel, ApiVideo, ApiVideoPlaylist};

use crate::{
    Action, action_button,
    artists::artist_layout,
    formatting::TimeFormat as _,
    media, menus, page, public_img,
    state::State,
    video_library::{VideoLibraryKind, video_library_button},
};

/// Edge length of a channel's videos' and playlists' cards.
pub const CARD_SIZE: u16 = 200;

/// How many videos or playlists each page of a channel's sections loads.
pub const CHANNEL_PAGE_SIZE: u32 = 30;

/// The URL of the route that renders the videos section of the channel with
/// `channel_id` from `source`: its first page.
#[must_use]
pub fn channel_videos_url(channel_id: &Id, source: &ApiSource) -> String {
    channel_videos_page_url(channel_id, source, 0, CHANNEL_PAGE_SIZE)
}

/// The URL of the route that renders the page of the videos of the channel
/// with `channel_id` from `source` at `offset`, of at most `limit` videos.
#[must_use]
pub fn channel_videos_page_url(
    channel_id: &Id,
    source: &ApiSource,
    offset: u32,
    limit: u32,
) -> String {
    format!(
        "/channels/videos?channelId={}&source={source}&offset={offset}&limit={limit}",
        crate::albums::encode_query_value(&channel_id.to_string()),
    )
}

/// The URL of the route that renders the playlists section of the channel
/// with `channel_id` from `source`: its first page.
#[must_use]
pub fn channel_playlists_url(channel_id: &Id, source: &ApiSource) -> String {
    channel_playlists_page_url(channel_id, source, 0, CHANNEL_PAGE_SIZE)
}

/// The URL of the route that renders the page of the playlists of the
/// channel with `channel_id` from `source` at `offset`, of at most `limit`
/// playlists.
#[must_use]
pub fn channel_playlists_page_url(
    channel_id: &Id,
    source: &ApiSource,
    offset: u32,
    limit: u32,
) -> String {
    format!(
        "/channels/playlists?channelId={}&source={source}&offset={offset}&limit={limit}",
        crate::albums::encode_query_value(&channel_id.to_string()),
    )
}

/// Renders a section that loads itself from `url` once it's shown.
fn loaded_section(url: &str) -> Containers {
    container! {
        div hx-get=(url) hx-trigger="load" hidden=(true) {}
    }
}

/// Describes how many subscribers a channel has, like "1,234 subscribers".
fn subscribers(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    if count == 1 {
        "1 subscriber".to_string()
    } else {
        format!("{grouped} subscribers")
    }
}

/// Renders a channel's page content: its avatar, name, handle and
/// subscribers, the buttons that play or queue its latest videos, and its
/// videos and playlists.
#[must_use]
pub fn channel_page_content(host: &str, channel: &ApiChannel) -> Containers {
    let play = |shuffle| Action::PlayChannel {
        channel_id: channel.channel_id.clone(),
        api_source: channel.api_source.clone(),
        shuffle,
    };
    let queue = |next| Action::QueueChannel {
        channel_id: channel.channel_id.clone(),
        api_source: channel.api_source.clone(),
        next,
    };
    let details = [
        channel.handle.clone(),
        channel.subscriber_count.map(subscribers),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    artist_layout(
        &crate::back_link("/", "Home"),
        &media::channel_avatar_img(host, channel, crate::ALBUM_ART_SIZE),
        &channel.title,
        (!details.is_empty())
            .then(|| container! { div color=#aaa { (details.join(" · ")) } })
            .as_ref(),
        &container! {
            (action_button("Play", public_img!("play-button.svg"), play(false)))
            (action_button("Shuffle", public_img!("playlist.svg"), play(true)))
            (action_button("Play next", public_img!("next-button.svg"), queue(true)))
            (action_button("Add to queue", public_img!("plus.svg"), queue(false)))
            @if !channel.api_source.is_library() {
                (video_library_button(
                    VideoLibraryKind::Channel,
                    &channel.api_source,
                    &channel.channel_id,
                    false,
                ))
            }
        },
        None,
        &container! {
            (loaded_section(&channel_videos_url(&channel.channel_id, &channel.api_source)))
            (loaded_section(&channel_playlists_url(&channel.channel_id, &channel.api_source)))
        },
    )
}

/// Renders a complete channel page within the application layout.
#[must_use]
pub fn channel(state: &State, host: &str, channel: &ApiChannel) -> Containers {
    page(state, &channel_page_content(host, channel))
}

/// Renders a page of `items`' cards, followed by a button that loads the
/// page after it (from `next(offset, limit)`) once revealed, while there are
/// more. The first page brings the section, titled `title`, that later
/// pages join; a first page with nothing on it renders nothing.
fn cards_page<T>(
    title: &str,
    items: &Page<T>,
    card: impl Fn(&T) -> Containers,
    next: impl FnOnce(u32, u32) -> String,
) -> Containers {
    let limit = items.limit().clamp(1, 100);
    let offset = items
        .offset()
        .saturating_add(u32::try_from(items.len()).unwrap_or(u32::MAX));
    let more = items.has_more() && !items.is_empty() && offset > items.offset();
    let cards = container! {
        @for item in items.iter() {
            (card(item))
        }
        @if more {
            button
                width=(CARD_SIZE)
                height=30
                hx-get=(next(offset, limit))
                hx-trigger="revealed"
                hx-swap="this"
            {
                "Auto-load more / retry"
            }
        }
    };

    if items.offset() > 0 {
        return cards;
    }
    if items.is_empty() {
        return container! {};
    }

    container! {
        div padding-y=20 {
            h2 { (title) }
            div
                direction=row
                overflow-x=(LayoutOverflow::Wrap { grid: true })
                grid-cell-size=(CARD_SIZE)
                justify-content=space-evenly
                gap=15
                padding-y=15
            {
                (cards)
            }
        }
    }
}

/// Renders a page of the videos of the channel with `channel_id` from
/// `source`: a card for each video, newest first. The first page brings the
/// "Videos" section; the next loads once revealed.
#[must_use]
pub fn channel_videos(
    host: &str,
    channel_id: &Id,
    source: &ApiSource,
    videos: &Page<ApiVideo>,
) -> Containers {
    let card = |video: &ApiVideo| video_card(host, video);
    cards_page("Videos", videos, card, |offset, limit| {
        channel_videos_page_url(channel_id, source, offset, limit)
    })
}

/// Renders a page of the playlists of the channel with `channel_id` from
/// `source`: a card for each playlist. The first page brings the
/// "Playlists" section; the next loads once revealed.
#[must_use]
pub fn channel_playlists(
    host: &str,
    channel_id: &Id,
    source: &ApiSource,
    playlists: &Page<ApiVideoPlaylist>,
) -> Containers {
    let card = |playlist: &ApiVideoPlaylist| video_playlist_card(host, playlist);
    cards_page("Playlists", playlists, card, |offset, limit| {
        channel_playlists_page_url(channel_id, source, offset, limit)
    })
}

/// Renders a video's card: its thumbnail, with buttons that play it or open
/// its menu, then its title, when it was published and how long it is.
#[must_use]
pub fn video_card(host: &str, video: &ApiVideo) -> Containers {
    let cover = crate::cover_with_controls(
        CARD_SIZE,
        &media::artwork_img(host, video, CARD_SIZE),
        Action::PlayVideos {
            videos: video.into(),
        },
        menus::show_video_menu(video),
    );
    let published = media::video_published(video);

    container! {
        div width=(CARD_SIZE) gap=5 fx-context-menu=(menus::show_video_menu(video)) {
            (cover)
            div align-items=center text-align=center white-space=(hyperchad::transformer::models::WhiteSpace::Normal) text-overflow=ellipsis {
                div { (video.title) }
                div color=#aaa {
                    @if let Some(published) = published {
                        (published) " · "
                    }
                    (video.duration.into_formatted())
                }
            }
        }
    }
}

/// Renders a video playlist's card: its thumbnail and title, linking to its
/// page, and how many videos it has.
#[must_use]
pub fn video_playlist_card(host: &str, playlist: &ApiVideoPlaylist) -> Containers {
    let url = media::video_playlist_page_url(&playlist.playlist_id, &playlist.api_source);

    container! {
        div width=(CARD_SIZE) gap=5 {
            anchor href=(url) width=(CARD_SIZE) height=(CARD_SIZE) {
                (media::video_playlist_thumbnail_img(host, playlist, CARD_SIZE))
            }
            div align-items=center text-align=center white-space=(hyperchad::transformer::models::WhiteSpace::Normal) text-overflow=ellipsis {
                anchor href=(url) { (playlist.title) }
                @if let Some(count) = playlist.item_count {
                    div color=#aaa {
                        (if count == 1 { "1 video".to_string() } else { format!("{count} videos") })
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_video_models::{ChannelRef, Thumbnail};

    use super::*;

    const HOST: &str = "http://server";

    fn html(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn channel() -> ApiChannel {
        ApiChannel {
            channel_id: Id::String("UC 1".into()),
            title: "A Channel".into(),
            handle: Some("@channel".into()),
            subscriber_count: Some(1_234_567),
            thumbnails: vec![Thumbnail::new("https://i.example/avatar.jpg")],
            api_source: ApiSource::library(),
            ..ApiChannel::default()
        }
    }

    #[test_log::test]
    fn the_page_is_laid_out_like_an_artists() {
        let html = html(&channel_page_content(HOST, &channel()));

        assert!(html.contains("A Channel"), "{html}");
        assert!(html.contains("@channel · 1,234,567 subscribers"), "{html}");
        // The avatar comes from the server, never from where the source keeps it.
        assert!(
            html.contains("http://server/files/channels/UC%201/200x200?source=Library&amp;"),
            "{html}"
        );
        assert!(!html.contains("i.example"), "{html}");
        for label in ["Play", "Shuffle", "Play next", "Add to queue"] {
            assert!(html.contains(label), "missing {label}");
        }
        assert!(html.contains("PlayChannel") && html.contains("QueueChannel"));
        assert!(
            html.contains("/channels/videos?channelId=UC%201&amp;source=Library&amp;offset=0"),
            "{html}"
        );
        assert!(
            html.contains("/channels/playlists?channelId=UC%201&amp;source=Library&amp;offset=0"),
            "{html}"
        );
    }

    #[test_log::test]
    fn a_channel_without_details_has_no_details_line() {
        let html = html(&channel_page_content(
            HOST,
            &ApiChannel {
                handle: None,
                subscriber_count: None,
                ..channel()
            },
        ));

        assert!(!html.contains("subscribers"), "{html}");
        assert!(!html.contains(" · "), "{html}");
    }

    #[test_log::test]
    fn subscribers_are_grouped_by_thousands() {
        assert_eq!(subscribers(0), "0 subscribers");
        assert_eq!(subscribers(1), "1 subscriber");
        assert_eq!(subscribers(999), "999 subscribers");
        assert_eq!(subscribers(1000), "1,000 subscribers");
        assert_eq!(subscribers(12_345_678), "12,345,678 subscribers");
    }

    fn page<T>(items: Vec<T>, offset: u32, has_more: bool) -> Page<T> {
        Page::WithHasMore {
            items,
            offset,
            limit: CHANNEL_PAGE_SIZE,
            has_more,
        }
    }

    fn chan() -> Id {
        Id::String("UC 1".into())
    }

    fn video(id: &str) -> ApiVideo {
        ApiVideo {
            video_id: Id::String(id.into()),
            title: format!("Video {id}"),
            duration: 125.0,
            channel: Some(ChannelRef::new(chan(), "A Channel")),
            published_at: moosicbox_date_utils::chrono::parse_date_time("2024-03-09").ok(),
            thumbnails: vec![Thumbnail::new(format!("https://i.example/{id}.jpg"))],
            api_source: ApiSource::library(),
            ..ApiVideo::default()
        }
    }

    #[test_log::test]
    fn videos_are_cards_that_play_them() {
        let html = html(&channel_videos(
            HOST,
            &chan(),
            &ApiSource::library(),
            &page(vec![video("v1")], 0, false),
        ));

        assert!(
            html.contains("Videos") && html.contains("Video v1"),
            "{html}"
        );
        assert!(html.contains("March 09, 2024 · 2:05"), "{html}");
        assert!(
            html.contains("http://server/files/videos/v1/200x200?source=Library&amp;"),
            "{html}"
        );
        assert!(!html.contains("i.example"), "{html}");
        assert!(html.contains("PlayVideos") && html.contains("ShowVideoMenu"));
        assert!(!html.contains("revealed"), "the last page: {html}");

        // A listed video's date is the source's own relative words.
        let listed = ApiVideo {
            published_text: Some("3 weeks ago".into()),
            ..video("v2")
        };
        let card = self::html(&video_card(HOST, &listed));
        assert!(card.contains("3 weeks ago · 2:05"), "{card}");
        assert!(!card.contains("March 09, 2024"), "{card}");
    }

    #[test_log::test]
    fn a_page_with_more_loads_the_next_once_revealed() {
        let first = html(&channel_videos(
            HOST,
            &chan(),
            &ApiSource::library(),
            &page(vec![video("v1"), video("v2")], 0, true),
        ));
        assert!(first.contains("<h2>Videos</h2>"), "{first}");
        assert!(
            first.contains(
                "/channels/videos?channelId=UC%201&amp;source=Library&amp;offset=2&amp;limit=30"
            ),
            "{first}"
        );
        assert!(first.contains("hx-trigger=\"revealed\""), "{first}");

        // Later pages join the section: no heading of their own
        let later = html(&channel_videos(
            HOST,
            &chan(),
            &ApiSource::library(),
            &page(vec![video("v3")], 2, false),
        ));
        assert!(later.contains("Video v3"), "{later}");
        assert!(!later.contains("<h2>"), "{later}");
        assert!(!later.contains("revealed"), "{later}");

        let playlists = html(&channel_playlists(
            HOST,
            &chan(),
            &ApiSource::library(),
            &page(
                vec![ApiVideoPlaylist {
                    playlist_id: Id::String("PL1".into()),
                    title: "A Playlist".into(),
                    api_source: ApiSource::library(),
                    ..ApiVideoPlaylist::default()
                }],
                30,
                true,
            ),
        ));
        assert!(
            playlists.contains(
                "/channels/playlists?channelId=UC%201&amp;source=Library&amp;offset=31&amp;limit=30"
            ),
            "{playlists}"
        );
    }

    #[test_log::test]
    fn playlists_are_cards_that_link_to_them() {
        let playlist = ApiVideoPlaylist {
            playlist_id: Id::String("PL1".into()),
            title: "A Playlist".into(),
            item_count: Some(12),
            thumbnails: vec![Thumbnail::new("https://i.example/pl.jpg")],
            api_source: ApiSource::library(),
            ..ApiVideoPlaylist::default()
        };
        let html = html(&channel_playlists(
            HOST,
            &chan(),
            &ApiSource::library(),
            &page(vec![playlist], 0, false),
        ));

        assert!(html.contains("Playlists") && html.contains("A Playlist"));
        assert!(html.contains("12 videos"), "{html}");
        assert!(
            html.contains("http://server/files/video-playlists/PL1/200x200?source=Library&amp;"),
            "{html}"
        );
        assert!(!html.contains("i.example"), "{html}");
        assert!(
            html.contains("/video-playlists?playlistId=PL1&amp;source=Library"),
            "{html}"
        );
    }

    #[test_log::test]
    fn empty_sections_render_nothing() {
        let library = ApiSource::library();
        assert_eq!(
            channel_videos(HOST, &chan(), &library, &page(vec![], 0, false)),
            vec![]
        );
        assert_eq!(
            channel_playlists(HOST, &chan(), &library, &page(vec![], 0, false)),
            vec![]
        );
    }

    #[test_log::test]
    fn a_source_channel_can_be_added_to_the_library() {
        let youtube = ApiSource::register("Youtube", "YouTube");
        let from_youtube = html(&channel_page_content(
            HOST,
            &ApiChannel {
                api_source: youtube,
                ..channel()
            },
        ));
        assert!(
            from_youtube.contains("/video-library?kind=CHANNEL&amp;source=Youtube&amp;id=UC%201"),
            "{from_youtube}"
        );

        // A library channel is in it already
        let library = html(&channel_page_content(HOST, &channel()));
        assert!(!library.contains("/video-library"), "{library}");
    }
}
