//! What the provider tests share: a sqlite profile, a fake `InnerTube`
//! answering with the captured fixtures (and signed-in account feeds made
//! from them), a fake extractor answering with captured yt-dlp output, and
//! a stream sizer that records what it sized; and (in [`googlevideo`]) a
//! googlevideo stand-in with a scripted extractor.

#![allow(dead_code, clippy::missing_panics_doc)]

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_youtube::{
    YoutubeVideoApi,
    auth::{AuthOptions, YoutubeAuth, YoutubeAuths, oauth::OAuthClient},
    extract::{ExtractContext, ExtractError, StreamCache, StreamExtractor, ytdlp::json},
    innertube::{
        pacing::Sleeper,
        parse,
        transport::{Transport, TransportError, TransportRequest, TransportResponse},
    },
    provider::stream::{StreamSizeError, StreamSizer},
};
use moosicbox_youtube_models::{
    extract::{ExtractedVideo, ExtractorStatus},
    innertube::{CHANNEL_SEARCH_PARAMS, ChannelTab, ChannelTabParams as _},
};
use serde_json::{Value, json};
use switchy_database::profiles::LibraryDatabase;

pub mod googlevideo;

/// The Phase 0 capture time (ms since the Unix epoch): the captured
/// googlevideo URLs are fresh then.
pub const CAPTURED_AT_MS: u64 = 1_796_601_754_000;

/// Caminandes 3: the `player` fixture's video and yt-dlp's `normal` capture.
pub const VIDEO: &str = "SkVqJ1SGeL0";
/// The 24/7 live stream yt-dlp's `live` capture has (HLS only).
pub const LIVE: &str = "rFZHOHl-L8A";
/// A video id `YouTube` doesn't have.
pub const MISSING_VIDEO: &str = "AAAAAAAAAAA";
/// A video whose extraction's URLs only work [`NOT_YET_AVAILABLE_FOR`]
/// after it (yt-dlp's `available_at`): the `normal` capture.
pub const NOT_YET_AVAILABLE: &str = "dQw4w9WgXcQ";
/// How long [`NOT_YET_AVAILABLE`]'s URLs don't work after an extraction.
pub const NOT_YET_AVAILABLE_FOR: Duration = Duration::from_millis(300);
/// Blender 4.0 New Features: the `next_chapters` fixture's video, which has
/// chapters.
pub const CHAPTERS_VIDEO: &str = "LcQkk7NbOoY";
/// Blender's channel: the channel fixtures'.
pub const CHANNEL: &str = "UCSMOQeBJ2RAnuFungnQOxLg";
/// The playlist fixture's playlist.
pub const PLAYLIST: &str = "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB";

/// A jar signed in to `YouTube`.
pub const SIGNED_IN_JAR: &str = "# Netscape HTTP Cookie File\n\
     .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tSAPISIDvalue\n\
     #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1900000000\tSID\tsid\n";

pub fn fixture_text(dir: &str, name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir)
        .join(name);
    std::fs::read_to_string(path).unwrap()
}

pub fn innertube(name: &str) -> Value {
    serde_json::from_str(&fixture_text("innertube", &format!("{name}.json"))).unwrap()
}

/// Every value of `key` anywhere under `value`, in document order.
pub fn find_all(value: &Value, key: &str) -> Vec<Value> {
    fn walk(value: &Value, key: &str, out: &mut Vec<Value>) {
        match value {
            Value::Object(map) => {
                for (k, v) in map {
                    if k == key {
                        out.push(v.clone());
                    } else {
                        walk(v, key, out);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, key, out);
                }
            }
            _ => {}
        }
    }
    let mut out = vec![];
    walk(value, key, &mut out);
    out
}

/// The continuation token of a fixture's first list.
pub fn token_of(name: &str) -> String {
    let response = innertube(name);
    let token = match name {
        "search_all" => parse::search(&response).unwrap().page.continuation,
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
            parse::playlist(&response, PLAYLIST)
                .unwrap()
                .page
                .continuation
        }
        "browse_channel_home" => {
            parse::channel(&response, ChannelTab::Home)
                .unwrap()
                .about_continuation
        }
        _ => panic!("no token for {name}"),
    };
    token.unwrap()
}

/// The token of the channel's videos tab's sort chip for `sort`.
pub fn chip_of(sort: moosicbox_video_models::ChannelSort) -> String {
    parse::channel(&innertube("browse_channel_videos"), ChannelTab::Videos)
        .unwrap()
        .sorts
        .into_iter()
        .find(|chip| chip.sort == sort)
        .unwrap()
        .token
}

