//! Adding videos, channels and video playlists from a video source to the
//! library, and removing them again.
//!
//! A video source's items join the library by their id on the source (the
//! server's `/video-api` `POST` and `DELETE` endpoints). A button adds or
//! removes one and is answered with itself in its new state, replacing it
//! by its ID; a menu item that does the same updates any such button on the
//! page.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_music_models::{ApiSource, id::Id};
use strum::{AsRefStr, EnumString};

use crate::albums::encode_query_value;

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
                height=40
                padding-x=15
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
                height=40
                padding-x=15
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
