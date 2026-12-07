//! Keeping a signed-in session alive and noticing when it dies, on a sqlite
//! profile: cookies `InnerTube` responses rotate are merged, used, and saved
//! (sealed, debounced) back where the jar came from; the jar yt-dlp rewrites
//! is merged back; and each health transition (signed out, `LOGIN_REQUIRED`,
//! session cookies missing, expired, or cleared, yt-dlp's warning, a revoked,
//! expired, or refused OAuth sign-in, and back) is stored, reported, and told
//! to the listeners. An OAuth sign-in's account requests report through the
//! sign-in once the client that takes the token is known, which is
//! remembered per profile.
//!
//! Every cookie value here contains `SECRET`: a logger captures every log
//! line of the binary, and no line (nor any error) may contain one.

#![allow(clippy::too_many_lines)]

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Once},
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_youtube::{
    auth::{
        AuthOptions, BrowserCookieExporter, YoutubeAuth,
        oauth::{OAuthClient, OAuthClientConfig},
    },
    db::{
        get_youtube_config, save_youtube_auth_mode, save_youtube_oauth_tokens,
        save_youtube_settings,
    },
    extract::{
        ExtractContext, StreamExtractor as _,
        ytdlp::{ProfileYtDlpExtractor, provision::YtDlpProvisioner},
    },
    innertube::{
        InnerTubeClient,
        auth::{CookieJar, CredentialSource as _, Credentials, ResponseReport, SessionSignal},
        pacing::Sleeper,
        transport::{Transport, TransportError, TransportRequest, TransportResponse},
    },
    secrets::{SecretKey, is_sealed},
};
use moosicbox_youtube_models::{
    auth::{AccountClient, AuthMode, BrowserCookies, CookieSource, OAuthTokens},
    config::YoutubeConfigLayer,
    health::{AuthHealth, AuthHealthEvent, ReconnectReason},
    ytdlp::YtDlpProvisioning,
};
use pretty_assertions::assert_eq;
use serde_json::json;
use switchy_database::profiles::LibraryDatabase;

const NOW_MS: u64 = 1_700_000_000_000;
const NOW: u64 = NOW_MS / 1000;

/// A signed-in jar: the session cookies, `LOGIN_INFO`, and a timestamp
/// cookie `YouTube` rotates.
const JAR: &str = "# Netscape HTTP Cookie File\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tSECRETsapisid\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\t__Secure-3PAPISID\tSECRET3papisid\n\
     #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1900000000\tLOGIN_INFO\tSECRETlogin\n\
     #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1900000000\t__Secure-1PSIDTS\tSECRETts1\n";

/// Another account's jar.
const OTHER_JAR: &str = "# Netscape HTTP Cookie File\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tSECRETother\n";

const ROTATE: &str = "__Secure-1PSIDTS=SECRETts2; Domain=.youtube.com; Path=/; Secure; \
     HttpOnly; Expires=Thu, 07-Dec-2028 10:00:00 GMT";

// -- Log capture ---------------------------------------------------------------

static LOGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        LOGS.lock().unwrap().push(format!(
            "{} {}: {}",
            record.level(),
            record.target(),
            record.args()
        ));
    }

    fn flush(&self) {}
}

static CAPTURE: Capture = Capture;

fn capture_logs() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&CAPTURE).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
}

/// No log line so far carries a cookie value (every test's values contain
/// `SECRET`).
fn assert_no_secrets_logged() {
    let logs = LOGS.lock().unwrap();
    assert_ne!(logs.len(), 0, "nothing was logged");
    for line in logs.iter() {
        assert!(
            !line.contains("SECRET"),
            "a cookie value was logged: {line}"
        );
    }
}

// -- Fakes ---------------------------------------------------------------------

/// Answers `InnerTube` requests from a queue (else signed in, with no
/// cookies), recording them.
#[derive(Default)]
struct FakeYoutube {
    answers: Mutex<VecDeque<TransportResponse>>,
    requests: Mutex<Vec<TransportRequest>>,
}

impl FakeYoutube {
    fn answer(&self, response: TransportResponse) {
        self.answers.lock().unwrap().push_back(response);
    }

    fn last_cookie_header(&self) -> Option<String> {
        self.requests
            .lock()
            .unwrap()
            .last()
            .and_then(|request| request.header("Cookie").map(ToString::to_string))
    }
}

#[async_trait]
impl Transport for FakeYoutube {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        self.requests.lock().unwrap().push(request);
        Ok(self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| TransportResponse::new(200, signed_in())))
    }
}

fn signed_in() -> String {
    json!({"responseContext": {"mainAppWebResponseContext": {"loggedOut": false}}}).to_string()
}

fn signed_out() -> String {
    json!({"responseContext": {"mainAppWebResponseContext": {"loggedOut": true}}}).to_string()
}

struct NoSleep;

#[async_trait]
impl Sleeper for NoSleep {
    async fn sleep(&self, _duration: Duration) {}
}

/// The OAuth endpoints: queued answers.
#[derive(Default)]
struct FakeOAuth {
    answers: Mutex<VecDeque<(u16, &'static str)>>,
}

#[async_trait]
impl Transport for FakeOAuth {
    async fn post(&self, _request: TransportRequest) -> Result<TransportResponse, TransportError> {
        let (status, body) = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| TransportError::new("no answer queued"))?;
        Ok(TransportResponse::new(status, body))
    }
}

