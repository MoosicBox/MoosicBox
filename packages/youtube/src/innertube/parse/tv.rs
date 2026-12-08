//! The TV client's (`TVHTML5`) responses: what an OAuth sign-in's account
//! requests answer when the web client rejects the token (see
//! [`super::super::InnerTubeClient`]).
//!
//! The TV client renders pages as `tvBrowseRenderer` →
//! `tvSurfaceContentRenderer`, then a `sectionListRenderer` of shelves
//! (`shelfRenderer` → `horizontalListRenderer`), a `gridRenderer`, or, for a
//! playlist, a `twoColumnRenderer` whose left column is the playlist's
//! `entityMetadataRenderer` and whose right column is a
//! `playlistVideoListRenderer`. Items are `tileRenderer`s ([`tile`]: videos,
//! Shorts, playlists, and channels, told apart by `contentType`) or, in newer
//! pages, `lockupViewModel`s as on the web. Lists page with
//! `continuations[].nextContinuationData.continuation`, and a continuation
//! answers `continuationContents.<list>Continuation`. The subscriptions page
//! lists the channels in a `tvSecondaryNavRenderer` whose tabs browse to
//! each channel.
//!
//! Signed out, account pages answer a `genericPromoRenderer` asking to sign
//! in ([`super::is_sign_in_prompt`]), Liked videos (`VLLL`) a `404`, and the
//! playlists page (`FEplaylist_aggregation`) a `401`.
//!
//! Captured anonymously on 2026-12-07 (`tests/fixtures/innertube/tv/`). The
//! signed-in pages' shapes are those of the public ones (a playlist, a
//! channel's shelves); they are checked by the ignored device-flow live test.

use moosicbox_youtube_models::innertube::{
    ItemsPage, LiveStatus, PlaylistPage, SearchItem, YtChannel, YtChannelRef, YtPlaylist, YtVideo,
};
use serde_json::Value;

use super::{
    Collected, ParseError, array_at, at, channel_from_runs, channel_link, collect_item,
    error_alert, find_key, handle_from_url, parse_count, parse_duration, playlist_kind, str_at,
    text, text_at, thumbnails,
};

/// The TV client's `clientName`.
pub const TV_CLIENT_NAME: &str = "TVHTML5";

/// The TV client's numeric id (`X-YouTube-Client-Name`).
pub const TV_CLIENT_ID: &str = "7";

/// The TV client version sent by default (yt-dlp 2026.11.23's `tv` client,
/// the one the TV fixtures were captured with).
pub const DEFAULT_TV_CLIENT_VERSION: &str = "7.20260707.07.00";

/// The `User-Agent` of the TV client (`YouTube`'s Cobalt browser on a TV).
pub const TV_USER_AGENT: &str = "Mozilla/5.0 (ChromiumStylePlatform) \
     Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)";

/// The items of a tile's metadata lines (`lines[].lineRenderer.items[]`),
/// unwrapped from their `lineItemRenderer`.
fn line_items(lines: &[Value]) -> impl Iterator<Item = &Value> {
    lines
        .iter()
        .flat_map(|line| array_at(line, &["lineRenderer", "items"]))
        .filter_map(|item| item.get("lineItemRenderer"))
}

/// The non-blank texts of a tile's metadata lines, in order.
fn line_texts(lines: &[Value]) -> impl Iterator<Item = String> + '_ {
    line_items(lines).filter_map(|item| text_at(item, &["text"]))
}

/// The channel a tile names: a line's linked byline, else the long-press
/// menu's "Go to channel" entry named by the first line (with the handle the
/// menu's subtitle, `Name • @handle`, gives).
fn tile_channel(value: &Value, lines: &[Value]) -> Option<YtChannelRef> {
    if let Some(channel) = line_items(lines).find_map(|item| channel_from_runs(item.get("text")?)) {
        return Some(channel);
    }
    let menu = at(value, &["onLongPressCommand", "showMenuCommand"])?;
    let name = line_texts(lines).next().or_else(|| {
        text_at(menu, &["subtitle"])?
            .split(" • ")
            .next()
            .map(ToString::to_string)
    })?;
    let mut channel = channel_link(menu.get("menu")?, name)?;
    if channel.handle.is_none() {
        channel.handle = text_at(menu, &["subtitle"]).and_then(|subtitle| {
            subtitle
                .rsplit(" • ")
                .next()
                .filter(|part| part.starts_with('@') && part.len() > 1)
                .map(ToString::to_string)
        });
    }
    Some(channel)
}

