//! Album display and navigation components.
//!
//! This module provides UI templates for rendering album lists, album detail pages,
//! and album cover artwork.

#![allow(clippy::module_name_repetitions)]

use std::slice;

use hyperchad::{
    actions::Key,
    template::{Containers, container},
    transformer::models::{ImageLoading, LayoutOverflow, Visibility},
};
use moosicbox_library_models::HiddenKind;
use moosicbox_menu_models::api::ApiAlbumVersion;
use moosicbox_music_models::{
    AlbumSort, AlbumVersionQuality, ApiSource, TrackApiSource,
    api::{ApiAlbum, ApiTrack},
    id::Id,
};
use moosicbox_paging::Page;

use crate::{
    Action, DARK_BACKGROUND, OnClick, action_button,
    artists::artist_page_url,
    formatting::{
        AlbumVersionQualityFormat as _, TimeFormat as _, display_album_version_qualities,
        format_date_string, tracks_summary,
    },
    hidden::{self, HiddenItems, UnhideFrom},
    menus, page,
    playlists::{LikedItems, like_button},
    public_img,
    state::State,
};

/// Constructs a URL for an album cover image.
///
/// Returns a placeholder image URL if the album does not contain cover art.
#[must_use]
pub fn album_cover_url(
    host: &str,
    album_id: &Id,
    source: &ApiSource,
    contains_cover: bool,
    width: u16,
    height: u16,
) -> String {
    if contains_cover {
        format!(
            "{host}/files/albums/{album_id}/{width}x{height}?{}&source={source}",
            crate::server::files_query(),
        )
    } else {
        public_img!("album.svg").to_string()
    }
}

/// Constructs a URL for an album cover image from an `ApiAlbum`.
#[must_use]
pub fn album_cover_url_from_album(host: &str, album: &ApiAlbum, width: u16, height: u16) -> String {
    album_cover_url(
        host,
        &album.album_id,
        &album.api_source,
        album.contains_cover,
        width,
        height,
    )
}

/// Constructs a URL for an album cover image from an `ApiTrack`.
#[must_use]
pub fn album_cover_url_from_track(host: &str, track: &ApiTrack, width: u16, height: u16) -> String {
    album_cover_url(
        host,
        &track.album_id,
        &track.api_source,
        track.contains_cover,
        width,
        height,
    )
}

/// Renders an album's cover `size` pixels wide from an `ApiAlbum`, sized for
/// the screen's pixel density. See [`crate::cover_img`].
#[must_use]
pub fn album_cover_img_from_album(host: &str, album: &ApiAlbum, size: u16) -> Containers {
    crate::cover_img(
        size,
        album
            .contains_cover
            .then_some(|pixels| album_cover_url_from_album(host, album, pixels, pixels)),
    )
}

/// Renders a track's album cover `size` pixels wide from an `ApiTrack`, sized
/// for the screen's pixel density. See [`crate::cover_img`].
#[must_use]
pub fn album_cover_img_from_track(host: &str, track: &ApiTrack, size: u16) -> Containers {
    crate::cover_img(
        size,
        track
            .contains_cover
            .then_some(|pixels| album_cover_url_from_track(host, track, pixels, pixels)),
    )
}

/// Renders a loading placeholder for an album page.
///
/// Shows a skeleton UI that will be replaced by the actual album content via `HyperChad`.
#[must_use]
pub fn album_page_immediate(
    album_id: &str,
    source: Option<&ApiSource>,
    version_source: Option<&TrackApiSource>,
    sample_rate: Option<u32>,
    bit_depth: Option<u8>,
) -> Containers {
    let path = album_page_url(
        album_id,
        true,
        source,
        version_source,
        sample_rate,
        bit_depth,
    );
    container! {
        div
            hx-get=(path)
            hx-trigger="load"
            padding-x=calc(min(60, 5%))
            padding-y=20
        {
            div direction=row {
                @let size = crate::ALBUM_ART_SIZE;
                div width=(size) height=(size + 30) {
                    image loading=(ImageLoading::Lazy) src=(public_img!("album.svg")) width=(size) height=(size);
                }
                div flex=1 {
                    h1 { "loading..." }
                    h2 { "loading..." }
                }
            }
            div {
                table {
                    thead {
                        tr {
                            th { "#" }
                            th { "Title" }
                            th { "Artist" }
                            th { "Time" }
                        }
                    }
                    tbody {
                        tr {
                            td { "loading..." }
                            td { "loading..." }
                            td { anchor { "loading..." } }
                            td { "loading..." }
                        }
                    }
                }
            }
        }
    }
}

