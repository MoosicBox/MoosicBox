//! `InnerTubeClient` against a fake transport answering with the captured
//! fixtures: request shape, `visitorData` bootstrap and persistence,
//! `SAPISIDHASH` signing, pacing and `429` retries under simulated time
//! (`switchy_time`), error mapping, account feeds signed out, and
//! continuation paging.

#![allow(clippy::too_many_lines)]

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_video_models::ChannelSort;
use moosicbox_youtube::innertube::{
    ClientContext, InnerTubeClient, InnerTubeError, ORIGIN,
    auth::{
        CookieJar, CredentialSource, Credentials, CredentialsError, ResponseReport, SessionSignal,
    },
    cookies::{CookieChange, CookieKey},
    pacing::{RetryPolicy, Sleeper},
    parse,
    transport::{Transport, TransportError, TransportRequest, TransportResponse},
    visitor::{MemoryVisitorDataStore, VisitorDataStore},
};
use moosicbox_youtube_models::{
    config::PacingConfig,
    innertube::{
        CHANNEL_SEARCH_PARAMS, ChannelTab, ChannelTabParams as _, Playability, SearchFilter,
        SearchItem,
    },
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

const VISITOR: &str = "CgtGSVhUVVJFLVZJU0lUT1Io3LHUrgYyCgoCVVMSBBoAIGc%3D";

fn fixture_text(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/innertube")
        .join(format!("{name}.json"));
    std::fs::read_to_string(path).unwrap()
}

fn fixture(name: &str) -> Value {
    serde_json::from_str(&fixture_text(name)).unwrap()
}

/// The continuation token of a fixture's first list (as the client finds it).
fn token_of(name: &str) -> String {
    let response = fixture(name);
    let token = match name {
        "search_all" | "search_videos" => parse::search(&response).unwrap().page.continuation,
        "browse_channel_videos" => {
            parse::channel(&response, ChannelTab::Videos)
                .unwrap()
                .page
                .continuation
        }
        "browse_channel_playlists" => {
            parse::channel(&response, ChannelTab::Playlists)
                .unwrap()
                .page
                .continuation
        }
        "browse_playlist" => {
            parse::playlist(&response, "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB")
                .unwrap()
                .page
                .continuation
        }
        "browse_playlist_continuation" => parse::video_continuation(&response).continuation,
        "browse_channel_videos_popular" => parse::sorted_continuation(&response).0.continuation,
        "browse_channel_search" => parse::channel_search(&response).unwrap().page.continuation,
        "browse_channel_home" => {
            parse::channel(&response, ChannelTab::Home)
                .unwrap()
                .about_continuation
        }
        _ => panic!("no token for {name}"),
    };
    token.unwrap()
}

/// The token of the Blender videos tab's sort chip `label`.
fn chip_of(label: &str) -> String {
    parse::channel(&fixture("browse_channel_videos"), ChannelTab::Videos)
        .unwrap()
        .sorts
        .into_iter()
        .find(|chip| format!("{:?}", chip.sort) == label)
        .unwrap()
        .token
}

/// Answers each request with the fixture its endpoint and body name, and
/// records the requests.
fn route(request: &TransportRequest) -> TransportResponse {
    let endpoint = request
        .url
        .rsplit('/')
        .next()
        .unwrap()
        .split('?')
        .next()
        .unwrap();
    let body = &request.body;
    let continuation = body["continuation"].as_str();
    let name = match (endpoint, continuation) {
        ("search", Some(token)) if token == token_of("search_videos") => {
            "search_videos_continuation"
        }
        ("search", Some(token)) if token == token_of("search_all") => "search_all_continuation",
        ("search", None) if body["params"] == "EgIQAQ%3D%3D" => "search_videos",
        ("search", None) => "search_all",
        ("browse", Some(token)) if token == token_of("browse_channel_videos") => {
            "browse_channel_videos_continuation"
        }
        ("browse", Some(token)) if token == token_of("browse_channel_playlists") => {
            "browse_channel_playlists_continuation"
        }
        ("browse", Some(token)) if token == token_of("browse_playlist") => {
            "browse_playlist_continuation"
        }
        ("browse", Some(token)) if token == chip_of("Popular") => "browse_channel_videos_popular",
        ("browse", Some(token)) if token == chip_of("Oldest") => "browse_channel_videos_oldest",
        ("browse", Some(token)) if token == token_of("browse_channel_videos_popular") => {
            "browse_channel_videos_popular_continuation"
        }
        ("browse", Some(token)) if token == token_of("browse_channel_search") => {
            "browse_channel_search_continuation"
        }
        ("browse", Some(token)) if token == token_of("browse_channel_home") => {
            "browse_channel_about"
        }
        ("browse", None) if body["params"] == CHANNEL_SEARCH_PARAMS => {
            assert!(body["query"].is_string(), "a search without a query");
            "browse_channel_search"
        }
        ("browse", None) => match (body["browseId"].as_str().unwrap(), body["params"].as_str()) {
            ("UCSMOQeBJ2RAnuFungnQOxLg", Some(params)) if params == ChannelTab::Shorts.params() => {
                "browse_channel_shorts"
            }
            ("UCSMOQeBJ2RAnuFungnQOxLg", Some(params)) if params == ChannelTab::Live.params() => {
                "browse_channel_live"
            }
            ("UCSMOQeBJ2RAnuFungnQOxLg", Some(params))
                if params == ChannelTab::Podcasts.params() =>
            {
                "browse_channel_podcasts"
            }
            ("UCBa659QWEk1AI4Tg--mrJ2A", _) => "browse_channel_home_few_tabs",
            ("UCSMOQeBJ2RAnuFungnQOxLg", Some(params)) if params == ChannelTab::Videos.params() => {
                "browse_channel_videos"
            }
            ("UCSMOQeBJ2RAnuFungnQOxLg", Some(params))
                if params == ChannelTab::Playlists.params() =>
            {
                "browse_channel_playlists"
            }
            ("UCSMOQeBJ2RAnuFungnQOxLg", _) => "browse_channel_home",
            ("VLPLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB", None) => "browse_playlist",
            // Watch Later answers signed out like Liked does.
            ("VLLL" | "VLWL", None) => "browse_liked_anonymous",
            ("FEchannels", None) => "browse_subscriptions_anonymous",
            ("FElibrary", None) => "browse_library_anonymous",
            ("FEplaylist_aggregation", None) => {
                return TransportResponse::new(
                    401,
                    fixture_text("browse_playlist_aggregation_anonymous"),
                );
            }
            other => panic!("unexpected browse {other:?}"),
        },
        ("next", None) if body["playlistId"].is_string() => "next_playlist",
        ("next", None) => "next",
        ("player", None) => match body["videoId"].as_str().unwrap() {
            "sJL6WA-aGkQ" => "player_region_locked",
            _ => "player",
        },
        ("guide", None) => "guide_anonymous",
        other => panic!("unexpected request {other:?}"),
    };
    TransportResponse::new(200, fixture_text(name))
}

type Handler =
    Box<dyn Fn(&TransportRequest) -> Result<TransportResponse, TransportError> + Send + Sync>;

/// A transport answering through a handler, or from a queue of canned
/// responses first.
struct FakeTransport {
    queue: Mutex<VecDeque<Result<TransportResponse, TransportError>>>,
    handler: Handler,
    requests: Mutex<Vec<TransportRequest>>,
}

impl FakeTransport {
    fn fixtures() -> Arc<Self> {
        Self::with(Box::new(|request| Ok(route(request))))
    }

    fn with(handler: Handler) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(VecDeque::new()),
            handler,
            requests: Mutex::new(vec![]),
        })
    }

    fn queue(&self, response: Result<TransportResponse, TransportError>) {
        self.queue.lock().unwrap().push_back(response);
    }

    fn requests(&self) -> Vec<TransportRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Transport for FakeTransport {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        self.requests.lock().unwrap().push(request.clone());
        let queued = self.queue.lock().unwrap().pop_front();
        queued.unwrap_or_else(|| (self.handler)(&request))
    }
}

