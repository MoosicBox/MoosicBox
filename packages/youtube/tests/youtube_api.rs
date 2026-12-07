//! The `/youtube` endpoints over actix: the status (extractor, provisioning,
//! auth, the stream cache's outdated flag) and getting, setting, clearing,
//! and updating the yt-dlp provisioning against a fake release server, with
//! the settings in a sqlite profile database. The "binaries" are shell
//! scripts, so this is Unix only.

#![cfg(unix)]
#![allow(clippy::too_many_lines)]

use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use actix_web::{App, http::StatusCode, test, web};
use async_trait::async_trait;
use moosicbox_youtube::{
    api::{YoutubeApiState, bind_services},
    db::{get_youtube_settings, save_youtube_oauth_tokens, save_youtube_settings},
    extract::{
        ExtractContext, ExtractError, StreamCache, StreamExtractor,
        ytdlp::provision::{
            FetchError, ManagedInstaller, Platform, ReleaseFetcher, YtDlpProvisioner,
            checksum::sha256,
        },
    },
};
use moosicbox_youtube_models::{
    auth::{CookieSource, OAuthTokens},
    config::YoutubeConfigLayer,
    extract::{ExtractedVideo, ExtractorStatus},
    ytdlp::{ReleaseChannel, YtDlpProvisioning},
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use switchy_database::profiles::LibraryDatabase;

const STABLE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const LINUX: Platform = Platform {
    os: "linux",
    arch: "x86_64",
    musl: false,
};

/// A stand-in yt-dlp that prints `version` and lists `runtimes` when run
/// verbose.
fn script(version: &str, runtimes: &str) -> Vec<u8> {
    format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo {version}; exit 0; fi\n\
         echo '[debug] JS runtimes: {runtimes}' >&2\nexit 2\n"
    )
    .into_bytes()
}

fn write_script(dir: &Path, name: &str, body: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A release server: files by URL.
#[derive(Default)]
struct FakeReleases {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl FakeReleases {
    fn publish(&self, binary: &[u8]) {
        let mut files = self.files.lock().unwrap();
        files.insert(format!("{STABLE}/yt-dlp_linux"), binary.to_vec());
        files.insert(
            format!("{STABLE}/SHA2-256SUMS"),
            format!("{}  yt-dlp_linux\n", sha256(binary)).into_bytes(),
        );
    }

    fn get(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        self.files
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(|| FetchError::Status {
                url: url.to_string(),
                status: 404,
            })
    }
}

#[async_trait]
impl ReleaseFetcher for FakeReleases {
    async fn fetch_text(&self, url: &str) -> Result<String, FetchError> {
        Ok(String::from_utf8(self.get(url)?).unwrap())
    }

    async fn download(&self, url: &str, sink: &mut (dyn Write + Send)) -> Result<u64, FetchError> {
        let body = self.get(url)?;
        sink.write_all(&body).map_err(|source| FetchError::Write {
            url: url.to_string(),
            source,
        })?;
        Ok(body.len() as u64)
    }
}

/// An extractor whose every extraction says it is outdated.
struct OutdatedExtractor;

#[async_trait]
impl StreamExtractor for OutdatedExtractor {
    fn name(&self) -> &'static str {
        "outdated"
    }

    async fn status(&self) -> ExtractorStatus {
        ExtractorStatus::default()
    }

    async fn extract(
        &self,
        _video_id: &str,
        _context: &ExtractContext,
    ) -> Result<ExtractedVideo, ExtractError> {
        Err(ExtractError::Outdated {
            message: "nsig extraction failed".into(),
        })
    }
}

struct Setup {
    profile: String,
    dir: tempfile::TempDir,
    db: LibraryDatabase,
    releases: Arc<FakeReleases>,
    provisioner: Arc<YtDlpProvisioner>,
}

impl Setup {
    async fn new(profile: &str) -> Self {
        switchy_time::simulator::set_epoch_offset(1_700_000_000_000);
        switchy_time::simulator::reset_step();
        let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library(&*database).await.unwrap();
        let database = Arc::new(database);
        let db: LibraryDatabase = database.clone().into();
        switchy_database::profiles::PROFILES.add(profile.to_string(), database);
        moosicbox_profiles::PROFILES.add(profile.to_string());

        let dir = tempfile::tempdir().unwrap();
        let releases = Arc::new(FakeReleases::default());
        let provisioner = Arc::new(YtDlpProvisioner::with_installer(
            ManagedInstaller::new(dir.path().join("managed"), releases.clone())
                .with_platform(LINUX),
        ));
        Self {
            profile: profile.to_string(),
            dir,
            db,
            releases,
            provisioner,
        }
    }

    /// A config-file layer running a stand-in yt-dlp at an explicit path.
    fn file_layer(&self, runtimes: &str) -> (YoutubeConfigLayer, PathBuf) {
        let path = write_script(
            self.dir.path(),
            "file-yt-dlp",
            &script("2026.11.23", runtimes),
        );
        (
            YoutubeConfigLayer {
                ytdlp: Some(YtDlpProvisioning::Path { path: path.clone() }),
                ..YoutubeConfigLayer::default()
            },
            path,
        )
    }

    async fn call(
        &self,
        state: &YoutubeApiState,
        request: test::TestRequest,
    ) -> (StatusCode, Value) {
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(state.clone()))
                .service(bind_services(web::scope("/youtube"))),
        )
        .await;
        let response = test::call_service(
            &app,
            request
                .insert_header(("moosicbox-profile", self.profile.as_str()))
                .to_request(),
        )
        .await;
        let status = response.status();
        let body = test::read_body(response).await;
        // actix's own errors (a malformed body) are plain text.
        let body = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()))
        };
        (status, body)
    }
}