/// Renders the full album detail page content.
///
/// Displays album information, cover art, version selector, and track listing.
#[allow(clippy::too_many_lines)]
#[must_use]
pub fn album_page_content(
    state: &State,
    album: &ApiAlbum,
    versions: &[ApiAlbumVersion],
    selected_version: Option<&ApiAlbumVersion>,
    liked: &LikedItems,
) -> Containers {
    fn same_version(a: &AlbumVersionQuality, b: &AlbumVersionQuality) -> bool {
        a.source == b.source && a.sample_rate == b.sample_rate && a.bit_depth == b.bit_depth
    }

    let Some(connection) = &state.connection else {
        return container! {};
    };
    let host = &connection.api_url;

    let selected_version = versions
        .iter()
        .find(|x| selected_version.is_some_and(|v| same_version(&(*x).into(), &v.into())))
        .or_else(|| versions.first());

    let size = crate::ALBUM_ART_SIZE;
    let cover = container! {
        button width=(size) fx-click=fx { element_by_id(ARTWORK_PREVIEW_ID).show() } {
            (album_cover_img_from_album(host, &album, size))
        }
    };
    let details = container! {
        h1 direction=row gap=8 align-items=center {
            (album.title)
            (explicit_badge(album.explicit, 20))
        }
        anchor href={"/artists?artistId="(album.artist_id)"&source="(album.api_source)} font-size=18 font-weight=600 {
            (album.artist)
        }
        @if let Some(date_released) = &album.date_released{
            div color=(crate::MUTED_TEXT) margin-top=4 { (format_date_string(date_released, "%B %d, %Y")) }
        }
        @if let Some(version) = selected_version {
            div color=(crate::MUTED_TEXT) { (tracks_summary(
                version.tracks.len(),
                version.tracks.iter().map(|track| track.duration).sum(),
            )) }
        }
        div direction=row gap=5 padding-top=5 {
            @for version in versions.iter().map(AlbumVersionQuality::from) {
                @let selected = selected_version.is_some_and(|x| same_version(&version, &x.into()));
                anchor
                    href=(
                        album_page_url(
                            &album.album_id.to_string(),
                            false,
                            Some(&album.api_source),
                            Some(&version.source),
                            version.sample_rate,
                            version.bit_depth,
                        )
                    )
                    padding-x=8
                    padding-y=4
                    border-radius=5
                    background=[selected.then_some("#333")]
                {
                    (version.into_formatted())
                }
            }
        }
    };
    let actions = container! {
        @let album_id = &album.album_id;
        @let api_source = &album.api_source;
        @let version_source = selected_version.map(|x| x.source.clone());
        @let sample_rate = selected_version.and_then(|x| x.sample_rate);
        @let bit_depth = selected_version.and_then(|x| x.bit_depth);
        (action_button("Play", public_img!("play-button.svg"), Action::PlayAlbum {
            album_id: album_id.clone(),
            api_source: api_source.clone(),
            version_source: version_source.clone(),
            sample_rate,
            bit_depth,
        }))
        (action_button("Play next", public_img!("next-button.svg"), Action::PlayAlbumNext {
            album_id: album_id.clone(),
            api_source: api_source.clone(),
            version_source: version_source.clone(),
            sample_rate,
            bit_depth,
        }))
        (action_button("Add to queue", public_img!("playlist.svg"), Action::AddAlbumToQueue {
            album_id: album_id.clone(),
            api_source: api_source.clone(),
            version_source,
            sample_rate,
            bit_depth,
        }))
        (action_button("Add to playlist", public_img!("plus.svg"), OnClick::Get(format!(
            "/playlists/add?source={api_source}&albumId={}",
            encode_query_value(&album_id.to_string()),
        ))))
        @if api_source.is_library() {
            (action_button("Send to…", public_img!("download.svg"), OnClick::Get(format!(
                "/albums/transfer?albumId={}",
                encode_query_value(&album_id.to_string()),
            ))))
        }
        @if let Some(selected) = selected_version {
            @let source = &selected.source;

            @if let TrackApiSource::Api(api_source) = source {
                @let album_id = album.album_sources
                    .iter()
                    .find(|x| &x.source == api_source)
                    .map(|x| x.id.clone());

                @if let Some(album_id) = album_id {
                    button
                        direction=row
                        min-width=110
                        padding-x=16
                        height=38
                        background=#fff
                        color=#000
                        border-radius=5
                        justify-content=center
                        align-items=center
                        gap=8
                        hx-post={
                            "/download"
                                "?source="(api_source)
                                "&albumId="(album_id)
                        }
                    {
                        "Download"
                    }

                    @let in_library = album.album_sources.iter().any(|x| x.source.is_library());
                    (library_button(api_source, &album_id.to_string(), in_library))
                }
            }
        }
    };
    let list = selected_version.map_or_else(Vec::new, |version| {
        media_table(
            "Artist",
            &album_page_tracks_table_body_from_state(state, version, liked),
        )
    });

    let mut markup = artwork_preview(host, album);
    markup.extend(album_layout(
        &crate::back_link("/albums", "Albums"),
        &cover,
        &details,
        &actions,
        &list,
    ));
    markup
}

/// Lays out a page about a list of things that play, like an album or a
/// video playlist: the `back` link, the `cover` beside the `details`, a row
/// of `actions`, then the `list` (see [`media_table`]).
#[must_use]
pub fn album_layout(
    back: &Containers,
    cover: &Containers,
    details: &Containers,
    actions: &Containers,
    list: &Containers,
) -> Containers {
    container! {
        div padding-x=calc(min(60, 5%)) padding-y=20 gap=10 {
            (back)
            div direction=row gap=15 {
                (cover)
                div flex=1 {
                    (details)
                }
            }
            div direction=row padding-y=20 gap=8 overflow-x=(LayoutOverflow::default()) {
                (actions)
            }
            (list)
        }
    }
}

/// Renders the table of an album's tracks: the number, the title, the
/// `creator` (the artist), the time and the actions, over the rows of
/// `body`.
#[must_use]
pub fn media_table(creator: &str, body: &Containers) -> Containers {
    media_table_with_columns(&["#", "Title", creator, "Time", ""], body)
}

/// Renders a table of tracks or videos headed by `columns` (an empty one,
/// like the actions', has no heading), over the rows of `body`: like an
/// album's, with whatever columns the items have.
#[must_use]
pub fn media_table_with_columns(columns: &[&str], body: &Containers) -> Containers {
    container! {
        div overflow-x=auto {
            table width=100% {
                thead {
                    tr {
                        @for column in columns {
                            @if column.is_empty() {
                                th padding-x=10 height=50 {}
                            } @else {
                                th padding-x=10 height=50 text-align=start { (*column) }
                            }
                        }
                    }
                }
                tbody {
                    (body)
                }
            }
        }
    }
}

/// Renders the dialog that sends the library album `album_id` to another of
/// the saved servers, `servers`, by name.
#[must_use]
pub fn transfer_dialog(album_id: &str, servers: &[String]) -> Containers {
    crate::dialog(&container! {
        h2 { "Send this album to another server" }
        @if servers.is_empty() {
            div color=#888 { "Add another server under Settings to send albums to it." }
        }
        div gap=5 {
            @for server in servers {
                button
                    padding-x=10
                    padding-y=8
                    border-radius=5
                    background=#181818
                    hx-post=(format!(
                        "/albums/transfer?albumId={}&server={}",
                        encode_query_value(album_id),
                        encode_query_value(server),
                    ))
                {
                    (server)
                }
            }
        }
        div direction=row justify-content=end {
            (crate::dialog_button(crate::DialogChoice::Dismiss("Cancel")))
        }
    })
}

/// Renders the explicit-content badge, sized `size`, when `explicit`.
#[must_use]
pub fn explicit_badge(explicit: bool, size: u16) -> Containers {
    if !explicit {
        return container! {};
    }
    container! {
        image width=(size) height=(size) src=(public_img!("explicit.svg"));
    }
}