/// Advances the simulated clock instead of waiting, and records the waits.
#[derive(Default)]
struct SimulatedSleeper {
    sleeps: Mutex<Vec<Duration>>,
}

impl SimulatedSleeper {
    fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

#[async_trait]
impl Sleeper for SimulatedSleeper {
    async fn sleep(&self, duration: Duration) {
        self.sleeps.lock().unwrap().push(duration);
        let _ =
            switchy_time::simulator::advance_to(switchy_time::simulator::instant_now() + duration);
    }
}

/// One simulated millisecond per step from Unix time 1 700 000 000 s.
fn simulated_clock() {
    switchy_time::simulator::set_step_multiplier(1);
    switchy_time::simulator::set_epoch_offset(1_700_000_000_000);
    switchy_time::simulator::reset_step();
}

fn client(transport: Arc<FakeTransport>, sleeper: Arc<SimulatedSleeper>) -> InnerTubeClient {
    InnerTubeClient::builder()
        .transport(transport)
        .sleeper(sleeper)
        .build()
        .unwrap()
}

fn anonymous() -> (InnerTubeClient, Arc<FakeTransport>, Arc<SimulatedSleeper>) {
    simulated_clock();
    let transport = FakeTransport::fixtures();
    let sleeper = Arc::new(SimulatedSleeper::default());
    (
        client(transport.clone(), sleeper.clone()),
        transport,
        sleeper,
    )
}

#[test_log::test(switchy_async::test)]
async fn requests_carry_the_web_client_context() {
    let (client, transport, _) = anonymous();

    let results = client
        .search("blender open movie", SearchFilter::Videos)
        .await
        .unwrap();
    assert_eq!(results.page.items.len(), 20);

    let request = &transport.requests()[0];
    assert_eq!(
        request.url,
        "https://www.youtube.com/youtubei/v1/search?prettyPrint=false"
    );
    assert_eq!(
        request.body,
        json!({
            "query": "blender open movie",
            "params": "EgIQAQ%3D%3D",
            "context": {
                "client": {
                    "clientName": "WEB",
                    "clientVersion": "2.20261203.03.00",
                    "hl": "en",
                    "gl": "US"
                },
                "user": {"lockedSafetyMode": false}
            }
        })
    );
    assert_eq!(request.header("Content-Type"), Some("application/json"));
    assert_eq!(request.header("X-YouTube-Client-Name"), Some("1"));
    assert_eq!(
        request.header("X-YouTube-Client-Version"),
        Some("2.20261203.03.00")
    );
    assert_eq!(request.header("Origin"), Some(ORIGIN));
    assert!(
        request
            .header("User-Agent")
            .unwrap()
            .starts_with("Mozilla/5.0")
    );
    assert_eq!(request.header("Accept-Language"), Some("en,en;q=0.9"));
    // A fresh session has no visitorData and no cookies.
    assert_eq!(request.header("X-Goog-Visitor-Id"), None);
    assert_eq!(request.header("Cookie"), None);
    assert_eq!(request.header("Authorization"), None);
}

#[test_log::test(switchy_async::test)]
async fn a_custom_context_and_base_url_are_used() {
    simulated_clock();
    let transport = FakeTransport::fixtures();
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .base_url("https://example.test/youtubei/v1/")
        .context(ClientContext {
            client_version: "2.20990101.00.00".into(),
            hl: "de".into(),
            gl: "DE".into(),
            ..ClientContext::default()
        })
        .build()
        .unwrap();

    client.search("x", SearchFilter::All).await.unwrap();
    // Player requests always ask for English reasons.
    client.player("SkVqJ1SGeL0").await.unwrap();

    let requests = transport.requests();
    assert_eq!(
        requests[0].url,
        "https://example.test/youtubei/v1/search?prettyPrint=false"
    );
    assert_eq!(requests[0].body["context"]["client"]["hl"], "de");
    assert_eq!(requests[0].body["context"]["client"]["gl"], "DE");
    assert_eq!(requests[0].body.get("params"), None);
    assert_eq!(
        requests[0].header("X-YouTube-Client-Version"),
        Some("2.20990101.00.00")
    );
    assert_eq!(requests[1].body["context"]["client"]["hl"], "en");
    assert_eq!(requests[1].body["context"]["client"]["gl"], "DE");
    assert_eq!(requests[1].body["contentCheckOk"], true);
    assert_eq!(requests[1].body["racyCheckOk"], true);
    assert_eq!(client.context().gl, "DE");
}

#[test_log::test(switchy_async::test)]
async fn visitor_data_is_bootstrapped_from_the_first_response_and_saved() {
    simulated_clock();
    let transport = FakeTransport::fixtures();
    let store = MemoryVisitorDataStore::default();
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .visitor_store(Arc::new(store.clone()))
        .build()
        .unwrap();
    assert_eq!(client.visitor_data(), None);

    // `YouTube` assigns a visitorData to a request without one.
    let mut assigned = fixture("guide_anonymous");
    assigned["responseContext"]["visitorData"] = json!("Cgtmresh");
    transport.queue(Ok(TransportResponse::new(200, assigned.to_string())));

    assert_eq!(
        client.bootstrap_visitor_data().await.unwrap().as_deref(),
        Some("Cgtmresh")
    );
    assert_eq!(store.get().as_deref(), Some("Cgtmresh"));

    client.search("blender", SearchFilter::All).await.unwrap();
    let requests = transport.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].header("X-Goog-Visitor-Id"), None);
    assert_eq!(requests[1].header("X-Goog-Visitor-Id"), Some("Cgtmresh"));
    assert_eq!(
        requests[1].body["context"]["client"]["visitorData"],
        "Cgtmresh"
    );
    // The fixture's tracked visitorData doesn't replace the session's.
    assert_eq!(client.visitor_data().as_deref(), Some("Cgtmresh"));

    // A bootstrapped session doesn't request again.
    assert_eq!(
        client.bootstrap_visitor_data().await.unwrap().as_deref(),
        Some("Cgtmresh")
    );
    assert_eq!(transport.requests().len(), 2);
}

