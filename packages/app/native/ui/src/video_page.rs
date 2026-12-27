//! A video's page.
//!
//! It's laid out like an album's ([`crate::albums::album_layout`]): the
//! video's thumbnail (which plays it) beside its title, its numbers and its
//! channel, a row of what can be done with it (play, queue, download, add
//! to a playlist or the library, like), then its description, its chapters
//! as a track list, and the videos related to it.
//!
//! A description's links open in the browser, and the moments it names
//! (`1:23`) play the video from there, as its chapters do.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    template::{Containers, container},
    transformer::models::LayoutOverflow,
};
use moosicbox_media_models::ApiMediaItem;
use moosicbox_video_models::{
    ChannelRef,
    api::{ApiVideo, ApiVideoPage},
    clock_seconds,
};

use crate::{
    Action, ActionVideos, OnClick, action_button,
    albums::{album_layout, media_table_with_columns},
    channels::subscribers,
    downloads::{VideoDownloads, video_download_button, video_download_target},
    formatting::{TimeFormat as _, counted},
    media,
    playlists::like_button,
    public_img,
    settings::setting_switch,
    state::State,
    video_library::{VideoLibraryKind, video_library_button},
};

/// Width of the video's thumbnail at the top of its page.
pub const VIDEO_THUMBNAIL_WIDTH: u16 = 360;

/// Width of a related video's thumbnail.
pub const RELATED_THUMBNAIL_WIDTH: u16 = media::VIDEO_ROW_THUMBNAIL_WIDTH;

/// Edge length of the avatar of the video's channel.
const CHANNEL_AVATAR_SIZE: u16 = 48;

/// How many lines of a long description show until it's expanded.
pub const DESCRIPTION_PREVIEW_LINES: usize = 3;

/// DOM element ID of a long description's first lines, shown until it's
/// expanded.
pub const DESCRIPTION_PREVIEW_ID: &str = "video-description-preview";

/// DOM element ID of the whole description, shown once it's expanded (a
/// short one is always shown whole).
pub const DESCRIPTION_ID: &str = "video-description";

/// DOM element ID of the video's chapters.
pub const CHAPTERS_ID: &str = "video-chapters";

/// DOM element ID of the videos related to it.
pub const RELATED_ID: &str = "video-related";

/// The route that turns playing related videos when the queue ends on or
/// off (`?on=true|false`), answering with its switch
/// ([`autoplay_related_switch`]).
pub const AUTOPLAY_RELATED_URL: &str = "/settings/autoplay-related";

/// DOM element ID of the switch that turns playing related videos when the
/// queue ends on or off.
pub const AUTOPLAY_RELATED_ID: &str = "autoplay-related";

/// Renders a video's page content.
///
/// That's its thumbnail, title, numbers and channel, the buttons that act
/// on it, its description, its chapters and the videos related to it.
/// `liked` is whether it's liked, `autoplay_related` whether related videos
/// play when the queue ends, and `downloads` where its and the related
/// videos' downloads are.
#[must_use]
pub fn video_page_content(
    host: &str,
    page: &ApiVideoPage,
    liked: bool,
    autoplay_related: bool,
    downloads: &VideoDownloads,
) -> Containers {
    let video = &page.video;
    let width = VIDEO_THUMBNAIL_WIDTH;
    let height = media::wide_height(width);
    let details = container! {
        h1 { (video.title) }
        @if let Some(numbers) = numbers(video) {
            div color=#aaa padding-y=5 { (numbers) }
        }
        @if let Some(channel) = &video.channel {
            (channel_card(host, video, channel, page.channel_subscriber_count))
        }
    };

    album_layout(
        &crate::back_link("/", "Home"),
        &container! {
            button .also-shows width=(width) height=(height) fx-click=(Action::PlayVideos { videos: video.into() }) {
                (media::wide_thumbnail_img(host, video, width))
            }
        },
        &details,
        &actions(video, liked, downloads),
        &container! {
            (description(video))
            (chapters(video))
            (related(host, &page.related, autoplay_related, downloads))
        },
    )
}

