//! `InnerTube` responses → [`moosicbox_youtube_models::innertube`] models.
//!
//! `YouTube` renders every list as a tree of "renderers" (`videoRenderer`,
//! `channelRenderer`, …) and, increasingly, "view models"
//! (`lockupViewModel`), nested in containers (`sectionListRenderer`,
//! `richGridRenderer`, shelves). `collect_items` walks the containers it
//! knows and maps the item kinds it knows. Anything else (ads, Shorts
//! shelves, posts, renderers `YouTube` adds later) is skipped with a debug
//! log: an unknown renderer costs an item, never the page.
//!
//! Every list ends with a continuation item (`continuationItemRenderer`, or
//! `continuationItemViewModel` on playlists) whose token fetches the next
//! page; the first one in document order belongs to the list.

use moosicbox_date_utils::chrono::{DateTime, Duration, NaiveDate, NaiveDateTime};
use moosicbox_video_models::{
    ChannelAbout, ChannelLink, ChannelSort, Chapter, Thumbnail, chapters_from_description,
};
use moosicbox_youtube_models::innertube::{
    CHANNEL_SEARCH_PARAMS, ChannelPage, ChannelTab, ChannelTabParams as _, Guide, ItemsPage,
    LiveStatus, Playability, PlayerResponse, PlaylistKind, PlaylistPage, PlaylistPanel, SearchItem,
    SearchResults, VideoDetails, Visibility, WatchPage, YoutubeAccount, YtChannel, YtChannelRef,
    YtPlaylist, YtShelf, YtSortChip, YtVideo,
};
use serde_json::Value;
use thiserror::Error;

pub mod tv;

/// A response that doesn't have the shape its endpoint returns.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    /// A required part of the response is missing.
    #[error("The {endpoint} response has no {what}")]
    Missing {
        /// The endpoint (`search`, `browse`, `next`, `player`, `guide`).
        endpoint: &'static str,
        /// What is missing.
        what: &'static str,
    },
    /// `YouTube` answered with an error alert instead of content ("The
    /// playlist does not exist.").
    #[error("YouTube: {0}")]
    Alert(String),
}

// ---------------------------------------------------------------------------
// JSON helpers

/// The value at `path` (object keys) under `value`.
fn at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(value, |value, key| value.get(key))
}

/// The string at `path` under `value`.
fn str_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    at(value, path)?.as_str()
}

/// The array at `path` under `value`, or an empty slice.
fn array_at<'a>(value: &'a Value, path: &[&str]) -> &'a [Value] {
    at(value, path)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The first value of `key` anywhere under `value`, depth first in document
/// order.
fn find_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map
            .get(key)
            .or_else(|| map.values().find_map(|child| find_key(child, key))),
        Value::Array(items) => items.iter().find_map(|child| find_key(child, key)),
        _ => None,
    }
}

