//! `YoutubeVideoApi` over a fake `InnerTube` (the captured fixtures) and a
//! fake extractor (yt-dlp's captures): browsing and search, streams mapped
//! to `MediaStreamSource::RemoteUrl` with their expiry, stream sizes, the
//! library through `api_sources`, settings, sign-in, and the `cached()`
//! wrapper.

#![allow(clippy::too_many_lines)]

mod common;

use std::{collections::BTreeMap, time::Duration};

use common::{
    CHANNEL, CHAPTERS_VIDEO, LIVE, MISSING_VIDEO, NOT_YET_AVAILABLE, NOT_YET_AVAILABLE_FOR,
    PLAYLIST, SIGNED_IN_JAR, Setup, VIDEO, extraction, innertube, token_of,
};
use moosicbox_library::video::{self as library, LibraryVideoApi};
use moosicbox_media_models::{
    AudioCodec, AudioQualityTier, ContainerFormat, MediaKind, MediaQualityRequest, VideoPreference,
};
use moosicbox_music_api_models::{MediaStreamSource, search::api::ApiGlobalSearchResult};
use moosicbox_music_models::{ApiSource, ApiSources, PlaybackQuality, id::Id};
use moosicbox_video_api::{Error, VideoApi};
use moosicbox_video_models::{ChannelItem, ChannelSort, ChannelTabs, VideoArtworkKind};
use moosicbox_video_models::{Video, VideoSource};
use moosicbox_youtube::{
    API_SOURCE,
    innertube::{convert, parse},
    provider::{PREFERRED_AUDIO_FORMAT_SETTING, SYNC_INTERVAL_SETTING},
};
use moosicbox_youtube_models::{
    auth::AuthMode,
    config::PreferredAudioFormat,
    innertube::{ChannelTab, SearchItem},
};
use pretty_assertions::assert_eq;

fn sid(id: &str) -> Id {
    Id::String(id.to_string())
}

fn audio(tier: AudioQualityTier) -> MediaQualityRequest {
    MediaQualityRequest {
        audio: tier,
        video: VideoPreference::None,
    }
}

/// The URL of the `normal` capture's format `format_id`.
fn format_url(format_id: &str) -> String {
    extraction("normal").format(format_id).unwrap().url.clone()
}

fn remote(source: MediaStreamSource) -> (String, moosicbox_media_models::StreamFormat) {
    match source {
        MediaStreamSource::RemoteUrl { url, format, .. } => (url, format),
        other => panic!("not a remote URL: {other:?}"),
    }
}

#[test_log::test(switchy_async::test)]
async fn videos_come_from_the_player_endpoint() {
    let setup = Setup::new().await;
    let api = &setup.api;

    assert_eq!(api.source(), &*API_SOURCE);
    assert!(api.supports_library());
    assert!(api.supports_search());

    let video = api.video(&sid(VIDEO)).await.unwrap().unwrap();
    let expected = convert::video_details(
        parse::player(&innertube("player"), "US")
            .unwrap()
            .details
            .as_ref()
            .unwrap(),
    );
    assert_eq!(video, expected);
    assert_eq!(video.title, "Caminandes 3: Llamigos");
    assert!(video.published_at.is_some());
    // The player's metadata the catalog keeps
    assert_eq!(video.like_count, Some(13_345));
    assert_eq!(video.category.as_deref(), Some("Film & Animation"));
    assert!(
        video.keywords.iter().any(|keyword| keyword == "blender"),
        "{:?}",
        video.keywords
    );
    assert_eq!(video.channel.as_ref().unwrap().id, sid(CHANNEL));
    assert_eq!(video.api_source, *API_SOURCE);
    assert_eq!(video.source, VideoSource::Api(API_SOURCE.clone()));

    // An unavailable video is none; an id that isn't a video id isn't asked
    // for at all.
    assert_eq!(api.video(&sid(MISSING_VIDEO)).await.unwrap(), None);
    setup.innertube.clear();
    assert_eq!(api.video(&sid("not-an-id")).await.unwrap(), None);
    assert_eq!(api.video(&Id::Number(5)).await.unwrap(), None);
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());

    // Asked by ids, the ones YouTube has, in order.
    let page = api
        .videos(Some(&[sid(MISSING_VIDEO), sid(VIDEO)]), None, None)
        .await
        .unwrap();
    assert_eq!(page.total(), Some(1));
    assert_eq!(page.items(), [expected]);
}

#[test_log::test(switchy_async::test)]
async fn a_videos_page_is_its_watch_page_and_metadata_asked_for_at_once() {
    let setup = Setup::new().await;
    let api = &setup.api;

    let page = api.video_page(&sid(VIDEO)).await.unwrap().unwrap();
    let expected = convert::video_page(
        &parse::watch(&innertube("next")).unwrap(),
        parse::player(&innertube("player"), "US")
            .unwrap()
            .details
            .as_ref(),
    );
    // Related videos' publish dates count from now: compare without them.
    let undated = |mut page: moosicbox_video_models::VideoPage| {
        for video in std::iter::once(&mut page.video).chain(&mut page.related) {
            video.published_at = video.published_at.map(|_| Default::default());
        }
        page
    };
    assert_eq!(undated(page.clone()), undated(expected));
    assert_eq!(page.video.title, "Caminandes 3: Llamigos");
    assert!((page.video.duration - 150.0).abs() < f64::EPSILON);
    assert_eq!(page.video.like_count, Some(13_345));
    assert_eq!(page.channel_subscriber_count, Some(1_260_000));
    assert!(!page.video.channel.as_ref().unwrap().thumbnails.is_empty());
    assert_eq!(page.related.len(), 6);
    let mut calls = setup.innertube.calls();
    calls.sort();
    assert_eq!(calls, [format!("next:{VIDEO}"), format!("player:{VIDEO}")]);

    // Its related videos are known now: looking them up asks nothing.
    setup.innertube.clear();
    let related = page
        .related
        .iter()
        .map(|video| video.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(api.lookup_videos(&related).await.unwrap(), page.related);
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());
}