/// Renders the buttons that act on `video`: play or queue it, download it
/// from where it comes from (showing where its download is, from
/// `downloads`), add it to a playlist or (a source's) to the library, and
/// like it (`liked` is whether it's liked). There are more than an album's,
/// so they wrap onto more rows.
fn actions(video: &ApiVideo, liked: bool, downloads: &VideoDownloads) -> Containers {
    let item = ApiMediaItem::Video(video.clone());
    let play = Action::PlayVideos {
        videos: video.into(),
    };
    let add_to_playlist = format!("/playlists/add?{}", media::item_query(video));

    container! {
        div flex=1 direction=row gap=8 overflow-x=(LayoutOverflow::Wrap { grid: false }) {
            (action_button("Play", public_img!("play-button.svg"), play))
            (action_button("Play next", public_img!("next-button.svg"), media::queue_item(&item, true)))
            (action_button("Add to queue", public_img!("plus.svg"), media::queue_item(&item, false)))
            @if let Some(key) = video_download_target(video) {
                (video_download_button(&key, downloads.state(video)))
            }
            (action_button("Add to playlist", public_img!("playlist.svg"), OnClick::Get(add_to_playlist)))
            @if !video.api_source.is_library() {
                (video_library_button(VideoLibraryKind::Video, &video.api_source, &video.video_id, false))
            }
            div direction=row align-items=center height=40 padding-x=10 {
                (like_button(video, liked))
            }
        }
    }
}

/// Renders a complete video page within the application layout.
#[must_use]
pub fn video_page(
    state: &State,
    host: &str,
    page: &ApiVideoPage,
    liked: bool,
    autoplay_related: bool,
    downloads: &VideoDownloads,
) -> Containers {
    crate::page(
        state,
        &video_page_content(host, page, liked, autoplay_related, downloads),
    )
}

/// What's known of `video` in a line, like "Live · 1,234 views · 3 weeks
/// ago · 12:34 · 56 likes", or `None` when nothing is.
#[must_use]
pub fn numbers(video: &ApiVideo) -> Option<String> {
    let flags = [
        (video.is_live, "Live"),
        (video.is_upcoming, "Upcoming"),
        (video.members_only, "Members only"),
        (video.is_short, "Short"),
    ];
    let numbers = flags
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, flag)| flag.to_string())
        .chain(
            video
                .view_count
                .map(|views| counted(views, "view", "views")),
        )
        .chain(media::video_published(video))
        .chain((video.duration > 0.0).then(|| video.duration.into_formatted()))
        .chain(
            video
                .like_count
                .map(|likes| counted(likes, "like", "likes")),
        )
        .collect::<Vec<_>>();
    (!numbers.is_empty()).then(|| numbers.join(" · "))
}

/// Renders the card of `video`'s `channel`: its avatar, its name and how
/// many `subscribers` it has, linking to its page.
fn channel_card(
    host: &str,
    video: &ApiVideo,
    channel: &ChannelRef,
    subscriber_count: Option<u64>,
) -> Containers {
    let url = media::channel_page_url(&channel.id, &video.api_source);
    let size = CHANNEL_AVATAR_SIZE;

    container! {
        anchor href=(url) direction=row gap=10 align-items=center padding-y=10 {
            div width=(size) height=(size) border-radius=(size) overflow-x=hidden overflow-y=hidden {
                (media::channel_ref_avatar_img(host, channel, &video.api_source, size))
            }
            div gap=3 {
                div { (channel.name) }
                @if let Some(count) = subscriber_count {
                    div color=#aaa font-size=12 { (subscribers(count)) }
                }
            }
        }
    }
}

/// The action that plays `video` from `start` seconds in. It names the
/// video by its id: it's the one playing (it seeks), or the server just
/// answered for it, so looking it up is cheap, and many of these on a page
/// stay small.
fn play_from(video: &ApiVideo, start: f64) -> Action {
    Action::PlayVideoFrom {
        videos: ActionVideos::ids(vec![video.video_id.clone()], video.api_source.clone()),
        start,
    }
}