/// A browser whose jar is [`JAR`].
struct FakeBrowser;

#[async_trait]
impl BrowserCookieExporter for FakeBrowser {
    async fn export(
        &self,
        _browser: &BrowserCookies,
        _provisioning: &YtDlpProvisioning,
    ) -> Result<String, String> {
        Ok(JAR.to_string())
    }
}

// -- Setup ---------------------------------------------------------------------

struct Setup {
    db: LibraryDatabase,
    oauth: Arc<FakeOAuth>,
    youtube: Arc<FakeYoutube>,
    events: Arc<Mutex<Vec<AuthHealthEvent>>>,
    options: AuthOptions,
}

impl Setup {
    async fn new() -> Self {
        Self::with(None).await
    }

    async fn with(file_layer: Option<YoutubeConfigLayer>) -> Self {
        capture_logs();
        switchy_time::simulator::set_epoch_offset(NOW_MS);
        switchy_time::simulator::reset_step();
        let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library(&*database).await.unwrap();
        let db: LibraryDatabase = Arc::new(database).into();

        let oauth = Arc::new(FakeOAuth::default());
        let events = Arc::new(Mutex::new(vec![]));
        let options = AuthOptions::new(OAuthClient::new(
            oauth.clone(),
            OAuthClientConfig {
                base_url: "https://oauth.test/o/oauth2".into(),
                ..OAuthClientConfig::default()
            },
        ))
        .with_secret_key(Some(SecretKey::from_bytes([7; 32])))
        .with_file_layer(file_layer)
        .with_browser_exporter(Arc::new(FakeBrowser))
        .with_profile("master")
        // Saved by hand unless a test says otherwise
        .with_cookie_save_delay(Duration::from_secs(3600));
        options.add_health_listener(Arc::new({
            let events = events.clone();
            move |event: &AuthHealthEvent| events.lock().unwrap().push(event.clone())
        }));
        Self {
            db,
            oauth,
            youtube: Arc::new(FakeYoutube::default()),
            events,
            options,
        }
    }

    async fn auth(&self) -> YoutubeAuth {
        YoutubeAuth::new(self.db.clone(), self.options.clone())
            .await
            .unwrap()
    }

    fn client(&self, auth: &YoutubeAuth) -> InnerTubeClient {
        InnerTubeClient::builder()
            .transport(self.youtube.clone())
            .sleeper(Arc::new(NoSleep))
            .credentials(Arc::new(auth.clone()))
            .build()
            .unwrap()
    }

    /// Sends one request that `YouTube` answers with `response`.
    async fn request(&self, client: &InnerTubeClient, response: TransportResponse) {
        self.youtube.answer(response);
        let _ = client.browse_continuation("token").await;
    }

    /// The stored jar, opened.
    async fn stored_jar(&self) -> Option<String> {
        match get_youtube_config(&self.db, self.options.secret_key())
            .await
            .unwrap()?
            .settings
            .cookies?
        {
            CookieSource::Netscape { contents } => Some(contents),
            _ => None,
        }
    }

    async fn stored_raw(&self, column: &str) -> Option<String> {
        use moosicbox_json_utils::database::ToValue as _;

        self.db
            .select("youtube_config")
            .execute(&*self.db)
            .await
            .unwrap()
            .first()
            .and_then(|row| row.to_value::<Option<String>>(column).unwrap())
    }

    fn events(&self) -> Vec<AuthHealth> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|event| {
                assert_eq!(event.profile, "master");
                event.health
            })
            .collect()
    }
}

fn value_of(jar: &str, name: &str) -> Option<String> {
    CookieJar::parse(jar)
        .unwrap()
        .cookies()
        .iter()
        .find(|cookie| cookie.name == name)
        .map(|cookie| cookie.value.clone())
}

fn broken(reason: ReconnectReason) -> AuthHealth {
    AuthHealth::NeedsReconnect { reason, since: NOW }
}

/// `health`, with its `since` checked to be about now (the simulated clock
/// steps) and set to [`NOW`].
fn at_now(health: AuthHealth) -> AuthHealth {
    match health {
        AuthHealth::Ok => AuthHealth::Ok,
        AuthHealth::NeedsReconnect { reason, since } => {
            assert!(since.abs_diff(NOW) < 60, "{since}");
            AuthHealth::NeedsReconnect { reason, since: NOW }
        }
    }
}

// -- Rotated cookies -----------------------------------------------------------