#[test_log::test(switchy_async::test)]
async fn without_an_assigned_one_the_tracked_visitor_data_is_kept() {
    let (client, transport, _) = anonymous();
    client.search("blender", SearchFilter::All).await.unwrap();
    assert_eq!(client.visitor_data().as_deref(), Some(VISITOR));
    client.search("blender", SearchFilter::All).await.unwrap();
    assert_eq!(
        transport.requests()[1].header("X-Goog-Visitor-Id"),
        Some(VISITOR)
    );
}

#[test_log::test(switchy_async::test)]
async fn stored_visitor_data_is_loaded_before_the_first_request() {
    simulated_clock();
    let transport = FakeTransport::fixtures();
    let store = MemoryVisitorDataStore::new(Some("Cgtstored".into()));
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .visitor_store(Arc::new(store.clone()))
        .build()
        .unwrap();

    assert_eq!(
        client.bootstrap_visitor_data().await.unwrap().as_deref(),
        Some("Cgtstored")
    );
    assert!(transport.requests().is_empty());
    client.guide().await.unwrap();
    assert_eq!(
        transport.requests()[0].header("X-Goog-Visitor-Id"),
        Some("Cgtstored")
    );
    assert_eq!(store.get().as_deref(), Some("Cgtstored"));
}

#[test_log::test(switchy_async::test)]
async fn a_failing_store_doesnt_fail_requests() {
    struct Broken;

    #[async_trait]
    impl VisitorDataStore for Broken {
        async fn load(
            &self,
        ) -> Result<Option<String>, moosicbox_youtube::innertube::visitor::VisitorDataStoreError>
        {
            Err(moosicbox_youtube::innertube::visitor::VisitorDataStoreError("down".into()))
        }

        async fn save(
            &self,
            _: &str,
        ) -> Result<(), moosicbox_youtube::innertube::visitor::VisitorDataStoreError> {
            Err(moosicbox_youtube::innertube::visitor::VisitorDataStoreError("down".into()))
        }
    }

    simulated_clock();
    let client = InnerTubeClient::builder()
        .transport(FakeTransport::fixtures())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .visitor_store(Arc::new(Broken))
        .build()
        .unwrap();
    client.search("blender", SearchFilter::All).await.unwrap();
    assert_eq!(client.visitor_data().as_deref(), Some(VISITOR));
}

#[test_log::test(switchy_async::test)]
async fn an_explicit_visitor_data_wins() {
    simulated_clock();
    let transport = FakeTransport::fixtures();
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .visitor_data(Some("Cgtgiven".into()))
        .visitor_store(Arc::new(MemoryVisitorDataStore::new(Some(
            "Cgtstored".into(),
        ))))
        .build()
        .unwrap();
    client.guide().await.unwrap();
    assert_eq!(
        transport.requests()[0].header("X-Goog-Visitor-Id"),
        Some("Cgtgiven")
    );
}

#[test_log::test(switchy_async::test)]
async fn cookies_sign_requests_with_sapisidhash() {
    simulated_clock();
    let transport = FakeTransport::fixtures();
    let jar = CookieJar::parse(
        ".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tSAPISIDvalue\n\
         .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSID\tsid",
    )
    .unwrap();
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .cookies(Some(jar))
        .build()
        .unwrap();
    assert!(client.has_cookies());

    client.guide().await.unwrap();

    let request = &transport.requests()[0];
    assert_eq!(
        request.header("Cookie"),
        Some("SAPISID=SAPISIDvalue; SID=sid")
    );
    // sha1("1700000000 SAPISIDvalue https://www.youtube.com") at the
    // simulated time.
    assert_eq!(
        request.header("Authorization"),
        Some("SAPISIDHASH 1700000000_0a4ca0ae5507d5981e6bb5ebe0f2ce2ab998ee51")
    );
    assert_eq!(request.header("X-Origin"), Some(ORIGIN));
    assert_eq!(request.header("X-Goog-AuthUser"), Some("0"));
    assert!(format!("{client:?}").contains("has_cookies: true"));
}

