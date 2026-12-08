//! The `InnerTube` client against the real `YouTube`, anonymously.
//!
//! Ignored by default (they need the network, and `YouTube` changes): run with
//! `cargo test -p moosicbox_youtube --test innertube_live -- --ignored`.
//! The subjects are the Phase 0 fixtures' (the Blender channel and its Creative
//! Commons films).

use std::time::Duration;

use moosicbox_video_models::ChannelSort;
use moosicbox_youtube::innertube::{InnerTubeClient, InnerTubeError};
use moosicbox_youtube_models::{
    config::PacingConfig,
    innertube::{ChannelTab, LiveStatus, Playability, SearchFilter, SearchItem},
};

const CHANNEL: &str = "UCSMOQeBJ2RAnuFungnQOxLg";
const PLAYLIST: &str = "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB";
const VIDEO: &str = "SkVqJ1SGeL0";
/// Blender 4.0 New Features: a video with chapters.
const CHAPTERS_VIDEO: &str = "LcQkk7NbOoY";

fn client() -> InnerTubeClient {
    InnerTubeClient::builder()
        // Test builds simulate `switchy_time`, whose clock the real timer
        // doesn't advance: don't pace.
        .pacing(PacingConfig {
            min_request_interval: Duration::ZERO,
            max_retries: 3,
        })
        .build()
        .unwrap()
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_search_pages_and_assigns_visitor_data() {
    let client = client();
    assert_eq!(client.visitor_data(), None);

    let page = client
        .search_paged("blender open movie", SearchFilter::Videos, 0, 30)
        .await
        .unwrap();
    assert_eq!(page.items().len(), 30);
    assert!(
        page.items()
            .iter()
            .all(|item| matches!(item, SearchItem::Video(_)))
    );
    assert!(client.visitor_data().is_some());

    let channels = client
        .search("blender", SearchFilter::Channels)
        .await
        .unwrap();
    assert!(channels.page.items.iter().any(|item| item.id() == CHANNEL));
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_channel_tabs_and_playlists() {
    let client = client();

    let page = client.channel(CHANNEL, ChannelTab::Home).await.unwrap();
    assert_eq!(page.channel.handle.as_deref(), Some("@BlenderOfficial"));

    let uploads = client.channel_videos_paged(CHANNEL, 0, 40).await.unwrap();
    assert_eq!(uploads.items().len(), 40);
    assert!(uploads.items().iter().all(|video| video.channel.is_some()));

    let playlists = client
        .channel_playlists_paged(CHANNEL, 0, 40)
        .await
        .unwrap();
    assert!(playlists.items().len() > 10);

    let videos = client
        .playlist_videos_paged(PLAYLIST, 90, 20)
        .await
        .unwrap();
    assert_eq!(videos.items().len(), 20);
    assert!(videos.has_more());
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_channel_tabs_sorts_search_and_about() {
    let client = client();

    let home = client.channel_home(CHANNEL).await.unwrap();
    assert!(home.tabs.contains(&ChannelTab::Shorts), "{:?}", home.tabs);
    assert!(!home.shelves.is_empty());

    assert_eq!(
        client
            .channel_sorts(CHANNEL, ChannelTab::Videos)
            .await
            .unwrap(),
        ChannelSort::ALL
    );
    // Popular, past its first page: the most viewed come first
    let popular = client
        .channel_sorted_paged(
            CHANNEL,
            ChannelTab::Videos,
            Some(ChannelSort::Popular),
            0,
            40,
        )
        .await
        .unwrap();
    assert_eq!(popular.items().len(), 40);
    let views = popular
        .items()
        .iter()
        .filter_map(|item| match item {
            SearchItem::Video(video) => video.view_count,
            SearchItem::Channel(_) | SearchItem::Playlist(_) => None,
        })
        .collect::<Vec<_>>();
    assert!(views.windows(2).all(|pair| pair[0] >= pair[1]), "{views:?}");

    let shorts = client
        .channel_paged(CHANNEL, ChannelTab::Shorts, 0, 5)
        .await
        .unwrap();
    assert!(shorts.items().iter().all(|item| match item {
        SearchItem::Video(video) => video.is_short,
        SearchItem::Channel(_) | SearchItem::Playlist(_) => false,
    }));

    let found = client
        .channel_search_paged(CHANNEL, "geometry nodes", 0, 40)
        .await
        .unwrap();
    assert_eq!(found.items().len(), 40);

    let about = client.channel_about(CHANNEL).await.unwrap().unwrap();
    assert!(about.joined_at.is_some());
    assert!(about.view_count.is_some_and(|views| views > 100_000_000));
    assert!(!about.links.is_empty());
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_watch_page_and_player_metadata() {
    let client = client();

    let page = client.watch(VIDEO, None).await.unwrap();
    assert_eq!(page.video.title, "Caminandes 3: Llamigos");
    assert!(!page.related.items.is_empty());
    assert!(page.like_count.is_some_and(|likes| likes > 10_000));
    assert!(
        page.video
            .channel
            .as_ref()
            .is_some_and(|channel| !channel.thumbnails.is_empty()),
        "the owner's avatar"
    );

    // A video with chapters (macro markers)
    let chaptered = client.watch(CHAPTERS_VIDEO, None).await.unwrap();
    // Its description's links show where they go, not YouTube's shortened
    // text ("https://www.blender.org/download/rele...")
    let description = chaptered.video.description.unwrap_or_default();
    assert!(description.contains("https://"), "{description}");
    assert!(!description.contains("..."), "{description}");
    let chapters = chaptered.chapters;
    assert!(chapters.len() >= 3, "{chapters:?}");
    assert_eq!(chapters[0].start, 0.0);
    assert!(
        chapters
            .windows(2)
            .all(|pair| pair[0].start < pair[1].start)
    );

    let player = client.player(VIDEO).await.unwrap();
    assert!(player.playability.is_playable(), "{:?}", player.playability);
    let details = player.details.unwrap();
    assert_eq!(details.video.duration_secs, Some(150));
    assert_eq!(details.video.live, LiveStatus::None);

    let removed = client.player("xxxxxxxxxxx").await.unwrap();
    assert!(matches!(
        removed.playability,
        Playability::Unavailable { .. }
    ));
    assert_eq!(removed.details, None);
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_account_feeds_need_sign_in() {
    let client = client();
    assert!(matches!(
        client.liked_videos().await,
        Err(InnerTubeError::NotSignedIn)
    ));
    assert!(matches!(
        client.user_playlists().await,
        Err(InnerTubeError::NotSignedIn)
    ));
    assert!(matches!(
        client.subscriptions().await,
        Err(InnerTubeError::NotSignedIn)
    ));
    assert!(!client.guide().await.unwrap().signed_in);
}