#[switchy_async::test]
async fn rotated_cookies_are_used_at_once_and_saved_sealed_later() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let client = setup.client(&auth);

    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in()).with_set_cookie(ROTATE),
        )
        .await;
    // The next request carries the rotated cookie
    setup
        .request(&client, TransportResponse::new(200, signed_in()))
        .await;
    let header = setup.youtube.last_cookie_header().unwrap();
    assert!(header.contains("__Secure-1PSIDTS=SECRETts2"), "rotated");
    assert!(!header.contains("SECRETts1"));
    // yt-dlp gets it too
    let cookies = auth
        .extraction_cookies(Some(&CookieSource::Netscape {
            contents: JAR.into(),
        }))
        .await
        .unwrap();
    let Some(CookieSource::Netscape { contents }) = &cookies.source else {
        panic!("a jar");
    };
    assert_eq!(
        value_of(contents, "__Secure-1PSIDTS").as_deref(),
        Some("SECRETts2")
    );

    // Not saved yet: the save waits
    assert_eq!(
        value_of(&setup.stored_jar().await.unwrap(), "__Secure-1PSIDTS").as_deref(),
        Some("SECRETts1")
    );
    assert!(auth.save_rotated_cookies().await.unwrap());
    let stored = setup.stored_jar().await.unwrap();
    assert_eq!(
        value_of(&stored, "__Secure-1PSIDTS").as_deref(),
        Some("SECRETts2")
    );
    assert_eq!(
        value_of(&stored, "SAPISID").as_deref(),
        Some("SECRETsapisid")
    );
    let raw = setup.stored_raw("cookies").await.unwrap();
    assert!(is_sealed(&raw), "sealed at rest");
    assert!(!raw.contains("SECRET"));
    assert_eq!(
        setup.stored_raw("auth_mode").await.as_deref(),
        Some("COOKIES"),
        "the mode stays"
    );
    // Nothing more to save
    assert!(!auth.save_rotated_cookies().await.unwrap());

    // A restart signs in with the rotated jar
    let restarted = setup.auth().await;
    let Credentials::Cookies(jar) = restarted.credentials().await.unwrap() else {
        panic!("cookies");
    };
    assert_eq!(
        jar.value("__Secure-1PSIDTS", CookieJar::YOUTUBE_HOST, "/", NOW),
        Some("SECRETts2")
    );
    // The same session: no health change, and streams extracted with it stay
    assert_eq!(auth.health(), AuthHealth::Ok);
    assert_eq!(setup.events(), vec![]);
    assert_no_secrets_logged();
}

#[switchy_async::test(real_time)]
async fn rotations_are_saved_once_after_the_delay() {
    let mut setup = Setup::new().await;
    setup.options = setup
        .options
        .clone()
        .with_cookie_save_delay(Duration::from_millis(200));
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let client = setup.client(&auth);

    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in()).with_set_cookie(ROTATE),
        )
        .await;
    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in())
                .with_set_cookie("YSC=SECRETysc; Domain=.youtube.com; Path=/; Secure"),
        )
        .await;
    // Both wait for the same save
    let stored = setup.stored_jar().await.unwrap();
    assert_eq!(value_of(&stored, "YSC"), None);

    let mut saved = None;
    for _ in 0..100 {
        switchy_async::time::sleep(Duration::from_millis(20)).await;
        let stored = setup.stored_jar().await.unwrap();
        if value_of(&stored, "YSC").is_some() {
            saved = Some(stored);
            break;
        }
    }
    let saved = saved.expect("the rotated cookies were saved");
    assert_eq!(
        value_of(&saved, "__Secure-1PSIDTS").as_deref(),
        Some("SECRETts2")
    );
    assert_eq!(value_of(&saved, "YSC").as_deref(), Some("SECRETysc"));
    assert!(!auth.save_rotated_cookies().await.unwrap(), "nothing left");
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn deletions_and_expired_cookies_are_merged() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let client = setup.client(&auth);

    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in())
                .with_set_cookie(
                    "__Secure-1PSIDTS=gone; Domain=.youtube.com; Path=/; \
                     Expires=Thu, 01-Jan-1970 00:00:10 GMT",
                )
                .with_set_cookie("NEW=SECRETnew; Domain=.youtube.com; Path=/; Max-Age=600"),
        )
        .await;
    assert!(auth.save_rotated_cookies().await.unwrap());
    let stored = setup.stored_jar().await.unwrap();
    assert_eq!(value_of(&stored, "__Secure-1PSIDTS"), None, "deleted");
    assert_eq!(value_of(&stored, "NEW").as_deref(), Some("SECRETnew"));
    let jar = CookieJar::parse(&stored).unwrap();
    let new = jar
        .cookies()
        .iter()
        .find(|cookie| cookie.name == "NEW")
        .unwrap();
    assert!(new.expires.abs_diff(NOW + 600) < 60, "{}", new.expires);
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn a_new_sign_in_drops_the_old_sessions_rotations() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let client = setup.client(&auth);
    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in()).with_set_cookie(ROTATE),
        )
        .await;
    let epoch = auth.session_epoch();

    auth.submit_cookies(OTHER_JAR).await.unwrap();

    assert_ne!(auth.session_epoch(), epoch);
    assert!(!auth.save_rotated_cookies().await.unwrap());
    let stored = setup.stored_jar().await.unwrap();
    assert_eq!(value_of(&stored, "SAPISID").as_deref(), Some("SECRETother"));
    assert_eq!(value_of(&stored, "__Secure-1PSIDTS"), None);
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn cookie_files_are_written_back_unless_replaced_meanwhile() {
    let setup = Setup::new().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cookies.txt");
    std::fs::write(&path, JAR).unwrap();
    let auth = setup.auth().await;
    auth.save_settings(YoutubeConfigLayer {
        auth_mode: Some(AuthMode::Cookies),
        cookies: Some(CookieSource::File { path: path.clone() }),
        ..YoutubeConfigLayer::default()
    })
    .await
    .unwrap();
    let client = setup.client(&auth);

    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in()).with_set_cookie(ROTATE),
        )
        .await;
    assert!(auth.save_rotated_cookies().await.unwrap());
    let written = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        value_of(&written, "__Secure-1PSIDTS").as_deref(),
        Some("SECRETts2")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // The operator replaces the file while a rotation waits: theirs wins
    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in())
                .with_set_cookie("YSC=SECRETysc; Domain=.youtube.com; Path=/"),
        )
        .await;
    std::fs::write(&path, OTHER_JAR).unwrap();
    assert!(!auth.save_rotated_cookies().await.unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), OTHER_JAR);
    // ...and requests use it
    setup
        .request(&client, TransportResponse::new(200, signed_in()))
        .await;
    assert_eq!(
        setup.youtube.last_cookie_header().as_deref(),
        Some("SAPISID=SECRETother")
    );

    // A file that can't be written: the error names the file, not a value
    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in())
                .with_set_cookie("YSC=SECRETysc; Domain=.youtube.com; Path=/"),
        )
        .await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let error = auth.save_rotated_cookies().await.unwrap_err();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let message = error.to_string();
        assert!(message.contains("cookies.txt"), "{message}");
        assert!(!message.contains("SECRET"), "{message}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OTHER_JAR);
    }
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn jars_from_the_config_file_are_kept_current_in_memory_only() {
    let setup = Setup::with(Some(YoutubeConfigLayer {
        cookies: Some(CookieSource::Netscape {
            contents: JAR.into(),
        }),
        ..YoutubeConfigLayer::default()
    }))
    .await;
    let auth = setup.auth().await;
    assert_eq!(auth.mode(), AuthMode::Cookies);
    let client = setup.client(&auth);

    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in()).with_set_cookie(ROTATE),
        )
        .await;
    setup
        .request(&client, TransportResponse::new(200, signed_in()))
        .await;
    assert!(
        setup
            .youtube
            .last_cookie_header()
            .unwrap()
            .contains("SECRETts2")
    );
    assert!(!auth.save_rotated_cookies().await.unwrap());
    assert_eq!(setup.stored_jar().await, None, "nothing stored");
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn a_browsers_jar_is_kept_current_in_memory() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.set_browser_cookies(BrowserCookies::new("firefox"))
        .await
        .unwrap();
    let client = setup.client(&auth);

    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in()).with_set_cookie(ROTATE),
        )
        .await;
    setup
        .request(&client, TransportResponse::new(200, signed_in()))
        .await;
    assert!(
        setup
            .youtube
            .last_cookie_header()
            .unwrap()
            .contains("SECRETts2")
    );
    assert!(!auth.save_rotated_cookies().await.unwrap());

    // The browser cleared the session cookies: reconnect
    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in())
                .with_set_cookie("LOGIN_INFO=; Domain=.youtube.com; Path=/; Max-Age=0"),
        )
        .await;
    assert_eq!(at_now(auth.health()), broken(ReconnectReason::SignedOut));
    assert_no_secrets_logged();
}

