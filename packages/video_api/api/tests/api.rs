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