/// `response` as a signed-in account would get it.
fn signed_in(mut response: Value) -> Value {
    response["responseContext"]["mainAppWebResponseContext"]["loggedOut"] = json!(false);
    response
}

/// A signed-in account feed (subscriptions, playlists) holding `items`.
pub fn feed(items: &[Value]) -> Value {
    json!({
        "responseContext": {"mainAppWebResponseContext": {"loggedOut": false}},
        "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {
            "selected": true,
            "content": {"sectionListRenderer": {"contents": [{"itemSectionRenderer": {
                "contents": items,
            }}]}},
        }}]}},
    })
}

/// The `channelRenderer`s of the channel search fixture (20 channels,
/// Blender's first).
pub fn channel_renderers() -> Vec<Value> {
    find_all(&innertube("search_channels"), "channelRenderer")
        .into_iter()
        .map(|renderer| json!({"channelRenderer": renderer}))
        .collect()
}

/// A playlist lockup for `id`: Blender's first playlist's, with `id`.
pub fn playlist_lockup(id: &str) -> Value {
    let lockup = find_all(&innertube("browse_channel_playlists"), "lockupViewModel")
        .into_iter()
        .next()
        .unwrap();
    let original = lockup["contentId"].as_str().unwrap().to_string();
    let text = serde_json::to_string(&json!({ "lockupViewModel": lockup }))
        .unwrap()
        .replace(&original, id);
    serde_json::from_str(&text).unwrap()
}

/// The `player` fixture's answer as if it were for the video `id`,
/// `length_secs` long.
pub fn player_of(id: &str, length_secs: u64) -> Value {
    let mut player = innertube("player");
    player["videoDetails"]["videoId"] = json!(id);
    player["videoDetails"]["lengthSeconds"] = json!(length_secs.to_string());
    player
}

/// A `player` answer for a video that doesn't exist.
pub fn missing_player() -> Value {
    json!({
        "playabilityStatus": {"status": "ERROR", "reason": "This video is unavailable"},
    })
}

/// An error alert, as `YouTube` answers a playlist that doesn't exist.
pub fn missing_playlist() -> Value {
    json!({
        "alerts": [{"alertRenderer": {
            "type": "ERROR",
            "text": {"runs": [{"text": "The playlist does not exist."}]},
        }}],
    })
}

/// The signed-in account a fake `InnerTube` serves.
#[derive(Debug, Clone)]
pub struct Account {
    /// The subscriptions feed's items
    pub subscriptions: Vec<Value>,
    /// Whether the liked videos list is the playlist fixture (or empty)
    pub likes: bool,
    /// The playlists feed's items
    pub playlists: Vec<Value>,
}

impl Default for Account {
    fn default() -> Self {
        Self {
            subscriptions: channel_renderers(),
            likes: true,
            playlists: vec![
                playlist_lockup(PLAYLIST),
                playlist_lockup("LL"),
                playlist_lockup("PLmissing00000000000000000000000"),
            ],
        }
    }
}

/// A fake `InnerTube` answering with the fixtures, recording requests.
#[derive(Default)]
pub struct FakeInnerTube {
    requests: Mutex<Vec<TransportRequest>>,
    /// The signed-in account's feeds
    pub account: Mutex<Account>,
    /// Requests to fail with this status, by endpoint
    pub failing: Mutex<BTreeMap<String, u16>>,
}

impl FakeInnerTube {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn requests(&self) -> Vec<TransportRequest> {
        self.requests.lock().unwrap().clone()
    }

