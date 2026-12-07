//! Browser login detection over a made-up home directory: profiles are
//! found where yt-dlp looks, a fake yt-dlp "exports" fixture jars, and
//! each profile is classified signed in (with the account `YouTube`'s
//! account menu names), signed out, or unreadable with the reason. The
//! jar a desktop app uploads keeps only youtube.com cookies. The yt-dlp a
//! desktop app reads browsers with is the one on the `PATH`, else a
//! managed download.

#![allow(clippy::too_many_lines)]

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::UNIX_EPOCH,
};

use async_trait::async_trait;
use moosicbox_youtube::{
    detect::{
        AccountLookup, BrowserDetector, BrowserDirs, DetectError, InnerTubeAccountLookup,
        ProfileExporter,
    },
    extract::ytdlp::{
        RunError,
        cookies::{BrowserCookiesError, BrowserExport},
    },
    innertube::{
        InnerTubeError,
        auth::CookieJar,
        transport::{Transport, TransportError, TransportRequest, TransportResponse},
    },
};
use moosicbox_youtube_models::{
    auth::BrowserCookies,
    detect::{BrowserLogin, DetectedBrowser, SignedOutReason, UnreadableReason},
    innertube::YoutubeAccount,
    ytdlp::YtDlpProvisioning,
};
use pretty_assertions::assert_eq;

/// The time detection sees (`switchy_time`, simulated in tests).
fn now() -> u64 {
    switchy_time::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn line(domain: &str, name: &str, expires: u64) -> String {
    format!("{domain}\tTRUE\t/\tTRUE\t{expires}\t{name}\tvalue-of-{name}\n")
}

/// A browser's whole jar: a youtube.com session expiring at `expires`, and
/// other sites' cookies.
fn session_jar(expires: u64) -> String {
    [
        "# Netscape HTTP Cookie File\n".to_string(),
        line(".youtube.com", "SAPISID", expires),
        line(".youtube.com", "__Secure-1PSID", expires),
        line(".youtube.com", "__Secure-3PSID", expires),
        line(".youtube.com", "LOGIN_INFO", expires),
        line(".youtube.com", "PREF", now() + 86_400),
        line(".google.com", "SID", now() + 86_400),
        line(".bank.example", "session", now() + 86_400),
    ]
    .concat()
}

/// What the fake yt-dlp answers for a browser profile.
#[derive(Clone)]
enum Answer {
    Jar(String),
    Undecryptable(u32, &'static str),
    NotInstalled,
    Failed(&'static str),
}

/// A yt-dlp that answers each profile (by its `--cookies-from-browser`
/// form) as told, and records what it was asked with.
#[derive(Default)]
struct FakeExporter {
    answers: Mutex<BTreeMap<String, Answer>>,
    asked: Mutex<Vec<(String, YtDlpProvisioning)>>,
}

impl FakeExporter {
    fn answer(&self, browser: impl ToString, answer: Answer) {
        self.answers
            .lock()
            .unwrap()
            .insert(browser.to_string(), answer);
    }
}

#[async_trait]
impl ProfileExporter for FakeExporter {
    async fn export(
        &self,
        browser: &BrowserCookies,
        provisioning: &YtDlpProvisioning,
    ) -> Result<BrowserExport, BrowserCookiesError> {
        self.asked
            .lock()
            .unwrap()
            .push((browser.to_string(), provisioning.clone()));
        let answer = self
            .answers
            .lock()
            .unwrap()
            .get(&browser.to_string())
            .cloned()
            .unwrap_or(Answer::Jar("# Netscape HTTP Cookie File\n".to_string()));
        match answer {
            Answer::Jar(jar) => Ok(BrowserExport {
                jar,
                undecryptable: 0,
                warnings: vec![],
            }),
            Answer::Undecryptable(count, warning) => Ok(BrowserExport {
                jar: "# Netscape HTTP Cookie File\n".to_string(),
                undecryptable: count,
                warnings: vec![warning.to_string()],
            }),
            Answer::NotInstalled => Err(RunError::NotInstalled {
                program: "yt-dlp".to_string(),
            }
            .into()),
            Answer::Failed(message) => Err(BrowserCookiesError::Failed {
                browser: browser.to_string(),
                message: message.to_string(),
            }),
        }
    }
}

/// What the fake account menu answers.
#[derive(Clone)]
enum Menu {
    Account(YoutubeAccount),
    SignedOut,
    Unreachable,
}

/// Answers every jar with `menu`, recording the cookie names it was shown.
struct FakeAccounts {
    menu: Menu,
    shown: Mutex<Vec<Vec<String>>>,
}

impl FakeAccounts {
    fn new(menu: Menu) -> Arc<Self> {
        Arc::new(Self {
            menu,
            shown: Mutex::default(),
        })
    }
}

#[async_trait]
impl AccountLookup for FakeAccounts {
    async fn account(&self, jar: CookieJar) -> Result<Option<YoutubeAccount>, InnerTubeError> {
        self.shown.lock().unwrap().push(
            jar.cookies()
                .iter()
                .map(|cookie| cookie.name.clone())
                .collect(),
        );
        match &self.menu {
            Menu::Account(account) => Ok(Some(account.clone())),
            Menu::SignedOut => Ok(None),
            Menu::Unreachable => Err(InnerTubeError::RateLimited { retries: 3 }),
        }
    }
}

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"").unwrap();
}

/// A home with a Firefox profile, two Chromium profiles, an Edge profile,
/// and a Brave profile.
fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let firefox = home.path().join(".mozilla/firefox");
    std::fs::create_dir_all(&firefox).unwrap();
    std::fs::write(
        firefox.join("profiles.ini"),
        "[Profile0]\nName=default\nIsRelative=1\nPath=abc.default\n",
    )
    .unwrap();
    touch(&firefox.join("abc.default/cookies.sqlite"));
    let chromium = home.path().join(".config/chromium");
    std::fs::write(
        {
            std::fs::create_dir_all(&chromium).unwrap();
            chromium.join("Local State")
        },
        r#"{"profile": {"info_cache": {"Default": {"name": "Person 1"}, "Profile 1": {"name": "Work"}}}}"#,
    )
    .unwrap();
    touch(&chromium.join("Default/Network/Cookies"));
    touch(&chromium.join("Profile 1/Network/Cookies"));
    touch(
        &home
            .path()
            .join(".config/microsoft-edge/Default/Network/Cookies"),
    );
    touch(
        &home
            .path()
            .join(".config/BraveSoftware/Brave-Browser/Default/Cookies"),
    );
    home
}

