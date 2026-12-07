//! An OAuth sign-in's account requests: the bearer token comes from the TV
//! client's device flow, so when the `WEB` client rejects it (an auth error
//! status, a `404`, or a signed-out answer) the `TVHTML5` client is used
//! instead, the client that works is remembered, and the sign-in is told
//! only once the working client is known. Requests that don't need an
//! account go out without a token the web client rejects. Cookie and
//! anonymous requests never use the TV client.

#![allow(clippy::too_many_lines)]

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_youtube::innertube::{
    ClientContext, InnerTubeClient, InnerTubeError,
    auth::{
        CookieJar, CredentialSource, Credentials, CredentialsError, ResponseReport, SessionSignal,
    },
    pacing::Sleeper,
    parse::{self, ParseError},
    transport::{Transport, TransportError, TransportRequest, TransportResponse},
};
use moosicbox_youtube_models::{
    auth::AccountClient,
    innertube::{SearchFilter, SearchItem},
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

const TOKEN: &str = "ya29.SECRET-token";
const BLENDER_TODAY: &str = "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB";

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/innertube")
        .join(format!("{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// `response` as a signed-in answer: the tracking parameter says logged in
/// (the TV client's marker), and so does the web client's context.
fn signed_in(mut response: Value) -> Value {
    if let Some(services) = response["responseContext"]["serviceTrackingParams"].as_array_mut() {
        for param in services
            .iter_mut()
            .filter_map(|service| service["params"].as_array_mut())
            .flatten()
        {
            if param["key"] == "logged_in" {
                param["value"] = json!("1");
            }
        }
    }
    if response["responseContext"]["mainAppWebResponseContext"].is_object() {
        response["responseContext"]["mainAppWebResponseContext"]["loggedOut"] = json!(false);
    }
    response
}

fn answer(status: u16, body: &Value) -> TransportResponse {
    TransportResponse::new(status, body.to_string())
}

/// The token neither client takes: `401 UNAUTHENTICATED`.
fn rejected() -> TransportResponse {
    answer(401, &fixture("tv/web_rejected_token"))
}

/// What a request was: its client, its browse id or continuation, and
/// whether it carried the token.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sent {
    client: String,
    target: String,
    token: bool,
}

fn sent(request: &TransportRequest) -> Sent {
    let body = &request.body;
    let target = body["browseId"]
        .as_str()
        .map(ToString::to_string)
        .or_else(|| body["continuation"].as_str().map(|_| "continuation".into()))
        .or_else(|| {
            body["query"]
                .as_str()
                .map(|query| format!("search:{query}"))
        })
        .unwrap_or_default();
    Sent {
        client: body["context"]["client"]["clientName"]
            .as_str()
            .unwrap()
            .to_string(),
        target,
        token: request.header("Authorization") == Some(&format!("Bearer {TOKEN}")),
    }
}

fn web(target: &str, token: bool) -> Sent {
    Sent {
        client: "WEB".into(),
        target: target.into(),
        token,
    }
}

fn tv(target: &str) -> Sent {
    Sent {
        client: "TVHTML5".into(),
        target: target.into(),
        token: true,
    }
}

type Handler = Box<dyn Fn(&Sent) -> TransportResponse + Send + Sync>;

/// Answers each request through a handler, recording them.
struct FakeYoutube {
    handler: Handler,
    requests: Mutex<Vec<TransportRequest>>,
}

impl FakeYoutube {
    fn new(handler: impl Fn(&Sent) -> TransportResponse + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            handler: Box::new(handler),
            requests: Mutex::new(vec![]),
        })
    }

    fn requests(&self) -> Vec<TransportRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn sent(&self) -> Vec<Sent> {
        self.requests().iter().map(sent).collect()
    }

    fn clear(&self) {
        self.requests.lock().unwrap().clear();
    }
}

