//! The auth modes on a sqlite profile: each mode's `ApiAuth`, its sign-in
//! persisted and read back by a new `YoutubeAuth` (encrypted at rest with a
//! key), the `InnerTube` headers each mode produces (`SAPISIDHASH`, `Bearer`,
//! none), signing out, OAuth token refresh, browser cookies through a fake
//! exporter, and the PO-token setting.

#![allow(clippy::too_many_lines)]

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_api_auth::{AuthState, poll::AuthorizationRequest, secret::SecretFormError};
use moosicbox_youtube::{
    auth::{
        AuthOptions, BrowserCookieExporter, COOKIES_FIELD, OAUTH_POLL_INTERVAL, YoutubeAuth,
        YoutubeAuthError, YoutubeAuths,
        account::ACCOUNT_RETRY_AFTER,
        oauth::{OAuthClient, OAuthClientConfig, OAuthError},
    },
    db::{get_youtube_config, save_youtube_settings},
    innertube::{
        ORIGIN,
        auth::{CookieJar, CredentialSource as _, Credentials},
        transport::{Transport, TransportError, TransportRequest, TransportResponse},
    },
    secrets::{SecretKey, is_sealed},
};
use moosicbox_youtube_models::{
    auth::{
        AuthMode, BrowserCookies, CookieSource, OAuthTokens, PoTokenConfig, SignInMethod,
        UnsupportedBrowserError,
    },
    config::{YoutubeConfigError, YoutubeConfigLayer},
    innertube::YoutubeAccount,
    status::{DeviceSignIn, PoTokenKind},
    ytdlp::YtDlpProvisioning,
};
use pretty_assertions::assert_eq;
use switchy_database::profiles::LibraryDatabase;

const NOW_MS: u64 = 1_700_000_000_000;

/// A jar signed in to YouTube.
const SIGNED_IN_JAR: &str = "# Netscape HTTP Cookie File\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tSAPISIDvalue\n\
     #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1900000000\tSID\tsid\n";

/// A jar with YouTube cookies, but none that sign in.
const SIGNED_OUT_JAR: &str = ".youtube.com\tTRUE\t/\tTRUE\t1900000000\tPREF\tf6=40000000\n";

/// sha1("1700000000 SAPISIDvalue https://www.youtube.com")
const SAPISIDHASH: &str = "SAPISIDHASH 1700000000_0a4ca0ae5507d5981e6bb5ebe0f2ce2ab998ee51";

async fn library_db() -> LibraryDatabase {
    switchy_time::simulator::set_epoch_offset(NOW_MS);
    switchy_time::simulator::reset_step();
    let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library(&*database).await.unwrap();
    Arc::new(database).into()
}

fn key() -> SecretKey {
    SecretKey::from_bytes([42; 32])
}

/// The OAuth endpoints: queued answers, recorded requests.
#[derive(Default)]
struct FakeOAuth {
    answers: Mutex<VecDeque<(u16, &'static str)>>,
    requests: Mutex<Vec<TransportRequest>>,
}

impl FakeOAuth {
    fn answer(&self, status: u16, body: &'static str) {
        self.answers.lock().unwrap().push_back((status, body));
    }

    fn requests(&self) -> Vec<TransportRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Transport for FakeOAuth {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        self.requests.lock().unwrap().push(request);
        let (status, body) = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| TransportError::new("no answer queued"))?;
        Ok(TransportResponse::new(status, body))
    }
}

/// A browser exporter answering a fixed jar (or failing), counting exports.
struct FakeExporter {
    jar: Result<&'static str, &'static str>,
    exports: Mutex<Vec<(String, YtDlpProvisioning)>>,
}

impl FakeExporter {
    fn new(jar: Result<&'static str, &'static str>) -> Arc<Self> {
        Arc::new(Self {
            jar,
            exports: Mutex::default(),
        })
    }

    fn exports(&self) -> usize {
        self.exports.lock().unwrap().len()
    }
}

#[async_trait]
impl BrowserCookieExporter for FakeExporter {
    async fn export(
        &self,
        browser: &BrowserCookies,
        provisioning: &YtDlpProvisioning,
    ) -> Result<String, String> {
        self.exports
            .lock()
            .unwrap()
            .push((browser.to_string(), provisioning.clone()));
        self.jar.map(str::to_string).map_err(str::to_string)
    }
}

struct Setup {
    db: LibraryDatabase,
    oauth: Arc<FakeOAuth>,
    exporter: Arc<FakeExporter>,
    options: AuthOptions,
}

impl Setup {
    async fn new() -> Self {
        Self::with(Some(key()), None, FakeExporter::new(Ok(SIGNED_IN_JAR))).await
    }

    async fn with(
        key: Option<SecretKey>,
        file_layer: Option<YoutubeConfigLayer>,
        exporter: Arc<FakeExporter>,
    ) -> Self {
        let db = library_db().await;
        let oauth = Arc::new(FakeOAuth::default());
        let options = AuthOptions::new(OAuthClient::new(
            oauth.clone(),
            OAuthClientConfig {
                base_url: "https://oauth.test/o/oauth2".into(),
                ..OAuthClientConfig::default()
            },
        ))
        .with_secret_key(key)
        .with_file_layer(file_layer)
        .with_browser_exporter(exporter.clone());
        Self {
            db,
            oauth,
            exporter,
            options,
        }
    }