fn firefox(home: &Path) -> BrowserCookies {
    format!(
        "firefox:{}",
        home.join(".mozilla/firefox/abc.default").display()
    )
    .parse()
    .unwrap()
}

fn account() -> YoutubeAccount {
    YoutubeAccount {
        name: Some("MoosicBox Test".to_string()),
        handle: Some("@moosicboxtest".to_string()),
        photo_url: None,
    }
}

fn detector(
    home: &Path,
    exporter: &Arc<FakeExporter>,
    accounts: Option<Arc<FakeAccounts>>,
) -> BrowserDetector {
    BrowserDetector::new(exporter.clone())
        .with_dirs(Some(BrowserDirs::linux(home)))
        .with_account_lookup(accounts.map(|accounts| accounts as Arc<dyn AccountLookup>))
}

fn login(detected: &[DetectedBrowser], label: &str) -> BrowserLogin {
    detected
        .iter()
        .find(|browser| browser.label() == label)
        .unwrap_or_else(|| panic!("{label} not detected"))
        .login
        .clone()
}

#[test_log::test(switchy_async::test)]
async fn every_profile_is_listed_signed_in_signed_out_or_unreadable() {
    let home = home();
    let exporter = Arc::new(FakeExporter::default());
    exporter.answer(
        firefox(home.path()),
        Answer::Jar(session_jar(now() + 86_400)),
    );
    exporter.answer("chromium:Default", Answer::Jar(session_jar(now() - 86_400)));
    exporter.answer(
        "chromium:Profile 1",
        Answer::Jar(
            [
                line(".youtube.com", "VISITOR_INFO1_LIVE", now() + 86_400),
                line(".google.com", "NID", now() + 86_400),
            ]
            .concat(),
        ),
    );
    exporter.answer(
        "edge:Default",
        Answer::Undecryptable(96, "cannot decrypt v11 cookies: no key found"),
    );
    exporter.answer("brave:Default", Answer::NotInstalled);
    let accounts = FakeAccounts::new(Menu::Account(account()));
    let detector = detector(home.path(), &exporter, Some(accounts.clone()));

    let detected = detector.detect(&YtDlpProvisioning::System).await;
    assert_eq!(
        detected
            .iter()
            .map(DetectedBrowser::label)
            .collect::<Vec<_>>(),
        [
            "Firefox (default)",
            "Brave (Default)",
            "Chromium (Person 1)",
            "Chromium (Work)",
            "Microsoft Edge (Default)",
        ]
    );
    assert_eq!(
        login(&detected, "Firefox (default)"),
        BrowserLogin::SignedIn {
            account: Some(account())
        }
    );
    assert_eq!(
        login(&detected, "Chromium (Person 1)"),
        BrowserLogin::SignedOut {
            reason: SignedOutReason::SessionExpired
        }
    );
    assert_eq!(
        login(&detected, "Chromium (Work)"),
        BrowserLogin::SignedOut {
            reason: SignedOutReason::NoSession
        }
    );
    assert!(matches!(
        login(&detected, "Microsoft Edge (Default)"),
        BrowserLogin::Unreadable { reason: UnreadableReason::NoKey, message }
            if message.contains("96")
    ));
    assert!(matches!(
        login(&detected, "Brave (Default)"),
        BrowserLogin::Unreadable {
            reason: UnreadableReason::ExtractorMissing,
            ..
        }
    ));

    // Every profile was read with the provisioning given
    let asked = exporter.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 5);
    assert!(
        asked
            .iter()
            .all(|(_, provisioning)| *provisioning == YtDlpProvisioning::System)
    );
    // Only the signed-in profile was shown to YouTube, and only its
    // youtube.com cookies
    assert_eq!(
        accounts.shown.lock().unwrap().clone(),
        vec![vec![
            "SAPISID".to_string(),
            "__Secure-1PSID".to_string(),
            "__Secure-3PSID".to_string(),
            "LOGIN_INFO".to_string(),
            "PREF".to_string(),
        ]]
    );

    // Nothing serialized carries a cookie value
    let json = serde_json::to_string(&detected).unwrap();
    assert!(!json.contains("value-of-"), "{json}");
}