/// Hands out whatever credentials it holds at the time, or fails.
#[derive(Default)]
struct SwitchableCredentials(Mutex<Option<Credentials>>);

#[async_trait]
impl CredentialSource for SwitchableCredentials {
    async fn credentials(&self) -> Result<Credentials, CredentialsError> {
        self.0
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| CredentialsError("the cookie file is gone".into()))
    }
}

#[test_log::test(switchy_async::test)]
async fn a_credential_source_signs_each_request_as_it_says_then() {
    simulated_clock();
    let transport = FakeTransport::fixtures();
    let source = Arc::new(SwitchableCredentials::default());
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .credentials(source.clone())
        .build()
        .unwrap();
    assert!(!client.has_cookies());

    // Anonymous: no auth headers
    *source.0.lock().unwrap() = Some(Credentials::Anonymous);
    client.guide().await.unwrap();
    // An OAuth token: a bearer header, no cookies
    *source.0.lock().unwrap() = Some(Credentials::Bearer("ya29.token".into()));
    client.guide().await.unwrap();
    // A cookie jar: Cookie and SAPISIDHASH
    *source.0.lock().unwrap() = Some(Credentials::Cookies(
        CookieJar::parse(".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tSAPISIDvalue").unwrap(),
    ));
    client.guide().await.unwrap();

    let requests = transport.requests();
    assert_eq!(requests[0].header("Authorization"), None);
    assert_eq!(requests[0].header("Cookie"), None);
    assert_eq!(requests[0].header("X-Goog-AuthUser"), None);

    assert_eq!(
        requests[1].header("Authorization"),
        Some("Bearer ya29.token")
    );
    assert_eq!(requests[1].header("Cookie"), None);
    assert_eq!(requests[1].header("X-Origin"), Some(ORIGIN));
    assert_eq!(requests[1].header("X-Goog-AuthUser"), Some("0"));

    assert_eq!(requests[2].header("Cookie"), Some("SAPISID=SAPISIDvalue"));
    assert_eq!(
        requests[2].header("Authorization"),
        Some("SAPISIDHASH 1700000000_0a4ca0ae5507d5981e6bb5ebe0f2ce2ab998ee51")
    );

    // A source that fails: the request isn't sent
    *source.0.lock().unwrap() = None;
    let error = client.guide().await.unwrap_err();
    assert!(
        matches!(&error, InnerTubeError::Credentials(e) if e.0 == "the cookie file is gone"),
        "{error:?}"
    );
    assert_eq!(transport.requests().len(), 3);
    assert!(!format!("{:?}", Credentials::Bearer("ya29.token".into())).contains("ya29"));
}

/// Gives fixed credentials and records what the responses reported.
struct ReportingCredentials {
    credentials: Credentials,
    reports: Mutex<Vec<ResponseReport>>,
}

impl ReportingCredentials {
    fn new(credentials: Credentials) -> Arc<Self> {
        Arc::new(Self {
            credentials,
            reports: Mutex::new(vec![]),
        })
    }

    fn reports(&self) -> Vec<ResponseReport> {
        self.reports.lock().unwrap().clone()
    }
}

#[async_trait]
impl CredentialSource for ReportingCredentials {
    async fn credentials(&self) -> Result<Credentials, CredentialsError> {
        Ok(self.credentials.clone())
    }

    async fn report(&self, report: ResponseReport) {
        self.reports.lock().unwrap().push(report);
    }
}

fn signed_in_body() -> String {
    json!({"responseContext": {"mainAppWebResponseContext": {"loggedOut": false}}}).to_string()
}

fn signed_out_body() -> String {
    json!({"responseContext": {"mainAppWebResponseContext": {"loggedOut": true}}}).to_string()
}

#[test_log::test(switchy_async::test)]
async fn responses_report_rotated_cookies_and_the_session_to_the_credential_source() {
    simulated_clock();
    let transport = FakeTransport::fixtures();
    let jar =
        CookieJar::parse(".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tSECRET1").unwrap();
    let source = ReportingCredentials::new(Credentials::Cookies(jar));
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .credentials(source.clone())
        .build()
        .unwrap();

    // Signed in, rotating one cookie and deleting another
    transport.queue(Ok(TransportResponse::new(200, signed_in_body())
        .with_set_cookie(
            "__Secure-1PSIDTS=SECRET2; Domain=.youtube.com; Path=/; Secure; HttpOnly; \
             Expires=Thu, 07-Dec-2028 10:00:00 GMT",
        )
        .with_set_cookie("PREF=; Domain=.youtube.com; Path=/; Max-Age=0")
        .with_set_cookie("FOREIGN=x; Domain=.google.com; Path=/")));
    client.browse_continuation("token").await.unwrap();
    // Signed out
    transport.queue(Ok(TransportResponse::new(200, signed_out_body())));
    client.browse_continuation("token").await.unwrap();
    // A player answer asking to sign in, without the markers
    transport.queue(Ok(TransportResponse::new(
        200,
        json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in"}}).to_string(),
    )));
    client.browse_continuation("token").await.unwrap();
    // Neither
    transport.queue(Ok(TransportResponse::new(200, "{}")));
    client.browse_continuation("token").await.unwrap();
    // 401: signed out
    transport.queue(Ok(TransportResponse::new(401, "{}")));
    assert!(matches!(
        client.browse_continuation("token").await,
        Err(InnerTubeError::NotSignedIn)
    ));
    // An error status still carries its cookies
    transport.queue(Ok(TransportResponse::new(500, "{}")
        .with_set_cookie("YSC=SECRET3; Domain=.youtube.com; Path=/")));
    assert!(client.browse_continuation("token").await.is_err());
    // A body that isn't JSON: nothing to say about the session
    transport.queue(Ok(TransportResponse::new(200, "<html>")));
    assert!(matches!(
        client.browse_continuation("token").await,
        Err(InnerTubeError::InvalidJson(_))
    ));

    let reports = source.reports();
    let sessions = reports
        .iter()
        .map(|report| report.session)
        .collect::<Vec<_>>();
    assert_eq!(
        sessions,
        [
            SessionSignal::SignedIn,
            SessionSignal::SignedOut,
            SessionSignal::LoginRequired,
            SessionSignal::Unknown,
            SessionSignal::SignedOut,
            SessionSignal::Unknown,
            SessionSignal::Unknown,
        ]
    );
    let first = &reports[0].cookie_changes;
    assert_eq!(first.len(), 2, "the foreign domain's cookie is ignored");
    assert!(
        matches!(&first[0], CookieChange::Set(cookie) if cookie.name == "__Secure-1PSIDTS" && cookie.value == "SECRET2")
    );
    assert_eq!(
        first[1],
        CookieChange::Remove(CookieKey {
            domain: "youtube.com".into(),
            path: "/".into(),
            name: "PREF".into(),
        })
    );
    assert_eq!(reports[5].cookie_changes.len(), 1);
    assert!(!format!("{reports:?}").contains("SECRET"), "{reports:?}");
}