#[async_trait]
impl Transport for FakeYoutube {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        let response = (self.handler)(&sent(&request));
        self.requests.lock().unwrap().push(request);
        Ok(response)
    }
}

struct NoSleep;

#[async_trait]
impl Sleeper for NoSleep {
    async fn sleep(&self, _duration: Duration) {}
}

/// Gives fixed credentials, remembers the account client, and records what
/// it heard.
struct Source {
    credentials: Credentials,
    account_client: Mutex<Option<AccountClient>>,
    works: Mutex<Vec<AccountClient>>,
    reports: Mutex<Vec<SessionSignal>>,
}

impl Source {
    fn new(credentials: Credentials, account_client: Option<AccountClient>) -> Arc<Self> {
        Arc::new(Self {
            credentials,
            account_client: Mutex::new(account_client),
            works: Mutex::new(vec![]),
            reports: Mutex::new(vec![]),
        })
    }

    fn bearer(account_client: Option<AccountClient>) -> Arc<Self> {
        Self::new(Credentials::Bearer(TOKEN.into()), account_client)
    }

    fn works(&self) -> Vec<AccountClient> {
        self.works.lock().unwrap().clone()
    }

    fn reports(&self) -> Vec<SessionSignal> {
        self.reports.lock().unwrap().clone()
    }

    fn remembered(&self) -> Option<AccountClient> {
        *self.account_client.lock().unwrap()
    }
}

#[async_trait]
impl CredentialSource for Source {
    async fn credentials(&self) -> Result<Credentials, CredentialsError> {
        Ok(self.credentials.clone())
    }

    async fn report(&self, report: ResponseReport) {
        assert!(report.cookie_changes.is_empty());
        self.reports.lock().unwrap().push(report.session);
    }

    async fn account_client(&self) -> Option<AccountClient> {
        self.remembered()
    }

    async fn account_client_works(&self, client: AccountClient) {
        self.works.lock().unwrap().push(client);
        *self.account_client.lock().unwrap() = Some(client);
    }
}

fn client(youtube: &Arc<FakeYoutube>, source: &Arc<Source>) -> InnerTubeClient {
    InnerTubeClient::builder()
        .transport(youtube.clone())
        .sleeper(Arc::new(NoSleep))
        .credentials(source.clone())
        .visitor_data(Some("visitor".into()))
        .build()
        .unwrap()
}

/// The TV client's signed-in Liked videos (the public playlist's page,
/// marked signed in: the signed-in page isn't captured).
fn tv_liked() -> Value {
    signed_in(fixture("tv/browse_playlist"))
}

#[test_log::test(switchy_async::test)]
async fn a_token_the_web_client_rejects_falls_back_to_the_tv_client_and_is_remembered() {
    let youtube = FakeYoutube::new(|sent| match (sent.client.as_str(), sent.target.as_str()) {
        ("WEB", "VLLL") => rejected(),
        ("TVHTML5", "VLLL") => answer(200, &tv_liked()),
        ("WEB", "search:blender") if !sent.token => answer(200, &fixture("search_all")),
        other => panic!("unexpected {other:?}"),
    });
    let source = Source::bearer(None);
    let client = client(&youtube, &source);

    let liked = client.liked_videos().await.unwrap();
    assert_eq!(liked.playlist.id, "LL");
    assert_eq!(liked.page.items.len(), 10);
    assert_eq!(liked.page.items[0].id, "x-IFZHHKrW8");
    assert_eq!(youtube.sent(), [web("VLLL", true), tv("VLLL")]);
    // Told once the working client is known: it works, and is signed in
    assert_eq!(source.works(), [AccountClient::Tv]);
    assert_eq!(source.reports(), [SessionSignal::SignedIn]);

    // The TV request is the TV client's, with the token
    let request = &youtube.requests()[1];
    assert_eq!(request.header("X-YouTube-Client-Name"), Some("7"));
    assert_eq!(request.header("User-Agent"), Some(parse::tv::TV_USER_AGENT));
    assert_eq!(
        request.body["context"]["client"]["clientVersion"],
        parse::tv::DEFAULT_TV_CLIENT_VERSION
    );
    assert_eq!(request.body["context"]["client"]["hl"], "en");
    assert_eq!(request.body["context"]["client"]["gl"], "US");
    assert_eq!(request.body["context"]["client"]["visitorData"], "visitor");

    // Remembered: the next account request goes to the TV client at once
    youtube.clear();
    client.liked_videos().await.unwrap();
    assert_eq!(youtube.sent(), [tv("VLLL")]);

    // A request that doesn't need an account goes out without the token
    // the web client rejects
    youtube.clear();
    let results = client.search("blender", SearchFilter::All).await.unwrap();
    assert!(!results.page.items.is_empty());
    assert_eq!(youtube.sent(), [web("search:blender", false)]);
    assert_eq!(
        source.reports(),
        [SessionSignal::SignedIn, SessionSignal::SignedIn],
        "an answer without the token says nothing about it"
    );
}

