#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "api", feature = "all-auth"))]
//! The `/media-api` endpoints over a profile with a music source and a video
//! source.

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use actix_web::{App, HttpMessage as _, dev::Service as _, http::StatusCode, test};
use moosicbox_api_auth::{
    Account, ApiAuth,
    secret::{SecretAuth, SecretField},
    username_password::UsernamePasswordAuth,
};
use moosicbox_auth_models::DeviceRights;
use moosicbox_media_api::{
    MediaApis,
    test_utils::{FakeMusicApi, FakeVideoApi},
};
use moosicbox_music_api::models::{
    SourceSetting,
    search::api::{ApiGlobalArtistSearchResult, ApiGlobalSearchResult},
};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_video_models::{VideoSource, api::ApiVideo};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

const COOKIES: &str = "# Netscape HTTP Cookie File\n.example.com\tTRUE\t/\tTRUE\t0\tSID\tright\n";

fn music_source() -> ApiSource {
    ApiSource::register("MediaApiApiMusic", "Media API API Music")
}

fn video_source() -> ApiSource {
    ApiSource::register("MediaApiApiVideo", "Media API API Video")
}

fn setting(name: &str) -> SourceSetting {
    SourceSetting {
        name: name.to_string(),
        label: name.to_string(),
        description: None,
        value: Some("x".to_string()),
        secret: false,
        is_set: true,
        choices: vec![],
    }
}

fn cookies_auth(signed_out: Arc<AtomicBool>) -> ApiAuth {
    let form = SecretAuth::builder()
        .with_instructions("Paste a cookies.txt")
        .with_field(SecretField::new("cookies", "Cookies").multiline())
        .with_field(
            SecretField::new("po_token", "PO token")
                .optional()
                .visible(),
        )
        .with_handler(|values| async move {
            if values["cookies"].contains("broken") {
                return Err(Box::new(std::io::Error::other("cookies unreadable"))
                    as Box<dyn std::error::Error + Send>);
            }
            Ok(values["cookies"].contains("\tright"))
        })
        .build()
        .unwrap();

    ApiAuth::builder()
        .with_auth(form)
        .with_logout(move || {
            let signed_out = signed_out.clone();
            async move {
                signed_out.store(true, Ordering::SeqCst);
                Ok(())
            }
        })
        .build()
}

fn password_auth() -> ApiAuth {
    ApiAuth::builder()
        .with_auth(
            UsernamePasswordAuth::builder()
                .with_handler(|username, password| async move {
                    Ok(username == "me" && password == "secret")
                })
                .build()
                .unwrap(),
        )
        .with_logged_in(true)
        .with_account(|| async {
            Ok(Account {
                name: Some("me@example.com".to_string()),
                subscription: Some("Studio".to_string()),
                ..Account::default()
            })
        })
        .build()
}

struct Fixture {
    profile: String,
    video_settings: Arc<std::sync::Mutex<Vec<BTreeMap<String, String>>>>,
    signed_out: Arc<AtomicBool>,
}

fn register(profile: &str, failing_video_search: bool) -> Fixture {
    let signed_out = Arc::new(AtomicBool::new(false));
    let music = FakeMusicApi::new(music_source())
        .with_auth(password_auth())
        .with_search(vec![ApiGlobalSearchResult::Artist(
            ApiGlobalArtistSearchResult {
                artist_id: Id::Number(1),
                title: "An Artist".to_string(),
                contains_cover: false,
                blur: false,
                api_source: music_source(),
            },
        )]);
    let video = FakeVideoApi::new(video_source())
        .with_auth(cookies_auth(signed_out.clone()))
        .with_settings(vec![setting("pacing")])
        .with_library();
    let video = if failing_video_search {
        video.with_failing_search()
    } else {
        video.with_search(vec![ApiGlobalSearchResult::Video(ApiVideo {
            video_id: Id::String("v1".to_string()),
            title: "A Video".to_string(),
            source: VideoSource::Api(video_source()),
            api_source: video_source(),
            ..ApiVideo::default()
        })])
    };
    let video_settings = video.saved_settings.clone();

    moosicbox_media_api::profiles::PROFILES.add(
        profile.to_string(),
        MediaApis::from_apis([music.boxed()], [video.boxed()]),
    );

    Fixture {
        profile: profile.to_string(),
        video_settings,
        signed_out,
    }
}

