//! Global search UI components.
//!
//! This module provides UI templates for searching across artists, albums,
//! tracks, videos, channels, and video playlists from every source. Music
//! results come first, in the order the source ranks them, then a section
//! each for videos, channels, and video playlists.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    actions::Key,
    template::{Containers, container},
    transformer::models::Visibility,
};
use moosicbox_media_models::ApiMediaItem;
use moosicbox_music_api_models::search::api::{
    ApiGlobalAlbumSearchResult, ApiGlobalArtistSearchResult, ApiGlobalSearchResult,
    ApiGlobalTrackSearchResult,
};
use moosicbox_music_models::ApiSource;
use moosicbox_video_models::api::{ApiChannel, ApiVideo, ApiVideoPlaylist};

use crate::{
    Action, BACKGROUND,
    albums::album_cover_url,
    artists::artist_cover_url,
    downloads::{ROW_DOWNLOAD_ICON_SIZE, VideoDownloads, video_download_icon_for},
    formatting::classify_name,
    media, menus, public_img,
    state::State,
};

/// Renders the global search interface.
///
/// Displays a search modal with input field, results tabs for different API sources,
/// and a floating search button when closed.
#[allow(clippy::too_many_lines)]
#[must_use]
pub fn search(_state: &State, api_sources: &[ApiSource], searched: bool, open: bool) -> Containers {
    container! {
        div
            #search
            visibility=(if open { Visibility::Visible } else { Visibility::Hidden })
            padding=20
            gap=10
            position=fixed
            top=0
            left=0
            right=0
            bottom=0
            background=#000000e6
        {
            section
                align-items=start
                width=100%
                height=100%
            {
                div
                    align-items=end
                    gap=10
                    width=100%
                    height=100%
                {
                    form
                        hx-post="/search"
                        width=100%
                        direction=row
                        align-items=center
                        gap=5
                        padding=10
                    {
                        div flex-grow=1 {
                            input
                                #search-input
                                type=text
                                flex-grow=1
                                name="query"
                                placeholder="Search..."
                                hx-post="/search"
                                hx-trigger="input delay:300ms"
                                fx-global-key-down=fx {
                                    if get_event_value() == Key::Escape {
                                        let search = element_by_id("search");
                                        if search.visibility() == visible() {
                                            search.hide();
                                            element_by_id("search-button").show();
                                        }
                                    }
                                };
                        }
                        button
                            type=submit
                            border-radius=5
                            background=#26292b
                            border="1, #3a3d40"
                            padding-x=10
                            padding-y=5
                        {
                            "Search"
                        }
                        button
                            #close-search-button
                            border-radius=100
                            background=#fff
                            border="2, #222"
                            padding=10
                            fx-click=fx {
                                element_by_id("search").hide();
                                element_by_id("search-button").show();
                            }
                        {
                            image
                                width=20
                                height=20
                                src=(public_img!("cross.svg"));
                        }
                    }

                    (search_results(api_sources, None, searched))
                }
            }
        }
        button
            #search-button
            visibility=(if open { Visibility::Hidden } else { Visibility::Visible })
            border-radius=100
            background=#fff
            border="2, #222"
            padding=10
            margin-x=20
            margin-y=10
            position=fixed
            top=0
            right=0
            fx-click=fx {
                hide_self();
                element_by_id("search").show();
                let input = element_by_id("search-input");
                input.focus();
                input.select();
            }
            fx-global-shortcut=fx {
                if get_event_value() == Key::Slash {
                    hide_self();
                    element_by_id("search").show();
                    let input = element_by_id("search-input");
                    input.focus();
                    input.select();
                }
            }
        {
            image
                width=20
                height=20
                src=(public_img!("magnifying-glass.svg"));
        }
    }
}

