//! Hidden artists, albums and tracks.
//!
//! Hiding leaves a library item out of the library's listings, search and
//! shuffle without deleting it; hiding an artist or album hides what it
//! holds too. Menus hide and unhide items, and the hidden items page, linked
//! from the settings, lists them and unhides them.

#![allow(clippy::module_name_repetitions)]

use std::collections::BTreeSet;

use hyperchad::template::{Containers, container};
use moosicbox_library_models::{HiddenKind, api::ApiHiddenItems};
use moosicbox_music_models::{ApiSource, id::Id};

use crate::{albums, artists, back_link, page, state::State};

/// DOM element ID for the hidden items page content.
pub const HIDDEN_ID: &str = "hidden-items";

/// The route of the hidden items page.
pub const HIDDEN_ROUTE: &str = "/hidden";

const COVER_SIZE: u16 = 40;

/// The URL of the route that hides (`POST`) or unhides (`DELETE`) the item
/// of `kind` with `id`.
#[must_use]
pub fn hidden_item_url(kind: HiddenKind, id: &Id) -> String {
    format!(
        "{HIDDEN_ROUTE}?kind={kind}&id={}",
        albums::encode_query_value(&id.to_string()),
    )
}

/// Which library items are hidden themselves.
#[derive(Debug, Clone, Default)]
pub struct HiddenItems(BTreeSet<(HiddenKind, String)>);

impl HiddenItems {
    /// The set of the hidden `items`.
    #[must_use]
    pub fn new(items: &ApiHiddenItems) -> Self {
        let artists = items
            .artists
            .iter()
            .map(|x| Self::key(HiddenKind::Artist, &x.artist_id));
        let albums = items
            .albums
            .iter()
            .map(|x| Self::key(HiddenKind::Album, &x.album_id));
        let tracks = items
            .tracks
            .iter()
            .map(|x| Self::key(HiddenKind::Track, &x.track_id));

        Self(artists.chain(albums).chain(tracks).collect())
    }

    /// Whether the item of `kind` with `id` is hidden.
    #[must_use]
    pub fn contains(&self, kind: HiddenKind, id: &Id) -> bool {
        self.0.contains(&Self::key(kind, id))
    }

    fn key(kind: HiddenKind, id: &Id) -> (HiddenKind, String) {
        (kind, id.to_string())
    }
}

/// Whether items from `source` can be hidden: only the library's can.
#[must_use]
pub fn can_hide(source: &ApiSource) -> bool {
    source.is_library()
}

/// The listing that unhides an item from its card there, which answers
/// with the card shown again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnhideFrom {
    /// The albums page, with album cards `size` wide.
    Albums {
        /// Width of the album cards.
        size: u16,
    },
    /// The artists page.
    Artists,
}

impl UnhideFrom {
    /// The query that tells the hidden route which listing unhid the item.
    fn query(self) -> String {
        match self {
            Self::Albums { size } => format!("from=albums&size={size}"),
            Self::Artists => "from=artists".to_string(),
        }
    }
}

/// The element ID of the card of the item of `kind` with `id` in a listing
/// that shows hidden items.
#[must_use]
pub fn card_id(kind: HiddenKind, id: &Id) -> String {
    format!("hidden-{}-{id}", kind.as_ref().to_lowercase())
}

/// Renders the `card` of an item of `kind` with `id` in a listing that
/// shows hidden items.
///
/// A hidden item's card is dimmed, with a button that unhides it, which
/// answers with [`shown_card`] in its place. When the item isn't hidden but
/// what holds it is, like the artist of an album, the card is dimmed and
/// says what's hidden.
#[must_use]
pub fn listed_card(
    kind: HiddenKind,
    id: &Id,
    card: &Containers,
    hidden: &HiddenItems,
    holder_hidden: Option<&str>,
    from: UnhideFrom,
) -> Containers {
    if hidden.contains(kind, id) {
        let url = format!("{}&{}", hidden_item_url(kind, id), from.query());
        dimmed_card(&card_id(kind, id), card, &undo_button("Unhide", &url))
    } else if let Some(holder) = holder_hidden {
        dimmed_card(
            &card_id(kind, id),
            card,
            &container! { div color=#888 { (holder) " hidden" } },
        )
    } else {
        shown_card(kind, id, card)
    }
}

/// Renders the `card` of an item that's shown, in a listing that shows
/// hidden items.
#[must_use]
pub fn shown_card(kind: HiddenKind, id: &Id, card: &Containers) -> Containers {
    container! {
        div id=(card_id(kind, id)) { (card) }
    }
}

/// Renders `card` dimmed, with `note` under it.
fn dimmed_card(id: &str, card: &Containers, note: &Containers) -> Containers {
    container! {
        div id=(id) gap=5 align-items=center {
            div opacity=0.5 { (card) }
            (note)
        }
    }
}

/// Renders the hidden items page.
#[must_use]
pub fn hidden_page(
    state: &State,
    host: &str,
    items: &ApiHiddenItems,
    excluded_files: &[String],
) -> Containers {
    page(state, &hidden_content(host, items, excluded_files))
}

/// Renders the hidden artists, albums and tracks, and the removed files.
///
/// Each hidden item has a way to unhide it, and each music file removed from
/// the library, which scans leave out, a way to let it back in. The routes
/// that do either answer with this again.
#[must_use]
pub fn hidden_content(host: &str, items: &ApiHiddenItems, excluded_files: &[String]) -> Containers {
    let unhide = |kind, id: &Id| format!("{}&from=hidden", hidden_item_url(kind, id));
    let nothing_hidden =
        items.artists.is_empty() && items.albums.is_empty() && items.tracks.is_empty();

    container! {
        div id=(HIDDEN_ID) padding-x=30 padding-y=15 gap=15 {
            (back_link("/settings", "Settings"))
            h1 { "Hidden" }
            div color=#aaa {
                "Hidden artists, albums and tracks stay out of your library, search and shuffle. Hiding an artist or album hides everything on it."
            }
            @if nothing_hidden {
                div color=#888 { "Nothing is hidden. Hide something from its menu." }
            }
            @if !items.artists.is_empty() {
                (section("Artists", &container! {
                    @for artist in &items.artists {
                        (item_row(
                            &artists::artist_cover_img(host, artist, COVER_SIZE),
                            &artists::artist_source_page_url(&artist.artist_id.to_string(), &artist.api_source),
                            &artist.title,
                            "Artist",
                            &unhide(HiddenKind::Artist, &artist.artist_id),
                        ))
                    }
                }))
            }
            @if !items.albums.is_empty() {
                (section("Albums", &container! {
                    @for album in &items.albums {
                        (item_row(
                            &albums::album_cover_img_from_album(host, album, COVER_SIZE),
                            &albums::album_page_url(&album.album_id.to_string(), false, Some(&album.api_source), None, None, None),
                            &album.title,
                            &album.artist,
                            &unhide(HiddenKind::Album, &album.album_id),
                        ))
                    }
                }))
            }
            @if !items.tracks.is_empty() {
                (section("Tracks", &container! {
                    @for track in &items.tracks {
                        (item_row(
                            &albums::album_cover_img_from_track(host, track, COVER_SIZE),
                            &albums::album_page_url(&track.album_id.to_string(), false, Some(&track.api_source), None, None, None),
                            &track.title,
                            &format!("{} - {}", track.artist, track.album),
                            &unhide(HiddenKind::Track, &track.track_id),
                        ))
                    }
                }))
            }
            (crate::removal::excluded_files(excluded_files))
        }
    }
}

