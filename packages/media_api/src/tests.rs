use std::collections::{BTreeMap, BTreeSet};

use moosicbox_api_auth::ApiAuth;
use moosicbox_media_models::MediaItem;
use moosicbox_music_api::models::{
    MediaKind, MediaOrigin, MediaQualityRequest, MediaRef, MediaStreamSource, SourceSetting,
    search::api::{ApiGlobalArtistSearchResult, ApiGlobalSearchResult},
};
use moosicbox_music_models::{
    ApiSource, ApiSources, PlaybackQuality, Track, TrackApiSource, id::Id,
};
use moosicbox_video_models::{Video, VideoSource, api::ApiVideo};
use pretty_assertions::assert_eq;

#[cfg(feature = "api")]
use actix_web::{FromRequest as _, test::TestRequest};

use crate::{
    Error, MediaApis,
    profiles::MediaApisProfiles,
    test_utils::{FAKE_STREAM_SIZE, FakeMusicApi, FakeVideoApi},
};

fn music_source() -> ApiSource {
    ApiSource::register("MediaApiMusic", "Media API Music")
}

fn video_source() -> ApiSource {
    ApiSource::register("MediaApiVideo", "Media API Video")
}

fn both_source() -> ApiSource {
    ApiSource::register("MediaApiBoth", "Media API Both")
}

fn video(id: &str, source: &ApiSource) -> Video {
    Video {
        id: Id::String(id.to_string()),
        title: format!("Video {id}"),
        source: VideoSource::Api(source.clone()),
        api_source: source.clone(),
        ..Video::default()
    }
}

fn track(id: u64, source: &ApiSource) -> Track {
    Track {
        id: Id::Number(id),
        title: format!("Track {id}"),
        track_source: if source.is_library() {
            TrackApiSource::Local
        } else {
            TrackApiSource::Api(source.clone())
        },
        api_source: source.clone(),
        ..Track::default()
    }
}

/// A library video added from `source`, where it is `source_id`.
fn library_video(id: u64, source: &ApiSource, source_id: &str) -> Video {
    Video {
        id: Id::Number(id),
        title: format!("Library video {id}"),
        source: VideoSource::Api(source.clone()),
        api_source: ApiSource::library(),
        sources: ApiSources::default().with_source(source.clone(), Id::String(source_id.into())),
        ..Video::default()
    }
}

/// A library track added from `source`, where it is `source_id`.
fn library_track(id: u64, source: &ApiSource, source_id: u64) -> Track {
    Track {
        track_source: TrackApiSource::Api(source.clone()),
        sources: ApiSources::default().with_source(source.clone(), Id::Number(source_id)),
        ..track(id, &ApiSource::library())
    }
}

fn setting(name: &str) -> SourceSetting {
    SourceSetting {
        name: name.to_string(),
        label: name.to_string(),
        description: None,
        value: None,
        secret: false,
        is_set: false,
        choices: vec![],
    }
}

fn artist_result(title: &str, source: &ApiSource) -> ApiGlobalSearchResult {
    ApiGlobalSearchResult::Artist(ApiGlobalArtistSearchResult {
        artist_id: Id::Number(1),
        title: title.to_string(),
        contains_cover: false,
        blur: false,
        api_source: source.clone(),
    })
}

fn video_result(id: &str, source: &ApiSource) -> ApiGlobalSearchResult {
    ApiGlobalSearchResult::Video(ApiVideo::from(video(id, source)))
}

fn url(source: Option<MediaStreamSource>) -> String {
    match source {
        Some(MediaStreamSource::RemoteUrl { url, .. }) => url,
        other => panic!("expected a remote URL, got {other:?}"),
    }
}

fn result_titles(results: &[ApiGlobalSearchResult]) -> Vec<String> {
    results.iter().map(ApiGlobalSearchResult::to_key).collect()
}