    async fn auth(&self) -> YoutubeAuth {
        YoutubeAuth::new(self.db.clone(), self.options.clone())
            .await
            .unwrap()
    }

    async fn stored(&self, column: &str) -> Option<String> {
        use moosicbox_json_utils::database::ToValue as _;

        self.db
            .select("youtube_config")
            .execute(&*self.db)
            .await
            .unwrap()
            .first()
            .and_then(|row| row.to_value::<Option<String>>(column).unwrap())
    }
}

/// The headers an `InnerTube` request to `guide` carries with `credentials`.
fn headers(credentials: &Credentials) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    credentials.apply(
        &mut headers,
        ORIGIN,
        CookieJar::YOUTUBE_HOST,
        "/youtubei/v1/guide",
        NOW_MS / 1000,
    );
    headers
}

fn form(contents: &str) -> BTreeMap<String, String> {
    BTreeMap::from([(COOKIES_FIELD.to_string(), contents.to_string())])
}

#[test_log::test(switchy_async::test)]
async fn an_anonymous_profile_offers_the_device_flow_and_the_cookies_form() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;

    assert_eq!(auth.mode(), AuthMode::Anonymous);
    // Signing in with the phone is the primary way
    assert!(auth.api_auth().as_poll().is_some());
    assert_eq!(auth.api_auth().state(), AuthState::NotConfigured);
    assert!(!auth.api_auth().validate_credentials().await.unwrap());
    let api_auth = auth.api_auth_for(SignInMethod::Secret);
    let secret = api_auth.as_secret().expect("the cookies form");
    assert_eq!(secret.fields().len(), 1);
    let field = &secret.fields()[0];
    assert_eq!(field.name, COOKIES_FIELD);
    assert!(field.multiline && field.secret && field.required);
    assert!(secret.instructions().unwrap().contains("cookies.txt"));
    assert_eq!(api_auth.state(), AuthState::NotConfigured);
    assert!(api_auth.can_logout());

    let credentials = auth.credentials().await.unwrap();
    assert_eq!(credentials, Credentials::Anonymous);
    assert!(headers(&credentials).is_empty());

    let status = auth.status().await.unwrap();
    assert_eq!(status.sign_in, SignInMethod::Poll);
    assert!(status.credentials_encrypted);
    assert_eq!(status.account_client, None);
}

#[test_log::test(switchy_async::test)]
async fn pasted_cookies_sign_in_persist_encrypted_and_sign_requests() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;

    assert!(
        auth.api_auth_for(SignInMethod::Secret)
            .submit_secret(form(SIGNED_IN_JAR))
            .await
            .unwrap()
    );

    assert_eq!(auth.mode(), AuthMode::Cookies);
    assert_eq!(auth.api_auth().state(), AuthState::Authenticated);
    // Stored sealed, in cookies mode
    let stored = setup.stored("cookies").await.unwrap();
    assert!(is_sealed(&stored), "{stored}");
    assert!(!stored.contains("SAPISIDvalue"));
    assert_eq!(setup.stored("auth_mode").await.as_deref(), Some("COOKIES"));

    // Requests carry the jar and its SAPISIDHASH
    let headers = headers(&auth.credentials().await.unwrap());
    assert_eq!(
        headers.get("Cookie").map(String::as_str),
        Some("SAPISID=SAPISIDvalue; SID=sid")
    );
    assert_eq!(
        headers.get("Authorization").map(String::as_str),
        Some(SAPISIDHASH)
    );
    assert_eq!(headers.get("X-Origin").map(String::as_str), Some(ORIGIN));

    // A new sign-in on the same profile (a restart) reads it back
    let restarted = setup.auth().await;
    assert_eq!(restarted.mode(), AuthMode::Cookies);
    assert_eq!(restarted.api_auth().state(), AuthState::Authenticated);
    assert!(restarted.api_auth().validate_credentials().await.unwrap());
    assert_eq!(
        get_youtube_config(&setup.db, Some(&key()))
            .await
            .unwrap()
            .unwrap()
            .settings
            .cookies,
        Some(CookieSource::Netscape {
            contents: SIGNED_IN_JAR.into(),
        })
    );
    let status = restarted.status().await.unwrap();
    assert!(status.cookies_active);
    assert!(!format!("{status:?}{restarted:?}").contains("SAPISIDvalue"));

    // An uploaded jar replaces it the same way
    let status = auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    assert_eq!(status.mode, AuthMode::Cookies);
}