/// A `tileRenderer`: a video, a Short, a playlist, or a channel, as its
/// `contentType` says. Channel tiles that open one of a channel's tabs (the
/// "Videos" and "Playlists" shortcuts on a channel page) aren't channels.
pub(super) fn tile(value: &Value) -> Option<SearchItem> {
    let tile = Tile::of(value)?;
    match str_at(value, &["contentType"]).unwrap_or_default() {
        "TILE_CONTENT_TYPE_VIDEO" => Some(SearchItem::Video(tile.video(false))),
        "TILE_CONTENT_TYPE_SHORTS" => Some(SearchItem::Video(tile.video(true))),
        "TILE_CONTENT_TYPE_PLAYLIST" => Some(SearchItem::Playlist(tile.playlist())),
        "TILE_CONTENT_TYPE_CHANNEL" => tile.channel().map(SearchItem::Channel),
        other => {
            log::debug!("Skipping InnerTube tileRenderer of content type {other:?}");
            None
        }
    }
}

/// The parts of a `tileRenderer` every kind of tile has.
struct Tile<'a> {
    value: &'a Value,
    id: String,
    title: Option<String>,
    lines: &'a [Value],
    header: Option<&'a Value>,
}

impl<'a> Tile<'a> {
    fn of(value: &'a Value) -> Option<Self> {
        let metadata = at(value, &["metadata", "tileMetadataRenderer"]);
        Some(Self {
            value,
            id: str_at(value, &["contentId"])?.to_string(),
            title: metadata
                .and_then(|metadata| text_at(metadata, &["title"]))
                .or_else(|| text_at(value, &["onLongPressCommand", "showMenuCommand", "title"])),
            lines: metadata.map_or(&[][..], |metadata| array_at(metadata, &["lines"])),
            header: at(value, &["header", "tileHeaderRenderer"]),
        })
    }

    fn thumbnails(&self) -> Vec<moosicbox_video_models::Thumbnail> {
        self.header
            .and_then(|header| header.get("thumbnail"))
            .map(thumbnails)
            .unwrap_or_default()
    }

    /// The thumbnail overlay `key` (`thumbnailOverlayTimeStatusRenderer`).
    fn overlay(&self, key: &str) -> Option<&'a Value> {
        self.header
            .map_or(&[][..], |header| array_at(header, &["thumbnailOverlays"]))
            .iter()
            .find_map(|overlay| overlay.get(key))
    }

    /// A video or Short tile.
    fn video(self, is_short: bool) -> YtVideo {
        let time_status = self.overlay("thumbnailOverlayTimeStatusRenderer");
        let live = match time_status.and_then(|status| str_at(status, &["style"])) {
            Some("LIVE") => LiveStatus::Live,
            Some("UPCOMING") => LiveStatus::Upcoming,
            _ => LiveStatus::None,
        };
        let (view_count, published_text) = video_stats(self.lines);
        YtVideo {
            channel: tile_channel(self.value, self.lines),
            duration_secs: time_status
                .and_then(|status| text_at(status, &["text"]))
                .and_then(|text| parse_duration(&text))
                .filter(|_| live == LiveStatus::None),
            thumbnails: self.thumbnails(),
            view_count,
            published_text,
            description: None,
            live,
            is_short: is_short || str_at(self.value, &["style"]) == Some("TILE_STYLE_YTLR_SHORTS"),
            members_only: false,
            title: self.title.unwrap_or_default(),
            id: self.id,
        }
    }

    /// A playlist tile: its id is the one its browse endpoint opens.
    fn playlist(self) -> YtPlaylist {
        let id = str_at(
            self.value,
            &["onSelectCommand", "browseEndpoint", "browseId"],
        )
        .and_then(|browse_id| browse_id.strip_prefix("VL"))
        .map_or_else(|| self.id.clone(), ToString::to_string);
        YtPlaylist {
            kind: playlist_kind(&id, None),
            owner: line_items(self.lines).find_map(|item| channel_from_runs(item.get("text")?)),
            video_count: self
                .overlay("thumbnailOverlayTimeStatusRenderer")
                .and_then(|status| text_at(status, &["text"]))
                .and_then(|text| parse_count(&text))
                .and_then(|count| u32::try_from(count).ok()),
            thumbnails: self.thumbnails(),
            description: None,
            title: self.title.unwrap_or_default(),
            id,
        }
    }

    /// A channel tile; `None` for one that opens one of a channel's tabs.
    fn channel(self) -> Option<YtChannel> {
        let endpoint = at(self.value, &["onSelectCommand", "browseEndpoint"]);
        let opens_a_tab = endpoint.is_some_and(|endpoint| endpoint.get("params").is_some());
        if !self.id.starts_with("UC") || opens_a_tab {
            log::debug!("Skipping an InnerTube channel tab tile");
            return None;
        }
        Some(YtChannel {
            handle: endpoint
                .and_then(|endpoint| str_at(endpoint, &["canonicalBaseUrl"]))
                .and_then(handle_from_url)
                .or_else(|| {
                    line_texts(self.lines).find(|text| text.starts_with('@') && text.len() > 1)
                }),
            thumbnails: self.thumbnails(),
            subscriber_count: line_texts(self.lines)
                .find(|text| text.to_ascii_lowercase().contains("subscriber"))
                .and_then(|text| parse_count(&text)),
            title: self.title?,
            id: self.id,
            ..YtChannel::default()
        })
    }
}