fn apis() -> MediaApis {
    MediaApis::from_apis(
        [
            FakeMusicApi::new(music_source())
                .with_tracks(vec![track(7, &music_source()), track(1, &music_source())])
                .boxed(),
            FakeMusicApi::new(ApiSource::library())
                .with_tracks(vec![
                    track(3, &ApiSource::library()),
                    library_track(4, &music_source(), 7),
                    library_track(5, &music_source(), 99),
                ])
                .boxed(),
        ],
        [
            FakeVideoApi::new(video_source())
                .with_videos(vec![video("v1", &video_source())])
                .boxed(),
            FakeVideoApi::new(ApiSource::library())
                .with_videos(vec![
                    library_video(8, &video_source(), "v1"),
                    library_video(9, &video_source(), "gone"),
                    Video {
                        sources: ApiSources::default(),
                        ..library_video(10, &video_source(), "v1")
                    },
                ])
                .boxed(),
        ],
    )
}

#[test_log::test(switchy_async::test)]
async fn a_track_resolves_through_its_sources_music_api() {
    let media = MediaRef::track(Id::Number(7), music_source());

    let source = apis()
        .resolve_source(&media, MediaQualityRequest::default())
        .await
        .unwrap();

    assert_eq!(url(source), "music://MediaApiMusic/7");
}

#[test_log::test(switchy_async::test)]
async fn a_local_track_resolves_through_the_library() {
    let media = MediaRef::track(Id::Number(3), MediaOrigin::Local);

    let source = apis()
        .resolve_source(&media, MediaQualityRequest::default())
        .await
        .unwrap();

    assert_eq!(url(source), format!("music://{}/3", ApiSource::library()));
}

#[test_log::test(switchy_async::test)]
async fn a_video_resolves_through_its_sources_video_api() {
    let media = MediaRef::video(Id::String("v1".into()), video_source());

    let source = apis()
        .resolve_source(&media, MediaQualityRequest::default())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(source.media(), &media);
    assert_eq!(url(Some(source)), "video://MediaApiVideo/v1");
}

#[test_log::test(switchy_async::test)]
async fn a_video_the_source_cannot_play_has_no_source() {
    let media = MediaRef::video(Id::String("gone".into()), video_source());

    assert!(
        apis()
            .resolve_source(&media, MediaQualityRequest::default())
            .await
            .unwrap()
            .is_none()
    );
}

#[test_log::test(switchy_async::test)]
async fn media_without_an_api_for_its_kind_fails_to_resolve() {
    let apis = apis();

    // The music source has no video API, and the video source no music API
    for (media, kind, source) in [
        (
            MediaRef::video(Id::String("v1".into()), music_source()),
            MediaKind::Video,
            music_source(),
        ),
        (
            MediaRef::track(Id::Number(1), video_source()),
            MediaKind::Track,
            video_source(),
        ),
    ] {
        let error = apis
            .resolve_source(&media, MediaQualityRequest::default())
            .await
            .unwrap_err();
        assert!(
            matches!(&error, Error::ApiNotFound { kind: k, api_source: s } if *k == kind && *s == source),
            "{error:?}"
        );
        assert!(
            apis.media_size(
                &MediaStreamSource::RemoteUrl {
                    url: String::new(),
                    format: moosicbox_music_api::models::StreamFormat::unknown_audio(),
                    media: media.clone(),
                    headers: None,
                    expires_at: None,
                },
                PlaybackQuality::default(),
            )
            .await
            .is_err()
        );
    }
}

#[test_log::test(switchy_async::test)]
async fn media_size_dispatches_on_kind() {
    let apis = apis();

    for media in [
        MediaRef::track(Id::Number(7), music_source()),
        MediaRef::video(Id::String("v1".into()), video_source()),
    ] {
        let stream = apis
            .resolve_source(&media, MediaQualityRequest::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            apis.media_size(&stream, PlaybackQuality::default())
                .await
                .unwrap(),
            Some(FAKE_STREAM_SIZE)
        );
    }
}

#[test_log::test(switchy_async::test)]
async fn items_are_fetched_from_their_sources_api_for_their_kind() {
    let apis = apis();

    let item = apis
        .item(&MediaRef::track(Id::Number(7), music_source()))
        .await
        .unwrap();
    assert_eq!(item, Some(MediaItem::Track(track(7, &music_source()))));
    let item = apis
        .item(&MediaRef::video(Id::String("v1".into()), video_source()))
        .await
        .unwrap();
    assert_eq!(item, Some(MediaItem::Video(video("v1", &video_source()))));
    assert_eq!(
        apis.item(&MediaRef::track(Id::Number(70), music_source()))
            .await
            .unwrap(),
        None
    );
    assert!(matches!(
        apis.item(&MediaRef::video(Id::String("v1".into()), music_source()))
            .await,
        Err(Error::ApiNotFound {
            kind: MediaKind::Video,
            ..
        })
    ));
}

