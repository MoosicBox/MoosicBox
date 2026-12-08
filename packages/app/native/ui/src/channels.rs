//! Channel pages.
//!
//! A channel's page is its header (its banner, avatar, name, handle,
//! subscribers and videos, with buttons to play or shuffle what the page
//! shows and to add a source's channel to the library), a bar of its tabs
//! (the ones its source says it has, its about, and a search of its
//! videos), and the section that's open: a tab's items (sorted as its sort
//! chips say, a page at a time as they scroll into view), its home page's
//! shelves, its about, or what a search found.
//!
//! Each tab and sort is a route of its own (`/channels?...&tab=VIDEOS&sort=POPULAR`),
//! so going back returns to it; the section itself loads from the server
//! once the page shows.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    template::{Containers, container},
    transformer::models::{LayoutOverflow, Selector, WhiteSpace},
};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use moosicbox_video_models::{
    ChannelAbout, ChannelSort, ChannelTab, ChannelTabs, ParseChannelError,
    api::{ApiChannel, ApiChannelItem, ApiChannelShelf, ApiVideo, ApiVideoPlaylist},
};

use crate::{
    Action, action_button,
    albums::encode_query_value,
    downloads::{
        ROW_DOWNLOAD_ICON_SIZE, VideoDownloads, channel_tab_download_query, confirm_download_url,
        video_download_icon_for,
    },
    formatting::{TimeFormat as _, counted, format_date},
    media, menus, public_img,
    state::State,
    tab_link,
    video_library::{VideoLibraryKind, video_library_button},
    video_page::{DescriptionPart, description_parts},
};

/// Width of a channel's items' cards.
pub const CARD_SIZE: u16 = 200;

/// Edge length of a channel's avatar in its header.
pub const CHANNEL_AVATAR_SIZE: u16 = 120;

/// How many items each page of a channel's tab or search loads.
pub const CHANNEL_PAGE_SIZE: u32 = 30;

/// DOM element ID of the open section of a channel's page.
pub const CHANNEL_CONTENT_ID: &str = "channel-content";

/// DOM element ID of a channel page's bar of tabs and its search.
pub const CHANNEL_TABS_ID: &str = "channel-tabs";

/// DOM element ID of the sort chips of a channel's tab.
pub const CHANNEL_SORTS_ID: &str = "channel-sorts";

/// DOM element ID of a channel's search form.
pub const CHANNEL_SEARCH_ID: &str = "channel-search";

/// DOM element ID of the box a channel's search is typed into.
pub const CHANNEL_SEARCH_INPUT_ID: &str = "channel-search-input";

/// The `tab` query value of a channel's about.
pub const ABOUT_TAB: &str = "ABOUT";

/// The section of a channel's page that's open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelSection {
    /// One of its tabs.
    Tab(ChannelTab),
    /// Its about.
    About,
    /// What a search of its videos for the query found.
    Search(String),
}

impl ChannelSection {
    /// The section a channel page's query asks for: a search with a `search`
    /// that isn't blank, else its `tab` (a [`ChannelTab`] or [`ABOUT_TAB`]),
    /// else none.
    ///
    /// # Errors
    ///
    /// * If `tab` names neither a tab nor the about
    pub fn from_query(
        tab: Option<&str>,
        search: Option<&str>,
    ) -> Result<Option<Self>, ParseChannelError> {
        if let Some(search) = search.map(str::trim).filter(|x| !x.is_empty()) {
            return Ok(Some(Self::Search(search.to_string())));
        }
        tab.map(|tab| {
            if tab.eq_ignore_ascii_case(ABOUT_TAB) {
                Ok(Self::About)
            } else {
                tab.parse().map(Self::Tab)
            }
        })
        .transpose()
    }

    /// The section a channel's page opens on: its first tab, else its
    /// about, else its videos.
    #[must_use]
    pub fn first(tabs: &ChannelTabs) -> Self {
        tabs.tabs.first().map_or_else(
            || {
                if tabs.about {
                    Self::About
                } else {
                    Self::Tab(ChannelTab::Videos)
                }
            },
            |tab| Self::Tab(*tab),
        )
    }

    /// Whether a channel with `tabs` has this section.
    #[must_use]
    pub fn is_offered(&self, tabs: &ChannelTabs) -> bool {
        match self {
            Self::Tab(tab) => tabs.tabs.contains(tab),
            Self::About => tabs.about,
            Self::Search(_) => tabs.search,
        }
    }

    /// The tab, if this is one.
    #[must_use]
    pub const fn tab(&self) -> Option<ChannelTab> {
        match self {
            Self::Tab(tab) => Some(*tab),
            Self::About | Self::Search(_) => None,
        }
    }
}

/// The name a tab shows.
#[must_use]
pub const fn tab_label(tab: ChannelTab) -> &'static str {
    match tab {
        ChannelTab::Home => "Home",
        ChannelTab::Videos => "Videos",
        ChannelTab::Shorts => "Shorts",
        ChannelTab::Live => "Live",
        ChannelTab::Podcasts => "Podcasts",
        ChannelTab::Playlists => "Playlists",
    }
}

/// The name a sort chip shows.
#[must_use]
pub const fn sort_label(sort: ChannelSort) -> &'static str {
    match sort {
        ChannelSort::Latest => "Latest",
        ChannelSort::Popular => "Popular",
        ChannelSort::Oldest => "Oldest",
    }
}

/// The query naming the channel `channel_id` from `source`.
fn channel_query(channel_id: &Id, source: &ApiSource) -> String {
    format!(
        "channelId={}&source={source}",
        encode_query_value(&channel_id.to_string())
    )
}

/// The `sort` query parameter, when there's a sort.
fn sort_query(sort: Option<ChannelSort>) -> String {
    sort.map(|sort| format!("&sort={sort}")).unwrap_or_default()
}

/// The URL of the page of the channel `channel_id` from `source` open on
/// `section`, sorted as `sort` says.
#[must_use]
pub fn channel_section_url(
    channel_id: &Id,
    source: &ApiSource,
    section: &ChannelSection,
    sort: Option<ChannelSort>,
) -> String {
    let section = match section {
        ChannelSection::Tab(tab) => format!("&tab={tab}{}", sort_query(sort)),
        ChannelSection::About => format!("&tab={ABOUT_TAB}"),
        ChannelSection::Search(search) => format!("&q={}", encode_query_value(search)),
    };
    format!("/channels?{}{section}", channel_query(channel_id, source))
}