#[test_log::test(switchy_async::test)]
async fn a_videos_page_has_its_chapters() {
    let setup = Setup::new().await;
    let page = setup
        .api
        .video_page(&sid(CHAPTERS_VIDEO))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        page.video.title,
        "Blender 4.0 New Features Official Overview"
    );
    assert!((page.video.duration - 690.0).abs() < f64::EPSILON);
    assert_eq!(
        page.video
            .chapters
            .iter()
            .map(|chapter| (chapter.title.as_str(), chapter.start))
            .collect::<Vec<_>>(),
        [
            ("Intro", 0.0),
            ("User Interface", 11.0),
            ("Modeling", 141.0),
            ("Geometry Nodes", 195.0),
            ("Rigging & Animation", 304.0),
            ("Shading", 439.0),
            ("Rendering", 522.0),
            ("Video & Compositing", 628.0),
        ]
    );
    assert_eq!(
        page.video.chapter_at(200.0).unwrap().title,
        "Geometry Nodes"
    );
}

#[test_log::test(switchy_async::test)]
async fn a_missing_videos_page_is_none_and_a_failed_one_an_error() {
    let setup = Setup::new().await;
    let api = &setup.api;
    assert_eq!(api.video_page(&sid(MISSING_VIDEO)).await.unwrap(), None);
    setup.innertube.clear();
    assert_eq!(api.video_page(&sid("not-an-id")).await.unwrap(), None);
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());

    // Without the metadata, the watch page alone is the page.
    setup
        .innertube
        .failing
        .lock()
        .unwrap()
        .insert("player".into(), 500);
    let page = api.video_page(&sid(VIDEO)).await.unwrap().unwrap();
    assert_eq!(page.video.title, "Caminandes 3: Llamigos");
    assert!(page.video.duration.abs() < f64::EPSILON);
    assert_eq!(page.related.len(), 6);

    // Without the watch page, it fails.
    setup
        .innertube
        .failing
        .lock()
        .unwrap()
        .insert("next".into(), 500);
    assert!(matches!(
        api.video_page(&sid(VIDEO)).await,
        Err(Error::Other(_))
    ));
}

#[test_log::test(switchy_async::test)]
async fn a_batch_lookup_asks_only_for_videos_not_listed_yet() {
    let setup = Setup::new().await;
    let api = &setup.api;

    let results = api.search("blender open movie", None, None).await.unwrap();
    let listed = results
        .results
        .iter()
        .filter_map(|result| match result {
            ApiGlobalSearchResult::Video(video) => Some(video.video_id.clone()),
            _ => None,
        })
        .take(3)
        .collect::<Vec<_>>();
    assert_eq!(listed.len(), 3);

    setup.innertube.clear();
    let ids = [
        listed[0].clone(),
        sid(VIDEO),
        listed[1].clone(),
        sid(MISSING_VIDEO),
        listed[2].clone(),
    ];
    let videos = api.lookup_videos(&ids).await.unwrap();
    assert_eq!(
        videos.iter().map(|x| x.id.clone()).collect::<Vec<_>>(),
        [
            listed[0].clone(),
            sid(VIDEO),
            listed[1].clone(),
            listed[2].clone()
        ]
    );
    // One `player` request for each video the search didn't list.
    let mut calls = setup.innertube.calls();
    calls.sort();
    assert_eq!(
        calls,
        [format!("player:{MISSING_VIDEO}"), format!("player:{VIDEO}")]
    );
}

#[test_log::test(switchy_async::test)]
async fn a_lists_next_window_continues_from_its_cached_cursor() {
    let setup = Setup::new().await;
    let api = &setup.api;

    // The channel's uploads: 10 on the first page, 10 on the next.
    let first = api
        .channel_videos(&sid(CHANNEL), Some(0), Some(5))
        .await
        .unwrap();
    assert_eq!(first.items().len(), 5);
    assert_eq!(
        setup.innertube.calls(),
        [format!("browse:{CHANNEL}")],
        "the first window fetches the first page"
    );

    // The next window, asked for on its own (as infinite scroll does): no
    // first page again, one continuation.
    setup.innertube.clear();
    let next = api
        .channel_videos(&sid(CHANNEL), Some(5), Some(10))
        .await
        .unwrap();
    assert_eq!(next.items().len(), 10);
    assert_eq!(setup.innertube.calls(), ["browse:continuation"]);
    let ids = first
        .items()
        .iter()
        .chain(next.items())
        .map(|video| video.id.clone())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), 15, "the windows don't overlap");

    // A window already fetched asks nothing.
    setup.innertube.clear();
    api.channel_videos(&sid(CHANNEL), Some(2), Some(10))
        .await
        .unwrap();
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());

    // Search results and playlists are kept the same way.
    api.search("blender open movie", Some(0), Some(5))
        .await
        .unwrap();
    api.video_playlist_items(&sid(PLAYLIST), Some(0), Some(5))
        .await
        .unwrap();
    setup.innertube.clear();
    api.search("blender open movie", Some(5), Some(5))
        .await
        .unwrap();
    api.video_playlist_items(&sid(PLAYLIST), Some(5), Some(5))
        .await
        .unwrap();
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());
    // Another query is another list.
    api.search("something else", Some(0), Some(5))
        .await
        .unwrap();
    assert_eq!(setup.innertube.calls(), ["search:something else"]);
}

#[test_log::test(switchy_async::test)]
async fn signing_in_forgets_the_cached_lists() {
    let setup = Setup::new().await;
    let api = &setup.api;
    api.video_playlist_items(&sid(PLAYLIST), Some(0), Some(5))
        .await
        .unwrap();
    setup.sign_in().await;

    setup.innertube.clear();
    api.video_playlist_items(&sid(PLAYLIST), Some(5), Some(5))
        .await
        .unwrap();
    assert_eq!(
        setup.innertube.calls(),
        [format!("browse:VL{PLAYLIST}")],
        "the signed-in session's playlist is fetched afresh"
    );
}

#[test_log::test(switchy_async::test)]
async fn failures_are_errors_and_signing_in_is_unauthorized() {
    let setup = Setup::new().await;
    setup
        .innertube
        .failing
        .lock()
        .unwrap()
        .insert("player".into(), 500);
    assert!(matches!(
        setup.api.video(&sid(VIDEO)).await,
        Err(Error::Other(_))
    ));

    setup
        .innertube
        .failing
        .lock()
        .unwrap()
        .insert("browse".into(), 401);
    assert!(matches!(
        setup.api.channel(&sid(CHANNEL)).await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        setup
            .api
            .video_playlist_items(&sid(PLAYLIST), None, None)
            .await,
        Err(Error::Unauthorized)
    ));
}