#[test_log::test(switchy_async::test)]
async fn a_library_video_resolves_through_the_source_it_was_added_from() {
    let apis = apis();
    let media = MediaRef::video(Id::Number(8), MediaOrigin::Local);

    let stream = apis
        .resolve_source(&media, MediaQualityRequest::default())
        .await
        .unwrap()
        .unwrap();

    // The source's own stream, for its own item
    assert_eq!(
        stream.media(),
        &MediaRef::video(Id::String("v1".into()), video_source())
    );
    assert_eq!(url(Some(stream.clone())), "video://MediaApiVideo/v1");
    // And sized by that source
    assert_eq!(
        apis.media_size(&stream, PlaybackQuality::default())
            .await
            .unwrap(),
        Some(FAKE_STREAM_SIZE)
    );
}

#[test_log::test(switchy_async::test)]
async fn a_library_track_resolves_through_the_source_it_was_added_from() {
    let apis = apis();

    let stream = apis
        .resolve_source(
            &MediaRef::track(Id::Number(4), MediaOrigin::Local),
            MediaQualityRequest::default(),
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        stream.media(),
        &MediaRef::track(Id::Number(7), music_source())
    );
    assert_eq!(url(Some(stream)), "music://MediaApiMusic/7");
}

#[test_log::test(switchy_async::test)]
async fn a_library_item_its_source_no_longer_has_has_no_stream() {
    let apis = apis();

    for media in [
        // Gone from the source
        MediaRef::video(Id::Number(9), MediaOrigin::Local),
        MediaRef::track(Id::Number(5), MediaOrigin::Local),
        // Without an id in its source
        MediaRef::video(Id::Number(10), MediaOrigin::Local),
        // Not in the library
        MediaRef::video(Id::Number(11), MediaOrigin::Local),
    ] {
        assert!(
            apis.resolve_source(&media, MediaQualityRequest::default())
                .await
                .unwrap()
                .is_none(),
            "{media}"
        );
    }
}

#[test_log::test(switchy_async::test)]
async fn a_library_item_from_a_source_that_is_not_registered_fails_to_resolve() {
    let apis = MediaApis::from_apis(
        [],
        [FakeVideoApi::new(ApiSource::library())
            .with_videos(vec![library_video(8, &video_source(), "v1")])
            .boxed()],
    );

    let error = apis
        .resolve_source(
            &MediaRef::video(Id::Number(8), MediaOrigin::Local),
            MediaQualityRequest::default(),
        )
        .await
        .unwrap_err();

    assert!(
        matches!(&error, Error::ApiNotFound { kind: MediaKind::Video, api_source } if *api_source == video_source()),
        "{error:?}"
    );
}

#[test_log::test(switchy_async::test)]
async fn a_fake_resolves_the_streams_it_is_given_in_turn() {
    let stream = |url: &str| MediaStreamSource::RemoteUrl {
        url: url.to_string(),
        format: moosicbox_music_api::models::StreamFormat::unknown_audio(),
        media: MediaRef::video(Id::String("v1".into()), video_source()),
        headers: None,
        expires_at: None,
    };
    let api = FakeVideoApi::new(video_source())
        .with_videos(vec![video("v1", &video_source())])
        .with_streams("v1", vec![stream("https://a"), stream("https://b")]);
    let streams = api.streams.clone();
    let apis = MediaApis::from_apis([], [api.boxed()]);
    let media = MediaRef::video(Id::String("v1".into()), video_source());

    let mut urls = vec![];
    for _ in 0..3 {
        let stream = apis
            .resolve_source(&media, MediaQualityRequest::default())
            .await
            .unwrap();
        urls.push(url(stream));
    }

    // The last one repeats
    assert_eq!(urls, vec!["https://a", "https://b", "https://b"]);
    assert_eq!(streams.resolutions(&Id::String("v1".into())), 3);
    // Given streams are sized as they are: a remote one's size is unknown
    let stream = apis
        .resolve_source(&media, MediaQualityRequest::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        apis.media_size(&stream, PlaybackQuality::default())
            .await
            .unwrap(),
        None
    );
}