#[test_log::test(switchy_async::test)]
async fn tokens_report_the_session_and_anonymous_requests_report_nothing() {
    simulated_clock();
    let transport = FakeTransport::fixtures();
    let bearer = ReportingCredentials::new(Credentials::Bearer("ya29.token".into()));
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .credentials(bearer.clone())
        .build()
        .unwrap();
    transport.queue(Ok(TransportResponse::new(200, signed_in_body())
        .with_set_cookie("YSC=x; Domain=.youtube.com; Path=/")));
    client.browse_continuation("token").await.unwrap();
    assert_eq!(
        bearer.reports(),
        [ResponseReport {
            cookie_changes: vec![],
            session: SessionSignal::SignedIn,
        }],
        "cookies only rotate a cookie jar"
    );

    let anonymous = ReportingCredentials::new(Credentials::Anonymous);
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .credentials(anonymous.clone())
        .build()
        .unwrap();
    transport.queue(Ok(TransportResponse::new(200, signed_out_body())
        .with_set_cookie("YSC=x; Domain=.youtube.com; Path=/")));
    client.browse_continuation("token").await.unwrap();
    assert_eq!(anonymous.reports(), vec![]);
}

#[test_log::test(switchy_async::test)]
async fn requests_are_paced_by_the_configured_interval() {
    simulated_clock();
    let sleeper = Arc::new(SimulatedSleeper::default());
    let client = InnerTubeClient::builder()
        .transport(FakeTransport::fixtures())
        .sleeper(sleeper.clone())
        .pacing(PacingConfig {
            min_request_interval: Duration::from_millis(250),
            max_retries: 3,
        })
        .build()
        .unwrap();
    let start = switchy_time::Instant::now();

    for _ in 0..3 {
        client.guide().await.unwrap();
    }

    assert_eq!(
        sleeper.sleeps(),
        vec![Duration::from_millis(250), Duration::from_millis(250)]
    );
    assert_eq!(start.elapsed(), Duration::from_millis(500));
}

#[test_log::test(switchy_async::test)]
async fn rate_limited_requests_are_retried_with_backoff() {
    let (client, transport, sleeper) = anonymous();
    transport.queue(Ok(TransportResponse::new(429, "")));
    transport.queue(Ok(TransportResponse::new(429, "")));
    let start = switchy_time::Instant::now();

    let guide = client.guide().await.unwrap();

    assert!(!guide.signed_in);
    assert_eq!(transport.requests().len(), 3);
    // 1 s, then 2 s of backoff; each retry also waits out the 100 ms pacing
    // interval, which the backoff already covers.
    assert_eq!(
        sleeper.sleeps(),
        vec![Duration::from_secs(1), Duration::from_secs(2)]
    );
    assert_eq!(start.elapsed(), Duration::from_secs(3));
}

#[test_log::test(switchy_async::test)]
async fn retry_after_is_honored() {
    let (client, transport, sleeper) = anonymous();
    transport.queue(Ok(
        TransportResponse::new(429, "").with_header("retry-after", "5")
    ));

    client.guide().await.unwrap();

    assert_eq!(sleeper.sleeps(), vec![Duration::from_secs(5)]);
}

#[test_log::test(switchy_async::test)]
async fn rate_limiting_gives_up_after_the_configured_retries() {
    simulated_clock();
    let transport = FakeTransport::with(Box::new(|_| Ok(TransportResponse::new(429, ""))));
    let sleeper = Arc::new(SimulatedSleeper::default());
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(sleeper.clone())
        .retry_policy(RetryPolicy {
            max_retries: 2,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(60),
        })
        .build()
        .unwrap();

    let error = client.guide().await.unwrap_err();

    assert!(
        matches!(error, InnerTubeError::RateLimited { retries: 2 }),
        "{error:?}"
    );
    assert_eq!(transport.requests().len(), 3);
    assert_eq!(
        sleeper.sleeps(),
        vec![Duration::from_millis(500), Duration::from_secs(1)]
    );

    // No retries at all.
    let transport = FakeTransport::with(Box::new(|_| Ok(TransportResponse::new(429, ""))));
    let client = InnerTubeClient::builder()
        .transport(transport.clone())
        .sleeper(Arc::new(SimulatedSleeper::default()))
        .pacing(PacingConfig {
            min_request_interval: Duration::ZERO,
            max_retries: 0,
        })
        .build()
        .unwrap();
    assert!(matches!(
        client.guide().await.unwrap_err(),
        InnerTubeError::RateLimited { retries: 0 }
    ));
    assert_eq!(transport.requests().len(), 1);
}