    /// The endpoints requested, in order (`browse:<browseId or token>`).
    pub fn calls(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|request| {
                let endpoint = endpoint(request);
                let body = &request.body;
                let detail = body["browseId"]
                    .as_str()
                    .or_else(|| body["videoId"].as_str())
                    .or_else(|| body["query"].as_str())
                    .map_or_else(
                        || {
                            if body["continuation"].is_string() {
                                "continuation".to_string()
                            } else {
                                String::new()
                            }
                        },
                        ToString::to_string,
                    );
                format!("{endpoint}:{detail}")
            })
            .collect()
    }

    pub fn clear(&self) {
        self.requests.lock().unwrap().clear();
    }

    fn route(&self, request: &TransportRequest) -> TransportResponse {
        let endpoint = endpoint(request);
        if let Some(status) = self.failing.lock().unwrap().get(endpoint) {
            return TransportResponse::new(*status, r#"{"error":{"message":"failing"}}"#);
        }
        let body = &request.body;
        let continuation = body["continuation"].as_str();
        let ok = |value: Value| TransportResponse::new(200, value.to_string());
        let fixture = |name: &str| ok(innertube(name));
        match (endpoint, continuation) {
            ("search", Some(token)) if token == token_of("search_all") => {
                fixture("search_all_continuation")
            }
            ("search", None) => fixture("search_all"),
            ("browse", Some(token)) if token == token_of("browse_channel_videos") => {
                fixture("browse_channel_videos_continuation")
            }
            ("browse", Some(token)) if token == token_of("browse_channel_playlists") => {
                fixture("browse_channel_playlists_continuation")
            }
            ("browse", Some(token)) if token == token_of("browse_playlist") => {
                fixture("browse_playlist_continuation")
            }
            ("browse", Some(token))
                if token == chip_of(moosicbox_video_models::ChannelSort::Popular) =>
            {
                fixture("browse_channel_videos_popular")
            }
            ("browse", Some(token)) if token == token_of("browse_channel_home") => {
                fixture("browse_channel_about")
            }
            ("browse", None) if body["params"] == CHANNEL_SEARCH_PARAMS => {
                fixture("browse_channel_search")
            }
            ("browse", None) => {
                let account = self.account.lock().unwrap().clone();
                match (body["browseId"].as_str().unwrap(), body["params"].as_str()) {
                    (CHANNEL, Some(params)) if params == ChannelTab::Videos.params() => {
                        fixture("browse_channel_videos")
                    }
                    (CHANNEL, Some(params)) if params == ChannelTab::Playlists.params() => {
                        fixture("browse_channel_playlists")
                    }
                    (CHANNEL, Some(params)) if params == ChannelTab::Shorts.params() => {
                        fixture("browse_channel_shorts")
                    }
                    (CHANNEL, _) => fixture("browse_channel_home"),
                    ("VLLL", None) if account.likes => ok(signed_in(innertube("browse_playlist"))),
                    ("VLLL", None) => ok(signed_in(json!({
                        "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {
                            "selected": true,
                            "content": {"sectionListRenderer": {"contents": [{"itemSectionRenderer": {
                                "contents": [{"playlistVideoListRenderer": {"contents": []}}],
                            }}]}},
                        }}]}},
                    }))),
                    (id, None) if id == format!("VL{PLAYLIST}") => fixture("browse_playlist"),
                    ("FEchannels", None) => ok(feed(&account.subscriptions)),
                    ("FEplaylist_aggregation", None) => ok(feed(&account.playlists)),
                    (id, None) if id.starts_with("VL") => ok(missing_playlist()),
                    _ => TransportResponse::new(
                        404,
                        r#"{"error":{"code":404,"message":"Requested entity was not found."}}"#,
                    ),
                }
            }
            // The fixtures stop after one continuation: later pages are
            // empty, which ends the list.
            ("search" | "browse", Some(_)) => ok(json!({})),
            ("next", None) => match body["videoId"].as_str().unwrap() {
                CHAPTERS_VIDEO => fixture("next_chapters"),
                _ => fixture("next"),
            },
            ("player", None) => match body["videoId"].as_str().unwrap() {
                VIDEO => fixture("player"),
                CHAPTERS_VIDEO => ok(player_of(CHAPTERS_VIDEO, 690)),
                _ => ok(missing_player()),
            },
            ("guide", None) => fixture("guide_anonymous"),
            other => panic!("unexpected request {other:?}"),
        }
    }
}

fn endpoint(request: &TransportRequest) -> &str {
    request
        .url
        .rsplit('/')
        .next()
        .unwrap()
        .split('?')
        .next()
        .unwrap()
}

#[async_trait]
impl Transport for FakeInnerTube {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        self.requests.lock().unwrap().push(request.clone());
        Ok(self.route(&request))
    }
}

/// Returns right away (`InnerTube` pacing and periodic sync waits),
/// recording the waits.
#[derive(Default)]
pub struct NoSleep {
    pub sleeps: Mutex<Vec<Duration>>,
}

#[async_trait]
impl Sleeper for NoSleep {
    async fn sleep(&self, duration: Duration) {
        self.sleeps.lock().unwrap().push(duration);
    }
}

/// A fake extractor answering yt-dlp's captures: `normal` for [`VIDEO`]
/// (and, its URLs not working yet, [`NOT_YET_AVAILABLE`]), `live` for
/// [`LIVE`], and "not found" otherwise. It records each
/// extraction's video and context.
#[derive(Default)]
pub struct FakeExtractor {
    pub calls: Mutex<Vec<(String, ExtractContext)>>,
}

impl FakeExtractor {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn contexts(&self) -> Vec<ExtractContext> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, context)| context.clone())
            .collect()
    }
}

/// yt-dlp's capture `name`, parsed.
pub fn extraction(name: &str) -> ExtractedVideo {
    json::parse(fixture_text("ytdlp", &format!("{name}.json")).as_bytes()).unwrap()
}