async fn call(fixture: &Fixture, request: test::TestRequest) -> (StatusCode, Value) {
    let app = test::init_service(
        App::new().service(moosicbox_media_api_api::api::bind_services(
            actix_web::web::scope("/media-api"),
        )),
    )
    .await;
    let response = test::call_service(
        &app,
        request
            .insert_header(("moosicbox-profile", fixture.profile.as_str()))
            .to_request(),
    )
    .await;
    let status = response.status();
    let body = test::read_body(response).await;
    let body = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).to_string()));
    (status, body)
}

fn form(pairs: &[(&str, &str)]) -> String {
    serde_urlencoded::to_string(pairs).unwrap()
}

fn post_form(uri: &str, body: String) -> test::TestRequest {
    test::TestRequest::post()
        .uri(uri)
        .insert_header(("content-type", "application/x-www-form-urlencoded"))
        .set_payload(body)
}

#[actix_web::test]
async fn only_full_rights_show_accounts_and_settings() {
    let fixture = register("media-api-api-rights", false);

    for rights in DeviceRights::ALL.map(Some).into_iter().chain([None]) {
        let app = test::init_service(
            App::new()
                .service(moosicbox_media_api_api::api::bind_services(
                    actix_web::web::scope("/media-api"),
                ))
                .wrap_fn(move |request, service| {
                    if let Some(rights) = rights {
                        request.extensions_mut().insert(rights);
                    }
                    service.call(request)
                }),
        )
        .await;
        let request = test::TestRequest::get()
            .uri("/media-api")
            .insert_header(("moosicbox-profile", fixture.profile.as_str()));
        let body: Value = test::call_and_read_body_json(&app, request.to_request()).await;

        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        // Without device sign-in, there are no rights
        let is_full = rights.is_none_or(|rights| rights == DeviceRights::Full);
        let shows = |text| body.to_string().contains(text);
        for text in ["me@example.com", "Studio", "pacing"] {
            assert_eq!(shows(text), is_full, "{text} with {rights:?}: {body}");
        }
    }
}

#[actix_web::test]
async fn lists_every_source_with_its_kinds_and_sign_in() {
    let fixture = register("media-api-api-list", false);

    let (status, body) = call(&fixture, test::TestRequest::get().uri("/media-api")).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2);
    let items = body["items"].as_array().unwrap();
    let music = items
        .iter()
        .find(|x| x["id"] == "MediaApiApiMusic")
        .unwrap();
    let video = items
        .iter()
        .find(|x| x["id"] == "MediaApiApiVideo")
        .unwrap();

    assert_eq!(music["kinds"], json!(["TRACK"]));
    assert_eq!(music["authMethod"], json!("UsernamePassword"));
    assert_eq!(music["supportsSearch"], true);

    assert_eq!(video["kinds"], json!(["VIDEO"]));
    assert_eq!(video["name"], "Media API API Video");
    assert_eq!(video["supportsVideoLibrary"], true);
    assert_eq!(video["supportsScan"], false);
    assert_eq!(video["authState"], json!({"type": "NOT_CONFIGURED"}));
    assert_eq!(
        video["authMethod"],
        json!({"Secret": {
            "instructions": "Paste a cookies.txt",
            "fields": [
                {"name": "cookies", "label": "Cookies", "multiline": true, "secret": true, "required": true},
                {"name": "po_token", "label": "PO token", "multiline": false, "secret": false, "required": false},
            ],
        }})
    );
    assert_eq!(video["settings"][0]["name"], "pacing");
}

