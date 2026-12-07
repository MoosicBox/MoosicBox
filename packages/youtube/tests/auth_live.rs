//! The auth modes against the real world: `YouTube`'s OAuth device flow
//! endpoints, the account requests' client fallback (`WEB`, then
//! `TVHTML5`), and the real yt-dlp reading a (throwaway) Firefox profile.
//!
//! Ignored by default (they need the network or yt-dlp on the `PATH`): run
//! with `cargo test -p moosicbox_youtube --test auth_live -- --ignored`
//! inside the Nix shell. `live_device_flow_sign_in_syncs_the_account` also
//! needs a person to approve the sign-in on their phone: run it alone with
//! `-- --ignored --nocapture live_device_flow`.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_api_auth::poll::AuthorizationRequest;
use moosicbox_youtube::{
    auth::{
        AuthOptions, YoutubeAuth,
        browser::{BrowserCookiesError, export_browser_cookies},
        oauth::{OAuthClient, OAuthError},
    },
    extract::ytdlp::ProcessYtDlpRunner,
    innertube::{
        ClientContext, InnerTubeClient, InnerTubeError,
        auth::{
            CookieJar, CredentialSource, Credentials, CredentialsError, ResponseReport,
            SessionSignal,
        },
        parse,
        transport::{HttpTransport, Transport as _, TransportRequest},
    },
};
use moosicbox_youtube_models::{
    auth::{AccountClient, AuthMode, BrowserCookies},
    health::AuthHealth,
    oauth::{TokenErrorKind, user_code_in},
};
use serde_json::json;
use switchy_database::profiles::LibraryDatabase;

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

/// A bearer token nobody issued, recording what the client reports.
#[derive(Default)]
struct MadeUpToken {
    reports: Mutex<Vec<SessionSignal>>,
    works: Mutex<Vec<AccountClient>>,
}

#[async_trait]
impl CredentialSource for MadeUpToken {
    async fn credentials(&self) -> Result<Credentials, CredentialsError> {
        Ok(Credentials::Bearer("ya29.not-a-token".into()))
    }

    async fn report(&self, report: ResponseReport) {
        self.reports.lock().unwrap().push(report.session);
    }

    async fn account_client_works(&self, client: AccountClient) {
        self.works.lock().unwrap().push(client);
    }
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_a_token_both_clients_reject_is_signed_out_and_public_pages_still_show() {
    let token = Arc::new(MadeUpToken::default());
    let client = InnerTubeClient::builder()
        .credentials(token.clone())
        .build()
        .unwrap();

    // Both the web and the TV client answer 401 to the token
    let error = client.liked_videos().await.unwrap_err();
    assert!(matches!(error, InnerTubeError::NotSignedIn), "{error:?}");
    assert_eq!(*token.reports.lock().unwrap(), [SessionSignal::SignedOut]);
    assert_eq!(*token.works.lock().unwrap(), []);

    // A public playlist still shows (without the token), and so does search
    let page = client
        .playlist("PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB")
        .await
        .unwrap();
    assert!(!page.page.items.is_empty());
    let results = client
        .search(
            "blender open movie",
            moosicbox_youtube_models::innertube::SearchFilter::All,
        )
        .await
        .unwrap();
    assert!(!results.page.items.is_empty());
    assert_eq!(
        *token.reports.lock().unwrap(),
        [SessionSignal::SignedOut, SessionSignal::SignedOut],
        "only the account requests told anything"
    );
}

#[ignore = "live: needs the network and YouTube"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_the_tv_client_parses_a_public_playlist() {
    let context = ClientContext::tv();
    let transport = HttpTransport::new(Duration::from_secs(30)).unwrap();
    let request = |body: serde_json::Value| {
        let mut body = body;
        body["context"] = json!({"client": {
            "clientName": context.client_name,
            "clientVersion": context.client_version,
            "hl": "en",
            "gl": "US",
        }});
        TransportRequest {
            url: "https://www.youtube.com/youtubei/v1/browse?prettyPrint=false".into(),
            headers: [
                ("Content-Type", "application/json"),
                ("User-Agent", context.user_agent.as_str()),
                ("X-YouTube-Client-Name", context.client_id.as_str()),
                ("X-YouTube-Client-Version", context.client_version.as_str()),
            ]
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
            body,
        }
    };

    let response = transport
        .post(request(
            json!({"browseId": "VLPLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    let response: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    let page = parse::tv::playlist(&response, "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB").unwrap();
    assert_eq!(page.playlist.title, "Blender Today LIVE");
    assert!(page.page.items.len() >= 10, "{}", page.page.items.len());
    assert!(page.page.items.iter().all(|video| video.channel.is_some()));
    let token = page.page.continuation.expect("a continuation");

    let response = transport
        .post(request(json!({"continuation": token})))
        .await
        .unwrap();
    let response: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert!(!parse::tv::video_continuation(&response).items.is_empty());

    // Signed out, the subscriptions page is a sign-in prompt
    let response = transport
        .post(request(json!({"browseId": "FEsubscriptions"})))
        .await
        .unwrap();
    let response: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert!(parse::is_sign_in_prompt(&response));
}

/// The manual check of spec/youtube Phase 14: a person approves the sign-in
/// on their phone, then the account's liked videos, subscriptions, and
/// playlists are read through whichever client takes the token.
#[ignore = "manual: a person approves the sign-in on their phone"]
#[test_log::test(switchy_async::test(real_time))]
async fn live_device_flow_sign_in_syncs_the_account() {
    let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library(&*database).await.unwrap();
    let db: LibraryDatabase = Arc::new(database).into();
    let auth = YoutubeAuth::new(
        db,
        AuthOptions::new(OAuthClient::http(Duration::from_secs(30))),
    )
    .await
    .unwrap();

    // The sign-in an anonymous profile offers is the device flow
    let poll = auth.api_auth().as_poll().expect("the device flow").clone();
    let authorization = poll.start(AuthorizationRequest::default()).await.unwrap();
    let code = user_code_in(&authorization.url).expect("the URL carries the code");
    println!(
        "\nOpen {} on your phone (or enter {code} at https://www.google.com/device) and \
         approve the sign-in. Waiting up to 15 minutes...\n",
        authorization.url
    );
    assert!(
        poll.wait_for_authorization(&authorization.device_code)
            .await
            .unwrap(),
        "the sign-in wasn't approved in time"
    );
    assert_eq!(auth.mode(), AuthMode::OAuth);
    println!("Signed in");

    let client = InnerTubeClient::builder()
        .credentials(Arc::new(auth.clone()))
        .build()
        .unwrap();
    let liked = client.liked_videos_paged(0, 100).await.unwrap();
    println!("Liked videos: {} (of {:?})", liked.len(), liked.total());
    let subscriptions = client.subscriptions_paged(0, 100).await.unwrap();
    println!(
        "Subscriptions: {} (of {:?})",
        subscriptions.len(),
        subscriptions.total()
    );
    let playlists = client.user_playlists_paged(0, 100).await.unwrap();
    println!(
        "Playlists: {} (of {:?})",
        playlists.len(),
        playlists.total()
    );

    let status = auth.status().await.unwrap();
    println!("Account requests go through: {:?}", status.account_client);
    assert!(status.account_client.is_some());
    assert_eq!(status.health, AuthHealth::Ok);
    assert!(
        !liked.is_empty() || !subscriptions.is_empty() || !playlists.is_empty(),
        "the account has nothing: like a video, subscribe to a channel, or save a playlist first"
    );

    auth.logout().await.unwrap();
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