/// DOM element ID for the album page's full-size artwork.
pub const ARTWORK_PREVIEW_ID: &str = "album-artwork-preview";

/// Renders the album's artwork at full size over the page, hidden until the
/// cover is clicked. A click or Escape hides it again.
fn artwork_preview(host: &str, album: &ApiAlbum) -> Containers {
    container! {
        div
            id=(ARTWORK_PREVIEW_ID)
            visibility=hidden
            position=fixed
            top=0
            left=0
            width=100%
            height=100%
            align-items=center
            justify-content=center
            background=#000000d9
            fx-click=fx { element_by_id(ARTWORK_PREVIEW_ID).hide() }
            fx-global-key-down=fx {
                if get_event_value() == Key::Escape {
                    element_by_id(ARTWORK_PREVIEW_ID).hide();
                }
            }
        {
            image
                loading=(ImageLoading::Lazy)
                src=(album_cover_url_from_album(host, album, 1280, 1280))
                max-width=90%
                max-height=90%;
        }
    }
}

/// Renders the track list table body for an album version.
///
/// Returns semantic table rows for insertion into a `tbody`. Includes interactive
/// hover effects and playback controls for each track.
#[must_use]
pub fn album_page_tracks_table_body(
    version: &ApiAlbumVersion,
    track_id: Option<&Id>,
    liked: &LikedItems,
) -> Containers {
    container! {
        @for track in &version.tracks {
            @let current_track = track_id.is_some_and(|x| x == &track.track_id);
            tr
                border-radius=5
                data-track-id=(track.track_id)
                fx-context-menu=(menus::show_track_menu(track))
                fx-hover=fx {
                    set_background_self("#444");
                    set_visibility_child_class(Visibility::Hidden, "track-number");
                    set_visibility_child_class(Visibility::Hidden, "track-playing");
                    set_visibility_child_class(Visibility::Visible, "play-button");
                }
                fx-global-play-track=fx {
                    if get_event_value() == get_data_attr_value_self("track-id") {
                        set_background_self("#333");
                        set_visibility_child_class(Visibility::Hidden, "track-number");
                        set_visibility_child_class(Visibility::Hidden, "play-button");
                        set_visibility_child_class(Visibility::Visible, "track-playing");
                    } else {
                        remove_background_self();
                        set_visibility_child_class(Visibility::Hidden, "play-button");
                        set_visibility_child_class(Visibility::Hidden, "track-playing");
                        set_visibility_child_class(Visibility::Visible, "track-number");
                    }
                }
                background=[if current_track { Some("#333") } else { None }]
            {
                td padding-x=10 min-height=50 {
                    // One of these shows at a time, in the same place
                    div direction=row align-items=center {
                        span
                            .track-number
                            visibility=(if current_track { Visibility::Hidden } else { Visibility::Visible })
                        {
                            (track.number)
                        }
                        span
                            .track-playing
                            visibility=(if current_track { Visibility::Visible } else { Visibility::Hidden })
                        {
                            @let icon_size = 12;
                            image
                                width=(icon_size)
                                height=(icon_size)
                                src=(public_img!("audio-white.svg"));
                        }
                        button
                            .play-button
                            visibility=hidden
                            fx-click=(Action::PlayAlbumStartingAtTrackId {
                                album_id: track.album_id.clone(),
                                start_track_id: track.track_id.clone(),
                                api_source: track.api_source.clone(),
                                version_source: Some(version.source.clone()),
                                sample_rate: version.sample_rate,
                                bit_depth: version.bit_depth,
                            })
                        {
                            @let icon_size = 12;
                            image
                                width=(icon_size)
                                height=(icon_size)
                                src=(public_img!("play-button-white.svg"));
                        }
                    }
                }
                td padding-x=10 min-height=50 {
                    div direction=row gap=5 align-items=center {
                        (track.title)
                        (explicit_badge(track.explicit, 14))
                    }
                }
                td padding-x=10 min-height=50 {
                    anchor href={"/artists?artistId="(track.artist_id)"&source="(track.api_source)} { (track.artist) }
                }
                td padding-x=10 min-height=50 {
                    (track.duration.into_formatted())
                }
                td padding-x=10 min-height=50 {
                    (track_actions(track, liked.contains(track)))
                }
            }
        }
    }
}

/// Renders a track row's actions: play it next, add it to the queue, and
/// download it when it comes from a streaming service.
fn track_actions(track: &ApiTrack, liked: bool) -> Containers {
    let icon_size = 16;
    let queue = |next| Action::QueueTracks {
        track_ids: vec![track.track_id.clone()],
        api_source: track.api_source.clone(),
        next,
    };

    container! {
        div direction=row gap=10 justify-content=end {
            (like_button(track, liked))
            button width=(icon_size) height=(icon_size) fx-click=(queue(true)) {
                image width=(icon_size) height=(icon_size) src=(public_img!("next-button-white.svg"));
            }
            button width=(icon_size) height=(icon_size) fx-click=(queue(false)) {
                image width=(icon_size) height=(icon_size) src=(public_img!("plus-white.svg"));
            }
            button
                width=(icon_size)
                height=(icon_size)
                hx-get=(format!(
                    "/playlists/add?source={}&trackId={}",
                    track.api_source,
                    encode_query_value(&track.track_id.to_string()),
                ))
            {
                image width=(icon_size) height=(icon_size) src=(public_img!("playlist-white.svg"));
            }
            @if let TrackApiSource::Api(source) = &track.track_source {
                button
                    width=(icon_size)
                    height=(icon_size)
                    hx-post=(format!("/download?source={source}&trackId={}", track.track_id))
                {
                    image width=(icon_size) height=(icon_size) src=(public_img!("download-white.svg"));
                }
            }
            button width=(icon_size) height=(icon_size) fx-click=(menus::show_track_menu(track)) {
                image width=(icon_size) height=(icon_size) src=(public_img!("more-options-white.svg"));
            }
        }
    }
}

/// Renders the track list table body with current playback state.
///
/// Highlights the currently playing track if it belongs to this album.
#[must_use]
pub fn album_page_tracks_table_body_from_state(
    state: &State,
    version: &ApiAlbumVersion,
    liked: &LikedItems,
) -> Containers {
    if let Some(playback) = &state.player.playback {
        let track: Option<&ApiTrack> = playback.current_track();

        if let Some(track) = track {
            return album_page_tracks_table_body(version, Some(&track.track_id), liked);
        }
    }

    album_page_tracks_table_body(version, None, liked)
}

