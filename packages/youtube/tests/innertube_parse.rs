//! Every captured `InnerTube` response (`tests/fixtures/innertube/`, spec/youtube
//! Phase 0) parses into its expected snapshot (`tests/snapshots/`), plus
//! explicit checks of the fields that matter.

#![allow(clippy::too_many_lines)]

use std::{collections::BTreeSet, path::PathBuf};

use moosicbox_date_utils::chrono::NaiveDate;
use moosicbox_video_models::{ChannelLink, ChannelSort, Chapter};
use moosicbox_youtube::innertube::parse;
use moosicbox_youtube_models::innertube::{
    ChannelTab, LiveStatus, Playability, PlaylistKind, SearchItem, Visibility, YtChannelRef,
    YtSortChip, YtVideo,
};
use pretty_assertions::assert_eq;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/innertube")
}

fn fixture(name: &str) -> Value {
    let path = fixtures_dir().join(format!("{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

/// Every fixture these tests parse.
const PARSED: &[&str] = &[
    "search_all",
    "search_videos",
    "search_channels",
    "search_playlists",
    "search_live",
    "search_all_continuation",
    "search_videos_continuation",
    "search_channels_continuation",
    "search_playlists_continuation",
    "browse_channel_home",
    "browse_channel_videos",
    "browse_channel_playlists",
    "browse_channel_videos_continuation",
    "browse_channel_playlists_continuation",
    "browse_channel_shorts",
    "browse_channel_live",
    "browse_channel_podcasts",
    "browse_channel_videos_popular",
    "browse_channel_videos_popular_continuation",
    "browse_channel_videos_oldest",
    "browse_channel_search",
    "browse_channel_search_continuation",
    "browse_channel_about",
    "browse_channel_home_few_tabs",
    "browse_playlist",
    "browse_playlist_continuation",
    "next",
    "next_playlist",
    "next_chapters",
    "player",
    "player_reload_required",
    "player_age_restricted",
    "player_members_only",
    "player_region_locked",
    "player_live",
    "player_upcoming",
    "guide_anonymous",
    "browse_library_anonymous",
    "browse_subscriptions_anonymous",
    "browse_liked_anonymous",
    "browse_playlist_aggregation_anonymous",
    "account_menu_anonymous",
    "account_menu_signed_in",
];

fn settings() -> insta::Settings {
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_path("snapshots");
    settings.set_prepend_module_to_snapshot(false);
    settings
}

fn ids(items: &[SearchItem]) -> Vec<&str> {
    items.iter().map(SearchItem::id).collect()
}

fn videos(items: &[SearchItem]) -> Vec<&YtVideo> {
    items
        .iter()
        .filter_map(|item| match item {
            SearchItem::Video(video) => Some(video),
            _ => None,
        })
        .collect()
}

fn blender() -> YtChannelRef {
    YtChannelRef {
        id: "UCSMOQeBJ2RAnuFungnQOxLg".into(),
        name: "Blender".into(),
        handle: Some("@BlenderOfficial".into()),
        thumbnails: vec![],
    }
}

/// `channel` without its avatar, to compare what names it.
fn named(channel: Option<&YtChannelRef>) -> Option<YtChannelRef> {
    channel.map(|channel| YtChannelRef {
        thumbnails: vec![],
        ..channel.clone()
    })
}

/// Whether `channel` has an avatar from `YouTube`'s image host.
fn has_avatar(channel: Option<&YtChannelRef>) -> bool {
    channel.is_some_and(|channel| {
        !channel.thumbnails.is_empty()
            && channel
                .thumbnails
                .iter()
                .all(|thumbnail| thumbnail.url.starts_with("https://yt3."))
    })
}

#[test]
fn every_fixture_is_covered() {
    // The TV client's are in `tv/` (`tests/innertube_tv.rs`)
    let on_disk = std::fs::read_dir(fixtures_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect::<BTreeSet<_>>();
    let parsed = PARSED
        .iter()
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>();
    assert_eq!(on_disk, parsed);
}

#[test]
fn search_pages_parse() {
    let settings = settings();
    for name in [
        "search_all",
        "search_videos",
        "search_channels",
        "search_playlists",
        "search_live",
    ] {
        let results = parse::search(&fixture(name)).unwrap();
        assert!(!results.page.items.is_empty(), "{name}");
        assert!(results.page.continuation.is_some(), "{name}");
        settings.bind(|| insta::assert_json_snapshot!(name, results));
    }
}

#[test]
fn mixed_search_results_keep_every_known_kind_and_skip_the_rest() {
    let results = parse::search(&fixture("search_all")).unwrap();
    assert_eq!(results.estimated_results, Some(8_452_667));
    // 27 items: 16 videos, 3 playlists, 1 channel, and 7 the parser skips
    // (4 ads, 2 Shorts shelves, an ad slot).
    assert_eq!(
        ids(&results.page.items),
        [
            "PL6B3937A5D230E335",
            "WhWc3b3KhnY",
            "_cMxraX_5RE",
            "PLav47HAVZMjnTFVZL-aImCQIC0uLZtNCz",
            "UXqq0ZvbOnk",
            "yKXsm7Ko0-w",
            "UCz75RVbH8q2jdBJ4SnwuZZQ",
            "p3BVgW0XQls",
            "-hwMHF1rXvU",
            "FDOXcBINN8s",
            "u9lj-c29dxI",
            "PVGeM40dABA",
            "l5OZu-IrXpw",
            "mN0zPOpADL4",
            "PLxfDB46ZKGWSFqExTR2L4ruShEVI0-qf8",
            "0YEP4XuE2BQ",
            "o8P4F7MnJqo",
            "RJnKaAtBPhA",
            "eRsGyueVLvQ",
            "Z4C82eyhwgU",
        ]
    );

    let SearchItem::Video(spring) = &results.page.items[1] else {
        panic!("not a video");
    };
    assert_eq!(spring.title, "Spring - Blender Open Movie");
    assert_eq!(
        named(spring.channel.as_ref()),
        Some(YtChannelRef {
            id: "UCz75RVbH8q2jdBJ4SnwuZZQ".into(),
            name: "Blender Studio".into(),
            handle: Some("@BlenderStudio".into()),
            thumbnails: vec![],
        })
    );
    // A search result shows its channel's avatar.
    assert!(has_avatar(spring.channel.as_ref()), "{spring:?}");
    assert_eq!(spring.duration_secs, Some(465));
    assert_eq!(spring.view_count, Some(11_035_888));
    assert_eq!(spring.published_text.as_deref(), Some("7 years ago"));
    assert_eq!(spring.live, LiveStatus::None);
    assert!(
        spring
            .description
            .as_deref()
            .unwrap()
            .starts_with("Produced by Blender Studio.")
    );
    assert_eq!(spring.thumbnails.len(), 2);
    assert_eq!(spring.thumbnails[1].width, Some(720));

    let SearchItem::Playlist(movies) = &results.page.items[0] else {
        panic!("not a playlist");
    };
    assert_eq!(movies.title, "Official Blender Open Movies");
    assert_eq!(movies.kind, PlaylistKind::Playlist);
    assert_eq!(movies.owner, Some(blender()));
    assert_eq!(movies.video_count, Some(17));
    assert_eq!(
        movies.description.as_deref(),
        Some("Watch all the films made by Blender!")
    );
    assert_eq!(movies.thumbnails.len(), 2);

    let SearchItem::Channel(channel) = &results.page.items[6] else {
        panic!("not a channel");
    };
    assert_eq!(channel.title, "Blender Studio");
    assert_eq!(channel.handle.as_deref(), Some("@BlenderStudio"));
    assert_eq!(channel.subscriber_count, Some(578_000));
    // Protocol-relative avatar URLs get `https:`.
    assert!(
        channel.thumbnails[0]
            .url
            .starts_with("https://yt3.ggpht.com/")
    );
}

#[test]
fn filtered_searches_return_their_kind() {
    let videos_only = parse::search(&fixture("search_videos")).unwrap().page.items;
    // 25 items, 5 of them ads.
    assert_eq!(videos_only.len(), 20);
    assert!(
        videos_only
            .iter()
            .all(|item| matches!(item, SearchItem::Video(_)))
    );

    let channels = parse::search(&fixture("search_channels"))
        .unwrap()
        .page
        .items;
    assert_eq!(channels.len(), 20);
    let handles = channels
        .iter()
        .map(|item| match item {
            SearchItem::Channel(channel) => channel.handle.clone().unwrap(),
            _ => panic!("not a channel"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        handles[..3],
        ["@BlenderOfficial", "@estoesblender", "@blenderguru"]
    );
    let SearchItem::Channel(guru) = &channels[2] else {
        unreachable!()
    };
    assert_eq!(guru.subscriber_count, Some(3_450_000));

    let playlists = parse::search(&fixture("search_playlists"))
        .unwrap()
        .page
        .items;
    assert_eq!(playlists.len(), 20);
    assert!(
        playlists
            .iter()
            .all(|item| matches!(item, SearchItem::Playlist(_)))
    );
    assert_eq!(
        ids(&playlists)[..2],
        ["PL6B3937A5D230E335", "PLav47HAVZMjnTFVZL-aImCQIC0uLZtNCz"]
    );

    let live = parse::search(&fixture("search_live")).unwrap().page.items;
    let live = videos(&live);
    assert_eq!(live.len(), 20);
    for video in live {
        assert_eq!(video.live, LiveStatus::Live, "{}", video.id);
        assert_eq!(video.duration_secs, None, "{}", video.id);
        assert!(video.view_count.is_some(), "{}", video.id);
    }
}

#[test]
fn search_continuations_parse() {
    let settings = settings();
    for (name, kind) in [
        ("search_all_continuation", None),
        ("search_videos_continuation", Some("video")),
        ("search_channels_continuation", Some("channel")),
        ("search_playlists_continuation", Some("playlist")),
    ] {
        let page = parse::continuation(&fixture(name));
        assert!(!page.items.is_empty(), "{name}");
        assert!(page.continuation.is_some(), "{name}");
        if let Some(kind) = kind {
            assert!(
                page.items.iter().all(|item| match item {
                    SearchItem::Video(_) => kind == "video",
                    SearchItem::Channel(_) => kind == "channel",
                    SearchItem::Playlist(_) => kind == "playlist",
                }),
                "{name}"
            );
        }
        settings.bind(|| insta::assert_json_snapshot!(name, page));
    }
    // The mixed continuation's `movieRenderer` (a paid film) and Shorts
    // shelves are skipped: 22 items, 19 kept.
    assert_eq!(
        parse::continuation(&fixture("search_all_continuation"))
            .items
            .len(),
        19
    );
}

#[test]
fn channel_tabs_parse() {
    let settings = settings();
    for (name, tab) in [
        ("browse_channel_home", ChannelTab::Home),
        ("browse_channel_videos", ChannelTab::Videos),
        ("browse_channel_playlists", ChannelTab::Playlists),
    ] {
        let page = parse::channel(&fixture(name), tab).unwrap();
        settings.bind(|| insta::assert_json_snapshot!(name, page));
    }

    let home = parse::channel(&fixture("browse_channel_home"), ChannelTab::Home).unwrap();
    let channel = &home.channel;
    assert_eq!(channel.id, "UCSMOQeBJ2RAnuFungnQOxLg");
    assert_eq!(channel.title, "Blender");
    assert_eq!(channel.handle.as_deref(), Some("@BlenderOfficial"));
    assert_eq!(channel.subscriber_count, Some(1_260_000));
    assert_eq!(channel.video_count, Some(1_500));
    assert!(
        channel
            .description
            .as_deref()
            .unwrap()
            .starts_with("Official YouTube channel for Blender")
    );
    assert_eq!(channel.thumbnails[0].width, Some(900));
    assert!(!channel.banner.is_empty());
    // The featured video, 9 shelves of lockups (4 each, cut by the capture),
    // and the two channels of the "Official Blender Channels" shelf; the
    // posts shelf is skipped.
    assert_eq!(home.page.items[0].id(), "pvUy69I_Xuk");
    let channels = home
        .page
        .items
        .iter()
        .filter(|item| matches!(item, SearchItem::Channel(_)))
        .count();
    assert_eq!(channels, 2);
    assert_eq!(home.page.continuation, None);

    let uploads = parse::channel(&fixture("browse_channel_videos"), ChannelTab::Videos).unwrap();
    assert_eq!(uploads.channel.id, "UCSMOQeBJ2RAnuFungnQOxLg");
    let uploads_videos = videos(&uploads.page.items);
    assert_eq!(uploads_videos.len(), 10);
    let first = uploads_videos[0];
    assert_eq!(first.id, "pvUy69I_Xuk");
    assert_eq!(first.title, "What's New in Blender 5.3! Official Overview");
    assert_eq!(first.duration_secs, Some(28 * 60 + 1));
    assert_eq!(first.view_count, Some(348_000));
    assert_eq!(first.published_text.as_deref(), Some("3 weeks ago"));
    // A channel's own uploads don't name the channel; the parser fills it
    // in, with the header's avatar.
    assert_eq!(named(first.channel.as_ref()), Some(blender()));
    assert!(has_avatar(first.channel.as_ref()));
    assert!(uploads.page.continuation.is_some());

    let playlists =
        parse::channel(&fixture("browse_channel_playlists"), ChannelTab::Playlists).unwrap();
    assert_eq!(playlists.page.items.len(), 10);
    let SearchItem::Playlist(conference) = &playlists.page.items[0] else {
        panic!("not a playlist");
    };
    assert_eq!(conference.id, "PLa1F2ddGya_-I9y1nXALrBqrZNdlUE012");
    assert_eq!(conference.title, "Blender Conference 2026");
    assert_eq!(conference.video_count, Some(95));
    // The byline is just "Playlist", linking to the channel: the owner is
    // the page's channel (with the header's avatar).
    assert_eq!(named(conference.owner.as_ref()), Some(blender()));
    assert!(has_avatar(conference.owner.as_ref()));
    assert!(playlists.page.items.iter().any(|item| matches!(
        item,
        SearchItem::Playlist(playlist) if playlist.kind == PlaylistKind::Podcast
    )));
    assert!(playlists.page.continuation.is_some());
}

fn sorts(chips: &[YtSortChip]) -> Vec<(ChannelSort, bool)> {
    chips
        .iter()
        .map(|chip| (chip.sort, chip.selected))
        .collect()
}

#[test]
fn a_channel_lists_the_tabs_it_has_and_its_abouts_token() {
    let home = parse::channel(&fixture("browse_channel_home"), ChannelTab::Home).unwrap();
    // Posts and Search aren't tabs of their own here
    assert_eq!(home.tabs, ChannelTab::ALL);
    assert!(home.about_continuation.is_some());
    assert_eq!(home.sorts, vec![]);

    // Tom Scott has Shows, Posts and Search besides, which aren't tabs here
    let few = parse::channel(&fixture("browse_channel_home_few_tabs"), ChannelTab::Home).unwrap();
    assert_eq!(few.channel.id, "UCBa659QWEk1AI4Tg--mrJ2A");
    assert_eq!(
        few.tabs,
        [ChannelTab::Home, ChannelTab::Videos, ChannelTab::Playlists]
    );

    // Every tab's page lists them too
    let videos = parse::channel(&fixture("browse_channel_videos"), ChannelTab::Videos).unwrap();
    assert_eq!(videos.tabs, ChannelTab::ALL);
}

#[test]
fn the_home_page_is_shelves_of_what_the_channel_features() {
    let home = parse::channel(&fixture("browse_channel_home"), ChannelTab::Home).unwrap();
    let titles = home
        .shelves
        .iter()
        .map(|shelf| shelf.title.as_deref())
        .collect::<Vec<_>>();
    // The featured video is a shelf of its own, untitled; the posts shelf
    // has nothing known and is left out.
    assert_eq!(titles[0], None);
    assert_eq!(ids(&home.shelves[0].items), ["pvUy69I_Xuk"]);
    assert!(
        titles.contains(&Some("Official Blender Channels")),
        "{titles:?}"
    );
    assert!(!titles.contains(&Some("Posts")), "{titles:?}");
    let channels = home
        .shelves
        .iter()
        .find(|shelf| shelf.title.as_deref() == Some("Official Blender Channels"))
        .unwrap();
    assert!(
        channels
            .items
            .iter()
            .all(|item| matches!(item, SearchItem::Channel(_)))
    );
    assert_eq!(channels.items.len(), 2);
    // Every item of a shelf is in the flattened page too
    let shelved = home
        .shelves
        .iter()
        .map(|shelf| shelf.items.len())
        .sum::<usize>();
    assert_eq!(shelved, home.page.items.len());
    // Only the home page has shelves
    let videos = parse::channel(&fixture("browse_channel_videos"), ChannelTab::Videos).unwrap();
    assert_eq!(videos.shelves, vec![]);
}

#[test]
fn the_shorts_live_and_podcasts_tabs_parse() {
    let settings = settings();
    for (name, tab) in [
        ("browse_channel_shorts", ChannelTab::Shorts),
        ("browse_channel_live", ChannelTab::Live),
        ("browse_channel_podcasts", ChannelTab::Podcasts),
        ("browse_channel_home_few_tabs", ChannelTab::Home),
    ] {
        let page = parse::channel(&fixture(name), tab).unwrap();
        settings.bind(|| insta::assert_json_snapshot!(name, page));
    }

    let shorts = parse::channel(&fixture("browse_channel_shorts"), ChannelTab::Shorts).unwrap();
    let shorts_videos = videos(&shorts.page.items);
    assert_eq!(shorts_videos.len(), 10);
    assert!(shorts_videos.iter().all(|video| video.is_short));
    let first = shorts_videos[0];
    assert_eq!(first.id, "ljj8nhLYt6A");
    assert_eq!(first.title, "Participate in Blender Fundraiser for 2027");
    assert_eq!(first.view_count, Some(15_000));
    assert_eq!(first.duration_secs, None);
    assert_eq!(named(first.channel.as_ref()), Some(blender()));
    // The Shorts tab is one page: Blender has no more
    assert_eq!(shorts.page.continuation, None);
    assert_eq!(
        sorts(&shorts.sorts),
        [
            (ChannelSort::Latest, true),
            (ChannelSort::Popular, false),
            (ChannelSort::Oldest, false)
        ]
    );

    let live = parse::channel(&fixture("browse_channel_live"), ChannelTab::Live).unwrap();
    let streams = videos(&live.page.items);
    assert_eq!(streams.len(), 10);
    assert_eq!(streams[0].id, "x-IFZHHKrW8");
    assert_eq!(
        streams[0].title,
        "PAINT features + Bye 2026! | Blender Today LIVE #294"
    );
    assert!(
        streams[0]
            .published_text
            .as_deref()
            .unwrap()
            .starts_with("Streamed")
    );
    assert!(live.page.continuation.is_some());
    assert_eq!(live.sorts.len(), 3);

    let podcasts =
        parse::channel(&fixture("browse_channel_podcasts"), ChannelTab::Podcasts).unwrap();
    let [SearchItem::Playlist(podcast)] = podcasts.page.items.as_slice() else {
        panic!("not one podcast: {:?}", podcasts.page.items);
    };
    assert_eq!(podcast.id, "PLa1F2ddGya__t5L-fgRpzUZmbjFLTDI1o");
    assert_eq!(podcast.kind, PlaylistKind::Podcast);
    assert_eq!(named(podcast.owner.as_ref()), Some(blender()));
    assert_eq!(podcasts.sorts, vec![]);
}

#[test]
fn a_tabs_sort_chips_reload_it_sorted() {
    let uploads = parse::channel(&fixture("browse_channel_videos"), ChannelTab::Videos).unwrap();
    assert_eq!(
        sorts(&uploads.sorts),
        [
            (ChannelSort::Latest, true),
            (ChannelSort::Popular, false),
            (ChannelSort::Oldest, false)
        ]
    );
    assert!(uploads.sorts.iter().all(|chip| !chip.token.is_empty()));

    let settings = settings();
    for (name, first, selected) in [
        (
            "browse_channel_videos_popular",
            "aqz-KE-bpKQ",
            ChannelSort::Popular,
        ),
        (
            "browse_channel_videos_oldest",
            "YE7VzlLtp-4",
            ChannelSort::Oldest,
        ),
    ] {
        let (page, chips) = parse::sorted_continuation(&fixture(name));
        // The chip bar comes back with the chosen one selected
        assert_eq!(
            chips
                .iter()
                .filter(|chip| chip.selected)
                .map(|chip| chip.sort)
                .collect::<Vec<_>>(),
            [selected],
            "{name}"
        );
        let sorted = videos(&page.items);
        assert_eq!(sorted.len(), 10, "{name}");
        assert_eq!(sorted[0].id, first, "{name}");
        // A sorted page reloads the tab: it names no channel itself
        assert!(sorted.iter().all(|video| video.channel.is_none()), "{name}");
        assert!(page.continuation.is_some(), "{name}");
        settings.bind(|| insta::assert_json_snapshot!(name, page));
    }

    let next = parse::continuation(&fixture("browse_channel_videos_popular_continuation"));
    assert_eq!(videos(&next.items).len(), 10);
    assert_eq!(next.items[0].id(), "0I-4a1q0YLE");
    assert!(next.continuation.is_some());
    settings.bind(|| {
        insta::assert_json_snapshot!("browse_channel_videos_popular_continuation", next);
    });

    // Anything else has no chips
    let (page, chips) = parse::sorted_continuation(&fixture("browse_channel_about"));
    assert_eq!(chips, vec![]);
    assert!(page.items.is_empty());
}

#[test]
fn a_channel_search_finds_its_videos() {
    let found = parse::channel_search(&fixture("browse_channel_search")).unwrap();
    assert_eq!(found.channel.id, "UCSMOQeBJ2RAnuFungnQOxLg");
    let results = videos(&found.page.items);
    assert_eq!(results.len(), 30);
    assert_eq!(results[0].id, "kMDB7c0ZiKA");
    assert_eq!(results[0].title, "What are Blender Geometry Nodes?");
    assert_eq!(named(results[0].channel.as_ref()), Some(blender()));
    assert!(results[0].duration_secs.is_some());
    assert!(found.page.continuation.is_some());
    settings().bind(|| insta::assert_json_snapshot!("browse_channel_search", found));

    let next = parse::continuation(&fixture("browse_channel_search_continuation"));
    assert_eq!(videos(&next.items).len(), 29);
    settings().bind(|| {
        insta::assert_json_snapshot!("browse_channel_search_continuation", next);
    });

    // A channel's tab isn't its search
    let tab = parse::channel_search(&fixture("browse_channel_videos")).unwrap();
    assert!(tab.page.items.is_empty());
    assert!(parse::channel_search(&serde_json::json!({})).is_err());
}

#[test]
fn a_channels_about_says_when_it_joined_its_links_and_numbers() {
    let about = parse::channel_about(&fixture("browse_channel_about")).unwrap();
    assert_eq!(
        about.description.as_deref(),
        Some(
            "Official YouTube channel for Blender, the Free and Open Source 3D Creation Suite.\n\nThe Freedom to Create"
        )
    );
    assert_eq!(
        about.joined_at,
        NaiveDate::from_ymd_opt(2008, 5, 29)
            .unwrap()
            .and_hms_opt(0, 0, 0)
    );
    assert_eq!(about.view_count, Some(135_936_605));
    assert_eq!(about.video_count, Some(1_599));
    assert_eq!(about.subscriber_count, Some(1_260_000));
    assert_eq!(
        about.url.as_deref(),
        Some("https://www.youtube.com/@BlenderOfficial")
    );
    assert_eq!(about.links.len(), 8);
    // A link goes where YouTube's redirect leads
    assert_eq!(
        about.links[0],
        ChannelLink {
            title: "Donations".into(),
            url: "https://fund.blender.org".into(),
        }
    );
    assert!(
        about
            .links
            .iter()
            .all(|link| !link.url.contains("youtube.com/redirect"))
    );
    assert_eq!(about.banner, None);
    settings().bind(|| insta::assert_json_snapshot!("browse_channel_about", about));

    // A response without an about has none
    assert_eq!(
        parse::channel_about(&fixture("browse_channel_videos")),
        None
    );
    assert_eq!(parse::channel_about(&serde_json::json!({})), None);
}

#[test]
fn a_missing_tab_is_an_empty_page_not_the_home_page() {
    // A channel without the requested tab answers with its home tab selected.
    let page = parse::channel(&fixture("browse_channel_home"), ChannelTab::Podcasts).unwrap();
    assert_eq!(page.channel.id, "UCSMOQeBJ2RAnuFungnQOxLg");
    assert!(page.page.items.is_empty());
    assert_eq!(page.page.continuation, None);
}

#[test]
fn channel_tab_continuations_parse() {
    let settings = settings();
    let videos_page = parse::continuation(&fixture("browse_channel_videos_continuation"));
    assert_eq!(videos(&videos_page.items).len(), 10);
    assert!(videos_page.continuation.is_some());
    settings.bind(|| {
        insta::assert_json_snapshot!("browse_channel_videos_continuation", videos_page);
    });

    let playlists_page = parse::continuation(&fixture("browse_channel_playlists_continuation"));
    assert_eq!(playlists_page.items.len(), 7);
    // The last page.
    assert_eq!(playlists_page.continuation, None);
    settings.bind(|| {
        insta::assert_json_snapshot!("browse_channel_playlists_continuation", playlists_page);
    });
}

#[test]
fn playlists_parse() {
    let settings = settings();
    let page = parse::playlist(
        &fixture("browse_playlist"),
        "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB",
    )
    .unwrap();
    settings.bind(|| insta::assert_json_snapshot!("browse_playlist", page));

    let playlist = &page.playlist;
    assert_eq!(playlist.id, "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB");
    assert_eq!(playlist.title, "Blender Today LIVE");
    assert_eq!(playlist.owner, Some(blender()));
    assert_eq!(playlist.video_count, Some(320));
    assert!(
        playlist
            .description
            .as_deref()
            .unwrap()
            .starts_with("Weekly live show")
    );
    assert_eq!(playlist.thumbnails[0].width, Some(480));

    assert_eq!(page.page.items.len(), 10);
    let first = &page.page.items[0];
    assert_eq!(first.id, "x-IFZHHKrW8");
    assert_eq!(
        first.title,
        "PAINT features + Bye 2026! | Blender Today LIVE #294"
    );
    assert_eq!(named(first.channel.as_ref()), Some(blender()));
    assert!(
        has_avatar(first.channel.as_ref()),
        "a playlist entry's avatar"
    );
    assert_eq!(first.duration_secs, Some(5_011));
    assert_eq!(first.view_count, Some(19_000));
    assert_eq!(
        first.published_text.as_deref(),
        Some("Streamed 12 days ago")
    );
    assert_eq!(first.thumbnails.len(), 4);
    // The items' own continuation, not the section list's.
    assert!(
        page.page
            .continuation
            .as_deref()
            .unwrap()
            .starts_with("4qmFsgKBARIk")
    );

    let next = parse::video_continuation(&fixture("browse_playlist_continuation"));
    assert_eq!(next.items.len(), 10);
    assert_eq!(next.items[0].id, "PZ0Ujy9OW5Q");
    assert!(next.continuation.is_some());
    settings.bind(|| insta::assert_json_snapshot!("browse_playlist_continuation", next));
}

#[test]
fn watch_pages_parse() {
    let settings = settings();
    let page = parse::watch(&fixture("next")).unwrap();
    settings.bind(|| insta::assert_json_snapshot!("next", page));

    assert_eq!(page.video.id, "SkVqJ1SGeL0");
    assert_eq!(page.video.title, "Caminandes 3: Llamigos");
    assert_eq!(named(page.video.channel.as_ref()), Some(blender()));
    assert!(
        has_avatar(page.video.channel.as_ref()),
        "the owner's avatar"
    );
    assert_eq!(page.video.channel.as_ref().unwrap().thumbnails.len(), 3);
    assert_eq!(page.video.view_count, Some(1_086_112));
    assert_eq!(page.like_count, Some(13_345));
    assert_eq!(page.video.published_text.as_deref(), Some("10 years ago"));
    assert!(
        page.video
            .description
            .as_deref()
            .unwrap()
            .starts_with("In this episode")
    );
    assert_eq!(
        page.published_at.unwrap().to_string(),
        "2016-01-29 00:00:00"
    );
    assert_eq!(page.channel_subscriber_count, Some(1_260_000));
    assert_eq!(page.related.items.len(), 6);
    assert_eq!(page.related.items[0].id, "Z4C82eyhwgU");
    assert_eq!(page.related.items[0].view_count, Some(1_300_000));
    assert_eq!(
        page.related.items[0].published_text.as_deref(),
        Some("13y ago")
    );
    // Related videos' bylines aren't links; the avatar links the channel.
    assert_eq!(
        named(page.related.items[0].channel.as_ref()),
        Some(blender())
    );
    assert!(has_avatar(page.related.items[0].channel.as_ref()));
    // Caminandes has no chapters: neither markers nor description timestamps.
    assert_eq!(page.chapters, vec![]);
    assert!(page.related.continuation.is_some());
    assert_eq!(page.playlist, None);

    let with_playlist = parse::watch(&fixture("next_playlist")).unwrap();
    settings.bind(|| insta::assert_json_snapshot!("next_playlist", with_playlist));
    let panel = with_playlist.playlist.unwrap();
    assert_eq!(panel.playlist.id, "PL6B3937A5D230E335");
    assert_eq!(panel.playlist.title, "Official Blender Open Movies");
    assert_eq!(panel.playlist.owner, Some(blender()));
    assert_eq!(panel.playlist.video_count, Some(17));
    assert_eq!(panel.videos.len(), 17);
    assert_eq!(panel.current_index, Some(9));
    assert_eq!(panel.videos[9].id, "SkVqJ1SGeL0");
    assert_eq!(panel.videos[0].duration_secs, Some(391));
    // A collaboration's byline links the first collaborator.
    assert_eq!(
        panel.videos[0]
            .channel
            .as_ref()
            .map(|channel| channel.name.as_str()),
        Some("Blender Studio")
    );
}

/// The chapters `chapters` lists, as `(title, start)`.
fn chapter_starts(chapters: &[Chapter]) -> Vec<(&str, f64)> {
    chapters
        .iter()
        .map(|chapter| (chapter.title.as_str(), chapter.start))
        .collect()
}

const BLENDER_4_CHAPTERS: [(&str, f64); 8] = [
    ("Intro", 0.0),
    ("User Interface", 11.0),
    ("Modeling", 141.0),
    ("Geometry Nodes", 195.0),
    ("Rigging & Animation", 304.0),
    ("Shading", 439.0),
    ("Rendering", 522.0),
    ("Video & Compositing", 628.0),
];

#[test]
fn a_watch_pages_chapters_are_its_macro_markers() {
    let page = parse::watch(&fixture("next_chapters")).unwrap();
    settings().bind(|| insta::assert_json_snapshot!("next_chapters", page));

    assert_eq!(page.video.id, "LcQkk7NbOoY");
    assert_eq!(chapter_starts(&page.chapters), BLENDER_4_CHAPTERS);
    // Each marker has its frame (YouTube's image host, at two sizes).
    for chapter in &page.chapters {
        assert_eq!(chapter.thumbnails.len(), 2, "{chapter:?}");
        assert!(
            chapter.thumbnails[0]
                .url
                .starts_with("https://i.ytimg.com/")
        );
    }
    assert!(has_avatar(page.video.channel.as_ref()));
    assert!(page.like_count.is_some());
}

#[test]
fn without_markers_a_watch_pages_chapters_are_its_descriptions_timestamps() {
    let mut response = fixture("next_chapters");
    response["engagementPanels"] = Value::Array(vec![]);
    response["playerOverlays"] = Value::Null;
    let page = parse::watch(&response).unwrap();
    // The same chapters, from the description's `00:00 Intro` lines,
    // without frames.
    assert_eq!(chapter_starts(&page.chapters), BLENDER_4_CHAPTERS);
    assert!(page.chapters.iter().all(|x| x.thumbnails.is_empty()));

    // Without timestamps in the description either, there are none.
    let description =
        response["contents"]["twoColumnWatchNextResults"]["results"]["results"]["contents"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find_map(|item| item.get_mut("videoSecondaryInfoRenderer"))
            .unwrap();
    description["attributedDescription"] = serde_json::json!({"content": "No chapters here"});
    assert_eq!(parse::watch(&response).unwrap().chapters, vec![]);
}

#[test]
fn player_responses_parse_and_classify() {
    let settings = settings();
    for name in [
        "player",
        "player_reload_required",
        "player_age_restricted",
        "player_members_only",
        "player_region_locked",
        "player_live",
        "player_upcoming",
    ] {
        let response = parse::player(&fixture(name), "US").unwrap();
        assert!(response.details.is_some(), "{name}");
        settings.bind(|| insta::assert_json_snapshot!(name, response));
    }

    let ok = parse::player(&fixture("player"), "US").unwrap();
    assert_eq!(ok.playability, Playability::Ok);
    let details = ok.details.unwrap();
    assert_eq!(details.video.id, "SkVqJ1SGeL0");
    assert_eq!(details.video.duration_secs, Some(150));
    assert_eq!(details.video.view_count, Some(1_086_112));
    assert_eq!(details.video.channel, Some(blender()));
    assert_eq!(
        details.published_at.unwrap().to_string(),
        "2016-01-30 00:05:27"
    );
    assert_eq!(details.category.as_deref(), Some("Film & Animation"));
    assert_eq!(details.like_count, Some(13_345));
    assert!(details.is_family_safe);
    assert_eq!(details.visibility, Visibility::Public);
    assert!(details.keywords.contains(&"blender".to_string()));

    assert!(matches!(
        parse::player(&fixture("player_reload_required"), "US").unwrap().playability,
        Playability::MetadataOnly { reason: Some(reason) } if reason == "The page needs to be reloaded."
    ));
    assert_eq!(
        parse::player(&fixture("player_age_restricted"), "US")
            .unwrap()
            .playability,
        Playability::AgeRestricted {
            reason: Some("Sign in to confirm your age".into())
        }
    );
    assert!(matches!(
        parse::player(&fixture("player_members_only"), "US").unwrap().playability,
        Playability::MembersOnly { reason: Some(reason) } if reason.contains("members on level")
    ));
    assert_eq!(
        parse::player(&fixture("player_region_locked"), "US")
            .unwrap()
            .playability,
        Playability::RegionLocked {
            reason: Some("Video unavailable".into()),
            available_countries: vec!["JP".into()],
        }
    );
    // From Japan it isn't region locked, just unplayable for this client.
    assert_eq!(
        parse::player(&fixture("player_region_locked"), "JP")
            .unwrap()
            .playability,
        Playability::Unplayable {
            reason: Some("Video unavailable".into())
        }
    );

    let live = parse::player(&fixture("player_live"), "US").unwrap();
    assert_eq!(live.playability, Playability::Ok);
    let live = live.details.unwrap();
    assert_eq!(live.video.live, LiveStatus::Live);
    assert_eq!(live.video.duration_secs, None);
    assert!(live.is_live_content);
    assert_eq!(live.live_start.unwrap().to_string(), "2026-08-19 07:43:43");

    let upcoming = parse::player(&fixture("player_upcoming"), "US").unwrap();
    assert_eq!(
        upcoming.playability,
        Playability::Upcoming {
            reason: Some("This live event will begin in 17 minutes.".into()),
            starts_at: Some(
                moosicbox_date_utils::chrono::DateTime::from_timestamp(1_796_602_500, 0)
                    .unwrap()
                    .naive_utc()
            ),
        }
    );
    assert_eq!(upcoming.details.unwrap().video.live, LiveStatus::Upcoming);
}

#[test]
fn a_removed_video_is_unavailable_without_details() {
    // The live answer for a removed or unknown id (captured by hand on
    // 2026-12-06; the fixtures only cover yt-dlp's side of it).
    let response = serde_json::json!({
        "playabilityStatus": {"status": "ERROR", "reason": "This video is unavailable"}
    });
    let parsed = parse::player(&response, "US").unwrap();
    assert_eq!(
        parsed.playability,
        Playability::Unavailable {
            reason: Some("This video is unavailable".into())
        }
    );
    assert_eq!(parsed.details, None);
}

#[test]
fn the_account_menu_names_a_signed_in_account() {
    let anonymous = fixture("account_menu_anonymous");
    assert!(parse::is_signed_out(&anonymous));
    assert_eq!(parse::account(&anonymous), None);

    let signed_in = fixture("account_menu_signed_in");
    assert!(!parse::is_signed_out(&signed_in));
    assert_eq!(
        parse::account(&signed_in),
        Some(moosicbox_youtube_models::innertube::YoutubeAccount {
            name: Some("MoosicBox Test".into()),
            handle: Some("@moosicboxtest".into()),
            photo_url: Some(
                "https://yt3.ggpht.com/example-avatar=s88-c-k-c0x00ffffff-no-rj".into()
            ),
        })
    );

    // A signed-in answer without the header is an unnamed account
    let mut headless = signed_in;
    headless["actions"][0]["openPopupAction"]["popup"]["multiPageMenuRenderer"]
        .as_object_mut()
        .unwrap()
        .remove("header");
    assert_eq!(
        parse::account(&headless),
        Some(moosicbox_youtube_models::innertube::YoutubeAccount::default())
    );
}

#[test]
fn anonymous_account_responses_are_told_apart() {
    let guide = parse::guide(&fixture("guide_anonymous")).unwrap();
    assert!(!guide.signed_in);
    assert!(guide.subscriptions.is_empty());
    settings().bind(|| insta::assert_json_snapshot!("guide_anonymous", guide));

    for name in [
        "browse_library_anonymous",
        "browse_subscriptions_anonymous",
        "browse_liked_anonymous",
    ] {
        let response = fixture(name);
        assert!(parse::is_signed_out(&response), "{name}");
        assert!(
            parse::is_sign_in_prompt(&response) || parse::error_alert(&response).is_some(),
            "{name}"
        );
    }

    // What each signed-out account response parses as: the client turns
    // every one of them into `NotSignedIn`.
    for name in [
        "browse_library_anonymous",
        "browse_subscriptions_anonymous",
        "browse_liked_anonymous",
        "browse_playlist_aggregation_anonymous",
    ] {
        let response = fixture(name);
        let feed = parse::feed(&response);
        let parsed = serde_json::json!({
            "signedOut": parse::is_signed_out(&response),
            "signInPrompt": parse::is_sign_in_prompt(&response),
            "errorAlert": parse::error_alert(&response),
            "feedItems": feed.items.len(),
            "feedContinuation": feed.continuation,
        });
        settings().bind(|| insta::assert_json_snapshot!(name, parsed));
    }
    assert_eq!(
        parse::error_alert(&fixture("browse_liked_anonymous")).as_deref(),
        Some("The playlist does not exist.")
    );
    assert!(matches!(
        parse::playlist(&fixture("browse_liked_anonymous"), "LL"),
        Err(parse::ParseError::Alert(alert)) if alert == "The playlist does not exist."
    ));
    // The 401 body carries no InnerTube response at all.
    let unauthorized = fixture("browse_playlist_aggregation_anonymous");
    assert_eq!(unauthorized["error"]["status"], "UNAUTHENTICATED");
    assert!(parse::feed(&unauthorized).items.is_empty());

    // Signed-out content responses are signed out too, but aren't prompts.
    assert!(parse::is_signed_out(&fixture("browse_playlist")));
    assert!(!parse::is_sign_in_prompt(&fixture("browse_playlist")));
}

#[test]
fn every_response_carries_the_sessions_visitor_data() {
    for name in PARSED {
        if *name == "browse_playlist_aggregation_anonymous" {
            continue;
        }
        assert_eq!(
            parse::visitor_data(&fixture(name)).as_deref(),
            Some("CgtGSVhUVVJFLVZJU0lUT1Io3LHUrgYyCgoCVVMSBBoAIGc%3D"),
            "{name}"
        );
    }
}

#[test]
fn unknown_renderers_in_a_real_response_are_skipped() {
    let mut response = fixture("search_videos");
    let expected = parse::search(&response).unwrap();
    let items = response["contents"]["twoColumnSearchResultsRenderer"]["primaryContents"]
        ["sectionListRenderer"]["contents"][0]["itemSectionRenderer"]["contents"]
        .as_array_mut()
        .unwrap();
    items.insert(
        0,
        serde_json::json!({"brandNewRenderer": {"videoId": "zzzzzzzzzzz"}}),
    );
    items.insert(5, serde_json::json!({"lockupViewModel": {"contentId": "x", "contentType": "LOCKUP_CONTENT_TYPE_NEW"}}));
    items.push(serde_json::json!({"videoRenderer": {"title": {"simpleText": "no id"}}}));
    items.push(serde_json::json!(42));

    assert_eq!(parse::search(&response).unwrap(), expected);
}