#[test_log::test(switchy_async::test)]
async fn channels_and_their_videos_and_playlists_page_through_continuations() {
    let setup = Setup::new().await;
    let api = &setup.api;

    let channel = api.channel(&sid(CHANNEL)).await.unwrap().unwrap();
    assert_eq!(channel.title, "Blender");
    assert_eq!(channel.video_count, Some(1_500));
    assert_eq!(channel.id, sid(CHANNEL));
    assert_eq!(channel.api_source, *API_SOURCE);
    assert_eq!(api.channel(&sid("UCnope")).await.unwrap(), None);
    assert_eq!(api.channel(&Id::Number(1)).await.unwrap(), None);

    // The uploads: the first page, then the continuation.
    let first = parse::channel(&innertube("browse_channel_videos"), ChannelTab::Videos)
        .unwrap()
        .page
        .items;
    let first_count = u32::try_from(first.len()).unwrap();
    let videos = api
        .channel_videos(&sid(CHANNEL), None, Some(first_count))
        .await
        .unwrap();
    assert_eq!(videos.items().len(), first.len());
    assert!(videos.has_more());
    assert!(
        !setup
            .innertube
            .calls()
            .contains(&"browse:continuation".to_string()),
        "the first window needs no continuation"
    );
    assert_eq!(videos.items()[0].channel.as_ref().unwrap().name, "Blender");
    let window = api
        .channel_videos(&sid(CHANNEL), Some(first_count - 1), Some(2))
        .await
        .unwrap();
    assert_eq!(window.items().len(), 2);
    assert!(
        setup
            .innertube
            .calls()
            .contains(&"browse:continuation".to_string()),
        "{:?}",
        setup.innertube.calls()
    );
    assert!(
        window
            .items()
            .iter()
            .all(|video| video.api_source == *API_SOURCE)
    );

    let playlists = api
        .channel_playlists(&sid(CHANNEL), Some(0), Some(3))
        .await
        .unwrap();
    assert_eq!(playlists.items().len(), 3);
    assert!(
        playlists
            .items()
            .iter()
            .all(|playlist| playlist.owner.as_ref().unwrap().id == sid(CHANNEL))
    );

    // A non-YouTube id has nothing.
    assert_eq!(
        api.channel_videos(&Id::Number(1), None, None)
            .await
            .unwrap()
            .items()
            .len(),
        0
    );
    assert_eq!(
        api.channel_playlists(&Id::Number(1), None, None)
            .await
            .unwrap()
            .items()
            .len(),
        0
    );
}

fn video_ids(items: &[ChannelItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(ChannelItem::as_video)
        .map(|video| video.id.to_string())
        .collect()
}

#[test_log::test(switchy_async::test)]
async fn a_channels_page_is_its_tabs_sorts_shelves_search_and_about() {
    let setup = Setup::new().await;
    let api = &setup.api;
    let channel = sid(CHANNEL);

    assert!(api.supports_channel_search());
    assert!(api.supports_channel_about());
    assert_eq!(
        api.channel_tabs(&channel).await.unwrap(),
        ChannelTabs {
            tabs: ChannelTab::ALL.to_vec(),
            search: true,
            about: true,
        }
    );
    // The channel, its shelves, and its about's token are the same home
    // page, asked for once
    let looked_up = api.channel(&channel).await.unwrap().unwrap();
    assert_eq!(looked_up.title, "Blender");
    let shelves = api.channel_shelves(&channel).await.unwrap();
    assert_eq!(setup.innertube.calls(), [format!("browse:{CHANNEL}")]);
    assert_eq!(shelves[0].title, None);
    assert_eq!(video_ids(&shelves[0].items), ["pvUy69I_Xuk"]);
    // The featured video comes without thumbnails; they're known by its id
    let featured = shelves[0].items[0].as_video().unwrap();
    assert_eq!(
        featured.thumbnails,
        moosicbox_youtube::provider::video_thumbnails(
            moosicbox_youtube::provider::DEFAULT_THUMBNAIL_URL,
            "pvUy69I_Xuk"
        )
    );
    let channels = shelves
        .iter()
        .find(|shelf| shelf.title.as_deref() == Some("Official Blender Channels"))
        .unwrap();
    assert!(
        channels
            .items
            .iter()
            .all(|item| matches!(item, ChannelItem::Channel(_)))
    );
    // What the shelves list is remembered: a batch lookup needs no request
    let featured = api.lookup_videos(&[sid("pvUy69I_Xuk")]).await.unwrap();
    assert_eq!(featured.len(), 1);
    assert_eq!(setup.innertube.calls().len(), 1);

    let about = api.channel_about(&channel).await.unwrap().unwrap();
    assert_eq!(about.view_count, Some(135_936_605));
    assert_eq!(about.links[0].url, "https://fund.blender.org");
    assert!(about.joined_at.is_some());
    // The banner is the header's
    assert_eq!(about.banner, looked_up.banner);
    assert!(about.banner.is_some());
    // Its banner in every size, without another request
    setup.innertube.clear();
    let banner = api
        .artwork(VideoArtworkKind::ChannelBanner, &channel)
        .await
        .unwrap();
    assert_eq!(banner.len(), 6);
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());

    assert_eq!(
        api.channel_sorts(&channel, ChannelTab::Videos)
            .await
            .unwrap(),
        ChannelSort::ALL
    );
    let popular = api
        .channel_tab_items(
            &channel,
            ChannelTab::Videos,
            Some(ChannelSort::Popular),
            Some(0),
            Some(3),
        )
        .await
        .unwrap();
    assert_eq!(
        video_ids(popular.items()),
        ["aqz-KE-bpKQ", "YE7VzlLtp-4", "eRsGyueVLvQ"]
    );
    assert!(popular.items().iter().all(|item| {
        item.as_video()
            .and_then(|video| video.channel.as_ref())
            .is_some_and(|channel| channel.name == "Blender")
    }));

    let shorts = api
        .channel_tab_items(&channel, ChannelTab::Shorts, None, Some(0), Some(50))
        .await
        .unwrap();
    assert_eq!(shorts.items().len(), 10);
    assert!(
        shorts
            .items()
            .iter()
            .all(|item| item.as_video().is_some_and(|video| video.is_short))
    );

    let playlists = api
        .channel_tab_items(&channel, ChannelTab::Playlists, None, Some(0), Some(2))
        .await
        .unwrap();
    assert!(
        playlists
            .items()
            .iter()
            .all(|item| matches!(item, ChannelItem::VideoPlaylist(_)))
    );

    let found = api
        .channel_search(&channel, "geometry nodes", Some(0), Some(5))
        .await
        .unwrap();
    assert_eq!(video_ids(found.items())[0], "kMDB7c0ZiKA");
    assert!(found.has_more());
}

