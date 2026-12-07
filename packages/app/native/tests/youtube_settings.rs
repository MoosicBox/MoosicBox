//! The app's `YouTube` settings section against a server that answers the
//! `/youtube` endpoints like `moosicbox_youtube`'s routes: the section loads
//! the provider's state, and its forms reach the endpoints with what they
//! ask for, answering with the section again (and the banner asking to sign
//! in again). The phone sign-in starts, waits with its QR code, and ends
//! signed in, expired, or failed; the banner follows the server's health.
#![cfg(feature = "youtube")]

use std::sync::{LazyLock, Mutex};

use actix_web::{HttpRequest, HttpResponse, web};
use hyperchad::router::RouteRequest;
use moosicbox_app_models::Connection;
use moosicbox_youtube_models::{
    auth::{AuthMode, PoTokenConfig},
    detect::{BrowserLogin, DetectedBrowser, UnreadableReason},
    extract::ExtractorStatus,
    health::{AuthHealth, AuthHealthEvent, ReconnectReason},
    innertube::YoutubeAccount,
    status::{
        AuthStatus, DeviceSignIn, OAuthStatus, PoTokenKind, ProvisioningStatus, SetAuthModeRequest,
        SetBrowserCookiesRequest, SetPoTokenRequest, YoutubeStatus,
    },
    sync::{SyncCounts, SyncReport, SyncStatus},
    ytdlp::{ManagedInstall, ReleaseChannel, UpdateOutcome, YtDlpProvisioning},
};
use switchy::http::models::Method;

const PROFILE: &str = "master";

/// What the server was asked, in order: `METHOD path body`.
static REQUESTS: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Mutex::default);

/// The phone sign-in the server reports.
static DEVICE: Mutex<Option<DeviceSignIn>> = Mutex::new(None);

/// The sign-in's health the server reports.
static HEALTH: Mutex<AuthHealth> = Mutex::new(AuthHealth::Ok);

/// The verification URL the server's phone sign-in hands out.
const DEVICE_URL: &str = "https://www.google.com/device?user_code=ABC-DEF-GHIJ";

/// The auth mode the server is in.
static MODE: LazyLock<Mutex<AuthMode>> = LazyLock::new(|| Mutex::new(AuthMode::Anonymous));

/// The browsers the server finds on its computer: `None` while it's on
/// another computer (it refuses to list them).
static SERVER_BROWSERS: Mutex<Option<Vec<DetectedBrowser>>> = Mutex::new(None);

/// The status the server answers a request for its browsers with instead,
/// when set: `404` like a server from before browser detection, `500` when
/// it fails.
static SERVER_BROWSERS_STATUS: Mutex<Option<u16>> = Mutex::new(None);

/// What the host's file picker does: `None` while there's no file picker,
/// else the file the user picks (`None` when they cancel).
static PICKER: Mutex<Option<Option<String>>> = Mutex::new(None);

/// The host the app runs in: its file picker does what [`PICKER`] says.
struct TestHost;

impl moosicbox_app_native::host::Host for TestHost {
    fn can_pick_folders(&self) -> bool {
        false
    }

    fn pick_folder<'a>(
        &'a self,
        _title: &'a str,
    ) -> moosicbox_app_native::host::HostFuture<'a, Option<String>> {
        Box::pin(async { None })
    }

    fn can_pick_files(&self) -> bool {
        PICKER.lock().unwrap().is_some()
    }

    fn pick_file<'a>(
        &'a self,
        _title: &'a str,
        extensions: &'a [&'a str],
    ) -> moosicbox_app_native::host::HostFuture<'a, Option<String>> {
        assert_eq!(extensions, ["txt"]);
        let picked = PICKER.lock().unwrap().clone().flatten();
        Box::pin(async move { picked })
    }

    fn discovered_servers(
        &self,
    ) -> moosicbox_app_native::host::HostFuture<'_, Vec<moosicbox_app_native::host::DiscoveredServer>>
    {
        Box::pin(async { vec![] })
    }
}

fn record(req: &HttpRequest, body: &[u8]) {
    REQUESTS.lock().unwrap().push(format!(
        "{} {} {}",
        req.method(),
        req.path(),
        String::from_utf8_lossy(body)
    ));
}

fn requests() -> Vec<String> {
    std::mem::take(&mut *REQUESTS.lock().unwrap())
}

fn managed() -> YtDlpProvisioning {
    YtDlpProvisioning::managed(ReleaseChannel::Stable)
}

fn install() -> ManagedInstall {
    ManagedInstall {
        channel: ReleaseChannel::Stable,
        asset: "yt-dlp_linux".to_string(),
        sha256: "00".to_string(),
        version: Some("2026.12.01".to_string()),
        installed_at: 1_796_000_000,
        last_checked: 1_796_000_000,
    }
}

fn status() -> YoutubeStatus {
    let mode = *MODE.lock().unwrap();
    YoutubeStatus {
        extractor: ExtractorStatus {
            name: "yt-dlp".to_string(),
            available: true,
            version: Some("2026.11.23".to_string()),
            outdated: false,
            js_runtimes: Some(vec!["deno-2.5.6".to_string()]),
            error: None,
        },
        provisioning: ProvisioningStatus {
            provisioning: managed(),
            profile_setting: Some(managed()),
            program: "/data/youtube/yt-dlp/stable/yt-dlp".to_string(),
            managed: Some(install()),
            auto_updating: true,
        },
        auth: AuthStatus {
            mode,
            cookies: None,
            cookies_active: mode.uses_cookies(),
            oauth: (mode == AuthMode::OAuth).then_some(OAuthStatus {
                expires_at: None,
                expired: false,
                refreshable: true,
            }),
            po_token: PoTokenKind::None,
            sign_in: mode.sign_in_method(),
            account_client: None,
            credentials_encrypted: true,
            health: *HEALTH.lock().unwrap(),
            account: (mode != AuthMode::Anonymous).then(|| YoutubeAccount {
                name: Some("Me Myself".to_string()),
                handle: Some("@me".to_string()),
                photo_url: None,
            }),
            device_sign_in: DEVICE.lock().unwrap().clone(),
        },
    }
}

