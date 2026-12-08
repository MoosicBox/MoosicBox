//! The `/youtube` endpoints over actix: the status (extractor, provisioning,
//! auth, the stream cache's outdated flag), getting, setting, clearing, and
//! updating the yt-dlp provisioning against a fake release server, and the
//! auth endpoints (cookie upload, modes, browser cookies and detected
//! browsers from the server's machine only, the PO token, sign-out), and the account sync endpoints
//! over a provider on a fake `InnerTube`, with the settings in a sqlite
//! profile database. The "binaries" are shell
//! scripts, so this is Unix only.

#![cfg(unix)]
#![allow(clippy::too_many_lines)]

mod common;

use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use actix_web::{App, http::StatusCode, test, web};
use async_trait::async_trait;
use moosicbox_api_auth::AuthState;
use moosicbox_youtube::{
    api::{YoutubeApiState, bind_services},
    db::{get_youtube_settings, save_youtube_oauth_tokens, save_youtube_settings},
    detect::{BrowserDetector, BrowserDirs},
    extract::{
        ExtractContext, ExtractError, StreamCache, StreamExtractor,
        ytdlp::provision::{
            FetchError, ManagedInstaller, Platform, ReleaseFetcher, YtDlpProvisioner,
            checksum::sha256,
        },
    },
    innertube::auth::Credentials,
    profiles::{ApplyProvisioningError, YoutubeProfiles},
    secrets::SecretKey,
};
use moosicbox_youtube_models::{
    auth::{AuthMode, CookieSource, OAuthTokens},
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
        None,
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
        None,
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
                "signIn": "SECRET",
                "accountClient": null,
                "credentialsEncrypted": false,
                "health": {"state": "OK"},
                // No provider to ask whose account it is
                "account": null,
                "deviceSignIn": null,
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
        None,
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
        get_youtube_settings(&setup.db, None).await.unwrap().ytdlp,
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
    assert_eq!(
        get_youtube_settings(&setup.db, None).await.unwrap().ytdlp,
        None
    );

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
        None,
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
        get_youtube_settings(&setup.db, None).await.unwrap().ytdlp,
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

/// A jar signed in to YouTube.
const SIGNED_IN_JAR: &str = "# Netscape HTTP Cookie File\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tsecret-sapisid\n";

/// A stand-in yt-dlp that exports a signed-in jar for `--cookies-from-browser
/// firefox` (to its `--cookies` file) and fails for other browsers, as yt-dlp
/// does without a URL.
fn browser_script() -> Vec<u8> {
    b"#!/bin/sh\n\
      if [ \"$1\" = \"--version\" ]; then echo 2026.11.23; exit 0; fi\n\
      out=''; browser=''; prev=''\n\
      for arg in \"$@\"; do\n\
        [ \"$prev\" = \"--cookies\" ] && out=\"$arg\"\n\
        [ \"$prev\" = \"--cookies-from-browser\" ] && browser=\"$arg\"\n\
        prev=\"$arg\"\n\
      done\n\
      if [ \"$browser\" != \"firefox\" ]; then\n\
        echo \"ERROR: could not find $browser cookies database\" >&2; exit 1\n\
      fi\n\
      printf '# Netscape HTTP Cookie File\\n.youtube.com\\tTRUE\\t/\\tTRUE\\t1900000000\\tSAPISID\\tsecret-browser\\n' > \"$out\"\n\
      echo 'yt-dlp: error: You must provide at least one URL.' >&2\n\
      exit 2\n"
        .to_vec()
}

#[actix_web::test]
async fn the_auth_endpoints_sign_in_and_out() {
    let setup = Setup::new("youtube-api-auth").await;
    let state = YoutubeApiState::new(setup.provisioner.clone())
        .with_secret_key(Some(SecretKey::from_bytes([7; 32])));

    let (status, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/auth"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "ANONYMOUS");
    // Anonymous profiles sign in with the TV device flow; cookies are
    // uploaded here
    assert_eq!(body["signIn"], "POLL");
    assert_eq!(body["credentialsEncrypted"], true);

    // Upload a cookies.txt
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::post()
                .uri("/youtube/auth/cookies")
                .insert_header(("Content-Type", "text/plain"))
                .set_payload(SIGNED_IN_JAR),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "COOKIES");
    assert_eq!(body["cookies"], "NETSCAPE");
    assert_eq!(body["cookiesActive"], true);
    assert!(!body.to_string().contains("secret"), "{body}");
    // The provider's sign-in (shared through the state) sees it
    let auth = state.auths().get(&setup.profile, &setup.db).await.unwrap();
    assert_eq!(auth.api_auth().state(), AuthState::Authenticated);
    // Stored encrypted
    assert!(
        get_youtube_settings(&setup.db, None)
            .await
            .unwrap_err()
            .to_string()
            .contains("encrypted")
    );

    // The status reports it too
    let (_, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/status"))
        .await;
    assert_eq!(body["auth"]["mode"], "COOKIES");
    assert_eq!(body["auth"]["credentialsEncrypted"], true);

    // Files that don't sign in, aren't jars, or aren't text
    for payload in [
        b".youtube.com\tTRUE\t/\tTRUE\t1900000000\tPREF\tx\n".to_vec(),
        b"not a jar".to_vec(),
        vec![0xff, 0xfe, 0x00],
        vec![b'#'; 256 * 1024 + 1],
    ] {
        let (status, body) = setup
            .call(
                &state,
                test::TestRequest::post()
                    .uri("/youtube/auth/cookies")
                    .set_payload(payload),
            )
            .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::PAYLOAD_TOO_LARGE,
            "{status} {body}"
        );
    }

    // The PO token
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/auth/po-token")
                .set_json(json!({"poToken": "STATIC:secret-token"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["poToken"], "STATIC");
    assert!(!body.to_string().contains("secret-token"));
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/auth/po-token")
                .set_json(json!({"poToken": "STATIC:a;b"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/auth/po-token")
                .set_json(json!({"poToken": null})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["poToken"], "NONE");

    // OAuth: the device flow
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/auth/mode")
                .set_json(json!({"mode": "OAUTH"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["signIn"], "POLL");
    assert_eq!(body["accountClient"], Value::Null);
    assert!(auth.api_auth().as_poll().is_some());

    // Back to the jar, which was kept
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/auth/mode")
                .set_json(json!({"mode": null})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "COOKIES");

    // Browser cookies mode needs a browser
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/auth/mode")
                .set_json(json!({"mode": "BROWSER_COOKIES"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("browser"),
        "{body}"
    );

    // Sign out
    let (status, body) = setup
        .call(&state, test::TestRequest::delete().uri("/youtube/auth"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "ANONYMOUS");
    assert_eq!(body["cookies"], Value::Null);
    assert_eq!(auth.api_auth().state(), AuthState::NotConfigured);
}

#[actix_web::test]
async fn browser_cookies_are_only_set_from_the_servers_machine() {
    let setup = Setup::new("youtube-api-browser").await;
    let path = write_script(setup.dir.path(), "browser-yt-dlp", &browser_script());
    let state =
        YoutubeApiState::new(setup.provisioner.clone()).with_file_layer(Some(YoutubeConfigLayer {
            ytdlp: Some(YtDlpProvisioning::Path { path }),
            ..YoutubeConfigLayer::default()
        }));
    let local: std::net::SocketAddr = "127.0.0.1:50000".parse().unwrap();
    let remote: std::net::SocketAddr = "192.168.1.20:50000".parse().unwrap();
    let put = |browser: &str, peer: Option<std::net::SocketAddr>| {
        let request = test::TestRequest::put()
            .uri("/youtube/auth/browser-cookies")
            .set_json(json!({"browser": browser}));
        match peer {
            Some(peer) => request.peer_addr(peer),
            None => request,
        }
    };

    // From another machine (or an unknown peer): refused
    for peer in [Some(remote), None] {
        let (status, body) = setup.call(&state, put("firefox", peer)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    // Relayed from another machine by the tunnel or a reverse proxy on the
    // server's machine: refused too
    for (name, value) in [
        ("user-agent", "MOOSICBOX_TUNNEL"),
        ("moosicbox-internal-auth", "secret"),
        ("x-forwarded-for", "192.168.1.20"),
        ("x-real-ip", "192.168.1.20"),
        ("forwarded", "for=192.168.1.20"),
    ] {
        let (status, body) = setup
            .call(
                &state,
                put("firefox", Some(local)).insert_header((name, value)),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{name}: {body}");
    }

    // Unsupported, or not readable
    let (status, body) = setup.call(&state, put("netscape", Some(local))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("firefox"),
        "{body}"
    );
    let (status, body) = setup.call(&state, put("chrome", Some(local))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("could not find chrome cookies database"),
        "{body}"
    );
    assert_eq!(
        get_youtube_settings(&setup.db, None).await.unwrap().cookies,
        None
    );

    // From the server's machine: yt-dlp reads the browser
    let (status, body) = setup.call(&state, put("firefox", Some(local))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "BROWSER_COOKIES");
    assert_eq!(body["signIn"], "NONE");
    assert_eq!(body["cookies"], "BROWSER");
    assert_eq!(
        get_youtube_settings(&setup.db, None).await.unwrap().cookies,
        Some(CookieSource::Browser {
            browser: "firefox".parse().unwrap(),
        })
    );
    // InnerTube signs in with the exported jar
    let auth = state.auths().get(&setup.profile, &setup.db).await.unwrap();
    let Credentials::Cookies(jar) = auth.innertube_credentials().await.unwrap() else {
        panic!("not cookies");
    };
    assert!(jar.is_signed_in(1_700_000_000));

    // A server that allows it takes remote requests too
    let open = state.clone().allow_remote_browser_cookies(true);
    let (status, body) = setup.call(&open, put("firefox", Some(remote))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A stand-in yt-dlp reading two browsers: a signed-in Firefox profile,
/// and a Chromium one whose cookies it can't decrypt.
fn detect_script() -> Vec<u8> {
    b"#!/bin/sh\n\
      if [ \"$1\" = \"--version\" ]; then echo 2026.11.23; exit 0; fi\n\
      out=''; browser=''; prev=''\n\
      for arg in \"$@\"; do\n\
        [ \"$prev\" = \"--cookies\" ] && out=\"$arg\"\n\
        [ \"$prev\" = \"--cookies-from-browser\" ] && browser=\"$arg\"\n\
        prev=\"$arg\"\n\
      done\n\
      case \"$browser\" in\n\
        firefox:*)\n\
          echo \"Extracted 3 cookies from firefox\"\n\
          printf '# Netscape HTTP Cookie File\\n.youtube.com\\tTRUE\\t/\\tTRUE\\t1900000000\\tSAPISID\\tsecret-sapisid\\n.youtube.com\\tTRUE\\t/\\tTRUE\\t1900000000\\t__Secure-1PSID\\tsecret-psid\\n.bank.example\\tTRUE\\t/\\tTRUE\\t1900000000\\tsession\\tsecret-bank\\n' > \"$out\" ;;\n\
        chromium:*)\n\
          echo 'WARNING: cannot decrypt v11 cookies: no key found' >&2\n\
          echo \"Extracted 0 cookies from chromium (12 could not be decrypted)\"\n\
          printf '# Netscape HTTP Cookie File\\n' > \"$out\" ;;\n\
        *) echo \"ERROR: could not find $browser cookies database\" >&2; exit 1 ;;\n\
      esac\n\
      echo 'yt-dlp: error: You must provide at least one URL.' >&2\n\
      exit 2\n"
        .to_vec()
}

#[actix_web::test]
async fn detected_browsers_are_listed_and_used_only_from_the_servers_machine() {
    let setup = Setup::new("youtube-api-detect").await;
    let path = write_script(setup.dir.path(), "detect-yt-dlp", &detect_script());
    let home = tempfile::tempdir().unwrap();
    let firefox = home.path().join(".mozilla/firefox/abc.default");
    std::fs::create_dir_all(&firefox).unwrap();
    std::fs::write(firefox.join("cookies.sqlite"), b"").unwrap();
    let chromium = home.path().join(".config/chromium/Default");
    std::fs::create_dir_all(&chromium).unwrap();
    std::fs::write(chromium.join("Cookies"), b"").unwrap();
    let state = YoutubeApiState::new(setup.provisioner.clone())
        .with_file_layer(Some(YoutubeConfigLayer {
            ytdlp: Some(YtDlpProvisioning::Path { path }),
            ..YoutubeConfigLayer::default()
        }))
        .with_browser_detector(
            BrowserDetector::with_provisioner(setup.provisioner.clone())
                .with_dirs(Some(BrowserDirs::linux(home.path())))
                .with_account_lookup(None),
        );
    let local: std::net::SocketAddr = "127.0.0.1:50000".parse().unwrap();
    let remote: std::net::SocketAddr = "192.168.1.20:50000".parse().unwrap();
    let list = |peer: std::net::SocketAddr| {
        test::TestRequest::get()
            .uri("/youtube/auth/detected-browsers")
            .peer_addr(peer)
    };
    let firefox_browser = format!("firefox:{}", firefox.display());
    let open = |browser: &str, peer: std::net::SocketAddr| {
        test::TestRequest::post()
            .uri("/youtube/auth/use-browser")
            .set_json(json!({"browser": browser}))
            .peer_addr(peer)
    };

    // From another machine, or relayed by the tunnel: refused
    let (status, body) = setup.call(&state, list(remote)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("server's own machine"),
        "{body}"
    );
    let (status, _) = setup
        .call(
            &state,
            list(local).insert_header(("user-agent", "MOOSICBOX_TUNNEL")),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = setup.call(&state, open(&firefox_browser, remote)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // From the server's machine: every profile, signed in or not
    let (status, body) = setup.call(&state, list(local)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!([
            {
                "browser": firefox_browser,
                "browserName": "Firefox",
                "profileName": "abc.default",
                "login": {"state": "SIGNED_IN", "account": null},
            },
            {
                "browser": "chromium:Default",
                "browserName": "Chromium",
                "profileName": "Default",
                "login": {
                    "state": "UNREADABLE",
                    "reason": "NO_KEY",
                    "message": "12 of its cookies couldn't be decrypted; cannot decrypt v11 cookies: no key found",
                },
            },
        ])
    );
    assert!(!body.to_string().contains("secret"), "{body}");

    // A profile that isn't signed in can't be used
    let (status, body) = setup.call(&state, open("chromium:Default", local)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        get_youtube_settings(&setup.db, None).await.unwrap().cookies,
        None
    );

    // The signed-in one signs the profile in: yt-dlp reads it each time
    let (status, body) = setup.call(&state, open(&firefox_browser, local)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "BROWSER_COOKIES");
    assert_eq!(body["cookies"], "BROWSER");
    assert_eq!(
        get_youtube_settings(&setup.db, None).await.unwrap().cookies,
        Some(CookieSource::Browser {
            browser: firefox_browser.parse().unwrap(),
        })
    );

    // A server that allows it takes remote requests too
    let open_state = state.clone().allow_remote_browser_cookies(true);
    let (status, body) = setup.call(&open_state, list(remote)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 2);
}

#[actix_web::test]
async fn the_sync_endpoints_sync_the_profiles_account() {
    let setup = Setup::new("youtube-api-sync").await;
    let provider = common::Setup::new().await;
    let apis = moosicbox_youtube::YoutubeVideoApis::new();
    let state = YoutubeApiState::new(setup.provisioner.clone()).with_video_apis(apis.clone());

    // No provider registered for the profile yet.
    let (status, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/sync"))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body["error"].as_str().unwrap().contains("youtube-api-sync"));

    apis.insert(setup.profile.clone(), provider.api.clone());
    assert_eq!(
        state
            .video_apis()
            .get(&setup.profile)
            .map(|x| x.streams().len()),
        Some(0)
    );

    // Anonymous: nothing to sync.
    let (status, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/sync"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"signedIn": false, "intervalSecs": null, "lastSyncedAt": null})
    );
    let (status, body) = setup
        .call(&state, test::TestRequest::post().uri("/youtube/sync"))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    // Signed in, it syncs and reports what it did.
    provider.sign_in().await;
    let (status, body) = setup
        .call(&state, test::TestRequest::post().uri("/youtube/sync"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channels"]["added"], 20);
    assert_eq!(body["playlists"]["failed"], 1);
    let synced_at = body["syncedAt"].as_u64().unwrap();
    let (_, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/sync"))
        .await;
    assert_eq!(body["signedIn"], true);
    assert_eq!(body["lastSyncedAt"], synced_at);

    // YouTube signing the account out mid-sync is 401; failing is 502.
    provider
        .innertube
        .failing
        .lock()
        .unwrap()
        .insert("browse".into(), 401);
    let (status, _) = setup
        .call(&state, test::TestRequest::post().uri("/youtube/sync"))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    provider
        .innertube
        .failing
        .lock()
        .unwrap()
        .insert("browse".into(), 500);
    let (status, _) = setup
        .call(&state, test::TestRequest::post().uri("/youtube/sync"))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);

    // Removing the profile's provider stops its periodic sync.
    provider.api.start_periodic_sync();
    assert!(provider.api.is_syncing_periodically());
    assert!(apis.remove(&setup.profile).is_some());
    assert!(!provider.api.is_syncing_periodically());
    assert!(apis.get(&setup.profile).is_none());
}

#[actix_web::test]
async fn a_profiles_extractor_follows_its_provisioning() {
    use moosicbox_youtube::{
        auth::{AuthOptions, YoutubeAuths, oauth::OAuthClient},
        extract::ytdlp::ProfileYtDlpExtractor,
    };

    let setup = Setup::new("youtube-api-profile-extractor").await;
    let first = write_script(setup.dir.path(), "first", &script("2026.01.01", "deno"));
    let second = write_script(setup.dir.path(), "second", &script("2026.02.02", "deno"));
    let auths = YoutubeAuths::new(AuthOptions::new(OAuthClient::http(
        std::time::Duration::from_secs(1),
    )));
    let auth = auths.get(&setup.profile, &setup.db).await.unwrap();
    let extractor = ProfileYtDlpExtractor::new(auth.clone(), setup.provisioner.clone());
    assert_eq!(extractor.name(), "yt-dlp");

    auth.save_settings(YoutubeConfigLayer {
        ytdlp: Some(YtDlpProvisioning::Path { path: first }),
        ..YoutubeConfigLayer::default()
    })
    .await
    .unwrap();
    let status = extractor.status().await;
    assert!(status.available, "{status:?}");
    assert_eq!(status.version.as_deref(), Some("2026.01.01"));

    // Another binary in the settings is what later runs use.
    auth.save_settings(YoutubeConfigLayer {
        ytdlp: Some(YtDlpProvisioning::Path { path: second }),
        ..YoutubeConfigLayer::default()
    })
    .await
    .unwrap();
    assert_eq!(
        extractor.status().await.version.as_deref(),
        Some("2026.02.02")
    );
    // The stand-in fails extractions, as yt-dlp's own errors would.
    assert!(matches!(
        extractor
            .extract("SkVqJ1SGeL0", &ExtractContext::default())
            .await,
        Err(ExtractError::Failed { .. })
    ));
    assert!(matches!(
        extractor.extract("nope", &ExtractContext::default()).await,
        Err(ExtractError::InvalidVideoId(_))
    ));

    // A binary that isn't there is reported, not a panic.
    auth.save_settings(YoutubeConfigLayer {
        ytdlp: Some(YtDlpProvisioning::Path {
            path: setup.dir.path().join("missing"),
        }),
        ..YoutubeConfigLayer::default()
    })
    .await
    .unwrap();
    let status = extractor.status().await;
    assert!(!status.available);
    assert!(status.error.is_some());
    assert!(matches!(
        extractor
            .extract("SkVqJ1SGeL0", &ExtractContext::default())
            .await,
        Err(ExtractError::NotInstalled { .. } | ExtractError::Spawn(_))
    ));
}

/// A stand-in yt-dlp that prints `version`, and fails every extraction the
/// way an outdated yt-dlp does.
fn outdated_script(version: &str) -> Vec<u8> {
    format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo {version}; exit 0; fi\n\
         echo 'ERROR: [youtube] SkVqJ1SGeL0: nsig extraction failed: You may experience \
         throttling' >&2\nexit 1\n"
    )
    .into_bytes()
}

fn server_profiles(provisioner: &Arc<YtDlpProvisioner>) -> YoutubeProfiles {
    YoutubeProfiles::new(
        YoutubeProfiles::default_options(provisioner)
            .with_secret_key(Some(SecretKey::from_bytes([7; 32]))),
        provisioner.clone(),
    )
}

#[actix_web::test]
async fn the_routes_share_each_profiles_settings_sign_in_and_provider() {
    let setup = Setup::new("youtube-api-profiles").await;
    let path = write_script(
        setup.dir.path(),
        "profile-yt-dlp",
        &outdated_script("2026.11.23"),
    );
    let file = YoutubeConfigLayer {
        ytdlp: Some(YtDlpProvisioning::Path { path: path.clone() }),
        ..YoutubeConfigLayer::default()
    };
    let profiles = server_profiles(&setup.provisioner);
    let state = profiles.api_state();

    let api = profiles
        .add(&setup.profile, &setup.db, Some(file.clone()))
        .await
        .unwrap();
    assert!(api.is_syncing_periodically());
    assert!(profiles.video_apis().get(&setup.profile).is_some());
    assert_eq!(profiles.video_apis().all().len(), 1);

    // The status and provisioning come from the profile's config file
    let (status, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/status"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provisioning"]["program"], path.display().to_string());
    assert_eq!(body["provisioning"]["profileSetting"], Value::Null);
    assert_eq!(body["extractor"]["version"], "2026.11.23");
    assert_eq!(body["extractor"]["outdated"], false);
    assert_eq!(body["auth"]["credentialsEncrypted"], true);
    let (_, body) = setup
        .call(
            &state,
            test::TestRequest::get().uri("/youtube/provisioning"),
        )
        .await;
    assert_eq!(body["provisioning"]["type"], "PATH");

    // The provider's stream cache sees yt-dlp fall behind: the status says so
    assert!(matches!(
        api.streams()
            .resolve("SkVqJ1SGeL0", &ExtractContext::default())
            .await,
        Err(ExtractError::Outdated { .. })
    ));
    let (_, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/status"))
        .await;
    assert_eq!(body["extractor"]["outdated"], true, "{body}");
    assert!(
        body["extractor"]["error"]
            .as_str()
            .unwrap()
            .contains("outdated"),
        "{body}"
    );

    // Picking another yt-dlp forgets it
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::put()
                .uri("/youtube/provisioning")
                .set_json(json!({"type": "SYSTEM"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!api.streams().is_outdated());
    // Clearing it brings the profile's config file back
    let (_, body) = setup
        .call(
            &state,
            test::TestRequest::delete().uri("/youtube/provisioning"),
        )
        .await;
    assert_eq!(body["program"], path.display().to_string());

    // Signing in through the routes signs the provider in
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::post()
                .uri("/youtube/auth/cookies")
                .insert_header(("Content-Type", "text/plain"))
                .set_payload(SIGNED_IN_JAR),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(api.youtube_auth().mode(), AuthMode::Cookies);
    assert_eq!(
        api.youtube_auth().api_auth().state(),
        AuthState::Authenticated
    );
    let (status, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/sync"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["signedIn"], true);

    // Setting the profile up again replaces its provider, stopping the old
    // one's sync; the stored sign-in stays
    let again = profiles
        .add(&setup.profile, &setup.db, Some(file))
        .await
        .unwrap();
    assert!(!api.is_syncing_periodically());
    assert!(again.is_syncing_periodically());
    assert_eq!(again.youtube_auth().mode(), AuthMode::Cookies);
    assert_eq!(profiles.video_apis().all().len(), 1);

    // Removing it stops its sync and forgets it
    assert!(profiles.remove(&setup.profile).await);
    assert!(!again.is_syncing_periodically());
    let (status, _) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/sync"))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!profiles.remove(&setup.profile).await);
}

#[actix_web::test]
async fn provisioning_is_applied_for_every_profile_and_unused_updaters_stop() {
    let setup = Setup::new("youtube-api-apply-a").await;
    let other = Setup::new("youtube-api-apply-b").await;
    let profiles = server_profiles(&setup.provisioner);
    let provisioner = profiles.provisioner().clone();
    let managed = |channel| YoutubeConfigLayer {
        ytdlp: Some(YtDlpProvisioning::managed(channel)),
        ..YoutubeConfigLayer::default()
    };
    let system = YoutubeConfigLayer {
        ytdlp: Some(YtDlpProvisioning::System),
        ..YoutubeConfigLayer::default()
    };

    setup.releases.publish(&outdated_script("2026.11.23"));
    let api = profiles
        .add(
            "youtube-api-apply-a",
            &setup.db,
            Some(managed(ReleaseChannel::Stable)),
        )
        .await
        .unwrap();
    profiles
        .add("youtube-api-apply-b", &other.db, Some(system))
        .await
        .unwrap();
    // An updater left from a setting no profile has any more
    provisioner.start_auto_update(
        ReleaseChannel::Nightly,
        std::time::Duration::from_secs(86_400),
    );

    let applied = profiles.apply_provisioning().await;
    assert_eq!(
        applied
            .applied
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["youtube-api-apply-a", "youtube-api-apply-b"]
    );
    assert!(applied.failed.is_empty(), "{:?}", applied.failed);
    assert_eq!(applied.stopped, [ReleaseChannel::Nightly]);
    assert_eq!(
        provisioner.auto_updating_channels(),
        [ReleaseChannel::Stable]
    );
    let binary = provisioner.installer().binary_path(ReleaseChannel::Stable);
    assert!(binary.is_file());

    // A new binary forgets that the old one fell behind
    assert!(matches!(
        api.streams()
            .resolve("SkVqJ1SGeL0", &ExtractContext::default())
            .await,
        Err(ExtractError::Outdated { .. })
    ));
    assert!(api.streams().is_outdated());
    setup.releases.publish(&outdated_script("2026.12.01"));
    assert!(
        provisioner
            .update(ReleaseChannel::Stable)
            .await
            .unwrap()
            .changed()
    );
    assert!(!api.streams().is_outdated());

    // A profile whose install fails is reported; the others still apply
    let third = Setup::new("youtube-api-apply-c").await;
    profiles
        .add(
            "youtube-api-apply-c",
            &third.db,
            Some(managed(ReleaseChannel::Nightly)),
        )
        .await
        .unwrap();
    let applied = profiles.apply_provisioning().await;
    assert_eq!(applied.applied.len(), 2);
    assert!(matches!(
        applied.failed.get("youtube-api-apply-c"),
        Some(ApplyProvisioningError::Provision(_))
    ));
    assert!(applied.stopped.is_empty());

    // Settings that can't be read keep every updater: they may be that
    // profile's
    profiles.remove("youtube-api-apply-c").await;
    let fourth = Setup::new("youtube-api-apply-d").await;
    profiles
        .add(
            "youtube-api-apply-d",
            &fourth.db,
            Some(YoutubeConfigLayer {
                extract_timeout_secs: Some(0),
                ..YoutubeConfigLayer::default()
            }),
        )
        .await
        .unwrap();
    provisioner.start_auto_update(
        ReleaseChannel::Nightly,
        std::time::Duration::from_secs(86_400),
    );
    let applied = profiles.apply_provisioning().await;
    assert!(matches!(
        applied.failed.get("youtube-api-apply-d"),
        Some(ApplyProvisioningError::Config(_))
    ));
    assert!(applied.stopped.is_empty());
    assert_eq!(
        provisioner.auto_updating_channels(),
        [ReleaseChannel::Stable, ReleaseChannel::Nightly]
    );

    // Once they can, the unused updater stops
    profiles.remove("youtube-api-apply-d").await;
    assert_eq!(
        profiles.apply_provisioning().await.stopped,
        [ReleaseChannel::Nightly]
    );
}

#[test_log::test]
#[serial_test::serial(youtube_env)]
fn the_server_setup_finds_its_secret_key() {
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir
        .path()
        .join(moosicbox_youtube::profiles::SECRET_KEY_FILE);

    // Without the variable, a key file is made and kept
    switchy_env::simulator::remove_var(moosicbox_youtube::secrets::SECRET_KEY_ENV);
    let made = YoutubeProfiles::secret_key(&key_file).unwrap();
    assert!(key_file.is_file());
    assert_eq!(
        YoutubeProfiles::secret_key(&key_file).unwrap().to_hex(),
        made.to_hex()
    );
    let profiles = YoutubeProfiles::for_data_dir(dir.path()).unwrap();
    assert_eq!(
        profiles
            .auths()
            .options()
            .secret_key()
            .map(SecretKey::to_hex),
        Some(made.to_hex())
    );
    assert!(
        profiles
            .provisioner()
            .installer()
            .binary_path(ReleaseChannel::Stable)
            .starts_with(dir.path().join("youtube/yt-dlp"))
    );

    // The variable wins over the file
    let key = "2a".repeat(32);
    switchy_env::simulator::set_var(moosicbox_youtube::secrets::SECRET_KEY_ENV, &key);
    assert_eq!(
        YoutubeProfiles::secret_key(&key_file).unwrap().to_hex(),
        key
    );
    // ... and must be a key
    switchy_env::simulator::set_var(moosicbox_youtube::secrets::SECRET_KEY_ENV, "nope");
    assert!(YoutubeProfiles::secret_key(&key_file).is_err());
    assert!(YoutubeProfiles::for_data_dir(dir.path()).is_err());
    switchy_env::simulator::remove_var(moosicbox_youtube::secrets::SECRET_KEY_ENV);

    // A file that doesn't hold a key is an error
    std::fs::write(&key_file, "nope").unwrap();
    assert!(YoutubeProfiles::secret_key(&key_file).is_err());

    // Without a key, nothing is encrypted
    let plain = YoutubeProfiles::for_data_dir_with_key(dir.path(), None).unwrap();
    assert!(plain.auths().options().secret_key().is_none());
}

/// A stand-in InnerTube endpoint on a local port: every request is answered
/// with the captured search response, and its request line recorded.
fn local_innertube() -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead as _, BufReader, Read as _};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/youtubei/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(vec![]));
    let seen = requests.clone();
    std::thread::spawn(move || {
        let body = common::innertube("search_all").to_string();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            seen.lock().unwrap().push(line.trim().to_string());
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut request_body = vec![0; length];
            reader.read_exact(&mut request_body).unwrap();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (url, requests)
}

#[actix_web::test]
async fn profiles_ask_the_innertube_endpoint_they_are_given() {
    use moosicbox_video_api::VideoApi as _;

    let setup = Setup::new("youtube-api-innertube-url").await;
    let (url, requests) = local_innertube();

    let profiles = server_profiles(&setup.provisioner);
    assert_eq!(profiles.innertube_url(), None, "YouTube's own by default");
    let profiles = profiles.with_innertube_url(url.clone());
    assert_eq!(profiles.innertube_url(), Some(url.as_str()));

    let api = profiles.add(&setup.profile, &setup.db, None).await.unwrap();
    let results = api
        .search("blender open movie", Some(0), Some(5))
        .await
        .unwrap();

    assert!(!results.results.is_empty(), "the captured results");
    let requests = requests.lock().unwrap().clone();
    assert!(
        requests
            .iter()
            .any(|line| line.starts_with("POST /youtubei/v1/search")),
        "{requests:?}"
    );
    profiles.remove(&setup.profile).await;
}

#[::core::prelude::v1::test]
fn the_innertube_endpoint_comes_from_the_environment() {
    let provisioner = Arc::new(YtDlpProvisioner::new(PathBuf::from("/nonexistent")).unwrap());
    let profiles = || server_profiles(&provisioner).with_innertube_url_from_env();
    let env = moosicbox_youtube::profiles::INNERTUBE_URL_ENV;

    switchy_env::simulator::remove_var(env);
    assert_eq!(profiles().innertube_url(), None);

    switchy_env::simulator::set_var(env, " ");
    assert_eq!(profiles().innertube_url(), None, "a blank one is unset");

    switchy_env::simulator::set_var(env, " http://127.0.0.1:9/youtubei/v1 ");
    assert_eq!(
        profiles().innertube_url(),
        Some("http://127.0.0.1:9/youtubei/v1")
    );
    switchy_env::simulator::remove_var(env);
}

#[::core::prelude::v1::test]
fn the_thumbnail_place_comes_from_the_environment() {
    let provisioner = Arc::new(YtDlpProvisioner::new(PathBuf::from("/nonexistent")).unwrap());
    let profiles = || server_profiles(&provisioner).with_thumbnail_url_from_env();
    let env = moosicbox_youtube::profiles::THUMBNAIL_URL_ENV;

    switchy_env::simulator::remove_var(env);
    assert_eq!(profiles().thumbnail_url(), None);

    switchy_env::simulator::set_var(env, " ");
    assert_eq!(profiles().thumbnail_url(), None, "a blank one is unset");

    switchy_env::simulator::set_var(env, " http://127.0.0.1:9/img/i.ytimg.com ");
    assert_eq!(
        profiles().thumbnail_url(),
        Some("http://127.0.0.1:9/img/i.ytimg.com")
    );
    switchy_env::simulator::remove_var(env);
}

#[actix_web::test]
async fn profiles_find_video_thumbnails_where_they_are_told() {
    use moosicbox_video_api::VideoApi as _;
    use moosicbox_video_models::VideoArtworkKind;

    let setup = Setup::new("youtube-api-thumbnail-url").await;
    let profiles = server_profiles(&setup.provisioner).with_thumbnail_url("http://127.0.0.1:9/t");
    assert_eq!(profiles.thumbnail_url(), Some("http://127.0.0.1:9/t"));

    let api = profiles.add(&setup.profile, &setup.db, None).await.unwrap();
    let thumbnails = api
        .artwork(
            VideoArtworkKind::Video,
            &moosicbox_music_models::id::Id::String("abcdefghijk".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        thumbnails[0].url,
        "http://127.0.0.1:9/t/vi/abcdefghijk/mqdefault.jpg"
    );
    profiles.remove(&setup.profile).await;
}

/// A stand-in YouTube on a local port for the sign-in: the account menu
/// answers signed in as the fixture's account to a jar whose `SAPISID` is
/// `signed-in`, signed out to any other; the OAuth device flow hands out a
/// code and keeps waiting for approval. Records each request's path.
fn local_sign_in_youtube() -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead as _, BufReader, Read as _};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(vec![]));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            seen.lock().unwrap().push(path.clone());
            let mut length = 0;
            let mut signed_in = false;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                    if name.eq_ignore_ascii_case("cookie") {
                        signed_in = value.contains("SAPISID=signed-in");
                    }
                }
            }
            let mut request_body = vec![0; length];
            reader.read_exact(&mut request_body).unwrap();
            let (status, body) = match path.split('?').next().unwrap_or_default() {
                "/youtubei/v1/account/account_menu" if signed_in => {
                    ("200 OK", common::innertube("account_menu_signed_in").to_string())
                }
                "/youtubei/v1/account/account_menu" => {
                    ("200 OK", common::innertube("account_menu_anonymous").to_string())
                }
                "/o/oauth2/device/code" => (
                    "200 OK",
                    r#"{"device_code":"secret-device","user_code":"ABC-DEF-GHIJ","expires_in":1800,"interval":5,"verification_url":"https://www.google.com/device"}"#
                        .to_string(),
                ),
                "/o/oauth2/token" => (
                    "428 Precondition Required",
                    r#"{"error":"authorization_pending"}"#.to_string(),
                ),
                _ => ("404 Not Found", "{}".to_string()),
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (url, requests)
}

/// A jar signed in to YouTube whose `SAPISID` is `sapisid`.
fn jar_with_sapisid(sapisid: &str) -> String {
    format!(
        "# Netscape HTTP Cookie File\n\
         .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\t{sapisid}\n\
         .youtube.com\tTRUE\t/\tTRUE\t1900000000\t__Secure-3PSID\tpsid\n"
    )
}

#[actix_web::test]
async fn the_auth_state_names_the_account_and_the_phone_sign_in() {
    use moosicbox_youtube::auth::{AuthOptions, oauth::OAuthClient};

    let setup = Setup::new("youtube-api-account").await;
    let (url, requests) = local_sign_in_youtube();
    let profiles = YoutubeProfiles::new(
        AuthOptions::new(
            OAuthClient::http(std::time::Duration::from_secs(5))
                .with_base_url(format!("{url}/o/oauth2")),
        ),
        setup.provisioner.clone(),
    )
    .with_innertube_url(format!("{url}/youtubei/v1"));
    let state = profiles.api_state();
    profiles.add(&setup.profile, &setup.db, None).await.unwrap();
    let account_menus = || {
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.contains("account_menu"))
            .count()
    };

    // Anonymous: nobody to look up
    let (status, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/auth"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"], Value::Null);
    assert_eq!(body["deviceSignIn"], Value::Null);
    assert_eq!(account_menus(), 0);

    // Signed in: the account menu names the account, asked once
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::post()
                .uri("/youtube/auth/cookies")
                .set_payload(jar_with_sapisid("signed-in")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["name"], "MoosicBox Test");
    assert_eq!(body["account"]["handle"], "@moosicboxtest");
    assert_eq!(
        body["account"]["photoUrl"],
        "https://yt3.ggpht.com/example-avatar=s88-c-k-c0x00ffffff-no-rj"
    );
    for uri in ["/youtube/auth", "/youtube/status"] {
        let (status, body) = setup.call(&state, test::TestRequest::get().uri(uri)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let auth = if uri.ends_with("status") {
            &body["auth"]
        } else {
            &body
        };
        assert_eq!(auth["account"]["name"], "MoosicBox Test", "{uri}");
        assert_eq!(auth["health"]["state"], "OK", "{uri}");
    }
    assert_eq!(account_menus(), 1);

    // A phone sign-in waits for approval with the code, the cookies still
    // signed in meanwhile
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::post().uri("/youtube/auth/device"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["deviceSignIn"],
        json!({
            "state": "WAITING",
            "url": "https://www.google.com/device?user_code=ABC-DEF-GHIJ",
            "userCode": "ABC-DEF-GHIJ",
        })
    );
    assert_eq!(body["mode"], "COOKIES");
    let (_, body) = setup
        .call(&state, test::TestRequest::get().uri("/youtube/auth"))
        .await;
    assert_eq!(body["deviceSignIn"]["state"], "WAITING");
    assert!(!body.to_string().contains("secret-device"), "{body}");

    // A session YouTube no longer accepts: no account, and it needs a
    // reconnect
    let (status, body) = setup
        .call(
            &state,
            test::TestRequest::post()
                .uri("/youtube/auth/cookies")
                .set_payload(jar_with_sapisid("revoked")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"], Value::Null);
    assert_eq!(
        body["health"]["state"], "NEEDS_RECONNECT",
        "the account menu answered signed out: {body}"
    );
    assert_eq!(body["health"]["reason"], "SIGNED_OUT");
    assert_eq!(account_menus(), 2);

    profiles.remove(&setup.profile).await;
}

#[::core::prelude::v1::test]
fn the_oauth_endpoints_come_from_the_environment() {
    let provisioner = Arc::new(YtDlpProvisioner::new(PathBuf::from("/nonexistent")).unwrap());
    let env = moosicbox_youtube::profiles::OAUTH_URL_ENV;
    let base_url = || {
        YoutubeProfiles::default_options(&provisioner)
            .oauth()
            .config()
            .base_url
            .clone()
    };

    switchy_env::simulator::remove_var(env);
    assert_eq!(base_url(), moosicbox_youtube::auth::oauth::DEFAULT_BASE_URL);

    switchy_env::simulator::set_var(env, " ");
    assert_eq!(
        base_url(),
        moosicbox_youtube::auth::oauth::DEFAULT_BASE_URL,
        "a blank one is unset"
    );

    switchy_env::simulator::set_var(env, " http://127.0.0.1:9/o/oauth2 ");
    assert_eq!(base_url(), "http://127.0.0.1:9/o/oauth2");
    switchy_env::simulator::remove_var(env);
}
