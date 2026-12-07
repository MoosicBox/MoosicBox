//! Channel pages.
//!
//! A channel is a video source's "artist": its page is laid out like an
//! artist's ([`crate::artists::artist_layout`]), with its avatar as the cover,
//! buttons to play, shuffle or queue its latest videos, and sections for its
//! videos and its playlists, each loaded from the server once the page shows.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    template::{Containers, container},
    transformer::models::LayoutOverflow,
};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_video_models::api::{ApiChannel, ApiVideo, ApiVideoPlaylist};

use crate::{
    Action, action_button,
    artists::artist_layout,
    formatting::{TimeFormat as _, format_date},
    media, menus, page, public_img,
    state::State,
};

/// Edge length of a channel's videos' and playlists' cards.
pub const CARD_SIZE: u16 = 200;

/// The URL of the route that renders the videos section of the channel with
/// `channel_id` from `source`.
#[must_use]
pub fn channel_videos_url(channel_id: &Id, source: &ApiSource) -> String {
    format!(
        "/channels/videos?channelId={}&source={source}",
        crate::albums::encode_query_value(&channel_id.to_string()),
    )
}

/// The URL of the route that renders the playlists section of the channel
/// with `channel_id` from `source`.
#[must_use]
pub fn channel_playlists_url(channel_id: &Id, source: &ApiSource) -> String {
    format!(
        "/channels/playlists?channelId={}&source={source}",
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
pub fn channel_page_content(channel: &ApiChannel) -> Containers {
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
        &media::thumbnail_img(channel.thumbnail(), crate::ALBUM_ART_SIZE),
        &channel.title,
        (!details.is_empty())
            .then(|| container! { div color=#aaa { (details.join(" · ")) } })
            .as_ref(),
        &container! {
            (action_button("Play", public_img!("play-button.svg"), play(false)))
            (action_button("Shuffle", public_img!("playlist.svg"), play(true)))
            (action_button("Play next", public_img!("next-button.svg"), queue(true)))
            (action_button("Add to queue", public_img!("plus.svg"), queue(false)))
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
pub fn channel(state: &State, channel: &ApiChannel) -> Containers {
    page(state, &channel_page_content(channel))
}

/// Renders a section of cards titled `title`, in a grid like an artist's
/// albums, or nothing when there are no cards.
fn cards_section(title: &str, empty: bool, cards: &Containers) -> Containers {
    if empty {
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

/// Renders a channel's videos section: a card for each video, newest first.
#[must_use]
pub fn channel_videos(videos: &[ApiVideo]) -> Containers {
    cards_section(
        "Videos",
        videos.is_empty(),
        &videos.iter().flat_map(video_card).collect(),
    )
}

/// Renders a channel's playlists section: a card for each playlist.
#[must_use]
pub fn channel_playlists(playlists: &[ApiVideoPlaylist]) -> Containers {
    cards_section(
        "Playlists",
        playlists.is_empty(),
        &playlists.iter().flat_map(video_playlist_card).collect(),
    )
}

/// Renders a video's card: its thumbnail, with buttons that play it or open
/// its menu, then its title, when it was published and how long it is.
#[must_use]
pub fn video_card(video: &ApiVideo) -> Containers {
    let cover = crate::cover_with_controls(
        CARD_SIZE,
        &media::thumbnail_img(video.thumbnail(), CARD_SIZE),
        Action::PlayVideos {
            video_ids: vec![video.video_id.clone()],
            api_source: video.api_source.clone(),
        },
        menus::show_video_menu(video),
    );
    let published = video
        .published_at
        .as_ref()
        .map(|date| format_date(date, "%B %d, %Y"));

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
pub fn video_playlist_card(playlist: &ApiVideoPlaylist) -> Containers {
    let url = media::video_playlist_page_url(&playlist.playlist_id, &playlist.api_source);

    container! {
        div width=(CARD_SIZE) gap=5 {
            anchor href=(url) width=(CARD_SIZE) height=(CARD_SIZE) {
                (media::thumbnail_img(playlist.thumbnail(), CARD_SIZE))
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
        let html = html(&channel_page_content(&channel()));

        assert!(html.contains("A Channel"), "{html}");
        assert!(html.contains("@channel · 1,234,567 subscribers"), "{html}");
        assert!(html.contains("https://i.example/avatar.jpg"), "{html}");
        for label in ["Play", "Shuffle", "Play next", "Add to queue"] {
            assert!(html.contains(label), "missing {label}");
        }
        assert!(html.contains("PlayChannel") && html.contains("QueueChannel"));
        assert!(
            html.contains("/channels/videos?channelId=UC%201&amp;source=Library"),
            "{html}"
        );
        assert!(
            html.contains("/channels/playlists?channelId=UC%201&amp;source=Library"),
            "{html}"
        );
    }

    #[test_log::test]
    fn a_channel_without_details_has_no_details_line() {
        let html = html(&channel_page_content(&ApiChannel {
            handle: None,
            subscriber_count: None,
            ..channel()
        }));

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

    #[test_log::test]
    fn videos_are_cards_that_play_them() {
        let video = ApiVideo {
            video_id: Id::String("v1".into()),
            title: "A Video".into(),
            duration: 125.0,
            channel: Some(ChannelRef {
                id: Id::String("UC 1".into()),
                name: "A Channel".into(),
            }),
            thumbnails: vec![Thumbnail::new("https://i.example/v1.jpg")],
            api_source: ApiSource::library(),
            ..ApiVideo::default()
        };
        let html = html(&channel_videos(&[video]));

        assert!(
            html.contains("Videos") && html.contains("A Video"),
            "{html}"
        );
        assert!(html.contains("2:05"), "{html}");
        assert!(html.contains("https://i.example/v1.jpg"), "{html}");
        assert!(html.contains("PlayVideos") && html.contains("ShowVideoMenu"));
    }

    #[test_log::test]
    fn playlists_are_cards_that_link_to_them() {
        let playlist = ApiVideoPlaylist {
            playlist_id: Id::String("PL1".into()),
            title: "A Playlist".into(),
            item_count: Some(12),
            api_source: ApiSource::library(),
            ..ApiVideoPlaylist::default()
        };
        let html = html(&channel_playlists(&[playlist]));

        assert!(html.contains("Playlists") && html.contains("A Playlist"));
        assert!(html.contains("12 videos"), "{html}");
        assert!(
            html.contains("/video-playlists?playlistId=PL1&amp;source=Library"),
            "{html}"
        );
    }

    #[test_log::test]
    fn empty_sections_render_nothing() {
        assert_eq!(channel_videos(&[]), vec![]);
        assert_eq!(channel_playlists(&[]), vec![]);
    }
}