#[test_log::test(switchy_async::test)]
async fn a_refused_stream_is_reported_to_the_api_that_resolved_it() {
    let stream = |url: &str| MediaStreamSource::RemoteUrl {
        url: url.to_string(),
        format: moosicbox_music_api::models::StreamFormat::unknown_audio(),
        media: MediaRef::video(Id::String("v1".into()), video_source()),
        headers: None,
        expires_at: None,
    };
    let api = FakeVideoApi::new(video_source())
        .with_videos(vec![video("v1", &video_source())])
        .with_streams("v1", vec![stream("https://a"), stream("https://b")]);
    let streams = api.streams.clone();
    let apis = MediaApis::from_apis(
        [FakeMusicApi::new(music_source())
            .with_tracks(vec![track(1, &music_source())])
            .boxed()],
        [api.boxed()],
    );
    let media = MediaRef::video(Id::String("v1".into()), video_source());
    let first = apis
        .resolve_source(&media, MediaQualityRequest::default())
        .await
        .unwrap()
        .unwrap();

    // The video's API hears which stream was refused, and resolves it again
    let renewed = apis
        .refresh_refused_source(&first, MediaQualityRequest::default())
        .await
        .unwrap();
    assert_eq!(url(renewed), "https://b");
    assert_eq!(streams.refused_urls(), vec!["https://a"]);

    // A track is resolved again by its music API
    let track_stream = apis
        .resolve_source(
            &MediaRef::track(1, music_source()),
            MediaQualityRequest::default(),
        )
        .await
        .unwrap()
        .unwrap();
    let renewed = apis
        .refresh_refused_source(&track_stream, MediaQualityRequest::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renewed.media(), &MediaRef::track(1, music_source()));

    // A source without an API for the stream's kind can't
    let orphan = MediaStreamSource::RemoteUrl {
        url: "https://c".to_string(),
        format: moosicbox_music_api::models::StreamFormat::unknown_audio(),
        media: MediaRef::video(Id::String("v1".into()), music_source()),
        headers: None,
        expires_at: None,
    };
    assert!(matches!(
        apis.refresh_refused_source(&orphan, MediaQualityRequest::default())
            .await,
        Err(Error::ApiNotFound {
            kind: MediaKind::Video,
            ..
        })
    ));
}

#[test_log::test]
fn the_registry_lists_every_source_and_its_kinds() {
    let apis = MediaApis::from_apis(
        [
            FakeMusicApi::new(music_source()).boxed(),
            FakeMusicApi::new(both_source()).boxed(),
        ],
        [
            FakeVideoApi::new(video_source()).boxed(),
            FakeVideoApi::new(both_source()).boxed(),
        ],
    );

    assert_eq!(
        apis.sources(),
        BTreeSet::from([music_source(), video_source(), both_source()])
    );
    assert_eq!(
        apis.source(&music_source()).unwrap().kinds(),
        BTreeSet::from([MediaKind::Track])
    );
    assert_eq!(
        apis.source(&video_source()).unwrap().kinds(),
        BTreeSet::from([MediaKind::Video])
    );
    assert_eq!(
        apis.source(&both_source()).unwrap().kinds(),
        BTreeSet::from([MediaKind::Track, MediaKind::Video])
    );
    assert!(apis.source(&ApiSource::library()).is_none());
    assert_eq!(apis.media_sources().len(), 3);
    assert_eq!(apis.music_apis().iter().count(), 2);
    assert_eq!(apis.video_apis().count(), 2);
    assert!(apis.music(&video_source()).is_none());
    assert!(apis.video(&music_source()).is_none());
}

#[test_log::test]
fn adding_an_api_for_a_source_replaces_the_one_it_had() {
    let mut apis = MediaApis::new();
    apis.add_video(FakeVideoApi::new(video_source()).boxed());
    apis.add_video(
        FakeVideoApi::new(video_source())
            .with_search(vec![])
            .boxed(),
    );

    assert_eq!(apis.video_apis().count(), 1);
    assert!(apis.video(&video_source()).unwrap().supports_search());
}

