//! The auth modes against the real world: `YouTube`'s OAuth device flow
//! endpoints, and the real yt-dlp reading a (throwaway) Firefox profile.
//!
//! Ignored by default (they need the network or yt-dlp on the `PATH`): run
//! with `cargo test -p moosicbox_youtube --test auth_live -- --ignored`
//! inside the Nix shell.

use std::time::Duration;

use moosicbox_youtube::{
    auth::{
        browser::{BrowserCookiesError, export_browser_cookies},
        oauth::{OAuthClient, OAuthError},
    },
    extract::ytdlp::ProcessYtDlpRunner,
    innertube::auth::CookieJar,
};
use moosicbox_youtube_models::{auth::BrowserCookies, oauth::TokenErrorKind};

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_oauth_device_flow_endpoints_answer() {
    let client = OAuthClient::http(Duration::from_secs(30));

    let code = client.device_code().await.unwrap();
    assert!(!code.user_code.is_empty());
    assert!(
        code.verification_url.contains("google.com/device"),
        "{code:?}"
    );
    assert!(code.expires_in > 0);

    // Nobody approves it: pending
    let error = client.poll_token(&code.device_code).await.unwrap_err();
    assert!(
        matches!(&error, OAuthError::Token(e) if e.kind() == TokenErrorKind::Pending),
        "{error:?}"
    );

    let error = client.refresh("not-a-refresh-token").await.unwrap_err();
    assert!(
        matches!(&error, OAuthError::Token(e) if e.kind() == TokenErrorKind::InvalidGrant),
        "{error:?}"
    );
}

#[ignore = "live: needs yt-dlp on the PATH"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_yt_dlp_exports_a_firefox_profile() {
    // A throwaway Firefox profile with two YouTube cookies
    let profile = tempfile::tempdir().unwrap();
    let database = switchy_database_connection::init_sqlite_rusqlite(Some(
        &profile.path().join("cookies.sqlite"),
    ))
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
    database
        .exec_raw(
            "INSERT INTO moz_cookies (name, value, host, path, expiry, isSecure, isHttpOnly) \
             VALUES ('SAPISID', 'live-sapisid', '.youtube.com', '/', 1900000000, 1, 0), \
                    ('SID', 'live-sid', '.youtube.com', '/', 1900000000, 1, 1)",
        )
        .await
        .unwrap();
    drop(database);

    let runner = ProcessYtDlpRunner::system();
    let browser: BrowserCookies = format!("firefox:{}", profile.path().display())
        .parse()
        .unwrap();
    let contents = export_browser_cookies(&runner, &browser, Duration::from_secs(60))
        .await
        .unwrap();
    let jar = CookieJar::parse(&contents).unwrap();
    assert!(jar.is_signed_in(1_800_000_000), "{jar:?}");
    assert_eq!(
        jar.value("SID", CookieJar::YOUTUBE_HOST, "/", 1_800_000_000),
        Some("live-sid")
    );

    // A profile that isn't there
    let missing: BrowserCookies = format!("firefox:{}", profile.path().join("gone").display())
        .parse()
        .unwrap();
    let error = export_browser_cookies(&runner, &missing, Duration::from_secs(60))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, BrowserCookiesError::Failed { message, .. }
            if message.contains("could not find firefox cookies database")),
        "{error:?}"
    );
}