#[actix_web::test]
async fn pages_through_the_sources() {
    let fixture = register("media-api-api-page", false);

    let (_, body) = call(
        &fixture,
        test::TestRequest::get().uri("/media-api?offset=1&limit=1"),
    )
    .await;

    assert_eq!(body["total"], 2);
    assert_eq!(body["offset"], 1);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
}

#[actix_web::test]
async fn an_unknown_profile_is_a_bad_request() {
    let fixture = Fixture {
        profile: "media-api-api-nobody".to_string(),
        video_settings: Arc::default(),
        signed_out: Arc::default(),
    };

    let (status, _) = call(&fixture, test::TestRequest::get().uri("/media-api")).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn pasted_cookies_sign_in_to_a_secret_form_source() {
    let fixture = register("media-api-api-secret", false);

    let (status, body) = call(
        &fixture,
        post_form(
            &format!("/media-api/auth?apiSource={}", video_source()),
            form(&[("type", "secret"), ("cookies", COOKIES), ("po_token", "")]),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["loggedIn"], true);
    assert_eq!(body["authState"], json!({"type": "AUTHENTICATED"}));
}

#[actix_web::test]
async fn rejected_cookies_leave_the_source_signed_out() {
    let fixture = register("media-api-api-secret-rejected", false);

    let (status, body) = call(
        &fixture,
        post_form(
            &format!("/media-api/auth?apiSource={}", video_source()),
            form(&[("type", "secret"), ("cookies", "# expired\n")]),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["loggedIn"], false);
    assert_eq!(
        body["authState"],
        json!({"type": "AUTHENTICATION_REQUIRED"})
    );
}

#[actix_web::test]
async fn a_source_failing_to_check_cookies_fails_the_sign_in() {
    let fixture = register("media-api-api-secret-broken", false);

    let (status, body) = call(
        &fixture,
        post_form(
            &format!("/media-api/auth?apiSource={}", video_source()),
            form(&[("type", "secret"), ("cookies", "broken")]),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.to_string().contains("cookies unreadable"), "{body}");
}

#[actix_web::test]
async fn a_secret_form_missing_a_field_or_with_an_unknown_one_is_a_bad_request() {
    let fixture = register("media-api-api-secret-invalid", false);
    let uri = format!("/media-api/auth?apiSource={}", video_source());

    let (status, body) = call(&fixture, post_form(&uri, form(&[("type", "secret")]))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("Cookies is required"), "{body}");

    let (status, body) = call(
        &fixture,
        post_form(
            &uri,
            form(&[("type", "secret"), ("cookies", COOKIES), ("password", "x")]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.to_string().contains("Unknown field: password"),
        "{body}"
    );
}

#[actix_web::test]
async fn a_sign_in_method_the_source_does_not_use_is_a_bad_request() {
    let fixture = register("media-api-api-wrong-method", false);

    // The music source signs in with a username and password
    let (status, _) = call(
        &fixture,
        post_form(
            &format!("/media-api/auth?apiSource={}", music_source()),
            form(&[("type", "secret"), ("cookies", COOKIES)]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // And the video source with a secret form
    let (status, _) = call(
        &fixture,
        post_form(
            &format!("/media-api/auth?apiSource={}", video_source()),
            form(&[
                ("type", "username-password"),
                ("username", "me"),
                ("password", "secret"),
            ]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(
        &fixture,
        post_form(
            &format!("/media-api/auth?apiSource={}", video_source()),
            form(&[("type", "poll")]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn a_username_and_password_sign_in_to_a_music_source() {
    let fixture = register("media-api-api-password", false);

    let (status, body) = call(
        &fixture,
        post_form(
            &format!("/media-api/auth?apiSource={}", music_source()),
            form(&[
                ("type", "username-password"),
                ("username", "me"),
                ("password", "secret"),
            ]),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["loggedIn"], true);
    assert_eq!(body["kinds"], json!(["TRACK"]));
}

#[actix_web::test]
async fn signing_in_to_an_unknown_source_is_not_found() {
    let fixture = register("media-api-api-unknown", false);

    let (status, _) = call(
        &fixture,
        post_form(
            "/media-api/auth?apiSource=Library",
            form(&[("type", "poll")]),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[actix_web::test]
async fn an_unregistered_source_is_a_bad_request() {
    let fixture = register("media-api-api-unregistered", false);

    let (status, body) = call(
        &fixture,
        post_form(
            "/media-api/auth?apiSource=Nowhere",
            form(&[("type", "poll")]),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("Invalid apiSource"), "{body}");
}

#[actix_web::test]
async fn signing_out_forgets_the_credentials_where_the_source_can() {
    let fixture = register("media-api-api-logout", false);
    call(
        &fixture,
        post_form(
            &format!("/media-api/auth?apiSource={}", video_source()),
            form(&[("type", "secret"), ("cookies", COOKIES)]),
        ),
    )
    .await;

    let (status, body) = call(
        &fixture,
        test::TestRequest::delete().uri(&format!("/media-api/auth?apiSource={}", video_source())),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(fixture.signed_out.load(Ordering::SeqCst));
    assert_eq!(body["loggedIn"], false);
    assert_eq!(body["authState"], json!({"type": "NOT_CONFIGURED"}));

    // The music source can't sign out
    let (status, _) = call(
        &fixture,
        test::TestRequest::delete().uri(&format!("/media-api/auth?apiSource={}", music_source())),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn settings_are_saved_through_the_sources_api() {
    let fixture = register("media-api-api-settings", false);

    let (status, body) = call(
        &fixture,
        post_form(
            &format!("/media-api/settings?apiSource={}", video_source()),
            form(&[("pacing", "2")]),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        *fixture.video_settings.lock().unwrap(),
        vec![BTreeMap::from([("pacing".to_string(), "2".to_string())])]
    );

    // The music source has no settings
    let (status, _) = call(
        &fixture,
        post_form(
            &format!("/media-api/settings?apiSource={}", music_source()),
            form(&[("pacing", "2")]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn search_fans_out_to_music_and_video_sources() {
    let fixture = register("media-api-api-search", false);

    let (status, body) = call(
        &fixture,
        test::TestRequest::get().uri("/media-api/search?query=x"),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["MediaApiApiMusic"]["results"][0],
        json!({
            "type": "ARTIST",
            "artistId": 1,
            "title": "An Artist",
            "containsCover": false,
            "blur": false,
            "apiSource": "MediaApiApiMusic",
        })
    );
    assert_eq!(body["MediaApiApiVideo"]["results"][0]["type"], "VIDEO");
    assert_eq!(body["MediaApiApiVideo"]["results"][0]["videoId"], "v1");
}

#[actix_web::test]
async fn search_can_be_limited_to_some_sources() {
    let fixture = register("media-api-api-search-some", false);

    let (status, body) = call(
        &fixture,
        test::TestRequest::get().uri(&format!(
            "/media-api/search?query=x&apiSource={}",
            video_source()
        )),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body.as_object().unwrap().keys().collect::<Vec<_>>(),
        vec!["MediaApiApiVideo"]
    );
}

#[actix_web::test]
async fn searching_an_invalid_source_is_a_bad_request() {
    let fixture = register("media-api-api-search-invalid", false);

    let (status, _) = call(
        &fixture,
        test::TestRequest::get().uri("/media-api/search?query=x&apiSource=Nowhere"),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[actix_web::test]
async fn a_failing_search_is_a_server_error() {
    let fixture = register("media-api-api-search-failing", true);

    let (status, _) = call(
        &fixture,
        test::TestRequest::get().uri("/media-api/search?query=x"),
    )
    .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}