#[test_log::test(switchy_async::test)]
async fn failures_map_to_errors() {
    let (client, transport, _) = anonymous();

    transport.queue(Ok(TransportResponse::new(
        500,
        r#"{"error":{"code":500,"message":"Internal error encountered.","status":"INTERNAL"}}"#,
    )));
    let error = client.guide().await.unwrap_err();
    assert!(
        matches!(&error, InnerTubeError::Http { status: 500, message: Some(message) } if message == "Internal error encountered."),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "YouTube answered HTTP 500: Internal error encountered."
    );

    transport.queue(Ok(TransportResponse::new(404, "<html>")));
    let error = client.guide().await.unwrap_err();
    assert!(matches!(
        error,
        InnerTubeError::Http {
            status: 404,
            message: None
        }
    ));
    assert_eq!(error.to_string(), "YouTube answered HTTP 404");

    transport.queue(Ok(TransportResponse::new(200, "<html>not json")));
    assert!(matches!(
        client.guide().await.unwrap_err(),
        InnerTubeError::InvalidJson(_)
    ));

    transport.queue(Err(TransportError {
        message: "timed out".into(),
        timeout: true,
    }));
    assert!(matches!(
        client.guide().await.unwrap_err(),
        InnerTubeError::Transport(TransportError { timeout: true, .. })
    ));

    transport.queue(Ok(TransportResponse::new(200, "{}")));
    assert!(matches!(
        client.search("x", SearchFilter::All).await.unwrap_err(),
        InnerTubeError::Parse(parse::ParseError::Missing {
            endpoint: "search",
            ..
        })
    ));
}

#[test_log::test(switchy_async::test)]
async fn account_feeds_signed_out_need_sign_in() {
    let (client, _, _) = anonymous();

    for result in [
        client.liked_videos().await.map(|_| ()),
        client.watch_later().await.map(|_| ()),
        client.subscriptions().await.map(|_| ()),
        client.user_playlists().await.map(|_| ()),
        client.liked_videos_paged(0, 10).await.map(|_| ()),
        client.subscriptions_paged(0, 10).await.map(|_| ()),
        client.user_playlists_paged(0, 10).await.map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(InnerTubeError::NotSignedIn)),
            "{result:?}"
        );
    }
    assert!(!client.guide().await.unwrap().signed_in);
}

#[test_log::test(switchy_async::test)]
async fn signed_in_account_feeds_parse() {
    // Signed-in responses aren't captured (spec/youtube Phase 0); these take
    // the public responses of the same shape and mark them signed in.
    simulated_clock();
    let signed_in = |name: &str| {
        let mut response = fixture(name);
        response["responseContext"]["mainAppWebResponseContext"]["loggedOut"] = json!(false);
        response
    };
    let liked = signed_in("browse_playlist");
    let playlists = signed_in("browse_channel_playlists");
    let subscriptions = json!({
        "responseContext": {"mainAppWebResponseContext": {"loggedOut": false}},
        "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {
            "selected": true,
            "content": {"sectionListRenderer": {"contents": [{"itemSectionRenderer": {"contents": [
                {"shelfRenderer": {"content": {"expandedShelfContentsRenderer": {"items":
                    fixture("search_channels")["contents"]["twoColumnSearchResultsRenderer"]["primaryContents"]["sectionListRenderer"]["contents"][0]["itemSectionRenderer"]["contents"]
                }}}}
            ]}}]}}
        }}]}}
    });
    let transport = FakeTransport::with(Box::new(move |request| {
        let response = match request.body["browseId"].as_str() {
            Some("VLLL") => &liked,
            Some("FEplaylist_aggregation") => &playlists,
            Some("FEchannels") => &subscriptions,
            other => panic!("unexpected {other:?}"),
        };
        Ok(TransportResponse::new(200, response.to_string()))
    }));
    let client = client(transport, Arc::new(SimulatedSleeper::default()));

    let liked = client.liked_videos().await.unwrap();
    assert_eq!(liked.playlist.id, "LL");
    assert_eq!(liked.page.items.len(), 10);

    let playlists = client.user_playlists().await.unwrap();
    assert_eq!(playlists.items.len(), 10);
    assert!(playlists.continuation.is_some());

    let channels = client.subscriptions().await.unwrap();
    assert_eq!(channels.items.len(), 20);
    assert_eq!(channels.items[0].id, "UCSMOQeBJ2RAnuFungnQOxLg");
}

#[test_log::test(switchy_async::test)]
async fn search_pages_through_continuations() {
    let (client, transport, _) = anonymous();

    let first = client
        .search_paged("blender open movie", SearchFilter::Videos, 0, 15)
        .await
        .unwrap();
    assert_eq!(first.items().len(), 15);
    assert!(first.has_more());
    assert_eq!(transport.requests().len(), 1);

    // 20 on the first page, so 15..35 needs the continuation.
    let second = (first.fetch.lock().await)(15, 20).await.unwrap();
    assert_eq!(second.items().len(), 20);
    assert_eq!(second.offset(), 15);
    let requests = transport.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].body["continuation"], token_of("search_videos"));
    assert!(requests[1].body.get("query").is_none());

    let expected = parse::continuation(&fixture("search_videos_continuation"));
    assert_eq!(second.items()[5].id(), expected.items[0].id());
}