/// Renders a titled list of the page's items.
pub(crate) fn section(title: &str, rows: &Containers) -> Containers {
    container! {
        section gap=5 {
            h2 { (title) }
            (rows)
        }
    }
}

/// Renders a hidden item: its `cover`, its `title` and `subtitle` linking to
/// `href`, and a button that unhides it with a `DELETE` to `unhide_url`.
fn item_row(
    cover: &Containers,
    href: &str,
    title: &str,
    subtitle: &str,
    unhide_url: &str,
) -> Containers {
    container! {
        div direction=row gap=10 align-items=center {
            anchor href=(href) direction=row gap=10 align-items=center flex=1 {
                div width=(COVER_SIZE) height=(COVER_SIZE) { (cover) }
                div flex=1 gap=3 {
                    div { (title) }
                    div color=#888 { (subtitle) }
                }
            }
            (undo_button("Unhide", unhide_url))
        }
    }
}

/// Renders a button labelled `label` that undoes something with a `DELETE`
/// to `url`, like unhiding an item or letting a removed file back in.
pub(crate) fn undo_button(label: &str, url: &str) -> Containers {
    container! {
        button
            hx-delete=(url)
            border-radius=5
            background=#26292b
            border="1, #3a3d40"
            padding-x=10
            padding-y=5
        {
            (label)
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::api::{ApiAlbum, ApiArtist, ApiTrack};

    use super::*;

    fn render(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn items() -> ApiHiddenItems {
        ApiHiddenItems {
            artists: vec![ApiArtist {
                artist_id: Id::Number(1),
                title: "Band".into(),
                api_source: ApiSource::library(),
                ..ApiArtist::default()
            }],
            albums: vec![ApiAlbum {
                album_id: Id::Number(2),
                title: "Record".into(),
                artist: "Singer".into(),
                api_source: ApiSource::library(),
                ..ApiAlbum::default()
            }],
            tracks: vec![ApiTrack {
                track_id: Id::Number(3),
                title: "Song".into(),
                api_source: ApiSource::library(),
                ..ApiTrack::default()
            }],
        }
    }

    #[test_log::test]
    fn test_hidden_items_know_their_kind() {
        let hidden = HiddenItems::new(&items());

        assert!(hidden.contains(HiddenKind::Artist, &Id::Number(1)));
        assert!(hidden.contains(HiddenKind::Album, &Id::Number(2)));
        assert!(hidden.contains(HiddenKind::Track, &Id::Number(3)));
        assert!(!hidden.contains(HiddenKind::Track, &Id::Number(1)));
    }

    #[test_log::test]
    fn test_the_hidden_page_unhides_each_item() {
        let html = render(&hidden_content("http://host", &items(), &[]));

        for title in ["Band", "Record", "Song"] {
            assert!(html.contains(title), "missing {title}");
        }
        for (kind, id) in [("ARTIST", 1), ("ALBUM", 2), ("TRACK", 3)] {
            let url = format!("/hidden?kind={kind}&amp;id={id}&amp;from=hidden");
            assert!(html.contains(&url), "missing {url}");
        }
        assert!(!html.contains("Nothing is hidden"));
    }

    #[test_log::test]
    fn test_the_hidden_page_says_when_nothing_is_hidden() {
        let html = render(&hidden_content(
            "http://host",
            &ApiHiddenItems::default(),
            &[],
        ));

        assert!(html.contains("Nothing is hidden"));
        assert!(!html.contains("Unhide"));
    }
}
