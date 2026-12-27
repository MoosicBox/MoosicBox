//! Artist display and navigation components.
//!
//! This module provides UI templates for rendering artist lists, artist detail pages,
//! and artist cover artwork.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    template::{Containers, container},
    transformer::models::{LayoutOverflow, Selector},
};
use moosicbox_library_models::HiddenKind;
use moosicbox_music_models::{
    AlbumType, ApiSource,
    api::{ApiAlbum, ApiArtist},
    id::Id,
};

use crate::{
    Action, action_button, cover_with_controls,
    formatting::{AlbumTypeFormat as _, ApiSourceFormat},
    hidden::{self, HiddenItems, UnhideFrom},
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

/// Renders an artist's cover `size` pixels wide, sized for the screen's pixel
/// density. See [`crate::cover_img`].
#[must_use]
pub fn artist_cover_img(host: &str, artist: &ApiArtist, size: u16) -> Containers {
    crate::cover_img(
        size,
        artist
            .contains_cover
            .then_some(|pixels| artist_cover_url_from_artist(host, artist, pixels, pixels)),
    )
}

/// A section of an artist's page: the artist's albums of one type from one
/// source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistSection {
    /// The source of the albums.
    pub source: ApiSource,
    /// The artist's id at that source.
    pub artist_id: Id,
    /// The type of the albums.
    pub album_type: AlbumType,
}

/// The sections of `artist`'s page, in order: the artist's own source first,
/// then every other source it's on. Playing the artist plays them, too.
#[must_use]
pub fn artist_sections(artist: &ApiArtist) -> Vec<ArtistSection> {
    std::iter::once((&artist.api_source, &artist.artist_id))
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
            .map(|album_type| ArtistSection {
                source: source.clone(),
                artist_id: artist_id.clone(),
                album_type,
            })
        })
        .collect()
}