/// The text of a text object: `simpleText`, the concatenated `runs`, or a
/// view model's `content`; or the value itself when it is a string. Blank
/// text is `None`.
#[must_use]
pub fn text(value: &Value) -> Option<String> {
    let text = if let Some(text) = value.as_str() {
        text.to_string()
    } else if let Some(text) = value.get("simpleText").and_then(Value::as_str) {
        text.to_string()
    } else if let Some(runs) = value.get("runs").and_then(Value::as_array) {
        runs.iter()
            .filter_map(|run| run.get("text").and_then(Value::as_str))
            .collect()
    } else {
        value.get("content")?.as_str()?.to_string()
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Where a text's link run goes: the address `YouTube`'s redirect
/// (`/redirect?q=…`) leads to, or the link's own address (made absolute).
fn link_target(run: &Value) -> Option<String> {
    let url = str_at(run, &["onTap", "innertubeCommand", "urlEndpoint", "url"])?;
    let url = if url.starts_with('/') {
        format!("https://www.youtube.com{url}")
    } else {
        url.to_string()
    };
    let parsed = url::Url::parse(&url).ok()?;
    let redirect = parsed
        .host_str()
        .is_some_and(|host| host.ends_with("youtube.com"))
        && parsed.path() == "/redirect";
    let target = if redirect {
        parsed
            .query_pairs()
            .find(|(key, _)| key == "q")
            .map(|(_, target)| target.into_owned())?
    } else {
        url
    };
    (target.starts_with("https://") || target.starts_with("http://")).then_some(target)
}

/// The text of a `{content, commandRuns}` attributed text (a watch page's
/// description), each link showing where it goes.
///
/// `YouTube` shortens a link's text (`https://www.blender.org/download/rele...`)
/// or replaces it ("/ blender" for an X profile), keeping its address in
/// the run that covers it. A run's start and length count UTF-16 units.
fn linked_text(value: &Value) -> Option<String> {
    let content = value.get("content")?.as_str()?;
    let units = content.encode_utf16().collect::<Vec<_>>();
    let mut links = array_at(value, &["commandRuns"])
        .iter()
        .filter_map(|run| {
            let start = usize::try_from(run.get("startIndex")?.as_u64()?).ok()?;
            let length = usize::try_from(run.get("length")?.as_u64()?).ok()?;
            Some((start, start.checked_add(length)?, link_target(run)?))
        })
        .collect::<Vec<_>>();
    links.sort_by_key(|(start, ..)| *start);

    let mut text = String::new();
    let mut from = 0;
    for (start, end, target) in links {
        if start < from || end > units.len() {
            continue;
        }
        let shown = String::from_utf16_lossy(&units[start..end]);
        if shown.trim().is_empty() {
            continue;
        }
        // The spaces around the link stay, so it stays a word of its own
        let leading = shown.len() - shown.trim_start().len();
        let trailing = shown.len() - shown.trim_end().len();
        text.push_str(&String::from_utf16_lossy(&units[from..start]));
        text.push_str(&shown[..leading]);
        text.push_str(&target);
        text.push_str(&shown[shown.len() - trailing..]);
        from = end;
    }
    text.push_str(&String::from_utf16_lossy(&units[from..]));
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The text at `path` under `value`.
fn text_at(value: &Value, path: &[&str]) -> Option<String> {
    at(value, path).and_then(text)
}

/// An image URL as a browser would load it: protocol-relative URLs get
/// `https:`.
fn image_url(url: &str) -> String {
    url.strip_prefix("//")
        .map_or_else(|| url.to_string(), |rest| format!("https://{rest}"))
}

/// Thumbnails from a `{thumbnails: […]}` object, a view model `{sources: […]}`
/// image, or either array.
#[must_use]
pub fn thumbnails(value: &Value) -> Vec<Thumbnail> {
    let list = value
        .get("thumbnails")
        .or_else(|| value.get("sources"))
        .unwrap_or(value);
    list.as_array()
        .map(|list| {
            list.iter()
                .filter_map(|thumbnail| {
                    let url = image_url(thumbnail.get("url")?.as_str()?);
                    let size = |key| {
                        thumbnail
                            .get(key)
                            .and_then(Value::as_u64)
                            .and_then(|size| u32::try_from(size).ok())
                    };
                    Some(match (size("width"), size("height")) {
                        (Some(width), Some(height)) => Thumbnail::new(url).with_size(width, height),
                        _ => Thumbnail::new(url),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Parses a count as `YouTube` words it: `11,035,888 views`, `1.26M
/// subscribers`, `348K views`, `1.3M`, `145 videos`, `9,410 watching`, or `No
/// views` (0). `None` when the text doesn't start with a count.
#[must_use]
pub fn parse_count(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.to_ascii_lowercase().starts_with("no ") {
        return Some(0);
    }
    if !text.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let number_end = text
        .find(|c: char| !(c.is_ascii_digit() || c == ',' || c == '.'))
        .unwrap_or(text.len());
    let (number, rest) = text.split_at(number_end);
    let mut rest_chars = rest.chars();
    let (multiplier, rest) = match rest_chars.next() {
        Some('K' | 'k') => (1_000.0, rest_chars.as_str()),
        Some('M' | 'm') => (1_000_000.0, rest_chars.as_str()),
        Some('B' | 'b') => (1_000_000_000.0, rest_chars.as_str()),
        _ => (1.0, rest),
    };
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    let number = number.replace(',', "");
    if multiplier > 1.0 || number.contains('.') {
        let value = number.parse::<f64>().ok()? * multiplier;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(value.round() as u64)
    } else {
        number.parse().ok()
    }
}

/// Parses a duration badge (`7:45`, `1:23:31`) into seconds; `None` for
/// `LIVE`, `SHORTS`, `UPCOMING`, and anything else that isn't one.
#[must_use]
pub fn parse_duration(text: &str) -> Option<u64> {
    let parts = text.trim().split(':').collect::<Vec<_>>();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    parts.iter().try_fold(0_u64, |total, part| {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(total * 60 + part.parse::<u64>().ok()?)
    })
}

/// Parses the date a watch page shows (`Jan 29, 2016`, `Premiered Jan 29,
/// 2016`, `Streamed live on Jan 29, 2016`) as midnight that day.
#[must_use]
pub fn parse_date_text(text: &str) -> Option<NaiveDateTime> {
    let words = text.split_whitespace().collect::<Vec<_>>();
    let date = words.get(words.len().checked_sub(3)?..)?.join(" ");
    NaiveDate::parse_from_str(&date, "%b %d, %Y")
        .ok()?
        .and_hms_opt(0, 0, 0)
}

/// Parses a publish time `YouTube` words relative to now into a date.
///
/// The words are `3 weeks ago`, `Streamed 12 days ago`, `Premiered 2 hours
/// ago`, or the TV client's `13y ago`; the date is approximate, counting
/// from `now` (a month is 30 days and a year 365). `None` for anything else
/// (`Scheduled for …`).
#[must_use]
pub fn parse_relative_date(text: &str, now: NaiveDateTime) -> Option<NaiveDateTime> {
    let lower = text.trim().to_ascii_lowercase();
    let ago = lower.strip_suffix(" ago")?;
    let words = ago.split_whitespace().collect::<Vec<_>>();
    // `… 3 weeks` or `… 13y`: the count and unit are the last word or two.
    let (count, unit) = match words.as_slice() {
        [.., count, unit] if count.bytes().all(|b| b.is_ascii_digit()) => (*count, *unit),
        [.., last] => last.split_at(last.find(|c: char| !c.is_ascii_digit())?),
        [] => return None,
    };
    let count = count.parse::<i64>().ok()?;
    let unit = unit.trim_end_matches('s');
    let seconds = match unit {
        "second" | "sec" => 1,
        "minute" | "min" | "m" => 60,
        "hour" | "hr" | "h" => 3_600,
        "day" | "d" => 86_400,
        "week" | "wk" | "w" => 7 * 86_400,
        "month" | "mo" => 30 * 86_400,
        "year" | "yr" | "y" => 365 * 86_400,
        _ => return None,
    };
    now.checked_sub_signed(Duration::try_seconds(count.checked_mul(seconds)?)?)
}

/// Parses an RFC 3339 timestamp (`2016-01-29T16:05:27-08:00`) as UTC, or a bare
/// date (`2016-01-29`) as midnight that day.
#[must_use]
pub fn parse_timestamp(text: &str) -> Option<NaiveDateTime> {
    DateTime::parse_from_rfc3339(text)
        .map(|time| time.naive_utc())
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })
}

/// A channel handle from a channel URL or path (`/@BlenderOfficial`,
/// `http://www.youtube.com/@BlenderOfficial`).
fn handle_from_url(url: &str) -> Option<String> {
    let handle = url.rsplit('/').next()?;
    (handle.starts_with('@') && handle.len() > 1).then(|| handle.to_string())
}

/// The channel a `browseEndpoint` under `value` links to, named `name`.
fn channel_link(value: &Value, name: String) -> Option<YtChannelRef> {
    let endpoint = find_key(value, "browseEndpoint")?;
    let id = endpoint.get("browseId")?.as_str()?;
    id.starts_with("UC").then(|| YtChannelRef {
        id: id.to_string(),
        name,
        handle: str_at(endpoint, &["canonicalBaseUrl"]).and_then(handle_from_url),
        thumbnails: vec![],
    })
}

/// `channel` with the avatar `thumbnails`, unless it has one already.
fn with_avatar(mut channel: YtChannelRef, thumbnails: Vec<Thumbnail>) -> YtChannelRef {
    if channel.thumbnails.is_empty() {
        channel.thumbnails = thumbnails;
    }
    channel
}

/// The channel a byline (text `runs` with a navigation endpoint) names.
///
/// A collaboration's byline ("A and B") opens a dialog listing the
/// channels; the first one is used.
fn channel_from_runs(value: &Value) -> Option<YtChannelRef> {
    array_at(value, &["runs"]).iter().find_map(|run| {
        let endpoint = run.get("navigationEndpoint")?;
        let name = run.get("text")?.as_str()?.to_string();
        if endpoint.get("browseEndpoint").is_some() {
            return channel_link(endpoint, name);
        }
        let collaborator = find_key(endpoint, "listItemViewModel")?;
        let name = text_at(collaborator, &["title"]).unwrap_or(name);
        channel_link(collaborator, name)
    })
}

/// The first byline (`longBylineText`, `shortBylineText`, `ownerText`) under
/// `value` that names a channel.
fn byline_channel(value: &Value) -> Option<YtChannelRef> {
    ["longBylineText", "shortBylineText", "ownerText"]
        .iter()
        .find_map(|key| channel_from_runs(value.get(*key)?))
}

// ---------------------------------------------------------------------------
// Items

/// Items and the first continuation token found while walking a list, and
/// how many lists (containers) the walk met.
#[derive(Debug, Default)]
struct Collected {
    items: Vec<SearchItem>,
    continuation: Option<String>,
    lists: usize,
}

impl Collected {
    fn into_page(self) -> ItemsPage<SearchItem> {
        ItemsPage::new(self.items, self.continuation)
    }

    fn into_videos(self) -> ItemsPage<YtVideo> {
        ItemsPage::new(
            self.items
                .into_iter()
                .filter_map(|item| match item {
                    SearchItem::Video(video) => Some(video),
                    SearchItem::Channel(_) | SearchItem::Playlist(_) => None,
                })
                .collect(),
            self.continuation,
        )
    }
}

/// Containers: their key and where their children are.
const CONTAINERS: &[(&str, &str)] = &[
    ("sectionListRenderer", "contents"),
    ("itemSectionRenderer", "contents"),
    ("richGridRenderer", "contents"),
    ("richShelfRenderer", "contents"),
    ("gridRenderer", "items"),
    ("horizontalListRenderer", "items"),
    ("expandedShelfContentsRenderer", "items"),
    ("verticalListRenderer", "items"),
    ("playlistVideoListRenderer", "contents"),
    ("playlistPanelRenderer", "contents"),
    ("secondaryResults", "results"),
];

/// Wrappers: their key and the one child they wrap.
const WRAPPERS: &[(&str, &str)] = &[
    ("richItemRenderer", "content"),
    ("richSectionRenderer", "content"),
    ("shelfRenderer", "content"),
    // The TV client's pages ([`tv`]); a playlist's right column lists it
    ("tvBrowseRenderer", "content"),
    ("tvSurfaceContentRenderer", "content"),
    ("twoColumnRenderer", "rightColumn"),
];

/// Walks `items` (a list's children), collecting the items and the first
/// continuation token.
fn collect_items(items: &[Value], out: &mut Collected) {
    for item in items {
        collect_item(item, out);
    }
}

fn collect_item(item: &Value, out: &mut Collected) {
    let Some(object) = item.as_object() else {
        return;
    };
    for (key, value) in object {
        // Rich items wrap their renderer next to bookkeeping keys.
        if matches!(key.as_str(), "trackingParams" | "clickTrackingParams") {
            continue;
        }
        collect_renderer(key, value, out);
    }
}

fn collect_renderer(key: &str, value: &Value, out: &mut Collected) {
    if let Some((_, children)) = CONTAINERS.iter().find(|(name, _)| *name == key) {
        out.lists += 1;
        collect_items(array_at(value, &[children]), out);
        // The TV client pages lists with `continuations` instead of a
        // continuation item
        if out.continuation.is_none() {
            out.continuation = tv::next_continuation(value);
        }
        return;
    }
    if let Some((_, child)) = WRAPPERS.iter().find(|(name, _)| *name == key) {
        if let Some(child) = value.get(*child) {
            collect_item(child, out);
        }
        return;
    }
    let item = match key {
        "videoRenderer"
        | "compactVideoRenderer"
        | "gridVideoRenderer"
        | "playlistVideoRenderer"
        | "playlistPanelVideoRenderer"
        | "channelVideoPlayerRenderer" => video_renderer(value).map(SearchItem::Video),
        "channelRenderer" | "gridChannelRenderer" => {
            channel_renderer(value).map(SearchItem::Channel)
        }
        "playlistRenderer" | "gridPlaylistRenderer" | "compactPlaylistRenderer" => {
            playlist_renderer(value).map(SearchItem::Playlist)
        }
        "lockupViewModel" => lockup(value),
        "shortsLockupViewModel" => shorts_lockup(value).map(SearchItem::Video),
        "tileRenderer" => tv::tile(value),
        "continuationItemRenderer" | "continuationItemViewModel" => {
            if out.continuation.is_none() {
                out.continuation = continuation_token(value);
            }
            return;
        }
        _ => {
            log::debug!("Skipping InnerTube renderer {key}");
            return;
        }
    };
    match item {
        Some(item) => out.items.push(item),
        None => log::debug!("Skipping InnerTube {key} without an id"),
    }
}

/// The token of a continuation item.
fn continuation_token(value: &Value) -> Option<String> {
    let token = at(
        value,
        &["continuationEndpoint", "continuationCommand", "token"],
    )
    .or_else(|| {
        at(
            value,
            &[
                "continuationCommand",
                "innertubeCommand",
                "continuationCommand",
                "token",
            ],
        )
    })
    .or_else(|| find_key(value, "continuationCommand")?.get("token"))?;
    token.as_str().map(ToString::to_string)
}

/// The badges of a classic renderer: `(style, label)`.
fn badges(value: &Value) -> Vec<(String, String)> {
    array_at(value, &["badges"])
        .iter()
        .chain(array_at(value, &["ownerBadges"]))
        .filter_map(|badge| badge.get("metadataBadgeRenderer"))
        .map(|badge| {
            (
                str_at(badge, &["style"]).unwrap_or_default().to_string(),
                str_at(badge, &["label"]).unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// A classic video renderer (`videoRenderer`, `compactVideoRenderer`,
/// `gridVideoRenderer`, `playlistVideoRenderer`,
/// `playlistPanelVideoRenderer`, `channelVideoPlayerRenderer`).
fn video_renderer(value: &Value) -> Option<YtVideo> {
    let id = str_at(value, &["videoId"])?.to_string();
    let badges = badges(value);
    let time_status = array_at(value, &["thumbnailOverlays"])
        .iter()
        .find_map(|overlay| overlay.get("thumbnailOverlayTimeStatusRenderer"));
    let time_style = time_status.and_then(|status| str_at(status, &["style"]));

    let live = if badges
        .iter()
        .any(|(style, _)| style == "BADGE_STYLE_TYPE_LIVE_NOW")
        || time_style == Some("LIVE")
    {
        LiveStatus::Live
    } else if value.get("upcomingEventData").is_some() || time_style == Some("UPCOMING") {
        LiveStatus::Upcoming
    } else {
        LiveStatus::None
    };

    let duration_secs = str_at(value, &["lengthSeconds"])
        .and_then(|seconds| seconds.parse().ok())
        .or_else(|| text_at(value, &["lengthText"]).and_then(|text| parse_duration(&text)))
        .or_else(|| {
            time_status
                .and_then(|status| text_at(status, &["text"]))
                .and_then(|text| parse_duration(&text))
        })
        .filter(|_| live == LiveStatus::None);

    let description = text_at(value, &["descriptionSnippet"])
        .or_else(|| {
            array_at(value, &["detailedMetadataSnippets"])
                .iter()
                .find_map(|snippet| text_at(snippet, &["snippetText"]))
        })
        .or_else(|| text_at(value, &["description"]));

    // The avatar beside a search result, or a related video's.
    let avatar = at(
        value,
        &[
            "channelThumbnailSupportedRenderers",
            "channelThumbnailWithLinkRenderer",
            "thumbnail",
        ],
    )
    .or_else(|| at(value, &["channelThumbnail"]))
    .map(thumbnails)
    .unwrap_or_default();

    Some(YtVideo {
        title: text_at(value, &["title"]).unwrap_or_default(),
        channel: byline_channel(value).map(|channel| with_avatar(channel, avatar)),
        duration_secs,
        thumbnails: at(value, &["thumbnail"])
            .map(thumbnails)
            .unwrap_or_default(),
        view_count: text_at(value, &["viewCountText"])
            .or_else(|| text_at(value, &["shortViewCountText"]))
            .and_then(|text| parse_count(&text)),
        published_text: text_at(value, &["publishedTimeText"]),
        description,
        live,
        is_short: time_style == Some("SHORTS")
            || at(value, &["navigationEndpoint", "reelWatchEndpoint"]).is_some(),
        members_only: badges
            .iter()
            .any(|(style, _)| style == "BADGE_STYLE_TYPE_MEMBERS_ONLY"),
        id,
    })
}

/// A classic channel renderer (`channelRenderer`, `gridChannelRenderer`).
fn channel_renderer(value: &Value) -> Option<YtChannel> {
    let id = str_at(value, &["channelId"])?.to_string();
    let mut channel = YtChannel {
        title: text_at(value, &["title"]).unwrap_or_default(),
        handle: str_at(
            value,
            &["navigationEndpoint", "browseEndpoint", "canonicalBaseUrl"],
        )
        .and_then(handle_from_url),
        description: text_at(value, &["descriptionSnippet"]),
        thumbnails: at(value, &["thumbnail"])
            .map(thumbnails)
            .unwrap_or_default(),
        id,
        ..YtChannel::default()
    };
    // The search page puts the handle in `subscriberCountText` and the
    // subscribers in `videoCountText`, so read each by what it says.
    for key in ["subscriberCountText", "videoCountText"] {
        if let Some(text) = text_at(value, &[key]) {
            read_channel_stat(&mut channel, &text);
        }
    }
    Some(channel)
}

/// A Short (`shortsLockupViewModel`, a channel's Shorts tab or a shelf of
/// Shorts): its id, title, and views. A Short's list doesn't say how long
/// it is or who made it.
fn shorts_lockup(value: &Value) -> Option<YtVideo> {
    let id = str_at(
        value,
        &["onTap", "innertubeCommand", "reelWatchEndpoint", "videoId"],
    )
    .or_else(|| str_at(value, &["entityId"])?.strip_prefix("shorts-shelf-item-"))?
    .to_string();
    Some(YtVideo {
        title: text_at(value, &["overlayMetadata", "primaryText"]).unwrap_or_default(),
        view_count: text_at(value, &["overlayMetadata", "secondaryText"])
            .and_then(|text| parse_count(&text)),
        thumbnails: at(
            value,
            &["thumbnailViewModel", "thumbnailViewModel", "image"],
        )
        .map(thumbnails)
        .unwrap_or_default(),
        is_short: true,
        id,
        ..YtVideo::default()
    })
}

/// Fills a channel's handle, subscriber count, or video count from a stat
/// text (`@name`, `1.26M subscribers`, `1.5K videos`).
fn read_channel_stat(channel: &mut YtChannel, text: &str) {
    let lower = text.to_ascii_lowercase();
    if text.starts_with('@') {
        channel.handle.get_or_insert_with(|| text.to_string());
    } else if lower.contains("subscriber") {
        channel.subscriber_count = channel.subscriber_count.or_else(|| parse_count(text));
    } else if lower.contains("video") {
        channel.video_count = channel.video_count.or_else(|| parse_count(text));
    }
}

/// A classic playlist renderer (`playlistRenderer`, `gridPlaylistRenderer`,
/// `compactPlaylistRenderer`).
fn playlist_renderer(value: &Value) -> Option<YtPlaylist> {
    let id = str_at(value, &["playlistId"])?.to_string();
    let thumbnail = at(value, &["thumbnails"])
        .and_then(Value::as_array)
        .and_then(|list| list.first())
        .or_else(|| value.get("thumbnail"))
        .or_else(|| {
            at(
                value,
                &[
                    "thumbnailRenderer",
                    "playlistVideoThumbnailRenderer",
                    "thumbnail",
                ],
            )
        });
    let video_count = str_at(value, &["videoCount"])
        .and_then(|count| count.parse().ok())
        .or_else(|| {
            ["videoCountText", "videoCountShortText", "thumbnailText"]
                .iter()
                .find_map(|key| text_at(value, &[key]).and_then(|text| parse_count(&text)))
                .and_then(|count| u32::try_from(count).ok())
        });
    Some(YtPlaylist {
        title: text_at(value, &["title"]).unwrap_or_default(),
        kind: playlist_kind(&id, None),
        owner: byline_channel(value),
        video_count,
        thumbnails: thumbnail.map(thumbnails).unwrap_or_default(),
        description: None,
        id,
    })
}

fn playlist_kind(id: &str, content_type: Option<&str>) -> PlaylistKind {
    if content_type == Some("LOCKUP_CONTENT_TYPE_PODCAST") {
        PlaylistKind::Podcast
    } else if id.starts_with("RD") {
        PlaylistKind::Mix
    } else {
        PlaylistKind::Playlist
    }
}

/// A `lockupViewModel`: a video (playlist entries, channel uploads, related
/// videos) or a playlist (search results, channel playlists), told apart by
/// `contentType`.
fn lockup(value: &Value) -> Option<SearchItem> {
    let id = str_at(value, &["contentId"])?.to_string();
    let content_type = str_at(value, &["contentType"]).unwrap_or_default();
    let metadata = at(value, &["metadata", "lockupMetadataViewModel"]);
    let title = metadata
        .and_then(|metadata| text_at(metadata, &["title"]))
        .unwrap_or_default();
    let rows = metadata.map_or(&[][..], |metadata| {
        array_at(
            metadata,
            &["metadata", "contentMetadataViewModel", "metadataRows"],
        )
    });
    let image = at(value, &["contentImage", "thumbnailViewModel"]).or_else(|| {
        at(
            value,
            &[
                "contentImage",
                "collectionThumbnailViewModel",
                "primaryThumbnail",
                "thumbnailViewModel",
            ],
        )
    });
    let thumbnails = image
        .and_then(|image| image.get("image"))
        .map(thumbnails)
        .unwrap_or_default();
    let badges = image.map(lockup_badges).unwrap_or_default();

    match content_type {
        "LOCKUP_CONTENT_TYPE_VIDEO" => {
            let mut video = lockup_video(id, title, rows, thumbnails, &badges);
            let avatar = metadata.and_then(|metadata| avatar_channel(metadata, rows));
            video.channel = match (video.channel.take(), avatar) {
                // The avatar is the byline's channel's (not a collaborator's).
                (Some(channel), Some(avatar)) if avatar.id == channel.id => {
                    Some(with_avatar(channel, avatar.thumbnails))
                }
                (Some(channel), _) => Some(channel),
                (None, avatar) => avatar,
            };
            Some(SearchItem::Video(video))
        }
        "LOCKUP_CONTENT_TYPE_PLAYLIST" | "LOCKUP_CONTENT_TYPE_PODCAST" => {
            Some(SearchItem::Playlist(YtPlaylist {
                kind: playlist_kind(&id, Some(content_type)),
                owner: playlist_owner(rows),
                video_count: badges
                    .iter()
                    .find_map(|(_, text)| parse_count(text))
                    .and_then(|count| u32::try_from(count).ok()),
                thumbnails,
                description: rows
                    .iter()
                    .find(|row| {
                        str_at(row, &["lockupContentMetadataRowExtension", "contentType"])
                            == Some("METADATA_ROW_CONTENT_TYPE_DESCRIPTION")
                    })
                    .and_then(|row| row_texts(row).next()),
                title,
                id,
            }))
        }
        "LOCKUP_CONTENT_TYPE_CHANNEL" if id.starts_with("UC") => {
            let texts = || rows.iter().flat_map(row_texts);
            Some(SearchItem::Channel(YtChannel {
                handle: texts().find(|text| text.starts_with('@') && text.len() > 1),
                subscriber_count: texts()
                    .find(|text| text.to_ascii_lowercase().contains("subscriber"))
                    .and_then(|text| parse_count(&text)),
                thumbnails,
                title,
                id,
                ..YtChannel::default()
            }))
        }
        other => {
            log::debug!("Skipping InnerTube lockupViewModel of content type {other:?}");
            None
        }
    }
}

/// The texts of a metadata row's parts.
fn row_texts(row: &Value) -> impl Iterator<Item = String> + '_ {
    array_at(row, &["metadataParts"])
        .iter()
        .filter_map(|part| text_at(part, &["text"]))
}

/// The channel a metadata part links to.
fn linked_channel(part: &Value) -> Option<YtChannelRef> {
    let text = part.get("text")?;
    let name = text_at(part, &["text"])?;
    let runs = text.get("commandRuns")?;
    channel_link(runs, name)
}

/// The channel a lockup's avatar links to, with the avatar. It names the
/// channel of a lockup whose byline isn't a link (related videos): the
/// byline's first part is the name.
fn avatar_channel(metadata: &Value, rows: &[Value]) -> Option<YtChannelRef> {
    let avatar = at(metadata, &["image", "decoratedAvatarViewModel"])?;
    let image = at(avatar, &["avatar", "avatarViewModel", "image"])
        .map(thumbnails)
        .unwrap_or_default();
    // Without a byline (a channel page's shelves) the first part is a stat:
    // the name stays empty (see `fill_channel`).
    let name = rows
        .first()
        .and_then(|row| array_at(row, &["metadataParts"]).first())
        .and_then(|part| text_at(part, &["text"]))
        .filter(|text| !is_published_text(text) && parse_count(text).is_none())
        .unwrap_or_default();
    channel_link(avatar.get("rendererContext")?, name).map(|channel| with_avatar(channel, image))
}

/// A playlist lockup's owner.
///
/// The byline row is `[channel, kind]` ("Blender", "Playlist"), both parts
/// linking to the channel. On a channel's own page it is just `[kind]`: the
/// channel's id is known, its name isn't (the name is empty; see
/// [`fill_channel`]).
fn playlist_owner(rows: &[Value]) -> Option<YtChannelRef> {
    let byline = rows
        .first()
        .map_or(&[][..], |row| array_at(row, &["metadataParts"]));
    let (kind, names) = byline.split_last()?;
    names
        .iter()
        .chain(
            rows.iter()
                .skip(1)
                .flat_map(|row| array_at(row, &["metadataParts"])),
        )
        .find_map(linked_channel)
        .or_else(|| {
            linked_channel(kind).map(|channel| YtChannelRef {
                name: String::new(),
                ..channel
            })
        })
}

/// Fills in what a channel's own page leaves out of its items: the name of
/// the channel where only its id is known, and, with `missing`, the channel
/// of videos and the owner of playlists that name none.
pub fn fill_channel(item: &mut SearchItem, channel: &YtChannelRef, missing: bool) {
    let slot = match item {
        SearchItem::Video(video) => &mut video.channel,
        SearchItem::Playlist(playlist) => &mut playlist.owner,
        SearchItem::Channel(_) => return,
    };
    match slot {
        Some(known) if known.name.is_empty() && known.id == channel.id => {
            *known = channel.clone();
        }
        None if missing => *slot = Some(channel.clone()),
        Some(_) | None => {}
    }
}

/// A lockup's thumbnail badges: `(style, text)`.
fn lockup_badges(image: &Value) -> Vec<(String, String)> {
    array_at(image, &["overlays"])
        .iter()
        .flat_map(|overlay| {
            array_at(
                overlay,
                &["thumbnailOverlayBadgeViewModel", "thumbnailBadges"],
            )
            .iter()
            .chain(array_at(
                overlay,
                &["thumbnailBottomOverlayViewModel", "badges"],
            ))
        })
        .filter_map(|badge| badge.get("thumbnailBadgeViewModel"))
        .map(|badge| {
            (
                str_at(badge, &["badgeStyle"])
                    .unwrap_or_default()
                    .to_string(),
                str_at(badge, &["text"]).unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// Whether a metadata text is a publish time ("3 weeks ago", "Streamed 12 days
/// ago", "13y ago", "Premiered …", "Scheduled for …").
fn is_published_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.ends_with(" ago")
        || ["streamed", "premiere", "scheduled"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

fn lockup_video(
    id: String,
    title: String,
    rows: &[Value],
    thumbnails: Vec<Thumbnail>,
    badges: &[(String, String)],
) -> YtVideo {
    let mut video = YtVideo {
        id,
        title,
        thumbnails,
        ..YtVideo::default()
    };
    for part in rows
        .iter()
        .flat_map(|row| array_at(row, &["metadataParts"]))
    {
        if video.channel.is_none()
            && let Some(channel) = linked_channel(part)
        {
            video.channel = Some(channel);
            continue;
        }
        let Some(text) = text_at(part, &["text"]) else {
            continue;
        };
        if is_published_text(&text) {
            video.published_text.get_or_insert(text);
        } else if video.view_count.is_none()
            && let Some(count) = parse_count(&text)
        {
            video.view_count = Some(count);
        }
    }
    for (style, text) in badges {
        let upper = text.to_ascii_uppercase();
        if style.ends_with("_LIVE") || upper == "LIVE" {
            video.live = LiveStatus::Live;
        } else if style.ends_with("_UPCOMING") || upper == "UPCOMING" {
            video.live = LiveStatus::Upcoming;
        } else if upper == "SHORTS" || style.ends_with("_SHORTS") {
            video.is_short = true;
        } else if style.contains("MEMBERS") {
            video.members_only = true;
        } else if let Some(duration) = parse_duration(text) {
            video.duration_secs.get_or_insert(duration);
        }
    }
    if video.live != LiveStatus::None {
        video.duration_secs = None;
    }
    video
}

// ---------------------------------------------------------------------------
// Responses

/// The `visitorData` a response carries: `responseContext.visitorData` (sent
/// when the request had none), else the `visitor_data` tracking parameter.
#[must_use]
pub fn visitor_data(response: &Value) -> Option<String> {
    str_at(response, &["responseContext", "visitorData"])
        .or_else(|| {
            array_at(response, &["responseContext", "serviceTrackingParams"])
                .iter()
                .flat_map(|service| array_at(service, &["params"]))
                .find(|param| str_at(param, &["key"]) == Some("visitor_data"))
                .and_then(|param| str_at(param, &["value"]))
        })
        .filter(|data| !data.is_empty())
        .map(ToString::to_string)
}

/// Whether the response says the request was signed in (`Some(true)`),
/// signed out (`Some(false)`), or neither (`None`):
/// `mainAppWebResponseContext.loggedOut`, else the `logged_in` tracking
/// parameter (`1` or `0`).
#[must_use]
pub fn session_state(response: &Value) -> Option<bool> {
    at(
        response,
        &["responseContext", "mainAppWebResponseContext", "loggedOut"],
    )
    .and_then(Value::as_bool)
    .map(|logged_out| !logged_out)
    .or_else(|| {
        array_at(response, &["responseContext", "serviceTrackingParams"])
            .iter()
            .flat_map(|service| array_at(service, &["params"]))
            .find(|param| str_at(param, &["key"]) == Some("logged_in"))
            .and_then(|param| match str_at(param, &["value"]) {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            })
    })
}

/// Whether the response says the request was signed out
/// (`mainAppWebResponseContext.loggedOut`, or a `logged_in` tracking
/// parameter of `0`).
#[must_use]
pub fn is_signed_out(response: &Value) -> bool {
    session_state(response) == Some(false)
}

/// Whether the response is a `player` answer asking to sign in
/// (`playabilityStatus.status` is `LOGIN_REQUIRED`: a bot check, an age
/// gate, or a private video).
#[must_use]
pub fn is_login_required(response: &Value) -> bool {
    str_at(response, &["playabilityStatus", "status"]) == Some("LOGIN_REQUIRED")
}

/// The text of the response's first `ERROR` alert.
#[must_use]
pub fn error_alert(response: &Value) -> Option<String> {
    array_at(response, &["alerts"])
        .iter()
        .filter_map(|alert| {
            alert
                .get("alertRenderer")
                .or_else(|| alert.get("alertWithButtonRenderer"))
        })
        .find(|alert| str_at(alert, &["type"]) == Some("ERROR"))
        .map(|alert| text_at(alert, &["text"]).unwrap_or_else(|| "Unknown error".to_string()))
}

/// Whether the response is a sign-in prompt instead of content.
///
/// An account feed requested signed out answers no contents, the web
/// client's `backgroundPromoRenderer`, or the TV client's
/// `genericPromoRenderer` whose button signs in, without any item.
#[must_use]
pub fn is_sign_in_prompt(response: &Value) -> bool {
    response.get("contents").is_none_or(|contents| {
        let prompt = find_key(contents, "backgroundPromoRenderer").is_some()
            || find_key(contents, "genericPromoRenderer")
                .is_some_and(|promo| find_key(promo, "signInEndpoint").is_some());
        prompt
            && find_key(contents, "lockupViewModel").is_none()
            && find_key(contents, "tileRenderer").is_none()
    })
}

/// The items of a continuation response: `appendContinuationItemsAction` or
/// `reloadContinuationItemsCommand` in `onResponseReceivedActions` (browse),
/// `onResponseReceivedCommands` (search), or `onResponseReceivedEndpoints`
/// (next).
fn continuation_items(response: &Value) -> Vec<&Value> {
    [
        "onResponseReceivedActions",
        "onResponseReceivedCommands",
        "onResponseReceivedEndpoints",
    ]
    .iter()
    .flat_map(|key| array_at(response, &[key]))
    .flat_map(|action| {
        [
            "appendContinuationItemsAction",
            "reloadContinuationItemsCommand",
        ]
        .iter()
        .flat_map(|kind| array_at(action, &[kind, "continuationItems"]))
    })
    .collect()
}

/// A continuation page (search, channel tab, playlist, or related videos).
/// A response without continuation items is an empty last page.
#[must_use]
pub fn continuation(response: &Value) -> ItemsPage<SearchItem> {
    let mut out = Collected::default();
    for item in continuation_items(response) {
        collect_item(item, &mut out);
    }
    out.into_page()
}

/// A continuation page of videos only (playlist or related videos).
#[must_use]
pub fn video_continuation(response: &Value) -> ItemsPage<YtVideo> {
    let mut out = Collected::default();
    for item in continuation_items(response) {
        collect_item(item, &mut out);
    }
    out.into_videos()
}

/// The first page of a search.
///
/// # Errors
///
/// * If the response has no results list
pub fn search(response: &Value) -> Result<SearchResults, ParseError> {
    let list = at(
        response,
        &[
            "contents",
            "twoColumnSearchResultsRenderer",
            "primaryContents",
        ],
    )
    .ok_or(ParseError::Missing {
        endpoint: "search",
        what: "results",
    })?;
    let mut out = Collected::default();
    collect_item(list, &mut out);
    Ok(SearchResults {
        estimated_results: str_at(response, &["estimatedResults"])
            .and_then(|count| count.parse().ok()),
        page: out.into_page(),
    })
}

/// The selected tab's content of a browse response.
fn selected_tab(response: &Value) -> Option<&Value> {
    array_at(
        response,
        &["contents", "twoColumnBrowseResultsRenderer", "tabs"],
    )
    .iter()
    .filter_map(|tab| {
        tab.get("tabRenderer")
            .or_else(|| tab.get("expandableTabRenderer"))
    })
    .find(|tab| tab.get("selected").and_then(Value::as_bool) == Some(true))
}

/// Compares browse `params`, which `YouTube` sends with or without
/// percent-encoded padding.
fn same_params(a: &str, b: &str) -> bool {
    a.replace("%3D", "=") == b.replace("%3D", "=")
}

/// The channel a channel browse response describes.
fn channel_header(response: &Value) -> Option<YtChannel> {
    let metadata = at(response, &["metadata", "channelMetadataRenderer"]);
    let header = at(
        response,
        &[
            "header",
            "pageHeaderRenderer",
            "content",
            "pageHeaderViewModel",
        ],
    );
    let legacy = at(response, &["header", "c4TabbedHeaderRenderer"]);

    let id = metadata
        .and_then(|metadata| str_at(metadata, &["externalId"]))
        .or_else(|| legacy.and_then(|legacy| str_at(legacy, &["channelId"])))?
        .to_string();
    let mut channel = YtChannel {
        id,
        title: metadata
            .and_then(|metadata| str_at(metadata, &["title"]))
            .map(ToString::to_string)
            .or_else(|| {
                header
                    .and_then(|header| text_at(header, &["title", "dynamicTextViewModel", "text"]))
            })
            .or_else(|| legacy.and_then(|legacy| text_at(legacy, &["title"])))
            .unwrap_or_default(),
        handle: metadata
            .and_then(|metadata| {
                str_at(metadata, &["vanityChannelUrl"])
                    .or_else(|| array_at(metadata, &["ownerUrls"]).first()?.as_str())
            })
            .and_then(handle_from_url)
            .or_else(|| legacy.and_then(|legacy| text_at(legacy, &["channelHandleText"]))),
        description: metadata
            .and_then(|metadata| str_at(metadata, &["description"]))
            .map(str::trim)
            .filter(|description| !description.is_empty())
            .map(ToString::to_string),
        thumbnails: metadata
            .and_then(|metadata| metadata.get("avatar"))
            .or_else(|| {
                header.and_then(|header| {
                    at(
                        header,
                        &[
                            "image",
                            "decoratedAvatarViewModel",
                            "avatar",
                            "avatarViewModel",
                            "image",
                        ],
                    )
                })
            })
            .or_else(|| legacy.and_then(|legacy| legacy.get("avatar")))
            .map(thumbnails)
            .unwrap_or_default(),
        banner: header
            .and_then(|header| at(header, &["banner", "imageBannerViewModel", "image"]))
            .or_else(|| legacy.and_then(|legacy| legacy.get("banner")))
            .map(thumbnails)
            .unwrap_or_default(),
        ..YtChannel::default()
    };
    if let Some(header) = header {
        let stats = array_at(
            header,
            &["metadata", "contentMetadataViewModel", "metadataRows"],
        )
        .iter()
        .flat_map(row_texts)
        .collect::<Vec<_>>();
        for text in stats {
            read_channel_stat(&mut channel, &text);
        }
    }
    if let Some(legacy) = legacy {
        for key in ["subscriberCountText", "videosCountText"] {
            if let Some(text) = text_at(legacy, &[key]) {
                read_channel_stat(&mut channel, &text);
            }
        }
    }
    Some(channel)
}

/// The tabs a channel browse response lists, in order: the ones
/// [`ChannelTab`] names (not Posts, Store, Courses, …), told by their URL's
/// last segment (`/@name/videos`) or their `params`.
fn channel_tabs(response: &Value) -> Vec<ChannelTab> {
    let mut tabs = vec![];
    for tab in array_at(
        response,
        &["contents", "twoColumnBrowseResultsRenderer", "tabs"],
    )
    .iter()
    .filter_map(|tab| tab.get("tabRenderer"))
    {
        let endpoint = tab.get("endpoint");
        let segment = endpoint
            .and_then(|endpoint| {
                str_at(endpoint, &["commandMetadata", "webCommandMetadata", "url"])
            })
            .and_then(|url| url.rsplit('/').next());
        let params = endpoint.and_then(|endpoint| str_at(endpoint, &["browseEndpoint", "params"]));
        let found = ChannelTab::ALL.into_iter().find(|known| {
            segment == Some(known.url_segment())
                || params.is_some_and(|params| same_params(params, known.params()))
        });
        if let Some(found) = found
            && !tabs.contains(&found)
        {
            tabs.push(found);
        }
    }
    tabs
}

/// The order a sort chip's label names (`YouTube` is asked in English).
fn chip_sort(label: &str) -> Option<ChannelSort> {
    match label.trim().to_ascii_lowercase().as_str() {
        "latest" | "newest" | "recently uploaded" => Some(ChannelSort::Latest),
        "popular" | "most popular" => Some(ChannelSort::Popular),
        "oldest" | "date added (oldest)" => Some(ChannelSort::Oldest),
        _ => None,
    }
}

/// Every value of `key` under `value`, depth first in document order.
fn find_all<'a>(value: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match value {
        Value::Object(map) => {
            for (name, child) in map {
                if name == key {
                    out.push(child);
                } else {
                    find_all(child, key, out);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                find_all(child, key, out);
            }
        }
        _ => {}
    }
}

/// The sort chips under `value` (`chipViewModel`s, or the older
/// `chipCloudChipRenderer`s) that name an order, each with the token that
/// reloads the list sorted that way.
fn sort_chips(value: &Value) -> Vec<YtSortChip> {
    let mut chips = vec![];
    find_all(value, "chipViewModel", &mut chips);
    find_all(value, "chipCloudChipRenderer", &mut chips);
    let mut sorts: Vec<YtSortChip> = vec![];
    for chip in chips {
        let Some(sort) = chip
            .get("text")
            .and_then(text)
            .as_deref()
            .and_then(chip_sort)
        else {
            continue;
        };
        let Some(token) = find_key(chip, "continuationCommand")
            .and_then(|command| command.get("token"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if sorts.iter().all(|known| known.sort != sort) {
            sorts.push(YtSortChip {
                sort,
                token: token.to_string(),
                selected: chip
                    .get("selected")
                    .or_else(|| chip.get("isSelected"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            });
        }
    }
    sorts
}

/// The continuation token of a channel's about: the panel its header's
/// description opens.
fn about_continuation(response: &Value) -> Option<String> {
    let header = at(
        response,
        &[
            "header",
            "pageHeaderRenderer",
            "content",
            "pageHeaderViewModel",
        ],
    )?;
    let panel = at(
        header,
        &[
            "description",
            "descriptionPreviewViewModel",
            "rendererContext",
            "commandContext",
            "onTap",
        ],
    )
    .or_else(|| {
        at(
            header,
            &[
                "attribution",
                "attributionViewModel",
                "suffix",
                "commandRuns",
            ],
        )
    })?;
    find_key(panel, "continuationCommand")?
        .get("token")?
        .as_str()
        .map(ToString::to_string)
}

/// The shelves of a home tab's content: each `shelfRenderer` a titled shelf
/// of its items, and items outside a shelf (a featured video) untitled
/// shelves of their own. Shelves of nothing known (posts) are left out.
fn shelves(content: &Value) -> Vec<YtShelf> {
    let mut shelves = vec![];
    let sections = array_at(content, &["sectionListRenderer", "contents"]);
    for section in sections {
        let parts = section.get("itemSectionRenderer").map_or_else(
            || std::slice::from_ref(section),
            |items| array_at(items, &["contents"]),
        );
        for part in parts {
            let shelf = part
                .get("shelfRenderer")
                .or_else(|| part.get("richShelfRenderer"))
                .or_else(|| part.get("reelShelfRenderer"));
            let mut out = Collected::default();
            let title = if let Some(shelf) = shelf {
                if let Some(content) = shelf.get("content") {
                    collect_item(content, &mut out);
                }
                collect_items(array_at(shelf, &["contents"]), &mut out);
                collect_items(array_at(shelf, &["items"]), &mut out);
                text_at(shelf, &["title"])
            } else {
                collect_item(part, &mut out);
                None
            };
            if !out.items.is_empty() {
                shelves.push(YtShelf {
                    title,
                    items: out.items,
                });
            }
        }
    }
    shelves
}

/// A channel browse response: the channel, and the selected tab's first page
/// when its `params` are `expected` (or, without, whichever is selected).
fn channel_response(
    response: &Value,
    expected: Option<&str>,
    home: bool,
) -> Result<ChannelPage, ParseError> {
    if let Some(alert) = error_alert(response) {
        return Err(ParseError::Alert(alert));
    }
    let channel = channel_header(response).ok_or(ParseError::Missing {
        endpoint: "browse",
        what: "channel metadata",
    })?;
    let mut out = Collected::default();
    let mut sorts = vec![];
    let mut home_shelves = vec![];
    if let Some(selected) = selected_tab(response) {
        let params = str_at(selected, &["endpoint", "browseEndpoint", "params"]);
        let wanted = expected.is_none_or(|expected| {
            params.is_some_and(|params| same_params(params, expected))
        });
        if let (true, Some(content)) = (wanted, selected.get("content")) {
            collect_item(content, &mut out);
            sorts = sort_chips(content);
            if home {
                home_shelves = shelves(content);
            }
        } else if !wanted {
            log::debug!(
                "The channel {} has no tab with params {expected:?}",
                channel.id
            );
        }
    }
    let channel_ref = YtChannelRef {
        id: channel.id.clone(),
        name: channel.title.clone(),
        handle: channel.handle.clone(),
        thumbnails: channel.thumbnails.clone(),
    };
    // The home page's shelves mix in other channels' items.
    for item in &mut out.items {
        fill_channel(item, &channel_ref, !home);
    }
    for shelf in &mut home_shelves {
        for item in &mut shelf.items {
            fill_channel(item, &channel_ref, false);
        }
    }
    Ok(ChannelPage {
        tabs: channel_tabs(response),
        about_continuation: about_continuation(response),
        channel,
        page: out.into_page(),
        sorts,
        shelves: home_shelves,
    })
}

/// A channel tab's first page, with the channel's tabs, the tab's sort
/// chips, its about's token, and (on [`ChannelTab::Home`]) its shelves.
///
/// When the channel has no such tab, `YouTube` answers with its home tab;
/// that is an empty page here, not the home page's items.
///
/// # Errors
///
/// * If the response is an error alert
/// * If the response doesn't describe a channel
pub fn channel(response: &Value, tab: ChannelTab) -> Result<ChannelPage, ParseError> {
    let home = tab == ChannelTab::Home;
    channel_response(response, (!home).then(|| tab.params()), home)
}

/// The first page of a channel's search (`browse` with
/// [`CHANNEL_SEARCH_PARAMS`] and a `query`).
///
/// # Errors
///
/// * If the response is an error alert
/// * If the response doesn't describe a channel
pub fn channel_search(response: &Value) -> Result<ChannelPage, ParseError> {
    channel_response(response, Some(CHANNEL_SEARCH_PARAMS), false)
}

/// A channel tab's first page sorted by a chip (the `browse` continuation
/// of its token): the items `YouTube` reloads the list with, and the chips
/// again.
#[must_use]
pub fn sorted_continuation(response: &Value) -> (ItemsPage<SearchItem>, Vec<YtSortChip>) {
    let mut out = Collected::default();
    for item in continuation_items(response) {
        collect_item(item, &mut out);
    }
    (out.into_page(), sort_chips(response))
}

/// A channel's about: the `aboutChannelViewModel` its about's continuation
/// answers with. `None` when the response has none.
#[must_use]
pub fn channel_about(response: &Value) -> Option<ChannelAbout> {
    let about = continuation_items(response)
        .into_iter()
        .find_map(|item| find_key(item, "aboutChannelViewModel"))?;
    let count = |key| text_at(about, &[key]).and_then(|text| parse_count(&text));
    let links = array_at(about, &["links"])
        .iter()
        .filter_map(|link| link.get("channelExternalLinkViewModel"))
        .filter_map(|link| {
            let shown = text_at(link, &["link"])?;
            let url = array_at(link, &["link", "commandRuns"])
                .iter()
                .find_map(link_target)
                .unwrap_or_else(|| {
                    if shown.contains("://") {
                        shown.clone()
                    } else {
                        format!("https://{shown}")
                    }
                });
            Some(ChannelLink {
                title: text_at(link, &["title"]).unwrap_or(shown),
                url,
            })
        })
        .collect();
    Some(ChannelAbout {
        description: str_at(about, &["description"])
            .map(str::trim)
            .filter(|description| !description.is_empty())
            .map(ToString::to_string),
        links,
        joined_at: text_at(about, &["joinedDateText"]).and_then(|text| parse_date_text(&text)),
        view_count: count("viewCountText"),
        video_count: count("videoCountText"),
        subscriber_count: count("subscriberCountText"),
        country: text_at(about, &["country"]),
        url: str_at(about, &["canonicalChannelUrl"]).map(|url| url.replace("http://", "https://")),
        banner: None,
    })
}

/// A playlist browse response's first page: the playlist `id` and its videos.
///
/// # Errors
///
/// * If the response is an error alert ("The playlist does not exist.")
/// * If the response has no playlist contents
pub fn playlist(response: &Value, id: &str) -> Result<PlaylistPage, ParseError> {
    if let Some(alert) = error_alert(response) {
        return Err(ParseError::Alert(alert));
    }
    let content = selected_tab(response)
        .or_else(|| {
            array_at(
                response,
                &["contents", "twoColumnBrowseResultsRenderer", "tabs"],
            )
            .first()
            .and_then(|tab| tab.get("tabRenderer"))
        })
        .and_then(|tab| tab.get("content"))
        .ok_or(ParseError::Missing {
            endpoint: "browse",
            what: "playlist contents",
        })?;
    let mut out = Collected::default();
    collect_item(content, &mut out);
    Ok(PlaylistPage {
        playlist: playlist_header(response, id),
        page: out.into_videos(),
    })
}

/// The playlist a playlist browse response describes: the metadata, the
/// header, the sidebar, and the microformat each have part of it.
fn playlist_header(response: &Value, id: &str) -> YtPlaylist {
    let metadata = at(response, &["metadata", "playlistMetadataRenderer"]);
    let header = at(
        response,
        &[
            "header",
            "pageHeaderRenderer",
            "content",
            "pageHeaderViewModel",
        ],
    );
    let sidebar = array_at(response, &["sidebar", "playlistSidebarRenderer", "items"]);
    let primary = sidebar
        .iter()
        .find_map(|item| item.get("playlistSidebarPrimaryInfoRenderer"));
    let owner_renderer = sidebar.iter().find_map(|item| {
        at(
            item,
            &[
                "playlistSidebarSecondaryInfoRenderer",
                "videoOwner",
                "videoOwnerRenderer",
            ],
        )
    });
    let header_rows = header.map_or(&[][..], |header| {
        array_at(
            header,
            &["metadata", "contentMetadataViewModel", "metadataRows"],
        )
    });
    let header_parts = || {
        header_rows
            .iter()
            .flat_map(|row| array_at(row, &["metadataParts"]))
    };

    let owner = owner_renderer
        .and_then(|owner| channel_from_runs(owner.get("title")?))
        .or_else(|| {
            header_parts().find_map(|part| {
                let text = part
                    .get("avatarStack")
                    .and_then(|stack| find_key(stack, "text"))?;
                let name = text_at(text, &[])?;
                let name = name.strip_prefix("by ").unwrap_or(&name).to_string();
                channel_link(text.get("commandRuns")?, name)
            })
        });
    let video_count = primary
        .and_then(|primary| array_at(primary, &["stats"]).first())
        .and_then(text)
        .or_else(|| {
            header_parts()
                .filter_map(|part| text_at(part, &["text"]))
                .find(|text| text.to_ascii_lowercase().contains("video"))
        })
        .and_then(|text| parse_count(&text))
        .and_then(|count| u32::try_from(count).ok());
    let thumbnails = at(
        response,
        &["microformat", "microformatDataRenderer", "thumbnail"],
    )
    .or_else(|| {
        primary.and_then(|primary| {
            at(
                primary,
                &[
                    "thumbnailRenderer",
                    "playlistVideoThumbnailRenderer",
                    "thumbnail",
                ],
            )
        })
    })
    .map(thumbnails)
    .unwrap_or_default();

    YtPlaylist {
        id: id.to_string(),
        title: metadata
            .and_then(|metadata| str_at(metadata, &["title"]))
            .map(ToString::to_string)
            .or_else(|| {
                str_at(response, &["header", "pageHeaderRenderer", "pageTitle"])
                    .map(ToString::to_string)
            })
            .or_else(|| primary.and_then(|primary| text_at(primary, &["title"])))
            .unwrap_or_default(),
        kind: playlist_kind(id, None),
        owner,
        video_count,
        thumbnails,
        description: metadata
            .and_then(|metadata| str_at(metadata, &["description"]))
            .map(str::trim)
            .filter(|description| !description.is_empty())
            .map(ToString::to_string),
    }
}

/// A watch page (`next`).
///
/// # Errors
///
/// * If the response has no watch results or no video id
pub fn watch(response: &Value) -> Result<WatchPage, ParseError> {
    let results =
        at(response, &["contents", "twoColumnWatchNextResults"]).ok_or(ParseError::Missing {
            endpoint: "next",
            what: "watch results",
        })?;
    let id = str_at(
        response,
        &["currentVideoEndpoint", "watchEndpoint", "videoId"],
    )
    .ok_or(ParseError::Missing {
        endpoint: "next",
        what: "video id",
    })?
    .to_string();
    let contents = array_at(results, &["results", "results", "contents"]);
    let primary = contents
        .iter()
        .find_map(|item| item.get("videoPrimaryInfoRenderer"));
    let secondary = contents
        .iter()
        .find_map(|item| item.get("videoSecondaryInfoRenderer"));
    let owner = secondary.and_then(|secondary| at(secondary, &["owner", "videoOwnerRenderer"]));
    let view_count =
        primary.and_then(|primary| at(primary, &["viewCount", "videoViewCountRenderer"]));

    let video = YtVideo {
        id,
        title: primary
            .and_then(|primary| text_at(primary, &["title"]))
            .unwrap_or_default(),
        channel: owner.and_then(|owner| {
            let avatar = owner.get("thumbnail").map(thumbnails).unwrap_or_default();
            Some(with_avatar(channel_from_runs(owner.get("title")?)?, avatar))
        }),
        duration_secs: None,
        thumbnails: vec![],
        view_count: view_count
            .and_then(|count| text_at(count, &["viewCount"]))
            .and_then(|text| parse_count(&text)),
        published_text: primary.and_then(|primary| text_at(primary, &["relativeDateText"])),
        description: secondary.and_then(|secondary| {
            at(secondary, &["attributedDescription"])
                .and_then(linked_text)
                .or_else(|| text_at(secondary, &["description"]))
        }),
        live: if view_count
            .and_then(|count| count.get("isLive"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            LiveStatus::Live
        } else {
            LiveStatus::None
        },
        is_short: false,
        members_only: false,
    };

    let mut related = Collected::default();
    if let Some(secondary_results) = at(results, &["secondaryResults"]) {
        collect_item(secondary_results, &mut related);
    }

    let playlist = at(results, &["playlist", "playlist"]).and_then(playlist_panel);

    let chapters = marker_chapters(response).unwrap_or_else(|| {
        video
            .description
            .as_deref()
            .map(chapters_from_description)
            .unwrap_or_default()
    });

    Ok(WatchPage {
        published_at: primary
            .and_then(|primary| text_at(primary, &["dateText"]))
            .and_then(|text| parse_date_text(&text)),
        channel_subscriber_count: owner
            .and_then(|owner| text_at(owner, &["subscriberCountText"]))
            .and_then(|text| parse_count(&text)),
        like_count: primary.and_then(like_count),
        chapters,
        video,
        related: related.into_videos(),
        playlist,
    })
}

/// The playlist panel a watch page opened with a playlist has.
fn playlist_panel(panel: &Value) -> Option<PlaylistPanel> {
    let id = str_at(panel, &["playlistId"])?.to_string();
    let mut videos = Collected::default();
    collect_items(array_at(panel, &["contents"]), &mut videos);
    Some(PlaylistPanel {
        playlist: YtPlaylist {
            kind: playlist_kind(&id, None),
            title: str_at(panel, &["title"])
                .map(ToString::to_string)
                .unwrap_or_default(),
            owner: byline_channel(panel),
            video_count: panel
                .get("totalVideos")
                .and_then(Value::as_u64)
                .and_then(|count| u32::try_from(count).ok()),
            thumbnails: vec![],
            description: None,
            id,
        },
        videos: videos.into_videos().items,
        current_index: panel
            .get("currentIndex")
            .and_then(Value::as_u64)
            .and_then(|index| u32::try_from(index).ok()),
    })
}

/// How many likes a watch page's like button counts: its accessibility text
/// ("like this video along with 13,345 other people") is exact, its title
/// ("13K") rounded.
fn like_count(primary: &Value) -> Option<u64> {
    let button = find_key(primary, "likeButtonViewModel")?;
    let model = find_key(button, "buttonViewModel")?;
    str_at(model, &["accessibilityText"])
        .and_then(|text| {
            let lower = text.to_ascii_lowercase();
            let (_, count) = lower.split_once("along with ")?;
            parse_count(count)
        })
        .or_else(|| text_at(model, &["title"]).and_then(|text| parse_count(&text)))
}

/// Which chapter markers a watch page has, best first: the ones its
/// description lists, then the ones `YouTube` made.
const CHAPTER_PANELS: &[(&str, &str)] = &[
    (
        "engagement-panel-macro-markers-description-chapters",
        "DESCRIPTION_CHAPTERS",
    ),
    (
        "engagement-panel-macro-markers-auto-chapters",
        "AUTO_CHAPTERS",
    ),
];

/// A watch page's chapters: its macro markers panel's
/// (`macroMarkersListItemRenderer`), else the player bar's markers
/// (`chapterRenderer`). `None` when it has neither.
fn marker_chapters(response: &Value) -> Option<Vec<Chapter>> {
    let panels = array_at(response, &["engagementPanels"]);
    let markers = array_at(
        response,
        &[
            "playerOverlays",
            "playerOverlayRenderer",
            "decoratedPlayerBarRenderer",
            "decoratedPlayerBarRenderer",
            "playerBar",
            "multiMarkersPlayerBarRenderer",
            "markersMap",
        ],
    );
    CHAPTER_PANELS.iter().find_map(|(panel_id, marker_key)| {
        let panel = panels.iter().find_map(|panel| {
            let panel = panel.get("engagementPanelSectionListRenderer")?;
            (str_at(panel, &["panelIdentifier"]) == Some(panel_id))
                .then(|| at(panel, &["content", "macroMarkersListRenderer", "contents"]))?
        });
        let chapters = panel
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| macro_marker(item.get("macroMarkersListItemRenderer")?))
                    .collect::<Vec<_>>()
            })
            .filter(|chapters| !chapters.is_empty())
            .or_else(|| {
                let marker = markers
                    .iter()
                    .find(|marker| str_at(marker, &["key"]) == Some(marker_key))?;
                let chapters = array_at(marker, &["value", "chapters"])
                    .iter()
                    .filter_map(|chapter| player_bar_chapter(chapter.get("chapterRenderer")?))
                    .collect::<Vec<_>>();
                (!chapters.is_empty()).then_some(chapters)
            })?;
        Some(chapters)
    })
}

/// A chapter of the macro markers panel: its title, its start (the tap's
/// `startTimeSeconds`, else its time text), and its frame.
fn macro_marker(marker: &Value) -> Option<Chapter> {
    let start = at(marker, &["onTap", "watchEndpoint", "startTimeSeconds"])
        .and_then(Value::as_u64)
        .or_else(|| text_at(marker, &["timeDescription"]).and_then(|text| parse_duration(&text)))?;
    #[allow(clippy::cast_precision_loss)]
    Some(Chapter {
        title: text_at(marker, &["title"])?,
        start: start as f64,
        thumbnails: marker.get("thumbnail").map(thumbnails).unwrap_or_default(),
    })
}

/// A chapter of the player bar: its title, its start (in milliseconds), and
/// its frame.
fn player_bar_chapter(chapter: &Value) -> Option<Chapter> {
    let millis = chapter.get("timeRangeStartMillis")?.as_u64()?;
    #[allow(clippy::cast_precision_loss)]
    Some(Chapter {
        title: text_at(chapter, &["title"])?,
        start: millis as f64 / 1000.0,
        thumbnails: chapter.get("thumbnail").map(thumbnails).unwrap_or_default(),
    })
}

/// The reason of a `playabilityStatus`: `reason`, else the error screen's.
fn playability_reason(status: &Value) -> Option<String> {
    str_at(status, &["reason"])
        .map(ToString::to_string)
        .or_else(|| {
            at(
                status,
                &["errorScreen", "playerErrorMessageRenderer", "reason"],
            )
            .and_then(text)
        })
        .or_else(|| {
            at(
                status,
                &[
                    "errorScreen",
                    "playerInterstitialRenderer",
                    "content",
                    "interstitialViewModel",
                    "title",
                ],
            )
            .and_then(text)
        })
}

/// The `player` endpoint's metadata and playability, classified for a client
/// in country `gl`.
///
/// # Errors
///
/// * If the response has no `playabilityStatus`
pub fn player(response: &Value, gl: &str) -> Result<PlayerResponse, ParseError> {
    let status = response
        .get("playabilityStatus")
        .ok_or(ParseError::Missing {
            endpoint: "player",
            what: "playability status",
        })?;
    let details = video_details(response);
    let reason = playability_reason(status);
    let status_name = str_at(status, &["status"]).unwrap_or("OK");
    let lower_reason = reason.as_deref().unwrap_or_default().to_ascii_lowercase();

    let playability = match status_name {
        "OK" => Playability::Ok,
        "UNPLAYABLE" if lower_reason.contains("reload") => Playability::MetadataOnly { reason },
        "UNPLAYABLE"
            if at(
                status,
                &["errorScreen", "playerLegacyDesktopYpcOfferRenderer"],
            )
            .is_some()
                || lower_reason.contains("members") =>
        {
            Playability::MembersOnly { reason }
        }
        "UNPLAYABLE"
            if details.as_ref().is_some_and(|details| {
                !details.available_countries.is_empty()
                    && !details
                        .available_countries
                        .iter()
                        .any(|country| country.eq_ignore_ascii_case(gl))
            }) =>
        {
            Playability::RegionLocked {
                reason,
                available_countries: details
                    .as_ref()
                    .map(|details| details.available_countries.clone())
                    .unwrap_or_default(),
            }
        }
        "UNPLAYABLE" => Playability::Unplayable { reason },
        "LOGIN_REQUIRED"
            if status.get("desktopLegacyAgeGateReason").is_some()
                || lower_reason.contains("confirm your age") =>
        {
            Playability::AgeRestricted { reason }
        }
        "LOGIN_REQUIRED" => Playability::LoginRequired { reason },
        "AGE_CHECK_REQUIRED" | "AGE_VERIFICATION_REQUIRED" | "CONTENT_CHECK_REQUIRED" => {
            Playability::AgeRestricted { reason }
        }
        "LIVE_STREAM_OFFLINE" => {
            let scheduled = at(
                status,
                &[
                    "liveStreamability",
                    "liveStreamabilityRenderer",
                    "offlineSlate",
                    "liveStreamOfflineSlateRenderer",
                    "scheduledStartTime",
                ],
            )
            .and_then(Value::as_str)
            .and_then(|secs| secs.parse::<i64>().ok())
            .and_then(|secs| DateTime::from_timestamp(secs, 0))
            .map(|time| time.naive_utc());
            let upcoming = details
                .as_ref()
                .is_some_and(|details| details.video.live == LiveStatus::Upcoming)
                || scheduled.is_some();
            if upcoming {
                Playability::Upcoming {
                    reason,
                    starts_at: scheduled
                        .or_else(|| details.as_ref().and_then(|details| details.live_start)),
                }
            } else {
                Playability::Unplayable { reason }
            }
        }
        "ERROR" => Playability::Unavailable { reason },
        other => Playability::Other {
            status: other.to_string(),
            reason,
        },
    };
    Ok(PlayerResponse {
        playability,
        details,
    })
}

/// The `player` response's `videoDetails` and microformat.
fn video_details(response: &Value) -> Option<VideoDetails> {
    let details = response.get("videoDetails")?;
    let id = str_at(details, &["videoId"])?.to_string();
    let microformat = at(response, &["microformat", "playerMicroformatRenderer"]);
    let flag = |key| details.get(key).and_then(Value::as_bool).unwrap_or(false);
    let micro_str = |key| microformat.and_then(|microformat| str_at(microformat, &[key]));
    let live = if flag("isLive") {
        LiveStatus::Live
    } else if flag("isUpcoming") {
        LiveStatus::Upcoming
    } else {
        LiveStatus::None
    };
    let channel = str_at(details, &["channelId"]).map(|channel_id| YtChannelRef {
        id: channel_id.to_string(),
        name: str_at(details, &["author"])
            .or_else(|| micro_str("ownerChannelName"))
            .unwrap_or_default()
            .to_string(),
        handle: micro_str("ownerProfileUrl").and_then(handle_from_url),
        thumbnails: vec![],
    });
    Some(VideoDetails {
        video: YtVideo {
            id,
            title: str_at(details, &["title"]).unwrap_or_default().to_string(),
            channel,
            duration_secs: str_at(details, &["lengthSeconds"])
                .and_then(|secs| secs.parse().ok())
                .filter(|_| live == LiveStatus::None),
            thumbnails: details.get("thumbnail").map(thumbnails).unwrap_or_default(),
            view_count: str_at(details, &["viewCount"]).and_then(|count| count.parse().ok()),
            published_text: None,
            description: str_at(details, &["shortDescription"])
                .map(ToString::to_string)
                .or_else(|| {
                    microformat.and_then(|microformat| text_at(microformat, &["description"]))
                })
                .filter(|description| !description.trim().is_empty()),
            live,
            is_short: false,
            members_only: false,
        },
        published_at: micro_str("publishDate")
            .or_else(|| micro_str("uploadDate"))
            .and_then(parse_timestamp),
        live_start: microformat
            .and_then(|microformat| {
                str_at(microformat, &["liveBroadcastDetails", "startTimestamp"])
            })
            .and_then(parse_timestamp),
        keywords: array_at(details, &["keywords"])
            .iter()
            .filter_map(|keyword| keyword.as_str().map(ToString::to_string))
            .collect(),
        category: micro_str("category").map(ToString::to_string),
        available_countries: microformat
            .map(|microformat| {
                array_at(microformat, &["availableCountries"])
                    .iter()
                    .filter_map(|country| country.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        is_family_safe: microformat
            .and_then(|microformat| microformat.get("isFamilySafe"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        is_live_content: flag("isLiveContent"),
        visibility: if flag("isPrivate") {
            Visibility::Private
        } else if microformat
            .and_then(|microformat| microformat.get("isUnlisted"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            Visibility::Unlisted
        } else {
            Visibility::Public
        },
        like_count: micro_str("likeCount").and_then(|count| count.parse().ok()),
    })
}

/// The guide: whether the session is signed in, and its subscriptions
/// (`guideSubscriptionsSectionRenderer`, signed in only).
///
/// # Errors
///
/// * If the response has no guide items
pub fn guide(response: &Value) -> Result<Guide, ParseError> {
    let items = at(response, &["items"])
        .and_then(Value::as_array)
        .ok_or(ParseError::Missing {
            endpoint: "guide",
            what: "items",
        })?;
    let entries = items
        .iter()
        .filter_map(|item| item.get("guideSubscriptionsSectionRenderer"))
        .flat_map(|section| array_at(section, &["items"]))
        .flat_map(|item| {
            item.get("guideEntryRenderer").into_iter().chain(
                array_at(item, &["guideCollapsibleEntryRenderer", "expandableItems"])
                    .iter()
                    .filter_map(|item| item.get("guideEntryRenderer")),
            )
        });
    let subscriptions = entries
        .filter_map(|entry| {
            let endpoint = at(entry, &["navigationEndpoint", "browseEndpoint"])?;
            let id = str_at(endpoint, &["browseId"])?;
            id.starts_with("UC").then(|| YtChannel {
                id: id.to_string(),
                title: text_at(entry, &["formattedTitle"])
                    .or_else(|| text_at(entry, &["title"]))
                    .unwrap_or_default(),
                handle: str_at(endpoint, &["canonicalBaseUrl"]).and_then(handle_from_url),
                thumbnails: entry.get("thumbnail").map(thumbnails).unwrap_or_default(),
                ..YtChannel::default()
            })
        })
        .collect();
    Ok(Guide {
        signed_in: !is_signed_out(response),
        subscriptions,
    })
}

/// The account a session is signed in as, from the account menu
/// (`account/account_menu`).
///
/// That's its `activeAccountHeaderRenderer`'s name, handle, and largest
/// avatar. `None` when the menu has no account (a signed-out session's menu
/// offers to sign in instead); a signed-in answer without one is an unnamed
/// account.
#[must_use]
pub fn account(response: &Value) -> Option<YoutubeAccount> {
    let Some(header) = find_key(response, "activeAccountHeaderRenderer") else {
        return (session_state(response) == Some(true)).then(YoutubeAccount::default);
    };
    Some(YoutubeAccount {
        name: text_at(header, &["accountName"]),
        handle: text_at(header, &["channelHandle"]),
        photo_url: header
            .get("accountPhoto")
            .map(thumbnails)
            .unwrap_or_default()
            .into_iter()
            .max_by_key(|thumbnail| thumbnail.width.unwrap_or(0))
            .map(|thumbnail| thumbnail.url),
    })
}

/// An account feed's first page of items (subscriptions, user playlists):
/// the selected tab's content.
#[must_use]
pub fn feed(response: &Value) -> ItemsPage<SearchItem> {
    let mut out = Collected::default();
    if let Some(content) = selected_tab(response).and_then(|tab| tab.get("content")) {
        collect_item(content, &mut out);
    }
    out.into_page()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn link_run(start: u64, length: u64, url: &str) -> Value {
        json!({
            "startIndex": start,
            "length": length,
            "onTap": {"innertubeCommand": {"urlEndpoint": {"url": url}}}
        })
    }

    #[test]
    fn a_descriptions_links_show_where_they_go() {
        let content = "🧡 See https://example.org/lo...\nX:\u{a0}\u{a0}/\u{a0}blender\u{a0}\u{a0}\n0:11 Intro";
        let units = |text: &str| text.encode_utf16().count() as u64;
        let shortened_at = units("🧡 See ");
        let profile_at = units("🧡 See https://example.org/lo...\nX:");
        let value = json!({
            "content": content,
            "commandRuns": [
                link_run(
                    profile_at,
                    units("\u{a0}\u{a0}/\u{a0}blender\u{a0}\u{a0}"),
                    "https://www.youtube.com/redirect?event=video_description&q=https%3A%2F%2Ftwitter.com%2Fblender&v=x",
                ),
                link_run(
                    shortened_at,
                    units("https://example.org/lo..."),
                    "https://www.youtube.com/redirect?q=https%3A%2F%2Fexample.org%2Flong%2Fpath%2F",
                ),
                // A moment of the video, and a channel mention: not links
                json!({"startIndex": units(content) - 10, "length": 4,
                    "onTap": {"innertubeCommand": {"watchEndpoint": {"startTimeSeconds": 11}}}}),
            ]
        });

        assert_eq!(
            linked_text(&value).as_deref(),
            Some(
                "🧡 See https://example.org/long/path/\nX:\u{a0}\u{a0}https://twitter.com/blender\u{a0}\u{a0}\n0:11 Intro"
            )
        );
    }

    #[test]
    fn a_link_run_goes_to_its_own_address_or_nowhere() {
        assert_eq!(
            link_target(&link_run(0, 1, "https://example.org/a")).as_deref(),
            Some("https://example.org/a")
        );
        assert_eq!(
            link_target(&link_run(0, 1, "/watch?v=abc")).as_deref(),
            Some("https://www.youtube.com/watch?v=abc")
        );
        // A redirect without its target, or to something not on the web
        assert_eq!(
            link_target(&link_run(0, 1, "https://www.youtube.com/redirect?v=x")),
            None
        );
        assert_eq!(
            link_target(&link_run(
                0,
                1,
                "https://www.youtube.com/redirect?q=mailto%3Aa%40b"
            )),
            None
        );
        assert_eq!(link_target(&json!({"onTap": {}})), None);
    }

    #[test]
    fn runs_outside_or_over_each_other_leave_the_text_as_it_is() {
        let value = json!({
            "content": "see https://a.example/x...",
            "commandRuns": [
                link_run(4, 22, "https://a.example/xyz"),
                link_run(6, 3, "https://b.example/"),
                link_run(20, 40, "https://c.example/"),
            ]
        });
        assert_eq!(
            linked_text(&value).as_deref(),
            Some("see https://a.example/xyz")
        );
        assert_eq!(linked_text(&json!({"content": "  "})), None);
        assert_eq!(linked_text(&json!({})), None);
    }

    #[test]
    fn counts_parse_in_every_wording() {
        for (text, count) in [
            ("11,035,888 views", Some(11_035_888)),
            ("1.26M subscribers", Some(1_260_000)),
            ("348K views", Some(348_000)),
            ("1.3M", Some(1_300_000)),
            ("1.5K videos", Some(1_500)),
            ("145 videos", Some(145)),
            ("9,410 watching", Some(9_410)),
            ("1 video", Some(1)),
            ("2B views", Some(2_000_000_000)),
            ("No views", Some(0)),
            ("13y ago", None),
            ("3 weeks ago", Some(3)),
            ("Playlist", None),
            ("", None),
            ("12abc", None),
        ] {
            assert_eq!(parse_count(text), count, "{text}");
        }
    }

    #[test]
    fn relative_publish_times_parse_into_approximate_dates() {
        let now = NaiveDate::from_ymd_opt(2026, 12, 7)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let days_ago = |days| now - Duration::days(days);
        for (text, expected) in [
            ("3 weeks ago", Some(days_ago(21))),
            ("1 day ago", Some(days_ago(1))),
            ("Streamed 12 days ago", Some(days_ago(12))),
            ("Premiered 2 hours ago", Some(now - Duration::hours(2))),
            ("5 minutes ago", Some(now - Duration::minutes(5))),
            ("30 seconds ago", Some(now - Duration::seconds(30))),
            ("2 months ago", Some(days_ago(60))),
            ("10 years ago", Some(days_ago(3650))),
            // The TV client's short forms
            ("13y ago", Some(days_ago(13 * 365))),
            ("4mo ago", Some(days_ago(120))),
            ("6d ago", Some(days_ago(6))),
            ("Scheduled for 12/31/26, 8:00 PM", None),
            ("Premieres in 3 hours", None),
            ("ago", None),
            ("many years ago", None),
            ("3 fortnights ago", None),
            ("13 ago", None),
            ("", None),
        ] {
            assert_eq!(parse_relative_date(text, now), expected, "{text}");
        }
    }

    #[test]
    fn durations_parse_from_clock_badges() {
        assert_eq!(parse_duration("7:45"), Some(465));
        assert_eq!(parse_duration("1:23:31"), Some(5_011));
        assert_eq!(parse_duration("0:19"), Some(19));
        assert_eq!(parse_duration("LIVE"), None);
        assert_eq!(parse_duration("SHORTS"), None);
        assert_eq!(parse_duration("1::2"), None);
        assert_eq!(parse_duration("1:2:3:4"), None);
        assert_eq!(parse_duration(""), None);
    }

    #[test]
    fn dates_parse_from_watch_page_and_microformat_forms() {
        let date = |y, m, d| {
            NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap()
        };
        assert_eq!(parse_date_text("Jan 29, 2016"), Some(date(2016, 1, 29)));
        assert_eq!(
            parse_date_text("Premiered Jan 9, 2016"),
            Some(date(2016, 1, 9))
        );
        assert_eq!(
            parse_date_text("Streamed live on Dec 6, 2026"),
            Some(date(2026, 12, 6))
        );
        assert_eq!(parse_date_text("10 years ago"), None);
        assert_eq!(parse_date_text("2016"), None);

        assert_eq!(
            parse_timestamp("2016-01-29T16:05:27-08:00"),
            NaiveDate::from_ymd_opt(2016, 1, 30)
                .unwrap()
                .and_hms_opt(0, 5, 27)
        );
        assert_eq!(parse_timestamp("2016-01-29"), Some(date(2016, 1, 29)));
        assert_eq!(parse_timestamp("yesterday"), None);
    }

    #[test]
    fn text_reads_simple_text_runs_and_view_model_content() {
        assert_eq!(text(&json!({"simpleText": " a "})), Some("a".into()));
        assert_eq!(
            text(&json!({"runs": [{"text": "1"}, {"text": " videos"}]})),
            Some("1 videos".into())
        );
        assert_eq!(text(&json!({"content": "c"})), Some("c".into()));
        assert_eq!(text(&json!("s")), Some("s".into()));
        assert_eq!(text(&json!({"runs": []})), None);
        assert_eq!(text(&json!({"other": 1})), None);
        assert_eq!(text(&json!(3)), None);
    }

    #[test]
    fn thumbnails_read_both_shapes_and_fix_protocol_relative_urls() {
        assert_eq!(
            thumbnails(&json!({"thumbnails": [
                {"url": "//yt3.example/a", "width": 88, "height": 88},
                {"url": "https://i.example/b"},
                {"width": 1}
            ]})),
            vec![
                Thumbnail::new("https://yt3.example/a").with_size(88, 88),
                Thumbnail::new("https://i.example/b"),
            ]
        );
        assert_eq!(
            thumbnails(&json!({"sources": [{"url": "https://x/y", "width": 1, "height": 2}]})),
            vec![Thumbnail::new("https://x/y").with_size(1, 2)]
        );
        assert_eq!(thumbnails(&json!({})), vec![]);
    }

    #[test]
    fn unknown_renderers_are_skipped_without_failing_the_list() {
        let items = [
            json!({"someFutureRenderer": {"videoId": "x"}}),
            json!({"videoRenderer": {"videoId": "a", "title": {"simpleText": "A"}}}),
            json!({"adSlotRenderer": {"trimmed": true}}),
            json!({"videoRenderer": {"title": {"simpleText": "no id"}}}),
            json!({"lockupViewModel": {"contentId": "c", "contentType": "LOCKUP_CONTENT_TYPE_SOMETHING_NEW"}}),
            json!("not an object"),
            json!({"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "T1"}}}}),
            json!({"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "T2"}}}}),
        ];
        let mut out = Collected::default();
        collect_items(&items, &mut out);
        let page = out.into_page();
        assert_eq!(
            page.items.iter().map(SearchItem::id).collect::<Vec<_>>(),
            ["a"]
        );
        assert_eq!(page.continuation.as_deref(), Some("T1"));
    }

    #[test]
    fn classic_playlist_and_grid_renderers_parse() {
        // Older shapes (no longer in the captured responses, still served to
        // some clients): `playlistRenderer`, `gridPlaylistRenderer`,
        // `playlistVideoRenderer`, `gridVideoRenderer`.
        let items = [
            json!({"playlistRenderer": {
                "playlistId": "PL1",
                "title": {"simpleText": "One"},
                "thumbnails": [{"thumbnails": [{"url": "https://i/1.jpg", "width": 480, "height": 270}]}],
                "videoCount": "17",
                "shortBylineText": {"runs": [{"text": "Blender", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCSMOQeBJ2RAnuFungnQOxLg", "canonicalBaseUrl": "/@BlenderOfficial"}}}]}
            }}),
            json!({"gridPlaylistRenderer": {
                "playlistId": "RDx",
                "title": {"runs": [{"text": "Mix"}]},
                "thumbnail": {"thumbnails": [{"url": "https://i/2.jpg"}]},
                "videoCountText": {"runs": [{"text": "50"}, {"text": " videos"}]}
            }}),
            json!({"playlistVideoRenderer": {
                "videoId": "v1",
                "title": {"runs": [{"text": "First"}]},
                "lengthSeconds": "150",
                "lengthText": {"simpleText": "2:30"},
                "shortBylineText": {"runs": [{"text": "Blender", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCSMOQeBJ2RAnuFungnQOxLg"}}}]}
            }}),
            json!({"gridVideoRenderer": {
                "videoId": "v2",
                "title": {"simpleText": "Second"},
                "publishedTimeText": {"simpleText": "2 days ago"},
                "viewCountText": {"simpleText": "1,234 views"},
                "thumbnailOverlays": [{"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "0:59"}, "style": "SHORTS"}}],
                "badges": [{"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_MEMBERS_ONLY", "label": "Members only"}}]
            }}),
            json!({"gridVideoRenderer": {
                "videoId": "v3",
                "title": {"simpleText": "Soon"},
                "upcomingEventData": {"startTime": "1796602500"},
                "thumbnailOverlays": [{"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "UPCOMING"}, "style": "UPCOMING"}}]
            }}),
        ];
        let mut out = Collected::default();
        collect_items(&items, &mut out);
        let blender = YtChannelRef {
            id: "UCSMOQeBJ2RAnuFungnQOxLg".into(),
            name: "Blender".into(),
            handle: Some("@BlenderOfficial".into()),
            thumbnails: vec![],
        };
        assert_eq!(
            out.items,
            vec![
                SearchItem::Playlist(YtPlaylist {
                    id: "PL1".into(),
                    title: "One".into(),
                    kind: PlaylistKind::Playlist,
                    owner: Some(blender.clone()),
                    video_count: Some(17),
                    thumbnails: vec![Thumbnail::new("https://i/1.jpg").with_size(480, 270)],
                    description: None,
                }),
                SearchItem::Playlist(YtPlaylist {
                    id: "RDx".into(),
                    title: "Mix".into(),
                    kind: PlaylistKind::Mix,
                    owner: None,
                    video_count: Some(50),
                    thumbnails: vec![Thumbnail::new("https://i/2.jpg")],
                    description: None,
                }),
                SearchItem::Video(YtVideo {
                    id: "v1".into(),
                    title: "First".into(),
                    channel: Some(YtChannelRef {
                        handle: None,
                        ..blender
                    }),
                    duration_secs: Some(150),
                    ..YtVideo::default()
                }),
                SearchItem::Video(YtVideo {
                    id: "v2".into(),
                    title: "Second".into(),
                    duration_secs: Some(59),
                    view_count: Some(1_234),
                    published_text: Some("2 days ago".into()),
                    is_short: true,
                    members_only: true,
                    ..YtVideo::default()
                }),
                SearchItem::Video(YtVideo {
                    id: "v3".into(),
                    title: "Soon".into(),
                    live: LiveStatus::Upcoming,
                    ..YtVideo::default()
                }),
            ]
        );
    }

    #[test]
    fn a_lockups_avatar_is_its_bylines_channels_only() {
        let lockup = |avatar_channel: &str| {
            json!({"lockupViewModel": {
                "contentId": "v",
                "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "metadata": {"lockupMetadataViewModel": {
                    "title": {"content": "A video"},
                    "image": {"decoratedAvatarViewModel": {
                        "avatar": {"avatarViewModel": {"image": {"sources": [
                            {"url": "https://yt3/a", "width": 68, "height": 68}
                        ]}}},
                        "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {
                            "browseEndpoint": {"browseId": avatar_channel}
                        }}}}
                    }},
                    "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [
                        {"text": {"content": "Blender", "commandRuns": [{"onTap": {"innertubeCommand": {
                            "browseEndpoint": {"browseId": "UCblender"}
                        }}}]}}
                    ]}]}}
                }}
            }})
        };
        let channel = |item: Value| {
            let mut out = Collected::default();
            collect_item(&item, &mut out);
            out.into_videos().items.remove(0).channel.unwrap()
        };
        let own = channel(lockup("UCblender"));
        assert_eq!(own.id, "UCblender");
        assert_eq!(
            own.thumbnails,
            vec![Thumbnail::new("https://yt3/a").with_size(68, 68)]
        );
        // A collaborator's avatar isn't the byline channel's.
        let other = channel(lockup("UCsomeoneelse"));
        assert_eq!(other.id, "UCblender");
        assert_eq!(other.thumbnails, vec![]);
    }

    #[test]
    fn a_classic_results_avatar_is_its_channels() {
        let item = json!({"videoRenderer": {
            "videoId": "v",
            "title": {"simpleText": "A video"},
            "ownerText": {"runs": [{"text": "Blender", "navigationEndpoint": {
                "browseEndpoint": {"browseId": "UCblender"}
            }}]},
            "channelThumbnailSupportedRenderers": {"channelThumbnailWithLinkRenderer": {
                "thumbnail": {"thumbnails": [{"url": "//yt3/b", "width": 68, "height": 68}]}
            }}
        }});
        let mut out = Collected::default();
        collect_item(&item, &mut out);
        let channel = out.into_videos().items.remove(0).channel.unwrap();
        assert_eq!(
            channel.thumbnails,
            vec![Thumbnail::new("https://yt3/b").with_size(68, 68)]
        );
    }

    #[test]
    fn like_counts_read_the_exact_text_else_the_rounded_title() {
        let primary = |text: Value, title: &str| {
            json!({"videoActions": {"menuRenderer": {"topLevelButtons": [{"segmentedLikeDislikeButtonViewModel": {
                "likeButtonViewModel": {"likeButtonViewModel": {"toggleButtonViewModel": {"toggleButtonViewModel": {
                    "defaultButtonViewModel": {"buttonViewModel": {"title": title, "accessibilityText": text}}
                }}}}
            }}]}}})
        };
        assert_eq!(
            like_count(&primary(
                json!("like this video along with 13,345 other people"),
                "13K"
            )),
            Some(13_345)
        );
        assert_eq!(like_count(&primary(Value::Null, "13K")), Some(13_000));
        assert_eq!(like_count(&primary(json!("Like"), "Like")), None);
        assert_eq!(like_count(&json!({})), None);
    }

    #[test]
    fn player_bar_markers_are_chapters_when_the_panel_is_missing() {
        let response = json!({"playerOverlays": {"playerOverlayRenderer": {"decoratedPlayerBarRenderer": {
            "decoratedPlayerBarRenderer": {"playerBar": {"multiMarkersPlayerBarRenderer": {"markersMap": [
                {"key": "AUTO_CHAPTERS", "value": {"chapters": [
                    {"chapterRenderer": {"title": {"simpleText": "Start"}, "timeRangeStartMillis": 0}},
                    {"chapterRenderer": {"title": {"simpleText": "Later"}, "timeRangeStartMillis": 61500,
                        "thumbnail": {"thumbnails": [{"url": "https://i/c.jpg", "width": 168, "height": 94}]}}},
                    {"chapterRenderer": {"title": {"simpleText": "No start"}}}
                ]}}
            ]}}}
        }}}});
        let chapters = marker_chapters(&response).unwrap();
        assert_eq!(
            chapters,
            vec![
                Chapter::new("Start", 0.0),
                Chapter {
                    title: "Later".into(),
                    start: 61.5,
                    thumbnails: vec![Thumbnail::new("https://i/c.jpg").with_size(168, 94)],
                },
            ]
        );
        assert_eq!(marker_chapters(&json!({})), None);
    }

    #[test]
    fn lockup_badges_mark_live_upcoming_shorts_and_members() {
        let lockup_with = |style: &str, text: &str| {
            json!({"lockupViewModel": {
                "contentId": "v",
                "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "contentImage": {"thumbnailViewModel": {"overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [
                    {"thumbnailBadgeViewModel": {"text": text, "badgeStyle": style}}
                ]}}]}}
            }})
        };
        let video = |item: Value| {
            let mut out = Collected::default();
            collect_item(&item, &mut out);
            out.into_videos().items.remove(0)
        };
        let live = video(lockup_with("THUMBNAIL_OVERLAY_BADGE_STYLE_LIVE", "LIVE"));
        assert_eq!((live.live, live.duration_secs), (LiveStatus::Live, None));
        assert_eq!(
            video(lockup_with(
                "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT",
                "UPCOMING"
            ))
            .live,
            LiveStatus::Upcoming
        );
        assert!(
            video(lockup_with(
                "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT",
                "SHORTS"
            ))
            .is_short
        );
        assert!(
            video(lockup_with(
                "THUMBNAIL_OVERLAY_BADGE_STYLE_MEMBERS_ONLY",
                "Members"
            ))
            .members_only
        );
        assert_eq!(
            video(lockup_with(
                "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT",
                "2:04:42"
            ))
            .duration_secs,
            Some(7_482)
        );
    }

    #[test]
    fn signed_in_responses_are_told_apart() {
        assert!(is_signed_out(
            &json!({"responseContext": {"mainAppWebResponseContext": {"loggedOut": true}}})
        ));
        assert!(!is_signed_out(
            &json!({"responseContext": {"mainAppWebResponseContext": {"loggedOut": false}}})
        ));
        assert!(is_signed_out(
            &json!({"responseContext": {"serviceTrackingParams": [{"params": [{"key": "logged_in", "value": "0"}]}]}})
        ));
        assert!(!is_signed_out(
            &json!({"responseContext": {"serviceTrackingParams": [{"params": [{"key": "logged_in", "value": "1"}]}]}})
        ));
        assert!(!is_signed_out(&json!({})));

        assert_eq!(
            session_state(
                &json!({"responseContext": {"mainAppWebResponseContext": {"loggedOut": false}}})
            ),
            Some(true)
        );
        assert_eq!(
            session_state(
                &json!({"responseContext": {"serviceTrackingParams": [{"params": [{"key": "logged_in", "value": "1"}]}]}})
            ),
            Some(true)
        );
        assert_eq!(
            session_state(
                &json!({"responseContext": {"serviceTrackingParams": [{"params": [{"key": "logged_in", "value": "0"}]}]}})
            ),
            Some(false)
        );
        assert_eq!(
            session_state(
                &json!({"responseContext": {"serviceTrackingParams": [{"params": [{"key": "logged_in", "value": "?"}]}]}})
            ),
            None
        );
        assert_eq!(session_state(&json!({})), None);
    }

    #[test]
    fn login_required_player_answers_are_recognized() {
        assert!(is_login_required(&json!({
            "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you’re not a bot"}
        })));
        assert!(!is_login_required(
            &json!({"playabilityStatus": {"status": "OK"}})
        ));
        assert!(!is_login_required(&json!({})));
    }

    #[test]
    fn visitor_data_prefers_the_response_context_field() {
        assert_eq!(
            visitor_data(&json!({"responseContext": {
                "visitorData": "fresh",
                "serviceTrackingParams": [{"params": [{"key": "visitor_data", "value": "tracked"}]}]
            }})),
            Some("fresh".into())
        );
        assert_eq!(
            visitor_data(&json!({"responseContext": {
                "serviceTrackingParams": [{"params": [{"key": "visitor_data", "value": "tracked"}]}]
            }})),
            Some("tracked".into())
        );
        assert_eq!(
            visitor_data(&json!({"responseContext": {"visitorData": ""}})),
            None
        );
        assert_eq!(visitor_data(&json!({})), None);
    }

    #[test]
    fn malformed_responses_are_parse_errors() {
        assert_eq!(
            search(&json!({})),
            Err(ParseError::Missing {
                endpoint: "search",
                what: "results"
            })
        );
        assert_eq!(
            channel(&json!({}), ChannelTab::Videos),
            Err(ParseError::Missing {
                endpoint: "browse",
                what: "channel metadata"
            })
        );
        assert_eq!(
            playlist(&json!({"contents": {}}), "PL"),
            Err(ParseError::Missing {
                endpoint: "browse",
                what: "playlist contents"
            })
        );
        assert_eq!(
            watch(&json!({"contents": {"twoColumnWatchNextResults": {}}})),
            Err(ParseError::Missing {
                endpoint: "next",
                what: "video id"
            })
        );
        assert_eq!(
            player(&json!({}), "US"),
            Err(ParseError::Missing {
                endpoint: "player",
                what: "playability status"
            })
        );
        assert_eq!(
            guide(&json!({})),
            Err(ParseError::Missing {
                endpoint: "guide",
                what: "items"
            })
        );
        assert_eq!(continuation(&json!({})), ItemsPage::default());
    }

    #[test]
    fn player_statuses_are_classified() {
        let classify = |status: Value| {
            player(&json!({"playabilityStatus": status}), "US")
                .unwrap()
                .playability
        };
        assert_eq!(
            classify(
                json!({"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you’re not a bot"})
            ),
            Playability::LoginRequired {
                reason: Some("Sign in to confirm you’re not a bot".into())
            }
        );
        assert_eq!(
            classify(json!({"status": "AGE_CHECK_REQUIRED"})),
            Playability::AgeRestricted { reason: None }
        );
        assert_eq!(
            classify(json!({"status": "LIVE_STREAM_OFFLINE", "reason": "Offline."})),
            Playability::Unplayable {
                reason: Some("Offline.".into())
            }
        );
        assert_eq!(
            classify(
                json!({"status": "UNPLAYABLE", "errorScreen": {"playerErrorMessageRenderer": {"reason": {"simpleText": "Private video"}}}})
            ),
            Playability::Unplayable {
                reason: Some("Private video".into())
            }
        );
        assert_eq!(
            classify(json!({"status": "SOMETHING_NEW"})),
            Playability::Other {
                status: "SOMETHING_NEW".into(),
                reason: None
            }
        );
    }

    #[test]
    fn guide_reads_subscriptions_including_collapsed_ones() {
        // The signed-in guide's shape (spec/youtube Phase 0: not captured yet).
        let entry = |id: &str, name: &str| {
            json!({"guideEntryRenderer": {
                "formattedTitle": {"simpleText": name},
                "navigationEndpoint": {"browseEndpoint": {"browseId": id, "canonicalBaseUrl": format!("/@{name}")}},
                "thumbnail": {"thumbnails": [{"url": "https://yt3/a", "width": 88, "height": 88}]}
            }})
        };
        let response = json!({
            "responseContext": {"mainAppWebResponseContext": {"loggedOut": false}},
            "items": [
                {"guideSectionRenderer": {"items": [entry("FEwhat_to_watch", "Home")]}},
                {"guideSubscriptionsSectionRenderer": {"items": [
                    entry("UCa", "A"),
                    entry("FEchannels", "All subscriptions"),
                    {"guideCollapsibleEntryRenderer": {"expandableItems": [entry("UCb", "B")]}}
                ]}}
            ]
        });
        let guide = guide(&response).unwrap();
        assert!(guide.signed_in);
        assert_eq!(
            guide
                .subscriptions
                .iter()
                .map(|channel| (
                    channel.id.as_str(),
                    channel.title.as_str(),
                    channel.handle.as_deref()
                ))
                .collect::<Vec<_>>(),
            [("UCa", "A", Some("@A")), ("UCb", "B", Some("@B"))]
        );
        assert_eq!(guide.subscriptions[0].thumbnails.len(), 1);
    }
}
