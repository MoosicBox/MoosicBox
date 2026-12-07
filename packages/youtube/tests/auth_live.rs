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

/// A made-up signed-in jar: `YouTube` doesn't know the session, so it clears
/// it (and yt-dlp says so) when yt-dlp uses it.
const MADE_UP_SESSION: &str = "# Netscape HTTP Cookie File\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tmadeupsapisid/AAAAAAAAAAAA\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\t__Secure-3PAPISID\tmadeupsapisid/AAAAAAAAAAAA\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\tLOGIN_INFO\tmadeuplogininfo\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSID\tmadeupsid\n";

#[ignore = "live: needs the network, YouTube, and yt-dlp on the PATH"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_yt_dlp_rotations_are_merged_and_a_dead_session_needs_a_reconnect() {
    use std::sync::Arc;

    use moosicbox_youtube::{
        auth::{AuthOptions, YoutubeAuth},
        db::get_youtube_config,
        extract::{
            ExtractContext, StreamExtractor as _,
            ytdlp::{ProfileYtDlpExtractor, provision::YtDlpProvisioner},
        },
    };
    use moosicbox_youtube_models::{auth::CookieSource, health::AuthHealth};
    use switchy_database::profiles::LibraryDatabase;

    // The simulated clock (a dev-dependency feature) reads real time here
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    switchy_time::simulator::set_epoch_offset(u64::try_from(now.as_millis()).unwrap());
    switchy_time::simulator::reset_step();
    let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library(&*database).await.unwrap();
    let db: LibraryDatabase = Arc::new(database).into();
    let auth = YoutubeAuth::new(
        db.clone(),
        AuthOptions::new(OAuthClient::http(Duration::from_secs(30)))
            .with_cookie_save_delay(Duration::from_secs(3600)),
    )
    .await
    .unwrap();
    auth.submit_cookies(MADE_UP_SESSION).await.unwrap();

    let managed = tempfile::tempdir().unwrap();
    let extractor = ProfileYtDlpExtractor::new(
        auth.clone(),
        Arc::new(YtDlpProvisioner::new(managed.path()).unwrap()),
    );
    let context = ExtractContext::from_config(&auth.config().await.unwrap());
    extractor.extract("SkVqJ1SGeL0", &context).await.unwrap();

    // YouTube cleared the made-up session: reconnect
    assert!(
        matches!(auth.health(), AuthHealth::NeedsReconnect { .. }),
        "{:?}",
        auth.health()
    );
    // ...and what it set and cleared is saved
    assert!(auth.save_rotated_cookies().await.unwrap());
    let Some(CookieSource::Netscape { contents }) = get_youtube_config(&db, None)
        .await
        .unwrap()
        .unwrap()
        .settings
        .cookies
    else {
        panic!("a stored jar");
    };
    let jar = CookieJar::parse(&contents).unwrap();
    let names = jar
        .cookies()
        .iter()
        .map(|cookie| cookie.name.as_str())
        .collect::<Vec<_>>();
    assert!(!names.contains(&"LOGIN_INFO"), "{names:?}");
    assert!(!names.contains(&"SAPISID"), "{names:?}");
    assert!(names.contains(&"YSC"), "{names:?}");
}