#[test_log::test(switchy_async::test)]
async fn a_sort_a_tab_doesnt_offer_and_other_ids_have_nothing() {
    let setup = Setup::new().await;
    let api = &setup.api;

    // The Podcasts tab has no sort chips
    assert_eq!(
        api.channel_sorts(&sid(CHANNEL), ChannelTab::Podcasts)
            .await
            .unwrap(),
        vec![]
    );
    assert!(matches!(
        api.channel_tab_items(
            &sid(CHANNEL),
            ChannelTab::Podcasts,
            Some(ChannelSort::Oldest),
            None,
            None,
        )
        .await,
        Err(Error::UnsupportedAction("channel_tab_items sorted"))
    ));

    // No such channel, or no YouTube id
    setup.innertube.clear();
    let number = Id::Number(1);
    assert_eq!(
        api.channel_tabs(&number).await.unwrap(),
        ChannelTabs::default()
    );
    assert_eq!(
        api.channel_tab_items(&number, ChannelTab::Videos, None, None, None)
            .await
            .unwrap()
            .items()
            .len(),
        0
    );
    assert_eq!(
        api.channel_sorts(&number, ChannelTab::Videos)
            .await
            .unwrap(),
        vec![]
    );
    assert_eq!(api.channel_shelves(&number).await.unwrap(), vec![]);
    assert_eq!(
        api.channel_search(&number, "q", None, None)
            .await
            .unwrap()
            .items()
            .len(),
        0
    );
    assert_eq!(api.channel_about(&number).await.unwrap(), None);
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());
    assert_eq!(api.channel_about(&sid("UCnope")).await.unwrap(), None);
    assert_eq!(
        api.channel_tabs(&sid("UCnope")).await.unwrap(),
        ChannelTabs::default()
    );

    // A failed request fails them
    let failing = Setup::new().await;
    failing
        .innertube
        .failing
        .lock()
        .unwrap()
        .insert("browse".into(), 500);
    assert!(matches!(
        failing.api.channel_tabs(&sid(CHANNEL)).await,
        Err(Error::Other(_))
    ));
    assert!(matches!(
        failing
            .api
            .channel_search(&sid(CHANNEL), "q", None, None)
            .await,
        Err(Error::Other(_))
    ));
}

#[test_log::test(switchy_async::test)]
async fn playlists_and_their_videos_page_through_continuations() {
    let setup = Setup::new().await;
    let api = &setup.api;

    let playlist = api.video_playlist(&sid(PLAYLIST)).await.unwrap().unwrap();
    let expected = convert::playlist(
        &parse::playlist(&innertube("browse_playlist"), PLAYLIST)
            .unwrap()
            .playlist,
    );
    assert_eq!(playlist, expected);
    assert_eq!(
        api.video_playlist(&sid("PLmissing")).await.unwrap(),
        None,
        "an error alert is no playlist"
    );

    let first = parse::playlist(&innertube("browse_playlist"), PLAYLIST)
        .unwrap()
        .page
        .items;
    let rest = parse::video_continuation(&innertube("browse_playlist_continuation")).items;
    let all = api
        .video_playlist_items(&sid(PLAYLIST), None, None)
        .await
        .unwrap()
        .with_rest_of_items()
        .await
        .unwrap();
    assert_eq!(
        all.iter().map(|x| x.id.clone()).collect::<Vec<_>>(),
        first
            .iter()
            .chain(&rest)
            .map(|x| sid(&x.id))
            .collect::<Vec<_>>()
    );
    assert!(
        api.video_playlist_items(&sid("PLmissing"), None, None)
            .await
            .is_err()
    );
}

#[test_log::test(switchy_async::test)]
async fn search_lists_videos_channels_and_playlists() {
    let setup = Setup::new().await;
    let expected = parse::search(&innertube("search_all")).unwrap().page.items;

    let results = setup
        .api
        .search("blender open movie", None, Some(5))
        .await
        .unwrap();
    assert_eq!(results.position, 5);
    assert_eq!(results.results.len(), 5);
    for (result, item) in results.results.iter().zip(&expected) {
        match (result, item) {
            (ApiGlobalSearchResult::Video(video), SearchItem::Video(item)) => {
                assert_eq!(video.video_id, sid(&item.id));
            }
            (ApiGlobalSearchResult::Channel(channel), SearchItem::Channel(item)) => {
                assert_eq!(channel.channel_id, sid(&item.id));
            }
            (ApiGlobalSearchResult::VideoPlaylist(playlist), SearchItem::Playlist(item)) => {
                assert_eq!(playlist.playlist_id, sid(&item.id));
            }
            other => panic!("mismatched result {other:?}"),
        }
    }
    let request = &setup.innertube.requests()[0];
    assert_eq!(request.body["query"], "blender open movie");

    // A result's relative publish time is kept, with the date it works out
    // to, and its channel's avatar.
    let ApiGlobalSearchResult::Video(spring) = &results.results[1] else {
        panic!("not a video: {:?}", results.results[1]);
    };
    assert_eq!(spring.published_text.as_deref(), Some("7 years ago"));
    let published = spring.published_at.unwrap();
    let now = moosicbox_date_utils::chrono::DateTime::<moosicbox_date_utils::chrono::Utc>::from(
        switchy_time::now(),
    )
    .naive_utc();
    let years = (now - published).num_days() / 365;
    assert_eq!(years, 7, "{published}");
    assert!(!spring.channel.as_ref().unwrap().thumbnails.is_empty());

    // A window past the first page follows the continuation.
    let count = u32::try_from(expected.len()).unwrap();
    let later = setup
        .api
        .search("blender open movie", Some(count), Some(3))
        .await
        .unwrap();
    assert_eq!(later.position, count + 3);
    assert_eq!(
        setup.innertube.calls().last().map(String::as_str),
        Some("search:continuation")
    );
    assert!(token_of("search_all").len() > 10);
}