/// A piece of a line of a description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptionPart<'a> {
    /// Plain text.
    Text(&'a str),
    /// A web link (`https://...`), opened in the browser.
    Link(&'a str),
    /// A moment of the video (`1:23`), which plays it from there.
    Moment {
        /// How the description writes it.
        text: &'a str,
        /// Where it is, in seconds from the video's start.
        seconds: u32,
    },
}

/// The characters that can open a word without being part of what it is,
/// like the bracket of "(1:23)".
const OPENING_PUNCTUATION: &[char] = &['(', '[', '<', '"', '\'', '“', '‘'];

/// The characters that can end a word without being part of what it is,
/// like the comma after a link that ends a clause.
const CLOSING_PUNCTUATION: &[char] = &[
    '.', ',', ';', ':', '!', '?', ')', ']', '>', '"', '\'', '”', '’',
];

/// `url` without the punctuation after it, keeping a closing bracket that
/// closes one opened in it (like Wikipedia's `.../Blender_(software)`).
fn trim_url(url: &str) -> &str {
    let mut url = url;
    while let Some(last) = url.chars().last() {
        let closes_its_own = match last {
            ')' => url.matches('(').count() >= url.matches(')').count(),
            ']' => url.matches('[').count() >= url.matches(']').count(),
            _ => false,
        };
        if closes_its_own || !CLOSING_PUNCTUATION.contains(&last) {
            break;
        }
        url = &url[..url.len() - last.len_utf8()];
    }
    url
}

/// What a word of a description (without the punctuation that opens it)
/// starts with: a link, a moment of a video `duration` seconds long, or
/// nothing but text.
fn special_part(word: &str, duration: f64) -> Option<DescriptionPart<'_>> {
    if word.starts_with("https://") || word.starts_with("http://") {
        let url = trim_url(word);
        return (url.len() > "https://".len()).then_some(DescriptionPart::Link(url));
    }
    let text = word.trim_end_matches(CLOSING_PUNCTUATION);
    let seconds = u32::try_from(clock_seconds(text)?).ok()?;
    // A time past the end isn't a moment of the video
    let within = duration <= 0.0 || f64::from(seconds) <= duration;
    within.then_some(DescriptionPart::Moment { text, seconds })
}

/// The pieces of a line of the description of a video `duration` seconds
/// long (or of unknown length when 0): its links, the moments it names,
/// and the text around them.
#[must_use]
pub fn description_parts(line: &str, duration: f64) -> Vec<DescriptionPart<'_>> {
    let mut parts = vec![];
    let mut text_from = 0;
    let mut offset = 0;

    for piece in line.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end_matches(char::is_whitespace);
        let opening = word.len() - word.trim_start_matches(OPENING_PUNCTUATION).len();
        let start = offset + opening;
        offset += piece.len();
        let Some(part) = special_part(&word[opening..], duration) else {
            continue;
        };
        let len = match part {
            DescriptionPart::Link(text)
            | DescriptionPart::Text(text)
            | DescriptionPart::Moment { text, .. } => text.len(),
        };
        if text_from < start {
            parts.push(DescriptionPart::Text(&line[text_from..start]));
        }
        parts.push(part);
        text_from = start + len;
    }
    if text_from < line.len() {
        parts.push(DescriptionPart::Text(&line[text_from..]));
    }
    parts
}

/// Renders a line of `video`'s description, its links and moments
/// clickable. An empty line keeps its height.
fn description_line(video: &ApiVideo, line: &str) -> Containers {
    if line.trim().is_empty() {
        return container! { div height=10 {} };
    }

    container! {
        div {
            @for part in description_parts(line, video.duration) {
                @match part {
                    DescriptionPart::Text(text) => {
                        span { (text) }
                    }
                    DescriptionPart::Link(url) => {
                        anchor href=(url) target="_blank" color=#8af { (url) }
                    }
                    DescriptionPart::Moment { text, seconds } => {
                        span color=#8af cursor=pointer fx-click=(play_from(video, f64::from(seconds))) {
                            (text)
                        }
                    }
                }
            }
        }
    }
}