/// Renders the search results container with source tabs.
///
/// Displays tabbed results organized by API source, with the first source
/// or specified source selected by default.
#[must_use]
pub fn search_results(
    api_sources: &[ApiSource],
    selected: Option<&ApiSource>,
    _searched: bool,
) -> Containers {
    let selected = selected.or_else(|| api_sources.first());

    container! {
        div #search-results width=100% flex-grow=1 gap=10 overflow-y=auto {
            div {
                div direction=row gap=10 {
                    @for source in api_sources {
                        @let id = results_content_container_id(source);

                        div
                            id=(results_tab_id(source))
                            border-top-left-radius=5
                            border-top-right-radius=5
                            padding=10
                            background=(BACKGROUND)
                            fx-click=fx {
                                no_display_class("search-results-container");
                                display_by_id(id);
                            }
                        {
                            (source.to_string_display())
                        }
                    }
                }
                div background=(BACKGROUND) {
                    @for source in api_sources {
                        @let id = results_content_container_id(source);
                        @let selected = selected.is_some_and(|x| x == source);

                        div id=(id) .search-results-container hidden=(!selected) {
                            div id=(results_content_id(source)) padding=10 color=#888 {
                                "Search for music and videos"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Generates the DOM element ID for the tab that shows a source's search
/// results.
#[must_use]
pub fn results_tab_id(api_source: &ApiSource) -> String {
    format!("search-tab-{}", classify_name(api_source))
}

/// Generates the DOM element ID for a search results container.
///
/// Creates a unique ID for the container holding search results from a specific API source.
#[must_use]
pub fn results_content_container_id(api_source: &ApiSource) -> String {
    format!("search-results-container-{}", classify_name(api_source))
}

/// Generates the DOM element ID for search results content.
///
/// Creates a unique ID for the search results list from a specific API source.
#[must_use]
pub fn results_content_id(api_source: &ApiSource) -> String {
    format!("search-results-{}", classify_name(api_source))
}

/// Renders search results for a specific API source.
///
/// Displays the artists, albums, and tracks matching the search query, then
/// a section each for the videos, channels, and video playlists, with
/// clickable links.
#[must_use]
pub fn results_content(
    host: &str,
    api_source: &ApiSource,
    results: &[ApiGlobalSearchResult],
    downloads: &VideoDownloads,
) -> Containers {
    let videos = results
        .iter()
        .filter_map(|result| match result {
            ApiGlobalSearchResult::Video(video) => Some(video),
            _ => None,
        })
        .collect::<Vec<_>>();
    let channels = results
        .iter()
        .filter_map(|result| match result {
            ApiGlobalSearchResult::Channel(channel) => Some(channel),
            _ => None,
        })
        .collect::<Vec<_>>();
    let playlists = results
        .iter()
        .filter_map(|result| match result {
            ApiGlobalSearchResult::VideoPlaylist(playlist) => Some(playlist),
            _ => None,
        })
        .collect::<Vec<_>>();

    container! {
        @let id = results_content_id(api_source);

        div
            id=(id)
            width=100%
            gap=10
            overflow-y=auto
        {
            @if results.is_empty() {
                div padding=10 color=#888 { "No results" }
            }
            @for result in results {
                @match result {
                    ApiGlobalSearchResult::Artist(artist) => {
                        (artist_result(host, artist))
                    }
                    ApiGlobalSearchResult::Album(album) => {
                        (album_result(host, album))
                    }
                    ApiGlobalSearchResult::Track(track) => {
                        (track_result(host, track))
                    }
                    ApiGlobalSearchResult::Video(_)
                    | ApiGlobalSearchResult::Channel(_)
                    | ApiGlobalSearchResult::VideoPlaylist(_) => {}
                }
            }
            @if !videos.is_empty() {
                (section_heading("Videos"))
                @for video in videos {
                    (video_result(host, video, downloads))
                }
            }
            @if !channels.is_empty() {
                (section_heading("Channels"))
                @for channel in channels {
                    (channel_result(host, channel))
                }
            }
            @if !playlists.is_empty() {
                (section_heading("Playlists"))
                @for playlist in playlists {
                    (video_playlist_result(host, playlist))
                }
            }
        }
    }
}

/// Renders the heading of a section of results.
fn section_heading(title: &str) -> Containers {
    container! {
        h2 padding-top=10 { (title) }
    }
}

/// Renders a search result for an artist, linking to their page, with
/// buttons to play them or open their menu.
#[must_use]
fn artist_result(host: &str, artist: &ApiGlobalArtistSearchResult) -> Containers {
    let source = &artist.api_source;
    let cover = crate::cover_img(
        RESULT_COVER_SIZE,
        artist.contains_cover.then_some(|pixels| {
            artist_cover_url(host, &artist.artist_id, source, true, pixels, pixels)
        }),
    );
    let href = format!("/artists?artistId={}&source={source}", artist.artist_id);

    let play = Action::PlayArtist {
        artist_id: artist.artist_id.clone(),
        api_source: source.clone(),
        shuffle: false,
    };

    result_row(
        &cover,
        Some(&href),
        &artist.title,
        &container! { "Artist" },
        &container! {
            (result_action(public_img!("play-button-white.svg"), play))
            (result_action(public_img!("more-options-white.svg"), menus::show_artist_menu(&artist.artist_id, source)))
        },
    )
}

/// Renders a search result for an album, linking to its page, with
/// buttons to play it or add it to the queue.
#[must_use]
fn album_result(host: &str, album: &ApiGlobalAlbumSearchResult) -> Containers {
    let source = &album.api_source;
    let cover = crate::cover_img(
        RESULT_COVER_SIZE,
        album.contains_cover.then_some(|pixels| {
            album_cover_url(host, &album.album_id, source, true, pixels, pixels)
        }),
    );
    let href = format!("/albums?albumId={}&source={source}", album.album_id);
    let play = Action::PlayAlbum {
        album_id: album.album_id.clone(),
        api_source: source.clone(),
        version_source: None,
        sample_rate: None,
        bit_depth: None,
    };
    let queue = Action::AddAlbumToQueue {
        album_id: album.album_id.clone(),
        api_source: source.clone(),
        version_source: None,
        sample_rate: None,
        bit_depth: None,
    };

    result_row(
        &cover,
        Some(&href),
        &album.title,
        &container! { (format!("Album by {}", album.artist)) },
        &container! {
            (result_action(public_img!("play-button-white.svg"), play))
            (result_action(public_img!("plus-white.svg"), queue))
        },
    )
}

/// Renders a search result for a track, linking to its album, with
/// buttons to play it, play it next, or add it to the queue.
#[must_use]
fn track_result(host: &str, track: &ApiGlobalTrackSearchResult) -> Containers {
    let source = &track.api_source;
    let cover = crate::cover_img(
        RESULT_COVER_SIZE,
        track.contains_cover.then_some(|pixels| {
            album_cover_url(host, &track.album_id, source, true, pixels, pixels)
        }),
    );
    let href = format!("/albums?albumId={}&source={source}", track.album_id);
    let play = Action::PlayTracks {
        track_ids: vec![track.track_id.clone()],
        api_source: source.clone(),
    };
    let queue = |next| Action::QueueTracks {
        track_ids: vec![track.track_id.clone()],
        api_source: source.clone(),
        next,
    };

    result_row(
        &cover,
        Some(&href),
        &track.title,
        &container! { (format!("Track on {} by {}", track.album, track.artist)) },
        &container! {
            (result_action(public_img!("play-button-white.svg"), play))
            (result_action(public_img!("next-button-white.svg"), queue(true)))
            (result_action(public_img!("plus-white.svg"), queue(false)))
        },
    )
}

/// Renders a search result for a video, opening its page, with buttons to
/// play it, play it next, add it to the queue, download it (or where its
/// download is, from `downloads`), or open its menu.
fn video_result(host: &str, video: &ApiVideo, downloads: &VideoDownloads) -> Containers {
    let item = ApiMediaItem::Video(video.clone());
    let cover = media::artwork_img(host, video, RESULT_COVER_SIZE);
    let href = media::item_page_url(&item);
    let play = Action::PlayVideos {
        videos: video.into(),
    };
    let channel_url = media::video_channel_url(video);
    let kind = container! {
        "Video"
        @if let Some(channel) = video.channel_name() {
            " by "
            @if let Some(url) = &channel_url {
                anchor href=(url) { (channel) }
            } @else {
                (channel)
            }
        }
    };

    result_row(
        &cover,
        href.as_deref(),
        &video.title,
        &kind,
        &container! {
            (result_action(public_img!("play-button-white.svg"), play))
            (result_action(public_img!("next-button-white.svg"), media::queue_item(&item, true)))
            (result_action(public_img!("plus-white.svg"), media::queue_item(&item, false)))
            (video_download_icon_for(video, downloads, ROW_DOWNLOAD_ICON_SIZE))
            (result_action(public_img!("more-options-white.svg"), menus::show_video_menu(video)))
        },
    )
}

/// Renders a search result for a channel, linking to its page, with buttons
/// to play its latest videos or add them to the queue.
fn channel_result(host: &str, channel: &ApiChannel) -> Containers {
    let cover = media::channel_avatar_img(host, channel, RESULT_COVER_SIZE);
    let href = media::channel_page_url(&channel.channel_id, &channel.api_source);
    let play = Action::PlayChannel {
        channel_id: channel.channel_id.clone(),
        api_source: channel.api_source.clone(),
        shuffle: false,
        tab: None,
        sort: None,
    };
    let queue = Action::QueueChannel {
        channel_id: channel.channel_id.clone(),
        api_source: channel.api_source.clone(),
        next: false,
    };

    result_row(
        &cover,
        Some(&href),
        &channel.title,
        &container! { "Channel" },
        &container! {
            (result_action(public_img!("play-button-white.svg"), play))
            (result_action(public_img!("plus-white.svg"), queue))
        },
    )
}

/// Renders a search result for a video playlist, linking to its page, with
/// buttons to play it or add it to the queue.
fn video_playlist_result(host: &str, playlist: &ApiVideoPlaylist) -> Containers {
    let cover = media::video_playlist_thumbnail_img(host, playlist, RESULT_COVER_SIZE);
    let href = media::video_playlist_page_url(&playlist.playlist_id, &playlist.api_source);
    let play = Action::PlayVideoPlaylist {
        playlist_id: playlist.playlist_id.clone(),
        api_source: playlist.api_source.clone(),
        position: 0,
    };
    let queue = Action::QueueVideoPlaylist {
        playlist_id: playlist.playlist_id.clone(),
        api_source: playlist.api_source.clone(),
        next: false,
    };
    let kind = playlist.owner.as_ref().map_or_else(
        || "Playlist".to_string(),
        |owner| format!("Playlist by {}", owner.name),
    );

    result_row(
        &cover,
        Some(&href),
        &playlist.title,
        &container! { (kind) },
        &container! {
            (result_action(public_img!("play-button-white.svg"), play))
            (result_action(public_img!("plus-white.svg"), queue))
        },
    )
}

/// Edge length of a search result's cover.
const RESULT_COVER_SIZE: u16 = 70;

/// Renders a search result: its cover and title linking to `href` (when
/// it has a page), what kind of result it is, and its actions.
fn result_row(
    cover: &Containers,
    href: Option<&str>,
    title: &str,
    kind: &Containers,
    actions: &Containers,
) -> Containers {
    let (cover, title) = href.map_or_else(
        || {
            (
                container! {
                    div width=(RESULT_COVER_SIZE) height=(RESULT_COVER_SIZE) { (cover) }
                },
                container! { div { (title) } },
            )
        },
        |href| {
            (
                container! {
                    anchor href=(href) width=(RESULT_COVER_SIZE) height=(RESULT_COVER_SIZE) {
                        (cover)
                    }
                },
                container! { anchor href=(href) { (title) } },
            )
        },
    );

    container! {
        div direction=row gap=10 align-items=center {
            (cover)
            div flex=1 gap=3 {
                (title)
                div color=#888 { (kind) }
            }
            div direction=row gap=10 padding-right=10 { (actions) }
        }
    }
}

/// Renders one of a search result's action buttons.
fn result_action(icon: &str, action: Action) -> Containers {
    let size = 18;

    container! {
        button width=(size) height=(size) fx-click=(action) {
            image width=(size) height=(size) src=(icon);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn each_source_has_a_tab_for_its_results() {
        let youtube = ApiSource::register("Youtube", "YouTube");
        let html = search_results(&[ApiSource::library(), youtube.clone()], None, false)
            .iter()
            .map(ToString::to_string)
            .collect::<String>();

        assert_eq!(results_tab_id(&youtube), "search-tab-youtube");
        assert!(html.contains("id=\"search-tab-youtube\""), "{html}");
        assert!(html.contains("id=\"search-tab-library\""), "{html}");
        assert!(html.contains(">YouTube<"), "{html}");
        // The first source's results show until another tab is chosen
        assert!(html.contains("Search for music and videos"), "{html}");
    }

    mod video_results_tests {
        use hyperchad::transformer::Container;
        use moosicbox_music_api_models::search::api::ApiGlobalTrackSearchResult;
        use moosicbox_music_models::id::Id;
        use moosicbox_video_models::{ChannelRef, Thumbnail};

        use super::*;

        fn markup(containers: Containers) -> String {
            format!(
                "{:?}",
                Container {
                    children: containers,
                    ..Container::default()
                }
            )
        }

        fn track(title: &str) -> ApiGlobalTrackSearchResult {
            ApiGlobalTrackSearchResult {
                artist_id: Id::Number(1),
                artist: "An Artist".into(),
                album_id: Id::Number(2),
                album: "An Album".into(),
                track_id: Id::Number(3),
                title: title.into(),
                contains_cover: false,
                blur: false,
                date_released: None,
                date_added: None,
                format: None,
                bit_depth: None,
                sample_rate: None,
                channels: None,
                source: moosicbox_music_models::TrackApiSource::Local,
                api_source: ApiSource::library(),
            }
        }

        fn video(channel: bool) -> ApiVideo {
            ApiVideo {
                video_id: Id::String("v1".into()),
                title: "A Video".into(),
                channel: channel.then(|| ChannelRef::new("c1", "A Channel")),
                thumbnails: vec![Thumbnail::new("https://i.example/v1.jpg")],
                api_source: ApiSource::library(),
                ..ApiVideo::default()
            }
        }

        #[test_log::test]
        fn a_video_result_shows_its_thumbnail_title_and_kind_and_plays() {
            let markup = markup(video_result(
                "http://host",
                &video(true),
                &VideoDownloads::default(),
            ));

            // Its thumbnail and title open its page, its channel the channel's
            assert_eq!(
                markup
                    .matches("href: Some(\"/videos?videoId=v1&source=Library\")")
                    .count(),
                2,
                "{markup}"
            );
            // The thumbnail comes from the server, never from the source.
            assert!(
                markup.contains("http://host/files/videos/v1/70x70?source=Library"),
                "{markup}"
            );
            assert!(!markup.contains("i.example"), "{markup}");
            assert!(markup.contains("A Video"), "{markup}");
            assert!(
                markup.contains("\"Video\"") && markup.contains("\" by \""),
                "{markup}"
            );
            assert!(markup.contains("\"A Channel\""), "{markup}");
            assert!(
                markup.contains("/channels?channelId=c1&source=Library"),
                "{markup}"
            );
            assert!(markup.contains("PlayVideos"), "{markup}");
            assert!(markup.contains("QueueVideos"), "{markup}");
            assert!(markup.contains("ShowVideoMenu"), "{markup}");
        }

        /// A source's video downloads from its row, which then shows
        /// where its download is.
        #[test_log::test]
        fn a_video_result_downloads_and_shows_its_download() {
            let youtube = ApiSource::register("Youtube", "YouTube");
            let video = ApiVideo {
                api_source: youtube.clone(),
                source: moosicbox_video_models::VideoSource::Api(youtube.clone()),
                ..video(true)
            };
            let html = markup(video_result(
                "http://host",
                &video,
                &VideoDownloads::default(),
            ));
            assert!(
                html.contains("Download") && html.contains("source=Youtube&videoId=v1"),
                "{html}"
            );
            assert!(html.contains("download-video-youtube-v1"), "{html}");

            let downloads = std::iter::once((
                crate::downloads::video_download_key(&youtube, &Id::String("v1".into())),
                crate::downloads::VideoDownloadState::Downloading { percent: Some(30) },
            ))
            .collect::<VideoDownloads>();
            let html = markup(video_result("http://host", &video, &downloads));
            assert!(html.contains("30%"), "{html}");
            assert!(!html.contains("source=Youtube&videoId=v1"), "{html}");
        }

        #[test_log::test]
        fn a_video_without_a_channel_links_only_to_its_page() {
            let markup = markup(video_result(
                "http://host",
                &video(false),
                &VideoDownloads::default(),
            ));

            assert!(markup.contains("A Video"), "{markup}");
            assert!(!markup.contains("/channels"), "{markup}");
            assert!(!markup.contains("\" by \""), "{markup}");
            assert!(
                markup.contains("/videos?videoId=v1&source=Library"),
                "{markup}"
            );
        }

        #[test_log::test]
        fn a_channel_result_links_to_its_page_and_plays() {
            let channel = ApiChannel {
                channel_id: Id::String("c1".into()),
                title: "A Channel".into(),
                api_source: ApiSource::library(),
                ..ApiChannel::default()
            };
            let markup = markup(channel_result("http://host", &channel));

            assert!(markup.contains("A Channel"), "{markup}");
            assert!(
                markup.contains("/channels?channelId=c1&source=Library"),
                "{markup}"
            );
            assert!(markup.contains("PlayChannel") && markup.contains("QueueChannel"));
            assert!(markup.contains("album.svg"), "the placeholder: {markup}");
        }

        #[test_log::test]
        fn a_playlist_result_links_to_its_page_and_plays() {
            let playlist = ApiVideoPlaylist {
                playlist_id: Id::String("p1".into()),
                title: "A Playlist".into(),
                owner: Some(ChannelRef::new("c1", "A Channel")),
                api_source: ApiSource::library(),
                ..ApiVideoPlaylist::default()
            };
            let markup = markup(video_playlist_result("http://host", &playlist));

            assert!(markup.contains("Playlist by A Channel"), "{markup}");
            assert!(
                markup.contains("/video-playlists?playlistId=p1&source=Library"),
                "{markup}"
            );
            assert!(markup.contains("PlayVideoPlaylist") && markup.contains("QueueVideoPlaylist"));
            assert!(markup.contains("album.svg"), "no thumbnail: {markup}");

            let with_thumbnail = self::markup(video_playlist_result(
                "http://host",
                &ApiVideoPlaylist {
                    thumbnails: vec![Thumbnail::new("https://i.example/p1.jpg")],
                    ..playlist
                },
            ));
            assert!(
                with_thumbnail
                    .contains("http://host/files/video-playlists/p1/70x70?source=Library"),
                "{with_thumbnail}"
            );
            assert!(!with_thumbnail.contains("i.example"), "{with_thumbnail}");
        }

        #[test_log::test]
        fn a_channel_result_shows_its_avatar_from_the_server() {
            let channel = ApiChannel {
                channel_id: Id::String("c1".into()),
                title: "A Channel".into(),
                thumbnails: vec![Thumbnail::new("https://i.example/c1.jpg")],
                api_source: ApiSource::library(),
                ..ApiChannel::default()
            };
            let markup = markup(channel_result("http://host", &channel));

            assert!(
                markup.contains("http://host/files/channels/c1/70x70?source=Library"),
                "{markup}"
            );
            assert!(!markup.contains("i.example"), "{markup}");
        }

        #[test_log::test]
        fn video_kinds_get_sections_after_the_music() {
            let results = [
                ApiGlobalSearchResult::Video(video(true)),
                ApiGlobalSearchResult::Track(track("A Song")),
                ApiGlobalSearchResult::Channel(ApiChannel {
                    title: "A Channel Result".into(),
                    api_source: ApiSource::library(),
                    ..ApiChannel::default()
                }),
            ];
            let markup = markup(results_content(
                "http://host",
                &ApiSource::library(),
                &results,
                &VideoDownloads::default(),
            ));

            let song = markup.find("A Song").unwrap();
            let videos = markup.find("Videos").unwrap();
            let video = markup.find("A Video").unwrap();
            let channels = markup.find("Channels").unwrap();
            let channel = markup.find("A Channel Result").unwrap();
            assert!(song < videos && videos < video, "{markup}");
            assert!(video < channels && channels < channel, "{markup}");
            assert!(!markup.contains("Playlists"), "no empty section: {markup}");
        }

        #[test_log::test]
        fn music_results_have_no_video_sections() {
            let markup = markup(results_content(
                "http://host",
                &ApiSource::library(),
                &[ApiGlobalSearchResult::Track(track("A Song"))],
                &VideoDownloads::default(),
            ));

            for section in ["Videos", "Channels", "Playlists"] {
                assert!(!markup.contains(section), "{markup}");
            }
        }
    }

    mod results_content_container_id_tests {
        use super::*;

        #[test_log::test]
        fn test_generates_id_with_library_source() {
            let result = results_content_container_id(&ApiSource::library());
            assert_eq!(result, "search-results-container-library");
        }

        #[test_log::test]
        fn test_generates_lowercase_hyphenated_id() {
            // The classify_name function converts to lowercase and replaces non-alphanumeric with hyphens
            let result = results_content_container_id(&ApiSource::library());
            assert!(result.starts_with("search-results-container-"));
            // The id should contain only lowercase alphanumeric and hyphens
            assert!(
                result
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            );
        }
    }

    mod results_content_id_tests {
        use super::*;

        #[test_log::test]
        fn test_generates_id_with_library_source() {
            let result = results_content_id(&ApiSource::library());
            assert_eq!(result, "search-results-library");
        }

        #[test_log::test]
        fn test_generates_different_id_than_container() {
            let container_id = results_content_container_id(&ApiSource::library());
            let content_id = results_content_id(&ApiSource::library());
            assert_ne!(container_id, content_id);
            assert!(container_id.contains("container"));
            assert!(!content_id.contains("container"));
        }
    }
}
