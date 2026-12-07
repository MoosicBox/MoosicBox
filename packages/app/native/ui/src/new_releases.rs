//! New releases from the music services.
//!
//! The new releases page has a tab for each signed-in music service that
//! lists new releases, like Tidal and Qobuz, and shows the albums the chosen
//! one features as new, loading more as they scroll into view. Without a
//! signed-in service it says where to sign in.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_music_models::{ApiSource, api::ApiAlbum};
use moosicbox_paging::Page;

use crate::{
    DARK_BACKGROUND,
    albums::{album_cards_grid, album_cards_page, album_placeholders},
    page,
    state::State,
    tab_link,
};

/// The URL of the new releases page.
pub const NEW_RELEASES_URL: &str = "/new-releases";

/// The URL of the route that answers with a page of new release albums.
pub const NEW_RELEASES_ALBUMS_URL: &str = "/new-releases/albums";

/// DOM element ID for what holds the new release albums: their grid, or a
/// message saying why there are none.
pub const NEW_RELEASES_ID: &str = "new-releases";

/// How many new release albums each page of the grid loads.
pub const NEW_RELEASES_PAGE_SIZE: u32 = 50;

/// The music services the new releases page can show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewReleaseSources {
    /// The services that list new releases and are signed in.
    pub signed_in: Vec<ApiSource>,
    /// The services that list new releases but aren't signed in.
    pub signed_out: Vec<ApiSource>,
}

/// The URL of the new releases page showing `source`.
#[must_use]
pub fn new_releases_url(source: &ApiSource) -> String {
    format!("{NEW_RELEASES_URL}?source={source}")
}

/// The URL of the page of `source`'s new release albums at `offset`, of at
/// most `limit` albums, with covers `size` wide.
#[must_use]
pub fn new_releases_albums_url(source: &ApiSource, offset: u32, limit: u32, size: u16) -> String {
    format!("{NEW_RELEASES_ALBUMS_URL}?source={source}&offset={offset}&limit={limit}&size={size}")
}

/// Renders the new releases page.
#[must_use]
pub fn new_releases(
    state: &State,
    sources: &NewReleaseSources,
    selected: Option<&ApiSource>,
) -> Containers {
    page(state, &new_releases_content(sources, selected))
}

/// Renders the new releases of `selected`, or of the first signed-in
/// service, with a tab for each signed-in service.
#[must_use]
pub fn new_releases_content(
    sources: &NewReleaseSources,
    selected: Option<&ApiSource>,
) -> Containers {
    let selected = selected
        .filter(|source| sources.signed_in.contains(source))
        .or_else(|| sources.signed_in.first());
    let size = crate::ALBUM_ART_SIZE;

    container! {
        div background=(DARK_BACKGROUND) padding-x=30 padding-y=15 gap=10 {
            h1 { "New Releases" }
            @if let Some(selected) = selected {
                div direction=row gap=5 {
                    @for source in &sources.signed_in {
                        (tab_link(
                            &new_releases_url(source),
                            &source.to_string_display(),
                            source == selected,
                        ))
                    }
                }
            } @else {
                (sign_in_message(&sources.signed_out))
            }
        }
        @if let Some(selected) = selected {
            div
                id=(NEW_RELEASES_ID)
                hx-get=(new_releases_albums_url(selected, 0, NEW_RELEASES_PAGE_SIZE, size))
                hx-trigger="load"
                hx-swap="children"
            {
                (album_cards_grid(size, &album_placeholders(size)))
            }
        }
    }
}

/// Names `names` as alternatives, like "Tidal, Qobuz or Deezer".
fn or_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [name] => name.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// Renders what to do when no service that lists new releases is signed in:
/// sign in to one of the services that list them, named as the server names
/// them (a service without new releases, like a video source, isn't one).
fn sign_in_message(signed_out: &[ApiSource]) -> Containers {
    let names = signed_out
        .iter()
        .map(ApiSource::to_string_display)
        .collect::<Vec<_>>();

    container! {
        div direction=row gap=5 color=#888 {
            @if names.is_empty() {
                "None of your services list new releases."
            } @else {
                (format!("Sign in to {} in", or_list(&names)))
                anchor href="/settings" color=#8af { "Settings" }
                "to see new releases."
            }
        }
    }
}

/// Renders a page of `source`'s new release albums, followed by a button
/// that loads the next page once revealed, while there are more.
///
/// The first page brings the grid the later pages join, so a message in
/// place of the albums spans the page instead of one grid cell.
#[must_use]
pub fn new_releases_albums(
    host: &str,
    source: &ApiSource,
    albums: &Page<ApiAlbum>,
    size: u16,
) -> Containers {
    if albums.offset() == 0 && albums.is_empty() && !albums.has_more() {
        return new_releases_message(&format!(
            "{} has no new releases right now.",
            source.to_string_display()
        ));
    }

    let cards = album_cards_page(host, albums, size, None, |offset, limit| {
        new_releases_albums_url(source, offset, limit, size)
    });

    if albums.offset() == 0 {
        album_cards_grid(size, &cards)
    } else {
        cards
    }
}

/// Renders a message in place of the new release albums, like why they
/// couldn't load.
#[must_use]
pub fn new_releases_message(message: &str) -> Containers {
    container! {
        div padding-x=30 padding-y=15 color=#888 { (message) }
    }
}