#[async_trait]
impl StreamExtractor for FakeExtractor {
    fn name(&self) -> &'static str {
        "fake"
    }

    async fn status(&self) -> ExtractorStatus {
        ExtractorStatus {
            name: "fake".into(),
            available: true,
            ..ExtractorStatus::default()
        }
    }

    async fn extract(
        &self,
        video_id: &str,
        context: &ExtractContext,
    ) -> Result<ExtractedVideo, ExtractError> {
        self.calls
            .lock()
            .unwrap()
            .push((video_id.to_string(), context.clone()));
        match video_id {
            VIDEO => Ok(extraction("normal")),
            NOT_YET_AVAILABLE => {
                let mut video = extraction("normal");
                let available_at = switchy_time::now() + NOT_YET_AVAILABLE_FOR;
                for format in &mut video.formats {
                    format.available_at = Some(available_at);
                }
                Ok(video)
            }
            LIVE => Ok(extraction("live")),
            _ => Err(ExtractError::NotFound {
                message: format!("Video unavailable: {video_id}"),
            }),
        }
    }
}

/// A URL a stream was sized at and the headers it was asked with.
pub type Sized = (String, Vec<(String, String)>);

/// A stream sizer answering a fixed size, recording what it sized.
#[derive(Default)]
pub struct FakeSizer {
    pub sized: Mutex<Vec<Sized>>,
}

#[async_trait]
impl StreamSizer for FakeSizer {
    async fn size(
        &self,
        url: &str,
        headers: &[(String, String)],
    ) -> Result<Option<u64>, StreamSizeError> {
        self.sized
            .lock()
            .unwrap()
            .push((url.to_string(), headers.to_vec()));
        if url.contains("forbidden") {
            return Err(StreamSizeError::Status { status: 403 });
        }
        Ok(Some(42))
    }
}

/// A sqlite profile database with the library schema, at the capture time.
pub async fn library_db() -> LibraryDatabase {
    switchy_time::simulator::set_step_multiplier(1);
    switchy_time::simulator::set_epoch_offset(CAPTURED_AT_MS);
    switchy_time::simulator::reset_step();
    let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library(&*database).await.unwrap();
    Arc::new(database).into()
}

/// A provider over the fakes, for a fresh profile.
pub struct Setup {
    pub db: LibraryDatabase,
    pub auths: YoutubeAuths,
    pub auth: YoutubeAuth,
    pub innertube: Arc<FakeInnerTube>,
    pub extractor: Arc<FakeExtractor>,
    pub sizer: Arc<FakeSizer>,
    pub sync_sleeper: Arc<dyn Sleeper>,
    pub api: YoutubeVideoApi,
}

impl Setup {
    pub async fn new() -> Self {
        Self::with_sync_sleeper(Arc::new(NoSleep::default())).await
    }

    pub async fn with_sync_sleeper(sync_sleeper: Arc<dyn Sleeper>) -> Self {
        let db = library_db().await;
        let auths = YoutubeAuths::new(AuthOptions::new(OAuthClient::http(Duration::from_secs(1))));
        let auth = auths.get("profile", &db).await.unwrap();
        let innertube = FakeInnerTube::new();
        let extractor = FakeExtractor::new();
        let sizer = Arc::new(FakeSizer::default());
        let api =
            YoutubeVideoApi::builder(auth.clone(), Arc::new(StreamCache::new(extractor.clone())))
                .transport(innertube.clone())
                .sleeper(Arc::new(NoSleep::default()))
                .stream_sizer(sizer.clone())
                .sync_sleeper(sync_sleeper.clone())
                .build()
                .await
                .unwrap();
        Self {
            db,
            auths,
            auth,
            innertube,
            extractor,
            sizer,
            sync_sleeper,
            api,
        }
    }

    /// Signs the profile in with a pasted cookie jar.
    pub async fn sign_in(&self) {
        self.auth.submit_cookies(SIGNED_IN_JAR).await.unwrap();
    }

    /// The `(entity_type, source, source_id)` of every `api_sources` row.
    pub async fn api_sources(&self) -> BTreeSet<(String, String, String)> {
        self.db
            .select("api_sources")
            .execute(&*self.db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                let text = |column: &str| row.get(column).unwrap().as_str().unwrap().to_string();
                (text("entity_type"), text("source"), text("source_id"))
            })
            .collect()
    }

    /// How many rows `table` has.
    pub async fn count(&self, table: &str) -> usize {
        self.db
            .select(table)
            .execute(&*self.db)
            .await
            .unwrap()
            .len()
    }
}