/// Renders a complete album page within the application layout.
#[must_use]
pub fn album(
    state: &State,
    album_id: &str,
    source: Option<&ApiSource>,
    version_source: Option<&TrackApiSource>,
    sample_rate: Option<u32>,
    bit_depth: Option<u8>,
) -> Containers {
    page(
        state,
        &album_page_immediate(album_id, source, version_source, sample_rate, bit_depth),
    )
}

/// Renders the initial album page using the shared demand-driven continuation.
///
/// With `hidden`, the albums page shows hidden albums, dimming the ones in it.
#[must_use]
pub fn albums_list_start(
    state: &State,
    albums: &Page<ApiAlbum>,
    filtered_sources: &[TrackApiSource],
    sort: AlbumSort,
    hidden: Option<&HiddenItems>,
    size: u16,
    search: &str,
) -> Containers {
    albums_list_page(state, albums, filtered_sources, sort, hidden, size, search)
}

/// Percent-encodes `value` for use in a URL query.
#[must_use]
pub fn encode_query_value(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    encoded
}

/// Renders one demand-driven album page.
///
/// Each revealed sentinel replaces itself with another page of cards and at most
/// one successor sentinel. Reveal-capable renderers schedule requests near the
/// viewport; off-screen pages do not eagerly load the remaining library. The
/// button also permits explicit keyboard/click retry after failure.
///
/// Empty pages with a continuation still advance by the server's page limit, or
/// one if that limit is zero. A successor is omitted only at the end of results
/// or when no larger offset can be represented.
///
/// With `hidden`, the page shows hidden albums, dimming the ones in it.
#[must_use]
pub fn albums_list_page(
    state: &State,
    albums: &Page<ApiAlbum>,
    filtered_sources: &[TrackApiSource],
    sort: AlbumSort,
    hidden: Option<&HiddenItems>,
    size: u16,
    search: &str,
) -> Containers {
    let Some(connection) = &state.connection else {
        return container! {};
    };
    let sources = encode_query_value(&filtered_sources_to_string(filtered_sources));
    let search = encode_query_value(search);

    album_cards_page(
        &connection.api_url,
        albums,
        size,
        hidden,
        |offset, limit| {
            format!(
                "/albums-list-start{}",
                build_query(
                    '?',
                    &[
                        ("offset", &offset.to_string()),
                        ("limit", &limit.to_string()),
                        ("size", &size.to_string()),
                        ("sources", &sources),
                        ("sort", &sort.to_string()),
                        ("hidden", show_hidden_value(hidden.is_some())),
                        ("search", &search),
                    ]
                ),
            )
        },
    )
}

/// The `hidden` query value of a listing that shows hidden items, or nothing
/// when it doesn't, which leaves the parameter out.
const fn show_hidden_value(show_hidden: bool) -> &'static str {
    if show_hidden { "true" } else { "" }
}

/// Renders a page of album cards for a demand-driven grid.
///
/// A button follows that replaces itself with the next page once revealed,
/// while there are more. `next` gives the URL of the page at an offset,
/// with a limit.
///
/// Empty pages with a continuation still advance by the page's limit, or
/// one if that limit is zero. The button is left out at the end of the
/// results, or when no larger offset can be represented.
///
/// With `hidden`, the grid shows hidden albums: see [`listed_album`].
#[must_use]
pub fn album_cards_page(
    host: &str,
    albums: &Page<ApiAlbum>,
    size: u16,
    hidden: Option<&HiddenItems>,
    next: impl FnOnce(u32, u32) -> String,
) -> Containers {
    let limit = albums.limit().clamp(1, 100);
    let offset = albums.offset().saturating_add(albums.limit().max(1));

    container! {
        @if let Some(hidden) = hidden {
            @for album in albums.iter() {
                (listed_album(host, album, size, hidden))
            }
        } @else {
            (show_albums(host, albums.iter(), size))
        }
        @if albums.has_more() && offset > albums.offset() {
            button
                width=(size.max(1))
                height=30
                hx-get=(next(offset, limit))
                hx-trigger="revealed"
                hx-swap="this"
            {
                "Auto-load more albums / retry"
            }
        }
    }
}

/// Renders the button that adds an API album to the library, or removes it.
///
/// The library route answers with this button in its new state, so it
/// toggles in place.
#[must_use]
pub fn library_button(api_source: &ApiSource, album_id: &str, in_library: bool) -> Containers {
    let url = format!("/library?source={api_source}&albumId={album_id}");

    container! {
        @if in_library {
            button
                direction=row
                min-width=110
                padding-x=16
                height=38
                background=#fff
                color=#000
                border-radius=5
                justify-content=center
                align-items=center
                gap=8
                hx-delete=(url)
            {
                "Remove from Library"
            }
        } @else {
            button
                direction=row
                min-width=110
                padding-x=16
                height=38
                background=#fff
                color=#000
                border-radius=5
                justify-content=center
                align-items=center
                gap=8
                hx-post=(url)
            {
                "Add to Library"
            }
        }
    }
}