#[test_log::test]
fn music_apis_become_a_registry_without_video() {
    let mut music = moosicbox_music_api::MusicApis::new();
    music.add_source(FakeMusicApi::new(music_source()).boxed());

    let apis = MediaApis::from(music);

    assert_eq!(apis.sources(), BTreeSet::from([music_source()]));
    assert_eq!(apis.video_apis().count(), 0);
}

#[test_log::test]
fn a_source_offering_both_kinds_signs_in_once_preferring_its_music_auth() {
    let music_auth = ApiAuth::builder()
        .without_auth()
        .with_logged_in(true)
        .build();
    let video_auth = ApiAuth::builder().without_auth().build();
    let apis = MediaApis::from_apis(
        [FakeMusicApi::new(both_source())
            .with_auth(music_auth)
            .boxed()],
        [
            FakeVideoApi::new(both_source())
                .with_auth(video_auth.clone())
                .boxed(),
            FakeVideoApi::new(video_source())
                .with_auth(video_auth)
                .boxed(),
        ],
    );

    let both = apis.source(&both_source()).unwrap();
    assert_eq!(
        both.auth().unwrap().state(),
        moosicbox_api_auth::AuthState::Authenticated
    );
    let video_only = apis.source(&video_source()).unwrap();
    assert_eq!(
        video_only.auth().unwrap().state(),
        moosicbox_api_auth::AuthState::NotConfigured
    );

    // Without music auth, the video API's
    let apis = MediaApis::from_apis(
        [FakeMusicApi::new(both_source()).boxed()],
        [FakeVideoApi::new(both_source())
            .with_auth(ApiAuth::builder().without_auth().build())
            .boxed()],
    );
    assert!(apis.source(&both_source()).unwrap().auth().is_some());
    assert!(
        MediaApis::from_apis([FakeMusicApi::new(music_source()).boxed()], [])
            .source(&music_source())
            .unwrap()
            .auth()
            .is_none()
    );
}

#[test_log::test(switchy_async::test)]
async fn a_source_offering_both_kinds_merges_its_settings() {
    let music = FakeMusicApi::new(both_source()).with_settings(vec![setting("region")]);
    let video = FakeVideoApi::new(both_source())
        .with_settings(vec![setting("region"), setting("cookies_browser")]);
    let music_saved = music.saved_settings.clone();
    let video_saved = video.saved_settings.clone();
    let apis = MediaApis::from_apis([music.boxed()], [video.boxed()]);
    let both = apis.source(&both_source()).unwrap();

    assert_eq!(
        both.settings()
            .await
            .unwrap()
            .into_iter()
            .map(|x| x.name)
            .collect::<Vec<_>>(),
        vec!["region", "cookies_browser"]
    );

    both.set_settings(BTreeMap::from([
        ("region".to_string(), "US".to_string()),
        ("cookies_browser".to_string(), "firefox".to_string()),
    ]))
    .await
    .unwrap();

    assert_eq!(
        *music_saved.lock().unwrap(),
        vec![BTreeMap::from([("region".to_string(), "US".to_string())])]
    );
    assert_eq!(
        *video_saved.lock().unwrap(),
        vec![BTreeMap::from([(
            "cookies_browser".to_string(),
            "firefox".to_string()
        )])]
    );
}

#[test_log::test(switchy_async::test)]
async fn a_single_kind_source_saves_settings_through_its_api() {
    let video = FakeVideoApi::new(video_source()).with_settings(vec![setting("pacing")]);
    let saved = video.saved_settings.clone();
    let apis = MediaApis::from_apis([FakeMusicApi::new(music_source()).boxed()], [video.boxed()]);

    let values = BTreeMap::from([("pacing".to_string(), "2".to_string())]);
    apis.source(&video_source())
        .unwrap()
        .set_settings(values.clone())
        .await
        .unwrap();
    assert_eq!(*saved.lock().unwrap(), vec![values.clone()]);

    // The music source has no settings to save
    assert!(
        apis.source(&music_source())
            .unwrap()
            .set_settings(values)
            .await
            .is_err()
    );
}

