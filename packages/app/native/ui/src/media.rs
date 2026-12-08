//! Media items, tracks and videos alike, presented as audio.
//!
//! Every list row, the player bar, the now playing page and the play queue
//! show an item through [`Playable`]: its title, then its subtitle (a track's
//! artist, a video's channel), then its artwork (an album cover, a
//! thumbnail). What an item links to depends on its kind: a track's title
//! and artwork go to its album and its subtitle to its artist; a video's
//! title and thumbnail go to its own page and its subtitle to its channel.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_media_models::{ApiMediaItem, ArtworkRef, MediaKind, MediaRef, Playable};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_video_models::{
    ChannelRef, VideoSource,
    api::{ApiChannel, ApiVideo, ApiVideoPlaylist},
};

use crate::{
    Action, albums, artists,
    downloads::{ROW_DOWNLOAD_ICON_SIZE, VideoDownloads, video_download_icon_for},
    formatting::TimeFormat as _,
    menus,
};

/// The URL of the page of the channel with `channel_id` from `source`.
#[must_use]
pub fn channel_page_url(channel_id: &Id, source: &ApiSource) -> String {
    format!(
        "/channels?channelId={}&source={source}",
        albums::encode_query_value(&channel_id.to_string()),
    )
}

/// The URL of the page of the video with `video_id` from `source`.
#[must_use]
pub fn video_page_url(video_id: &Id, source: &ApiSource) -> String {
    format!(
        "/videos?videoId={}&source={source}",
        albums::encode_query_value(&video_id.to_string()),
    )
}

/// The URL of `video`'s page.
#[must_use]
pub fn video_url(video: &ApiVideo) -> String {
    video_page_url(&video.video_id, &video.api_source)
}

/// The URL of the page of the video playlist with `playlist_id` from
/// `source`.
#[must_use]
pub fn video_playlist_page_url(playlist_id: &Id, source: &ApiSource) -> String {
    format!(
        "/video-playlists?playlistId={}&source={source}",
        albums::encode_query_value(&playlist_id.to_string()),
    )
}

/// The URL of the route that describes the quality of the stream a video
/// plays from, like "`YouTube` Opus 160k".
pub const VIDEO_QUALITY_URL: &str = "/video-quality";

/// The URL of the route that describes the quality of the stream `video`
/// plays from ([`VIDEO_QUALITY_URL`]).
///
/// It names the video by its `videoId` and the `source` it plays from, with
/// the `origin` source its stream comes from unless it's a local file.
#[must_use]
pub fn video_quality_url(video: &ApiVideo) -> String {
    let origin = match &video.source {
        VideoSource::Api(origin) => format!("&origin={origin}"),
        VideoSource::Local => String::new(),
    };
    format!(
        "{VIDEO_QUALITY_URL}?videoId={}&source={}{origin}",
        albums::encode_query_value(&video.video_id.to_string()),
        video.api_source,
    )
}

/// Renders what a video plays as, `quality` (like "`YouTube` Opus 160k"), or
/// just that it's a video when that isn't known.
#[must_use]
pub fn video_quality(quality: Option<&str>) -> Containers {
    let quality = quality.filter(|quality| !quality.is_empty());
    container! {
        (quality.unwrap_or("Video"))
    }
}

/// The source `video` comes from and its id there, where it's downloaded
/// from.
///
/// It's its own for a video from a source, the one it was added from for a
/// library video, and none for a video that is a local file (a downloaded
/// one).
#[must_use]
pub fn video_origin(video: &ApiVideo) -> Option<(ApiSource, Id)> {
    if !video.api_source.is_library() {
        return Some((video.api_source.clone(), video.video_id.clone()));
    }
    match &video.source {
        VideoSource::Api(source) => video
            .sources
            .get(source)
            .map(|id| (source.clone(), id.clone())),
        VideoSource::Local => None,
    }
}

/// When `video` was published, as a row or card shows it: the source's own
/// words when that is all it said ("3 weeks ago"; the date they work out to
/// is only approximate), else the date.
#[must_use]
pub fn video_published(video: &ApiVideo) -> Option<String> {
    video.published_text.clone().or_else(|| {
        video
            .published_at
            .as_ref()
            .map(|date| crate::formatting::format_date(date, "%B %d, %Y"))
    })
}

