//! Global search UI components.
//!
//! This module provides UI templates for searching across artists, albums, and tracks
//! from multiple music API sources.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    actions::Key,
    template::{Containers, container},
    transformer::models::Visibility,
};
use moosicbox_music_api_models::search::api::{
    ApiGlobalAlbumSearchResult, ApiGlobalArtistSearchResult, ApiGlobalSearchResult,
    ApiGlobalTrackSearchResult,
};
use moosicbox_music_models::ApiSource;

use crate::{
    Action, BACKGROUND, albums::album_cover_url, artists::artist_cover_url,
    formatting::classify_name, menus, public_img, state::State,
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
            background=#00000088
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
                            background=#111
                            border="2, #222"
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
                                "Search for artists, albums and tracks"
                            }
                        }
                    }
                }
            }
        }
    }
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
/// Displays artists, albums, and tracks matching the search query with clickable links.
#[must_use]
pub fn results_content(
    host: &str,
    api_source: &ApiSource,
    results: &[ApiGlobalSearchResult],
) -> Containers {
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
                    ApiGlobalSearchResult::Video(video) => {
                        (video_kind_result(
                            video.thumbnail().map(|x| x.url.as_str()),
                            &video.title,
                            &video.channel_name().map_or_else(
                                || "Video".to_string(),
                                |channel| format!("Video by {channel}"),
                            ),
                        ))
                    }
                    ApiGlobalSearchResult::Channel(channel) => {
                        (video_kind_result(
                            channel.thumbnail().map(|x| x.url.as_str()),
                            &channel.title,
                            "Channel",
                        ))
                    }
                    ApiGlobalSearchResult::VideoPlaylist(playlist) => {
                        (video_kind_result(
                            playlist.thumbnail().map(|x| x.url.as_str()),
                            &playlist.title,
                            &playlist.owner.as_ref().map_or_else(
                                || "Playlist".to_string(),
                                |owner| format!("Playlist by {}", owner.name),
                            ),
                        ))
                    }
                }
            }
        }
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
        &href,
        &artist.title,
        "Artist",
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
        &href,
        &album.title,
        &format!("Album by {}", album.artist),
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
        &href,
        &track.title,
        &format!("Track on {} by {}", track.album, track.artist),
        &container! {
            (result_action(public_img!("play-button-white.svg"), play))
            (result_action(public_img!("next-button-white.svg"), queue(true)))
            (result_action(public_img!("plus-white.svg"), queue(false)))
        },
    )
}

/// Renders a video, channel, or video playlist search result: its thumbnail,
/// title, and what kind of result it is. Video pages and their actions come
/// with the video presentation (spec/media Phase 7).
fn video_kind_result(thumbnail: Option<&str>, title: &str, kind: &str) -> Containers {
    let cover = crate::cover_img(
        RESULT_COVER_SIZE,
        thumbnail.map(|url| move |_pixels| url.to_string()),
    );

    container! {
        div direction=row gap=10 align-items=center {
            div width=(RESULT_COVER_SIZE) height=(RESULT_COVER_SIZE) { (cover) }
            div flex=1 gap=3 {
                div { (title) }
                div color=#888 { (kind) }
            }
        }
    }
}

/// Edge length of a search result's cover.
const RESULT_COVER_SIZE: u16 = 70;

/// Renders a search result: its cover and title linking to `href`, what
/// kind of result it is, and its actions.
fn result_row(
    cover: &Containers,
    href: &str,
    title: &str,
    kind: &str,
    actions: &Containers,
) -> Containers {
    container! {
        div direction=row gap=10 align-items=center {
            anchor href=(href) width=(RESULT_COVER_SIZE) height=(RESULT_COVER_SIZE) {
                (cover)
            }
            div flex=1 gap=3 {
                anchor href=(href) { (title) }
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

    mod video_kind_result_tests {
        use hyperchad::transformer::Container;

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

        #[test_log::test]
        fn a_video_result_shows_its_thumbnail_title_and_kind() {
            let markup = markup(video_kind_result(
                Some("https://i.example/v1.jpg"),
                "A Video",
                "Video by A Channel",
            ));

            assert!(markup.contains("https://i.example/v1.jpg"), "{markup}");
            assert!(markup.contains("A Video"), "{markup}");
            assert!(markup.contains("Video by A Channel"), "{markup}");
        }

        #[test_log::test]
        fn a_result_without_a_thumbnail_shows_the_placeholder() {
            let markup = markup(video_kind_result(None, "A Channel", "Channel"));

            assert!(markup.contains("album.svg"), "{markup}");
            assert!(markup.contains("A Channel"), "{markup}");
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