#[test_log::test(switchy_async::test)]
async fn search_fans_out_to_every_searching_source_music_and_video() {
    let apis = MediaApis::from_apis(
        [
            FakeMusicApi::new(music_source())
                .with_search(vec![artist_result("Artist", &music_source())])
                .boxed(),
            FakeMusicApi::new(both_source())
                .with_search(vec![artist_result("Both Artist", &both_source())])
                .boxed(),
            // Doesn't search
            FakeMusicApi::new(ApiSource::library()).boxed(),
        ],
        [
            FakeVideoApi::new(video_source())
                .with_search(vec![video_result("v1", &video_source())])
                .boxed(),
            FakeVideoApi::new(both_source())
                .with_search(vec![video_result("v2", &both_source())])
                .boxed(),
        ],
    );

    let results = apis.search("query", None, None, None).await.unwrap();

    assert_eq!(
        results.keys().cloned().collect::<BTreeSet<_>>(),
        BTreeSet::from([music_source(), video_source(), both_source()])
    );
    assert_eq!(
        result_titles(&results[&music_source()].results),
        vec!["artist|Artist"]
    );
    assert_eq!(
        result_titles(&results[&video_source()].results),
        vec!["video|Video v1|"]
    );
    // Music results first, then video results
    assert_eq!(
        result_titles(&results[&both_source()].results),
        vec!["artist|Both Artist", "video|Video v2|"]
    );
}

#[test_log::test(switchy_async::test)]
async fn search_can_be_limited_to_some_sources() {
    let apis = MediaApis::from_apis(
        [FakeMusicApi::new(music_source())
            .with_search(vec![artist_result("Artist", &music_source())])
            .boxed()],
        [FakeVideoApi::new(video_source())
            .with_search(vec![video_result("v1", &video_source())])
            .boxed()],
    );

    let results = apis
        .search("query", Some(&[video_source()]), Some(0), Some(10))
        .await
        .unwrap();

    assert_eq!(
        results.keys().cloned().collect::<Vec<_>>(),
        vec![video_source()]
    );
}

#[test_log::test(switchy_async::test)]
async fn a_failing_search_fails_the_fan_out() {
    for apis in [
        MediaApis::from_apis(
            [FakeMusicApi::new(music_source())
                .with_failing_search()
                .boxed()],
            [FakeVideoApi::new(video_source())
                .with_search(vec![])
                .boxed()],
        ),
        MediaApis::from_apis(
            [FakeMusicApi::new(music_source())
                .with_search(vec![])
                .boxed()],
            [FakeVideoApi::new(video_source())
                .with_failing_search()
                .boxed()],
        ),
    ] {
        assert!(apis.search("query", None, None, None).await.is_err());
    }
}