/// An album card's last line: its year and qualities, such as
/// "2017 · FLAC 44.1 kHz 16-bit (+2)".
fn album_card_meta(album: &ApiAlbum) -> String {
    let year = album
        .date_released
        .as_deref()
        .map(|date| format_date_string(date, "%Y"));
    let qualities = display_album_version_qualities(album.versions.iter().cloned(), Some(25));

    year.into_iter()
        .chain(Some(qualities).filter(|qualities| !qualities.is_empty()))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Renders a single album card with cover art and optional details.
///
/// Can include playback controls and album metadata based on flags.
#[allow(clippy::too_many_lines)]
#[must_use]
pub fn album_display(
    host: &str,
    album: &ApiAlbum,
    size: u16,
    show_details: bool,
    show_media_controls: bool,
) -> Containers {
    let album_page_url = album_page_url(
        &album.album_id.to_string(),
        false,
        Some(&album.api_source),
        None,
        None,
        None,
    );

    let details = if show_details {
        let artist_page_url = format!(
            "{}&source={}",
            artist_page_url(&album.artist_id.to_string()),
            album.api_source,
        );

        container! {
            div gap=2 margin-top=4 white-space=(hyperchad::transformer::models::WhiteSpace::Normal) {
                anchor href=(album_page_url) direction=row gap=5 align-items=center font-weight=600 {
                    (album.title)
                    (explicit_badge(album.explicit, 14))
                }
                anchor href=(artist_page_url) color=(crate::MUTED_TEXT) { (album.artist) }
                div color=(crate::MUTED_TEXT) font-size=12 { (album_card_meta(album)) }
            }
        }
    } else {
        container! {}
    };

    let album_cover = album_cover_img_from_album(host, album, size);
    let album_cover = if show_media_controls {
        crate::cover_with_controls(
            size,
            &album_cover,
            Action::PlayAlbum {
                album_id: album.album_id.clone(),
                api_source: album.api_source.clone(),
                version_source: None,
                sample_rate: None,
                bit_depth: None,
            },
            menus::show_album_menu(album),
        )
    } else {
        album_cover
    };

    container! {
        div width=(size) gap=5 fx-context-menu=(menus::show_album_menu(album)) {
            anchor href=(album_page_url) width=(size) {
                (album_cover)
            }
            (details)
        }
    }
}

/// Converts a list of track API sources to a comma-separated string.
fn filtered_sources_to_string(filtered_sources: &[TrackApiSource]) -> String {
    filtered_sources
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Builds a URL query string from key-value pairs.
///
/// Skips empty values and formats the result as a proper URL query string.
fn build_query(start: char, values: &[(&str, &str)]) -> String {
    let mut query = String::new();

    for (key, value) in values {
        if value.is_empty() {
            continue;
        }
        if query.is_empty() {
            query.push(start);
        } else {
            query.push('&');
        }

        query.push_str(key);
        query.push('=');
        query.push_str(value);
    }

    query
}

/// Constructs a URL for the albums page with filters and sort order, showing
/// hidden albums too with `show_hidden`.
#[must_use]
pub fn albums_page_url(
    filtered_sources: &[TrackApiSource],
    sort: AlbumSort,
    show_hidden: bool,
) -> String {
    format!(
        "/albums{}",
        build_query(
            '?',
            &[
                ("sort", &sort.to_string()),
                ("sources", &filtered_sources_to_string(filtered_sources)),
                ("hidden", show_hidden_value(show_hidden)),
            ]
        )
    )
}

/// Constructs a URL for a specific album page with version parameters.
#[must_use]
pub fn album_page_url(
    album_id: &str,
    full: bool,
    api_source: Option<&ApiSource>,
    version_source: Option<&TrackApiSource>,
    sample_rate: Option<u32>,
    bit_depth: Option<u8>,
) -> String {
    format!(
        "/albums?albumId={album_id}{}{}{}{}{}",
        if full { "&full=true" } else { "" },
        api_source.map_or_else(String::new, |x| format!("&source={x}")),
        version_source.map_or_else(String::new, |x| format!("&versionSource={x}")),
        sample_rate.map_or_else(String::new, |x| format!("&sampleRate={x}")),
        bit_depth.map_or_else(String::new, |x| format!("&bitDepth={x}")),
    )
}

/// Renders a collection of album cards.
///
/// Displays albums with details and media controls enabled.
#[must_use]
pub fn show_albums<'a>(
    host: &str,
    albums: impl Iterator<Item = &'a ApiAlbum>,
    size: u16,
) -> Containers {
    container! {
        @for album in albums {
            (album_display(host, album, size, true, true))
        }
    }
}

/// Renders an album card in a grid that shows hidden albums. A hidden album
/// is dimmed with a button that unhides it, and an album whose artist is
/// hidden is dimmed and says so.
#[must_use]
pub fn listed_album(host: &str, album: &ApiAlbum, size: u16, hidden: &HiddenItems) -> Containers {
    let card = album_display(host, album, size, true, true);
    if !hidden::can_hide(&album.api_source) {
        return card;
    }

    hidden::listed_card(
        HiddenKind::Album,
        &album.album_id,
        &card,
        hidden,
        hidden
            .contains(HiddenKind::Artist, &album.artist_id)
            .then_some("Artist"),
        UnhideFrom::Albums { size },
    )
}

/// Renders the albums of recently played tracks, most recent first, each
/// album once.
#[must_use]
pub fn show_played_albums<'a>(
    host: &str,
    tracks: impl Iterator<Item = &'a ApiTrack>,
    size: u16,
    max: usize,
) -> Containers {
    let mut seen = std::collections::BTreeSet::new();
    let albums = tracks
        .filter(|track| seen.insert((track.api_source.to_string(), track.album_id.to_string())))
        .take(max)
        .map(track_album)
        .collect::<Vec<_>>();

    if albums.is_empty() {
        return container! { div color=#888 { "Albums you play will show up here." } };
    }

    show_albums(host, albums.iter(), size)
}

/// The album a track is on, as far as the track knows it.
fn track_album(track: &ApiTrack) -> ApiAlbum {
    ApiAlbum {
        album_id: track.album_id.clone(),
        title: track.album.clone(),
        artist: track.artist.clone(),
        artist_id: track.artist_id.clone(),
        album_type: track.album_type,
        date_released: track.date_released.clone(),
        contains_cover: track.contains_cover,
        blur: track.blur,
        api_source: track.api_source.clone(),
        ..ApiAlbum::default()
    }
}

/// DOM element ID for the album count.
pub const ALBUMS_COUNT_ID: &str = "albums-count";

/// Renders how many albums match the current filters, once known.
#[must_use]
pub fn albums_count(total: Option<u32>) -> Containers {
    container! {
        div id=(ALBUMS_COUNT_ID) color=#888 {
            @match total {
                Some(1) => "1 album",
                Some(total) => (format!("{total} albums")),
                None => "",
            }
        }
    }
}

