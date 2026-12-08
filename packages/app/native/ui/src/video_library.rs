//! Adding videos, channels and video playlists from a video source to the
//! library, removing them again, and the library's videos (Library →
//! Videos), all of them or only the downloaded ones.
//!
//! A video source's items join the library by their id on the source (the
//! server's `/video-api` `POST` and `DELETE` endpoints). A button adds or
//! removes one and is answered with itself in its new state, replacing it
//! by its ID; a menu item that does the same updates any such button on the
//! page.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use moosicbox_video_models::api::ApiVideo;
use strum::{AsRefStr, EnumString};

use crate::{
    DARK_BACKGROUND, albums::encode_query_value, downloads::VideoDownloads, media, page,
    state::State, tab_link,
};

/// The URL of the route that adds an item to the library (`POST`) or
/// removes it (`DELETE`).
pub const VIDEO_LIBRARY_URL: &str = "/video-library";

/// What kind of video source item joins the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, AsRefStr, EnumString)]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum VideoLibraryKind {
    /// A video
    Video,
    /// A channel
    Channel,
    /// A video playlist
    VideoPlaylist,
}

impl VideoLibraryKind {
    /// The server's `/video-api` endpoint for the kind (`video`, `channel`,
    /// or `playlist`).
    #[must_use]
    pub const fn endpoint(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Channel => "channel",
            Self::VideoPlaylist => "playlist",
        }
    }

    /// The query parameter the kind's endpoint names its id with.
    #[must_use]
    pub const fn id_param(self) -> &'static str {
        match self {
            Self::Video => "videoId",
            Self::Channel => "channelId",
            Self::VideoPlaylist => "playlistId",
        }
    }
}

/// The URL that adds the `kind` item `id` from `source` to the library, or
/// removes it.
#[must_use]
pub fn video_library_url(kind: VideoLibraryKind, source: &ApiSource, id: &Id) -> String {
    format!(
        "{VIDEO_LIBRARY_URL}?kind={}&source={source}&id={}",
        kind.as_ref(),
        encode_query_value(&id.to_string()),
    )
}

/// The DOM element ID of the button that adds the `kind` item `id` from
/// `source` to the library, or removes it.
#[must_use]
pub fn video_library_button_id(kind: VideoLibraryKind, source: &ApiSource, id: &Id) -> String {
    format!("video-library-{}-{source}-{id}", kind.as_ref())
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Renders the button that adds the `kind` item `id` from `source` to the
/// library, or removes it when `in_library`.
#[must_use]
pub fn video_library_button(
    kind: VideoLibraryKind,
    source: &ApiSource,
    id: &Id,
    in_library: bool,
) -> Containers {
    let url = video_library_url(kind, source, id);
    let button_id = video_library_button_id(kind, source, id);

    container! {
        @if in_library {
            button
                id=(button_id)
                direction=row
                width=160
                height=40
                background=#fff
                color=#000
                border-radius=5
                justify-content=center
                align-items=center
                hx-delete=(url)
            {
                "Remove from Library"
            }
        } @else {
            button
                id=(button_id)
                direction=row
                width=160
                height=40
                background=#fff
                color=#000
                border-radius=5
                justify-content=center
                align-items=center
                hx-post=(url)
            {
                "Add to Library"
            }
        }
    }
}

/// The page of the videos the library keeps (Library → Videos); with
/// `?downloaded=true`, only the downloaded ones ([`DOWNLOADED_VIDEOS_URL`]).
pub const LIBRARY_VIDEOS_URL: &str = "/library-videos";

/// The page of the library's downloaded videos.
pub const DOWNLOADED_VIDEOS_URL: &str = "/library-videos?downloaded=true";

/// The route that renders a page of the rows of the library's videos (see
/// [`LibraryVideosFilter::page_url`]).
pub const LIBRARY_VIDEOS_PAGE_URL: &str = "/library-videos/page";

/// How many of the library's videos each page of its videos loads.
pub const LIBRARY_VIDEOS_PAGE_SIZE: u32 = 30;

/// DOM element ID of the list of the library's videos.
pub const LIBRARY_VIDEOS_ID: &str = "library-videos";

/// Which of the library's videos its page lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryVideosFilter {
    /// Every video it keeps.
    All,
    /// The downloaded ones, which play from their files.
    Downloaded,
}

impl LibraryVideosFilter {
    /// The filter a `downloaded` query value asks for.
    #[must_use]
    pub fn from_query(downloaded: Option<&str>) -> Self {
        if downloaded == Some("true") {
            Self::Downloaded
        } else {
            Self::All
        }
    }

    /// The URL of the route that renders the page of the videos it lists at
    /// `offset`, of at most `limit` videos.
    #[must_use]
    pub fn page_url(self, offset: u32, limit: u32) -> String {
        let downloaded = match self {
            Self::All => "",
            Self::Downloaded => "downloaded=true&",
        };
        format!("{LIBRARY_VIDEOS_PAGE_URL}?{downloaded}offset={offset}&limit={limit}")
    }
}