#[test_log::test(switchy_async::test)]
async fn cookies_that_dont_sign_in_are_refused() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;

    // Not a jar: the form's sign-in fails with the reason
    let form_auth = auth.api_auth_for(SignInMethod::Secret);
    let error = form_auth
        .submit_secret(form("not a cookie file"))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("Netscape cookies.txt"),
        "{error}"
    );
    assert!(matches!(form_auth.state(), AuthState::Failed { .. }));

    // A jar without sign-in cookies
    let error = auth.submit_cookies(SIGNED_OUT_JAR).await.unwrap_err();
    assert!(matches!(error, YoutubeAuthError::NotSignedIn), "{error:?}");
    assert!(error.is_invalid_request());

    // A form without the field never reaches the provider
    let error = form_auth.submit_secret(BTreeMap::new()).await.unwrap_err();
    assert!(error.to_string().contains("is required"), "{error}");
    let error = form_auth
        .submit_secret(BTreeMap::from([("jar".to_string(), "x".to_string())]))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        SecretFormError::UnknownField("jar".into()).to_string()
    );

    // Nothing was stored
    assert_eq!(setup.stored("cookies").await, None);
    assert_eq!(auth.mode(), AuthMode::Anonymous);
}

#[test_log::test(switchy_async::test)]
async fn signing_out_clears_credentials_and_signs_requests_out() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    save_youtube_settings(
        &setup.db,
        Some(&key()),
        &YoutubeConfigLayer {
            auth_mode: Some(AuthMode::Cookies),
            cookies: Some(CookieSource::Netscape {
                contents: SIGNED_IN_JAR.into(),
            }),
            po_token: Some(PoTokenConfig::Static("kept".into())),
            ..YoutubeConfigLayer::default()
        },
    )
    .await
    .unwrap();

    // The generic sign-out (`DELETE /media-api/auth`)
    auth.api_auth().logout().await.unwrap();

    assert_eq!(auth.mode(), AuthMode::Anonymous);
    assert_eq!(auth.api_auth().state(), AuthState::NotConfigured);
    assert_eq!(auth.credentials().await.unwrap(), Credentials::Anonymous);
    assert_eq!(setup.stored("cookies").await, None);
    assert_eq!(setup.stored("auth_mode").await, None);
    // Other settings stay
    assert_eq!(
        setup.stored("po_token").await.as_deref(),
        Some("STATIC:kept")
    );

    // YoutubeAuth's own sign-out does the same, and twice is fine
    auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    let status = auth.logout().await.unwrap();
    assert_eq!(status.mode, AuthMode::Anonymous);
    assert_eq!(status.cookies, None);
    auth.logout().await.unwrap();
}

#[test_log::test(switchy_async::test)]
async fn cookies_the_server_config_gives_still_apply_after_signing_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cookies.txt");
    std::fs::write(&path, SIGNED_IN_JAR).unwrap();
    let setup = Setup::with(
        None,
        Some(YoutubeConfigLayer {
            cookies: Some(CookieSource::File { path: path.clone() }),
            ..YoutubeConfigLayer::default()
        }),
        FakeExporter::new(Ok(SIGNED_IN_JAR)),
    )
    .await;

    let auth = setup.auth().await;
    assert_eq!(auth.mode(), AuthMode::Cookies);
    assert_eq!(auth.api_auth().state(), AuthState::Authenticated);
    assert_eq!(
        headers(&auth.credentials().await.unwrap())
            .get("Authorization")
            .map(String::as_str),
        Some(SAPISIDHASH)
    );
    assert!(!auth.status().await.unwrap().credentials_encrypted);

    let status = auth.logout().await.unwrap();
    assert_eq!(status.mode, AuthMode::Cookies);

    // A cookie file that disappears fails the sign-in with the reason
    std::fs::remove_file(&path).unwrap();
    let error = auth.refresh().await;
    assert!(error.is_ok(), "the settings themselves are fine");
    let AuthState::Failed { message } = auth.api_auth_for(SignInMethod::Secret).state() else {
        panic!("{:?}", auth.api_auth().state());
    };
    assert!(message.contains(&path.display().to_string()), "{message}");
    let error = auth.credentials().await.unwrap_err();
    assert!(error.0.contains("Couldn't read the cookie file"), "{error}");
}

#[test_log::test(switchy_async::test)]
async fn credentials_sealed_with_a_lost_key_fail_until_replaced() {
    let setup = Setup::new().await;
    setup
        .auth()
        .await
        .submit_cookies(SIGNED_IN_JAR)
        .await
        .unwrap();

    // The server comes back without its key
    let keyless = Setup {
        options: setup.options.clone().with_secret_key(None),
        ..setup
    };
    let auth = keyless.auth().await;
    let AuthState::Failed { message } = auth.api_auth().state() else {
        panic!("{:?}", auth.api_auth().state());
    };
    assert!(message.contains("no secret key"), "{message}");
    assert!(auth.status().await.is_err());

    // Signing out (no key needed) and in again recovers
    auth.api_auth().logout().await.unwrap();
    assert!(
        auth.api_auth_for(SignInMethod::Secret)
            .submit_secret(form(SIGNED_IN_JAR))
            .await
            .unwrap()
    );
    assert!(!is_sealed(&keyless.stored("cookies").await.unwrap()));
    assert_eq!(auth.status().await.unwrap().mode, AuthMode::Cookies);
}