#[test_log::test(switchy_async::test)]
async fn streams_are_the_selected_format_as_a_remote_url_with_its_expiry() {
    let setup = Setup::new().await;
    let api = &setup.api;
    let normal = extraction("normal");

    let source = api
        .video_source(sid(VIDEO).into(), audio(AudioQualityTier::Highest))
        .await
        .unwrap()
        .unwrap();
    let MediaStreamSource::RemoteUrl {
        url,
        format,
        media,
        headers,
        expires_at,
    } = source.clone()
    else {
        panic!("not a remote URL: {source:?}");
    };
    // AUTO prefers Opus: itag 251, not the DRC variant.
    assert_eq!(url, format_url("251"));
    assert_eq!(format.container, ContainerFormat::WebM);
    assert_eq!(format.audio.unwrap().codec, AudioCodec::Opus);
    assert_eq!(media.kind, MediaKind::Video);
    assert_eq!(media.id, sid(VIDEO));
    assert_eq!(media.api_source(), *API_SOURCE);
    let expected_headers = normal.format("251").unwrap().headers.clone();
    assert_eq!(
        headers.unwrap_or_default(),
        expected_headers.into_iter().collect::<Vec<_>>()
    );
    assert_eq!(expires_at, normal.format("251").unwrap().expires_at);
    assert!(expires_at.is_some());

    // Every quality shares one extraction.
    let low = api
        .video_source(sid(VIDEO).into(), audio(AudioQualityTier::Low))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remote(low).0, format_url("251"));
    assert_eq!(setup.extractor.calls(), [VIDEO]);

    // Wanting video takes the muxed format.
    let muxed = api
        .video_source(
            sid(VIDEO).into(),
            MediaQualityRequest {
                audio: AudioQualityTier::Highest,
                video: VideoPreference::Best,
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remote(muxed).0, format_url("18"));

    // A library video resolves by the YouTube id among its sources.
    let library_video = Video {
        id: Id::Number(9),
        api_source: ApiSource::library(),
        source: VideoSource::Api(API_SOURCE.clone()),
        sources: ApiSources::default().with_source(API_SOURCE.clone(), sid(VIDEO)),
        ..Video::default()
    };
    let resolved = api
        .video_source(library_video.into(), audio(AudioQualityTier::Highest))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remote(resolved).0, format_url("251"));
    assert_eq!(setup.extractor.calls(), [VIDEO]);
}

#[test_log::test(switchy_async::test)]
async fn a_stream_is_answered_once_its_url_works() {
    let setup = Setup::new().await;
    let started = std::time::Instant::now();
    let source = setup
        .api
        .video_source(
            sid(NOT_YET_AVAILABLE).into(),
            audio(AudioQualityTier::Highest),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        started.elapsed() >= NOT_YET_AVAILABLE_FOR,
        "answered after {:?}, before its URL works",
        started.elapsed()
    );
    assert_eq!(remote(source).0, format_url("251"));
    assert_eq!(setup.extractor.calls(), [NOT_YET_AVAILABLE]);
}

#[test_log::test(switchy_async::test)]
async fn a_refused_stream_is_extracted_again_once_then_reported_outdated() {
    let setup = Setup::new().await;
    let api = &setup.api;
    let quality = audio(AudioQualityTier::Highest);

    // Served from the cache until googlevideo refuses it.
    let first = api
        .video_source(sid(VIDEO).into(), quality)
        .await
        .unwrap()
        .unwrap();
    api.video_source(sid(VIDEO).into(), quality).await.unwrap();
    assert_eq!(setup.extractor.calls(), [VIDEO]);

    // Refused: extracted again (the fake answers the same capture), the
    // same format selected.
    let renewed = api
        .refresh_video_source(sid(VIDEO).into(), &first, quality)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(setup.extractor.calls(), [VIDEO, VIDEO]);
    assert_eq!(renewed.format(), first.format());
    assert_eq!(renewed.media(), first.media());
    assert!(!api.streams().is_outdated());
    // The retry is what the cache serves now.
    api.video_source(sid(VIDEO).into(), quality).await.unwrap();
    assert_eq!(setup.extractor.calls(), [VIDEO, VIDEO]);

    // Refused again after that fresh extraction: possibly outdated, and
    // not retried.
    let error = api
        .refresh_video_source(sid(VIDEO).into(), &renewed, quality)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("403"), "{error}");
    assert_eq!(setup.extractor.calls(), [VIDEO, VIDEO]);
    assert!(api.streams().is_outdated());

    // Through the cached wrapper too, and without a YouTube id there is
    // nothing to refresh.
    let cached = api.clone().cached();
    assert!(
        cached
            .refresh_video_source(Id::Number(4).into(), &first, quality)
            .await
            .unwrap()
            .is_none()
    );
    let next = cached
        .refresh_video_source(sid(VIDEO).into(), &first, quality)
        .await
        .unwrap();
    assert!(next.is_some());
    assert_eq!(setup.extractor.calls(), [VIDEO, VIDEO, VIDEO]);
}