/// The URL of the route that renders the page of the channel's `tab`
/// sorted as `sort` says, at `offset`, of at most `limit` items.
#[must_use]
pub fn channel_tab_url(
    channel_id: &Id,
    source: &ApiSource,
    tab: ChannelTab,
    sort: Option<ChannelSort>,
    offset: u32,
    limit: u32,
) -> String {
    format!(
        "/channels/tab?{}&tab={tab}{}&offset={offset}&limit={limit}",
        channel_query(channel_id, source),
        sort_query(sort),
    )
}

/// The URL of the route that renders the shelves of the channel's home
/// page.
#[must_use]
pub fn channel_home_url(channel_id: &Id, source: &ApiSource) -> String {
    format!("/channels/home?{}", channel_query(channel_id, source))
}

/// The URL of the route that renders the channel's about.
#[must_use]
pub fn channel_about_url(channel_id: &Id, source: &ApiSource) -> String {
    format!("/channels/about?{}", channel_query(channel_id, source))
}

/// The URL of the route that renders what a search of the channel's
/// videos found, at `offset`, of at most `limit` items. Without a `query`,
/// the search form adds its own (`q`).
#[must_use]
pub fn channel_search_url(
    channel_id: &Id,
    source: &ApiSource,
    query: Option<&str>,
    offset: u32,
    limit: u32,
) -> String {
    let query = query
        .map(|query| format!("&q={}", encode_query_value(query)))
        .unwrap_or_default();
    format!(
        "/channels/search?{}{query}&offset={offset}&limit={limit}",
        channel_query(channel_id, source),
    )
}

/// Describes how many subscribers a channel has, like "1,234 subscribers".
#[must_use]
pub fn subscribers(count: u64) -> String {
    counted(count, "subscriber", "subscribers")
}

/// What a channel's page shows: the channel, the tabs it has, the section
/// that's open, and how a tab is sorted.
#[derive(Debug, Clone, Copy)]
pub struct ChannelPage<'a> {
    /// The channel.
    pub channel: &'a ApiChannel,
    /// What its page can show.
    pub tabs: &'a ChannelTabs,
    /// The open section.
    pub section: &'a ChannelSection,
    /// How the open tab is sorted (its own order when `None`).
    pub sort: Option<ChannelSort>,
}

/// Renders a channel's page content: `back`, its header, its tabs, and the
/// open section, which loads itself.
#[must_use]
pub fn channel_page_content(host: &str, page: &ChannelPage, back: &Containers) -> Containers {
    let channel = page.channel;

    container! {
        div padding-x=60 padding-y=20 gap=15 {
            div padding-y=5 {
                (back)
            }
            (media::channel_banner_img(host, channel))
            (header(host, page))
            (channel_tab_bar(&channel.channel_id, &channel.api_source, page.tabs, page.section))
            div id=(CHANNEL_CONTENT_ID) {
                (section_loader(page))
            }
        }
    }
}

/// Renders a complete channel page within the application layout.
#[must_use]
pub fn channel(state: &State, host: &str, page: &ChannelPage, back: &Containers) -> Containers {
    crate::page(state, &channel_page_content(host, page, back))
}

/// The tab Play and Shuffle act on: the open tab when it lists videos, else
/// none (the channel's videos).
const fn playable_tab(section: &ChannelSection) -> Option<ChannelTab> {
    match section.tab() {
        Some(tab) if !tab.lists_playlists() => Some(tab),
        _ => None,
    }
}