#[test_log::test(switchy_async::test)]
async fn youtube_answering_signed_out_or_not_at_all_is_said() {
    let home = home();
    let exporter = Arc::new(FakeExporter::default());
    exporter.answer(
        firefox(home.path()),
        Answer::Jar(session_jar(now() + 86_400)),
    );

    for (menu, expected) in [
        (
            Menu::SignedOut,
            BrowserLogin::SignedOut {
                reason: SignedOutReason::Rejected,
            },
        ),
        (Menu::Unreachable, BrowserLogin::SignedIn { account: None }),
        (
            Menu::Account(YoutubeAccount::default()),
            BrowserLogin::SignedIn { account: None },
        ),
    ] {
        let detected = detector(home.path(), &exporter, Some(FakeAccounts::new(menu)))
            .detect(&YtDlpProvisioning::System)
            .await;
        assert_eq!(login(&detected, "Firefox (default)"), expected);
    }

    // Without a lookup, YouTube isn't asked
    let detected = detector(home.path(), &exporter, None)
        .detect(&YtDlpProvisioning::System)
        .await;
    assert_eq!(
        login(&detected, "Firefox (default)"),
        BrowserLogin::SignedIn { account: None }
    );
}

#[test_log::test(switchy_async::test)]
async fn without_a_home_or_browsers_nothing_is_detected() {
    let exporter = Arc::new(FakeExporter::default());
    let nowhere = BrowserDetector::new(exporter.clone()).with_dirs(None);
    assert_eq!(nowhere.detect(&YtDlpProvisioning::System).await, vec![]);
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        detector(empty.path(), &exporter, None)
            .detect(&YtDlpProvisioning::System)
            .await,
        vec![]
    );
    assert!(exporter.asked.lock().unwrap().is_empty());
}