#[test_log::test(switchy_async::test)]
async fn videos_without_a_direct_stream_have_no_source_and_failures_are_errors() {
    let setup = Setup::new().await;
    let api = &setup.api;

    // A live stream only has HLS formats.
    assert!(
        api.video_source(sid(LIVE).into(), audio(AudioQualityTier::Highest))
            .await
            .unwrap()
            .is_none()
    );
    // Not a YouTube video id: nothing to extract.
    assert!(
        api.video_source(Id::Number(4).into(), audio(AudioQualityTier::Highest))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        api.video_source(
            Video {
                api_source: ApiSource::library(),
                ..Video::default()
            }
            .into(),
            audio(AudioQualityTier::Highest)
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(setup.extractor.calls(), [LIVE]);

    // The extractor failing is an error, and isn't cached.
    for _ in 0..2 {
        let error = api
            .video_source(sid(MISSING_VIDEO).into(), audio(AudioQualityTier::Highest))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not found"), "{error}");
    }
    assert_eq!(
        setup.extractor.calls(),
        [LIVE, MISSING_VIDEO, MISSING_VIDEO]
    );
}

#[test_log::test(switchy_async::test)]
async fn the_preferred_format_setting_and_sign_in_steer_extraction() {
    let setup = Setup::new().await;
    let api = &setup.api;

    let settings = api.settings().await.unwrap();
    assert_eq!(
        settings.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
        [PREFERRED_AUDIO_FORMAT_SETTING, SYNC_INTERVAL_SETTING]
    );
    assert!(settings.iter().all(|x| !x.is_set && !x.secret));
    // The format is a choice, the interval any number
    assert_eq!(settings[0].choices, ["AUTO", "OPUS", "AAC"]);
    assert!(settings[1].choices.is_empty());

    let first = api
        .video_source(sid(VIDEO).into(), audio(AudioQualityTier::Highest))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remote(first).0, format_url("251"));

    // Preferring AAC picks itag 140 from the same extraction.
    api.set_settings(BTreeMap::from([(
        PREFERRED_AUDIO_FORMAT_SETTING.to_string(),
        "aac".to_string(),
    )]))
    .await
    .unwrap();
    let settings = api.settings().await.unwrap();
    assert_eq!(settings[0].value.as_deref(), Some("AAC"));
    assert!(settings[0].is_set);
    let aac = api
        .video_source(sid(VIDEO).into(), audio(AudioQualityTier::Highest))
        .await
        .unwrap()
        .unwrap();
    let (url, format) = remote(aac);
    assert_eq!(url, format_url("140"));
    assert_eq!(format.container, ContainerFormat::Mp4);
    assert_eq!(
        setup.auth.config().await.unwrap().preferred_audio_format,
        PreferredAudioFormat::Aac
    );
    assert_eq!(setup.extractor.calls(), [VIDEO]);

    // Signing in changes what extractions send, so cached streams go.
    assert_eq!(setup.extractor.contexts()[0].cookies, None);
    setup.auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    assert_eq!(setup.auth.mode(), AuthMode::Cookies);
    api.video_source(sid(VIDEO).into(), audio(AudioQualityTier::Highest))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(setup.extractor.calls(), [VIDEO, VIDEO]);
    assert!(setup.extractor.contexts()[1].cookies.is_some());

    // Clearing a setting lets lower layers show through.
    api.set_settings(BTreeMap::from([(
        PREFERRED_AUDIO_FORMAT_SETTING.to_string(),
        String::new(),
    )]))
    .await
    .unwrap();
    assert!(!api.settings().await.unwrap()[0].is_set);

    // Bad values, names, and intervals are refused, and nothing is saved.
    for (name, value) in [
        (PREFERRED_AUDIO_FORMAT_SETTING, "flac"),
        (SYNC_INTERVAL_SETTING, "hourly"),
        (SYNC_INTERVAL_SETTING, "60"),
        ("ytdlp", "MANAGED"),
    ] {
        let error = api
            .set_settings(BTreeMap::from([(name.to_string(), value.to_string())]))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Other(_)), "{name}={value}: {error}");
    }
    api.set_settings(BTreeMap::from([(
        SYNC_INTERVAL_SETTING.to_string(),
        "3600".to_string(),
    )]))
    .await
    .unwrap();
    assert_eq!(
        setup.auth.config().await.unwrap().sync_interval,
        Some(Duration::from_hours(1))
    );
    assert_eq!(
        api.settings().await.unwrap()[1].value.as_deref(),
        Some("3600")
    );
    // Saving settings keeps the sign-in.
    assert_eq!(setup.auth.mode(), AuthMode::Cookies);
}

#[test_log::test(switchy_async::test)]
async fn stream_sizes_come_from_the_extraction_or_the_server() {
    let setup = Setup::new().await;
    let api = &setup.api;
    let normal = extraction("normal");

    let source = api
        .video_source(sid(VIDEO).into(), audio(AudioQualityTier::Highest))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        api.video_size(sid(VIDEO).into(), &source, PlaybackQuality::default())
            .await
            .unwrap(),
        normal.format("251").unwrap().filesize
    );
    assert!(setup.sizer.sized.lock().unwrap().is_empty());

    // A URL the extraction doesn't size (or that isn't cached) is asked.
    let MediaStreamSource::RemoteUrl {
        format,
        media,
        expires_at,
        ..
    } = source
    else {
        unreachable!()
    };
    let other = MediaStreamSource::RemoteUrl {
        url: "https://googlevideo.example/other".into(),
        format,
        media: media.clone(),
        headers: Some(vec![("Referer".into(), "https://www.youtube.com".into())]),
        expires_at,
    };
    assert_eq!(
        api.video_size(sid(VIDEO).into(), &other, PlaybackQuality::default())
            .await
            .unwrap(),
        Some(42)
    );
    assert_eq!(
        *setup.sizer.sized.lock().unwrap(),
        [(
            "https://googlevideo.example/other".to_string(),
            vec![("Referer".to_string(), "https://www.youtube.com".to_string())]
        )]
    );

    // A refused request is an error; a local file has no remote size.
    let forbidden = MediaStreamSource::RemoteUrl {
        url: "https://googlevideo.example/forbidden".into(),
        format,
        media: media.clone(),
        headers: None,
        expires_at: None,
    };
    assert!(
        api.video_size(
            sid(MISSING_VIDEO).into(),
            &forbidden,
            PlaybackQuality::default()
        )
        .await
        .is_err()
    );
    let local = MediaStreamSource::LocalFilePath {
        path: "/x.webm".into(),
        format,
        media,
    };
    assert_eq!(
        api.video_size(sid(VIDEO).into(), &local, PlaybackQuality::default())
            .await
            .unwrap(),
        None
    );
}

#[test_log::test(switchy_async::test)]
async fn the_sign_in_is_the_profiles_shared_auth() {
    let setup = Setup::new().await;
    let api = &setup.api;

    // Anonymous: the cookies form, to sign in.
    let auth = api.auth().unwrap();
    assert!(!auth.is_logged_in().await.unwrap());

    // Signing in through the shared sign-in signs the provider's requests.
    setup.auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    setup.innertube.clear();
    api.video(&sid(VIDEO)).await.unwrap();
    let request = &setup.innertube.requests()[0];
    assert!(
        request
            .header("Authorization")
            .is_some_and(|x| x.starts_with("SAPISIDHASH ")),
        "{:?}",
        request.headers
    );
    assert!(api.auth().unwrap().is_logged_in().await.unwrap());

    // The same registry hands the routes the same sign-in.
    let routes = setup.auths.get("profile", &setup.db).await.unwrap();
    assert_eq!(routes.mode(), AuthMode::Cookies);
}