// -- yt-dlp --------------------------------------------------------------------

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ytdlp")
}

/// A yt-dlp that rewrites its `--cookies` file with `rewritten`, warns
/// that the cookies are no longer valid when `warn`, and prints the
/// `normal` fixture.
#[cfg(unix)]
fn fake_ytdlp(dir: &Path, rewritten: &str, warn: bool) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let jar = dir.join("rewritten.txt");
    std::fs::write(&jar, rewritten).unwrap();
    let warning = if warn {
        "echo 'WARNING: [youtube] The provided YouTube account cookies are no longer valid. \
         They have likely been rotated in the browser as a security measure.' >&2"
    } else {
        ""
    };
    let program = dir.join(if warn { "yt-dlp-warns" } else { "yt-dlp" });
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo 2026.11.23; exit 0; fi\n\
             while [ $# -gt 0 ]; do\n\
               if [ \"$1\" = \"--cookies\" ]; then cp '{jar}' \"$2\"; fi\n\
               shift\n\
             done\n\
             {warning}\n\
             cat '{fixture}'\n",
            jar = jar.display(),
            fixture = fixtures().join("normal.json").display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    program
}

#[cfg(unix)]
#[switchy_async::test(real_time)]
async fn the_jar_yt_dlp_rewrites_is_merged_back_and_saved() {
    let setup = Setup::new().await;
    let dir = tempfile::tempdir().unwrap();
    // yt-dlp rewrites the jar it was given (with InnerTube's rotation of
    // PREF, below): it rotates the timestamp and adds YSC.
    let rewritten = JAR.replace("SECRETts1", "SECRETytdlp")
        + ".youtube.com\tTRUE\t/\tFALSE\t0\tPREF\tSECRETpref\n\
           .youtube.com\tTRUE\t/\tTRUE\t0\tYSC\tSECRETysc\n";
    let program = fake_ytdlp(dir.path(), &rewritten, false);
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    auth.save_settings(YoutubeConfigLayer {
        ytdlp: Some(YtDlpProvisioning::Path { path: program }),
        ..auth.stored().await.unwrap().settings
    })
    .await
    .unwrap();
    // Before the run, InnerTube rotated another cookie
    let client = setup.client(&auth);
    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in())
                .with_set_cookie("PREF=SECRETpref; Domain=.youtube.com; Path=/"),
        )
        .await;

    let extractor = ProfileYtDlpExtractor::new(
        auth.clone(),
        Arc::new(YtDlpProvisioner::new(dir.path().join("managed")).unwrap()),
    );
    let context = ExtractContext::from_config(&auth.config().await.unwrap());
    let video = extractor.extract("SkVqJ1SGeL0", &context).await.unwrap();
    assert_eq!(video.metadata.id, "SkVqJ1SGeL0");

    assert!(auth.save_rotated_cookies().await.unwrap());
    let stored = setup.stored_jar().await.unwrap();
    assert_eq!(
        value_of(&stored, "__Secure-1PSIDTS").as_deref(),
        Some("SECRETytdlp")
    );
    assert_eq!(value_of(&stored, "YSC").as_deref(), Some("SECRETysc"));
    assert_eq!(value_of(&stored, "PREF").as_deref(), Some("SECRETpref"));
    assert_eq!(auth.health(), AuthHealth::Ok);
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn a_rotation_during_a_yt_dlp_run_survives_its_rewrite() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let cookies = auth
        .extraction_cookies(Some(&CookieSource::Netscape {
            contents: JAR.into(),
        }))
        .await
        .unwrap();
    let given = cookies.given.clone().unwrap();

    // While yt-dlp runs, InnerTube rotates PREF...
    let client = setup.client(&auth);
    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in())
                .with_set_cookie("PREF=SECRETpref; Domain=.youtube.com; Path=/"),
        )
        .await;
    // ...and yt-dlp rotates the timestamp and drops the 3P cookie.
    let rewritten = CookieJar::parse(
        &given
            .to_netscape()
            .replace("SECRETts1", "SECRETytdlp")
            .lines()
            .filter(|line| !line.contains("__Secure-3PAPISID"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    auth.extraction_finished(
        cookies,
        moosicbox_youtube::extract::CookieReport {
            rewritten: Some(rewritten),
            cookies_rejected: false,
        },
    )
    .await;

    assert!(auth.save_rotated_cookies().await.unwrap());
    let stored = setup.stored_jar().await.unwrap();
    assert_eq!(
        value_of(&stored, "__Secure-1PSIDTS").as_deref(),
        Some("SECRETytdlp")
    );
    assert_eq!(value_of(&stored, "PREF").as_deref(), Some("SECRETpref"));
    assert_eq!(value_of(&stored, "__Secure-3PAPISID"), None);
    assert_eq!(
        value_of(&stored, "SAPISID").as_deref(),
        Some("SECRETsapisid")
    );
    assert_eq!(auth.health(), AuthHealth::Ok);
    assert_no_secrets_logged();
}

#[cfg(unix)]
#[switchy_async::test(real_time)]
async fn yt_dlp_saying_the_cookies_are_invalid_needs_a_reconnect() {
    let setup = Setup::new().await;
    let dir = tempfile::tempdir().unwrap();
    let program = fake_ytdlp(dir.path(), JAR, true);
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    auth.save_settings(YoutubeConfigLayer {
        ytdlp: Some(YtDlpProvisioning::Path { path: program }),
        ..auth.stored().await.unwrap().settings
    })
    .await
    .unwrap();

    let extractor = ProfileYtDlpExtractor::new(
        auth.clone(),
        Arc::new(YtDlpProvisioner::new(dir.path().join("managed")).unwrap()),
    );
    let context = ExtractContext::from_config(&auth.config().await.unwrap());
    extractor.extract("SkVqJ1SGeL0", &context).await.unwrap();

    assert_eq!(
        at_now(auth.health()),
        broken(ReconnectReason::ExtractorSignedOut)
    );
    assert_eq!(
        setup.events().into_iter().map(at_now).collect::<Vec<_>>(),
        [broken(ReconnectReason::ExtractorSignedOut)]
    );
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn a_yt_dlp_run_from_before_a_new_sign_in_is_ignored() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let source = CookieSource::Netscape {
        contents: JAR.into(),
    };
    let cookies = auth.extraction_cookies(Some(&source)).await.unwrap();
    assert!(cookies.given.is_some());

    auth.submit_cookies(OTHER_JAR).await.unwrap();
    auth.extraction_finished(
        cookies,
        moosicbox_youtube::extract::CookieReport {
            rewritten: Some(CookieJar::parse(&JAR.replace("SECRETts1", "SECRETlate")).unwrap()),
            cookies_rejected: true,
        },
    )
    .await;

    assert_eq!(auth.health(), AuthHealth::Ok);
    assert!(!auth.save_rotated_cookies().await.unwrap());
    assert_eq!(setup.stored_jar().await.as_deref(), Some(OTHER_JAR));

    // A browser profile is passed through as it is
    let browser = CookieSource::Browser {
        browser: BrowserCookies::new("firefox"),
    };
    let cookies = auth.extraction_cookies(Some(&browser)).await.unwrap();
    assert_eq!(cookies.source, Some(browser));
    assert_eq!(cookies.given, None);
    assert_eq!(auth.extraction_cookies(None).await.unwrap().source, None);
}

// -- Health --------------------------------------------------------------------

#[switchy_async::test]
async fn a_signed_out_answer_needs_a_reconnect_until_a_signed_in_one() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let client = setup.client(&auth);

    setup
        .request(&client, TransportResponse::new(200, signed_out()))
        .await;
    assert_eq!(at_now(auth.health()), broken(ReconnectReason::SignedOut));
    let status = auth.status().await.unwrap();
    assert_eq!(at_now(status.health), broken(ReconnectReason::SignedOut));
    // Stored: a restart still needs the reconnect
    assert!(
        setup
            .stored_raw("auth_health")
            .await
            .unwrap()
            .contains("SIGNED_OUT")
    );
    let restarted = setup.auth().await;
    assert_eq!(
        at_now(restarted.health()),
        broken(ReconnectReason::SignedOut)
    );

    // A second signal keeps the first reason and time
    let first = auth.health();
    setup
        .request(&client, TransportResponse::new(401, "{}"))
        .await;
    assert_eq!(auth.health(), first);

    setup
        .request(&client, TransportResponse::new(200, signed_in()))
        .await;
    assert_eq!(auth.health(), AuthHealth::Ok);
    assert_eq!(setup.stored_raw("auth_health").await, None);
    assert_eq!(
        setup.events().into_iter().map(at_now).collect::<Vec<_>>(),
        [broken(ReconnectReason::SignedOut), AuthHealth::Ok],
        "one event per change"
    );
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn an_unauthorized_answer_needs_a_reconnect() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let client = setup.client(&auth);

    setup
        .request(&client, TransportResponse::new(401, "{}"))
        .await;
    assert_eq!(at_now(auth.health()), broken(ReconnectReason::SignedOut));
}

#[switchy_async::test]
async fn login_required_without_a_signed_in_answer_needs_a_reconnect() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let client = setup.client(&auth);

    // Signed in and LOGIN_REQUIRED: someone else's private video
    setup
        .request(
            &client,
            TransportResponse::new(
                200,
                json!({
                    "responseContext": {"mainAppWebResponseContext": {"loggedOut": false}},
                    "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "This video is private"},
                })
                .to_string(),
            ),
        )
        .await;
    assert_eq!(auth.health(), AuthHealth::Ok);

    setup
        .request(
            &client,
            TransportResponse::new(
                200,
                json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in"}})
                    .to_string(),
            ),
        )
        .await;
    assert_eq!(
        at_now(auth.health()),
        broken(ReconnectReason::LoginRequired)
    );
}

