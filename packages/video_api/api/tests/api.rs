#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! The `/video-api` endpoints over a profile with a fake video source.

use actix_web::{App, http::StatusCode, test};
use moosicbox_media_api::{
    MediaApis,
    test_utils::{FakeMusicApi, FakeVideoApi},
};
use moosicbox_media_models::{
    AudioCodec, AudioStreamInfo, ContainerFormat, MediaRef, StreamFormat,
};
use moosicbox_music_api_models::MediaStreamSource;
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_video_models::{Channel, ChannelRef, Video, VideoPlaylist, VideoSource};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

fn source() -> ApiSource {
    ApiSource::register("VideoApiApiSource", "Video API API Source")
}

fn music_source() -> ApiSource {
    ApiSource::register("VideoApiApiMusic", "Video API API Music")
}

fn id(id: &str) -> Id {
    Id::String(id.to_string())
}

fn channel_ref(channel: &str) -> ChannelRef {
    ChannelRef::new(id(channel), format!("Channel {channel}"))
}

fn video(video: &str, channel: &str) -> Video {
    Video {
        id: id(video),
        title: format!("Video {video}"),
        duration: 60.0,
        channel: Some(channel_ref(channel)),
        source: VideoSource::Api(source()),
        api_source: source(),
        ..Video::default()
    }
}

fn channel(channel: &str) -> Channel {
    Channel {
        id: id(channel),
        title: format!("Channel {channel}"),
        source: VideoSource::Api(source()),
        api_source: source(),
        ..Channel::default()
    }
}

fn playlist(playlist: &str, owner: &str) -> VideoPlaylist {
    VideoPlaylist {
        id: id(playlist),
        title: format!("Playlist {playlist}"),
        owner: Some(channel_ref(owner)),
        item_count: Some(2),
        source: VideoSource::Api(source()),
        api_source: source(),
        ..VideoPlaylist::default()
    }
}

fn register(profile: &str, library: bool) {
    let api = FakeVideoApi::new(source())
        .with_videos(vec![
            video("v1", "UC1"),
            video("v2", "UC1"),
            video("v3", "UC2"),
        ])
        .with_channels(vec![channel("UC1"), channel("UC2")])
        .with_playlist(playlist("PL1", "UC1"), vec![id("v3"), id("v1")]);
    let api = if library { api.with_library() } else { api };

    moosicbox_media_api::profiles::PROFILES.add(
        profile.to_string(),
        MediaApis::from_apis([FakeMusicApi::new(music_source()).boxed()], [api.boxed()]),
    );
}

async fn call(profile: &str, request: test::TestRequest) -> (StatusCode, Value) {
    let app = test::init_service(App::new().service(moosicbox_video_api_api::bind_services(
        actix_web::web::scope("/video-api"),
    )))
    .await;
    let response = test::call_service(
        &app,
        request
            .insert_header(("moosicbox-profile", profile))
            .to_request(),
    )
    .await;
    let status = response.status();
    let body = test::read_body(response).await;
    let body = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).to_string()));
    (status, body)
}

async fn get(profile: &str, uri: &str) -> (StatusCode, Value) {
    call(profile, test::TestRequest::get().uri(uri)).await
}

fn titles(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["title"].as_str().unwrap().to_string())
        .collect()
}

#[actix_web::test]
async fn gets_a_video_by_id() {
    register("video-api-api-video", false);

    let (status, body) = get(
        "video-api-api-video",
        &format!("/video-api/video?videoId=v1&apiSource={}", source()),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["videoId"], "v1");
    assert_eq!(body["title"], "Video v1");
    assert_eq!(
        body["channel"],
        json!({"id": "UC1", "name": "Channel UC1", "thumbnails": []})
    );
    assert_eq!(body["apiSource"], "VideoApiApiSource");
}