#[test_log::test(switchy_async::test)]
async fn plain_credentials_are_encrypted_when_a_key_appears() {
    let keyless = Setup::with(None, None, FakeExporter::new(Ok(SIGNED_IN_JAR))).await;
    keyless
        .auth()
        .await
        .submit_cookies(SIGNED_IN_JAR)
        .await
        .unwrap();
    assert!(!is_sealed(&keyless.stored("cookies").await.unwrap()));

    let keyed = Setup {
        options: keyless.options.clone().with_secret_key(Some(key())),
        ..keyless
    };
    let auth = keyed.auth().await;
    assert!(is_sealed(&keyed.stored("cookies").await.unwrap()));
    assert_eq!(auth.api_auth().state(), AuthState::Authenticated);
}

#[test_log::test(switchy_async::test)]
async fn browser_cookies_are_read_checked_and_persisted() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;

    let status = auth
        .set_browser_cookies("Firefox:default".parse().unwrap())
        .await
        .unwrap();
    assert_eq!(status.mode, AuthMode::BrowserCookies);
    assert_eq!(status.sign_in, SignInMethod::None);
    assert_eq!(auth.mode(), AuthMode::BrowserCookies);
    // Nothing to fill in: the browser is a server setting
    assert!(auth.api_auth().as_secret().is_none());
    assert!(auth.api_auth().as_poll().is_none());
    assert_eq!(auth.api_auth().state(), AuthState::Authenticated);
    assert_eq!(
        *setup.exporter.exports.lock().unwrap(),
        [("firefox:default".to_string(), YtDlpProvisioning::System)]
    );

    // InnerTube reads the exported jar, which is kept for a while
    let headers = headers(&auth.credentials().await.unwrap());
    assert_eq!(
        headers.get("Authorization").map(String::as_str),
        Some(SAPISIDHASH)
    );
    assert_eq!(setup.exporter.exports(), 1);
    switchy_time::simulator::set_epoch_offset(NOW_MS + 31 * 60 * 1000);
    auth.credentials().await.unwrap();
    assert_eq!(setup.exporter.exports(), 2, "exported again after 30 min");

    // Persisted (sealed: a profile path is private too)
    assert!(is_sealed(&setup.stored("cookies").await.unwrap()));
    let restarted = setup.auth().await;
    assert_eq!(restarted.mode(), AuthMode::BrowserCookies);
    assert_eq!(restarted.api_auth().state(), AuthState::Authenticated);
    assert!(restarted.api_auth().validate_credentials().await.unwrap());

    // Signing out
    restarted.api_auth().logout().await.unwrap();
    assert_eq!(restarted.mode(), AuthMode::Anonymous);
    assert_eq!(setup.stored("cookies").await, None);
}

#[test_log::test(switchy_async::test)]
async fn unusable_browsers_are_refused_before_anything_is_saved() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;

    // yt-dlp doesn't support them: not even tried
    for (browser, expected) in [
        (
            BrowserCookies::new("netscape"),
            UnsupportedBrowserError::Browser("netscape".into()),
        ),
        (
            "chrome+wallet".parse().unwrap(),
            UnsupportedBrowserError::Keyring("WALLET".into()),
        ),
    ] {
        let error = auth.set_browser_cookies(browser).await.unwrap_err();
        assert!(
            matches!(&error, YoutubeAuthError::UnsupportedBrowser(e) if *e == expected),
            "{error:?}"
        );
        assert!(error.is_invalid_request());
    }
    assert_eq!(setup.exporter.exports(), 0);

    // The browser has no YouTube sign-in
    let signed_out = Setup::with(Some(key()), None, FakeExporter::new(Ok(SIGNED_OUT_JAR))).await;
    let error = signed_out
        .auth()
        .await
        .set_browser_cookies(BrowserCookies::new("chrome"))
        .await
        .unwrap_err();
    assert!(matches!(error, YoutubeAuthError::NotSignedIn), "{error:?}");
    assert_eq!(signed_out.stored("cookies").await, None);

    // yt-dlp can't read it
    let failing = Setup::with(
        Some(key()),
        None,
        FakeExporter::new(Err("could not find firefox cookies database")),
    )
    .await;
    let error = failing
        .auth()
        .await
        .set_browser_cookies(BrowserCookies::new("firefox"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, YoutubeAuthError::BrowserCookies(m) if m.contains("cookies database")),
        "{error:?}"
    );
    assert_eq!(failing.stored("cookies").await, None);

    // A server without a way to read browsers
    let db = library_db().await;
    let auth = YoutubeAuth::new(
        db,
        AuthOptions::new(OAuthClient::http(Duration::from_secs(1))),
    )
    .await
    .unwrap();
    let error = auth
        .set_browser_cookies(BrowserCookies::new("firefox"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, YoutubeAuthError::BrowserCookiesUnavailable),
        "{error:?}"
    );
}