#[switchy_async::test]
async fn losing_the_session_cookies_needs_a_reconnect() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let client = setup.client(&auth);

    // YouTube clears LOGIN_INFO (it may leave the 3P cookie)
    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in())
                .with_set_cookie("LOGIN_INFO=; Domain=.youtube.com; Path=/; Max-Age=0"),
        )
        .await;
    assert_eq!(at_now(auth.health()), broken(ReconnectReason::SignedOut));
    // A signed-in answer doesn't clear what the jar shows
    setup
        .request(&client, TransportResponse::new(200, signed_in()))
        .await;
    assert_eq!(at_now(auth.health()), broken(ReconnectReason::SignedOut));
    assert_eq!(setup.events().len(), 1, "no flapping");

    // A new sign-in clears it; then every session cookie goes
    auth.submit_cookies(JAR).await.unwrap();
    assert_eq!(auth.health(), AuthHealth::Ok);
    setup
        .request(
            &client,
            TransportResponse::new(200, signed_in())
                .with_set_cookie("SAPISID=; Domain=.youtube.com; Path=/; Max-Age=0")
                .with_set_cookie("__Secure-3PAPISID=; Domain=.youtube.com; Path=/; Max-Age=0"),
        )
        .await;
    assert_eq!(
        at_now(auth.health()),
        broken(ReconnectReason::SessionCookiesMissing),
        "the cookies an answer cleared count over its being signed in"
    );
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn expired_session_cookies_need_a_reconnect() {
    let setup = Setup::new().await;
    let expired = ".youtube.com\tTRUE\t/\tTRUE\t1600000000\tSAPISID\tSECRETold\n";
    save_youtube_settings(
        &setup.db,
        setup.options.secret_key(),
        &YoutubeConfigLayer {
            auth_mode: Some(AuthMode::Cookies),
            cookies: Some(CookieSource::Netscape {
                contents: expired.into(),
            }),
            ..YoutubeConfigLayer::default()
        },
    )
    .await
    .unwrap();

    let auth = setup.auth().await;
    assert_eq!(
        at_now(auth.health()),
        broken(ReconnectReason::SessionCookiesExpired)
    );
    assert_eq!(
        at_now(auth.status().await.unwrap().health),
        broken(ReconnectReason::SessionCookiesExpired)
    );

    // Signing out: nothing to reconnect
    auth.logout().await.unwrap();
    assert_eq!(auth.health(), AuthHealth::Ok);
    assert_eq!(setup.stored_raw("auth_health").await, None);
}

