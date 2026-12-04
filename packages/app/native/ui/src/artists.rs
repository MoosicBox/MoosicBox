//! Artist display and navigation components.
//!
//! This module provides UI templates for rendering artist lists, artist detail pages,
//! and artist cover artwork.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    template::{Containers, container},
    transformer::models::{ImageLoading, LayoutOverflow, Selector},
};
use moosicbox_music_models::{
    AlbumType, ApiSource,
    api::{ApiAlbum, ApiArtist},
    id::Id,
};

use crate::{
    Action, action_button, cover_with_controls,
    formatting::{AlbumTypeFormat as _, ApiSourceFormat},
    menus, page, public_img,
    state::State,
};

/// Constructs a URL for a specific artist page.
#[must_use]
pub fn artist_page_url(artist_id: &str) -> String {
    format!("/artists?artistId={artist_id}")
}

/// Constructs a URL for an artist's page from `source`, like a track's artist
/// from a streaming service.
#[must_use]
pub fn artist_source_page_url(artist_id: &str, source: &ApiSource) -> String {
    format!("{}&source={source}", artist_page_url(artist_id))
}

/// Constructs a URL for an artist cover image from an `ApiArtist`.
#[must_use]
pub fn artist_cover_url_from_artist(
    host: &str,
    artist: &ApiArtist,
    width: u16,
    height: u16,
) -> String {
    artist_cover_url(
        host,
        &artist.artist_id,
        &artist.api_source,
        artist.contains_cover,
        width,
        height,
    )
}

/// Constructs a URL for an artist cover image.
///
/// Returns a placeholder image URL if the artist does not contain cover art.
#[must_use]
pub fn artist_cover_url(
    host: &str,
    artist_id: &Id,
    source: &ApiSource,
    contains_cover: bool,
    width: u16,
    height: u16,
) -> String {
    if contains_cover {
        format!(
            "{host}/files/artists/{artist_id}/{width}x{height}?{}&source={source}",
            crate::server::files_query(),
        )
    } else {
        public_img!("album.svg").to_string()
    }
}

/// Renders an artist cover image element with lazy loading.
///
/// Requests a higher resolution image (1.33x) for better display quality.
fn artist_cover_img(host: &str, artist: &ApiArtist, size: u16) -> Containers {
    #[allow(clippy::cast_sign_loss)]
    #[allow(clippy::cast_possible_truncation)]
    let request_size = (f64::from(size) * 1.33).round() as u16;

    container! {
        image loading=(ImageLoading::Lazy) src=(artist_cover_url_from_artist(host, &artist, request_size, request_size)) width=(size) height=(size);
    }
}

/// Renders the artist detail page content.
///
/// Displays artist information and albums grouped by type and source, loaded via `HyperChad`.
#[must_use]
pub fn artist_page_content(state: &State, artist: &ApiArtist) -> Containers {
    fn source_html(
        artist_id: &Id,
        source: &ApiSource,
        album_type: AlbumType,
        size: u16,
    ) -> Containers {
        container! {
            div
                hx-get={
                    "/artists/albums-list"
                    "?artistId="(artist_id)
                    "&size="(size)
                    "&source="(source)
                    "&albumType="(album_type)
                }
                hx-trigger="load"
                hidden=(true)
            {}
        }
    }

    let Some(connection) = &state.connection else {
        return container! {};
    };

    let size = 200;
    let play = |shuffle| Action::PlayArtist {
        artist_id: artist.artist_id.clone(),
        api_source: artist.api_source.clone(),
        shuffle,
    };
    let queue = |next| Action::QueueArtist {
        artist_id: artist.artist_id.clone(),
        api_source: artist.api_source.clone(),
        next,
    };

    // The artist's own source first, then every other source it's on
    let sources = std::iter::once((&artist.api_source, &artist.artist_id))
        .chain(
            artist
                .api_sources
                .iter()
                .filter(|x| x.source != artist.api_source)
                .map(|x| (&x.source, &x.id)),
        )
        .flat_map(|(source, artist_id)| {
            [
                AlbumType::Lp,
                AlbumType::EpsAndSingles,
                AlbumType::Compilations,
            ]
            .into_iter()
            .map(move |album_type| source_html(artist_id, source, album_type, size))
        })
        .collect::<Vec<_>>();

    container! {
        div padding-x=60 padding-y=20 {
            div padding-y=20 {
                (crate::back_link("/artists", "Artists"))
            }
            div direction=row gap=15 fx-context-menu=(menus::show_artist_menu(&artist.artist_id, &artist.api_source)) {
                div {
                    (artist_cover_img(&connection.api_url, &artist, size))
                }
                div gap=15 {
                    h1 { (artist.title) }
                    div direction=row overflow-x=(LayoutOverflow::Wrap { grid: false }) gap=8 {
                        (action_button("Play", public_img!("play-button.svg"), play(false)))
                        (action_button("Shuffle", public_img!("playlist.svg"), play(true)))
                        (action_button("Play next", public_img!("next-button.svg"), queue(true)))
                        (action_button("Add to queue", public_img!("plus.svg"), queue(false)))
                    }
                }
            }
            @for source in sources {
                (source)
            }
        }
    }
}

