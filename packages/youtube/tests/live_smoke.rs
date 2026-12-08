//! End-to-end smoke tests of the `YouTube` provider against the real
//! `YouTube` (spec/youtube Phase 12): the provider as the server builds it,
//! with the real `InnerTube` and the real yt-dlp, searched, browsed, and
//! played through the server's `/files/media`.
//!
//! * Search finds videos, the Blender channel, and playlists.
//! * A channel's uploads and playlists page through their continuations, and
//!   a playlist lists its videos.
//! * Playing a video resolves it with yt-dlp, and the first 10 s of what
//!   `/files/media` serves decode to sound; a byte range from the middle is
//!   the stream's own, and a time seek 10 s before the end transcodes the
//!   last 10 s.
//! * A video's page has its chapters, related videos and numbers (Phase 20).
//! * A channel's tabs, sorts, search, home shelves and about, as the
//!   channel page asks for them (Phase 21).
//! * Artwork comes through the server's `/files/videos|channels/...`:
//!   fetched from `YouTube`, resized, cached on disk, and a 404 for a video
//!   that doesn't exist (Phase 18).
//!
//! Ignored by default (they need the network, `YouTube`, and a current yt-dlp
//! with a JavaScript runtime on the `PATH`, as the Nix flake's devShells
//! provide): run with
//! `cargo test -p moosicbox_youtube --test live_smoke -- --ignored`.
//! The nightly `YouTube live` workflow runs them too. They fail when
//! `YouTube` asks the machine to prove it isn't a bot (data-center addresses
//! are often asked), see the README's troubleshooting.

mod common;

