//! Browser login detection against the real world: the real yt-dlp reading
//! throwaway Firefox profiles (signed out, never signed in, and a made-up
//! session `YouTube` answers signed out), and this machine's own browsers.
//!
//! Ignored by default (they need yt-dlp on the `PATH`, and the network):
//! run with `cargo test -p moosicbox_youtube --test detect_live --
//! --ignored --nocapture` inside the Nix shell. Nothing printed carries a
//! cookie value: only the profiles and what was found.

use std::{path::Path, sync::Arc, time::UNIX_EPOCH};

use moosicbox_youtube::{
    detect::{BrowserDetector, BrowserDirs},
    extract::ytdlp::provision::YtDlpProvisioner,
};
use moosicbox_youtube_models::{
    detect::{BrowserLogin, DetectedBrowser, SignedOutReason},
    ytdlp::YtDlpProvisioning,
};
use pretty_assertions::assert_eq;

/// Makes the simulated clock (a dev-dependency feature) read real time.
fn real_clock() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap();
    switchy_time::simulator::set_epoch_offset(u64::try_from(now.as_millis()).unwrap());
    switchy_time::simulator::reset_step();
    now.as_secs()
}

/// A throwaway Firefox profile in `dir` with `cookies`: `(host, name,
/// expiry)`.
async fn firefox_profile(dir: &Path, cookies: &[(&str, &str, u64)]) {
    std::fs::create_dir_all(dir).unwrap();
    let database =
        switchy_database_connection::init_sqlite_rusqlite(Some(&dir.join("cookies.sqlite")))
            .unwrap();
    database
        .exec_raw(
            "CREATE TABLE moz_cookies (id INTEGER PRIMARY KEY, originAttributes TEXT NOT NULL \
             DEFAULT '', name TEXT, value TEXT, host TEXT, path TEXT, expiry INTEGER, \
             lastAccessed INTEGER, creationTime INTEGER, isSecure INTEGER, isHttpOnly INTEGER, \
             inBrowserElement INTEGER DEFAULT 0, sameSite INTEGER DEFAULT 0, rawSameSite \
             INTEGER DEFAULT 0, schemeMap INTEGER DEFAULT 0)",
        )
        .await
        .unwrap();
    for (host, name, expiry) in cookies {
        database
            .exec_raw(&format!(
                "INSERT INTO moz_cookies (name, value, host, path, expiry, isSecure, isHttpOnly) \
                 VALUES ('{name}', 'made-up-{name}', '{host}', '/', {expiry}, 1, 0)"
            ))
            .await
            .unwrap();
    }
}

fn describe(browser: &DetectedBrowser) -> String {
    let state = match &browser.login {
        BrowserLogin::SignedIn { account } => format!(
            "signed in as {}",
            account
                .as_ref()
                .and_then(|account| account.display_name())
                .unwrap_or("an unknown account")
        ),
        BrowserLogin::SignedOut { reason } => format!("signed out: {}", reason.message()),
        BrowserLogin::Unreadable { reason, message } => {
            format!("unreadable ({reason:?}): {}: {message}", reason.message())
        }
    };
    format!("{} [{}]: {state}", browser.label(), browser.browser.browser)
}

fn provisioner() -> Arc<YtDlpProvisioner> {
    let dir = tempfile::tempdir().unwrap();
    Arc::new(YtDlpProvisioner::new(dir.keep()).unwrap())
}

#[ignore = "live: needs yt-dlp on the PATH and the network"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_detection_reads_throwaway_firefox_profiles() {
    let now = real_clock();
    let home = tempfile::tempdir().unwrap();
    let firefox = home.path().join(".mozilla/firefox");
    std::fs::create_dir_all(&firefox).unwrap();
    std::fs::write(
        firefox.join("profiles.ini"),
        "[Profile0]\nName=signed-out\nIsRelative=1\nPath=a.signed-out\n\n\
         [Profile1]\nName=never\nIsRelative=1\nPath=b.never\n\n\
         [Profile2]\nName=made-up\nIsRelative=1\nPath=c.made-up\n",
    )
    .unwrap();
    let expired = now - 86_400;
    let later = now + 86_400 * 30;
    firefox_profile(
        &firefox.join("a.signed-out"),
        &[
            (".youtube.com", "SAPISID", expired),
            (".youtube.com", "__Secure-1PSID", expired),
            (".youtube.com", "__Secure-3PSID", expired),
            (".youtube.com", "PREF", later),
        ],
    )
    .await;
    firefox_profile(
        &firefox.join("b.never"),
        &[
            (".youtube.com", "VISITOR_INFO1_LIVE", later),
            (".example.com", "other", later),
        ],
    )
    .await;
    firefox_profile(
        &firefox.join("c.made-up"),
        &[
            (".youtube.com", "SAPISID", later),
            (".youtube.com", "__Secure-3PAPISID", later),
            (".youtube.com", "__Secure-1PSID", later),
            (".youtube.com", "__Secure-3PSID", later),
            (".youtube.com", "LOGIN_INFO", later),
        ],
    )
    .await;

    let detector = BrowserDetector::with_provisioner(provisioner())
        .with_dirs(Some(BrowserDirs::linux(home.path())));
    let detected = detector.detect(&YtDlpProvisioning::System).await;
    for browser in &detected {
        println!("{}", describe(browser));
    }
    assert_eq!(
        detected
            .iter()
            .map(|browser| (browser.label(), browser.login.clone()))
            .collect::<Vec<_>>(),
        vec![
            (
                "Firefox (signed-out)".to_string(),
                BrowserLogin::SignedOut {
                    reason: SignedOutReason::SessionExpired
                }
            ),
            (
                "Firefox (never)".to_string(),
                BrowserLogin::SignedOut {
                    reason: SignedOutReason::NoSession
                }
            ),
            // YouTube doesn't know the made-up session
            (
                "Firefox (made-up)".to_string(),
                BrowserLogin::SignedOut {
                    reason: SignedOutReason::Rejected
                }
            ),
        ]
    );
}

/// The manual check: this machine's browsers, read only (yt-dlp copies
/// each cookie database before reading it). It prints what it finds.
#[ignore = "live: reads this machine's browser profiles with yt-dlp on the PATH"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_detection_lists_this_machines_browsers() {
    real_clock();
    let detector = BrowserDetector::with_provisioner(provisioner());
    let profiles = detector.profiles();
    let detected = detector.detect(&YtDlpProvisioning::System).await;
    println!("{} browser profile(s):", detected.len());
    for browser in &detected {
        println!("  {}", describe(browser));
    }
    assert_eq!(detected.len(), profiles.len());
    assert_eq!(
        detected
            .iter()
            .map(|browser| &browser.browser)
            .collect::<Vec<_>>(),
        profiles
            .iter()
            .map(|profile| &profile.browser)
            .collect::<Vec<_>>()
    );
}
