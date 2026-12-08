//! The TV client's (`TVHTML5`) responses (`tests/fixtures/innertube/tv/`,
//! captured anonymously on 2026-12-07): the pages an OAuth sign-in's account
//! requests fall back to when the web client rejects the token.

#![allow(clippy::too_many_lines)]

use std::{collections::BTreeSet, path::PathBuf};

use moosicbox_youtube::innertube::parse;
use moosicbox_youtube_models::innertube::{PlaylistKind, SearchItem, YtChannelRef};
use pretty_assertions::assert_eq;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/innertube/tv")
}

fn fixture(name: &str) -> Value {
    let path = fixtures_dir().join(format!("{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

#[test]
fn every_tv_fixture_is_covered() {
    let on_disk = std::fs::read_dir(fixtures_dir())
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<BTreeSet<_>>();
    let covered = [
        "browse_playlist",
        "browse_playlist_continuation",
        "browse_channel_home",
        "search_channels",
        "browse_subscriptions_anonymous",
        "browse_channels_anonymous",
        "browse_library_anonymous",
        "browse_liked_anonymous",
        "browse_playlist_aggregation_anonymous",
        "web_rejected_token",
        "tv_rejected_token",
    ]
    .into_iter()
    .map(ToString::to_string)
    .collect::<BTreeSet<_>>();
    assert_eq!(on_disk, covered);
}

fn blender() -> YtChannelRef {
    YtChannelRef {
        id: "UCSMOQeBJ2RAnuFungnQOxLg".into(),
        name: "Blender".into(),
        handle: Some("@BlenderOfficial".into()),
        thumbnails: vec![],
    }
}

#[test]
fn a_tv_playlist_page_parses() {
    let page = parse::tv::playlist(
        &fixture("browse_playlist"),
        "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB",
    )
    .unwrap();

    let playlist = &page.playlist;
    assert_eq!(playlist.id, "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB");
    assert_eq!(playlist.title, "Blender Today LIVE");
    assert_eq!(playlist.kind, PlaylistKind::Playlist);
    assert_eq!(playlist.video_count, Some(320));
    assert!(!playlist.thumbnails.is_empty());

    assert_eq!(page.page.items.len(), 10);
    let first = &page.page.items[0];
    assert_eq!(first.id, "x-IFZHHKrW8");
    assert_eq!(
        first.title,
        "PAINT features + Bye 2026! | Blender Today LIVE #294"
    );
    assert_eq!(first.duration_secs, Some(5_011));
    assert_eq!(first.view_count, Some(19_000));
    assert_eq!(first.published_text.as_deref(), Some("13d ago"));
    assert_eq!(first.channel, Some(blender()));
    assert!(!first.thumbnails.is_empty());
    assert!(!first.is_short);
    assert!(
        page.page
            .items
            .iter()
            .all(|video| video.channel == Some(blender()))
    );
    assert!(
        page.page
            .items
            .iter()
            .all(|video| video.duration_secs.is_some())
    );

    let token = page.page.continuation.expect("a continuation");
    assert!(
        token.starts_with("4qmFsgJcEiRWTFBMYTFGMmRkR3lhXzg3SEo3MnZf"),
        "{token}"
    );
}

#[test]
fn a_tv_playlist_continuation_parses() {
    let response = fixture("browse_playlist_continuation");
    let page = parse::tv::video_continuation(&response);
    assert_eq!(page.items.len(), 10);
    assert_eq!(
        page.items
            .iter()
            .take(3)
            .map(|video| video.id.as_str())
            .collect::<Vec<_>>(),
        ["nR6eHz6w3uI", "W6AYTbqAlcI", "nLpjVzjC824"]
    );
    assert!(
        page.items
            .iter()
            .all(|video| video.channel == Some(blender()))
    );
    assert!(page.continuation.is_some());

    let items = parse::tv::continuation(&response);
    assert_eq!(items.items.len(), 10);
    assert_eq!(items.continuation, page.continuation);
}

#[test]
fn a_tv_channel_page_parses_every_tile_kind() {
    let page = parse::tv::feed(&fixture("browse_channel_home")).unwrap();
    let count = |kind: fn(&SearchItem) -> bool| page.items.iter().filter(|item| kind(item)).count();

    // 40 videos and 4 Shorts, 4 playlists, and 4 channels (the channel's
    // five tab shortcuts aren't channels)
    assert_eq!(
        count(|item| matches!(item, SearchItem::Video(video) if !video.is_short)),
        40
    );
    assert_eq!(
        count(|item| matches!(item, SearchItem::Video(video) if video.is_short)),
        4
    );
    assert_eq!(count(|item| matches!(item, SearchItem::Playlist(_))), 4);
    assert_eq!(count(|item| matches!(item, SearchItem::Channel(_))), 4);

    let playlist = page
        .items
        .iter()
        .find_map(|item| match item {
            SearchItem::Playlist(playlist) => Some(playlist),
            _ => None,
        })
        .unwrap();
    assert_eq!(playlist.id, "PLa1F2ddGya_-I9y1nXALrBqrZNdlUE012");
    assert_eq!(playlist.title, "Blender Conference 2026");
    assert!(playlist.video_count.is_some());

    let channel = page
        .items
        .iter()
        .find_map(|item| match item {
            SearchItem::Channel(channel) => Some(channel),
            _ => None,
        })
        .unwrap();
    assert_eq!(channel.id, "UCAsj9iReHzLEYv9QawGzIOg");
    assert_eq!(channel.title, "Blender Developers");
    assert_eq!(channel.handle.as_deref(), Some("@BlenderDevelopers"));
    assert_eq!(channel.subscriber_count, Some(87_400));
    assert!(!channel.thumbnails.is_empty());

    let ids = page.items.iter().map(SearchItem::id).collect::<Vec<_>>();
    assert!(ids.iter().all(|id| !id.is_empty()), "{ids:?}");
}

#[test]
fn tv_channel_lockups_parse() {
    let page = parse::tv::feed(&fixture("search_channels")).unwrap();
    let channels = page
        .items
        .iter()
        .map(|item| match item {
            SearchItem::Channel(channel) => (
                channel.id.as_str(),
                channel.title.as_str(),
                channel.handle.as_deref(),
                channel.subscriber_count,
            ),
            other => panic!("{other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        channels,
        [
            (
                "UC6pJGaMdx5Ter_8zYbLoRgA",
                "BLENDER",
                Some("@estoesblender"),
                Some(716_000)
            ),
            (
                "UCSMOQeBJ2RAnuFungnQOxLg",
                "Blender",
                Some("@BlenderOfficial"),
                Some(1_260_000)
            ),
            (
                "UCOKHwx1VCdgnxwbjyb9Iu1g",
                "Blender Guru",
                Some("@blenderguru"),
                Some(3_450_000)
            ),
            (
                "UCCr_0Du4BTmSPb0XupLMFFA",
                "Blender N Chill",
                Some("@blendernchill"),
                Some(92_500)
            ),
        ]
    );
}

#[test]
fn tv_account_pages_answered_anonymously_are_sign_in_prompts() {
    for name in [
        "browse_subscriptions_anonymous",
        "browse_library_anonymous",
        "browse_channels_anonymous",
    ] {
        let response = fixture(name);
        assert!(parse::is_sign_in_prompt(&response), "{name}");
        assert!(parse::is_signed_out(&response), "{name}");
    }
    // A page with items isn't one
    for name in ["browse_playlist", "browse_channel_home"] {
        assert!(!parse::is_sign_in_prompt(&fixture(name)), "{name}");
    }
    // Liked videos and the playlists page answer errors instead
    assert_eq!(fixture("browse_liked_anonymous")["error"]["code"], 404);
    assert_eq!(
        fixture("browse_playlist_aggregation_anonymous")["error"]["status"],
        "UNAUTHENTICATED"
    );
    // A token neither client takes is a 401 from both
    for name in ["web_rejected_token", "tv_rejected_token"] {
        assert_eq!(fixture(name)["error"]["code"], 401, "{name}");
    }
}

#[test]
fn tv_responses_carry_the_sessions_visitor_data() {
    for name in [
        "browse_playlist",
        "browse_playlist_continuation",
        "browse_channel_home",
        "browse_subscriptions_anonymous",
    ] {
        assert_eq!(
            parse::visitor_data(&fixture(name)).as_deref(),
            Some("CgtGSVhUVVJFLVZJU0lUT1Io3LHUrgYyCgoCVVMSBBoAIGc%3D"),
            "{name}"
        );
    }
}