#[test_log::test(switchy_async::test)]
async fn modes_need_their_cookies() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;

    for mode in [AuthMode::Cookies, AuthMode::BrowserCookies] {
        let error = auth.set_mode(Some(mode)).await.unwrap_err();
        assert!(
            matches!(
                error,
                YoutubeAuthError::InvalidConfig(YoutubeConfigError::MissingCookies { .. })
            ),
            "{error:?}"
        );
        assert!(error.is_invalid_request());
    }
    assert_eq!(setup.stored("auth_mode").await, None);

    // With a jar, switching to anonymous keeps it unused, and back uses it
    auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    let status = auth.set_mode(Some(AuthMode::Anonymous)).await.unwrap();
    assert!(!status.cookies_active);
    assert_eq!(auth.api_auth().state(), AuthState::NotConfigured);
    assert_eq!(auth.credentials().await.unwrap(), Credentials::Anonymous);
    let status = auth.set_mode(Some(AuthMode::Cookies)).await.unwrap();
    assert!(status.cookies_active);
    assert_eq!(auth.api_auth().state(), AuthState::Authenticated);

    // Clearing the mode follows the cookie source
    let status = auth.set_mode(None).await.unwrap();
    assert_eq!(status.mode, AuthMode::Cookies);
    assert_eq!(setup.stored("auth_mode").await, None);
}

const DEVICE_CODE: &str = r#"{"device_code":"secret-device","user_code":"ABCD-EFGH","expires_in":1800,"interval":5,"verification_url":"https://www.google.com/device"}"#;
const PENDING: &str =
    r#"{"error":"authorization_pending","error_description":"Precondition Required"}"#;
const TOKENS: &str = r#"{"access_token":"secret-access","expires_in":3600,"refresh_token":"secret-refresh","token_type":"Bearer"}"#;
const REFRESHED: &str = r#"{"access_token":"secret-refreshed","expires_in":3600}"#;
const REVOKED: &str =
    r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#;

#[test_log::test(switchy_async::test)]
async fn oauth_signs_in_with_the_device_flow_and_refreshes() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;

    let status = auth.set_mode(Some(AuthMode::OAuth)).await.unwrap();
    assert_eq!(status.sign_in, SignInMethod::Poll);
    assert_eq!(status.account_client, None);
    let poll = auth.api_auth().as_poll().expect("the device flow").clone();
    assert_eq!(auth.api_auth().state(), AuthState::NotConfigured);
    // No token yet: requests go out anonymous
    assert_eq!(auth.credentials().await.unwrap(), Credentials::Anonymous);

    setup.oauth.answer(200, DEVICE_CODE);
    let authorization = poll.start(AuthorizationRequest::default()).await.unwrap();
    assert_eq!(
        authorization.url,
        "https://www.google.com/device?user_code=ABCD-EFGH"
    );
    assert_eq!(authorization.device_code, "secret-device");
    assert!(!authorization.needs_pasted_url);

    // Pending, then approved
    setup.oauth.answer(428, PENDING);
    assert!(!poll.check("secret-device").await.unwrap());
    setup.oauth.answer(200, TOKENS);
    assert!(poll.check("secret-device").await.unwrap());
    let requests = setup.oauth.requests();
    assert_eq!(requests[0].url, "https://oauth.test/o/oauth2/device/code");
    assert_eq!(requests[2].body["code"], "secret-device");

    // Stored sealed
    for column in ["oauth_access_token", "oauth_refresh_token"] {
        let stored = setup.stored(column).await.unwrap();
        assert!(is_sealed(&stored) && !stored.contains("secret"), "{stored}");
    }
    assert_eq!(setup.stored("auth_mode").await.as_deref(), Some("OAUTH"));
    assert_eq!(
        get_youtube_config(&setup.db, Some(&key()))
            .await
            .unwrap()
            .unwrap()
            .oauth,
        Some(OAuthTokens {
            access_token: "secret-access".into(),
            refresh_token: Some("secret-refresh".into()),
            token_type: "Bearer".into(),
            expires_at: Some(NOW_MS / 1000 + 3600),
        })
    );

    // Requests carry the bearer token
    let headers = headers(&auth.credentials().await.unwrap());
    assert_eq!(
        headers.get("Authorization").map(String::as_str),
        Some("Bearer secret-access")
    );
    assert_eq!(headers.get("Cookie"), None);

    // A restart reads the sign-in back
    let restarted = setup.auth().await;
    assert_eq!(restarted.mode(), AuthMode::OAuth);
    assert_eq!(restarted.api_auth().state(), AuthState::Authenticated);

    // Close to expiring, the token is refreshed once and the refresh token kept
    switchy_time::simulator::set_epoch_offset(NOW_MS + 3_550_000);
    setup.oauth.answer(200, REFRESHED);
    assert_eq!(
        restarted.access_token().await.unwrap().as_deref(),
        Some("secret-refreshed")
    );
    assert_eq!(
        auth.access_token().await.unwrap().as_deref(),
        Some("secret-refreshed"),
        "the other sign-in reads the refreshed token"
    );
    let last = setup.oauth.requests().pop().unwrap();
    assert_eq!(last.body["refresh_token"], "secret-refresh");
    assert_eq!(last.body["grant_type"], "refresh_token");
    let tokens = get_youtube_config(&setup.db, Some(&key()))
        .await
        .unwrap()
        .unwrap()
        .oauth
        .unwrap();
    assert_eq!(tokens.refresh_token.as_deref(), Some("secret-refresh"));
    assert_eq!(tokens.expires_at, Some(NOW_MS / 1000 + 3550 + 3600));
    assert!(restarted.api_auth().validate_credentials().await.unwrap());

    // Revoked: no token, and the sign-in has expired
    switchy_time::simulator::set_epoch_offset(NOW_MS + 8_000_000);
    setup.oauth.answer(400, REVOKED);
    assert_eq!(restarted.access_token().await.unwrap(), None);
    assert_eq!(restarted.api_auth().state(), AuthState::Expired);
    assert_eq!(
        restarted.credentials().await.unwrap(),
        Credentials::Anonymous
    );
    // The revoked tokens are forgotten, not refreshed again on each request
    assert_eq!(setup.stored("oauth_refresh_token").await, None);
    assert_eq!(restarted.mode(), AuthMode::OAuth);

    // Signing out clears the tokens
    restarted.api_auth().logout().await.unwrap();
    assert_eq!(setup.stored("oauth_access_token").await, None);
    assert_eq!(setup.stored("oauth_refresh_token").await, None);
    assert_eq!(restarted.mode(), AuthMode::Anonymous);
}