#[test_log::test(switchy_async::test)]
async fn a_signed_out_web_answer_or_a_missing_page_falls_back_too() {
    for web_answer in [
        // The web client ignores the token: Liked videos "doesn't exist"
        answer(200, &fixture("browse_liked_anonymous")),
        answer(404, &fixture("tv/browse_liked_anonymous")),
        answer(
            403,
            &json!({"error": {"code": 403, "message": "Forbidden"}}),
        ),
        answer(
            400,
            &json!({"error": {"code": 400, "message": "Bad Request"}}),
        ),
    ] {
        let web_answer = Mutex::new(Some(web_answer));
        let youtube = FakeYoutube::new(move |sent| match sent.client.as_str() {
            "WEB" => web_answer.lock().unwrap().take().unwrap(),
            _ => answer(200, &tv_liked()),
        });
        let source = Source::bearer(None);

        let liked = client(&youtube, &source).liked_videos().await.unwrap();
        assert_eq!(liked.page.items.len(), 10);
        assert_eq!(youtube.sent(), [web("VLLL", true), tv("VLLL")]);
        assert_eq!(source.remembered(), Some(AccountClient::Tv));
        assert_eq!(source.reports(), [SessionSignal::SignedIn]);
    }
}

#[test_log::test(switchy_async::test)]
async fn a_web_client_that_takes_the_token_is_used_and_remembered() {
    let youtube = FakeYoutube::new(|sent| match (sent.client.as_str(), sent.target.as_str()) {
        ("WEB", "VLLL") => answer(200, &signed_in(fixture("browse_playlist"))),
        other => panic!("unexpected {other:?}"),
    });
    let source = Source::bearer(None);

    let liked = client(&youtube, &source).liked_videos().await.unwrap();
    assert_eq!(liked.page.items.len(), 10);
    assert_eq!(youtube.sent(), [web("VLLL", true)]);
    assert_eq!(source.works(), [AccountClient::Web]);
    assert_eq!(source.reports(), [SessionSignal::SignedIn]);
}

#[test_log::test(switchy_async::test)]
async fn a_remembered_tv_client_is_tried_first_and_the_web_one_after() {
    // The TV client stopped taking the token; the web one takes it now
    let youtube = FakeYoutube::new(|sent| match sent.client.as_str() {
        "TVHTML5" => rejected(),
        _ => answer(200, &signed_in(fixture("browse_playlist"))),
    });
    let source = Source::bearer(Some(AccountClient::Tv));

    client(&youtube, &source).liked_videos().await.unwrap();
    assert_eq!(youtube.sent(), [tv("VLLL"), web("VLLL", true)]);
    assert_eq!(source.remembered(), Some(AccountClient::Web));
}