#[cfg(test)]
mod tests {
    use hyperchad::transformer::{Number, models::LayoutOverflow};

    use super::*;

    fn render(containers: &Containers) -> String {
        containers.iter().map(ToString::to_string).collect()
    }

    fn sources(signed_in: &[&ApiSource], signed_out: &[&ApiSource]) -> NewReleaseSources {
        NewReleaseSources {
            signed_in: signed_in.iter().copied().cloned().collect(),
            signed_out: signed_out.iter().copied().cloned().collect(),
        }
    }

    #[test_log::test]
    fn without_a_signed_in_service_it_says_where_to_sign_in() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let qobuz = ApiSource::register("Qobuz", "Qobuz");

        let html = render(&new_releases_content(
            &sources(&[], &[&tidal, &qobuz]),
            None,
        ));

        assert!(html.contains("Sign in to Tidal or Qobuz in"), "{html}");
        assert!(html.contains("href=\"/settings\""), "{html}");
        assert!(!html.contains(NEW_RELEASES_ALBUMS_URL), "{html}");
    }

    #[test_log::test]
    fn without_any_service_that_lists_them_it_says_so() {
        let html = render(&new_releases_content(&sources(&[], &[]), None));

        assert!(
            html.contains("None of your services list new releases."),
            "{html}"
        );
    }

    #[test_log::test]
    fn the_services_to_sign_in_to_are_named_as_alternatives() {
        let names = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(or_list(&names(&[])), "");
        assert_eq!(or_list(&names(&["Tidal"])), "Tidal");
        assert_eq!(or_list(&names(&["Tidal", "Qobuz"])), "Tidal or Qobuz");
        assert_eq!(
            or_list(&names(&["Tidal", "Qobuz", "Deezer"])),
            "Tidal, Qobuz or Deezer"
        );

        let deezer = ApiSource::register("Deezer", "Deezer");
        let html = render(&new_releases_content(&sources(&[], &[&deezer]), None));
        assert!(html.contains("Sign in to Deezer in"), "{html}");
    }

    #[test_log::test]
    fn it_shows_the_first_signed_in_service_with_a_tab_for_each() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let qobuz = ApiSource::register("Qobuz", "Qobuz");

        let html = render(&new_releases_content(
            &sources(&[&qobuz, &tidal], &[]),
            None,
        ));

        assert!(html.contains(&new_releases_url(&qobuz)), "{html}");
        assert!(html.contains(&new_releases_url(&tidal)), "{html}");
        let first_page =
            new_releases_albums_url(&qobuz, 0, NEW_RELEASES_PAGE_SIZE, crate::ALBUM_ART_SIZE);
        assert!(html.contains(&first_page.replace('&', "&amp;")), "{html}");
    }

    #[test_log::test]
    fn it_shows_the_chosen_signed_in_service() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let qobuz = ApiSource::register("Qobuz", "Qobuz");

        let html = render(&new_releases_content(
            &sources(&[&qobuz, &tidal], &[]),
            Some(&tidal),
        ));

        let first_page =
            new_releases_albums_url(&tidal, 0, NEW_RELEASES_PAGE_SIZE, crate::ALBUM_ART_SIZE);
        assert!(html.contains(&first_page.replace('&', "&amp;")), "{html}");
    }

    #[test_log::test]
    fn a_page_with_more_loads_the_next_once_revealed() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let albums = Page::WithTotal {
            items: vec![ApiAlbum {
                title: "New Album".into(),
                api_source: tidal.clone(),
                ..ApiAlbum::default()
            }],
            offset: 0,
            limit: 1,
            total: 3,
        };

        let html = render(&new_releases_albums("http://host", &tidal, &albums, 100));

        assert!(html.contains("New Album"), "{html}");
        let next = new_releases_albums_url(&tidal, 1, 1, 100).replace('&', "&amp;");
        assert!(html.contains(&next), "{html}");
    }

    #[test_log::test]
    fn the_first_page_brings_the_grid_and_later_pages_join_it() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let page = |offset| Page::WithTotal {
            items: vec![ApiAlbum {
                title: "New Album".into(),
                api_source: tidal.clone(),
                ..ApiAlbum::default()
            }],
            offset,
            limit: 1,
            total: 3,
        };

        let first = new_releases_albums("http://host", &tidal, &page(0), 100);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].overflow_x, LayoutOverflow::Wrap { grid: true });
        assert_eq!(first[0].grid_cell_size, Some(Number::from(100)));

        let later = new_releases_albums("http://host", &tidal, &page(1), 100);
        assert!(
            later
                .iter()
                .all(|x| x.overflow_x != LayoutOverflow::Wrap { grid: true }),
            "{}",
            render(&later)
        );
        assert!(render(&later).contains("New Album"));
    }

    #[test_log::test]
    fn an_empty_first_page_says_there_are_none() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let albums = Page::WithTotal {
            items: vec![],
            offset: 0,
            limit: 50,
            total: 0,
        };

        let html = render(&new_releases_albums("http://host", &tidal, &albums, 100));

        assert!(
            html.contains("Tidal has no new releases right now."),
            "{html}"
        );
    }
}