/// A route the server answers with [`PROBE_BODY`], so the tests can tell
/// that the app's HTTP client really reaches it (see `video_pages.rs`).
const PROBE_PATH: &str = "/youtube-settings-probe";
const PROBE_BODY: &str = "youtube settings server";

/// The server's `/youtube` endpoints and its media sources.
static SERVER: LazyLock<String> = LazyLock::new(|| {
    let (address_tx, address_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        actix_web::rt::System::new().block_on(async move {
            let server = actix_web::HttpServer::new(|| {
                actix_web::App::new()
                    .route(
                        PROBE_PATH,
                        web::get().to(|| async { HttpResponse::Ok().body(PROBE_BODY) }),
                    )
                    .route(
                        "/media-api",
                        web::get().to(|| async {
                            HttpResponse::Ok().json(serde_json::json!({
                                "items": [{
                                    "id": "Youtube",
                                    "name": "YouTube",
                                    "kinds": ["VIDEO"],
                                    "loggedIn": false,
                                    "authState": {"type": "AUTHENTICATION_REQUIRED"},
                                    "supportsScan": false,
                                    "scanEnabled": false,
                                    "authMethod": null,
                                    "settings": [],
                                }],
                                "offset": 0,
                                "limit": 100,
                                "total": 1,
                                "hasMore": false,
                            }))
                        }),
                    )
                    .route(
                        "/youtube/status",
                        web::get().to(|| async { HttpResponse::Ok().json(status()) }),
                    )
                    .route(
                        "/youtube/sync",
                        web::get().to(|| async {
                            HttpResponse::Ok().json(SyncStatus {
                                signed_in: *MODE.lock().unwrap() != AuthMode::Anonymous,
                                interval_secs: Some(3600),
                                last_synced_at: None,
                            })
                        }),
                    )
                    .route(
                        "/youtube/auth/mode",
                        web::put().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            let request: SetAuthModeRequest =
                                serde_json::from_slice(&body).unwrap();
                            if request.mode == Some(AuthMode::Cookies) {
                                return HttpResponse::BadRequest()
                                    .body("Cookies mode needs cookies: paste a cookies.txt first");
                            }
                            *MODE.lock().unwrap() = request.mode.unwrap_or_default();
                            HttpResponse::Ok().json(status().auth)
                        }),
                    )
                    .route(
                        "/youtube/auth",
                        web::get().to(|| async { HttpResponse::Ok().json(status().auth) }),
                    )
                    .route(
                        "/youtube/auth",
                        web::delete().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            *MODE.lock().unwrap() = AuthMode::Anonymous;
                            HttpResponse::Ok().json(status().auth)
                        }),
                    )
                    .route(
                        "/youtube/auth/device",
                        web::post().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            *DEVICE.lock().unwrap() = Some(DeviceSignIn::waiting(DEVICE_URL));
                            HttpResponse::Ok().json(status().auth)
                        }),
                    )
                    .route(
                        "/youtube/auth/po-token",
                        web::put().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            HttpResponse::Ok().json(status().auth)
                        }),
                    )
                    .route(
                        "/youtube/auth/cookies",
                        web::post().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            assert_eq!(
                                req.headers()
                                    .get("content-type")
                                    .and_then(|x| x.to_str().ok()),
                                Some("text/plain")
                            );
                            if !body.starts_with(b"# Netscape HTTP Cookie File") {
                                return HttpResponse::BadRequest().body("That isn't a cookies.txt");
                            }
                            *MODE.lock().unwrap() = AuthMode::Cookies;
                            HttpResponse::Ok().json(status().auth)
                        }),
                    )
                    .route(
                        "/youtube/auth/browser-cookies",
                        web::put().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            HttpResponse::Forbidden()
                                .body("Browser cookies can only be set from the server's machine")
                        }),
                    )
                    .route(
                        "/youtube/auth/detected-browsers",
                        web::get().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            if let Some(status) = *SERVER_BROWSERS_STATUS.lock().unwrap() {
                                return HttpResponse::build(
                                    actix_web::http::StatusCode::from_u16(status).unwrap(),
                                )
                                .body("The server couldn't read its browsers");
                            }
                            SERVER_BROWSERS.lock().unwrap().clone().map_or_else(
                                || {
                                    HttpResponse::Forbidden().json(serde_json::json!({
                                        "error": "The server's browsers can only be listed or used from the server's own machine",
                                    }))
                                },
                                |browsers| HttpResponse::Ok().json(browsers),
                            )
                        }),
                    )
                    .route(
                        "/youtube/auth/use-browser",
                        web::post().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            let request: SetBrowserCookiesRequest =
                                serde_json::from_slice(&body).unwrap();
                            if request.browser.browser != "firefox" {
                                return HttpResponse::BadRequest()
                                    .body("The cookies don't sign in to YouTube");
                            }
                            *MODE.lock().unwrap() = AuthMode::BrowserCookies;
                            HttpResponse::Ok().json(status().auth)
                        }),
                    )
                    .route(
                        "/youtube/provisioning",
                        web::put().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            HttpResponse::Ok().json(status().provisioning)
                        }),
                    )
                    .route(
                        "/youtube/provisioning",
                        web::delete().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            HttpResponse::Ok().json(status().provisioning)
                        }),
                    )
                    .route(
                        "/youtube/provisioning/update",
                        web::post().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            HttpResponse::Ok().json(UpdateOutcome::Updated {
                                previous: Some("2026.11.23".to_string()),
                                install: install(),
                            })
                        }),
                    )
                    .route(
                        "/youtube/sync",
                        web::post().to(|req: HttpRequest, body: web::Bytes| async move {
                            record(&req, &body);
                            let counts = |added| SyncCounts {
                                seen: 5,
                                added,
                                removed: 0,
                                failed: 0,
                            };
                            HttpResponse::Ok().json(SyncReport {
                                videos: counts(2),
                                channels: counts(1),
                                playlists: counts(0),
                                synced_at: 1_796_652_300,
                            })
                        }),
                    )
            })
            .workers(2)
            .bind(("127.0.0.1", 0))
            .unwrap();
            address_tx.send(server.addrs()[0]).unwrap();
            server.run().await.unwrap();
        });
    });
    format!("http://{}", address_rx.recv().unwrap())
});