#[test_log::test(switchy_async::test)]
async fn a_token_both_clients_reject_is_reported_signed_out_once() {
    let youtube = FakeYoutube::new(|sent| match (sent.client.as_str(), sent.token) {
        (_, true) => rejected(),
        ("WEB", false) => answer(200, &fixture("browse_playlist")),
        other => panic!("unexpected {other:?}"),
    });
    let source = Source::bearer(None);
    let client = client(&youtube, &source);

    for result in [
        client.liked_videos().await.map(|_| ()),
        client.subscriptions().await.map(|_| ()),
        client.user_playlists().await.map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(InnerTubeError::NotSignedIn)),
            "{result:?}"
        );
    }
    assert_eq!(
        youtube.sent(),
        [
            web("VLLL", true),
            tv("VLLL"),
            web("FEchannels", true),
            tv("FEsubscriptions"),
            web("FEplaylist_aggregation", true),
            tv("FEplaylist_aggregation"),
        ]
    );
    assert_eq!(source.works(), vec![]);
    assert_eq!(
        source.reports(),
        [SessionSignal::SignedOut; 3],
        "once per account request, not per client"
    );

    // A playlist anyone may see still shows, without the token
    youtube.clear();
    let page = client.playlist(BLENDER_TODAY).await.unwrap();
    assert_eq!(page.playlist.title, "Blender Today LIVE");
    let browse_id = format!("VL{BLENDER_TODAY}");
    assert_eq!(
        youtube.sent(),
        [
            web(&browse_id, true),
            tv(&browse_id),
            web(&browse_id, false)
        ]
    );
    assert_eq!(source.reports().len(), 4);
}

/// A page both clients refuse with a `400`/`404` isn't the token's fault:
/// a playlist that doesn't exist answers `400 INVALID_ARGUMENT` to both
/// clients, signed in or not (live, 2026-12-07), so the sign-in isn't told.
#[test_log::test(switchy_async::test)]
async fn a_page_both_clients_refuse_without_a_401_leaves_the_sign_in_alone() {
    let youtube = FakeYoutube::new(|sent| {
        let error = |code: u16, status| json!({"error": {"code": code, "status": status}});
        match (sent.client.as_str(), sent.target.as_str()) {
            (_, "VLPLmissing") => answer(400, &error(400, "INVALID_ARGUMENT")),
            ("WEB", "VLLL") => answer(403, &error(403, "PERMISSION_DENIED")),
            ("TVHTML5", "VLLL") => answer(404, &fixture("tv/browse_liked_anonymous")),
            other => panic!("unexpected {other:?}"),
        }
    });
    let source = Source::bearer(None);
    let client = client(&youtube, &source);

    // A playlist that doesn't exist: the request's error, after trying it
    // without the token too
    let error = client.playlist("PLmissing").await.unwrap_err();
    assert!(
        matches!(error, InnerTubeError::Http { status: 400, .. }),
        "{error:?}"
    );
    assert_eq!(
        youtube.sent(),
        [
            web("VLPLmissing", true),
            tv("VLPLmissing"),
            web("VLPLmissing", false)
        ]
    );

    // An account page neither client serves: the TV client's error
    youtube.clear();
    let error = client.liked_videos().await.unwrap_err();
    assert!(
        matches!(error, InnerTubeError::Http { status: 404, .. }),
        "{error:?}"
    );
    assert_eq!(youtube.sent(), [web("VLLL", true), tv("VLLL")]);

    assert_eq!(source.works(), vec![]);
    assert_eq!(source.reports(), vec![], "the sign-in is fine");
    assert!(!format!("{error:?}").contains("SECRET"));
}

#[test_log::test(switchy_async::test)]
async fn other_failures_dont_fall_back_or_tell_anything() {
    let youtube = FakeYoutube::new(|_| {
        answer(
            500,
            &json!({"error": {"code": 500, "message": "Internal error"}}),
        )
    });
    let source = Source::bearer(None);

    let error = client(&youtube, &source).liked_videos().await.unwrap_err();
    assert!(
        matches!(error, InnerTubeError::Http { status: 500, .. }),
        "{error:?}"
    );
    assert_eq!(youtube.sent(), [web("VLLL", true)]);
    assert_eq!(source.works(), vec![]);
    assert_eq!(source.reports(), vec![]);
    assert!(!format!("{error:?}").contains("SECRET"));
}