#[test_log::test(switchy_async::test)]
async fn oauth_failures_are_reported() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.set_mode(Some(AuthMode::OAuth)).await.unwrap();
    let poll = auth.api_auth().as_poll().unwrap().clone();

    // Denied, and an unreachable endpoint
    setup.oauth.answer(
        403,
        r#"{"error":"access_denied","error_description":"Forbidden"}"#,
    );
    let error = poll.check("code").await.unwrap_err();
    assert!(error.to_string().contains("access_denied"), "{error}");
    let error = poll
        .start(AuthorizationRequest::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no answer queued"), "{error}");
    assert_eq!(setup.stored("oauth_access_token").await, None);

    // A failing refresh (not a revocation) is an error, the tokens kept
    moosicbox_youtube::db::save_youtube_oauth_tokens(
        &setup.db,
        Some(&key()),
        Some(&OAuthTokens {
            access_token: "old".into(),
            refresh_token: Some("refresh".into()),
            token_type: "Bearer".into(),
            expires_at: Some(NOW_MS / 1000 - 1),
        }),
    )
    .await
    .unwrap();
    setup.oauth.answer(503, "unavailable");
    let error = auth.access_token().await.unwrap_err();
    assert!(
        matches!(
            error,
            YoutubeAuthError::OAuth(OAuthError::Status { status: 503 })
        ),
        "{error:?}"
    );
    assert!(auth.credentials().await.is_err());

    // Expired without a refresh token: signed out, expired
    moosicbox_youtube::db::save_youtube_oauth_tokens(
        &setup.db,
        Some(&key()),
        Some(&OAuthTokens {
            access_token: "old".into(),
            refresh_token: None,
            token_type: "Bearer".into(),
            expires_at: Some(NOW_MS / 1000 - 1),
        }),
    )
    .await
    .unwrap();
    assert_eq!(auth.access_token().await.unwrap(), None);
    assert_eq!(auth.api_auth().state(), AuthState::Expired);
    auth.refresh().await.unwrap();
    assert_eq!(auth.api_auth().state(), AuthState::Expired);
}

#[test_log::test(switchy_async::test)]
async fn the_generic_poll_login_signs_in_in_the_background() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.set_mode(Some(AuthMode::OAuth)).await.unwrap();

    // The user approves before the first check
    setup.oauth.answer(200, DEVICE_CODE);
    setup.oauth.answer(200, TOKENS);
    let authorization = auth
        .api_auth()
        .begin_poll_login(AuthorizationRequest::default())
        .await
        .unwrap();
    assert!(authorization.url.ends_with("user_code=ABCD-EFGH"));

    for _ in 0..200 {
        if auth.api_auth().state() == AuthState::Authenticated {
            break;
        }
        switchy_async::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(auth.api_auth().state(), AuthState::Authenticated);
    assert_eq!(
        auth.access_token().await.unwrap().as_deref(),
        Some("secret-access")
    );
}