/// The album sorts offered in the albums menu, each in both directions.
const SORT_OPTIONS: &[(&str, AlbumSort, AlbumSort)] = &[
    ("Album Artist", AlbumSort::ArtistAsc, AlbumSort::ArtistDesc),
    ("Album Name", AlbumSort::NameAsc, AlbumSort::NameDesc),
    (
        "Album Release Date",
        AlbumSort::ReleaseDateDesc,
        AlbumSort::ReleaseDateAsc,
    ),
    (
        "Album Date Added",
        AlbumSort::DateAddedDesc,
        AlbumSort::DateAddedAsc,
    ),
];

/// Renders a sort in the albums menu. Choosing it sorts by its first
/// direction; choosing it again flips the direction. The active sort shows
/// which way it runs.
fn sort_option(
    label: &str,
    first: AlbumSort,
    second: AlbumSort,
    current: AlbumSort,
    filtered_sources: &[TrackApiSource],
    show_hidden: bool,
) -> Containers {
    let next = if current == first { second } else { first };
    let url = albums_page_url(filtered_sources, next, show_hidden);
    let icon_size = 12;

    container! {
        button
            direction=row
            gap=5
            align-items=center
            padding=8
            fx-click=fx { navigate(url) }
        {
            (label)
            @if current == first || current == second {
                image
                    width=(icon_size)
                    height=(icon_size)
                    src=(if current == first {
                        public_img!("chevron-up-white.svg")
                    } else {
                        public_img!("chevron-down-white.svg")
                    });
            }
        }
    }
}

/// Renders a checkbox in the albums menu that opens `url` when it changes.
fn menu_checkbox(label: &str, checked: bool, url: &str) -> Containers {
    container! {
        div direction=row {
            (label)
            input
                fx-change=fx { navigate(url) }
                type=checkbox
                checked=(checked);
        }
    }
}

/// Renders the albums page content with filters and sort controls.
///
/// Includes a filter menu, search box, and album grid with lazy loading.
/// With `show_hidden`, hidden albums are listed too.
#[allow(clippy::too_many_lines)]
#[must_use]
pub fn albums_page_content(
    filtered_sources: &[TrackApiSource],
    sort: AlbumSort,
    show_hidden: bool,
    search: Option<&str>,
) -> Containers {
    let size: u16 = crate::ALBUM_ART_SIZE;

    container! {
        div background=(DARK_BACKGROUND) {
            div padding-x=30 padding-y=15 {
                div direction=row align-items=center gap=10 {
                    h1 { "Albums" }
                    (albums_count(None))
                    @let button_size = 30;
                    @let icon_size = button_size - 10;
                    div position=relative width=(button_size) height=(button_size) {
                        button
                            direction=row
                            width=(button_size)
                            height=(button_size)
                            justify-content=center
                            align-items=center
                            fx-click=fx { show("albums-menu") }
                        {
                            image
                                width=(icon_size)
                                height=(icon_size)
                                src=(public_img!("more-options-white.svg"));
                        }
                        div
                            #albums-menu
                            width=300
                            position=absolute
                            top=100%
                            visibility=hidden
                            background=(DARK_BACKGROUND)
                            border-radius=5
                            direction=row
                            fx-click-outside=fx { hide_self() }
                        {
                            div {
                                @for (label, ascending, descending) in SORT_OPTIONS {
                                    (sort_option(label, *ascending, *descending, sort, filtered_sources, show_hidden))
                                }
                            }
                            div {
                                @for source in TrackApiSource::all() {
                                    @let checked = filtered_sources.iter().any(|x| x == source);
                                    @let sources = if checked {
                                        filtered_sources.iter().filter(|x| *x != source).cloned().collect::<Vec<_>>()
                                    } else {
                                        [filtered_sources, slice::from_ref(source)].concat()
                                    };
                                    (menu_checkbox(&source.to_string(), checked, &albums_page_url(&sources, sort, show_hidden)))
                                }
                                (menu_checkbox("Show hidden", show_hidden, &albums_page_url(filtered_sources, sort, !show_hidden)))
                            }
                        }
                    }
                }
                input
                    #albums-filter
                    type=text
                    name="search"
                    placeholder="Filter..."
                    value=[search]
                    hx-get=(albums_list_start_url(size, sort, filtered_sources, show_hidden, None))
                    hx-trigger="input delay:200ms"
                    hx-target="#albums"
                    hx-swap="children";
            }
        }
        (load_albums(size, sort, filtered_sources, show_hidden, search.unwrap_or("")))
    }
}

/// Renders the complete albums page within the application layout, listing
/// hidden albums too with `show_hidden`.
#[must_use]
pub fn albums(
    state: &State,
    filtered_sources: &[TrackApiSource],
    sort: AlbumSort,
    show_hidden: bool,
    search: Option<&str>,
) -> Containers {
    page(
        state,
        &albums_page_content(filtered_sources, sort, show_hidden, search),
    )
}

/// Builds the URL for the first page of the album grid, listing hidden
/// albums too with `show_hidden`.
///
/// Without a `search`, the filter input appends its own value as it changes.
#[must_use]
pub fn albums_list_start_url(
    size: u16,
    sort: AlbumSort,
    filtered_sources: &[TrackApiSource],
    show_hidden: bool,
    search: Option<&str>,
) -> String {
    let size = size.to_string();
    let sources = encode_query_value(&filtered_sources_to_string(filtered_sources));
    let sort = sort.to_string();
    let search = search.map(encode_query_value);

    let mut params = vec![
        ("limit", "100"),
        ("size", size.as_str()),
        ("sources", sources.as_str()),
        ("sort", sort.as_str()),
        ("hidden", show_hidden_value(show_hidden)),
    ];
    if let Some(search) = &search {
        params.push(("search", search));
    }

    format!("/albums-list-start{}", build_query('?', &params))
}

/// Renders the album grid container with loading placeholders.
///
/// Sets up `HyperChad` to load actual album data on page load.
#[must_use]
pub fn load_albums(
    size: u16,
    sort: AlbumSort,
    filtered_sources: &[TrackApiSource],
    show_hidden: bool,
    search: &str,
) -> Containers {
    album_grid(
        "albums",
        &albums_list_start_url(size, sort, filtered_sources, show_hidden, Some(search)),
        size,
    )
}