#[test_log::test(switchy_async::test)]
async fn searching_a_source_that_does_not_search_is_unsupported() {
    let apis = apis();

    let error = apis
        .source(&music_source())
        .unwrap()
        .search("query", None, None)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        Error::MusicApi(moosicbox_music_api::Error::UnsupportedAction("search"))
    ));
    assert!(
        apis.search("query", None, None, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[test_log::test]
fn errors_say_what_is_missing() {
    assert_eq!(
        Error::ApiNotFound {
            kind: MediaKind::Video,
            api_source: music_source(),
        }
        .to_string(),
        "No VIDEO API for source Media API Music"
    );
    assert_eq!(
        Error::SourceNotFound(video_source()).to_string(),
        "Source not found: Media API Video"
    );
}

#[test_log::test]
fn profiles_keep_each_profiles_media_apis() {
    let profiles = MediaApisProfiles::default();

    profiles.add("media_api_profile_a".to_string(), apis());
    let fetched = profiles.add_fetch(
        "media_api_profile_b",
        MediaApis::from_apis([], [FakeVideoApi::new(video_source()).boxed()]),
    );
    assert_eq!(fetched.sources(), BTreeSet::from([video_source()]));

    assert_eq!(
        profiles.get("media_api_profile_a").unwrap().sources().len(),
        3
    );
    assert!(profiles.get("missing").is_none());
    assert_eq!(
        profiles.names(),
        vec!["media_api_profile_a", "media_api_profile_b"]
    );

    profiles.upsert("media_api_profile_a".to_string(), MediaApis::new());
    assert!(
        profiles
            .get("media_api_profile_a")
            .unwrap()
            .sources()
            .is_empty()
    );

    profiles.remove("media_api_profile_a");
    assert!(profiles.get("media_api_profile_a").is_none());
    assert_eq!(profiles.names(), vec!["media_api_profile_b"]);
}

#[cfg(feature = "api")]
#[test_log::test(actix_web::test)]
async fn requests_extract_their_profiles_media_apis() {
    crate::profiles::PROFILES.add("media_api_extract".to_string(), apis());

    let request = TestRequest::default()
        .insert_header(("moosicbox-profile", "media_api_extract"))
        .to_http_request();
    let apis = MediaApis::extract(&request).await.unwrap();
    assert_eq!(apis.sources().len(), 3);

    let unknown = TestRequest::default()
        .insert_header(("moosicbox-profile", "media_api_missing"))
        .to_http_request();
    assert!(MediaApis::extract(&unknown).await.is_err());

    // A profile without media APIs
    moosicbox_profiles::PROFILES.add("media_api_bare".to_string());
    let bare = TestRequest::default()
        .insert_header(("moosicbox-profile", "media_api_bare"))
        .to_http_request();
    assert!(MediaApis::extract(&bare).await.is_err());

    crate::profiles::PROFILES.remove("media_api_extract");
}

fn local_path(source: Option<MediaStreamSource>) -> Option<String> {
    match source? {
        MediaStreamSource::LocalFilePath { path, .. } => Some(path),
        other => panic!("expected a local file, got {other:?}"),
    }
}

/// A source's video that was downloaded plays from its file, wherever it's
/// played from; until it is (or once its file is gone), from its source.
#[test_log::test(switchy_async::test)]
async fn a_downloaded_video_plays_from_its_file() {
    let source = video_source();
    let file = MediaStreamSource::LocalFilePath {
        path: "/downloads/Channel/Video_v1_v1.opus".to_string(),
        format: moosicbox_music_api::models::StreamFormat::unknown_audio(),
        media: MediaRef::video(8, MediaOrigin::Local),
    };
    let downloaded = Video {
        source: VideoSource::Local,
        ..library_video(8, &source, "v1")
    };
    let apis = |library: Vec<Video>| {
        MediaApis::from_apis(
            [],
            [
                FakeVideoApi::new(source.clone())
                    .with_videos(vec![video("v1", &source), video("v2", &source)])
                    .boxed(),
                FakeVideoApi::new(ApiSource::library())
                    .with_videos(library)
                    .with_downloads()
                    .with_streams(8, vec![file.clone()])
                    .boxed(),
            ],
        )
    };
    let v1 = MediaRef::video(Id::String("v1".into()), source.clone());

    let apis_with_download = apis(vec![downloaded.clone()]);
    assert_eq!(
        apis_with_download.downloaded_copy(&v1).await.unwrap(),
        Some(MediaItem::Video(downloaded.clone()))
    );
    let resolved = apis_with_download
        .resolve_source(&v1, MediaQualityRequest::default())
        .await
        .unwrap();
    assert_eq!(
        local_path(resolved).as_deref(),
        Some("/downloads/Channel/Video_v1_v1.opus"),
        "its source's id plays the file"
    );
    // The library's own video plays it too
    let resolved = apis_with_download
        .resolve_source(
            &MediaRef::video(8, ApiSource::library()),
            MediaQualityRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        local_path(resolved).as_deref(),
        Some("/downloads/Channel/Video_v1_v1.opus")
    );

    // Another video of the source isn't downloaded
    let v2 = MediaRef::video(Id::String("v2".into()), source.clone());
    assert_eq!(apis_with_download.downloaded_copy(&v2).await.unwrap(), None);
    assert_eq!(
        url(apis_with_download
            .resolve_source(&v2, MediaQualityRequest::default())
            .await
            .unwrap()),
        "video://MediaApiVideo/v2"
    );

    // Kept in the library but not downloaded, it plays from its source
    let not_downloaded = apis(vec![library_video(8, &source, "v1")]);
    assert_eq!(not_downloaded.downloaded_copy(&v1).await.unwrap(), None);
    assert_eq!(
        url(not_downloaded
            .resolve_source(&v1, MediaQualityRequest::default())
            .await
            .unwrap()),
        "video://MediaApiVideo/v1"
    );
}