/// What's known of a channel in a line, like "@name · 1,234 subscribers ·
/// 56 videos", or `None` when nothing is.
fn channel_details(channel: &ApiChannel) -> Option<String> {
    let details = [
        channel.handle.clone(),
        channel.subscriber_count.map(subscribers),
        channel
            .video_count
            .map(|count| counted(count, "video", "videos")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    (!details.is_empty()).then(|| details.join(" · "))
}

/// Renders a channel page's header: its avatar, name and details, the
/// buttons that play or shuffle the open tab (as it's sorted) or add a
/// source's channel to the library, and its search.
fn header(host: &str, page: &ChannelPage) -> Containers {
    let channel = page.channel;
    let tab = playable_tab(page.section);
    let query = match page.section {
        ChannelSection::Search(query) => Some(query.as_str()),
        ChannelSection::Tab(_) | ChannelSection::About => None,
    };
    let sort = tab.and(page.sort);
    let play = |shuffle| Action::PlayChannel {
        channel_id: channel.channel_id.clone(),
        api_source: channel.api_source.clone(),
        shuffle,
        tab,
        sort,
    };

    container! {
        div direction=row gap=20 align-items=center {
            div width=(CHANNEL_AVATAR_SIZE) height=(CHANNEL_AVATAR_SIZE) border-radius=(CHANNEL_AVATAR_SIZE / 2) overflow-x=hidden overflow-y=hidden {
                (media::channel_avatar_img(host, channel, CHANNEL_AVATAR_SIZE))
            }
            div flex=1 gap=10 {
                h1 { (channel.title) }
                @if let Some(details) = channel_details(channel) {
                    div color=#aaa { (details) }
                }
                div direction=row gap=8 overflow-x=(LayoutOverflow::Wrap { grid: false }) {
                    (action_button("Play", public_img!("play-button.svg"), play(false)))
                    (action_button("Shuffle", public_img!("playlist.svg"), play(true)))
                    @if !channel.api_source.is_library() {
                        (video_library_button(
                            VideoLibraryKind::Channel,
                            &channel.api_source,
                            &channel.channel_id,
                            false,
                        ))
                    }
                    @if page.tabs.search {
                        (channel_search_form(&channel.channel_id, &channel.api_source, query))
                    }
                }
            }
        }
    }
}

/// Renders the bar of a channel's tabs (as `tabs` says it has them) and its
/// about, `section` highlighted (none while it shows a search).
#[must_use]
pub fn channel_tab_bar(
    channel_id: &Id,
    source: &ApiSource,
    tabs: &ChannelTabs,
    section: &ChannelSection,
) -> Containers {
    let url = |section: &ChannelSection| channel_section_url(channel_id, source, section, None);

    container! {
        div
            id=(CHANNEL_TABS_ID)
            direction=row
            overflow-x=(LayoutOverflow::Wrap { grid: false })
            gap=5
            border-bottom="1, #333"
        {
            @for tab in &tabs.tabs {
                (tab_link(
                    &url(&ChannelSection::Tab(*tab)),
                    tab_label(*tab),
                    section == &ChannelSection::Tab(*tab),
                ))
            }
            @if tabs.about {
                (tab_link(&url(&ChannelSection::About), "About", section == &ChannelSection::About))
            }
        }
    }
}

/// Renders the form that searches a channel's videos, showing what it
/// finds in the open section. `query` is what it was searched for, if it
/// was.
#[must_use]
pub fn channel_search_form(channel_id: &Id, source: &ApiSource, query: Option<&str>) -> Containers {
    container! {
        form
            id=(CHANNEL_SEARCH_ID)
            direction=row
            align-items=center
            gap=5
            hx-get=(channel_search_url(channel_id, source, None, 0, CHANNEL_PAGE_SIZE))
            hx-target=(Selector::Id(CHANNEL_CONTENT_ID.to_string()))
            hx-swap="children"
        {
            input
                id=(CHANNEL_SEARCH_INPUT_ID)
                type=text
                name="q"
                width=200
                placeholder="Search this channel..."
                value=[query];
            button
                type=submit
                height=40
                border-radius=5
                background=#26292b
                border="1, #3a3d40"
                padding-x=10
            {
                "Search"
            }
        }
    }
}

/// Renders the open section of a channel's page, loading itself from the
/// server once it shows.
fn section_loader(page: &ChannelPage) -> Containers {
    let channel = page.channel;
    let (id, source) = (&channel.channel_id, &channel.api_source);
    let url = match page.section {
        ChannelSection::Tab(ChannelTab::Home) => channel_home_url(id, source),
        ChannelSection::Tab(tab) => {
            channel_tab_url(id, source, *tab, page.sort, 0, CHANNEL_PAGE_SIZE)
        }
        ChannelSection::About => channel_about_url(id, source),
        ChannelSection::Search(query) => {
            channel_search_url(id, source, Some(query), 0, CHANNEL_PAGE_SIZE)
        }
    };

    container! {
        div hx-get=(url) hx-trigger="load" padding-y=20 color=#aaa { "Loading..." }
    }
}

/// Renders `cards` in a grid that wraps them onto as many rows as they
/// take.
fn cards_grid(cards: &Containers) -> Containers {
    container! {
        div
            direction=row
            overflow-x=(LayoutOverflow::Wrap { grid: true })
            grid-cell-size=(CARD_SIZE)
            justify-content=space-evenly
            gap=15
        {
            (cards)
        }
    }
}

/// Renders a page of `items`' cards, followed by a button that loads the
/// page after it (from `next(offset, limit)`) once revealed, while there are
/// more. The first page is the grid later pages join, after `before`; a
/// first page with nothing on it says `empty` instead.
fn cards_page(
    host: &str,
    items: &Page<ApiChannelItem>,
    downloads: &VideoDownloads,
    before: &Containers,
    empty: &str,
    next: impl FnOnce(u32, u32) -> String,
) -> Containers {
    let limit = items.limit().clamp(1, 100);
    let offset = items
        .offset()
        .saturating_add(u32::try_from(items.len()).unwrap_or(u32::MAX));
    let more = items.has_more() && !items.is_empty() && offset > items.offset();
    let cards = container! {
        @for item in items.iter() {
            (channel_item_card(host, item, downloads))
        }
        @if more {
            button
                width=(CARD_SIZE)
                height=30
                hx-get=(next(offset, limit))
                hx-trigger="revealed"
                hx-swap="this"
            {
                "Auto-load more / retry"
            }
        }
    };

    if items.offset() > 0 {
        return cards;
    }

    container! {
        div gap=10 padding-y=15 {
            (before)
            @if items.is_empty() {
                div color=#aaa padding-y=20 { (empty) }
            } @else {
                (cards_grid(&cards))
            }
        }
    }
}

/// Renders the sort chips of a channel's `tab`: each links to the tab
/// sorted that way, the one it's sorted by (the first, its own order,
/// without a `sort`) highlighted. Nothing when it has none.
fn sort_chips(
    channel_id: &Id,
    source: &ApiSource,
    tab: ChannelTab,
    sorts: &[ChannelSort],
    sort: Option<ChannelSort>,
) -> Containers {
    if sorts.is_empty() {
        return container! {};
    }
    let current = sort.or_else(|| sorts.first().copied());

    container! {
        div id=(CHANNEL_SORTS_ID) direction=row gap=8 {
            @for chip in sorts {
                anchor
                    href=(channel_section_url(channel_id, source, &ChannelSection::Tab(tab), Some(*chip)))
                    padding-x=12
                    padding-y=6
                    border-radius=8
                    background=(if current == Some(*chip) { "#fff" } else { "#282828" })
                    color=(if current == Some(*chip) { "#000" } else { "#fff" })
                {
                    (sort_label(*chip))
                }
            }
        }
    }
}

/// Renders the button that downloads every video of the channel's `tab`,
/// sorted as `sort` says, once confirmed (saying how many).
fn download_tab_button(
    channel_id: &Id,
    source: &ApiSource,
    tab: ChannelTab,
    sort: Option<ChannelSort>,
) -> Containers {
    let url = confirm_download_url(&channel_tab_download_query(channel_id, source, tab, sort));

    container! {
        button
            id=(DOWNLOAD_TAB_ID)
            direction=row
            align-items=center
            gap=6
            padding-x=12
            padding-y=6
            border-radius=8
            background=#282828
            hx-get=(url)
        {
            image width=(ROW_DOWNLOAD_ICON_SIZE) height=(ROW_DOWNLOAD_ICON_SIZE) src=(public_img!("download-white.svg"));
            "Download all in this tab"
        }
    }
}

/// DOM element ID of the button that downloads every video of a channel's
/// open tab.
pub const DOWNLOAD_TAB_ID: &str = "channel-download-tab";

/// Renders a page of a channel's `tab`, sorted as `sort` says: a card for
/// each item.
///
/// Each video's card shows where its download is (from `downloads`). The
/// first page brings the tab's sort chips (`sorts`) and, for a tab of
/// videos, the button that downloads all of them; the next loads once
/// revealed.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn channel_tab_items(
    host: &str,
    channel_id: &Id,
    source: &ApiSource,
    tab: ChannelTab,
    sort: Option<ChannelSort>,
    sorts: &[ChannelSort],
    items: &Page<ApiChannelItem>,
    downloads: &VideoDownloads,
) -> Containers {
    let empty = if tab.lists_playlists() {
        format!("No {} here.", tab_label(tab).to_lowercase())
    } else {
        "No videos here.".to_string()
    };
    let downloadable = !tab.lists_playlists() && tab != ChannelTab::Home && !items.is_empty();
    let before = container! {
        div direction=row align-items=center gap=8 overflow-x=(LayoutOverflow::Wrap { grid: false }) {
            (sort_chips(channel_id, source, tab, sorts, sort))
            @if downloadable {
                (download_tab_button(channel_id, source, tab, sort))
            }
        }
    };
    cards_page(host, items, downloads, &before, &empty, |offset, limit| {
        channel_tab_url(channel_id, source, tab, sort, offset, limit)
    })
}

/// Renders a page of what a search of a channel's videos for `query` found.
/// The first page says what was searched for; the next loads once revealed.
#[must_use]
pub fn channel_search_results(
    host: &str,
    channel_id: &Id,
    source: &ApiSource,
    query: &str,
    items: &Page<ApiChannelItem>,
    downloads: &VideoDownloads,
) -> Containers {
    cards_page(
        host,
        items,
        downloads,
        &container! { h2 { "Results for \u{201c}" (query) "\u{201d}" } },
        &format!("Nothing on this channel matches \u{201c}{query}\u{201d}."),
        |offset, limit| channel_search_url(channel_id, source, Some(query), offset, limit),
    )
}

/// Renders what a channel's search shows before anything is typed into it.
#[must_use]
pub fn channel_search_prompt() -> Containers {
    container! {
        div color=#aaa padding-y=20 { "Type what to search this channel for." }
    }
}

/// Renders a channel's home page: each shelf's cards under its title (a
/// featured video has none).
#[must_use]
pub fn channel_shelves(
    host: &str,
    shelves: &[ApiChannelShelf],
    downloads: &VideoDownloads,
) -> Containers {
    if shelves.is_empty() {
        return container! {
            div color=#aaa padding-y=20 { "This channel features nothing yet." }
        };
    }

    container! {
        div gap=20 padding-y=15 {
            @for shelf in shelves {
                div gap=10 {
                    @if let Some(title) = &shelf.title {
                        h2 { (title) }
                    }
                    (cards_grid(&container! {
                        @for item in &shelf.items {
                            (channel_item_card(host, item, downloads))
                        }
                    }))
                }
            }
        }
    }
}

/// Renders a channel's about: its description (its links open in the
/// browser), the links it lists, and its numbers.
#[must_use]
pub fn channel_about(about: &ChannelAbout) -> Containers {
    let stats = [
        about
            .joined_at
            .as_ref()
            .map(|date| format!("Joined {}", format_date(date, "%B %d, %Y"))),
        about
            .view_count
            .map(|views| counted(views, "view", "views")),
        about
            .video_count
            .map(|videos| counted(videos, "video", "videos")),
        about.subscriber_count.map(subscribers),
        about.country.clone(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let description = about
        .description
        .as_deref()
        .map(str::trim)
        .filter(|description| !description.is_empty());

    container! {
        div gap=20 padding-y=15 {
            @if let Some(description) = description {
                div gap=10 {
                    h2 { "Description" }
                    div gap=3 background=#1a1a1a border-radius=10 padding=15 {
                        @for line in description.lines() {
                            (about_line(line))
                        }
                    }
                }
            }
            @if !about.links.is_empty() {
                div gap=10 {
                    h2 { "Links" }
                    @for link in &about.links {
                        div direction=row gap=10 {
                            span { (link.title) }
                            anchor href=(link.url) target="_blank" color=#8af { (link.url) }
                        }
                    }
                }
            }
            @if !stats.is_empty() || about.url.is_some() {
                div gap=5 {
                    h2 { "More info" }
                    @if let Some(url) = &about.url {
                        anchor href=(url) target="_blank" color=#8af { (url) }
                    }
                    @for stat in &stats {
                        div color=#aaa { (stat) }
                    }
                }
            }
        }
    }
}

/// Renders a line of a channel's description, its links opening in the
/// browser. An empty line keeps its height.
fn about_line(line: &str) -> Containers {
    if line.trim().is_empty() {
        return container! { div height=10 {} };
    }

    container! {
        div {
            @for part in description_parts(line, 0.0) {
                @match part {
                    DescriptionPart::Link(url) => {
                        anchor href=(url) target="_blank" color=#8af { (url) }
                    }
                    // A channel's description has no video to play from
                    DescriptionPart::Text(text) | DescriptionPart::Moment { text, .. } => {
                        span { (text) }
                    }
                }
            }
        }
    }
}

/// Renders an item of a channel's tab, search, or shelf as its card, a
/// video's showing where its download is (from `downloads`).
#[must_use]
pub fn channel_item_card(
    host: &str,
    item: &ApiChannelItem,
    downloads: &VideoDownloads,
) -> Containers {
    match item {
        ApiChannelItem::Video(video) => video_card(host, video, downloads),
        ApiChannelItem::VideoPlaylist(playlist) => video_playlist_card(host, playlist),
        ApiChannelItem::Channel(channel) => channel_card(host, channel),
    }
}

/// The text under a card's title, shown whole on as many lines as it takes.
fn card_text(content: &Containers) -> Containers {
    container! {
        div gap=3 white-space=(WhiteSpace::Normal) text-overflow=ellipsis {
            (content)
        }
    }
}

/// Renders a video's card: its thumbnail, title, and its numbers (views,
/// when it was published, how long it is).
///
/// The thumbnail and the title open the video's page, and buttons over the
/// thumbnail while it's hovered play it or open its menu. Beside its
/// numbers is its download control (where its download is, from
/// `downloads`).
#[must_use]
pub fn video_card(host: &str, video: &ApiVideo, downloads: &VideoDownloads) -> Containers {
    let url = media::video_url(video);
    let height = media::wide_height(CARD_SIZE);
    let thumbnail = crate::artwork_with_controls(
        CARD_SIZE,
        height,
        &media::wide_thumbnail_img(host, video, CARD_SIZE),
        Action::PlayVideos {
            videos: video.into(),
        },
        menus::show_video_menu(video),
    );
    let numbers = [
        video
            .view_count
            .map(|views| counted(views, "view", "views")),
        media::video_published(video),
        (video.duration > 0.0).then(|| video.duration.into_formatted()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    container! {
        div width=(CARD_SIZE) gap=5 fx-context-menu=(menus::show_video_menu(video)) {
            anchor href=(url) width=(CARD_SIZE) height=(height) { (thumbnail) }
            (card_text(&container! {
                anchor href=(url) { (video.title) }
                div direction=row align-items=center gap=8 {
                    div flex=1 color=#aaa { (numbers.join(" · ")) }
                    (video_download_icon_for(video, downloads, ROW_DOWNLOAD_ICON_SIZE))
                }
            }))
        }
    }
}

/// Renders a video playlist's card: its thumbnail and title, linking to its
/// page, and how many videos it has.
#[must_use]
pub fn video_playlist_card(host: &str, playlist: &ApiVideoPlaylist) -> Containers {
    let url = media::video_playlist_page_url(&playlist.playlist_id, &playlist.api_source);

    container! {
        div width=(CARD_SIZE) gap=5 {
            anchor href=(url) width=(CARD_SIZE) height=(CARD_SIZE) {
                (media::video_playlist_thumbnail_img(host, playlist, CARD_SIZE))
            }
            (card_text(&container! {
                anchor href=(url) { (playlist.title) }
                @if let Some(count) = playlist.item_count {
                    div color=#aaa { (counted(count.into(), "video", "videos")) }
                }
            }))
        }
    }
}

/// Renders a channel's card (a channel a shelf features): its avatar and
/// name, linking to its page, and its subscribers.
#[must_use]
pub fn channel_card(host: &str, channel: &ApiChannel) -> Containers {
    let url = media::channel_page_url(&channel.channel_id, &channel.api_source);

    container! {
        div width=(CARD_SIZE) gap=5 align-items=center {
            anchor href=(url) width=(CARD_SIZE) height=(CARD_SIZE) border-radius=(CARD_SIZE / 2) overflow-x=hidden overflow-y=hidden {
                (media::channel_avatar_img(host, channel, CARD_SIZE))
            }
            (card_text(&container! {
                anchor href=(url) text-align=center { (channel.title) }
                @if let Some(count) = channel.subscriber_count {
                    div color=#aaa text-align=center { (subscribers(count)) }
                }
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_date_utils::chrono::parse_date_time;
    use moosicbox_video_models::{ChannelLink, ChannelRef, Thumbnail};

    use super::*;

    const HOST: &str = "http://server";

    fn html(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn youtube() -> ApiSource {
        ApiSource::register("Youtube", "YouTube")
    }

    fn chan() -> Id {
        Id::String("UC 1".into())
    }

    fn channel() -> ApiChannel {
        ApiChannel {
            channel_id: chan(),
            title: "A Channel".into(),
            handle: Some("@channel".into()),
            subscriber_count: Some(1_234_567),
            video_count: Some(1_599),
            thumbnails: vec![Thumbnail::new("https://i.example/avatar.jpg")],
            banner: Some(Thumbnail::new("https://i.example/banner.jpg")),
            api_source: youtube(),
            ..ApiChannel::default()
        }
    }

    fn all_tabs() -> ChannelTabs {
        ChannelTabs {
            tabs: vec![
                ChannelTab::Home,
                ChannelTab::Videos,
                ChannelTab::Shorts,
                ChannelTab::Playlists,
            ],
            search: true,
            about: true,
        }
    }

    fn render(section: &ChannelSection, sort: Option<ChannelSort>) -> String {
        html(&channel_page_content(
            HOST,
            &ChannelPage {
                channel: &channel(),
                tabs: &all_tabs(),
                section,
                sort,
            },
            &crate::back_link("/search", "Search"),
        ))
    }

    fn video(id: &str) -> ApiVideo {
        ApiVideo {
            video_id: Id::String(id.into()),
            title: format!("Video {id}"),
            duration: 125.0,
            view_count: Some(1_200),
            channel: Some(ChannelRef::new(chan(), "A Channel")),
            published_at: parse_date_time("2024-03-09").ok(),
            thumbnails: vec![Thumbnail::new(format!("https://i.example/{id}.jpg"))],
            api_source: youtube(),
            ..ApiVideo::default()
        }
    }

    fn page(items: Vec<ApiChannelItem>, offset: u32, has_more: bool) -> Page<ApiChannelItem> {
        Page::WithHasMore {
            items,
            offset,
            limit: CHANNEL_PAGE_SIZE,
            has_more,
        }
    }

    #[test_log::test]
    fn a_pages_section_is_its_search_else_its_tab_else_its_first() {
        assert_eq!(ChannelSection::from_query(None, None), Ok(None));
        assert_eq!(
            ChannelSection::from_query(Some("SHORTS"), None),
            Ok(Some(ChannelSection::Tab(ChannelTab::Shorts)))
        );
        assert_eq!(
            ChannelSection::from_query(Some("about"), None),
            Ok(Some(ChannelSection::About))
        );
        assert_eq!(
            ChannelSection::from_query(Some("VIDEOS"), Some(" nodes ")),
            Ok(Some(ChannelSection::Search("nodes".into())))
        );
        assert_eq!(
            ChannelSection::from_query(Some("HOME"), Some("  ")),
            Ok(Some(ChannelSection::Tab(ChannelTab::Home))),
            "a blank search is none"
        );
        assert!(ChannelSection::from_query(Some("POSTS"), None).is_err());

        let tabs = all_tabs();
        assert_eq!(
            ChannelSection::first(&tabs),
            ChannelSection::Tab(ChannelTab::Home)
        );
        assert_eq!(
            ChannelSection::first(&ChannelTabs {
                about: true,
                ..ChannelTabs::default()
            }),
            ChannelSection::About
        );
        assert_eq!(
            ChannelSection::first(&ChannelTabs::default()),
            ChannelSection::Tab(ChannelTab::Videos)
        );
        assert!(ChannelSection::Tab(ChannelTab::Shorts).is_offered(&tabs));
        assert!(!ChannelSection::Tab(ChannelTab::Live).is_offered(&tabs));
        assert!(ChannelSection::About.is_offered(&tabs));
        assert!(ChannelSection::Search("x".into()).is_offered(&tabs));
        assert!(!ChannelSection::About.is_offered(&ChannelTabs::default()));
        assert!(!ChannelSection::Search("x".into()).is_offered(&ChannelTabs::default()));
    }

    #[test_log::test]
    fn each_section_and_sort_is_a_route() {
        let source = youtube();
        assert_eq!(
            channel_section_url(
                &chan(),
                &source,
                &ChannelSection::Tab(ChannelTab::Videos),
                Some(ChannelSort::Popular)
            ),
            "/channels?channelId=UC%201&source=Youtube&tab=VIDEOS&sort=POPULAR"
        );
        assert_eq!(
            channel_section_url(
                &chan(),
                &source,
                &ChannelSection::About,
                Some(ChannelSort::Popular)
            ),
            "/channels?channelId=UC%201&source=Youtube&tab=ABOUT"
        );
        assert_eq!(
            channel_section_url(
                &chan(),
                &source,
                &ChannelSection::Search("a b&c".into()),
                None
            ),
            "/channels?channelId=UC%201&source=Youtube&q=a%20b%26c"
        );
        assert_eq!(
            channel_tab_url(&chan(), &source, ChannelTab::Shorts, None, 30, 30),
            "/channels/tab?channelId=UC%201&source=Youtube&tab=SHORTS&offset=30&limit=30"
        );
        assert_eq!(
            channel_search_url(&chan(), &source, None, 0, 30),
            "/channels/search?channelId=UC%201&source=Youtube&offset=0&limit=30"
        );
        assert_eq!(
            channel_home_url(&chan(), &source),
            "/channels/home?channelId=UC%201&source=Youtube"
        );
        assert_eq!(
            channel_about_url(&chan(), &source),
            "/channels/about?channelId=UC%201&source=Youtube"
        );
    }

    #[test_log::test]
    fn the_header_shows_the_banner_avatar_name_and_numbers_from_the_server() {
        let html = render(&ChannelSection::Tab(ChannelTab::Home), None);

        assert!(html.contains("A Channel"), "{html}");
        assert!(
            html.contains("@channel · 1,234,567 subscribers · 1,599 videos"),
            "{html}"
        );
        assert!(
            html.contains("http://server/files/channels/UC%201/120x120?source=Youtube&amp;"),
            "{html}"
        );
        assert!(
            html.contains(
                "http://server/files/channel-banners/UC%201/1600x264?source=Youtube&amp;"
            ),
            "{html}"
        );
        assert!(!html.contains("i.example"), "{html}");
        // Back to where it was opened from
        assert!(html.contains("href=\"/search\""), "{html}");
        assert!(html.contains("Play") && html.contains("Shuffle"), "{html}");
        assert!(
            html.contains("/video-library?kind=CHANNEL&amp;source=Youtube&amp;id=UC%201"),
            "{html}"
        );

        // A library channel without a banner or numbers
        let plain = html_of(&ApiChannel {
            banner: None,
            handle: None,
            subscriber_count: None,
            video_count: None,
            api_source: ApiSource::library(),
            ..channel()
        });
        assert!(!plain.contains("channel-banners"), "{plain}");
        assert!(!plain.contains("subscribers"), "{plain}");
        assert!(!plain.contains("/video-library"), "{plain}");
    }

    fn html_of(channel: &ApiChannel) -> String {
        html(&channel_page_content(
            HOST,
            &ChannelPage {
                channel,
                tabs: &ChannelTabs::default(),
                section: &ChannelSection::Tab(ChannelTab::Videos),
                sort: None,
            },
            &crate::back_link("/", "Home"),
        ))
    }

    #[test_log::test]
    fn play_and_shuffle_act_on_the_open_tab_as_its_sorted() {
        let shorts = render(
            &ChannelSection::Tab(ChannelTab::Shorts),
            Some(ChannelSort::Oldest),
        );
        assert!(
            shorts.contains(r"\&quot;tab\&quot;:\&quot;SHORTS\&quot;"),
            "{shorts}"
        );
        assert!(
            shorts.contains(r"\&quot;sort\&quot;:\&quot;OLDEST\&quot;"),
            "{shorts}"
        );
        assert!(shorts.contains(r"\&quot;shuffle\&quot;:true"), "{shorts}");

        // A tab of playlists, the about, and a search play the channel's videos
        for section in [
            ChannelSection::Tab(ChannelTab::Playlists),
            ChannelSection::About,
            ChannelSection::Search("x".into()),
        ] {
            let html = render(&section, Some(ChannelSort::Popular));
            assert!(
                html.contains(r"\&quot;tab\&quot;:null"),
                "{section:?}: {html}"
            );
            assert!(
                html.contains(r"\&quot;sort\&quot;:null"),
                "{section:?}: {html}"
            );
        }
    }

    #[test_log::test]
    fn the_tab_bar_has_the_channels_tabs_and_its_about_and_the_header_a_search() {
        let html = render(&ChannelSection::Tab(ChannelTab::Shorts), None);
        for (label, tab) in [
            ("Home", "HOME"),
            ("Videos", "VIDEOS"),
            ("Shorts", "SHORTS"),
            ("Playlists", "PLAYLISTS"),
            ("About", "ABOUT"),
        ] {
            assert!(html.contains(label), "{label}: {html}");
            assert!(
                html.contains(&format!(
                    "/channels?channelId=UC%201&amp;source=Youtube&amp;tab={tab}\""
                )),
                "{tab}: {html}"
            );
        }
        assert!(!html.contains("Live"), "it has no live tab: {html}");
        // The open tab stands out
        assert!(
            html.contains(
                "href=\"/channels?channelId=UC%201&amp;source=Youtube&amp;tab=SHORTS\" sx-background=\"#333333\""
            ),
            "{html}"
        );
        // The search form loads what it finds into the open section
        assert!(
            html.contains(
                "hx-get=\"/channels/search?channelId=UC%201&amp;source=Youtube&amp;offset=0&amp;limit=30\""
            ),
            "{html}"
        );
        assert!(html.contains("name=\"q\""), "{html}");
        assert!(html.contains(&format!("#{CHANNEL_CONTENT_ID}")), "{html}");

        // A search keeps its query in the box, and no tab stands out
        let searched = render(&ChannelSection::Search("nodes".into()), None);
        assert!(searched.contains("value=\"nodes\""), "{searched}");
        assert!(
            !searched.contains("sx-background=\"#333333\""),
            "{searched}"
        );

        // Nothing it doesn't have
        let bare = self::html(&channel_tab_bar(
            &chan(),
            &youtube(),
            &ChannelTabs {
                tabs: vec![ChannelTab::Videos],
                search: false,
                about: false,
            },
            &ChannelSection::Tab(ChannelTab::Videos),
        ));
        assert!(!bare.contains("About"), "{bare}");
        let unsearchable = html_of(&channel());
        assert!(!unsearchable.contains("<form"), "{unsearchable}");
    }

    #[test_log::test]
    fn the_open_section_loads_itself() {
        for (section, sort, url) in [
            (
                ChannelSection::Tab(ChannelTab::Home),
                None,
                "/channels/home?channelId=UC%201&amp;source=Youtube",
            ),
            (
                ChannelSection::Tab(ChannelTab::Videos),
                Some(ChannelSort::Popular),
                "/channels/tab?channelId=UC%201&amp;source=Youtube&amp;tab=VIDEOS&amp;sort=POPULAR&amp;offset=0&amp;limit=30",
            ),
            (
                ChannelSection::About,
                None,
                "/channels/about?channelId=UC%201&amp;source=Youtube",
            ),
            (
                ChannelSection::Search("geometry nodes".into()),
                None,
                "/channels/search?channelId=UC%201&amp;source=Youtube&amp;q=geometry%20nodes&amp;offset=0&amp;limit=30",
            ),
        ] {
            let html = render(&section, sort);
            assert!(
                html.contains(&format!(
                    "hx-get=\"{url}\" hx-swap=\"this\" hx-trigger=\"load\""
                )),
                "{section:?}: {html}"
            );
        }
    }

    #[test_log::test]
    fn a_tabs_first_page_has_its_sort_chips_and_cards() {
        let items = vec![
            ApiChannelItem::Video(video("v1")),
            ApiChannelItem::VideoPlaylist(ApiVideoPlaylist {
                playlist_id: Id::String("PL1".into()),
                title: "A Playlist".into(),
                item_count: Some(12),
                thumbnails: vec![Thumbnail::new("https://i.example/pl.jpg")],
                api_source: youtube(),
                ..ApiVideoPlaylist::default()
            }),
            ApiChannelItem::Channel(ApiChannel {
                banner: None,
                ..channel()
            }),
        ];
        let html = html(&channel_tab_items(
            HOST,
            &chan(),
            &youtube(),
            ChannelTab::Videos,
            None,
            &ChannelSort::ALL,
            &page(items, 0, true),
            &VideoDownloads::default(),
        ));

        // The chips link to the tab sorted their way; without a sort, the
        // first is the tab's own order
        for sort in ["LATEST", "POPULAR", "OLDEST"] {
            assert!(
                html.contains(&format!(
                    "/channels?channelId=UC%201&amp;source=Youtube&amp;tab=VIDEOS&amp;sort={sort}"
                )),
                "{sort}: {html}"
            );
        }
        assert!(
            html.contains(&format!("id=\"{CHANNEL_SORTS_ID}\"")),
            "{html}"
        );
        assert!(
            html.contains("sort=LATEST\" sx-background=\"#FFFFFF\""),
            "{html}"
        );

        // A video's card: its wide thumbnail from the server, its numbers
        assert!(
            html.contains("http://server/files/videos/v1/200x112?source=Youtube&amp;"),
            "{html}"
        );
        assert!(
            html.contains("1,200 views · March 09, 2024 · 2:05"),
            "{html}"
        );
        assert!(html.contains("PlayVideos") && html.contains("ShowVideoMenu"));
        // A playlist's and a channel's link to their pages
        assert!(html.contains("12 videos"), "{html}");
        assert!(
            html.contains("/video-playlists?playlistId=PL1&amp;source=Youtube"),
            "{html}"
        );
        assert!(
            html.contains("href=\"/channels?channelId=UC%201&amp;source=Youtube\""),
            "{html}"
        );
        assert!(html.contains("1,234,567 subscribers"), "{html}");
        assert!(!html.contains("i.example"), "{html}");
        // The next page loads once revealed
        assert!(
            html.contains(
                "/channels/tab?channelId=UC%201&amp;source=Youtube&amp;tab=VIDEOS&amp;offset=3&amp;limit=30"
            ),
            "{html}"
        );
        assert!(html.contains("hx-trigger=\"revealed\""), "{html}");
    }

    #[test_log::test]
    fn later_pages_join_the_grid_and_the_last_loads_no_more() {
        let sorted = html(&channel_tab_items(
            HOST,
            &chan(),
            &youtube(),
            ChannelTab::Videos,
            Some(ChannelSort::Oldest),
            &[],
            &page(vec![ApiChannelItem::Video(video("v31"))], 30, true),
            &VideoDownloads::default(),
        ));
        assert!(sorted.contains("Video v31"), "{sorted}");
        assert!(!sorted.contains(CHANNEL_SORTS_ID), "{sorted}");
        assert!(
            sorted.contains("tab=VIDEOS&amp;sort=OLDEST&amp;offset=31&amp;limit=30"),
            "the next page keeps the sort: {sorted}"
        );

        let last = html(&channel_tab_items(
            HOST,
            &chan(),
            &youtube(),
            ChannelTab::Videos,
            None,
            &[],
            &page(vec![ApiChannelItem::Video(video("v60"))], 60, false),
            &VideoDownloads::default(),
        ));
        assert!(!last.contains("revealed"), "{last}");

        // A chosen sort stands out
        let chosen = html(&channel_tab_items(
            HOST,
            &chan(),
            &youtube(),
            ChannelTab::Videos,
            Some(ChannelSort::Popular),
            &ChannelSort::ALL,
            &page(vec![], 0, false),
            &VideoDownloads::default(),
        ));
        assert!(
            chosen.contains("sort=POPULAR\" sx-background=\"#FFFFFF\""),
            "{chosen}"
        );
        assert!(
            chosen.contains("sort=LATEST\" sx-background=\"#282828\""),
            "{chosen}"
        );
    }

    /// A tab of videos downloads all of them, asking to confirm how many
    /// first, and each card shows where its video's download is; a tab of
    /// playlists, or an empty one, has nothing to download.
    #[test_log::test]
    fn a_tab_of_videos_downloads_them_all_and_each_card_its_own() {
        let downloads = std::iter::once((
            crate::downloads::video_download_key(&youtube(), &Id::from("v2")),
            crate::downloads::VideoDownloadState::Downloaded,
        ))
        .collect::<VideoDownloads>();
        let videos = html(&channel_tab_items(
            HOST,
            &chan(),
            &youtube(),
            ChannelTab::Videos,
            Some(ChannelSort::Popular),
            &ChannelSort::ALL,
            &page(
                vec![
                    ApiChannelItem::Video(video("v1")),
                    ApiChannelItem::Video(video("v2")),
                ],
                0,
                false,
            ),
            &downloads,
        ));
        assert!(
            videos.contains(&format!("id=\"{DOWNLOAD_TAB_ID}\"")),
            "{videos}"
        );
        assert!(videos.contains("Download all in this tab"), "{videos}");
        assert!(
            videos.contains(
                "hx-get=\"/download/confirm?source=Youtube&amp;channelId=UC%201&amp;tab=VIDEOS&amp;sort=POPULAR\""
            ),
            "{videos}"
        );
        assert!(
            videos.contains(&crate::downloads::rendered_download_action(
                "source=Youtube&videoId=v1"
            )),
            "{videos}"
        );
        assert!(
            videos.contains(
                "href=\"/library-videos?downloaded=true\" id=\"download-video-youtube-v2\""
            ),
            "{videos}"
        );

        for (tab, items) in [
            (ChannelTab::Playlists, page(vec![], 0, false)),
            (ChannelTab::Shorts, page(vec![], 0, false)),
        ] {
            let html = html(&channel_tab_items(
                HOST,
                &chan(),
                &youtube(),
                tab,
                None,
                &[],
                &items,
                &downloads,
            ));
            assert!(!html.contains(DOWNLOAD_TAB_ID), "{tab}: {html}");
        }
    }

    #[test_log::test]
    fn an_empty_tab_or_search_says_so() {
        let videos = html(&channel_tab_items(
            HOST,
            &chan(),
            &youtube(),
            ChannelTab::Shorts,
            None,
            &[],
            &page(vec![], 0, false),
            &VideoDownloads::default(),
        ));
        assert!(videos.contains("No videos here."), "{videos}");
        let podcasts = html(&channel_tab_items(
            HOST,
            &chan(),
            &youtube(),
            ChannelTab::Podcasts,
            None,
            &[],
            &page(vec![], 0, false),
            &VideoDownloads::default(),
        ));
        assert!(podcasts.contains("No podcasts here."), "{podcasts}");

        let none = html(&channel_search_results(
            HOST,
            &chan(),
            &youtube(),
            "zzz",
            &page(vec![], 0, false),
            &VideoDownloads::default(),
        ));
        assert!(none.contains("Nothing on this channel matches"), "{none}");
    }

    #[test_log::test]
    fn search_results_say_what_was_searched_for_and_page_with_it() {
        let html = html(&channel_search_results(
            HOST,
            &chan(),
            &youtube(),
            "geometry nodes",
            &page(vec![ApiChannelItem::Video(video("v1"))], 0, true),
            &VideoDownloads::default(),
        ));
        assert!(html.contains("Results for"), "{html}");
        assert!(html.contains("geometry nodes"), "{html}");
        assert!(html.contains("Video v1"), "{html}");
        assert!(
            html.contains(
                "/channels/search?channelId=UC%201&amp;source=Youtube&amp;q=geometry%20nodes&amp;offset=1&amp;limit=30"
            ),
            "{html}"
        );
    }

    #[test_log::test]
    fn the_home_page_is_its_shelves() {
        let html = html(&channel_shelves(
            HOST,
            &[
                ApiChannelShelf {
                    title: None,
                    items: vec![ApiChannelItem::Video(video("featured"))],
                },
                ApiChannelShelf {
                    title: Some("Made with it".into()),
                    items: vec![
                        ApiChannelItem::Video(video("v1")),
                        ApiChannelItem::Video(video("v2")),
                    ],
                },
            ],
            &VideoDownloads::default(),
        ));
        assert!(html.contains("Video featured"), "{html}");
        assert!(html.contains("<h2>Made with it</h2>"), "{html}");
        assert_eq!(html.matches("<h2>").count(), 1, "{html}");
        assert_eq!(
            html.matches("sx-overflow-x=\"wrap-grid\"").count(),
            2,
            "{html}"
        );

        let empty = self::html(&channel_shelves(HOST, &[], &VideoDownloads::default()));
        assert!(empty.contains("features nothing yet"), "{empty}");
    }

    #[test_log::test]
    fn the_about_has_the_description_links_and_numbers() {
        let html = html(&channel_about(&ChannelAbout {
            description: Some("Free 3D.\n\nDonate at https://fund.example.org now".into()),
            links: vec![ChannelLink {
                title: "Donations".into(),
                url: "https://fund.example.org".into(),
            }],
            joined_at: parse_date_time("2008-05-29").ok(),
            view_count: Some(135_936_605),
            video_count: Some(1_599),
            subscriber_count: Some(1_260_000),
            country: Some("Netherlands".into()),
            url: Some("https://www.youtube.com/@channel".into()),
            banner: None,
        }));

        assert!(html.contains("Free 3D."), "{html}");
        assert!(
            html.matches("<a href=\"https://fund.example.org\"").count() == 2,
            "{html}"
        );
        assert!(html.contains("Donations"), "{html}");
        for stat in [
            "Joined May 29, 2008",
            "135,936,605 views",
            "1,599 videos",
            "1,260,000 subscribers",
            "Netherlands",
            "https://www.youtube.com/@channel",
        ] {
            assert!(html.contains(stat), "{stat}: {html}");
        }

        // An about with nothing to say has no sections
        let empty = self::html(&channel_about(&ChannelAbout::default()));
        assert!(!empty.contains("<h2>"), "{empty}");
    }

    #[test_log::test]
    fn subscribers_are_grouped_by_thousands() {
        assert_eq!(subscribers(0), "0 subscribers");
        assert_eq!(subscribers(1), "1 subscriber");
        assert_eq!(subscribers(1000), "1,000 subscribers");
        assert_eq!(subscribers(12_345_678), "12,345,678 subscribers");
    }

    #[test_log::test]
    fn tabs_and_sorts_have_names() {
        assert_eq!(
            ChannelTab::ALL.map(tab_label),
            ["Home", "Videos", "Shorts", "Live", "Podcasts", "Playlists"]
        );
        assert_eq!(
            ChannelSort::ALL.map(sort_label),
            ["Latest", "Popular", "Oldest"]
        );
    }
}