/// The URL of `artwork` covering `pixels` square, from the server at `host`.
///
/// It is an album cover, a video's thumbnail, a channel's avatar, or a video
/// playlist's thumbnail (see [`ArtworkRef::server_path`]). Clients never
/// fetch artwork from where a source keeps it.
#[must_use]
pub fn artwork_url(host: &str, artwork: &ArtworkRef, pixels: u16) -> String {
    artwork_box_url(host, artwork, pixels, pixels)
}

/// The URL of `artwork` covering a `width` x `height` box, from the server
/// at `host` (see [`artwork_url`] for a square).
#[must_use]
pub fn artwork_box_url(host: &str, artwork: &ArtworkRef, width: u16, height: u16) -> String {
    format!(
        "{host}{}&{}",
        artwork.server_path(width, height),
        crate::server::files_query(),
    )
}

/// Renders `artwork` `size` pixels wide, at each screen density (see
/// [`crate::cover_img`]), or the placeholder without any.
#[must_use]
pub fn artwork_ref_img(host: &str, artwork: Option<&ArtworkRef>, size: u16) -> Containers {
    crate::cover_img(
        size,
        artwork.map(|artwork| move |pixels| artwork_url(host, artwork, pixels)),
    )
}

/// Renders `item`'s artwork (a track's album cover, a video's thumbnail)
/// `size` pixels wide, or the placeholder when it has none.
#[must_use]
pub fn artwork_img(host: &str, item: &impl Playable, size: u16) -> Containers {
    artwork_ref_img(host, item.artwork().as_ref(), size)
}

/// Renders `channel`'s avatar `size` pixels wide, or the placeholder when
/// it has none.
#[must_use]
pub fn channel_avatar_img(host: &str, channel: &ApiChannel, size: u16) -> Containers {
    artwork_ref_img(host, ArtworkRef::of_channel(channel).as_ref(), size)
}

/// How tall a channel's banner is shown.
pub const CHANNEL_BANNER_HEIGHT: u16 = 120;

/// The size of `channel`'s banner the server is asked for: as wide as a
/// wide screen's page, in a banner's proportions (about 6:1).
const CHANNEL_BANNER_PIXELS: (u16, u16) = (1600, 264);

/// Renders `channel`'s banner across the page, [`CHANNEL_BANNER_HEIGHT`]
/// tall and cropped to fit, or nothing when it has none.
#[must_use]
pub fn channel_banner_img(host: &str, channel: &ApiChannel) -> Containers {
    let Some(banner) = ArtworkRef::of_channel_banner(channel) else {
        return container! {};
    };
    let (width, height) = CHANNEL_BANNER_PIXELS;

    container! {
        image
            loading=(hyperchad::transformer::models::ImageLoading::Lazy)
            src=(artwork_box_url(host, &banner, width, height))
            width=100%
            height=(CHANNEL_BANNER_HEIGHT)
            fit="cover"
            border-radius=10;
    }
}

/// Renders the avatar of `channel` (a video's channel, from `source`)
/// `size` pixels wide, or the placeholder when it has none.
///
/// A library video's channel carries no thumbnails of its own, but the
/// library keeps the channel's, so the server is asked for it (the
/// placeholder stays when it has none).
#[must_use]
pub fn channel_ref_avatar_img(
    host: &str,
    channel: &ChannelRef,
    source: &ApiSource,
    size: u16,
) -> Containers {
    let avatar = (!channel.thumbnails.is_empty() || source.is_library())
        .then(|| ArtworkRef::channel(channel.id.clone(), source.clone()));
    artwork_ref_img(host, avatar.as_ref(), size)
}

/// Renders `video`'s thumbnail `width` pixels wide in its own wide
/// proportions (16:9), or the placeholder when it has none.
#[must_use]
pub fn wide_thumbnail_img(host: &str, video: &ApiVideo, width: u16) -> Containers {
    let artwork = video.artwork();
    crate::image_box(
        width,
        wide_height(width),
        artwork.as_ref().map(|artwork| {
            move |pixels, pixel_height| artwork_box_url(host, artwork, pixels, pixel_height)
        }),
    )
}