/// The app, connected to the server. Set up once for every test.
static ROUTER: LazyLock<hyperchad::router::Router> = LazyLock::new(|| {
    let endpoint = SERVER.clone();
    moosicbox_app_native::register_api_sources();
    let runtime = switchy::unsync::runtime::Builder::new().build().unwrap();
    runtime.block_on(async {
        let body = switchy::http::Client::new()
            .get(&format!("{endpoint}{PROBE_PATH}"))
            .send()
            .await
            .expect("the probe request failed")
            .text()
            .await
            .expect("the probe response has no text");
        assert_eq!(
            body, PROBE_BODY,
            "the app's HTTP client didn't reach the test server: `switchy_http` is probably \
             built with its `simulator` feature. Run this test on its own: \
             `cargo test -p moosicbox_app_native --test youtube_settings`"
        );
        let state = moosicbox_app_state::AppState::new()
            .with_persistence_in_memory()
            .await
            .unwrap();
        state
            .set_current_connection(&Connection {
                name: "YouTube settings".into(),
                api_url: endpoint.clone(),
                profile: None,
                token: None,
            })
            .await
            .unwrap();
        *state.api_url.write().await = Some(endpoint.clone());
        *state.connection_status.write().await = moosicbox_app_models::ConnectionStatus::Ready;
        *state.profile.write().await = Some(PROFILE.into());
        moosicbox_app_native::STATE_LOCK.set(state).unwrap();
    });
    moosicbox_app_native::host::set_host(TestHost);
    #[cfg(all(unix, feature = "youtube-detect"))]
    local_browsers::set_up();
    moosicbox_app_native::init()
});

/// The runtime every test runs on, one at a time (the tests share the
/// server's state).
static RUNTIME: LazyLock<Mutex<switchy::unsync::runtime::Runtime>> =
    LazyLock::new(|| Mutex::new(switchy::unsync::runtime::Builder::new().build().unwrap()));