/// A video tile's view count (a count after the play icon, or "… views")
/// and when it was published ("… ago", "Streamed …", "Premiered …").
fn video_stats(lines: &[Value]) -> (Option<u64>, Option<String>) {
    let mut after_play_icon = false;
    let mut view_count = None;
    let mut published_text = None;
    for item in line_items(lines) {
        if let Some(icon) = str_at(item, &["icon", "iconType"]) {
            after_play_icon = icon.starts_with("PLAY_ARROW");
            continue;
        }
        let Some(text) = text_at(item, &["text"]) else {
            continue;
        };
        let lower = text.to_ascii_lowercase();
        if view_count.is_none() && (after_play_icon || lower.contains("view")) {
            view_count = parse_count(&text);
        } else if published_text.is_none()
            && (lower.ends_with(" ago")
                || lower.starts_with("streamed")
                || lower.starts_with("premiered"))
        {
            published_text = Some(text);
        }
        after_play_icon = false;
    }
    (view_count, published_text)
}

/// The channels a `tvSecondaryNavRenderer` lists: its tabs that browse to a
/// channel (the subscriptions page's sidebar). Other tabs ("All") aren't
/// channels.
fn nav_channels(nav: &Value) -> Vec<YtChannel> {
    array_at(nav, &["sections"])
        .iter()
        .flat_map(|section| array_at(section, &["tvSecondaryNavSectionRenderer", "tabs"]))
        .filter_map(|tab| tab.get("tabRenderer"))
        .filter_map(|tab| {
            let endpoint = find_key(tab.get("endpoint")?, "browseEndpoint")?;
            let id = str_at(endpoint, &["browseId"])?;
            id.starts_with("UC").then(|| YtChannel {
                id: id.to_string(),
                title: text_at(tab, &["title"]).unwrap_or_default(),
                handle: str_at(endpoint, &["canonicalBaseUrl"]).and_then(handle_from_url),
                thumbnails: tab.get("thumbnail").map(thumbnails).unwrap_or_default(),
                ..YtChannel::default()
            })
        })
        .collect()
}

/// The continuation of a TV list (`continuations[].nextContinuationData`).
pub(super) fn next_continuation(list: &Value) -> Option<String> {
    array_at(list, &["continuations"]).iter().find_map(|item| {
        str_at(item, &["nextContinuationData", "continuation"]).map(ToString::to_string)
    })
}