#[test_log::test(switchy_async::test)]
async fn channel_tabs_page_through_continuations() {
    let (client, transport, _) = anonymous();

    let videos = client
        .channel_videos_paged("UCSMOQeBJ2RAnuFungnQOxLg", 5, 10)
        .await
        .unwrap();
    assert_eq!(videos.items().len(), 10);
    let first_page = parse::channel(&fixture("browse_channel_videos"), ChannelTab::Videos)
        .unwrap()
        .page;
    let continuation = parse::continuation(&fixture("browse_channel_videos_continuation"));
    assert_eq!(videos.items()[0].id, first_page.items[5].id());
    assert_eq!(videos.items()[5].id, continuation.items[0].id());
    // The continuation page's videos get the channel too.
    assert!(videos.items().iter().all(|video| {
        video.channel.as_ref().map(|channel| channel.name.as_str()) == Some("Blender")
    }));
    assert_eq!(
        transport.requests()[0].body["params"],
        ChannelTab::Videos.params()
    );
    assert_eq!(transport.requests().len(), 2);

    let playlists = client
        .channel_playlists_paged("UCSMOQeBJ2RAnuFungnQOxLg", 0, 100)
        .await
        .unwrap();
    // 10 + the 7 of the last page.
    assert_eq!(playlists.items().len(), 17);
    assert!(!playlists.has_more());
    assert!(playlists.items().iter().all(|playlist| {
        playlist.owner.as_ref().map(|owner| owner.name.as_str()) == Some("Blender")
    }));

    let home = client
        .channel_paged("UCSMOQeBJ2RAnuFungnQOxLg", ChannelTab::Home, 0, 3)
        .await
        .unwrap();
    assert_eq!(home.items()[0].id(), "pvUy69I_Xuk");

    let all_playlists = client
        .channel_paged("UCSMOQeBJ2RAnuFungnQOxLg", ChannelTab::Playlists, 0, 50)
        .await
        .unwrap();
    assert_eq!(all_playlists.items().len(), 17);
    assert!(
        all_playlists
            .items()
            .iter()
            .all(|item| matches!(item, SearchItem::Playlist(_)))
    );

    let page = client
        .channel("UCSMOQeBJ2RAnuFungnQOxLg", ChannelTab::Home)
        .await
        .unwrap();
    assert_eq!(page.channel.title, "Blender");
    let more = client
        .browse_continuation(&token_of("browse_channel_videos"))
        .await
        .unwrap();
    assert_eq!(more.items.len(), 10);
}

const BLENDER: &str = "UCSMOQeBJ2RAnuFungnQOxLg";

/// How many requests `transport` got for browse `params` (or continuation
/// `token`).
fn asked(transport: &FakeTransport, key: &str, value: &str) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.body[key] == value)
        .count()
}

#[test_log::test(switchy_async::test)]
async fn a_channels_home_page_is_asked_for_once_for_its_tabs_shelves_and_about() {
    let (client, transport, _) = anonymous();

    let home = client.channel_home(BLENDER).await.unwrap();
    assert_eq!(home.tabs, ChannelTab::ALL);
    assert!(!home.shelves.is_empty());
    // Asking again, or for the home tab's sorts, needs no request
    assert_eq!(client.channel_home(BLENDER).await.unwrap(), home);
    assert_eq!(
        client
            .channel_sorts(BLENDER, ChannelTab::Home)
            .await
            .unwrap(),
        vec![]
    );
    let about = client.channel_about(BLENDER).await.unwrap().unwrap();
    assert_eq!(about.view_count, Some(135_936_605));
    assert_eq!(asked(&transport, "params", ChannelTab::Home.params()), 1);
    assert_eq!(
        asked(&transport, "continuation", &token_of("browse_channel_home")),
        1
    );

    // Forgetting the cursors (a new sign-in) forgets it too
    client.cursors().clear();
    client.channel_home(BLENDER).await.unwrap();
    assert_eq!(asked(&transport, "params", ChannelTab::Home.params()), 2);

    // A channel with fewer tabs says so
    let few = client
        .channel_home("UCBa659QWEk1AI4Tg--mrJ2A")
        .await
        .unwrap();
    assert_eq!(
        few.tabs,
        [ChannelTab::Home, ChannelTab::Videos, ChannelTab::Playlists]
    );
}

#[test_log::test(switchy_async::test)]
async fn a_tab_sorted_by_its_chip_is_a_list_of_its_own() {
    let (client, transport, _) = anonymous();

    assert_eq!(
        client
            .channel_sorts(BLENDER, ChannelTab::Videos)
            .await
            .unwrap(),
        ChannelSort::ALL
    );
    let latest = client
        .channel_sorted_paged(BLENDER, ChannelTab::Videos, None, 0, 5)
        .await
        .unwrap();
    // The sorts came with the tab's first page
    assert_eq!(asked(&transport, "params", ChannelTab::Videos.params()), 1);
    assert_eq!(latest.items()[0].id(), "pvUy69I_Xuk");

    let popular = client
        .channel_sorted_paged(
            BLENDER,
            ChannelTab::Videos,
            Some(ChannelSort::Popular),
            5,
            10,
        )
        .await
        .unwrap();
    assert_eq!(asked(&transport, "continuation", &chip_of("Popular")), 1);
    let sorted = parse::sorted_continuation(&fixture("browse_channel_videos_popular")).0;
    let next = parse::continuation(&fixture("browse_channel_videos_popular_continuation"));
    assert_eq!(popular.items()[0].id(), sorted.items[5].id());
    assert_eq!(popular.items()[5].id(), next.items[0].id());
    // The sorted pages name the channel, like the tab's own
    assert!(popular.items().iter().all(|item| match item {
        SearchItem::Video(video) =>
            video.channel.as_ref().map(|x| x.name.as_str()) == Some("Blender"),
        SearchItem::Channel(_) | SearchItem::Playlist(_) => false,
    }));

    // Its next window continues from its own cursor
    let more = client
        .channel_sorted_paged(
            BLENDER,
            ChannelTab::Videos,
            Some(ChannelSort::Popular),
            15,
            5,
        )
        .await
        .unwrap();
    assert_eq!(more.items()[0].id(), next.items[5].id());
    assert_eq!(asked(&transport, "continuation", &chip_of("Popular")), 1);

    let oldest = client
        .channel_sorted_paged(BLENDER, ChannelTab::Videos, Some(ChannelSort::Oldest), 0, 3)
        .await
        .unwrap();
    assert_eq!(oldest.items()[0].id(), "YE7VzlLtp-4");
    // Every list started from the one fetch of the tab's page
    assert_eq!(asked(&transport, "params", ChannelTab::Videos.params()), 1);
}