#[test_log::test(switchy_async::test)]
async fn the_uploaded_jar_has_only_a_signed_in_profiles_youtube_cookies() {
    let home = home();
    let exporter = Arc::new(FakeExporter::default());
    let firefox = firefox(home.path());
    exporter.answer(&firefox, Answer::Jar(session_jar(now() + 86_400)));
    exporter.answer("chromium:Default", Answer::Jar(session_jar(now() - 86_400)));
    exporter.answer(
        "edge:Default",
        Answer::Undecryptable(96, "cannot decrypt v11 cookies: no key found"),
    );
    exporter.answer(
        "chrome:Profile 9",
        Answer::Failed("could not find chrome cookies database in \"/x\""),
    );
    let accounts = FakeAccounts::new(Menu::Account(account()));
    let detector = detector(home.path(), &exporter, Some(accounts.clone()));
    let provisioning = YtDlpProvisioning::Path {
        path: "/opt/yt-dlp".into(),
    };

    let jar = detector
        .youtube_cookies(&firefox, &provisioning)
        .await
        .unwrap();
    let parsed = CookieJar::parse(&jar).unwrap();
    assert_eq!(
        parsed
            .cookies()
            .iter()
            .map(|cookie| (cookie.domain.as_str(), cookie.name.as_str()))
            .collect::<Vec<_>>(),
        [
            (".youtube.com", "SAPISID"),
            (".youtube.com", "__Secure-1PSID"),
            (".youtube.com", "__Secure-3PSID"),
            (".youtube.com", "LOGIN_INFO"),
            (".youtube.com", "PREF"),
        ]
    );
    assert!(parsed.is_signed_in(now()));
    assert!(!jar.contains("bank.example") && !jar.contains("google.com"));
    // Reading it for the upload doesn't ask YouTube
    assert!(accounts.shown.lock().unwrap().is_empty());
    assert_eq!(
        exporter.asked.lock().unwrap().last().unwrap(),
        &(firefox.to_string(), provisioning.clone())
    );

    let error = detector
        .youtube_cookies(&"chromium:Default".parse().unwrap(), &provisioning)
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            DetectError::SignedOut {
                reason: SignedOutReason::SessionExpired,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "chromium:Default isn't signed in to YouTube: Its YouTube sign-in expired"
    );

    let error = detector
        .youtube_cookies(&"edge:Default".parse().unwrap(), &provisioning)
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            DetectError::Unreadable {
                reason: UnreadableReason::NoKey,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(error.to_string().starts_with("Can't be read"), "{error}");

    // A profile detection didn't list is still read as asked
    let error = detector
        .youtube_cookies(&"chrome:Profile 9".parse().unwrap(), &provisioning)
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            DetectError::Unreadable {
                reason: UnreadableReason::Failed,
                ..
            }
        ),
        "{error:?}"
    );
}

/// An `InnerTube` that answers the account menu with a fixture, recording
/// the requests.
struct FakeMenu {
    fixture: &'static str,
    status: u16,
    requests: Mutex<Vec<TransportRequest>>,
}

#[async_trait]
impl Transport for FakeMenu {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        self.requests.lock().unwrap().push(request);
        let body = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/innertube")
                .join(self.fixture),
        )
        .unwrap();
        Ok(TransportResponse {
            status: self.status,
            headers: BTreeMap::new(),
            set_cookies: vec![],
            body,
        })
    }
}

fn menu(fixture: &'static str, status: u16) -> Arc<FakeMenu> {
    Arc::new(FakeMenu {
        fixture,
        status,
        requests: Mutex::default(),
    })
}

#[test_log::test(switchy_async::test)]
async fn the_account_menu_names_the_account_or_says_signed_out() {
    let jar = CookieJar::parse(&session_jar(now() + 86_400)).unwrap();

    let signed_in = menu("account_menu_signed_in.json", 200);
    let lookup = InnerTubeAccountLookup::new()
        .with_transport(signed_in.clone())
        .with_base_url("https://innertube.test/youtubei/v1");
    assert_eq!(
        lookup.account(jar.clone()).await.unwrap(),
        Some(YoutubeAccount {
            name: Some("MoosicBox Test".to_string()),
            handle: Some("@moosicboxtest".to_string()),
            photo_url: Some(
                "https://yt3.ggpht.com/example-avatar=s88-c-k-c0x00ffffff-no-rj".to_string()
            ),
        })
    );
    let requests = signed_in.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url,
        "https://innertube.test/youtubei/v1/account/account_menu?prettyPrint=false"
    );
    // Signed in with the jar: its cookies and the SAPISIDHASH
    assert!(requests[0].headers["Cookie"].contains("SAPISID=value-of-SAPISID"));
    assert!(requests[0].headers["Authorization"].starts_with("SAPISIDHASH "));

    let anonymous = menu("account_menu_anonymous.json", 200);
    let lookup = InnerTubeAccountLookup::new()
        .with_transport(anonymous)
        .with_base_url("https://innertube.test/youtubei/v1");
    assert_eq!(lookup.account(jar.clone()).await.unwrap(), None);

    let unauthorized = menu("account_menu_anonymous.json", 401);
    let lookup = InnerTubeAccountLookup::new()
        .with_transport(unauthorized)
        .with_base_url("https://innertube.test/youtubei/v1");
    assert!(matches!(
        lookup.account(jar).await,
        Err(InnerTubeError::NotSignedIn)
    ));
}