/// Renders the page of the library's videos (`videos`' first page, listed
/// as `filter` says): tabs for all of them and the downloaded ones, and a
/// row for each, showing where its download is (from `downloads`).
#[must_use]
pub fn library_videos_page_content(
    host: &str,
    videos: &Page<ApiVideo>,
    filter: LibraryVideosFilter,
    downloads: &VideoDownloads,
) -> Containers {
    container! {
        div padding-x=30 padding-y=15 background=(DARK_BACKGROUND) {
            h1 { "Videos" }
        }
        div padding-x=30 padding-y=5 {
            div direction=row gap=5 {
                (tab_link(LIBRARY_VIDEOS_URL, "All", filter == LibraryVideosFilter::All))
                (tab_link(DOWNLOADED_VIDEOS_URL, "Downloaded", filter == LibraryVideosFilter::Downloaded))
            }
            div
                id=(LIBRARY_VIDEOS_ID)
                background=#333
                gap=10
                padding=10
                border-radius=10
                border-top-left-radius=0
            {
                @if videos.is_empty() {
                    div color=#aaa padding-y=10 {
                        @match filter {
                            LibraryVideosFilter::All => {
                                "No videos yet. Add one to the library from its page or its menu."
                            }
                            LibraryVideosFilter::Downloaded => {
                                "No downloaded videos yet. Download one with the download button on its row or its page."
                            }
                        }
                    }
                } @else {
                    (library_video_rows(host, videos, filter, downloads))
                }
            }
        }
    }
}

/// Renders a page of the library's `videos` (listed as `filter` says): a
/// row each (see [`media::video_row`]), and while there are more, a last
/// row that loads the next page once revealed, replaced by its rows.
#[must_use]
pub fn library_video_rows(
    host: &str,
    videos: &Page<ApiVideo>,
    filter: LibraryVideosFilter,
    downloads: &VideoDownloads,
) -> Containers {
    let offset = videos.offset();
    let next = offset.saturating_add(u32::try_from(videos.len()).unwrap_or(u32::MAX));
    let more = videos.has_more() && !videos.is_empty() && next > offset;

    container! {
        @for video in videos.iter() {
            (media::video_row(host, video, downloads))
        }
        @if more {
            div
                hx-get=(filter.page_url(next, videos.limit().clamp(1, LIBRARY_VIDEOS_PAGE_SIZE)))
                hx-trigger="revealed"
                hx-swap="this"
                color=#888
                padding=10
            {
                "…"
            }
        }
    }
}

/// Renders the complete page of the library's videos within the
/// application layout (see [`library_videos_page_content`]).
#[must_use]
pub fn library_videos(
    state: &State,
    host: &str,
    videos: &Page<ApiVideo>,
    filter: LibraryVideosFilter,
    downloads: &VideoDownloads,
) -> Containers {
    page(
        state,
        &library_videos_page_content(host, videos, filter, downloads),
    )
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn html(containers: &Containers) -> String {
        containers.iter().map(ToString::to_string).collect()
    }

    fn youtube() -> ApiSource {
        ApiSource::register("Youtube", "YouTube")
    }

    #[test_log::test]
    fn kinds_name_their_endpoint_and_id() {
        assert_eq!(VideoLibraryKind::Video.endpoint(), "video");
        assert_eq!(VideoLibraryKind::Channel.endpoint(), "channel");
        assert_eq!(VideoLibraryKind::VideoPlaylist.endpoint(), "playlist");
        assert_eq!(VideoLibraryKind::Video.id_param(), "videoId");
        assert_eq!(VideoLibraryKind::Channel.id_param(), "channelId");
        assert_eq!(VideoLibraryKind::VideoPlaylist.id_param(), "playlistId");
        assert_eq!(
            "VIDEO_PLAYLIST".parse::<VideoLibraryKind>(),
            Ok(VideoLibraryKind::VideoPlaylist)
        );
        assert!("SONG".parse::<VideoLibraryKind>().is_err());
    }

    #[test_log::test]
    fn the_url_names_the_kind_source_and_id() {
        assert_eq!(
            video_library_url(
                VideoLibraryKind::Channel,
                &youtube(),
                &Id::String("UC 1".into())
            ),
            "/video-library?kind=CHANNEL&source=Youtube&id=UC%201"
        );
        assert_eq!(
            video_library_button_id(
                VideoLibraryKind::VideoPlaylist,
                &youtube(),
                &Id::String("PL_a-1".into())
            ),
            "video-library-video-playlist-youtube-pl-a-1"
        );
    }

    #[test_log::test]
    fn the_button_adds_or_removes_in_place() {
        let id = Id::String("abc".into());
        let add = html(&video_library_button(
            VideoLibraryKind::Video,
            &youtube(),
            &id,
            false,
        ));
        assert!(add.contains("Add to Library"), "{add}");
        assert!(
            add.contains("hx-post=\"/video-library?kind=VIDEO&amp;source=Youtube&amp;id=abc\""),
            "{add}"
        );
        assert!(
            add.contains("id=\"video-library-video-youtube-abc\""),
            "{add}"
        );

        let remove = html(&video_library_button(
            VideoLibraryKind::Video,
            &youtube(),
            &id,
            true,
        ));
        assert!(remove.contains("Remove from Library"), "{remove}");
        assert!(remove.contains("hx-delete="), "{remove}");
        assert!(
            remove.contains("id=\"video-library-video-youtube-abc\""),
            "{remove}"
        );
    }
}