#[test_log::test(switchy_async::test)]
async fn videos_are_added_to_the_library_linked_by_their_youtube_id() {
    let setup = Setup::new().await;
    let api = &setup.api;
    let library_api = LibraryVideoApi::new(setup.db.clone());

    api.add_video(&sid(VIDEO)).await.unwrap();

    // The library has the video, saved, with its channel, both linked to
    // their YouTube ids.
    let sources = setup.api_sources().await;
    assert!(sources.contains(&("videos".into(), "Youtube".into(), VIDEO.into())));
    assert!(sources.contains(&("channels".into(), "Youtube".into(), CHANNEL.into())));
    let saved = library_api
        .videos(None, None, None)
        .await
        .unwrap()
        .page
        .into_items();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].title, "Caminandes 3: Llamigos");
    let library_id = saved[0].id.clone();

    // The provider lists it by its YouTube ids, with the library id kept.
    let listed = api.videos(None, None, None).await.unwrap();
    assert_eq!(listed.total(), Some(1));
    let video = &listed.items()[0];
    assert_eq!(video.id, sid(VIDEO));
    assert_eq!(video.api_source, *API_SOURCE);
    assert_eq!(video.channel.as_ref().unwrap().id, sid(CHANNEL));
    assert_eq!(video.sources.get(&ApiSource::library()), Some(&library_id));
    assert_eq!(video.sources.get(&API_SOURCE), Some(&sid(VIDEO)));

    // The library's own flow (the `/library/favorites` routes) with the
    // provider as the source works the same, once.
    library::add_video(api, &setup.db, &sid(VIDEO))
        .await
        .unwrap();
    assert_eq!(setup.count("videos").await, 1);
    assert_eq!(api.videos(None, None, None).await.unwrap().total(), Some(1));

    // A video YouTube doesn't have isn't added.
    assert!(api.add_video(&sid(MISSING_VIDEO)).await.is_err());

    // Removing it takes it, and its channel, out of the library.
    api.remove_video(&sid(VIDEO)).await.unwrap();
    assert_eq!(api.videos(None, None, None).await.unwrap().total(), Some(0));
    assert_eq!(setup.count("videos").await, 0);
    assert_eq!(setup.count("channels").await, 0);
    assert!(
        api.remove_video(&sid(VIDEO)).await.is_err(),
        "not in the library"
    );

    // Removing through the library's flow works too.
    api.add_video(&sid(VIDEO)).await.unwrap();
    library::remove_video(api, &setup.db, &sid(VIDEO))
        .await
        .unwrap();
    assert_eq!(setup.count("videos").await, 0);
}

#[test_log::test(switchy_async::test)]
async fn channels_and_playlists_are_added_to_the_library_too() {
    let setup = Setup::new().await;
    let api = &setup.api;

    api.add_channel(&sid(CHANNEL)).await.unwrap();
    let channels = api.channels(None, None).await.unwrap();
    assert_eq!(channels.total(), Some(1));
    assert_eq!(channels.items()[0].id, sid(CHANNEL));
    assert_eq!(channels.items()[0].title, "Blender");
    assert_eq!(channels.items()[0].api_source, *API_SOURCE);
    assert!(api.add_channel(&sid("UCnope")).await.is_err());

    // A playlist comes with every video, in order (both pages).
    api.add_video_playlist(&sid(PLAYLIST)).await.unwrap();
    let playlists = api.video_playlists(None, None).await.unwrap();
    assert_eq!(playlists.total(), Some(1));
    let playlist = &playlists.items()[0];
    assert_eq!(playlist.id, sid(PLAYLIST));
    assert_eq!(playlist.api_source, *API_SOURCE);
    let first = parse::playlist(&innertube("browse_playlist"), PLAYLIST)
        .unwrap()
        .page
        .items;
    let rest = parse::video_continuation(&innertube("browse_playlist_continuation")).items;
    let library_playlist_id = playlist.sources.get(&ApiSource::library()).unwrap().clone();
    let items = LibraryVideoApi::new(setup.db.clone())
        .video_playlist_items(&library_playlist_id, None, None)
        .await
        .unwrap()
        .with_rest_of_items_in_batches()
        .await
        .unwrap();
    assert_eq!(
        items
            .iter()
            .map(|x| x.sources.get(&API_SOURCE).cloned().unwrap())
            .collect::<Vec<_>>(),
        first
            .iter()
            .chain(&rest)
            .map(|x| sid(&x.id))
            .collect::<Vec<_>>()
    );
    // Its videos aren't saved ones.
    assert_eq!(api.videos(None, None, None).await.unwrap().total(), Some(0));
    assert!(api.add_video_playlist(&sid("PLmissing")).await.is_err());

    // Paging the library's lists.
    let page = api.video_playlists(Some(1), Some(5)).await.unwrap();
    assert_eq!(page.items().len(), 0);
    assert_eq!(page.total(), Some(1));

    api.remove_video_playlist(&sid(PLAYLIST)).await.unwrap();
    assert_eq!(
        api.video_playlists(None, None).await.unwrap().total(),
        Some(0)
    );
    assert_eq!(setup.count("video_playlist_items").await, 0);
    api.remove_channel(&sid(CHANNEL)).await.unwrap();
    assert_eq!(api.channels(None, None).await.unwrap().total(), Some(0));
    assert!(api.remove_channel(&sid(CHANNEL)).await.is_err());
}