#[actix_web::test]
async fn a_missing_video_is_not_found() {
    register("video-api-api-missing", false);

    let (status, _) = get(
        "video-api-api-missing",
        &format!("/video-api/video?videoId=nope&apiSource={}", source()),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[actix_web::test]
async fn a_source_without_a_video_api_is_not_found() {
    register("video-api-api-music-only", false);

    let (status, body) = get(
        "video-api-api-music-only",
        &format!("/video-api/video?videoId=v1&apiSource={}", music_source()),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.to_string().contains("No video API"), "{body}");
}

#[actix_web::test]
async fn an_unknown_source_is_a_bad_request() {
    register("video-api-api-unknown", false);

    let (status, _) = get(
        "video-api-api-unknown",
        "/video-api/video?videoId=v1&apiSource=Nowhere",
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn looks_the_videos_with_some_ids_up_at_once_in_order() {
    // A source without a library answers a batch lookup too.
    register("video-api-api-video-ids", false);

    let (status, body) = get(
        "video-api-api-video-ids",
        &format!(
            "/video-api/videos?videoIds=v3,missing,v1&apiSource={}",
            source()
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), vec!["Video v3", "Video v1"]);
    assert_eq!(body["total"], 2);

    let (status, body) = get(
        "video-api-api-video-ids",
        &format!(
            "/video-api/videos?videoIds=v1,v2,v3&offset=1&limit=1&apiSource={}",
            source()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), vec!["Video v2"]);

    let (status, body) = get(
        "video-api-api-video-ids",
        &format!("/video-api/videos?videoIds=&apiSource={}", source()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), Vec::<String>::new());
}

#[actix_web::test]
async fn gets_a_videos_page() {
    register("video-api-api-video-page", false);

    let (status, body) = get(
        "video-api-api-video-page",
        &format!("/video-api/video/page?videoId=v2&apiSource={}", source()),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["video"]["videoId"], "v2");
    assert_eq!(body["video"]["title"], "Video v2");
    // Nothing is related to it, and its channel has no subscriber count.
    assert_eq!(body["related"], json!([]));
    assert_eq!(body["channelSubscriberCount"], Value::Null);

    let (status, _) = get(
        "video-api-api-video-page",
        &format!("/video-api/video/page?videoId=nope&apiSource={}", source()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = get(
        "video-api-api-video-page",
        "/video-api/video/page?videoId=v1&apiSource=Nowhere",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn videos_are_added_to_and_removed_from_the_library() {
    let profile = "video-api-api-video-library";
    register(profile, true);
    let videos = format!("/video-api/videos?apiSource={}", source());

    let (_, body) = get(profile, &videos).await;
    assert_eq!(titles(&body), Vec::<String>::new());

    let (status, _) = call(
        profile,
        test::TestRequest::post().uri(&format!(
            "/video-api/video?videoId=v2&apiSource={}",
            source()
        )),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = get(profile, &videos).await;
    assert_eq!(titles(&body), vec!["Video v2"]);

    let (status, _) = call(
        profile,
        test::TestRequest::delete().uri(&format!(
            "/video-api/video?videoId=v2&apiSource={}",
            source()
        )),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = get(profile, &videos).await;
    assert_eq!(titles(&body), Vec::<String>::new());
}

#[actix_web::test]
async fn downloaded_videos_are_listed_by_the_source_that_keeps_them() {
    let profile = "video-api-api-downloaded";
    let downloaded = Video {
        source: VideoSource::Local,
        ..video("v2", "UC1")
    };
    moosicbox_media_api::profiles::PROFILES.add(
        profile.to_string(),
        MediaApis::from_apis(
            [],
            [FakeVideoApi::new(source())
                .with_videos(vec![video("v1", "UC1"), downloaded, video("v3", "UC2")])
                .with_downloads()
                .boxed()],
        ),
    );

    let (status, body) = get(
        profile,
        &format!("/video-api/videos?apiSource={}&downloaded=true", source()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), vec!["Video v2"]);
    assert_eq!(body["total"], 1);

    // A source that keeps no downloads says so
    register("video-api-api-no-downloads", true);
    let (status, _) = get(
        "video-api-api-no-downloads",
        &format!("/video-api/videos?apiSource={}&downloaded=true", source()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn a_source_without_a_library_refuses_library_requests() {
    let profile = "video-api-api-no-library";
    register(profile, false);

    for request in [
        test::TestRequest::get().uri(&format!("/video-api/videos?apiSource={}", source())),
        test::TestRequest::get().uri(&format!("/video-api/channels?apiSource={}", source())),
        test::TestRequest::get().uri(&format!("/video-api/playlists?apiSource={}", source())),
        test::TestRequest::post().uri(&format!(
            "/video-api/video?videoId=v1&apiSource={}",
            source()
        )),
        test::TestRequest::delete().uri(&format!(
            "/video-api/channel?channelId=UC1&apiSource={}",
            source()
        )),
        test::TestRequest::post().uri(&format!(
            "/video-api/playlist?playlistId=PL1&apiSource={}",
            source()
        )),
    ] {
        let (status, body) = call(profile, request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains("Unsupported action"), "{body}");
    }
}

#[actix_web::test]
async fn gets_a_channel_and_its_videos_and_playlists() {
    let profile = "video-api-api-channel";
    register(profile, false);

    let (status, body) = get(
        profile,
        &format!("/video-api/channel?channelId=UC1&apiSource={}", source()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channelId"], "UC1");
    assert_eq!(body["title"], "Channel UC1");

    let (status, body) = get(
        profile,
        &format!(
            "/video-api/channel/videos?channelId=UC1&apiSource={}",
            source()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), vec!["Video v1", "Video v2"]);
    assert_eq!(body["total"], 2);

    let (status, body) = get(
        profile,
        &format!(
            "/video-api/channel/videos?channelId=UC1&apiSource={}&offset=1&limit=1",
            source()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), vec!["Video v2"]);

    let (status, body) = get(
        profile,
        &format!(
            "/video-api/channel/playlists?channelId=UC1&apiSource={}",
            source()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), vec!["Playlist PL1"]);

    let (status, _) = get(
        profile,
        &format!("/video-api/channel?channelId=nope&apiSource={}", source()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A profile whose source gives channels pages like `YouTube`'s: UC1 has
/// two videos (v1 older and less viewed than v2), a Short, and PL1.
fn register_channel_pages(profile: &str) {
    let dated = |video_id: &str, date: &str, views: u64| Video {
        published_at: moosicbox_date_utils::chrono::parse_date_time(date).ok(),
        view_count: Some(views),
        ..video(video_id, "UC1")
    };
    let api = FakeVideoApi::new(source())
        .with_videos(vec![
            dated("v1", "2020-01-01", 10),
            dated("v2", "2024-01-01", 5),
            Video {
                is_short: true,
                ..dated("s1", "2025-01-01", 1)
            },
        ])
        .with_channels(vec![Channel {
            description: Some("All about UC1".into()),
            ..channel("UC1")
        }])
        .with_playlist(playlist("PL1", "UC1"), vec![id("v1")])
        .with_channel_pages();
    moosicbox_media_api::profiles::PROFILES.add(
        profile.to_string(),
        MediaApis::from_apis([FakeMusicApi::new(music_source()).boxed()], [api.boxed()]),
    );
}

fn channel_uri(path: &str, query: &str) -> String {
    format!(
        "/video-api/channel/{path}?channelId=UC1&apiSource={}{query}",
        source()
    )
}

#[actix_web::test]
async fn a_channels_page_is_its_tabs_sorts_shelves_search_and_about() {
    let profile = "video-api-api-channel-pages";
    register_channel_pages(profile);

    let (status, body) = get(profile, &channel_uri("tabs", "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "tabs": ["HOME", "VIDEOS", "SHORTS", "LIVE", "PLAYLISTS"],
            "search": true,
            "about": true,
        })
    );

    // Its own order: the newest first
    let (status, body) = get(profile, &channel_uri("tab", "&tab=VIDEOS")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), ["Video v2", "Video v1"]);
    assert_eq!(body["items"][0]["type"], "VIDEO");
    for (sort, expected) in [
        ("LATEST", ["Video v2", "Video v1"]),
        ("POPULAR", ["Video v1", "Video v2"]),
        ("OLDEST", ["Video v1", "Video v2"]),
    ] {
        let (status, body) = get(
            profile,
            &channel_uri("tab", &format!("&tab=VIDEOS&sort={sort}")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(titles(&body), expected, "{sort}");
    }
    let (_, body) = get(
        profile,
        &channel_uri("tab", "&tab=videos&sort=latest&offset=1&limit=1"),
    )
    .await;
    assert_eq!(titles(&body), ["Video v1"]);
    assert_eq!(body["total"], 2);
    let (_, body) = get(profile, &channel_uri("tab", "&tab=SHORTS")).await;
    assert_eq!(titles(&body), ["Video s1"]);
    let (_, body) = get(profile, &channel_uri("tab", "&tab=PLAYLISTS")).await;
    assert_eq!(titles(&body), ["Playlist PL1"]);
    assert_eq!(body["items"][0]["type"], "VIDEO_PLAYLIST");

    let (status, body) = get(profile, &channel_uri("sorts", "&tab=VIDEOS")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!(["LATEST", "POPULAR", "OLDEST"]));
    let (_, body) = get(profile, &channel_uri("sorts", "&tab=PLAYLISTS")).await;
    assert_eq!(body, json!([]));

    let (status, body) = get(profile, &channel_uri("shelves", "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body[0]["title"], "Videos");
    assert_eq!(body[0]["items"].as_array().unwrap().len(), 3);
    assert_eq!(body[1]["title"], "Playlists");
    assert_eq!(body[1]["items"][0]["playlistId"], "PL1");

    let (status, body) = get(profile, &channel_uri("search", "&query=v2")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), ["Video v2"]);

    let (status, body) = get(profile, &channel_uri("about", "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["description"], "All about UC1");
    assert_eq!(body["viewCount"], 16);
    assert_eq!(body["joinedAt"], "2020-01-01T00:00:00");
    assert_eq!(
        body["links"],
        json!([{"title": "Website", "url": "https://example.com/UC1"}])
    );
}

#[actix_web::test]
async fn channel_page_requests_that_cant_be_answered_say_why() {
    let profile = "video-api-api-channel-pages-refused";
    register_channel_pages(profile);

    for (path, query, message) in [
        ("tab", "&tab=POSTS", "Invalid tab"),
        ("tab", "&tab=VIDEOS&sort=NEWEST", "Invalid sort"),
        ("tab", "", "tab"),
        ("sorts", "&tab=STORE", "Invalid tab"),
        ("search", "&query=%20", "Invalid query"),
        ("search", "", "query"),
        ("tab", "&tab=PODCASTS", "Unsupported action"),
        ("tab", "&tab=PLAYLISTS&sort=POPULAR", "Unsupported action"),
    ] {
        let (status, body) = get(profile, &channel_uri(path, query)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}{query}: {body}");
        assert!(body.to_string().contains(message), "{path}{query}: {body}");
    }
    let (status, _) = get(
        profile,
        &format!(
            "/video-api/channel/about?channelId=nope&apiSource={}",
            source()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A source that has no more than videos and playlists has those tabs
    let plain = "video-api-api-channel-plain";
    register(plain, false);
    let (_, body) = get(plain, &channel_uri("tabs", "")).await;
    assert_eq!(
        body,
        json!({"tabs": ["VIDEOS", "PLAYLISTS"], "search": false, "about": false})
    );
    let (status, body) = get(plain, &channel_uri("tab", "&tab=VIDEOS")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), ["Video v1", "Video v2"]);
    for (path, query) in [
        ("tab", "&tab=SHORTS"),
        ("tab", "&tab=VIDEOS&sort=POPULAR"),
        ("shelves", ""),
        ("search", "&query=v1"),
    ] {
        let (status, body) = get(plain, &channel_uri(path, query)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}{query}: {body}");
    }
    let (status, body) = get(plain, &channel_uri("sorts", "&tab=VIDEOS")).await;
    assert_eq!((status, body), (StatusCode::OK, json!([])));
    let (status, body) = get(plain, &channel_uri("about", "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["links"], json!([]));
}

#[actix_web::test]
async fn gets_a_playlist_and_its_videos_in_order() {
    let profile = "video-api-api-playlist";
    register(profile, false);

    let (status, body) = get(
        profile,
        &format!("/video-api/playlist?playlistId=PL1&apiSource={}", source()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["playlistId"], "PL1");
    assert_eq!(body["owner"]["id"], "UC1");
    assert_eq!(body["itemCount"], 2);

    let (status, body) = get(
        profile,
        &format!(
            "/video-api/playlist/videos?playlistId=PL1&apiSource={}",
            source()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body), vec!["Video v3", "Video v1"]);

    let (status, _) = get(
        profile,
        &format!("/video-api/playlist?playlistId=nope&apiSource={}", source()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[actix_web::test]
async fn channels_and_playlists_are_added_to_and_removed_from_the_library() {
    let profile = "video-api-api-library";
    register(profile, true);

    for (kind, param, item, list) in [
        ("channel", "channelId", "UC2", "channels"),
        ("playlist", "playlistId", "PL1", "playlists"),
    ] {
        let uri = format!("/video-api/{kind}?{param}={item}&apiSource={}", source());
        let listing = format!("/video-api/{list}?apiSource={}", source());

        let (status, _) = call(profile, test::TestRequest::post().uri(&uri)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) = get(profile, &listing).await;
        assert_eq!(body["items"].as_array().unwrap().len(), 1, "{body}");

        let (status, _) = call(profile, test::TestRequest::delete().uri(&uri)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) = get(profile, &listing).await;
        assert_eq!(body["items"].as_array().unwrap().len(), 0, "{body}");
    }
}

#[actix_web::test]
async fn an_unknown_profile_is_a_bad_request() {
    let (status, _) = get(
        "video-api-api-nobody",
        &format!("/video-api/video?videoId=v1&apiSource={}", source()),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn a_videos_stream_format_is_the_one_it_plays_from() {
    let profile = "video-api-api-stream-format";
    let opus =
        StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus).with_audio(AudioStreamInfo {
            codec: AudioCodec::Opus,
            sample_rate: Some(48_000),
            channels: Some(2),
            bit_depth: None,
            bitrate: Some(160_000),
        });
    let api = FakeVideoApi::new(source())
        .with_videos(vec![video("v1", "UC1")])
        .with_streams(
            "v1",
            vec![MediaStreamSource::RemoteUrl {
                url: "https://example.com/v1".to_string(),
                format: opus,
                media: MediaRef::video(id("v1"), source()),
                headers: None,
                expires_at: None,
            }],
        );
    moosicbox_media_api::profiles::PROFILES
        .add(profile.to_string(), MediaApis::from_apis([], [api.boxed()]));

    let (status, body) = get(
        profile,
        &format!(
            "/video-api/video/stream-format?videoId=v1&apiSource={}",
            source()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, serde_json::to_value(opus).unwrap());

    // A video with no playable stream has no format
    let (status, body) = get(
        profile,
        &format!(
            "/video-api/video/stream-format?videoId=nope&apiSource={}",
            source()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // Nor does a source without videos
    let (status, _) = get(
        profile,
        &format!(
            "/video-api/video/stream-format?videoId=v1&apiSource={}",
            music_source()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