#[actix_web::test]
async fn the_status_reports_the_extractor_provisioning_and_auth() {
    let setup = Setup::new("youtube-api-status").await;
    let (file, path) = setup.file_layer("deno-2.9.8");
    save_youtube_settings(
        &setup.db,
        &YoutubeConfigLayer {
            cookies: Some(CookieSource::Netscape {
                contents: "# Netscape HTTP Cookie File\nsecret".into(),
            }),
            ..YoutubeConfigLayer::default()
        },
    )
    .await
    .unwrap();
    save_youtube_oauth_tokens(
        &setup.db,
        Some(&OAuthTokens {
            access_token: "secret-access".into(),
            refresh_token: None,
            token_type: "Bearer".into(),
            expires_at: Some(1_700_000_100),
        }),
    )
    .await
    .unwrap();
    let state = YoutubeApiState::new(setup.provisioner.clone()).with_file_layer(Some(file));

    let (status, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/status"))
        .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "extractor": {
                "name": "yt-dlp",
                "available": true,
                "version": "2026.11.23",
                "outdated": false,
                "jsRuntimes": ["deno-2.9.8"],
                "error": null,
            },
            "provisioning": {
                "provisioning": {"type": "PATH", "path": path.display().to_string()},
                "profileSetting": null,
                "program": path.display().to_string(),
                "managed": null,
                "autoUpdating": false,
            },
            "auth": {
                "mode": "COOKIES",
                "cookies": "NETSCAPE",
                "cookiesActive": true,
                "oauth": {"expiresAt": 1_700_000_100, "expired": false, "refreshable": false},
                "poToken": "NONE",
            },
        })
    );
    assert!(!body.to_string().contains("secret"), "{body}");
}