#[test_log::test(switchy_async::test)]
async fn a_tab_without_a_sort_chip_cant_be_sorted() {
    let (client, _, _) = anonymous();

    assert_eq!(
        client
            .channel_sorts(BLENDER, ChannelTab::Podcasts)
            .await
            .unwrap(),
        vec![]
    );
    let error = client
        .channel_sorted_paged(
            BLENDER,
            ChannelTab::Podcasts,
            Some(ChannelSort::Popular),
            0,
            5,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("sort chip"), "{error}");
}

#[test_log::test(switchy_async::test)]
async fn the_shorts_live_and_podcasts_tabs_page_like_the_others() {
    let (client, transport, _) = anonymous();

    let shorts = client
        .channel_paged(BLENDER, ChannelTab::Shorts, 0, 50)
        .await
        .unwrap();
    assert_eq!(shorts.items().len(), 10);
    assert!(!shorts.has_more());
    let live = client
        .channel_paged(BLENDER, ChannelTab::Live, 0, 5)
        .await
        .unwrap();
    assert_eq!(live.items()[0].id(), "x-IFZHHKrW8");
    let podcasts = client
        .channel_paged(BLENDER, ChannelTab::Podcasts, 0, 5)
        .await
        .unwrap();
    assert_eq!(podcasts.items().len(), 1);
    for tab in [ChannelTab::Shorts, ChannelTab::Live, ChannelTab::Podcasts] {
        assert_eq!(asked(&transport, "params", tab.params()), 1, "{tab}");
    }
}

#[test_log::test(switchy_async::test)]
async fn a_channel_search_pages_through_what_it_finds() {
    let (client, transport, _) = anonymous();

    let found = client
        .channel_search_paged(BLENDER, "geometry nodes", 25, 10)
        .await
        .unwrap();
    let request = &transport.requests()[0];
    assert_eq!(request.body["browseId"], BLENDER);
    assert_eq!(request.body["params"], CHANNEL_SEARCH_PARAMS);
    assert_eq!(request.body["query"], "geometry nodes");
    let next = parse::continuation(&fixture("browse_channel_search_continuation"));
    assert_eq!(found.items()[5].id(), next.items[0].id());
    assert!(found.items().iter().all(|item| match item {
        SearchItem::Video(video) => video.channel.as_ref().map(|x| x.id.as_str()) == Some(BLENDER),
        SearchItem::Channel(_) | SearchItem::Playlist(_) => true,
    }));
    assert_eq!(transport.requests().len(), 2);

    // Another query is another list
    client
        .channel_search_paged(BLENDER, "grease pencil", 0, 5)
        .await
        .unwrap();
    assert_eq!(asked(&transport, "query", "grease pencil"), 1);
}

#[test_log::test(switchy_async::test)]
async fn playlists_page_through_continuations() {
    let (client, transport, _) = anonymous();

    let page = client
        .playlist_videos_paged("PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB", 8, 4)
        .await
        .unwrap();
    assert_eq!(page.items().len(), 4);
    assert_eq!(page.items()[2].id, "PZ0Ujy9OW5Q");
    assert!(page.has_more());
    let requests = transport.requests();
    assert_eq!(
        requests[0].body["browseId"],
        "VLPLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB"
    );
    assert_eq!(
        requests[1].body["continuation"],
        token_of("browse_playlist")
    );

    let playlist = client
        .playlist("PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB")
        .await
        .unwrap();
    assert_eq!(playlist.playlist.title, "Blender Today LIVE");
    let next = client
        .playlist_continuation(&token_of("browse_playlist"))
        .await
        .unwrap();
    assert_eq!(
        next.continuation.as_deref(),
        Some(token_of("browse_playlist_continuation").as_str())
    );
}

#[test_log::test(switchy_async::test)]
async fn watch_pages_and_player_metadata() {
    let (client, transport, _) = anonymous();

    let page = client.watch("SkVqJ1SGeL0", None).await.unwrap();
    assert_eq!(page.video.title, "Caminandes 3: Llamigos");
    assert_eq!(page.related.items.len(), 6);

    let with_playlist = client
        .watch("SkVqJ1SGeL0", Some("PL6B3937A5D230E335"))
        .await
        .unwrap();
    assert_eq!(with_playlist.playlist.unwrap().videos.len(), 17);
    let requests = transport.requests();
    assert_eq!(requests[0].body["videoId"], "SkVqJ1SGeL0");
    assert_eq!(requests[0].body.get("playlistId"), None);
    assert_eq!(requests[1].body["playlistId"], "PL6B3937A5D230E335");

    let player = client.player("SkVqJ1SGeL0").await.unwrap();
    assert_eq!(player.playability, Playability::Ok);
    assert_eq!(player.details.unwrap().video.duration_secs, Some(150));

    let locked = client.player("sJL6WA-aGkQ").await.unwrap();
    assert!(matches!(
        locked.playability,
        Playability::RegionLocked { .. }
    ));

    transport.queue(Ok(TransportResponse::new(
        200,
        json!({"onResponseReceivedEndpoints": [{"appendContinuationItemsAction": {"continuationItems":
            fixture("next")["contents"]["twoColumnWatchNextResults"]["secondaryResults"]["secondaryResults"]["results"]
        }}]})
        .to_string(),
    )));
    let related = client.related_continuation("token").await.unwrap();
    assert_eq!(related.items.len(), 6);
    assert!(related.continuation.is_some());
    assert_eq!(
        transport.requests().last().unwrap().body["continuation"],
        "token"
    );
}

#[test_log::test(switchy_async::test)]
async fn search_continuation_pages_parse_through_the_client() {
    let (client, _, _) = anonymous();
    let page = client
        .search_continuation(&token_of("search_all"))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 19);
}

#[test]
fn the_default_http_transport_builds() {
    let client = InnerTubeClient::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    assert!(!client.has_cookies());
    assert_eq!(client.context(), &ClientContext::default());
}