/// Renders a button that shows the element `show` in place of `hide`.
fn swap_button(label: &str, show: &str, hide: &str) -> Containers {
    container! {
        button
            color=#aaa
            padding-y=5
            fx-click=fx {
                element_by_id(show).display();
                element_by_id(hide).no_display()
            }
        {
            (label)
        }
    }
}

/// Renders `video`'s description, if it has one. A long one shows its
/// first [`DESCRIPTION_PREVIEW_LINES`] lines until it's expanded.
fn description(video: &ApiVideo) -> Containers {
    let Some(text) = video
        .description
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    else {
        return container! {};
    };
    let lines = text.trim().lines().collect::<Vec<_>>();
    let long = lines.len() > DESCRIPTION_PREVIEW_LINES;

    container! {
        div gap=3 background=#1a1a1a border-radius=10 padding=15 {
            @if long {
                div id=(DESCRIPTION_PREVIEW_ID) gap=3 {
                    @for line in &lines[..DESCRIPTION_PREVIEW_LINES] {
                        (description_line(video, line))
                    }
                    (swap_button("Show more", DESCRIPTION_ID, DESCRIPTION_PREVIEW_ID))
                }
            }
            div id=(DESCRIPTION_ID) gap=3 hidden=(long) {
                @for line in &lines {
                    (description_line(video, line))
                }
                @if long {
                    (swap_button("Show less", DESCRIPTION_PREVIEW_ID, DESCRIPTION_ID))
                }
            }
        }
    }
}

/// Renders `video`'s chapters as a track list: each one's number, title,
/// where it starts and how long it is. Clicking one plays the video from
/// it.
fn chapters(video: &ApiVideo) -> Containers {
    if video.chapters.is_empty() {
        return container! {};
    }
    let ends = video
        .chapters
        .iter()
        .skip(1)
        .map(|chapter| chapter.start)
        .chain(std::iter::once(video.duration));
    let rows = container! {
        @for ((number, chapter), end) in (1_u32..).zip(&video.chapters).zip(ends) {
            tr
                border-radius=5
                cursor=pointer
                fx-click=(play_from(video, chapter.start))
                fx-hover=fx { set_background_self("#444") }
            {
                td padding-x=10 min-height=40 color=#aaa { (number) }
                td padding-x=10 min-height=40 { (chapter.title) }
                td padding-x=10 min-height=40 color=#aaa { (chapter.start.into_formatted()) }
                td padding-x=10 min-height=40 {
                    // Nothing past the video's end, or when its length isn't known
                    @if end > chapter.start {
                        ((end - chapter.start).into_formatted())
                    }
                }
            }
        }
    };

    container! {
        div id=(CHAPTERS_ID) padding-y=20 {
            h2 { "Chapters" }
            (media_table_with_columns(&["#", "Chapter", "Starts", "Length"], &rows))
        }
    }
}

/// Renders the switch that turns playing related videos when the queue
/// ends on (`on`) or off.
#[must_use]
pub fn autoplay_related_switch(on: bool) -> Containers {
    container! {
        div id=(AUTOPLAY_RELATED_ID) {
            (setting_switch(
                "Autoplay related videos when the queue ends",
                AUTOPLAY_RELATED_URL,
                "on",
                on,
            ))
        }
    }
}