fn run<F: Future<Output = ()>>(test: impl FnOnce(&'static hyperchad::router::Router) -> F) {
    let router = &*ROUTER;
    let runtime = RUNTIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *MODE.lock().unwrap() = AuthMode::Anonymous;
    *PICKER.lock().unwrap() = None;
    *SERVER_BROWSERS.lock().unwrap() = None;
    *SERVER_BROWSERS_STATUS.lock().unwrap() = None;
    *DEVICE.lock().unwrap() = None;
    *HEALTH.lock().unwrap() = AuthHealth::Ok;
    requests();
    runtime.block_on(test(router));
}

/// Sends `method` `path` with the form `fields`, answering with what the
/// app renders.
async fn send(
    router: &hyperchad::router::Router,
    method: Method,
    path: &str,
    fields: &[(&str, &str)],
) -> String {
    let mut request = RouteRequest::from_path(path, Default::default());
    request.method = method;
    if !fields.is_empty() {
        request.headers.insert(
            "content-type".into(),
            "application/x-www-form-urlencoded".into(),
        );
        let body = fields
            .iter()
            .map(|(name, value)| {
                format!(
                    "{name}={}",
                    moosicbox_app_native_ui::albums::encode_query_value(value)
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        request.body = Some(std::sync::Arc::new(body.into()));
    }
    let content = router.navigate(request).await.unwrap().unwrap();
    html(content)
}

/// What `content` renders, as HTML: its primary content, then its fragments.
fn html(content: hyperchad::renderer::Content) -> String {
    let hyperchad::renderer::Content::View(view) = content else {
        panic!("expected a view, got {content:?}");
    };
    view.primary
        .iter()
        .chain(view.fragments.iter().map(|fragment| &fragment.container))
        .map(ToString::to_string)
        .collect()
}

async fn post(router: &hyperchad::router::Router, path: &str, fields: &[(&str, &str)]) -> String {
    send(router, Method::Post, path, fields).await
}

#[test]
fn the_section_shows_yt_dlp_the_sign_in_and_the_sync() {
    run(|router| async move {
        let section = send(router, Method::Get, "/settings/youtube", &[]).await;

        assert!(section.contains("settings-youtube-provider"), "{section}");
        assert!(section.contains("yt-dlp 2026.11.23"), "{section}");
        assert!(section.contains("Downloaded by MoosicBox"), "{section}");
        assert!(section.contains("Update now"), "{section}");
        assert!(section.contains("Signed in with: Anonymous"), "{section}");
        assert!(section.contains("Account sync"), "{section}");
        // Anonymous has no account to sync
        assert!(!section.contains("Sync now"), "{section}");
        assert!(requests().is_empty(), "loading changes nothing");
    });
}

#[test]
fn changing_the_auth_mode_answers_with_the_section() {
    run(|router| async move {
        let answer = post(router, "/settings/youtube/auth-mode", &[("mode", "OAUTH")]).await;

        assert_eq!(requests(), [r#"PUT /youtube/auth/mode {"mode":"OAUTH"}"#]);
        assert_eq!(*MODE.lock().unwrap(), AuthMode::OAuth);
        // YouTube's section (its sign-in is there), and the banner's slot
        assert!(
            !answer.contains("settings-music-api-settings-section"),
            "{answer}"
        );
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert!(answer.contains("youtube-reconnect-banner"), "{answer}");
        assert!(
            answer.contains("Signed in with: Sign in with your phone"),
            "{answer}"
        );

        // "Default" clears the profile's own mode
        post(router, "/settings/youtube/auth-mode", &[("mode", "")]).await;
        assert_eq!(requests(), [r#"PUT /youtube/auth/mode {"mode":null}"#]);
    });
}

#[test]
fn the_music_services_show_youtubes_section_under_its_own() {
    run(|router| async move {
        let services = send(router, Method::Get, "/settings/music-api-settings", &[]).await;
        assert!(services.contains("settings-youtube-provider"), "{services}");
        assert!(services.contains("yt-dlp 2026.11.23"), "{services}");
    });
}

#[test]
fn a_refused_sign_in_says_why_in_the_section() {
    run(|router| async move {
        let answer = post(
            router,
            "/settings/youtube/auth-mode",
            &[("mode", "COOKIES")],
        )
        .await;
        assert!(
            answer.contains("Cookies mode needs cookies: paste a cookies.txt first"),
            "{answer}"
        );
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert_eq!(*MODE.lock().unwrap(), AuthMode::Anonymous);

        let answer = post(
            router,
            "/settings/youtube/browser-cookies",
            &[("browser", "firefox")],
        )
        .await;
        assert_eq!(
            requests(),
            [
                r#"PUT /youtube/auth/mode {"mode":"COOKIES"}"#,
                r#"PUT /youtube/auth/browser-cookies {"browser":"firefox"}"#,
            ]
        );
        assert!(
            answer.contains("only be set from the server's machine"),
            "{answer}"
        );
    });
}

#[test]
fn an_invalid_form_is_refused_without_asking_the_server() {
    run(|router| async move {
        let answer = post(
            router,
            "/settings/youtube/auth-mode",
            &[("mode", "PASSWORD")],
        )
        .await;
        assert!(answer.contains("Choose an auth mode"), "{answer}");

        let answer = post(router, "/settings/youtube/po-token", &[("kind", "STATIC")]).await;
        assert!(answer.contains("Enter a token"), "{answer}");

        let answer = post(
            router,
            "/settings/youtube/provisioning",
            &[("kind", "PATH"), ("path", " ")],
        )
        .await;
        assert!(answer.contains("Enter a path"), "{answer}");

        assert!(requests().is_empty());
    });
}

#[test]
fn the_po_token_is_set_and_cleared() {
    run(|router| async move {
        let answer = post(
            router,
            "/settings/youtube/po-token",
            &[("kind", "PROVIDER_URL"), ("value", "http://127.0.0.1:4416")],
        )
        .await;
        assert!(answer.contains("Saved the PO token setting"), "{answer}");

        post(router, "/settings/youtube/po-token", &[("kind", "")]).await;

        let sent = requests()
            .into_iter()
            .map(|request| {
                let body = request.splitn(3, ' ').nth(2).unwrap().to_string();
                serde_json::from_str::<SetPoTokenRequest>(&body)
                    .unwrap()
                    .po_token
            })
            .collect::<Vec<_>>();
        assert_eq!(
            sent,
            [
                Some(PoTokenConfig::ProviderUrl(
                    "http://127.0.0.1:4416".parse().unwrap()
                )),
                None,
            ]
        );
    });
}

#[test]
fn where_yt_dlp_comes_from_is_set_cleared_and_updated() {
    run(|router| async move {
        let answer = post(
            router,
            "/settings/youtube/provisioning",
            &[
                ("kind", "MANAGED"),
                ("channel", "NIGHTLY"),
                ("autoUpdate", "false"),
                ("path", ""),
            ],
        )
        .await;
        assert!(answer.contains("Saved where yt-dlp comes from"), "{answer}");
        post(router, "/settings/youtube/provisioning", &[("kind", "")]).await;
        let answer = post(router, "/settings/youtube/provisioning/update", &[]).await;
        assert!(
            answer.contains("Updated yt-dlp from 2026.11.23 to 2026.12.01"),
            "{answer}"
        );

        let requests = requests();
        assert_eq!(requests.len(), 3, "{requests:?}");
        let set: YtDlpProvisioning = serde_json::from_str(
            requests[0]
                .strip_prefix("PUT /youtube/provisioning ")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            set,
            YtDlpProvisioning::Managed {
                channel: ReleaseChannel::Nightly,
                auto_update: false,
                update_interval: moosicbox_youtube_models::ytdlp::DEFAULT_UPDATE_INTERVAL,
            }
        );
        assert_eq!(requests[1], "DELETE /youtube/provisioning ");
        assert_eq!(requests[2], "POST /youtube/provisioning/update ");
    });
}

#[test]
fn a_signed_in_account_syncs_now() {
    run(|router| async move {
        *MODE.lock().unwrap() = AuthMode::Cookies;
        let section = send(router, Method::Get, "/settings/youtube", &[]).await;
        assert!(section.contains("Sync now"), "{section}");
        assert!(section.contains("Syncs every hour"), "{section}");

        let answer = post(router, "/settings/youtube/sync", &[]).await;
        assert!(
            answer.contains("Synced 2 new videos, 1 new channel and no new playlists"),
            "{answer}"
        );
        assert_eq!(requests(), ["POST /youtube/sync "]);
    });
}

#[test]
fn a_pasted_cookies_txt_signs_in() {
    run(|router| async move {
        const COOKIES: &str =
            "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc";

        // Pasting works without a file picker
        let section = send(router, Method::Get, "/settings/youtube", &[]).await;
        assert!(section.contains("/settings/youtube/cookies\""), "{section}");

        // Nothing pasted: refused without asking the server
        let answer = post(router, "/settings/youtube/cookies", &[("cookies", " ")]).await;
        assert!(answer.contains("a cookies.txt"), "{answer}");
        assert!(requests().is_empty());

        // The server refusing it says why, still anonymous
        let answer = post(
            router,
            "/settings/youtube/cookies",
            &[("cookies", "not cookies")],
        )
        .await;
        assert_eq!(requests(), ["POST /youtube/auth/cookies not cookies"]);
        assert!(answer.contains("That isn't a cookies.txt"), "{answer}");
        assert_eq!(*MODE.lock().unwrap(), AuthMode::Anonymous);

        let answer = post(router, "/settings/youtube/cookies", &[("cookies", COOKIES)]).await;
        assert_eq!(
            requests(),
            [format!("POST /youtube/auth/cookies {COOKIES}")]
        );
        assert_eq!(*MODE.lock().unwrap(), AuthMode::Cookies);
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert!(answer.contains("Signed in with a cookies.txt"), "{answer}");
        assert!(answer.contains("Me Myself"), "{answer}");
        *MODE.lock().unwrap() = AuthMode::Anonymous;
    });
}

#[test]
fn without_a_file_picker_an_upload_changes_nothing() {
    run(|router| async move {
        // The host has no file picker, so there's no file to pick
        let section = send(router, Method::Get, "/settings/youtube", &[]).await;
        assert!(!section.contains("Upload cookies.txt"), "{section}");
        let answer = post(router, "/settings/youtube/cookies-file", &[]).await;
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert!(requests().is_empty());
    });
}

/// A file named `name` in a directory of this test run's, holding
/// `contents`, answering its path.
fn cookies_file(name: &str, contents: &str) -> String {
    let dir = std::env::temp_dir().join(format!("youtube-settings-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    path.to_str().unwrap().to_string()
}

#[test]
fn an_uploaded_cookies_txt_signs_in() {
    run(|router| async move {
        const COOKIES: &str =
            "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n";
        let path = cookies_file("cookies.txt", COOKIES);
        *PICKER.lock().unwrap() = Some(Some(path));

        let section = send(router, Method::Get, "/settings/youtube", &[]).await;
        assert!(section.contains("Upload cookies.txt"), "{section}");

        let answer = post(router, "/settings/youtube/cookies-file", &[]).await;
        assert_eq!(
            requests(),
            [format!("POST /youtube/auth/cookies {COOKIES}")]
        );
        assert_eq!(*MODE.lock().unwrap(), AuthMode::Cookies);
        // Signed in: the section shows the account
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert!(answer.contains("Signed in with a cookies.txt"), "{answer}");
    });
}

#[test]
fn an_upload_that_fails_says_why_in_the_section() {
    run(|router| async move {
        // Cancelling the picker asks nothing
        *PICKER.lock().unwrap() = Some(None);
        let answer = post(router, "/settings/youtube/cookies-file", &[]).await;
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert!(requests().is_empty());

        // A file that can't be read isn't sent
        let missing = cookies_file("gone.txt", "");
        std::fs::remove_file(&missing).unwrap();
        *PICKER.lock().unwrap() = Some(Some(missing.clone()));
        let answer = post(router, "/settings/youtube/cookies-file", &[]).await;
        assert!(
            answer.contains(&format!("Couldn't read {missing}")),
            "{answer}"
        );
        assert!(requests().is_empty());

        // The server refusing it says why, still anonymous
        *PICKER.lock().unwrap() = Some(Some(cookies_file("notes.txt", "not cookies")));
        let answer = post(router, "/settings/youtube/cookies-file", &[]).await;
        assert_eq!(requests(), ["POST /youtube/auth/cookies not cookies"]);
        assert!(answer.contains("That isn't a cookies.txt"), "{answer}");
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert_eq!(*MODE.lock().unwrap(), AuthMode::Anonymous);
    });
}

fn detected(browser: &str, name: &str, profile: &str, login: BrowserLogin) -> DetectedBrowser {
    DetectedBrowser {
        browser: browser.parse().unwrap(),
        browser_name: name.to_string(),
        profile_name: Some(profile.to_string()),
        login,
    }
}

#[test]
fn a_server_on_this_computer_lists_and_uses_its_browsers() {
    run(|router| async move {
        *SERVER_BROWSERS.lock().unwrap() = Some(vec![
            detected(
                "firefox:/home/server/.mozilla/firefox/abc.default",
                "Firefox",
                "default",
                BrowserLogin::SignedIn { account: None },
            ),
            detected(
                "chrome:Default",
                "Google Chrome",
                "Default",
                BrowserLogin::Unreadable {
                    reason: UnreadableReason::NoKey,
                    message: "40 of its cookies couldn't be decrypted".to_string(),
                },
            ),
        ]);

        let answer = post(router, "/settings/youtube/detect-browsers", &[]).await;
        assert_eq!(requests(), ["GET /youtube/auth/detected-browsers "]);
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert!(
            answer.contains("Browsers on the server's computer"),
            "{answer}"
        );
        // The signed-in one is a one-click button
        assert!(
            answer.contains("Use the account signed in to Firefox (default)"),
            "{answer}"
        );
        assert!(answer.contains("Google Chrome (Default)"), "{answer}");
        assert!(
            answer.contains("40 of its cookies couldn't be decrypted"),
            "{answer}"
        );
        assert!(answer.contains("value=\"SERVER\""), "{answer}");

        // The server reads the browser itself
        let answer = post(
            router,
            "/settings/youtube/use-browser",
            &[
                (
                    "browser",
                    "firefox:/home/server/.mozilla/firefox/abc.default",
                ),
                ("location", "SERVER"),
            ],
        )
        .await;
        assert_eq!(
            requests(),
            [
                r#"POST /youtube/auth/use-browser {"browser":"firefox:/home/server/.mozilla/firefox/abc.default"}"#
            ]
        );
        assert_eq!(*MODE.lock().unwrap(), AuthMode::BrowserCookies);
        assert!(
            answer.contains("Signed in with a browser's cookies"),
            "{answer}"
        );

        // One the server can't sign in with says why
        let answer = post(
            router,
            "/settings/youtube/use-browser",
            &[("browser", "chrome:Default"), ("location", "SERVER")],
        )
        .await;
        assert_eq!(requests().len(), 1);
        assert!(
            answer.contains("The cookies don't sign in to YouTube"),
            "{answer}"
        );
    });
}

#[test]
fn a_server_failing_to_list_its_browsers_says_so_without_reading_this_computers() {
    run(|router| async move {
        *SERVER_BROWSERS_STATUS.lock().unwrap() = Some(500);

        let answer = post(router, "/settings/youtube/detect-browsers", &[]).await;
        assert_eq!(requests(), ["GET /youtube/auth/detected-browsers "]);
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert!(
            answer.contains("The server couldn't read its browsers"),
            "{answer}"
        );
        // A failure isn't a server elsewhere: nothing here is listed
        assert!(!answer.contains("Browsers on this computer"), "{answer}");
        assert!(
            !answer.contains("/settings/youtube/use-browser"),
            "{answer}"
        );
    });
}

#[test]
fn an_invalid_use_browser_form_is_refused_without_asking_the_server() {
    run(|router| async move {
        let answer = post(
            router,
            "/settings/youtube/use-browser",
            &[("browser", "firefox")],
        )
        .await;
        assert!(answer.contains("Choose where the browser is"), "{answer}");
        let answer = post(
            router,
            "/settings/youtube/use-browser",
            &[("location", "THIS_COMPUTER")],
        )
        .await;
        assert!(answer.contains("Enter a browser"), "{answer}");
        assert!(requests().is_empty());
    });
}

/// This computer's browsers, for a server elsewhere: a made-up home with a
/// signed-in Firefox profile and a Chromium profile whose session expired,
/// read by a stand-in yt-dlp.
#[test]
fn a_phone_sign_in_waits_with_its_qr_code_and_ends_signed_in() {
    run(|router| async move {
        let section = send(router, Method::Get, "/settings/youtube", &[]).await;
        assert!(section.contains("Sign in with your phone"), "{section}");
        assert!(
            section.contains("/settings/youtube/phone-sign-in"),
            "{section}"
        );

        // Started: the QR code, the code, and a check every couple of seconds
        let answer = post(router, "/settings/youtube/phone-sign-in", &[]).await;
        assert_eq!(requests(), ["POST /youtube/auth/device "]);
        assert!(answer.contains("settings-youtube-provider"), "{answer}");
        assert!(
            answer.contains("/settings/youtube/qr-code?text="),
            "{answer}"
        );
        assert!(answer.contains("ABC-DEF-GHIJ"), "{answer}");
        assert!(answer.contains("load delay:2s"), "{answer}");

        // Still waiting: the check answers with the phone sign-in alone
        let check = send(router, Method::Get, "/settings/youtube/phone-sign-in", &[]).await;
        assert!(check.contains("settings-youtube-phone-sign-in"), "{check}");
        assert!(!check.contains("settings-youtube-provider"), "{check}");
        assert!(check.contains("ABC-DEF-GHIJ"), "{check}");

        // Approved: the section, signed in by phone
        *DEVICE.lock().unwrap() = None;
        *MODE.lock().unwrap() = AuthMode::OAuth;
        let check = send(router, Method::Get, "/settings/youtube/phone-sign-in", &[]).await;
        assert!(check.contains("settings-youtube-provider"), "{check}");
        assert!(check.contains("Signed in with your phone"), "{check}");
        assert!(check.contains("Me Myself"), "{check}");
        assert!(!check.contains("load delay:2s"), "{check}");

        // Signing out
        let answer = post(router, "/settings/youtube/sign-out", &[]).await;
        assert_eq!(requests(), ["DELETE /youtube/auth "]);
        assert!(answer.contains("Signed out of YouTube"), "{answer}");
        assert_eq!(*MODE.lock().unwrap(), AuthMode::Anonymous);
    });
}

#[test]
fn a_phone_sign_in_that_expires_or_fails_says_so() {
    run(|router| async move {
        post(router, "/settings/youtube/phone-sign-in", &[]).await;

        // The code ran out unapproved
        *DEVICE.lock().unwrap() = None;
        let check = send(router, Method::Get, "/settings/youtube/phone-sign-in", &[]).await;
        assert!(
            check.contains("The code expired before it was approved"),
            "{check}"
        );
        assert!(check.contains("settings-youtube-provider"), "{check}");

        // Denied
        *DEVICE.lock().unwrap() = Some(DeviceSignIn::Failed {
            message: "YouTube OAuth error: access_denied".to_string(),
        });
        let check = send(router, Method::Get, "/settings/youtube/phone-sign-in", &[]).await;
        assert!(check.contains("access_denied"), "{check}");
        assert!(check.contains("Try again"), "{check}");
    });
}

#[test]
fn qr_codes_are_drawn_as_svg_images() {
    run(|router| async move {
        let mut request = RouteRequest::from_path(
            &moosicbox_app_native_ui::youtube::qr_code_url(DEVICE_URL),
            Default::default(),
        );
        request.method = Method::Get;
        let content = router.navigate(request).await.unwrap().unwrap();
        let hyperchad::renderer::Content::Raw { data, content_type } = content else {
            panic!("expected an image, got {content:?}");
        };
        assert_eq!(content_type, "image/svg+xml");
        let svg = String::from_utf8(data.to_vec()).unwrap();
        assert_eq!(
            Some(svg),
            moosicbox_app_native_ui::youtube::qr_code_svg(DEVICE_URL)
        );

        // Nothing to draw
        let mut request = RouteRequest::from_path("/settings/youtube/qr-code", Default::default());
        request.method = Method::Get;
        assert!(router.navigate(request).await.is_err());
    });
}

#[test]
fn the_banner_follows_the_sign_ins_health() {
    run(|router| async move {
        *MODE.lock().unwrap() = AuthMode::Cookies;
        *HEALTH.lock().unwrap() = AuthHealth::NeedsReconnect {
            reason: ReconnectReason::SignedOut,
            since: 1,
        };
        // The section says why, and the banner leads to the sign-in
        let section = send(router, Method::Get, "/settings/youtube", &[]).await;
        assert!(
            section.contains("YouTube no longer accepts this sign-in"),
            "{section}"
        );
        assert!(
            section.contains("href=\"/settings/youtube/sign-in\""),
            "{section}"
        );
        assert_eq!(
            moosicbox_app_native::youtube::reconnect_reason(),
            Some(ReconnectReason::SignedOut)
        );
        // Pages render it too
        let page = send(router, Method::Get, "/settings/youtube/sign-in", &[]).await;
        assert!(
            page.contains("YouTube needs you to sign in again"),
            "{page}"
        );
        assert!(page.contains("hx-get=\"/settings/youtube\""), "{page}");

        // Another profile's event changes nothing; the profile's own does
        let event = |profile: &str, health| {
            moosicbox_ws::models::OutboundPayload::YoutubeAuthHealth(
                moosicbox_ws::models::YoutubeAuthHealthPayload {
                    payload: serde_json::to_value(AuthHealthEvent {
                        profile: profile.to_string(),
                        health,
                    })
                    .unwrap(),
                },
            )
        };
        moosicbox_app_native::youtube::handle_ws_message(event("other", AuthHealth::Ok)).await;
        assert_eq!(
            moosicbox_app_native::youtube::reconnect_reason(),
            Some(ReconnectReason::SignedOut)
        );
        moosicbox_app_native::youtube::handle_ws_message(event(PROFILE, AuthHealth::Ok)).await;
        assert_eq!(moosicbox_app_native::youtube::reconnect_reason(), None);
        let page = send(router, Method::Get, "/settings/youtube/sign-in", &[]).await;
        assert!(
            !page.contains("YouTube needs you to sign in again"),
            "{page}"
        );

        // Read back from the server when the connection is ready
        moosicbox_app_native::youtube::refresh_health().await;
        assert_eq!(
            moosicbox_app_native::youtube::reconnect_reason(),
            Some(ReconnectReason::SignedOut)
        );
        *HEALTH.lock().unwrap() = AuthHealth::Ok;
        moosicbox_app_native::youtube::refresh_health().await;
        assert_eq!(moosicbox_app_native::youtube::reconnect_reason(), None);
    });
}

#[cfg(all(unix, feature = "youtube-detect"))]
mod local_browsers {
    use std::{os::unix::fs::PermissionsExt as _, path::PathBuf, sync::Arc};

    use moosicbox_app_native::youtube_browsers::{LocalBrowsers, set_local_browsers};
    use moosicbox_youtube::{
        detect::{BrowserDetector, BrowserDirs},
        extract::ytdlp::provision::YtDlpProvisioner,
    };
    use moosicbox_youtube_models::ytdlp::YtDlpProvisioning;

    use super::*;

    /// The stand-in yt-dlp: Firefox has a signed-in session (and a cookie
    /// of another site), Chromium an expired one.
    const SCRIPT: &str = "#!/bin/sh\n\
        if [ \"$1\" = \"--version\" ]; then echo 2026.11.23; exit 0; fi\n\
        out=''; browser=''; prev=''\n\
        for arg in \"$@\"; do\n\
          [ \"$prev\" = \"--cookies\" ] && out=\"$arg\"\n\
          [ \"$prev\" = \"--cookies-from-browser\" ] && browser=\"$arg\"\n\
          prev=\"$arg\"\n\
        done\n\
        case \"$browser\" in\n\
          firefox:*) printf '# Netscape HTTP Cookie File\\n.youtube.com\\tTRUE\\t/\\tTRUE\\t4000000000\\tSAPISID\\tlocal-sapisid\\n.youtube.com\\tTRUE\\t/\\tTRUE\\t4000000000\\t__Secure-3PSID\\tlocal-psid\\n.bank.example\\tTRUE\\t/\\tTRUE\\t4000000000\\tsession\\tbank-secret\\n' > \"$out\" ;;\n\
          chromium:*) printf '# Netscape HTTP Cookie File\\n.youtube.com\\tTRUE\\t/\\tTRUE\\t1600000000\\tSAPISID\\told\\n.youtube.com\\tTRUE\\t/\\tTRUE\\t1600000000\\t__Secure-3PSID\\told\\n' > \"$out\" ;;\n\
          *) echo \"ERROR: could not find $browser cookies database\" >&2; exit 1 ;;\n\
        esac\n\
        exit 2\n";

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("youtube-browsers-{}", std::process::id()))
    }

    pub fn firefox() -> String {
        format!(
            "firefox:{}",
            dir().join("home/.mozilla/firefox/abc.default").display()
        )
    }

    fn touch(path: &std::path::Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    /// Sets the app's local browsers up (before the router is made).
    pub fn set_up() {
        let dir = dir();
        let home = dir.join("home");
        touch(&home.join(".mozilla/firefox/abc.default/cookies.sqlite"));
        touch(&home.join(".config/chromium/Default/Network/Cookies"));
        let program = dir.join("yt-dlp");
        std::fs::write(&program, SCRIPT).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let provisioner = Arc::new(YtDlpProvisioner::new(dir.join("managed")).unwrap());
        set_local_browsers(LocalBrowsers::new(
            BrowserDetector::with_provisioner(provisioner.clone())
                .with_dirs(Some(BrowserDirs::linux(home)))
                .with_account_lookup(None),
            provisioner,
            YtDlpProvisioning::Path { path: program },
        ));
    }

    #[test]
    fn a_server_elsewhere_is_signed_in_with_this_computers_browser() {
        run(|router| async move {
            // The server is elsewhere: it refuses to list its browsers, so
            // this computer's are listed
            let answer = post(router, "/settings/youtube/detect-browsers", &[]).await;
            assert_eq!(requests(), ["GET /youtube/auth/detected-browsers "]);
            assert!(answer.contains("Browsers on this computer"), "{answer}");
            assert!(answer.contains("Firefox (abc.default)"), "{answer}");
            assert!(answer.contains("Chromium (Default)"), "{answer}");
            assert!(answer.contains("Its YouTube sign-in expired"), "{answer}");
            assert!(answer.contains("value=\"THIS_COMPUTER\""), "{answer}");
            assert_eq!(answer.matches("/settings/youtube/use-browser").count(), 1);
            assert!(!answer.contains("local-sapisid"), "{answer}");

            // Using it uploads its youtube.com cookies, and nothing else
            let answer = post(
                router,
                "/settings/youtube/use-browser",
                &[("browser", &firefox()), ("location", "THIS_COMPUTER")],
            )
            .await;
            let sent = requests();
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert!(
                sent[0].starts_with("POST /youtube/auth/cookies # Netscape HTTP Cookie File"),
                "{sent:?}"
            );
            assert!(sent[0].contains("SAPISID\tlocal-sapisid"), "{sent:?}");
            assert!(sent[0].contains("__Secure-3PSID\tlocal-psid"), "{sent:?}");
            assert!(!sent[0].contains("bank"), "{sent:?}");
            assert_eq!(*MODE.lock().unwrap(), AuthMode::Cookies);
            assert!(answer.contains("Signed in with a cookies.txt"), "{answer}");

            // A browser that isn't signed in isn't uploaded
            let answer = post(
                router,
                "/settings/youtube/use-browser",
                &[
                    ("browser", "chromium:Default"),
                    ("location", "THIS_COMPUTER"),
                ],
            )
            .await;
            assert!(requests().is_empty());
            assert!(
                answer.contains("chromium:Default isn't signed in to YouTube"),
                "{answer}"
            );
        });
    }

    #[test]
    fn a_server_from_before_browser_detection_lists_this_computers_browsers() {
        run(|router| async move {
            // It doesn't have the endpoint
            *SERVER_BROWSERS_STATUS.lock().unwrap() = Some(404);

            let answer = post(router, "/settings/youtube/detect-browsers", &[]).await;
            assert_eq!(requests(), ["GET /youtube/auth/detected-browsers "]);
            assert!(answer.contains("Browsers on this computer"), "{answer}");
            assert!(answer.contains("Firefox (abc.default)"), "{answer}");
            assert!(answer.contains("value=\"THIS_COMPUTER\""), "{answer}");
        });
    }
}