#[actix_web::test]
async fn the_status_reports_what_is_missing_or_outdated() {
    let setup = Setup::new("youtube-api-status-problems").await;

    // No JavaScript runtime.
    let (file, _) = setup.file_layer("none");
    let state = YoutubeApiState::new(setup.provisioner.clone()).with_file_layer(Some(file));
    let (status, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/status"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["extractor"]["available"], true);
    assert_eq!(body["extractor"]["jsRuntimes"], json!([]));
    assert!(
        body["extractor"]["error"]
            .as_str()
            .unwrap()
            .contains("no JavaScript runtime"),
        "{body}"
    );
    assert_eq!(body["auth"]["mode"], "ANONYMOUS");
    assert_eq!(body["auth"]["oauth"], Value::Null);

    // A missing binary.
    let missing = YoutubeConfigLayer {
        ytdlp: Some(YtDlpProvisioning::Path {
            path: setup.dir.path().join("nowhere/yt-dlp"),
        }),
        ..YoutubeConfigLayer::default()
    };
    let state = YoutubeApiState::new(setup.provisioner.clone()).with_file_layer(Some(missing));
    let (_, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/status"))
        .await;
    assert_eq!(body["extractor"]["available"], false);
    assert!(
        body["extractor"]["error"]
            .as_str()
            .unwrap()
            .contains("not installed"),
        "{body}"
    );

    // The stream cache saw an outdated extractor.
    let cache = Arc::new(StreamCache::new(Arc::new(OutdatedExtractor)));
    assert!(
        cache
            .resolve("SkVqJ1SGeL0", &ExtractContext::default())
            .await
            .is_err()
    );
    assert!(cache.is_outdated());
    let (file, _) = setup.file_layer("deno-2.9.8");
    let state = YoutubeApiState::new(setup.provisioner.clone())
        .with_file_layer(Some(file))
        .with_stream_cache(cache.clone());
    let (_, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/status"))
        .await;
    assert_eq!(body["extractor"]["available"], true);
    assert_eq!(body["extractor"]["outdated"], true);
    assert!(
        body["extractor"]["error"]
            .as_str()
            .unwrap()
            .contains("outdated"),
        "{body}"
    );

    // Setting the provisioning clears the flag.
    let (status, _) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/provisioning")
                .set_json(json!({"type": "SYSTEM"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!cache.is_outdated());

    // Invalid stored settings are a bad request.
    save_youtube_settings(
        &setup.db,
        &YoutubeConfigLayer {
            extract_timeout_secs: Some(0),
            ..YoutubeConfigLayer::default()
        },
    )
    .await
    .unwrap();
    let (status, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/status"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().is_some(), "{body}");
}

#[actix_web::test]
async fn provisioning_is_set_updated_and_cleared() {
    let setup = Setup::new("youtube-api-provisioning").await;
    let (file, path) = setup.file_layer("deno-2.9.8");
    let state = YoutubeApiState::new(setup.provisioner.clone()).with_file_layer(Some(file));

    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::get().uri("/youtube/provisioning"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["provisioning"]["type"], "PATH");
    assert_eq!(body["profileSetting"], Value::Null);

    // Managed: installed before it is saved.
    setup.releases.publish(&script("2026.11.23", "deno-2.9.8"));
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/provisioning")
                .set_json(json!({"type": "MANAGED", "channel": "STABLE"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let binary = setup
        .provisioner
        .installer()
        .binary_path(ReleaseChannel::Stable);
    let managed = json!({
        "type": "MANAGED",
        "channel": "STABLE",
        "autoUpdate": true,
        "updateIntervalSecs": 86_400,
    });
    assert_eq!(body["provisioning"], managed);
    assert_eq!(body["profileSetting"], managed);
    assert_eq!(body["program"], binary.display().to_string());
    assert_eq!(body["managed"]["version"], "2026.11.23");
    assert_eq!(body["managed"]["asset"], "yt-dlp_linux");
    assert_eq!(body["autoUpdating"], true);
    assert_eq!(
        get_youtube_settings(&setup.db).await.unwrap().ytdlp,
        Some(YtDlpProvisioning::managed(ReleaseChannel::Stable))
    );
    assert!(binary.is_file());

    let (_, status_body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/status"))
        .await;
    assert_eq!(status_body["extractor"]["version"], "2026.11.23");
    assert_eq!(status_body["provisioning"], body);

    // An update check: nothing new, then a new release.
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::post().uri("/youtube/provisioning/update"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["type"], "UP_TO_DATE");
    setup.releases.publish(&script("2026.12.01", "deno-2.9.8"));
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::post().uri("/youtube/provisioning/update"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["type"], "UPDATED");
    assert_eq!(body["previous"], "2026.11.23");
    assert_eq!(body["install"]["version"], "2026.12.01");

    // Cleared: the config file's setting is back, and the updater keeps
    // running for other profiles that may use the channel.
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::delete().uri("/youtube/provisioning"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["provisioning"],
        json!({"type": "PATH", "path": path.display().to_string()})
    );
    assert_eq!(body["profileSetting"], Value::Null);
    assert_eq!(get_youtube_settings(&setup.db).await.unwrap().ytdlp, None);

    // Not managed: nothing to update.
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::post().uri("/youtube/provisioning/update"),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"],
        "yt-dlp isn't managed (PATH), so there is nothing to update"
    );

    // Managed without auto-update stops the channel's updater.
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/provisioning")
                .set_json(json!({
                    "type": "MANAGED",
                    "autoUpdate": false,
                })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["autoUpdating"], false);
    assert_eq!(body["managed"]["version"], "2026.12.01");
    assert!(!setup.provisioner.is_auto_updating(ReleaseChannel::Stable));
}

#[actix_web::test]
async fn rejected_provisioning_is_not_saved() {
    let setup = Setup::new("youtube-api-rejected").await;
    let state = YoutubeApiState::new(setup.provisioner.clone());
    let explicit = YtDlpProvisioning::Path {
        path: PathBuf::from("/opt/yt-dlp"),
    };
    save_youtube_settings(
        &setup.db,
        &YoutubeConfigLayer {
            ytdlp: Some(explicit.clone()),
            ..YoutubeConfigLayer::default()
        },
    )
    .await
    .unwrap();

    // Invalid: updates more often than the minimum interval.
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/provisioning")
                .set_json(json!({"type": "MANAGED", "updateIntervalSecs": 10})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("updateIntervalSecs"),
        "{body}"
    );

    // The release can't be fetched: nothing installed, nothing saved.
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/provisioning")
                .set_json(json!({"type": "MANAGED"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("HTTP 404"),
        "{body}"
    );
    assert!(!setup.provisioner.is_auto_updating(ReleaseChannel::Stable));

    // A release that doesn't match its checksum.
    let binary = script("2026.11.23", "deno-2.9.8");
    setup.releases.publish(&binary);
    setup
        .releases
        .files
        .lock()
        .unwrap()
        .insert(format!("{STABLE}/yt-dlp_linux"), b"tampered".to_vec());
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/provisioning")
                .set_json(json!({"type": "MANAGED"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("SHA-256"),
        "{body}"
    );

    // Malformed bodies never reach the handler.
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/provisioning")
                .set_json(json!({"type": "DOWNLOAD"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    assert_eq!(
        get_youtube_settings(&setup.db).await.unwrap().ytdlp,
        Some(explicit)
    );
}

#[actix_web::test]
async fn requests_need_a_known_profile() {
    let setup = Setup::new("youtube-api-profile").await;
    let state = YoutubeApiState::new(setup.provisioner.clone());
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(state))
            .service(bind_services(web::scope("/youtube"))),
    )
    .await;

    for request in [
        test::TestRequest::get().uri("/youtube/provisioning"),
        test::TestRequest::get()
            .uri("/youtube/status")
            .insert_header(("moosicbox-profile", "no-such-profile")),
    ] {
        let response = test::call_service(&app, request.to_request()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}