/// Renders a complete artist page within the application layout.
#[must_use]
pub fn artist(state: &State, artist: &ApiArtist) -> Containers {
    page(state, &artist_page_content(state, artist))
}

/// DOM element ID for the artist grid.
pub const ARTISTS_ID: &str = "artists";
/// DOM element ID for the artist count.
pub const ARTISTS_COUNT_ID: &str = "artists-count";

/// Builds the URL for the artist grid, sorted by name in either direction.
/// Without a `search`, the filter input appends its own value as it changes.
#[must_use]
pub fn artists_list_url(descending: bool, search: Option<&str>) -> String {
    let sort = if descending { "name-desc" } else { "name-asc" };
    search.map_or_else(
        || format!("/artists-list?sort={sort}"),
        |search| {
            format!(
                "/artists-list?sort={sort}&search={}",
                crate::albums::encode_query_value(search)
            )
        },
    )
}

/// Renders the artists page: a header with the artist count, a name sort
/// that flips direction, a filter that applies as you type, and the grid.
#[must_use]
pub fn artists_page_content(
    state: &State,
    artists: &[ApiArtist],
    descending: bool,
    search: Option<&str>,
) -> Containers {
    let Some(connection) = &state.connection else {
        return container! {};
    };
    let icon_size = 12;

    container! {
        div padding-x=30 padding-y=15 gap=10 {
            div direction=row align-items=center gap=10 {
                h1 { "Artists" }
                (artists_count(artists.len()))
                anchor
                    href=(format!(
                        "/artists?sort={}",
                        if descending { "name-asc" } else { "name-desc" }
                    ))
                    direction=row
                    gap=5
                    align-items=center
                {
                    "Name"
                    image
                        width=(icon_size)
                        height=(icon_size)
                        src=(if descending {
                            public_img!("chevron-down-white.svg")
                        } else {
                            public_img!("chevron-up-white.svg")
                        });
                }
            }
            input
                #artists-filter
                type=text
                name="search"
                placeholder="Filter..."
                value=[search]
                hx-get=(artists_list_url(descending, None))
                hx-trigger="input delay:200ms"
                hx-target=(Selector::Id(ARTISTS_ID.to_string()))
                hx-swap="children";
        }
        div
            id=(ARTISTS_ID)
            direction=row
            overflow-x=(LayoutOverflow::Wrap { grid: true })
            grid-cell-size=(ARTIST_SIZE)
            justify-content=space-evenly
            gap=15
            padding-x=30
            padding-y=15
        {
            (artists_grid(&connection.api_url, artists))
        }
    }
}

/// Edge length of an artist's picture in the grid.
const ARTIST_SIZE: u16 = 200;