/// The page a TV response shows (`contents`: a `tvBrowseRenderer` page, or a
/// search's `sectionListRenderer`).
///
/// # Errors
///
/// * [`ParseError::Missing`] if the response has no list the parser knows
///   (rather than an empty page, so an account sync never takes an unknown
///   shape for an empty library)
pub fn feed(response: &Value) -> Result<ItemsPage<SearchItem>, ParseError> {
    let contents = response.get("contents").ok_or(ParseError::Missing {
        endpoint: "browse",
        what: "contents",
    })?;
    let mut out = Collected::default();
    collect_item(contents, &mut out);
    if let Some(nav) = find_key(contents, "tvSecondaryNavRenderer") {
        out.lists += 1;
        out.items
            .extend(nav_channels(nav).into_iter().map(SearchItem::Channel));
    }
    if out.lists == 0 {
        return Err(ParseError::Missing {
            endpoint: "browse",
            what: "list on the TV page",
        });
    }
    Ok(out.into_page())
}

/// A continuation page of a TV list (`continuationContents`). A response
/// without one is an empty last page.
#[must_use]
pub fn continuation(response: &Value) -> ItemsPage<SearchItem> {
    let mut out = Collected::default();
    if let Some(lists) = response
        .get("continuationContents")
        .and_then(Value::as_object)
    {
        for list in lists.values() {
            for key in ["contents", "items"] {
                for item in array_at(list, &[key]) {
                    collect_item(item, &mut out);
                }
            }
            if out.continuation.is_none() {
                out.continuation = next_continuation(list);
            }
        }
    }
    out.into_page()
}

/// A continuation page of a TV playlist's videos.
#[must_use]
pub fn video_continuation(response: &Value) -> ItemsPage<YtVideo> {
    let page = continuation(response);
    Collected {
        items: page.items,
        continuation: page.continuation,
        lists: 0,
    }
    .into_videos()
}