/// Renders the videos related to a video, with the switch that plays them
/// when the queue ends (`autoplay_related`). Nothing when there are none.
fn related(
    host: &str,
    videos: &[ApiVideo],
    autoplay_related: bool,
    downloads: &VideoDownloads,
) -> Containers {
    if videos.is_empty() {
        return container! {};
    }

    container! {
        div id=(RELATED_ID) gap=10 padding-y=20 {
            div direction=row align-items=center justify-content=space-between gap=15 {
                h2 { "Related" }
                (autoplay_related_switch(autoplay_related))
            }
            @for video in videos {
                (media::video_row(host, video, downloads))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::{ApiSource, id::Id};
    use moosicbox_video_models::{Chapter, Thumbnail};
    use pretty_assertions::assert_eq;

    use super::*;

    const HOST: &str = "http://server";

    fn html(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn youtube() -> ApiSource {
        ApiSource::register("Youtube", "YouTube")
    }

    fn video(id: &str) -> ApiVideo {
        ApiVideo {
            video_id: Id::String(id.into()),
            title: format!("Video {id}"),
            duration: 600.0,
            channel: Some(
                ChannelRef::new("UC1", "The Channel")
                    .with_thumbnails(vec![Thumbnail::new("https://i.example/avatar.jpg")]),
            ),
            thumbnails: vec![Thumbnail::new(format!("https://i.example/{id}.jpg"))],
            view_count: Some(12_345),
            like_count: Some(678),
            published_text: Some("3 weeks ago".into()),
            api_source: youtube(),
            source: moosicbox_video_models::VideoSource::Api(youtube()),
            ..ApiVideo::default()
        }
    }

    fn page() -> ApiVideoPage {
        ApiVideoPage {
            video: ApiVideo {
                description: Some(
                    "Watch more at https://example.com/more.\nThe good part is at 2:05\n\n\
                     0:00 Intro\n1:00 Middle\n5:00 End"
                        .into(),
                ),
                chapters: vec![
                    Chapter::new("Intro", 0.0),
                    Chapter::new("Middle", 60.0),
                    Chapter::new("End", 300.0),
                ],
                ..video("main")
            },
            channel_subscriber_count: Some(2_500),
            related: vec![video("r1"), video("r2")],
        }
    }

    #[test_log::test]
    fn the_page_shows_the_video_its_numbers_and_its_channel() {
        let html = html(&video_page_content(
            HOST,
            &page(),
            false,
            false,
            &VideoDownloads::default(),
        ));

        assert!(html.contains("Video main"), "{html}");
        assert!(
            html.contains("12,345 views · 3 weeks ago · 10:00 · 678 likes"),
            "{html}"
        );
        // The thumbnail is wide and from the server, and plays the video
        assert!(
            html.contains("http://server/files/videos/main/360x202?source=Youtube"),
            "{html}"
        );
        assert!(
            !html.contains("i.example"),
            "never the source's images: {html}"
        );
        assert!(html.contains("PlayVideos"), "{html}");
        // The channel card: its avatar from the server, its subscribers, its page
        assert!(
            html.contains("http://server/files/channels/UC1/48x48?source=Youtube"),
            "{html}"
        );
        assert!(html.contains("2,500 subscribers"), "{html}");
        assert!(
            html.contains("href=\"/channels?channelId=UC1&amp;source=Youtube\""),
            "{html}"
        );
    }

    /// Its Download button shows where its download is, as do its related
    /// videos' rows.
    #[test_log::test]
    fn the_page_shows_where_its_download_is() {
        let downloads = [
            (
                crate::downloads::video_download_key(&youtube(), &Id::String("main".into())),
                crate::downloads::VideoDownloadState::Downloaded,
            ),
            (
                crate::downloads::video_download_key(&youtube(), &Id::String("r1".into())),
                crate::downloads::VideoDownloadState::Queued,
            ),
        ]
        .into_iter()
        .collect::<VideoDownloads>();
        let html = html(&video_page_content(HOST, &page(), false, false, &downloads));

        assert!(html.contains(">Downloaded<"), "{html}");
        assert!(
            html.contains("id=\"download-button-video-youtube-main\""),
            "{html}"
        );
        assert!(
            !html.contains(&crate::downloads::rendered_download_action(
                "source=Youtube&videoId=main"
            )),
            "{html}"
        );
        // The related videos: one queued, the other downloads from its row
        assert!(html.contains("id=\"download-video-youtube-r1\""), "{html}");
        assert!(html.contains(">Queued<"), "{html}");
        assert!(
            html.contains(&crate::downloads::rendered_download_action(
                "source=Youtube&videoId=r2"
            )),
            "{html}"
        );
    }

    #[test_log::test]
    fn the_page_acts_on_the_video() {
        let html = html(&video_page_content(
            HOST,
            &page(),
            false,
            false,
            &VideoDownloads::default(),
        ));

        for label in [
            "Play",
            "Play next",
            "Add to queue",
            "Download",
            "Add to playlist",
            "Add to Library",
        ] {
            assert!(html.contains(&format!(">{label}<")), "{label}: {html}");
        }
        assert!(html.contains("QueueVideos"), "{html}");
        assert!(
            html.contains(&crate::downloads::rendered_download_action(
                "source=Youtube&videoId=main"
            )),
            "{html}"
        );
        assert!(
            html.contains("hx-get=\"/playlists/add?source=Youtube&amp;videoId=main\""),
            "{html}"
        );
        assert!(html.contains("heart-white.svg"), "not liked yet: {html}");
        assert!(
            self::html(&video_page_content(
                HOST,
                &page(),
                true,
                false,
                &VideoDownloads::default()
            ))
            .contains("heart-filled-white.svg")
        );
    }

    #[test_log::test]
    fn a_library_video_is_neither_added_nor_downloaded_again() {
        let mut page = page();
        page.video.api_source = ApiSource::library();
        page.video.source = moosicbox_video_models::VideoSource::Local;
        let html = html(&video_page_content(
            HOST,
            &page,
            false,
            false,
            &VideoDownloads::default(),
        ));

        assert!(!html.contains(">Download<"), "{html}");
        assert!(!html.contains(">Add to Library<"), "{html}");
        assert!(html.contains(">Play<"), "{html}");
    }

    #[test_log::test]
    fn descriptions_link_their_urls_and_moments() {
        assert_eq!(
            description_parts("Watch more at https://example.com/more.", 600.0),
            vec![
                DescriptionPart::Text("Watch more at "),
                DescriptionPart::Link("https://example.com/more"),
                DescriptionPart::Text("."),
            ]
        );
        assert_eq!(
            description_parts("(1:23) and [01:02:03], or 9:99", 4000.0),
            vec![
                DescriptionPart::Text("("),
                DescriptionPart::Moment {
                    text: "1:23",
                    seconds: 83
                },
                DescriptionPart::Text(") and ["),
                DescriptionPart::Moment {
                    text: "01:02:03",
                    seconds: 3723
                },
                DescriptionPart::Text("], or 9:99"),
            ]
        );
        // A bracket the link opened is part of it
        assert_eq!(
            description_parts("see https://en.wikipedia.org/wiki/Blender_(software))", 0.0),
            vec![
                DescriptionPart::Text("see "),
                DescriptionPart::Link("https://en.wikipedia.org/wiki/Blender_(software)"),
                DescriptionPart::Text(")"),
            ]
        );
        // Past the end of the video it's just a time
        assert_eq!(
            description_parts("at 12:30", 600.0),
            vec![DescriptionPart::Text("at 12:30")]
        );
        assert_eq!(
            description_parts("https:// alone, and plain text", 600.0),
            vec![DescriptionPart::Text("https:// alone, and plain text")]
        );
        assert_eq!(description_parts("", 600.0), vec![]);
    }

    #[test_log::test]
    fn the_description_opens_links_and_plays_from_its_moments() {
        let html = html(&video_page_content(
            HOST,
            &page(),
            false,
            false,
            &VideoDownloads::default(),
        ));

        assert!(
            html.contains("href=\"https://example.com/more\"") && html.contains("_blank"),
            "{html}"
        );
        assert!(html.contains("PlayVideoFrom"), "{html}");
        assert!(html.contains("\\&quot;start\\&quot;:125.0"), "2:05: {html}");
        // Long: its first lines until it's expanded
        assert!(html.contains(DESCRIPTION_PREVIEW_ID), "{html}");
        assert!(
            html.contains("Show more") && html.contains("Show less"),
            "{html}"
        );
    }

    #[test_log::test]
    fn a_short_description_shows_whole() {
        let mut page = page();
        page.video.description = Some("Just this.".into());
        let html = html(&video_page_content(
            HOST,
            &page,
            false,
            false,
            &VideoDownloads::default(),
        ));

        assert!(html.contains("Just this."), "{html}");
        assert!(!html.contains(DESCRIPTION_PREVIEW_ID), "{html}");
        assert!(!html.contains("Show more"), "{html}");

        page.video.description = None;
        let html = self::html(&video_page_content(
            HOST,
            &page,
            false,
            false,
            &VideoDownloads::default(),
        ));
        assert!(!html.contains(DESCRIPTION_ID), "{html}");
    }

    #[test_log::test]
    fn chapters_are_a_track_list_that_plays_from_each() {
        let html = html(&video_page_content(
            HOST,
            &page(),
            false,
            false,
            &VideoDownloads::default(),
        ));

        assert!(html.contains(CHAPTERS_ID), "{html}");
        for (title, start, length) in [
            ("Intro", "0:00", "1:00"),
            ("Middle", "1:00", "4:00"),
            ("End", "5:00", "5:00"),
        ] {
            assert!(html.contains(&format!(">{title}<")), "{title}: {html}");
            assert!(html.contains(&format!(">{start}<")), "{start}: {html}");
            assert!(html.contains(&format!(">{length}<")), "{length}: {html}");
        }
        for start in ["0.0", "60.0", "300.0"] {
            assert!(
                html.contains(&format!("\\&quot;start\\&quot;:{start}")),
                "plays from {start}: {html}"
            );
        }

        let mut page = page();
        page.video.chapters.clear();
        let html = self::html(&video_page_content(
            HOST,
            &page,
            false,
            false,
            &VideoDownloads::default(),
        ));
        assert!(!html.contains(CHAPTERS_ID), "{html}");
    }

    #[test_log::test]
    fn related_videos_open_their_pages_and_play_with_the_switch_for_autoplay() {
        let html = html(&video_page_content(
            HOST,
            &page(),
            false,
            false,
            &VideoDownloads::default(),
        ));

        assert!(html.contains(RELATED_ID), "{html}");
        for id in ["r1", "r2"] {
            assert!(
                html.contains(&format!("href=\"/videos?videoId={id}&amp;source=Youtube\"")),
                "{id}: {html}"
            );
            assert!(
                html.contains(&format!(
                    "http://server/files/videos/{id}/160x90?source=Youtube"
                )),
                "{id}: {html}"
            );
        }
        assert!(html.contains(AUTOPLAY_RELATED_ID), "{html}");
        assert!(
            html.contains("hx-post=\"/settings/autoplay-related?on=true\""),
            "off, so it turns it on: {html}"
        );
        let on = self::html(&video_page_content(
            HOST,
            &page(),
            false,
            true,
            &VideoDownloads::default(),
        ));
        assert!(
            on.contains("hx-post=\"/settings/autoplay-related?on=false\""),
            "{on}"
        );

        let mut page = page();
        page.related.clear();
        let html = self::html(&video_page_content(
            HOST,
            &page,
            false,
            false,
            &VideoDownloads::default(),
        ));
        assert!(!html.contains(RELATED_ID), "{html}");
    }

    #[test_log::test]
    fn a_videos_numbers_name_its_flags_and_skip_what_isnt_known() {
        let live = ApiVideo {
            is_live: true,
            members_only: true,
            view_count: Some(1),
            ..ApiVideo::default()
        };
        assert_eq!(
            numbers(&live).as_deref(),
            Some("Live · Members only · 1 view")
        );
        assert_eq!(numbers(&ApiVideo::default()), None);
    }
}