/// Renders the artist cards of the grid. Hovering a card shows buttons to
/// play the artist or open their menu, which a right-click opens too.
#[must_use]
pub fn artists_grid(host: &str, artists: &[ApiArtist]) -> Containers {
    #[allow(clippy::cast_sign_loss)]
    #[allow(clippy::cast_possible_truncation)]
    let request_size = (f64::from(ARTIST_SIZE) * 1.33).round() as u16;

    container! {
        @for artist in artists {
            anchor
                href=(artist_page_url(&artist.artist_id.to_string()))
                width=(ARTIST_SIZE)
                fx-context-menu=(menus::show_artist_menu(&artist.artist_id, &artist.api_source))
            {
                div width=(ARTIST_SIZE) {
                    (cover_with_controls(
                        ARTIST_SIZE,
                        &container! {
                            image
                                loading=(ImageLoading::Lazy)
                                src=(artist_cover_url_from_artist(host, artist, request_size, request_size))
                                width=(ARTIST_SIZE)
                                height=(ARTIST_SIZE);
                        },
                        Action::PlayArtist {
                            artist_id: artist.artist_id.clone(),
                            api_source: artist.api_source.clone(),
                            shuffle: false,
                        },
                        menus::show_artist_menu(&artist.artist_id, &artist.api_source),
                    ))
                    (artist.title)
                }
            }
        }
    }
}

/// Renders how many artists match the current filter.
#[must_use]
pub fn artists_count(count: usize) -> Containers {
    container! {
        div id=(ARTISTS_COUNT_ID) color=#888 {
            @match count {
                1 => "1 artist",
                count => (format!("{count} artists")),
            }
        }
    }
}

/// Renders the complete artists page within the application layout.
#[must_use]
pub fn artists(
    state: &State,
    artists: &[ApiArtist],
    descending: bool,
    search: Option<&str>,
) -> Containers {
    page(
        state,
        &artists_page_content(state, artists, descending, search),
    )
}

/// Renders an album list section for an artist page.
///
/// Groups albums by type and source with a descriptive header.
#[must_use]
pub fn albums_list(
    host: &str,
    albums: &[ApiAlbum],
    source: ApiSource,
    album_type: AlbumType,
    size: u16,
) -> Containers {
    if albums.is_empty() {
        return container! {};
    }

    container! {
        div padding-y=20 {
            h2 {
                (album_type.into_formatted())
                @if source.is_library() {
                    " in "
                } @else {
                    " on "
                }
                (source.into_formatted())
            }
            div
                direction=row
                overflow-x=(LayoutOverflow::Wrap { grid: true })
                grid-cell-size=(size)
                justify-content=space-evenly
                gap=15
                padding-y=15
            {
                (crate::albums::show_albums(host, albums.iter(), size))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod artist_page_url_tests {
        use super::*;

        #[test_log::test]
        fn test_builds_url_with_numeric_id() {
            let result = artist_page_url("123");
            assert_eq!(result, "/artists?artistId=123");
        }

        #[test_log::test]
        fn test_builds_url_with_string_id() {
            let result = artist_page_url("abc-def");
            assert_eq!(result, "/artists?artistId=abc-def");
        }
    }

    mod artist_cover_url_tests {
        use super::*;

        #[test_log::test]
        fn test_returns_placeholder_when_no_cover() {
            let result = artist_cover_url(
                "http://api.example.com",
                &Id::Number(123),
                &ApiSource::library(),
                false,
                200,
                200,
            );
            assert_eq!(result, "/public/img/album.svg");
        }

        #[test_log::test]
        fn test_returns_api_url_when_has_cover() {
            let result = artist_cover_url(
                "http://api.example.com",
                &Id::Number(123),
                &ApiSource::library(),
                true,
                200,
                200,
            );
            assert_eq!(
                result,
                "http://api.example.com/files/artists/123/200x200?moosicboxProfile=master&source=Library"
            );
        }

        #[test_log::test]
        fn test_uses_correct_dimensions() {
            let result = artist_cover_url(
                "http://api.example.com",
                &Id::Number(456),
                &ApiSource::library(),
                true,
                150,
                250,
            );
            assert!(result.contains("/150x250?"));
        }

        #[test_log::test]
        fn test_includes_source_in_query() {
            let result = artist_cover_url(
                "http://api.example.com",
                &Id::Number(123),
                &ApiSource::library(),
                true,
                100,
                100,
            );
            assert!(result.contains("source=Library"));
        }
    }
}