/// Renders the artist detail page content.
///
/// Displays artist information and albums grouped by type and source, loaded via `HyperChad`.
#[must_use]
pub fn artist_page_content(state: &State, artist: &ApiArtist) -> Containers {
    fn section_html(section: &ArtistSection, size: u16) -> Containers {
        container! {
            div
                hx-get={
                    "/artists/albums-list"
                    "?artistId="(section.artist_id)
                    "&size="(size)
                    "&source="(section.source)
                    "&albumType="(section.album_type)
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

    let sections = artist_sections(artist)
        .iter()
        .flat_map(|section| section_html(section, size))
        .collect::<Containers>();

    artist_layout(
        &crate::back_link("/artists", "Artists"),
        &artist_cover_img(&connection.api_url, artist, size),
        &artist.title,
        None,
        &container! {
            (action_button("Play", public_img!("play-button.svg"), play(false)))
            (action_button("Shuffle", public_img!("playlist.svg"), play(true)))
            (action_button("Play next", public_img!("next-button.svg"), queue(true)))
            (action_button("Add to queue", public_img!("plus.svg"), queue(false)))
        },
        Some(menus::show_artist_menu(
            &artist.artist_id,
            &artist.api_source,
        )),
        &sections,
    )
}

/// Lays out a page about whoever makes things, like an artist or a channel.
///
/// The `back` link, the `cover` beside the `title`, the `details` under it
/// (if any) and the `actions`, then the page's `sections`. A right-click on
/// the header opens the `menu`, when there is one.
#[must_use]
pub fn artist_layout(
    back: &Containers,
    cover: &Containers,
    title: &str,
    details: Option<&Containers>,
    actions: &Containers,
    menu: Option<Action>,
    sections: &Containers,
) -> Containers {
    let header = container! {
        div {
            (cover)
        }
        div gap=15 {
            h1 { (title) }
            @if let Some(details) = details {
                (details)
            }
            div direction=row overflow-x=(LayoutOverflow::Wrap { grid: false }) gap=8 {
                (actions)
            }
        }
    };

    container! {
        div padding-x=60 padding-y=20 {
            div padding-y=20 {
                (back)
            }
            @if let Some(menu) = menu {
                div direction=row gap=15 fx-context-menu=(menu) { (header) }
            } @else {
                div direction=row gap=15 { (header) }
            }
            (sections)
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

/// The URL of the artists page, sorted by name in either direction and
/// listing hidden artists too with `show_hidden`.
#[must_use]
pub fn artists_page_url(descending: bool, show_hidden: bool) -> String {
    let sort = if descending { "name-desc" } else { "name-asc" };
    let hidden = if show_hidden { "&hidden=true" } else { "" };
    format!("/artists?sort={sort}{hidden}")
}

/// Builds the URL for the artist grid, sorted by name in either direction
/// and listing hidden artists too with `show_hidden`. Without a `search`,
/// the filter input appends its own value as it changes.
#[must_use]
pub fn artists_list_url(descending: bool, show_hidden: bool, search: Option<&str>) -> String {
    let sort = if descending { "name-desc" } else { "name-asc" };
    let hidden = if show_hidden { "&hidden=true" } else { "" };
    search.map_or_else(
        || format!("/artists-list?sort={sort}{hidden}"),
        |search| {
            format!(
                "/artists-list?sort={sort}{hidden}&search={}",
                crate::albums::encode_query_value(search)
            )
        },
    )
}

/// Renders the artists page: a header with the artist count, a name sort
/// that flips direction, a switch that shows hidden artists, a filter that
/// applies as you type, and the grid.
///
/// With `hidden`, the page lists hidden artists, dimming the ones in it.
#[must_use]
pub fn artists_page_content(
    state: &State,
    artists: &[ApiArtist],
    descending: bool,
    hidden: Option<&HiddenItems>,
    search: Option<&str>,
) -> Containers {
    let Some(connection) = &state.connection else {
        return container! {};
    };
    let icon_size = 12;
    let show_hidden = hidden.is_some();

    container! {
        div padding-x=30 padding-y=15 gap=10 {
            div direction=row align-items=center gap=10 {
                h1 { "Artists" }
                (artists_count(artists.len()))
                anchor
                    href=(artists_page_url(!descending, show_hidden))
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
                div direction=row gap=5 align-items=center {
                    "Show hidden"
                    input
                        fx-change=fx { navigate(artists_page_url(descending, !show_hidden)) }
                        type=checkbox
                        checked=(show_hidden);
                }
            }
            input
                #artists-filter
                type=text
                name="search"
                placeholder="Filter..."
                value=[search]
                hx-get=(artists_list_url(descending, show_hidden, None))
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
            (artists_grid(&connection.api_url, artists, hidden))
        }
    }
}

/// Edge length of an artist's picture in the grid.
const ARTIST_SIZE: u16 = 200;

/// Renders the artist cards of the grid. Hovering a card shows buttons to
/// play the artist or open their menu, which a right-click opens too.
///
/// With `hidden`, the grid lists hidden artists: a hidden artist's card is
/// dimmed, with a button that unhides them.
#[must_use]
pub fn artists_grid(host: &str, artists: &[ApiArtist], hidden: Option<&HiddenItems>) -> Containers {
    container! {
        @for artist in artists {
            @if let Some(hidden) = hidden.filter(|_| hidden::can_hide(&artist.api_source)) {
                (hidden::listed_card(
                    HiddenKind::Artist,
                    &artist.artist_id,
                    &artist_card(host, artist),
                    hidden,
                    None,
                    UnhideFrom::Artists,
                ))
            } @else {
                (artist_card(host, artist))
            }
        }
    }
}

/// Renders an artist's card in the grid.
#[must_use]
pub fn artist_card(host: &str, artist: &ApiArtist) -> Containers {
    container! {
        anchor
            href=(artist_page_url(&artist.artist_id.to_string()))
            width=(ARTIST_SIZE)
            fx-context-menu=(menus::show_artist_menu(&artist.artist_id, &artist.api_source))
        {
            div width=(ARTIST_SIZE) {
                (cover_with_controls(
                    ARTIST_SIZE,
                    &artist_cover_img(host, artist, ARTIST_SIZE),
                    Action::PlayArtist {
                        artist_id: artist.artist_id.clone(),
                        api_source: artist.api_source.clone(),
                        shuffle: false,
                    },
                    menus::show_artist_menu(&artist.artist_id, &artist.api_source),
                ))
                div font-weight=600 margin-top=6 { (artist.title) }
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

/// Renders the complete artists page within the application layout. With
/// `hidden`, it lists hidden artists, dimming the ones in it.
#[must_use]
pub fn artists(
    state: &State,
    artists: &[ApiArtist],
    descending: bool,
    hidden: Option<&HiddenItems>,
    search: Option<&str>,
) -> Containers {
    page(
        state,
        &artists_page_content(state, artists, descending, hidden, search),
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

    mod artists_grid_tests {
        use moosicbox_library_models::api::ApiHiddenItems;

        use super::*;

        fn artist(id: u64) -> ApiArtist {
            ApiArtist {
                artist_id: Id::Number(id),
                title: format!("Artist {id}"),
                api_source: ApiSource::library(),
                ..ApiArtist::default()
            }
        }

        fn render(hidden: Option<&HiddenItems>) -> String {
            artists_grid("http://host", &[artist(1), artist(2)], hidden)
                .iter()
                .map(ToString::to_string)
                .collect()
        }

        #[test_log::test]
        fn test_showing_hidden_artists_dims_them_with_a_way_to_unhide() {
            let hidden = HiddenItems::new(&ApiHiddenItems {
                artists: vec![artist(2)],
                ..ApiHiddenItems::default()
            });
            let html = render(Some(&hidden));

            assert!(html.contains("hidden-artist-1"), "{html}");
            assert!(
                html.contains("/hidden?kind=ARTIST&amp;id=2&amp;from=artists"),
                "{html}"
            );
            assert_eq!(html.matches("Unhide").count(), 1, "{html}");
        }

        #[test_log::test]
        fn test_the_grid_is_unchanged_when_not_showing_hidden_artists() {
            let html = render(None);

            assert!(!html.contains("hidden-artist"), "{html}");
            assert!(!html.contains("Unhide"), "{html}");
        }

        #[test_log::test]
        fn test_page_urls_keep_showing_hidden_artists() {
            assert_eq!(
                artists_page_url(true, true),
                "/artists?sort=name-desc&hidden=true"
            );
            assert_eq!(
                artists_list_url(false, true, Some("a b")),
                "/artists-list?sort=name-asc&hidden=true&search=a%20b"
            );
        }
    }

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