#[test_log::test(switchy_async::test)]
async fn public_requests_the_web_client_rejects_the_token_for_go_out_without_it() {
    let youtube = FakeYoutube::new(|sent| match sent.token {
        true => rejected(),
        false => answer(200, &fixture("search_all")),
    });
    let source = Source::bearer(None);
    let client = client(&youtube, &source);

    client.search("blender", SearchFilter::All).await.unwrap();
    assert_eq!(
        youtube.sent(),
        [web("search:blender", true), web("search:blender", false)]
    );
    // Nothing is known about the token from a request that doesn't need it
    assert_eq!(source.reports(), vec![]);
    assert_eq!(source.remembered(), None);

    // A signed-out answer to a public request says nothing either
    let youtube = FakeYoutube::new(|_| answer(200, &fixture("search_all")));
    let client = InnerTubeClient::builder()
        .transport(youtube.clone())
        .sleeper(Arc::new(NoSleep))
        .credentials(source.clone())
        .build()
        .unwrap();
    client.search("blender", SearchFilter::All).await.unwrap();
    assert_eq!(youtube.sent(), [web("search:blender", true)]);
    assert_eq!(source.reports(), vec![]);
}

#[test_log::test(switchy_async::test)]
async fn tv_pages_page_through_the_tv_client() {
    let youtube = FakeYoutube::new(|sent| match (sent.client.as_str(), sent.target.as_str()) {
        ("TVHTML5", "VLLL") => answer(200, &tv_liked()),
        ("TVHTML5", "continuation") => {
            answer(200, &signed_in(fixture("tv/browse_playlist_continuation")))
        }
        other => panic!("unexpected {other:?}"),
    });
    let source = Source::bearer(Some(AccountClient::Tv));

    let page = client(&youtube, &source)
        .liked_videos_paged(0, 15)
        .await
        .unwrap();
    assert_eq!(page.len(), 15);
    assert_eq!(page[10].id, "nR6eHz6w3uI");
    assert_eq!(youtube.sent(), [tv("VLLL"), tv("continuation")]);
    let token = youtube.requests()[1].body["continuation"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(token.starts_with("4qmFsgJcEiRWTFBMYTFGMmRkR3lhXzg3SEo3MnZf"));
    assert_eq!(
        source.reports(),
        [SessionSignal::SignedIn, SessionSignal::SignedIn]
    );
}

#[test_log::test(switchy_async::test)]
async fn tv_subscriptions_and_playlists_parse() {
    let subscriptions = signed_in(json!({
        "responseContext": {"serviceTrackingParams": [{"service": "GFEEDBACK", "params": [{"key": "logged_in", "value": "0"}]}]},
        "contents": {"tvBrowseRenderer": {"content": {"tvSecondaryNavRenderer": {"sections": [
            {"tvSecondaryNavSectionRenderer": {"tabs": [
                {"tabRenderer": {"title": "All", "endpoint": {"browseEndpoint": {"browseId": "FEsubscriptions"}}}},
                {"tabRenderer": {
                    "title": "Blender",
                    "endpoint": {"browseEndpoint": {"browseId": "UCSMOQeBJ2RAnuFungnQOxLg", "canonicalBaseUrl": "/@BlenderOfficial"}}
                }}
            ]}}
        ]}}}}
    }));
    let unknown = signed_in(json!({
        "responseContext": {"serviceTrackingParams": [{"service": "GFEEDBACK", "params": [{"key": "logged_in", "value": "0"}]}]},
        "contents": {"tvBrowseRenderer": {"content": {"tvSurfaceContentRenderer": {"content": {"someNewRenderer": {}}}}}}
    }));
    let unknown_subscriptions = Mutex::new(false);
    let youtube =
        FakeYoutube::new(
            move |sent| match (sent.client.as_str(), sent.target.as_str()) {
                ("TVHTML5", "FEsubscriptions") if !*unknown_subscriptions.lock().unwrap() => {
                    *unknown_subscriptions.lock().unwrap() = true;
                    answer(200, &subscriptions)
                }
                ("TVHTML5", "FEsubscriptions") => answer(200, &unknown),
                ("TVHTML5", "FEplaylist_aggregation") => {
                    answer(200, &signed_in(fixture("tv/browse_channel_home")))
                }
                other => panic!("unexpected {other:?}"),
            },
        );
    let source = Source::bearer(Some(AccountClient::Tv));
    let client = client(&youtube, &source);

    let channels = client.subscriptions().await.unwrap();
    assert_eq!(
        channels
            .items
            .iter()
            .map(|channel| (channel.id.as_str(), channel.handle.as_deref()))
            .collect::<Vec<_>>(),
        [("UCSMOQeBJ2RAnuFungnQOxLg", Some("@BlenderOfficial"))]
    );
    let playlists = client.user_playlists().await.unwrap();
    assert_eq!(playlists.items.len(), 4);

    // A page the parser doesn't know is an error, not an empty account
    let error = client.subscriptions().await.unwrap_err();
    assert!(
        matches!(error, InnerTubeError::Parse(ParseError::Missing { .. })),
        "{error:?}"
    );
}

#[test_log::test(switchy_async::test)]
async fn cookie_and_anonymous_requests_never_use_the_tv_client() {
    let jar =
        CookieJar::parse(".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tSECRETsid").unwrap();
    for credentials in [Credentials::Cookies(jar), Credentials::Anonymous] {
        let youtube = FakeYoutube::new(|sent| match sent.client.as_str() {
            "WEB" => rejected(),
            other => panic!("unexpected {other}"),
        });
        let source = Source::new(credentials, Some(AccountClient::Tv));

        let error = client(&youtube, &source).liked_videos().await.unwrap_err();
        assert!(matches!(error, InnerTubeError::NotSignedIn), "{error:?}");
        assert_eq!(youtube.sent().len(), 1);
        assert_eq!(source.works(), vec![]);
    }
}

#[test_log::test(switchy_async::test)]
async fn the_tv_identity_can_be_changed_and_keeps_the_language() {
    let youtube = FakeYoutube::new(|sent| match sent.client.as_str() {
        "WEB" => rejected(),
        _ => answer(200, &tv_liked()),
    });
    let source = Source::bearer(None);
    let client = InnerTubeClient::builder()
        .transport(youtube.clone())
        .sleeper(Arc::new(NoSleep))
        .credentials(source.clone())
        .context(ClientContext {
            hl: "de".into(),
            gl: "DE".into(),
            ..ClientContext::default()
        })
        .tv_context(ClientContext {
            client_version: "7.20990101.00.00".into(),
            ..ClientContext::tv()
        })
        .build()
        .unwrap();

    client.liked_videos().await.unwrap();
    let request = &youtube.requests()[1];
    assert_eq!(
        request.body["context"]["client"],
        json!({
            "clientName": "TVHTML5",
            "clientVersion": "7.20990101.00.00",
            "hl": "de",
            "gl": "DE",
        })
    );
    assert_eq!(
        request.header("X-YouTube-Client-Version"),
        Some("7.20990101.00.00")
    );
    assert_eq!(ClientContext::tv().client_name, "TVHTML5");
    assert_eq!(ClientContext::default().client_id, "1");
    let item = SearchItem::Video(client.liked_videos().await.unwrap().page.items[0].clone());
    assert_eq!(item.id(), "x-IFZHHKrW8");
}