#[cfg(unix)]
mod provisioning {
    use std::{io::Write, os::unix::fs::PermissionsExt as _};

    use moosicbox_youtube::detect::local_provisioning;
    use moosicbox_youtube::extract::ytdlp::provision::{
        FetchError, ManagedInstaller, Platform, ProvisionError, ReleaseFetcher, YtDlpProvisioner,
        checksum::sha256,
    };
    use moosicbox_youtube_models::ytdlp::ReleaseChannel;
    use pretty_assertions::assert_eq;

    use super::*;

    const STABLE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
    const SCRIPT: &[u8] =
        b"#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 2026.12.01; exit 0; fi\nexit 2\n";

    /// A release server with the stable Linux binary, or nothing.
    struct Releases {
        published: bool,
        requests: Mutex<Vec<String>>,
    }

    impl Releases {
        fn get(&self, url: &str) -> Result<Vec<u8>, FetchError> {
            self.requests.lock().unwrap().push(url.to_string());
            let not_found = || FetchError::Status {
                url: url.to_string(),
                status: 404,
            };
            if !self.published {
                return Err(not_found());
            }
            if url == format!("{STABLE}/yt-dlp_linux") {
                Ok(SCRIPT.to_vec())
            } else if url == format!("{STABLE}/SHA2-256SUMS") {
                Ok(format!("{}  yt-dlp_linux\n", sha256(SCRIPT)).into_bytes())
            } else {
                Err(not_found())
            }
        }
    }

    #[async_trait]
    impl ReleaseFetcher for Releases {
        async fn fetch_text(&self, url: &str) -> Result<String, FetchError> {
            Ok(String::from_utf8(self.get(url)?).unwrap())
        }

        async fn download(
            &self,
            url: &str,
            sink: &mut (dyn Write + Send),
        ) -> Result<u64, FetchError> {
            let body = self.get(url)?;
            sink.write_all(&body).map_err(|source| FetchError::Write {
                url: url.to_string(),
                source,
            })?;
            Ok(body.len() as u64)
        }
    }

    fn provisioner(dir: &Path, published: bool) -> (YtDlpProvisioner, Arc<Releases>) {
        let releases = Arc::new(Releases {
            published,
            requests: Mutex::default(),
        });
        let installer =
            ManagedInstaller::new(dir.join("yt-dlp"), releases.clone()).with_platform(Platform {
                os: "linux",
                arch: "x86_64",
                musl: false,
            });
        (YtDlpProvisioner::with_installer(installer), releases)
    }

    #[test_log::test(switchy_async::test)]
    async fn a_yt_dlp_that_runs_is_used_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("my-yt-dlp");
        std::fs::write(&program, SCRIPT).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (provisioner, releases) = provisioner(dir.path(), true);
        let preferred = YtDlpProvisioning::Path { path: program };

        assert_eq!(
            local_provisioning(&provisioner, preferred.clone())
                .await
                .unwrap(),
            preferred
        );
        assert!(releases.requests.lock().unwrap().is_empty());
    }

    #[test_log::test(switchy_async::test)]
    async fn without_one_a_managed_release_is_downloaded() {
        let dir = tempfile::tempdir().unwrap();
        let (provisioner, releases) = provisioner(dir.path(), true);
        let missing = YtDlpProvisioning::Path {
            path: dir.path().join("missing-yt-dlp"),
        };

        let provisioning = local_provisioning(&provisioner, missing).await.unwrap();
        assert!(matches!(
            provisioning,
            YtDlpProvisioning::Managed {
                channel: ReleaseChannel::Stable,
                auto_update: false,
                ..
            }
        ));
        assert!(provisioner.program(&provisioning).is_file());
        assert!(!provisioner.is_auto_updating(ReleaseChannel::Stable));
        assert!(
            releases
                .requests
                .lock()
                .unwrap()
                .contains(&format!("{STABLE}/yt-dlp_linux"))
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn a_download_that_fails_is_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let (provisioner, _) = provisioner(dir.path(), false);
        let error = local_provisioning(
            &provisioner,
            YtDlpProvisioning::Path {
                path: dir.path().join("missing-yt-dlp"),
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ProvisionError::Fetch(_)), "{error:?}");
    }
}