/// A TV playlist page (`browse {browseId: VL…}`): the left column's
/// `entityMetadataRenderer` describes it, the right column lists its videos.
/// `playlist_id` is the playlist's id without `VL`.
///
/// # Errors
///
/// * If the response is an error alert
/// * If the response isn't a TV playlist page
pub fn playlist(response: &Value, playlist_id: &str) -> Result<PlaylistPage, ParseError> {
    if let Some(alert) = error_alert(response) {
        return Err(ParseError::Alert(alert));
    }
    let columns = at(
        response,
        &[
            "contents",
            "tvBrowseRenderer",
            "content",
            "tvSurfaceContentRenderer",
            "content",
            "twoColumnRenderer",
        ],
    )
    .ok_or(ParseError::Missing {
        endpoint: "browse",
        what: "TV playlist",
    })?;
    let mut out = Collected::default();
    if let Some(right) = columns.get("rightColumn") {
        collect_item(right, &mut out);
    }
    let metadata = at(columns, &["leftColumn", "entityMetadataRenderer"]);
    let bylines = metadata.map_or(&[][..], |metadata| array_at(metadata, &["bylines"]));
    let page = out.into_videos();
    let playlist = YtPlaylist {
        id: playlist_id.to_string(),
        title: metadata
            .and_then(|metadata| text_at(metadata, &["title"]))
            .unwrap_or_default(),
        kind: playlist_kind(playlist_id, None),
        owner: line_items(bylines).find_map(|item| channel_from_runs(item.get("text")?)),
        video_count: line_texts(bylines)
            .find(|text| text.to_ascii_lowercase().contains("video"))
            .and_then(|text| parse_count(&text))
            .and_then(|count| u32::try_from(count).ok()),
        // The page shows the first video's when the playlist has none
        thumbnails: metadata
            .and_then(|metadata| metadata.get("thumbnail"))
            .map(thumbnails)
            .filter(|thumbnails| !thumbnails.is_empty())
            .or_else(|| page.items.first().map(|video| video.thumbnails.clone()))
            .unwrap_or_default(),
        description: metadata
            .and_then(|metadata| metadata.get("description"))
            .and_then(text),
    };
    Ok(PlaylistPage { playlist, page })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn video_tile(content_type: &str, lines: &Value) -> Value {
        json!({
            "contentId": "abc123def45",
            "contentType": content_type,
            "header": {"tileHeaderRenderer": {
                "thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/abc/sd.jpg", "width": 640, "height": 480}]},
                "thumbnailOverlays": [{"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "3:55"}, "style": "DEFAULT"}}]
            }},
            "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "A video"}, "lines": lines}},
            "onLongPressCommand": {"showMenuCommand": {
                "subtitle": {"simpleText": "A Channel • @achannel"},
                "menu": {"menuRenderer": {"items": [
                    {"menuNavigationItemRenderer": {"navigationEndpoint": {"watchEndpoint": {"videoId": "abc123def45"}}}},
                    {"menuNavigationItemRenderer": {"navigationEndpoint": {"browseEndpoint": {"browseId": "UCabc"}}}}
                ]}}
            }}
        })
    }

    #[test]
    fn video_tiles_read_the_channel_from_the_menu_and_counts_from_the_lines() {
        let lines = json!([{"lineRenderer": {"items": [
            {"lineItemRenderer": {"text": {"simpleText": "A Channel"}}},
            {"lineItemRenderer": {"text": {"simpleText": "   "}}},
            {"lineItemRenderer": {"icon": {"iconType": "PLAY_ARROW_OUTLINED"}}},
            {"lineItemRenderer": {"text": {"simpleText": "786M"}}},
            {"lineItemRenderer": {"text": {"simpleText": "2y ago"}}}
        ]}}]);
        let Some(SearchItem::Video(video)) = tile(&video_tile("TILE_CONTENT_TYPE_VIDEO", &lines))
        else {
            panic!("not a video");
        };
        assert_eq!(video.id, "abc123def45");
        assert_eq!(video.title, "A video");
        assert_eq!(video.duration_secs, Some(235));
        assert_eq!(video.view_count, Some(786_000_000));
        assert_eq!(video.published_text.as_deref(), Some("2y ago"));
        assert_eq!(
            video.channel,
            Some(YtChannelRef {
                id: "UCabc".into(),
                name: "A Channel".into(),
                handle: Some("@achannel".into()),
                thumbnails: vec![],
            })
        );
        assert_eq!(video.thumbnails.len(), 1);
        assert!(!video.is_short);
    }

    #[test]
    fn linked_bylines_views_and_streams_and_shorts() {
        let lines = json!([
            {"lineRenderer": {"items": [{"lineItemRenderer": {"text": {"runs": [{
                "text": "Linked",
                "navigationEndpoint": {"browseEndpoint": {"browseId": "UClinked", "canonicalBaseUrl": "/@linked"}}
            }]}}}]}},
            {"lineRenderer": {"items": [
                {"lineItemRenderer": {"text": {"simpleText": "5.3K views"}}},
                {"lineItemRenderer": {"text": {"simpleText": "•"}}},
                {"lineItemRenderer": {"text": {"simpleText": "Streamed 1 year ago"}}}
            ]}}
        ]);
        let Some(SearchItem::Video(video)) = tile(&video_tile("TILE_CONTENT_TYPE_SHORTS", &lines))
        else {
            panic!("not a video");
        };
        assert_eq!(video.channel.as_ref().unwrap().id, "UClinked");
        assert_eq!(
            video.channel.as_ref().unwrap().handle.as_deref(),
            Some("@linked")
        );
        assert_eq!(video.view_count, Some(5_300));
        assert_eq!(video.published_text.as_deref(), Some("Streamed 1 year ago"));
        assert!(video.is_short);

        let mut live = video_tile("TILE_CONTENT_TYPE_VIDEO", &json!([]));
        live["header"]["tileHeaderRenderer"]["thumbnailOverlays"][0]["thumbnailOverlayTimeStatusRenderer"] =
            json!({"text": {"simpleText": "LIVE"}, "style": "LIVE"});
        let Some(SearchItem::Video(video)) = tile(&live) else {
            panic!("not a video");
        };
        assert_eq!(video.live, LiveStatus::Live);
        assert_eq!(video.duration_secs, None);
        // No lines: the menu's subtitle names the channel
        assert_eq!(video.channel.unwrap().name, "A Channel");
    }

    #[test]
    fn channel_tiles_skip_tab_shortcuts_and_unknown_tiles_are_skipped() {
        let channel = json!({
            "contentId": "UCchannel",
            "contentType": "TILE_CONTENT_TYPE_CHANNEL",
            "header": {"tileHeaderRenderer": {"thumbnail": {"thumbnails": [{"url": "//yt3.ggpht.com/a"}]}}},
            "metadata": {"tileMetadataRenderer": {
                "title": {"simpleText": "A Channel"},
                "lines": [{"lineRenderer": {"items": [{"lineItemRenderer": {"text": {"simpleText": "1.2M subscribers"}}}]}}]
            }},
            "onSelectCommand": {"browseEndpoint": {"browseId": "UCchannel", "canonicalBaseUrl": "/@achannel"}}
        });
        let Some(SearchItem::Channel(parsed)) = tile(&channel) else {
            panic!("not a channel");
        };
        assert_eq!(parsed.id, "UCchannel");
        assert_eq!(parsed.title, "A Channel");
        assert_eq!(parsed.handle.as_deref(), Some("@achannel"));
        assert_eq!(parsed.subscriber_count, Some(1_200_000));
        assert_eq!(parsed.thumbnails[0].url, "https://yt3.ggpht.com/a");

        let mut tab = channel.clone();
        tab["onSelectCommand"]["browseEndpoint"]["params"] = json!("8gYHEgVqAIABAg%3D%3D");
        assert_eq!(tile(&tab), None);
        let mut untitled = channel;
        untitled["metadata"] = json!({});
        assert_eq!(tile(&untitled), None);

        assert_eq!(
            tile(&json!({"contentId": "x", "contentType": "TILE_CONTENT_TYPE_GAME"})),
            None
        );
        assert_eq!(
            tile(&json!({"contentType": "TILE_CONTENT_TYPE_VIDEO"})),
            None
        );
    }

    #[test]
    fn subscription_sidebars_list_their_channels() {
        let response = json!({"contents": {"tvBrowseRenderer": {"content": {"tvSecondaryNavRenderer": {"sections": [
            {"tvSecondaryNavSectionRenderer": {"tabs": [
                {"tabRenderer": {"title": "All", "endpoint": {"browseEndpoint": {"browseId": "FEsubscriptions"}}}},
                {"tabRenderer": {
                    "title": "A Channel",
                    "thumbnail": {"thumbnails": [{"url": "https://yt3.ggpht.com/a", "width": 88, "height": 88}]},
                    "endpoint": {"browseEndpoint": {"browseId": "UCa", "canonicalBaseUrl": "/@a"}}
                }},
                {"tabRenderer": {"title": {"runs": [{"text": "B"}]}, "endpoint": {"browseEndpoint": {"browseId": "UCb"}}}}
            ]}}
        ]}}}}});
        let page = feed(&response).unwrap();
        let channels = page
            .items
            .iter()
            .map(|item| match item {
                SearchItem::Channel(channel) => (channel.id.as_str(), channel.title.as_str()),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(channels, [("UCa", "A Channel"), ("UCb", "B")]);
    }

    #[test]
    fn pages_without_a_known_list_are_errors_not_empty_pages() {
        assert_eq!(
            feed(
                &json!({"contents": {"tvBrowseRenderer": {"content": {"tvSurfaceContentRenderer": {"content": {"somethingNewRenderer": {}}}}}}})
            ),
            Err(ParseError::Missing {
                endpoint: "browse",
                what: "list on the TV page",
            })
        );
        assert!(feed(&json!({})).is_err());
        // An empty list the parser knows is an empty page
        assert_eq!(
            feed(
                &json!({"contents": {"tvBrowseRenderer": {"content": {"tvSurfaceContentRenderer": {"content": {"gridRenderer": {"items": []}}}}}}})
            ),
            Ok(ItemsPage::new(vec![], None))
        );
        assert!(playlist(&json!({}), "LL").is_err());
        assert_eq!(
            playlist(
                &json!({"alerts": [{"alertRenderer": {"type": "ERROR", "text": {"simpleText": "Gone"}}}]}),
                "LL"
            ),
            Err(ParseError::Alert("Gone".into()))
        );
        assert_eq!(continuation(&json!({})), ItemsPage::new(vec![], None));
    }
}