#[switchy_async::test]
async fn a_revoked_or_expired_oauth_sign_in_needs_a_reconnect() {
    const REVOKED: &str =
        r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#;

    for (refresh_token, reason) in [
        (Some("SECRETrefresh"), ReconnectReason::TokenRevoked),
        (None, ReconnectReason::TokenExpired),
    ] {
        let setup = Setup::new().await;
        save_youtube_oauth_tokens(
            &setup.db,
            setup.options.secret_key(),
            Some(&OAuthTokens {
                access_token: "SECRETaccess".into(),
                refresh_token: refresh_token.map(ToString::to_string),
                token_type: "Bearer".into(),
                expires_at: Some(NOW - 10),
            }),
        )
        .await
        .unwrap();
        save_youtube_auth_mode(&setup.db, Some(AuthMode::OAuth))
            .await
            .unwrap();
        setup
            .oauth
            .answers
            .lock()
            .unwrap()
            .push_back((400, REVOKED));
        let auth = setup.auth().await;

        assert_eq!(auth.credentials().await.unwrap(), Credentials::Anonymous);
        assert_eq!(at_now(auth.health()), broken(reason), "{reason:?}");
        assert_eq!(
            setup.events().into_iter().map(at_now).collect::<Vec<_>>(),
            [broken(reason)]
        );
    }
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn a_refused_refresh_needs_a_reconnect_and_a_failed_one_doesnt() {
    for (status, body, reason) in [
        (
            401,
            r#"{"error":"invalid_client","error_description":"The OAuth client was not found."}"#,
            Some(ReconnectReason::TokenRefreshRejected),
        ),
        (
            403,
            "Forbidden",
            Some(ReconnectReason::TokenRefreshRejected),
        ),
        (503, "Service Unavailable", None),
        (429, "Too Many Requests", None),
    ] {
        let setup = Setup::new().await;
        save_youtube_oauth_tokens(
            &setup.db,
            setup.options.secret_key(),
            Some(&OAuthTokens {
                access_token: "SECRETaccess".into(),
                refresh_token: Some("SECRETrefresh".into()),
                token_type: "Bearer".into(),
                expires_at: Some(NOW - 10),
            }),
        )
        .await
        .unwrap();
        save_youtube_auth_mode(&setup.db, Some(AuthMode::OAuth))
            .await
            .unwrap();
        setup
            .oauth
            .answers
            .lock()
            .unwrap()
            .push_back((status, body));
        let auth = setup.auth().await;

        match reason {
            Some(reason) => {
                // Requests go out without the token, and the user is told
                assert_eq!(auth.credentials().await.unwrap(), Credentials::Anonymous);
                assert_eq!(
                    auth.api_auth().state(),
                    moosicbox_api_auth::AuthState::Expired
                );
                assert_eq!(at_now(auth.health()), broken(reason), "{status}");
                assert_eq!(
                    setup.events().into_iter().map(at_now).collect::<Vec<_>>(),
                    [broken(reason)]
                );
                // The tokens stay: Google may renew them later
                let stored = get_youtube_config(&setup.db, setup.options.secret_key())
                    .await
                    .unwrap()
                    .unwrap()
                    .oauth
                    .unwrap();
                assert_eq!(stored.refresh_token.as_deref(), Some("SECRETrefresh"));

                // A renewal that works again clears it once a request signs in
                setup
                    .oauth
                    .answers
                    .lock()
                    .unwrap()
                    .push_back((200, r#"{"access_token":"SECRETnew","expires_in":3600}"#));
                let client = setup.client(&auth);
                setup
                    .request(&client, TransportResponse::new(200, signed_in()))
                    .await;
                assert_eq!(auth.health(), AuthHealth::Ok, "{status}");
                assert_eq!(
                    auth.api_auth().state(),
                    moosicbox_api_auth::AuthState::Authenticated
                );
            }
            None => {
                // Couldn't ask: an error, nothing known about the sign-in
                assert!(auth.credentials().await.is_err());
                assert_eq!(auth.health(), AuthHealth::Ok);
                assert_eq!(setup.events(), vec![]);
            }
        }
    }
    assert_no_secrets_logged();
}

/// An OAuth sign-in with a token good for an hour.
async fn oauth_sign_in(setup: &Setup) -> YoutubeAuth {
    save_youtube_oauth_tokens(
        &setup.db,
        setup.options.secret_key(),
        Some(&OAuthTokens {
            access_token: "SECRETaccess".into(),
            refresh_token: Some("SECRETrefresh".into()),
            token_type: "Bearer".into(),
            expires_at: Some(NOW + 3600),
        }),
    )
    .await
    .unwrap();
    save_youtube_auth_mode(&setup.db, Some(AuthMode::OAuth))
        .await
        .unwrap();
    setup.auth().await
}

/// The TV client's Liked videos, signed in (the public playlist's page,
/// marked signed in: the signed-in page isn't captured).
fn tv_liked() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/innertube/tv/browse_playlist.json");
    std::fs::read_to_string(path).unwrap().replace(
        r#""key":"logged_in","value":"0""#,
        r#""key":"logged_in","value":"1""#,
    )
}

fn rejected() -> TransportResponse {
    TransportResponse::new(
        401,
        json!({"error": {"code": 401, "status": "UNAUTHENTICATED"}}).to_string(),
    )
}

#[switchy_async::test]
async fn the_tv_fallback_reports_through_the_sign_in_and_is_remembered() {
    let setup = Setup::new().await;
    let auth = oauth_sign_in(&setup).await;
    let client = setup.client(&auth);
    assert_eq!(auth.status().await.unwrap().account_client, None);

    // The web client rejects the token, the TV client takes it
    setup.youtube.answer(rejected());
    setup
        .youtube
        .answer(TransportResponse::new(200, tv_liked()));
    let liked = client.liked_videos().await.unwrap();
    assert_eq!(liked.page.items.len(), 10);
    // The web client's rejection didn't break the sign-in
    assert_eq!(auth.health(), AuthHealth::Ok);
    assert_eq!(setup.events(), vec![]);
    assert_eq!(
        auth.status().await.unwrap().account_client,
        Some(AccountClient::Tv)
    );
    assert_eq!(
        setup.stored_raw("account_client").await.as_deref(),
        Some("TV")
    );

    // Remembered across a restart: straight to the TV client
    let restarted = setup.auth().await;
    assert_eq!(
        restarted.status().await.unwrap().account_client,
        Some(AccountClient::Tv)
    );
    let requests_before = setup.youtube.requests.lock().unwrap().len();
    setup
        .youtube
        .answer(TransportResponse::new(200, tv_liked()));
    setup.client(&restarted).liked_videos().await.unwrap();
    let requests = setup.youtube.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), requests_before + 1);
    assert_eq!(
        requests.last().unwrap().body["context"]["client"]["clientName"],
        "TVHTML5"
    );

    // Both clients rejecting the token: the sign-in needs a reconnect
    setup.youtube.answer(rejected());
    setup.youtube.answer(rejected());
    assert!(client.liked_videos().await.is_err());
    assert_eq!(at_now(auth.health()), broken(ReconnectReason::SignedOut));

    // A new sign-in forgets the client: its token may work elsewhere
    auth.set_mode(Some(AuthMode::OAuth)).await.unwrap();
    assert_eq!(auth.status().await.unwrap().account_client, None);
    assert_eq!(setup.stored_raw("account_client").await, None);
    assert_eq!(auth.health(), AuthHealth::Ok);
    assert_no_secrets_logged();
}