/// Waits (up to 2 s) until `done` holds of `auth`.
async fn wait_until(auth: &YoutubeAuth, done: impl Fn(&YoutubeAuth) -> bool) {
    for _ in 0..200 {
        if done(auth) {
            return;
        }
        switchy_async::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test_log::test(switchy_async::test)]
async fn a_phone_sign_in_starts_in_any_mode_and_switches_to_oauth_once_approved() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();

    // Waiting: the status carries the URL (for the QR code) and the code,
    // and the cookies still sign requests in meanwhile
    setup.oauth.answer(200, DEVICE_CODE);
    setup.oauth.answer(428, PENDING);
    let status = auth.start_device_sign_in().await.unwrap();
    assert_eq!(status.mode, AuthMode::Cookies);
    assert_eq!(
        status.device_sign_in,
        Some(DeviceSignIn::Waiting {
            url: "https://www.google.com/device?user_code=ABCD-EFGH".into(),
            user_code: Some("ABCD-EFGH".into()),
        })
    );
    let json = serde_json::to_string(&status).unwrap();
    assert!(!json.contains("secret"), "{json}");
    // Re-reading the settings doesn't end the wait
    auth.refresh().await.unwrap();
    assert!(matches!(
        auth.status().await.unwrap().device_sign_in,
        Some(DeviceSignIn::Waiting { .. })
    ));
    assert_eq!(auth.mode(), AuthMode::Cookies);

    // Approved on a new code's first check (once the first code's check
    // was answered): OAuth now
    for _ in 0..200 {
        if setup.oauth.requests().len() == 2 {
            break;
        }
        switchy_async::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(setup.oauth.requests().len(), 2);
    setup.oauth.answer(200, DEVICE_CODE);
    setup.oauth.answer(200, TOKENS);
    auth.start_device_sign_in().await.unwrap();
    wait_until(&auth, |auth| auth.mode() == AuthMode::OAuth).await;
    wait_until(&auth, |auth| auth.device_sign_in().is_none()).await;
    let status = auth.status().await.unwrap();
    assert_eq!(status.mode, AuthMode::OAuth);
    assert_eq!(status.device_sign_in, None);
    assert!(status.is_signed_in());
    assert_eq!(
        auth.access_token().await.unwrap().as_deref(),
        Some("secret-access")
    );

    // The replaced first code stopped being checked: nothing more asks
    // Google (whose queue is empty: a check would fail), and no failure
    // shows under the sign-in
    let requests = setup.oauth.requests().len();
    switchy_async::time::sleep(OAUTH_POLL_INTERVAL + Duration::from_secs(1)).await;
    assert_eq!(setup.oauth.requests().len(), requests);
    assert_eq!(auth.status().await.unwrap().device_sign_in, None);
}

#[test_log::test(switchy_async::test)]
async fn a_denied_phone_sign_in_says_why_until_the_next_sign_in() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;

    // Google hands out no code
    let error = auth.start_device_sign_in().await.unwrap_err();
    assert!(
        matches!(&error, YoutubeAuthError::DeviceSignIn(message) if message.contains("no answer queued")),
        "{error:?}"
    );
    assert_eq!(auth.device_sign_in(), None);

    // The user denies it
    setup.oauth.answer(200, DEVICE_CODE);
    setup.oauth.answer(
        403,
        r#"{"error":"access_denied","error_description":"Forbidden"}"#,
    );
    auth.start_device_sign_in().await.unwrap();
    wait_until(&auth, |auth| {
        matches!(auth.device_sign_in(), Some(DeviceSignIn::Failed { .. }))
    })
    .await;
    let Some(DeviceSignIn::Failed { message }) = auth.status().await.unwrap().device_sign_in else {
        panic!("the sign-in failed");
    };
    assert!(message.contains("access_denied"), "{message}");
    assert!(!message.contains("secret"), "{message}");
    // Still said after the settings are read again
    auth.refresh().await.unwrap();
    assert!(matches!(
        auth.device_sign_in(),
        Some(DeviceSignIn::Failed { .. })
    ));
    assert_eq!(auth.mode(), AuthMode::Anonymous);

    // Another sign-in clears it
    auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    assert_eq!(auth.device_sign_in(), None);
}

#[test_log::test(switchy_async::test)]
async fn the_account_is_asked_once_per_sign_in() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;
    let me = YoutubeAccount {
        name: Some("Me".into()),
        handle: Some("@me".into()),
        photo_url: None,
    };
    let asked = Arc::new(Mutex::new(0));
    let lookup = |answer: Result<Option<YoutubeAccount>, &'static str>| {
        let asked = asked.clone();
        async move {
            *asked.lock().unwrap() += 1;
            answer
        }
    };

    auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    assert_eq!(
        auth.account(lookup(Ok(Some(me.clone())))).await,
        Some(me.clone())
    );
    // Known: not asked again
    assert_eq!(auth.account(lookup(Ok(None))).await, Some(me.clone()));
    assert_eq!(*asked.lock().unwrap(), 1);

    // A new sign-in asks again; an unnamed account is no account
    auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    assert_eq!(
        auth.account(lookup(Ok(Some(YoutubeAccount::default()))))
            .await,
        None
    );
    assert_eq!(auth.account(lookup(Ok(Some(me.clone())))).await, None);
    assert_eq!(*asked.lock().unwrap(), 2);

    // A lookup that fails is tried again a while later
    auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    assert_eq!(auth.account(lookup(Err("offline"))).await, None);
    assert_eq!(auth.account(lookup(Ok(Some(me.clone())))).await, None);
    assert_eq!(*asked.lock().unwrap(), 3);
    switchy_time::simulator::set_epoch_offset(
        NOW_MS + u64::try_from(ACCOUNT_RETRY_AFTER.as_millis()).unwrap(),
    );
    assert_eq!(auth.account(lookup(Ok(Some(me.clone())))).await, Some(me));
    assert_eq!(*asked.lock().unwrap(), 4);
}