use std::{
    io::Cursor,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use actix_web::{App, http::StatusCode, test, web};
use common::{CHANNEL, MISSING_VIDEO, NoSleep, PLAYLIST, VIDEO};
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{
    Chain,
    item::{Data, Item},
    models::PortKind,
    node::Pull,
    nodes::CaptureSink,
};
use moosicbox_media_api::MediaApis;
use moosicbox_media_models::{AudioCodec, AudioQualityTier, MediaQualityRequest};
use moosicbox_music_api_models::{MediaStreamSource, search::api::ApiGlobalSearchResult};
use moosicbox_music_models::id::Id;
use moosicbox_video_api::VideoApi;
use moosicbox_video_models::{ChannelItem, ChannelSort, ChannelTab};
use moosicbox_youtube::{
    YoutubeVideoApi,
    auth::{AuthOptions, YoutubeAuths, oauth::OAuthClient},
    extract::{
        StreamCache,
        ytdlp::{ProcessYtDlpRunner, YtDlpExtractor},
    },
};
use moosicbox_youtube_models::config::ExtractionConfig;
use symphonia::core::{formats::probe::Hint, io::ReadOnlySource};

/// Opus always decodes at 48 kHz.
const OPUS_RATE: usize = 48_000;
/// How much of the stream the playback test decodes.
const FIRST: Duration = Duration::from_secs(10);
/// The bytes the playback test asks for first: about a minute of itag 251.
const FIRST_RANGE: usize = 1024 * 1024;

fn sid(id: &str) -> Id {
    Id::String(id.to_string())
}

/// Profile `name`'s provider as the server builds it: the real `InnerTube`
/// and yt-dlp from the `PATH`, registered for the `/files` routes.
async fn provider(name: &str) -> YoutubeVideoApi {
    // The provider's clock is simulated: run it at the wall clock, which the
    // extracted URLs' expiry is read against.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    switchy_time::simulator::set_epoch_offset(u64::try_from(now.as_millis()).unwrap());
    switchy_time::simulator::set_step_multiplier(0);
    switchy_time::simulator::reset_step();

    let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library(&*database).await.unwrap();
    let db: switchy_database::profiles::LibraryDatabase = Arc::new(database).into();
    let auths = YoutubeAuths::new(AuthOptions::new(OAuthClient::http(Duration::from_secs(10))));
    let auth = auths.get(name, &db).await.unwrap();
    let extractor = YtDlpExtractor::with_config(
        Arc::new(ProcessYtDlpRunner::system()),
        &ExtractionConfig {
            timeout: Duration::from_secs(120),
            max_concurrent: 1,
            player_clients: vec![],
        },
    );
    let api = YoutubeVideoApi::builder(auth, Arc::new(StreamCache::new(Arc::new(extractor))))
        // The simulated clock doesn't advance: don't pace (a handful of
        // requests).
        .sleeper(Arc::new(NoSleep::default()))
        .build()
        .await
        .unwrap();
    moosicbox_profiles::PROFILES.add(name.to_string());
    moosicbox_media_api::profiles::PROFILES.upsert(
        name.to_string(),
        MediaApis::from_apis(
            [],
            [Arc::new(Box::new(api.clone().cached()) as Box<dyn VideoApi>)],
        ),
    );
    api
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(actix_web::test)]
async fn live_search_finds_videos_channels_and_playlists() {
    let api = provider("youtube_live_search").await;

    let results = api
        .search("blender open movie", None, Some(30))
        .await
        .unwrap();
    assert_eq!(results.position, 30);
    assert_eq!(results.results.len(), 30);
    let videos = results
        .results
        .iter()
        .filter_map(|result| match result {
            ApiGlobalSearchResult::Video(video) => Some(video),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(videos.len() > 10, "{results:?}");
    assert!(
        videos
            .iter()
            .all(|video| matches!(&video.video_id, Id::String(id) if id.len() == 11)),
        "{videos:?}"
    );
    assert!(
        videos.iter().any(|video| video
            .channel
            .as_ref()
            .is_some_and(|channel| { channel.id == sid(CHANNEL) })),
        "no Blender Studio video: {videos:?}"
    );

    // The next window follows the continuation.
    let later = api
        .search("blender open movie", Some(30), Some(10))
        .await
        .unwrap();
    assert_eq!(later.position, 40);
    assert_eq!(later.results.len(), 10);

    let blender = api.search("blender", None, Some(20)).await.unwrap();
    assert!(
        blender.results.iter().any(|result| matches!(
            result,
            ApiGlobalSearchResult::Channel(channel) if channel.channel_id == sid(CHANNEL)
        )),
        "no Blender channel: {blender:?}"
    );

    let playlists = api
        .search("blender open movies playlist", None, Some(40))
        .await
        .unwrap();
    assert!(
        playlists
            .results
            .iter()
            .any(|result| matches!(result, ApiGlobalSearchResult::VideoPlaylist(_))),
        "no playlist: {playlists:?}"
    );
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(actix_web::test)]
async fn live_channel_browse_pages_uploads_and_playlists() {
    let api = provider("youtube_live_channel").await;

    let channel = api.channel(&sid(CHANNEL)).await.unwrap().unwrap();
    assert_eq!(channel.id, sid(CHANNEL));
    assert_eq!(channel.handle.as_deref(), Some("@BlenderOfficial"));
    assert!(!channel.title.is_empty());
    assert!(!channel.thumbnails.is_empty());

    // Two windows of uploads: the second is past the first continuation page.
    let first = api
        .channel_videos(&sid(CHANNEL), None, Some(40))
        .await
        .unwrap();
    assert_eq!(first.items().len(), 40);
    assert!(first.has_more());
    let second = api
        .channel_videos(&sid(CHANNEL), Some(40), Some(20))
        .await
        .unwrap();
    assert_eq!(second.items().len(), 20);
    for video in first.items().iter().chain(second.items()) {
        assert!(
            video
                .channel
                .as_ref()
                .is_some_and(|owner| owner.id == sid(CHANNEL)),
            "{video:?}"
        );
        assert!(video.duration > 0.0 || video.is_live, "{video:?}");
    }
    assert!(
        first
            .items()
            .iter()
            .all(|video| !second.items().iter().any(|other| other.id == video.id)),
        "the windows overlap"
    );

    let playlists = api
        .channel_playlists(&sid(CHANNEL), None, Some(20))
        .await
        .unwrap();
    assert!(playlists.items().len() > 10, "{:?}", playlists.items());

    let playlist = api.video_playlist(&sid(PLAYLIST)).await.unwrap().unwrap();
    assert_eq!(playlist.id, sid(PLAYLIST));
    assert!(!playlist.title.is_empty());
    let items = api
        .video_playlist_items(&sid(PLAYLIST), None, Some(20))
        .await
        .unwrap();
    assert_eq!(items.items().len(), 20);
}

/// The videos of `items` (a channel tab's window).
fn videos(items: &[ChannelItem]) -> Vec<&moosicbox_video_models::Video> {
    items.iter().filter_map(ChannelItem::as_video).collect()
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(actix_web::test)]
async fn live_channel_tabs_sorts_search_and_about_as_the_channel_page_asks() {
    let api = provider("youtube_live_channel_page").await;
    let channel = sid(CHANNEL);

    let tabs = api.channel_tabs(&channel).await.unwrap();
    for tab in [ChannelTab::Home, ChannelTab::Videos, ChannelTab::Shorts] {
        assert!(tabs.tabs.contains(&tab), "{tab}: {tabs:?}");
    }
    assert!(tabs.search && tabs.about, "{tabs:?}");
    assert!(!api.channel_shelves(&channel).await.unwrap().is_empty());

    assert_eq!(
        api.channel_sorts(&channel, ChannelTab::Videos)
            .await
            .unwrap(),
        ChannelSort::ALL
    );
    // Popular, in two windows (the second past the first page's
    // continuation): the most viewed first, none twice
    let first = api
        .channel_tab_items(
            &channel,
            ChannelTab::Videos,
            Some(ChannelSort::Popular),
            None,
            Some(30),
        )
        .await
        .unwrap();
    let second = api
        .channel_tab_items(
            &channel,
            ChannelTab::Videos,
            Some(ChannelSort::Popular),
            Some(30),
            Some(20),
        )
        .await
        .unwrap();
    assert_eq!(first.items().len(), 30);
    assert_eq!(second.items().len(), 20);
    let popular = videos(first.items())
        .into_iter()
        .chain(videos(second.items()))
        .collect::<Vec<_>>();
    let views = popular
        .iter()
        .map(|video| video.view_count.unwrap_or_else(|| panic!("{video:?}")))
        .collect::<Vec<_>>();
    assert!(views.windows(2).all(|pair| pair[0] >= pair[1]), "{views:?}");
    let ids = popular
        .iter()
        .map(|video| &video.id)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), popular.len(), "the windows overlap");

    // Oldest starts years before Latest
    let first_of = |sort| {
        let api = api.clone();
        let channel = channel.clone();
        async move {
            let items = api
                .channel_tab_items(&channel, ChannelTab::Videos, Some(sort), None, Some(1))
                .await
                .unwrap();
            videos(items.items())[0].clone()
        }
    };
    let (oldest, latest) = (
        first_of(ChannelSort::Oldest).await,
        first_of(ChannelSort::Latest).await,
    );
    assert_ne!(oldest.id, latest.id);
    assert!(
        oldest.published_text != latest.published_text || oldest.published_at < latest.published_at,
        "{oldest:?} {latest:?}"
    );

    let shorts = api
        .channel_tab_items(&channel, ChannelTab::Shorts, None, None, Some(5))
        .await
        .unwrap();
    assert!(!shorts.items().is_empty());
    assert!(
        videos(shorts.items()).iter().all(|video| video.is_short),
        "{:?}",
        shorts.items()
    );

    let found = api
        .channel_search(&channel, "geometry nodes", None, Some(20))
        .await
        .unwrap();
    assert_eq!(found.items().len(), 20);
    assert!(
        videos(found.items())
            .iter()
            .any(|video| video.title.to_lowercase().contains("geometry")),
        "{:?}",
        found.items()
    );

    let about = api.channel_about(&channel).await.unwrap().unwrap();
    assert!(about.joined_at.is_some(), "{about:?}");
    assert!(about.view_count.is_some_and(|views| views > 100_000_000));
    assert!(!about.links.is_empty(), "{about:?}");
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(actix_web::test)]
#[serial_test::serial(moosicbox_config_root)]
async fn live_artwork_comes_through_the_server() {
    let profile = "youtube_live_artwork";
    let api = provider(profile).await;
    // The disk cache goes here, not to the user's own
    let root = tempfile::tempdir().unwrap();
    moosicbox_config::set_root_dir(root.path().to_path_buf());
    let app = test::init_service(
        App::new().service(moosicbox_files::api::bind_services(web::scope("/files"))),
    )
    .await;
    let get = |uri: String| {
        test::TestRequest::get()
            .uri(&uri)
            .insert_header(("moosicbox-profile", profile))
            .to_request()
    };

    // A video's thumbnail, by its id: fetched from YouTube's image host,
    // covering the size asked for, and cached on disk
    let response = test::call_service(
        &app,
        get(format!("/files/videos/{VIDEO}/320x180?source=Youtube")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let header = |response: &actix_web::dev::ServiceResponse, name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("image/webp")
    );
    assert!(
        header(&response, "cache-control").is_some_and(|value| value.contains("public")),
        "{:?}",
        response.headers()
    );
    let bytes = test::read_body(response).await;
    let image = image::load_from_memory(&bytes).unwrap();
    assert!(
        image.width() >= 320 && image.height() >= 180,
        "{}x{}",
        image.width(),
        image.height()
    );
    assert!(image.width() <= 640, "scaled down: {}", image.width());
    let cached = root.path().join("cache/covers/Youtube/videos");
    assert!(
        std::fs::read_dir(&cached).is_ok_and(|mut files| files.next().is_some()),
        "nothing cached in {}",
        cached.display()
    );

    // A channel's avatar, remembered from looking the channel up
    api.channel(&sid(CHANNEL)).await.unwrap().unwrap();
    let response = test::call_service(
        &app,
        get(format!("/files/channels/{CHANNEL}/88x88?source=Youtube")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let avatar = image::load_from_memory(&test::read_body(response).await).unwrap();
    assert!(avatar.width() >= 88 && avatar.height() >= 88);

    // A video that doesn't exist has no thumbnail
    let response = test::call_service(
        &app,
        get(format!(
            "/files/videos/{MISSING_VIDEO}/320x180?source=Youtube"
        )),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// What decoding gave: frames per channel, channels, sample rate, and the
/// loudest sample.
#[derive(Debug)]
struct Decoded {
    frames: usize,
    channels: usize,
    sample_rate: u32,
    peak: f32,
}

/// Decodes `bytes` in `extension`'s container, read forward only, until
/// `at_most` frames (or the end; a stream cut short ends where it is cut).
fn decode(bytes: &[u8], extension: &str, at_most: usize) -> Decoded {
    let mut hint = Hint::new();
    hint.with_extension(extension);
    // Read forward only, as a stream arrives: the bytes may be the first
    // part of a file whose index is at its end.
    let mut chain = Chain::new(SymphoniaDemuxer::new(
        Box::new(ReadOnlySource::new(Cursor::new(bytes.to_vec()))),
        hint,
    ));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    let mut decoded = Decoded {
        frames: 0,
        channels: 0,
        sample_rate: 0,
        peak: 0.0,
    };
    let mut samples = vec![];
    while decoded.frames < at_most {
        let pull = segment.step().unwrap();
        for item in captured.take() {
            if let Item::Data(Data::Pcm(block)) = item {
                decoded.frames += block.frames();
                decoded.channels = block.channels();
                decoded.sample_rate = block.spec().sample_rate;
                samples.resize(block.frames() * block.channels(), 0.0);
                block.write_interleaved(&mut samples);
                decoded.peak = samples
                    .iter()
                    .fold(decoded.peak, |peak, sample| peak.max(sample.abs()));
            }
        }
        if pull == Pull::End {
            break;
        }
    }
    decoded
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(actix_web::test)]
async fn live_a_videos_page_has_its_chapters_related_videos_and_metadata() {
    let api = provider("youtube_live_video_page").await;

    // Blender 4.0 New Features: a video with chapters.
    let page = api.video_page(&sid("LcQkk7NbOoY")).await.unwrap().unwrap();
    let video = &page.video;
    assert!(video.title.contains("Blender 4.0"), "{}", video.title);
    assert!(video.duration > 600.0, "{}", video.duration);
    assert!(video.chapters.len() >= 3, "{:?}", video.chapters);
    assert!(video.chapter_at(video.duration - 1.0).is_some());
    assert!(video.like_count.is_some());
    assert!(video.published_at.is_some());
    assert!(video.category.is_some());
    assert!(
        video
            .channel
            .as_ref()
            .is_some_and(|channel| channel.id == sid(CHANNEL) && !channel.thumbnails.is_empty()),
        "{:?}",
        video.channel
    );
    assert!(page.channel_subscriber_count.is_some());
    assert!(!page.related.is_empty());

    // The related videos are known now: a batch lookup answers them as
    // listed, in order.
    let ids = page
        .related
        .iter()
        .map(|video| video.id.clone())
        .collect::<Vec<_>>();
    let looked_up = api.lookup_videos(&ids).await.unwrap();
    assert_eq!(
        looked_up
            .iter()
            .map(|video| video.id.clone())
            .collect::<Vec<_>>(),
        ids
    );
}

#[ignore = "live: needs the network, YouTube, and yt-dlp"]
#[test_log::test(actix_web::test)]
async fn live_play_decodes_the_first_ten_seconds_and_seeks() {
    let profile = "youtube_live_play";
    let api = provider(profile).await;
    let app = test::init_service(
        App::new().service(moosicbox_files::api::bind_services(web::scope("/files"))),
    )
    .await;
    let uri = |rest: &str| {
        format!("/files/media?type=VIDEO&id={VIDEO}&source=Youtube&quality=HIGHEST{rest}")
    };
    let get = |uri: String, range: Option<String>| {
        let mut request = test::TestRequest::get()
            .uri(&uri)
            .insert_header(("moosicbox-profile", profile));
        if let Some(range) = range {
            request = request.insert_header(("range", range));
        }
        request.to_request()
    };

    // The provider resolves the video with yt-dlp: Opus, by default.
    let video = api.video(&sid(VIDEO)).await.unwrap().unwrap();
    assert!(video.duration > 60.0, "{video:?}");
    let source = api
        .video_source(
            sid(VIDEO).into(),
            MediaQualityRequest::audio_only(AudioQualityTier::Highest),
        )
        .await
        .unwrap()
        .unwrap();
    let MediaStreamSource::RemoteUrl {
        url,
        format,
        expires_at,
        ..
    } = &source
    else {
        panic!("not a remote URL: {source:?}");
    };
    assert!(url.contains("googlevideo.com"), "{url}");
    assert_eq!(format.audio_codec(), Some(AudioCodec::Opus));
    assert!(expires_at.is_some());

    // Played: the first 10 s of the stream decode to sound.
    let response = test::call_service(
        &app,
        get(uri(""), Some(format!("bytes=0-{}", FIRST_RANGE - 1))),
    )
    .await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let header = |response: &actix_web::dev::ServiceResponse, name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("audio/webm")
    );
    assert_eq!(
        header(&response, "x-moosicbox-source-origin").as_deref(),
        Some("Youtube")
    );
    let total = header(&response, "content-range")
        .and_then(|range| range.rsplit_once('/').map(|(_, total)| total.to_string()))
        .and_then(|total| total.parse::<usize>().ok())
        .expect("no stream length");
    assert!(total > FIRST_RANGE, "{total}");
    let first = test::read_body(response).await;
    assert_eq!(first.len(), FIRST_RANGE);
    let wanted = OPUS_RATE * usize::try_from(FIRST.as_secs()).unwrap();
    let decoded = decode(&first, "webm", wanted);
    assert!(decoded.frames >= wanted, "{decoded:?}");
    assert_eq!(decoded.sample_rate, 48_000);
    assert!(decoded.channels >= 1, "{decoded:?}");
    assert!(
        decoded.peak > 0.01,
        "the first 10 s are silent: {decoded:?}"
    );

    // Seeking by bytes: a range from the middle is the stream's own.
    let start = total / 2;
    let response = test::call_service(
        &app,
        get(uri(""), Some(format!("bytes={start}-{}", start + 65_535))),
    )
    .await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header(&response, "content-range"),
        Some(format!("bytes {start}-{}/{total}", start + 65_535))
    );
    assert_eq!(test::read_body(response).await.len(), 65_536);

    // Seeking by time: 10 s before the end, transcoded, is the last 10 s.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seek = video.duration.floor() as usize - 10;
    let response =
        test::call_service(&app, get(uri(&format!("&format=FLAC&seek={seek}")), None)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("audio/flac")
    );
    assert_eq!(
        header(&response, "x-moosicbox-transcode-tier").as_deref(),
        Some("time-seek")
    );
    let tail = test::read_body(response).await;
    let decoded = decode(&tail, "flac", usize::MAX);
    // The duration YouTube states is whole seconds.
    assert!(
        (9 * OPUS_RATE..=11 * OPUS_RATE).contains(&decoded.frames),
        "{decoded:?}"
    );
}