#[switchy_async::test]
async fn a_public_request_the_web_client_answers_signed_out_doesnt_break_an_oauth_sign_in() {
    let setup = Setup::new().await;
    let auth = oauth_sign_in(&setup).await;
    let client = setup.client(&auth);

    // The web client ignores the TV client's token on a public request
    setup
        .request(&client, TransportResponse::new(200, signed_out()))
        .await;
    setup.request(&client, rejected()).await;
    assert_eq!(auth.health(), AuthHealth::Ok);
    assert_eq!(setup.events(), vec![]);
    // Nothing is remembered from requests that don't need an account
    assert_eq!(auth.status().await.unwrap().account_client, None);
}

#[switchy_async::test]
async fn only_an_oauth_sign_in_remembers_an_account_client() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();

    auth.account_client_works(AccountClient::Tv).await;
    assert_eq!(auth.account_client().await, None);
    assert_eq!(setup.stored_raw("account_client").await, None);
    assert_eq!(auth.status().await.unwrap().account_client, None);
}

#[switchy_async::test]
async fn stale_oauth_tokens_dont_break_a_cookie_sign_in() {
    let setup = Setup::new().await;
    save_youtube_oauth_tokens(
        &setup.db,
        setup.options.secret_key(),
        Some(&OAuthTokens {
            access_token: "SECRETaccess".into(),
            refresh_token: None,
            token_type: "Bearer".into(),
            expires_at: Some(NOW - 10),
        }),
    )
    .await
    .unwrap();
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();

    assert_eq!(auth.access_token().await.unwrap(), None);
    assert_eq!(auth.health(), AuthHealth::Ok);
}