#[test_log::test(switchy_async::test)]
async fn the_po_token_setting_is_checked_and_saved() {
    let setup = Setup::new().await;
    let auth = setup.auth().await;

    let status = auth
        .set_po_token(Some(PoTokenConfig::Static("mweb.gvs+abc".into())))
        .await
        .unwrap();
    assert_eq!(status.po_token, PoTokenKind::Static);
    assert_eq!(
        setup.stored("po_token").await.as_deref(),
        Some("STATIC:mweb.gvs+abc")
    );

    let status = auth
        .set_po_token(Some("PROVIDER_URL:http://127.0.0.1:4416".parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(status.po_token, PoTokenKind::ProviderUrl);

    for invalid in [
        PoTokenConfig::Static("a;b".into()),
        PoTokenConfig::Static("has space".into()),
        "PROVIDER_URL:http://host/a,b".parse().unwrap(),
    ] {
        let error = auth.set_po_token(Some(invalid)).await.unwrap_err();
        assert!(
            matches!(error, YoutubeAuthError::InvalidPoToken(_)),
            "{error:?}"
        );
        assert!(error.is_invalid_request());
    }
    assert_eq!(
        setup.stored("po_token").await.as_deref(),
        Some("PROVIDER_URL:http://127.0.0.1:4416/"),
        "refused settings aren't saved"
    );

    let status = auth.set_po_token(Some(PoTokenConfig::None)).await.unwrap();
    assert_eq!(status.po_token, PoTokenKind::None);
    auth.set_po_token(None).await.unwrap();
    assert_eq!(setup.stored("po_token").await, None);
}

#[test_log::test(switchy_async::test)]
async fn profiles_share_one_sign_in_each() {
    let setup = Setup::new().await;
    let other = library_db().await;
    let auths = YoutubeAuths::new(setup.options.clone());

    let first = auths.get("a", &setup.db).await.unwrap();
    first.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    // The same profile gets the same sign-in, signed in
    let again = auths.get("a", &setup.db).await.unwrap();
    assert_eq!(again.mode(), AuthMode::Cookies);
    assert_eq!(again.api_auth().state(), AuthState::Authenticated);
    // Another profile has its own
    assert_eq!(
        auths.get("b", &other).await.unwrap().mode(),
        AuthMode::Anonymous
    );

    auths.remove("a").await;
    assert_eq!(
        auths.get("a", &setup.db).await.unwrap().mode(),
        AuthMode::Cookies
    );
    assert!(auths.options().secret_key().is_some());
}

#[test_log::test(switchy_async::test)]
async fn a_profiles_config_file_settings_go_over_the_shared_ones() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cookies.txt");
    std::fs::write(&path, SIGNED_IN_JAR).unwrap();
    let setup = Setup::with(
        Some(key()),
        Some(YoutubeConfigLayer {
            extract_timeout_secs: Some(30),
            max_retries: Some(7),
            ..YoutubeConfigLayer::default()
        }),
        FakeExporter::new(Ok(SIGNED_IN_JAR)),
    )
    .await;
    let other = library_db().await;
    let auths = YoutubeAuths::new(setup.options.clone());

    // A profile with its own config-file settings: they win over the shared
    // ones field by field, and its cookie file signs it in
    let opened = auths
        .open(
            "a",
            &setup.db,
            Some(YoutubeConfigLayer {
                cookies: Some(CookieSource::File { path: path.clone() }),
                extract_timeout_secs: Some(90),
                ..YoutubeConfigLayer::default()
            }),
        )
        .await
        .unwrap();
    assert_eq!(opened.mode(), AuthMode::Cookies);
    assert_eq!(opened.api_auth().state(), AuthState::Authenticated);
    let config = opened.config().await.unwrap();
    assert_eq!(config.extraction.timeout, Duration::from_secs(90));
    assert_eq!(config.pacing.max_retries, 7);
    let file_layer = opened.options().file_layer().unwrap();
    assert_eq!(file_layer.max_retries, Some(7));
    assert_eq!(file_layer.extract_timeout_secs, Some(90));

    // The registry hands out the opened sign-in from now on
    let got = auths.get("a", &setup.db).await.unwrap();
    assert_eq!(got.mode(), AuthMode::Cookies);
    assert_eq!(
        got.options().file_layer().unwrap().extract_timeout_secs,
        Some(90)
    );

    // A profile without its own settings has the shared ones
    let plain = auths.open("b", &other, None).await.unwrap();
    assert_eq!(plain.mode(), AuthMode::Anonymous);
    assert_eq!(
        plain.config().await.unwrap().extraction.timeout,
        Duration::from_secs(30)
    );

    // Opening again replaces the sign-in with the new settings
    let reopened = auths.open("a", &setup.db, None).await.unwrap();
    assert_eq!(reopened.mode(), AuthMode::Anonymous);
    assert_eq!(
        auths.get("a", &setup.db).await.unwrap().mode(),
        AuthMode::Anonymous
    );

    // Invalid settings still give a sign-in, failing with the reason
    let invalid = auths
        .open(
            "c",
            &other,
            Some(YoutubeConfigLayer {
                extract_timeout_secs: Some(0),
                ..YoutubeConfigLayer::default()
            }),
        )
        .await
        .unwrap();
    assert!(matches!(
        invalid.config().await,
        Err(YoutubeAuthError::InvalidConfig(_))
    ));
}