#[test_log::test(switchy_async::test)]
async fn the_cached_wrapper_keeps_lookups_but_never_streams() {
    let setup = Setup::new().await;
    let cached = setup.api.clone().cached();

    for _ in 0..2 {
        assert!(cached.video(&sid(VIDEO)).await.unwrap().is_some());
        assert!(cached.channel(&sid(CHANNEL)).await.unwrap().is_some());
        assert!(
            cached
                .video_playlist(&sid(PLAYLIST))
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(cached.video(&sid(MISSING_VIDEO)).await.unwrap(), None);
    }
    assert_eq!(
        setup.innertube.calls(),
        [
            format!("player:{VIDEO}"),
            format!("browse:{CHANNEL}"),
            format!("browse:VL{PLAYLIST}"),
            format!("player:{MISSING_VIDEO}"),
        ]
    );

    // Streams always go to the provider (its own cache keeps extractions).
    for _ in 0..2 {
        cached
            .video_source(sid(VIDEO).into(), audio(AudioQualityTier::Highest))
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(setup.extractor.calls(), [VIDEO]);
    assert_eq!(cached.source(), &*API_SOURCE);
    assert!(cached.supports_library() && cached.supports_search());
    assert!(cached.auth().is_some());

    // Adding through the wrapper reaches the library.
    cached.add_video(&sid(VIDEO)).await.unwrap();
    assert_eq!(setup.count("videos").await, 1);
}

#[test_log::test(switchy_async::test)]
async fn a_videos_thumbnails_are_known_from_its_id_and_the_rest_are_looked_up() {
    use moosicbox_video_models::{Thumbnail, VideoArtworkKind};
    use moosicbox_youtube::provider::{DEFAULT_THUMBNAIL_URL, video_thumbnails};

    let setup = Setup::new().await;
    let api = &setup.api;

    // A video's 16:9 thumbnails, without asking YouTube.
    let thumbnails = api
        .artwork(VideoArtworkKind::Video, &sid(VIDEO))
        .await
        .unwrap();
    assert_eq!(
        thumbnails,
        [
            Thumbnail::new(format!("https://i.ytimg.com/vi/{VIDEO}/mqdefault.jpg"))
                .with_size(320, 180),
            Thumbnail::new(format!("https://i.ytimg.com/vi/{VIDEO}/hq720.jpg"))
                .with_size(1280, 720),
            Thumbnail::new(format!("https://i.ytimg.com/vi/{VIDEO}/maxresdefault.jpg"))
                .with_size(1280, 720),
        ]
    );
    assert_eq!(thumbnails, video_thumbnails(DEFAULT_THUMBNAIL_URL, VIDEO));
    // Ids that aren't video ids have none.
    for id in [sid("not-an-id"), Id::Number(5)] {
        assert_eq!(
            api.artwork(VideoArtworkKind::Video, &id).await.unwrap(),
            vec![]
        );
    }
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());

    // A channel's avatar and a playlist's thumbnail are looked up once:
    // afterwards the provider remembers them.
    for (kind, id, call) in [
        (
            VideoArtworkKind::Channel,
            CHANNEL,
            format!("browse:{CHANNEL}"),
        ),
        (
            VideoArtworkKind::VideoPlaylist,
            PLAYLIST,
            format!("browse:VL{PLAYLIST}"),
        ),
    ] {
        setup.innertube.clear();
        let thumbnails = api.artwork(kind, &sid(id)).await.unwrap();
        assert!(!thumbnails.is_empty(), "{kind}");
        assert_eq!(setup.innertube.calls(), [call], "{kind}");
        setup.innertube.clear();
        assert_eq!(api.artwork(kind, &sid(id)).await.unwrap(), thumbnails);
        assert_eq!(setup.innertube.calls(), Vec::<String>::new(), "{kind}");
    }
    let channel = api.channel(&sid(CHANNEL)).await.unwrap().unwrap();
    assert_eq!(
        api.artwork(VideoArtworkKind::Channel, &sid(CHANNEL))
            .await
            .unwrap(),
        channel.thumbnails
    );

    // A lookup's failure is the artwork's.
    let setup = Setup::new().await;
    setup
        .innertube
        .failing
        .lock()
        .unwrap()
        .insert("browse".into(), 500);
    assert!(matches!(
        setup
            .api
            .artwork(VideoArtworkKind::Channel, &sid(CHANNEL))
            .await,
        Err(Error::Other(_))
    ));
}

#[test_log::test(switchy_async::test)]
async fn the_artwork_of_search_results_needs_no_lookup() {
    use moosicbox_video_models::VideoArtworkKind;

    let setup = Setup::new().await;
    let results = setup
        .api
        .search("blender open movie", None, None)
        .await
        .unwrap();
    let mut found = 0;
    setup.innertube.clear();
    for result in &results.results {
        let (kind, id, thumbnails) = match result {
            ApiGlobalSearchResult::Channel(channel) => (
                VideoArtworkKind::Channel,
                &channel.channel_id,
                &channel.thumbnails,
            ),
            ApiGlobalSearchResult::VideoPlaylist(playlist) => (
                VideoArtworkKind::VideoPlaylist,
                &playlist.playlist_id,
                &playlist.thumbnails,
            ),
            _ => continue,
        };
        found += 1;
        assert_eq!(&setup.api.artwork(kind, id).await.unwrap(), thumbnails);
    }
    assert!(found > 0, "the search finds channels or playlists");
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());
}

#[test_log::test]
fn video_thumbnails_are_kept_where_the_provider_is_told() {
    use moosicbox_youtube::provider::video_thumbnails;

    let urls = video_thumbnails("http://127.0.0.1:9/img/i.ytimg.com/", "abcdefghijk")
        .into_iter()
        .map(|thumbnail| thumbnail.url)
        .collect::<Vec<_>>();
    assert_eq!(
        urls,
        [
            "http://127.0.0.1:9/img/i.ytimg.com/vi/abcdefghijk/mqdefault.jpg",
            "http://127.0.0.1:9/img/i.ytimg.com/vi/abcdefghijk/hq720.jpg",
            "http://127.0.0.1:9/img/i.ytimg.com/vi/abcdefghijk/maxresdefault.jpg",
        ]
    );
}

#[test_log::test(switchy_async::test)]
async fn the_accounts_avatar_is_its_photo_once_looked_up() {
    use moosicbox_video_models::Thumbnail;
    use moosicbox_youtube_models::innertube::YoutubeAccount;

    let setup = Setup::new().await;
    assert_eq!(setup.api.account_artwork().await.unwrap(), vec![]);

    setup.sign_in().await;
    // Not looked up yet: none, and YouTube isn't asked
    setup.innertube.clear();
    assert_eq!(setup.api.account_artwork().await.unwrap(), vec![]);
    assert_eq!(setup.innertube.calls(), Vec::<String>::new());

    let account = YoutubeAccount {
        name: Some("Me".into()),
        handle: None,
        photo_url: Some("https://yt3.ggpht.com/me=s88".into()),
    };
    let found = setup
        .auth
        .account(async { Ok::<_, String>(Some(account.clone())) })
        .await;
    assert_eq!(found, Some(account));
    assert_eq!(
        setup.api.account_artwork().await.unwrap(),
        [Thumbnail::new("https://yt3.ggpht.com/me=s88")]
    );

    // Signed out, it's someone else's no more
    setup.auth.logout().await.unwrap();
    assert_eq!(setup.api.account_artwork().await.unwrap(), vec![]);
}