#[switchy_async::test]
async fn anonymous_profiles_have_nothing_to_reconnect() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    assert_eq!(auth.mode(), AuthMode::Anonymous);

    auth.report(ResponseReport {
        cookie_changes: vec![],
        session: SessionSignal::SignedOut,
    })
    .await;

    assert_eq!(auth.health(), AuthHealth::Ok);
    assert_eq!(setup.events(), vec![]);
}

#[switchy_async::test]
async fn a_new_sign_in_or_mode_clears_the_reconnect() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(JAR).await.unwrap();
    let signed_out = ResponseReport {
        cookie_changes: vec![],
        session: SessionSignal::SignedOut,
    };

    auth.report(signed_out.clone()).await;
    assert!(auth.health().needs_reconnect());
    auth.submit_cookies(OTHER_JAR).await.unwrap();
    assert_eq!(auth.health(), AuthHealth::Ok, "new cookies");

    auth.report(signed_out.clone()).await;
    assert!(auth.health().needs_reconnect());
    auth.set_browser_cookies(BrowserCookies::new("firefox"))
        .await
        .unwrap();
    assert_eq!(auth.health(), AuthHealth::Ok, "a browser");

    auth.report(signed_out.clone()).await;
    assert!(auth.health().needs_reconnect());
    auth.set_mode(Some(AuthMode::Anonymous)).await.unwrap();
    assert_eq!(auth.health(), AuthHealth::Ok, "anonymous");

    // Settings that don't touch the sign-in keep the health
    auth.submit_cookies(JAR).await.unwrap();
    auth.report(signed_out).await;
    let broken = auth.health();
    auth.save_settings(YoutubeConfigLayer {
        max_retries: Some(5),
        ..auth.stored().await.unwrap().settings
    })
    .await
    .unwrap();
    assert_eq!(auth.health(), broken);
    assert_no_secrets_logged();
}