/// The height of a 16:9 box `width` pixels wide, like a video's.
#[must_use]
pub const fn wide_height(width: u16) -> u16 {
    // At most `u16::MAX * 9 / 16`, so it always fits
    #[allow(clippy::cast_possible_truncation)]
    let height = (width as u32 * 9 / 16) as u16;
    height
}

/// Renders `playlist`'s thumbnail `size` pixels wide, or the placeholder
/// when it has none.
#[must_use]
pub fn video_playlist_thumbnail_img(
    host: &str,
    playlist: &ApiVideoPlaylist,
    size: u16,
) -> Containers {
    artwork_ref_img(host, ArtworkRef::of_video_playlist(playlist).as_ref(), size)
}

/// Width of the thumbnail of a video's row ([`video_row`]).
pub const VIDEO_ROW_THUMBNAIL_WIDTH: u16 = 160;

/// Renders a video's row: its thumbnail (with buttons that play it or open
/// its menu while hovered) and title, opening its page, its channel, its
/// numbers, its length, and its download (from `downloads`).
#[must_use]
pub fn video_row(host: &str, video: &ApiVideo, downloads: &VideoDownloads) -> Containers {
    let url = video_url(video);
    let channel_url = video_channel_url(video);
    let width = VIDEO_ROW_THUMBNAIL_WIDTH;
    let height = wide_height(width);
    let published = [
        video
            .view_count
            .map(|views| crate::formatting::counted(views, "view", "views")),
        video_published(video),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    container! {
        div direction=row gap=10 fx-context-menu=(menus::show_video_menu(video)) {
            anchor href=(url) width=(width) height=(height) {
                (crate::artwork_with_controls(
                    width,
                    height,
                    &wide_thumbnail_img(host, video, width),
                    Action::PlayVideos { videos: video.into() },
                    menus::show_video_menu(video),
                ))
            }
            div flex=1 gap=3 {
                anchor href=(url) { (video.title) }
                @if let Some(channel) = video.channel_name() {
                    div color=#aaa { (optional_link(channel, channel_url.as_deref())) }
                }
                @if !published.is_empty() {
                    div color=#888 { (published.join(" \u{b7} ")) }
                }
            }
            div align-items=end gap=8 {
                div color=#888 { (video.duration.into_formatted()) }
                (video_download_icon_for(video, downloads, ROW_DOWNLOAD_ICON_SIZE))
            }
        }
    }
}

/// The page its title and artwork open: a track's album (in the track's
/// version), or a video's own page.
#[must_use]
pub fn item_page_url(item: &ApiMediaItem) -> Option<String> {
    match item {
        ApiMediaItem::Track(track) => Some(albums::album_page_url(
            &track.album_id.to_string(),
            false,
            Some(&track.api_source),
            Some(&track.track_source),
            track.sample_rate,
            track.bit_depth,
        )),
        ApiMediaItem::Video(video) => Some(video_url(video)),
    }
}

/// The page of whoever made `item`: a track's artist, or a video's channel.
#[must_use]
pub fn subtitle_page_url(item: &ApiMediaItem) -> Option<String> {
    match item {
        ApiMediaItem::Track(track) => Some(artists::artist_source_page_url(
            &track.artist_id.to_string(),
            &track.api_source,
        )),
        ApiMediaItem::Video(video) => video_channel_url(video),
    }
}

/// What `item` plays from, named and linked: a track's album, or a video's
/// channel.
#[must_use]
pub fn playing_from(item: &ApiMediaItem) -> Option<(&str, String)> {
    match item {
        ApiMediaItem::Track(track) => Some((track.album.as_str(), item_page_url(item)?)),
        ApiMediaItem::Video(video) => Some((video.channel_name()?, video_channel_url(video)?)),
    }
}

/// The line under an item's title in a list: a track's artist and album, or
/// a video's channel.
#[must_use]
pub fn details_line(item: &ApiMediaItem) -> String {
    match item {
        ApiMediaItem::Track(track) => format!("{} - {}", track.artist, track.album),
        ApiMediaItem::Video(video) => video.channel_name().unwrap_or_default().to_string(),
    }
}

/// Renders the line under an item's title in a list ([`details_line`]),
/// a video's channel linking to its page.
#[must_use]
pub fn details(item: &ApiMediaItem) -> Containers {
    match item {
        ApiMediaItem::Track(_) => container! { (details_line(item)) },
        ApiMediaItem::Video(video) => {
            if let (Some(channel), Some(url)) = (video.channel_name(), video_channel_url(video)) {
                container! { anchor href=(url) { (channel) } }
            } else {
                container! { (details_line(item)) }
            }
        }
    }
}

/// The page of `video`'s channel, if it has one.
#[must_use]
pub fn video_channel_url(video: &ApiVideo) -> Option<String> {
    video
        .channel
        .as_ref()
        .map(|channel| channel_page_url(&channel.id, &video.api_source))
}

/// The action that opens `item`'s menu.
#[must_use]
pub fn show_item_menu(item: &ApiMediaItem) -> Action {
    match item {
        ApiMediaItem::Track(track) => menus::show_track_menu(track),
        ApiMediaItem::Video(video) => menus::show_video_menu(video),
    }
}

/// The action that adds `item` to the queue, right after the current item
/// when `next`.
#[must_use]
pub fn queue_item(item: &ApiMediaItem, next: bool) -> Action {
    match item {
        ApiMediaItem::Track(track) => Action::QueueTracks {
            track_ids: vec![track.track_id.clone()],
            api_source: track.api_source.clone(),
            next,
        },
        ApiMediaItem::Video(video) => Action::QueueVideos {
            videos: video.into(),
            next,
        },
    }
}

/// The query naming `item` by its `source` and its `trackId` or `videoId`.
///
/// Adding to a playlist takes it. Liking names an item by `type` and `id`
/// instead ([`crate::playlists::liked_item_url`]).
#[must_use]
pub fn item_query(item: &impl Playable) -> String {
    let media = item.media_ref();
    let name = match media.kind {
        MediaKind::Track => "trackId",
        MediaKind::Video => "videoId",
    };
    format!(
        "source={}&{name}={}",
        media.api_source(),
        albums::encode_query_value(&media.id.to_string()),
    )
}

/// A DOM element ID for `media` with `prefix`, made of letters, digits and
/// dashes.
#[must_use]
pub fn media_element_id(prefix: &str, media: &MediaRef) -> String {
    format!(
        "{prefix}-{}",
        format!("{}-{}-{}", media.kind, media.api_source(), media.id)
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
    )
}

/// Renders `item`'s artwork `size` pixels wide, linking to its page when it
/// has one.
#[must_use]
pub fn artwork_link(host: &str, item: &ApiMediaItem, size: u16) -> Containers {
    let artwork = artwork_img(host, item, size);
    item_page_url(item).map_or_else(
        || {
            container! {
                div width=(size) height=(size) { (artwork) }
            }
        },
        |url| {
            container! {
                anchor href=(url) width=(size) height=(size) { (artwork) }
            }
        },
    )
}

/// Renders `text`, linking to `url` when there is one.
#[must_use]
pub fn optional_link(text: &str, url: Option<&str>) -> Containers {
    optional_link_to(&container! { (text) }, url)
}

/// Renders `text` inline (in the line around it), linking to `url` when
/// there is one.
#[must_use]
pub fn inline_link(text: &str, url: Option<&str>) -> Containers {
    url.map_or_else(
        || container! { (text) },
        |url| container! { anchor href=(url) { (text) } },
    )
}

/// Renders `content`, linking to `url` when there is one.
#[must_use]
pub fn optional_link_to(content: &Containers, url: Option<&str>) -> Containers {
    url.map_or_else(
        || container! { div { (content) } },
        |url| container! { anchor href=(url) { (content) } },
    )
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::{TrackApiSource, api::ApiTrack};
    use moosicbox_video_models::{ChannelRef, Thumbnail};

    use super::*;

    fn track() -> ApiTrack {
        ApiTrack {
            track_id: Id::Number(7),
            title: "Song".into(),
            artist: "Artist".into(),
            artist_id: Id::Number(3),
            album: "Album".into(),
            album_id: Id::Number(2),
            contains_cover: true,
            api_source: ApiSource::library(),
            track_source: TrackApiSource::Local,
            ..ApiTrack::default()
        }
    }

    fn video(channel: bool) -> ApiVideo {
        ApiVideo {
            video_id: Id::String("v 1".into()),
            title: "Clip".into(),
            channel: channel.then(|| ChannelRef::new("c1", "Channel")),
            thumbnails: vec![Thumbnail::new("https://i.example/v1.jpg")],
            api_source: ApiSource::library(),
            ..ApiVideo::default()
        }
    }

    fn html(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn youtube() -> ApiSource {
        ApiSource::register("Youtube", "YouTube")
    }

    #[test_log::test]
    fn a_video_shows_its_sources_publish_words_else_its_date() {
        let date = moosicbox_date_utils::chrono::parse_date_time("2023-11-14T16:13:44").ok();
        // A list's relative words: their date is only approximate.
        let listed = ApiVideo {
            published_at: date,
            published_text: Some("3 weeks ago".into()),
            ..video(true)
        };
        assert_eq!(video_published(&listed).as_deref(), Some("3 weeks ago"));
        // An exact date.
        let exact = ApiVideo {
            published_at: date,
            ..video(true)
        };
        assert_eq!(
            video_published(&exact).as_deref(),
            Some("November 14, 2023")
        );
        assert_eq!(video_published(&video(true)), None);
    }

    #[test_log::test]
    fn a_videos_quality_is_asked_of_the_source_it_plays_from() {
        let from_youtube = ApiVideo {
            api_source: youtube(),
            source: VideoSource::Api(youtube()),
            ..video(true)
        };
        assert_eq!(
            video_quality_url(&from_youtube),
            "/video-quality?videoId=v%201&source=Youtube&origin=Youtube"
        );

        // A downloaded video is a local file, from no source
        let downloaded = ApiVideo {
            source: VideoSource::Local,
            ..video(true)
        };
        assert_eq!(
            video_quality_url(&downloaded),
            "/video-quality?videoId=v%201&source=Library"
        );
    }

    #[test_log::test]
    fn a_video_plays_as_its_quality_once_known() {
        assert_eq!(
            html(&video_quality(Some("YouTube Opus 160k"))),
            "YouTube Opus 160k"
        );
        assert_eq!(html(&video_quality(Some(""))), "Video");
        assert_eq!(html(&video_quality(None)), "Video");
    }

    #[test_log::test]
    fn a_video_comes_from_its_source_or_the_one_it_was_added_from() {
        let from_youtube = ApiVideo {
            api_source: youtube(),
            source: VideoSource::Api(youtube()),
            ..video(true)
        };
        assert_eq!(
            video_origin(&from_youtube),
            Some((youtube(), Id::String("v 1".into())))
        );

        let added = ApiVideo {
            video_id: Id::Number(4),
            source: VideoSource::Api(youtube()),
            sources: moosicbox_music_models::ApiSources::default()
                .with_source(youtube(), Id::String("abc".into())),
            ..video(true)
        };
        assert_eq!(
            video_origin(&added),
            Some((youtube(), Id::String("abc".into())))
        );

        // Without its id there, or as a local file, it comes from nowhere
        let unknown = ApiVideo {
            sources: moosicbox_music_models::ApiSources::default(),
            ..added
        };
        assert_eq!(video_origin(&unknown), None);
        let downloaded = ApiVideo {
            source: VideoSource::Local,
            ..video(true)
        };
        assert_eq!(video_origin(&downloaded), None);
    }

    #[test_log::test]
    fn a_track_links_to_its_album_and_artist() {
        let item = ApiMediaItem::from(track());

        assert_eq!(
            item_page_url(&item).as_deref(),
            Some("/albums?albumId=2&source=Library&versionSource=LOCAL")
        );
        assert_eq!(
            subtitle_page_url(&item).as_deref(),
            Some("/artists?artistId=3&source=Library")
        );
        assert_eq!(
            playing_from(&item),
            Some(("Album", item_page_url(&item).unwrap()))
        );
        assert_eq!(details_line(&item), "Artist - Album");
    }

    #[test_log::test]
    fn a_video_opens_its_page_and_links_its_channel() {
        let item = ApiMediaItem::from(video(true));
        let page = "/videos?videoId=v%201&source=Library";
        let channel = "/channels?channelId=c1&source=Library";

        assert_eq!(item_page_url(&item).as_deref(), Some(page));
        assert_eq!(video_url(&video(true)), page);
        assert_eq!(subtitle_page_url(&item).as_deref(), Some(channel));
        assert_eq!(playing_from(&item), Some(("Channel", channel.to_string())));
        assert_eq!(details_line(&item), "Channel");
        assert_eq!(
            html(&details(&item)),
            "<a href=\"/channels?channelId=c1&amp;source=Library\">Channel</a>"
        );
        assert_eq!(html(&details(&track().into())), "Artist - Album");
        let markup = html(&artwork_link("http://host", &item, 40));
        assert!(
            markup.contains("href=\"/videos?videoId=v%201&amp;source=Library\""),
            "{markup}"
        );
    }

    #[test_log::test]
    fn a_video_without_a_channel_still_has_its_page() {
        let item = ApiMediaItem::from(video(false));

        assert_eq!(
            item_page_url(&item).as_deref(),
            Some("/videos?videoId=v%201&source=Library")
        );
        assert_eq!(subtitle_page_url(&item), None);
        assert_eq!(playing_from(&item), None);
        assert_eq!(details_line(&item), "");
        let markup = html(&artwork_link("http://host", &item, 40));
        assert!(
            markup.contains("http://host/files/videos/v%201/40x40?source=Library&amp;"),
            "{markup}"
        );
    }

    #[test_log::test]
    fn a_wide_thumbnail_keeps_its_proportions_at_each_density() {
        assert_eq!(wide_height(640), 360);
        assert_eq!(wide_height(0), 0);
        assert_eq!(wide_height(u16::MAX), 36_863);

        let markup = html(&wide_thumbnail_img("http://host", &video(true), 320));
        for size in ["320x180", "640x360", "426x239"] {
            assert!(
                markup.contains(&format!(
                    "http://host/files/videos/v%201/{size}?source=Library"
                )),
                "{size}: {markup}"
            );
        }
        assert!(!markup.contains("i.example"), "{markup}");

        let none = html(&wide_thumbnail_img(
            "http://host",
            &ApiVideo::default(),
            320,
        ));
        assert!(
            none.contains("album.svg") && !none.contains("/files/"),
            "{none}"
        );
    }

    #[test_log::test]
    fn a_videos_channel_shows_its_avatar_from_the_server_when_it_has_one() {
        let youtube = youtube();
        let with = ChannelRef::new("UC1", "C")
            .with_thumbnails(vec![Thumbnail::new("https://i.example/a.jpg")]);
        let avatar = html(&channel_ref_avatar_img("http://host", &with, &youtube, 48));
        assert!(
            avatar.contains("http://host/files/channels/UC1/48x48?source=Youtube&amp;"),
            "{avatar}"
        );
        assert!(!avatar.contains("i.example"), "{avatar}");

        let without = html(&channel_ref_avatar_img(
            "http://host",
            &ChannelRef::new("UC1", "C"),
            &youtube,
            48,
        ));
        assert!(
            without.contains("album.svg") && !without.contains("/files/"),
            "{without}"
        );

        // The library keeps the channel's avatar though its videos don't
        let library = html(&channel_ref_avatar_img(
            "http://host",
            &ChannelRef::new(1, "C"),
            &ApiSource::library(),
            48,
        ));
        assert!(
            library.contains("http://host/files/channels/1/48x48?source=Library&amp;"),
            "{library}"
        );
    }

    #[test_log::test]
    fn artwork_is_the_album_cover_or_the_thumbnail_from_the_server() {
        let track = html(&artwork_img("http://host", &track(), 50));
        assert!(
            track.contains("http://host/files/albums/2/50x50?source=Library&amp;"),
            "the album cover from the server: {track}"
        );

        let video = html(&artwork_img("http://host", &video(true), 50));
        assert!(
            video.contains("http://host/files/videos/v%201/50x50?source=Library&amp;"),
            "the thumbnail from the server: {video}"
        );
        assert!(
            !video.contains("i.example"),
            "never the source's own: {video}"
        );

        let none = html(&artwork_img("http://host", &ApiVideo::default(), 50));
        assert!(none.contains("album.svg"), "the placeholder: {none}");
    }

    #[test_log::test]
    fn artwork_urls_name_the_size_and_the_profile() {
        let youtube = youtube();
        let url = artwork_url(
            "http://host",
            &ArtworkRef::channel(Id::String("UC1".into()), youtube),
            88,
        );
        assert_eq!(
            url,
            format!(
                "http://host/files/channels/UC1/88x88?source=Youtube&{}",
                crate::server::files_query()
            )
        );
    }

    #[test_log::test]
    fn artwork_is_offered_at_one_and_two_times_its_size() {
        let markup = html(&artwork_img("http://host", &video(true), 80));
        for size in ["80x80", "160x160"] {
            assert!(
                markup.contains(&format!(
                    "http://host/files/videos/v%201/{size}?source=Library"
                )),
                "{size}: {markup}"
            );
        }
    }

    #[test_log::test]
    fn channels_and_playlists_show_their_artwork_from_the_server() {
        let channel = ApiChannel {
            channel_id: Id::String("UC1".into()),
            thumbnails: vec![Thumbnail::new("https://i.example/avatar.jpg")],
            api_source: youtube(),
            ..ApiChannel::default()
        };
        let avatar = html(&channel_avatar_img("http://host", &channel, 60));
        assert!(
            avatar.contains("http://host/files/channels/UC1/60x60?source=Youtube&amp;"),
            "{avatar}"
        );
        let bare = html(&channel_avatar_img(
            "http://host",
            &ApiChannel::default(),
            60,
        ));
        assert!(!bare.contains("/files/"), "{bare}");
        assert!(bare.contains("album.svg"), "{bare}");

        let playlist = ApiVideoPlaylist {
            playlist_id: Id::String("PL1".into()),
            thumbnails: vec![Thumbnail::new("https://i.example/pl.jpg")],
            api_source: youtube(),
            ..ApiVideoPlaylist::default()
        };
        let thumbnail = html(&video_playlist_thumbnail_img("http://host", &playlist, 60));
        assert!(
            thumbnail.contains("http://host/files/video-playlists/PL1/60x60?source=Youtube&amp;"),
            "{thumbnail}"
        );
        assert!(!thumbnail.contains("i.example"), "{thumbnail}");
    }

    #[test_log::test]
    fn items_are_named_by_their_kind_in_queries_and_ids() {
        assert_eq!(item_query(&track()), "source=Library&trackId=7");
        assert_eq!(item_query(&video(true)), "source=Library&videoId=v%201");
        assert_eq!(
            media_element_id("like", &video(true).media_ref()),
            "like-video-library-v-1"
        );
        assert_ne!(
            media_element_id("like", &track().media_ref()),
            media_element_id("like", &MediaRef::video(7, ApiSource::library())),
            "a video and a track with its id are different elements"
        );
    }

    #[test_log::test]
    fn items_queue_and_open_menus_by_their_kind() {
        assert!(matches!(
            queue_item(&track().into(), true),
            Action::QueueTracks { next: true, .. }
        ));
        assert!(matches!(
            queue_item(&video(true).into(), false),
            Action::QueueVideos { next: false, .. }
        ));
        assert!(matches!(
            show_item_menu(&track().into()),
            Action::ShowTrackMenu { .. }
        ));
        assert!(matches!(
            show_item_menu(&video(true).into()),
            Action::ShowVideoMenu { .. }
        ));
    }

    #[test_log::test]
    fn an_inline_link_is_its_text_in_the_line_linked_when_it_can_be() {
        let linked = html(&inline_link("Song", Some("/albums?albumId=1")));
        assert!(linked.starts_with("<a"), "{linked}");
        assert!(linked.contains("href=\"/albums?albumId=1\""), "{linked}");
        assert!(linked.contains(">Song<"), "{linked}");

        // No page to link to: the bare text, no block of its own
        assert_eq!(html(&inline_link("Song", None)), "Song");
    }
}