/// Renders a grid of album cards with the element ID `id`, showing
/// placeholders until its first page loads from `url`.
///
/// It's laid out like [`album_cards_grid`], which holds cards that are
/// already loaded.
#[must_use]
pub fn album_grid(id: &str, url: &str, size: u16) -> Containers {
    container! {
        div
            id=(id)
            hx-get=(url)
            hx-trigger="load"
            hx-swap="children"
            direction=row
            overflow-x=(LayoutOverflow::Wrap { grid: true })
            grid-cell-size=(size)
            justify-content=space-evenly
            gap=15
            padding-x=30
            padding-y=15
        {
            (album_placeholders(size))
        }
    }
}

/// Renders `cards` in a grid of album cards `size` wide, laid out like
/// [`album_grid`].
#[must_use]
pub fn album_cards_grid(size: u16, cards: &Containers) -> Containers {
    container! {
        div
            direction=row
            overflow-x=(LayoutOverflow::Wrap { grid: true })
            grid-cell-size=(size)
            justify-content=space-evenly
            gap=15
            padding-x=30
            padding-y=15
        {
            (cards)
        }
    }
}

/// Renders the placeholder covers an album grid shows until it loads.
#[must_use]
pub fn album_placeholders(size: u16) -> Containers {
    container! {
        @for _ in 0..100 {
            div width=(size) height=(size + 30) {
                image loading=(ImageLoading::Lazy) src=(public_img!("album.svg")) width=(size) height=(size);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_explicit_badge_marks_only_explicit_albums() {
        let render = |explicit| -> String {
            album_display(
                "http://host",
                &ApiAlbum {
                    title: "Album".into(),
                    explicit,
                    ..ApiAlbum::default()
                },
                100,
                true,
                false,
            )
            .iter()
            .map(ToString::to_string)
            .collect()
        };

        assert!(render(true).contains("explicit.svg"));
        assert!(!render(false).contains("explicit.svg"));
    }

    #[test_log::test]
    fn test_album_page_renders_unselected_version_pills() {
        let state = State {
            connection: Some(moosicbox_app_models::Connection {
                name: "Test".into(),
                api_url: "http://host".into(),
                profile: None,
                token: None,
            }),
            ..State::default()
        };
        let version = |sample_rate| ApiAlbumVersion {
            tracks: vec![],
            format: Some(moosicbox_music_models::AudioFormat::Source),
            bit_depth: Some(16),
            sample_rate: Some(sample_rate),
            channels: None,
            source: TrackApiSource::Local,
        };
        let versions = [version(44_100), version(96_000)];
        let album = ApiAlbum {
            versions: versions.iter().map(Into::into).collect(),
            ..ApiAlbum::default()
        };

        // The unselected pill once panicked parsing `background="transparent"`
        let html: String = album_page_content(
            &state,
            &album,
            &versions,
            Some(&versions[0]),
            &LikedItems::default(),
        )
        .iter()
        .map(ToString::to_string)
        .collect();

        assert!(html.contains("sampleRate=96000"), "{html}");
    }

    #[test_log::test]
    fn test_album_page_shows_a_pill_per_version_not_per_quality() {
        let state = State {
            connection: Some(moosicbox_app_models::Connection {
                name: "Test".into(),
                api_url: "http://host".into(),
                profile: None,
                token: None,
            }),
            ..State::default()
        };
        // One version holding tracks in two qualities: the album lists both
        // qualities, but there is only one version to pick
        let version = ApiAlbumVersion {
            tracks: vec![],
            format: Some(moosicbox_music_models::AudioFormat::Source),
            bit_depth: Some(16),
            sample_rate: Some(44_100),
            channels: None,
            source: TrackApiSource::Local,
        };
        let album = ApiAlbum {
            versions: [44_100, 96_000]
                .into_iter()
                .map(|sample_rate| AlbumVersionQuality {
                    sample_rate: Some(sample_rate),
                    ..(&version).into()
                })
                .collect(),
            ..ApiAlbum::default()
        };

        let html: String = album_page_content(
            &state,
            &album,
            std::slice::from_ref(&version),
            None,
            &LikedItems::default(),
        )
        .iter()
        .map(ToString::to_string)
        .collect();

        assert!(html.contains("sampleRate=44100"), "{html}");
        assert!(!html.contains("sampleRate=96000"), "{html}");
    }

    mod show_played_albums_tests {
        use super::*;

        fn played(album_id: u64) -> ApiTrack {
            ApiTrack {
                album_id: Id::Number(album_id),
                album: format!("Album {album_id}"),
                api_source: ApiSource::library(),
                ..ApiTrack::default()
            }
        }

        fn render(albums: &Containers) -> String {
            albums.iter().map(ToString::to_string).collect()
        }

        #[test_log::test]
        fn test_shows_each_album_once_most_recent_first() {
            let history = [1, 1, 2, 1, 3].map(played);
            let html = render(&show_played_albums("http://host", history.iter(), 100, 2));

            let one = html.find("Album 1").expect("most recent album");
            let two = html.find("Album 2").expect("second album");
            assert!(one < two);
            assert!(
                !html.contains("Album 3"),
                "only the first two albums: {html}"
            );
            assert_eq!(
                html.matches("Album 1").count(),
                html.matches("Album 2").count(),
                "album 1 shows once despite three plays: {html}"
            );
        }

        #[test_log::test]
        fn test_explains_an_empty_history() {
            let html = render(&show_played_albums("http://host", [].iter(), 100, 20));
            assert!(html.contains("Albums you play will show up here."));
        }
    }

    mod album_cover_url_tests {
        use super::*;

        #[test_log::test]
        fn test_returns_placeholder_when_no_cover() {
            let result = album_cover_url(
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
            let result = album_cover_url(
                "http://api.example.com",
                &Id::Number(123),
                &ApiSource::library(),
                true,
                200,
                200,
            );
            assert_eq!(
                result,
                "http://api.example.com/files/albums/123/200x200?moosicboxProfile=master&source=Library"
            );
        }

        #[test_log::test]
        fn test_uses_correct_dimensions() {
            let result = album_cover_url(
                "http://api.example.com",
                &Id::Number(456),
                &ApiSource::library(),
                true,
                300,
                400,
            );
            assert!(result.contains("/300x400?"));
        }
    }

    mod build_query_tests {
        use super::*;

        #[test_log::test]
        fn test_empty_values_returns_empty_string() {
            let result = build_query('?', &[]);
            assert_eq!(result, "");
        }

        #[test_log::test]
        fn test_skips_empty_values() {
            let result = build_query('?', &[("key1", ""), ("key2", "value2")]);
            assert_eq!(result, "?key2=value2");
        }

        #[test_log::test]
        fn test_single_value() {
            let result = build_query('?', &[("key", "value")]);
            assert_eq!(result, "?key=value");
        }

        #[test_log::test]
        fn test_multiple_values_joined_with_ampersand() {
            let result = build_query('?', &[("key1", "value1"), ("key2", "value2")]);
            assert_eq!(result, "?key1=value1&key2=value2");
        }

        #[test_log::test]
        fn test_uses_custom_start_character() {
            let result = build_query('&', &[("key", "value")]);
            assert_eq!(result, "&key=value");
        }

        #[test_log::test]
        fn test_all_empty_values_returns_empty_string() {
            let result = build_query('?', &[("key1", ""), ("key2", "")]);
            assert_eq!(result, "");
        }
    }

    mod album_page_url_tests {
        use super::*;

        #[test_log::test]
        fn test_minimal_url_with_album_id_only() {
            let result = album_page_url("123", false, None, None, None, None);
            assert_eq!(result, "/albums?albumId=123");
        }

        #[test_log::test]
        fn test_url_with_full_flag() {
            let result = album_page_url("123", true, None, None, None, None);
            assert_eq!(result, "/albums?albumId=123&full=true");
        }

        #[test_log::test]
        fn test_url_with_api_source() {
            let result =
                album_page_url("123", false, Some(&ApiSource::library()), None, None, None);
            assert_eq!(result, "/albums?albumId=123&source=Library");
        }

        #[test_log::test]
        fn test_url_with_version_source() {
            let result =
                album_page_url("123", false, None, Some(&TrackApiSource::Local), None, None);
            assert_eq!(result, "/albums?albumId=123&versionSource=LOCAL");
        }

        #[test_log::test]
        fn test_url_with_sample_rate() {
            let result = album_page_url("123", false, None, None, Some(44100), None);
            assert_eq!(result, "/albums?albumId=123&sampleRate=44100");
        }

        #[test_log::test]
        fn test_url_with_bit_depth() {
            let result = album_page_url("123", false, None, None, None, Some(24));
            assert_eq!(result, "/albums?albumId=123&bitDepth=24");
        }

        #[test_log::test]
        fn test_url_with_all_parameters() {
            let result = album_page_url(
                "456",
                true,
                Some(&ApiSource::library()),
                Some(&TrackApiSource::Local),
                Some(96000),
                Some(32),
            );
            assert_eq!(
                result,
                "/albums?albumId=456&full=true&source=Library&versionSource=LOCAL&sampleRate=96000&bitDepth=32"
            );
        }
    }

    mod albums_page_url_tests {
        use super::*;

        #[test_log::test]
        fn test_url_with_empty_sources() {
            let result = albums_page_url(&[], AlbumSort::ArtistAsc, false);
            assert_eq!(result, "/albums?sort=artist");
        }

        #[test_log::test]
        fn test_url_with_sources() {
            let result = albums_page_url(&[TrackApiSource::Local], AlbumSort::NameDesc, false);
            assert_eq!(result, "/albums?sort=name-desc&sources=LOCAL");
        }

        #[test_log::test]
        fn test_url_showing_hidden_albums() {
            let result = albums_page_url(&[], AlbumSort::NameAsc, true);
            assert_eq!(result, "/albums?sort=name&hidden=true");
        }
    }

    mod listed_album_tests {
        use moosicbox_library_models::api::ApiHiddenItems;
        use moosicbox_music_models::api::ApiArtist;

        use super::*;

        fn album(id: u64, artist_id: u64, api_source: ApiSource) -> ApiAlbum {
            ApiAlbum {
                album_id: Id::Number(id),
                title: format!("Album {id}"),
                artist_id: Id::Number(artist_id),
                api_source,
                ..ApiAlbum::default()
            }
        }

        fn render(album: &ApiAlbum, hidden: &HiddenItems) -> String {
            listed_album("http://host", album, 100, hidden)
                .iter()
                .map(ToString::to_string)
                .collect()
        }

        /// Album 2 and artist 3 are hidden.
        fn hidden() -> HiddenItems {
            HiddenItems::new(&ApiHiddenItems {
                artists: vec![ApiArtist {
                    artist_id: Id::Number(3),
                    ..ApiArtist::default()
                }],
                albums: vec![album(2, 1, ApiSource::library())],
                tracks: vec![],
            })
        }

        #[test_log::test]
        fn test_a_hidden_album_is_dimmed_with_a_way_to_unhide_it() {
            let html = render(&album(2, 1, ApiSource::library()), &hidden());

            assert!(html.contains("opacity"), "{html}");
            assert!(
                html.contains("/hidden?kind=ALBUM&amp;id=2&amp;from=albums&amp;size=100"),
                "{html}"
            );
        }

        #[test_log::test]
        fn test_an_album_of_a_hidden_artist_is_dimmed_and_says_so() {
            let html = render(&album(4, 3, ApiSource::library()), &hidden());

            assert!(html.contains("opacity"), "{html}");
            assert!(html.contains("Artist hidden"), "{html}");
            assert!(!html.contains("Unhide"), "{html}");
        }

        #[test_log::test]
        fn test_a_shown_album_is_not_dimmed() {
            let html = render(&album(5, 1, ApiSource::library()), &hidden());

            assert!(html.contains("hidden-album-5"), "{html}");
            assert!(!html.contains("opacity"), "{html}");
            assert!(!html.contains("Unhide"), "{html}");
        }
    }

    mod filtered_sources_to_string_tests {
        use super::*;

        #[test_log::test]
        fn test_empty_sources() {
            let result = filtered_sources_to_string(&[]);
            assert_eq!(result, "");
        }

        #[test_log::test]
        fn test_single_source() {
            let result = filtered_sources_to_string(&[TrackApiSource::Local]);
            assert_eq!(result, "LOCAL");
        }

        #[test_log::test]
        fn test_multiple_sources_comma_separated() {
            let result = filtered_sources_to_string(&[
                TrackApiSource::Local,
                TrackApiSource::Api(ApiSource::library()),
            ]);
            assert_eq!(result, "LOCAL,API:Library");
        }
    }
}
