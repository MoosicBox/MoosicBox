//! A googlevideo stand-in and a scripted extractor, for playing and
//! downloading through the provider without the network: the fake answers
//! ranges like googlevideo, refuses URLs with `403` as scripted, and records
//! every request.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{Read as _, Write as _},
    net::TcpListener,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use moosicbox_youtube::{
    extract::{ExtractContext, ExtractError, StreamExtractor},
    innertube::transport::{Transport, TransportError, TransportRequest, TransportResponse},
};
use moosicbox_youtube_models::extract::{ExtractedFormat, ExtractedVideo, ExtractorStatus};
use serde_json::{Value, json};

use super::{extraction, innertube};

/// A resource the fake googlevideo serves.
struct Resource {
    bytes: Vec<u8>,
    /// Refuse every `GET` after this many with `403` (a URL that expired or
    /// that an outdated extractor produced).
    refuse_after: Option<usize>,
    gets: usize,
}

/// A googlevideo stand-in: `GET`s of `/videoplayback/<name>?<query>` answered
/// like googlevideo answers them (`206` with `Content-Range`, `416` past the
/// end, `200` without `Range`), refused with `403` as scripted. Every request
/// is recorded as `"<path and query> <range>"`.
pub struct Googlevideo {
    address: String,
    resources: Arc<Mutex<BTreeMap<String, Resource>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

pub static GOOGLEVIDEO: LazyLock<Googlevideo> = LazyLock::new(Googlevideo::start);

impl Googlevideo {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let resources = Arc::new(Mutex::new(BTreeMap::new()));
        let requests = Arc::new(Mutex::new(vec![]));
        {
            let resources = Arc::clone(&resources);
            let requests = Arc::clone(&requests);
            std::thread::spawn(move || {
                for socket in listener.incoming() {
                    let Ok(socket) = socket else { return };
                    let resources = Arc::clone(&resources);
                    let requests = Arc::clone(&requests);
                    std::thread::spawn(move || answer(socket, &resources, &requests));
                }
            });
        }
        Self {
            address,
            resources,
            requests,
        }
    }

    /// Serves `bytes` at `path` (with its query), refusing `GET`s after
    /// `refuse_after`. Returns its URL.
    pub fn serve(&self, path: &str, bytes: Vec<u8>, refuse_after: Option<usize>) -> String {
        self.resources.lock().unwrap().insert(
            path.to_string(),
            Resource {
                bytes,
                refuse_after,
                gets: 0,
            },
        );
        format!("{}{path}", self.address)
    }

    /// The `Range`s asked for `path` (with its query), in order (`HEAD`s and
    /// requests without a range as `"-"`).
    pub fn ranges(&self, path: &str) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter_map(|request| request.strip_prefix(&format!("{path} ")))
            .map(str::to_string)
            .collect()
    }
}

fn answer(
    mut socket: std::net::TcpStream,
    resources: &Mutex<BTreeMap<String, Resource>>,
    requests: &Mutex<Vec<String>>,
) {
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut request = vec![];
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") {
        if socket.read_exact(&mut byte).is_err() {
            return;
        }
        request.push(byte[0]);
    }
    let request = String::from_utf8(request).unwrap();
    let mut first = request.lines().next().unwrap().split(' ');
    let method = first.next().unwrap().to_string();
    let path = first.next().unwrap().to_string();
    let range = request
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("range"))
        .map(|(_, value)| value.trim().to_string());
    requests.lock().unwrap().push(format!(
        "{path} {}",
        if method == "GET" {
            range.clone().unwrap_or_else(|| "-".to_string())
        } else {
            method.clone()
        }
    ));
    let bytes = {
        let mut resources = resources.lock().unwrap();
        let Some(resource) = resources.get_mut(&path) else {
            let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            return;
        };
        if method == "GET" {
            resource.gets += 1;
            if resource
                .refuse_after
                .is_some_and(|after| resource.gets > after)
            {
                let _ = socket.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return;
            }
        }
        resource.bytes.clone()
    };
    let len = bytes.len();
    let (status, start, end) = match range
        .as_deref()
        .and_then(|range| range.strip_prefix("bytes="))
        .and_then(|range| range.split_once('-'))
    {
        None => (200, 0, len),
        Some((first, last)) => {
            let first = first.parse::<usize>().unwrap();
            if first >= len {
                let _ = socket.write_all(
                    format!(
                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                );
                return;
            }
            let end = last
                .parse::<usize>()
                .map_or(len, |last| (last + 1).min(len));
            (206, first, end)
        }
    };
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n",
        if status == 200 {
            "OK"
        } else {
            "Partial Content"
        },
        if method == "HEAD" { len } else { end - start },
    );
    if status == 206 {
        head.push_str("Content-Range: bytes ");
        head.push_str(&format!("{start}-{}/{len}\r\n", end - 1));
    }
    head.push_str("\r\n");
    if socket.write_all(head.as_bytes()).is_err() || method == "HEAD" {
        return;
    }
    let _ = socket.write_all(&bytes[start..end]);
}

/// Answers `InnerTube` `player` requests with the captured response, as the
/// video asked for (titled `Video <id>`), with its thumbnail at a URL of
/// choice when one is given.
#[derive(Default)]
pub struct PlayerOnly {
    thumbnail: Option<String>,
}

impl PlayerOnly {
    /// Gives every video the one 480x360 thumbnail at `url`.
    #[must_use]
    pub fn with_thumbnail(url: String) -> Self {
        Self {
            thumbnail: Some(url),
        }
    }
}

#[async_trait]
impl Transport for PlayerOnly {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        if !request.url.contains("/player") {
            return Ok(TransportResponse::new(404, "{}"));
        }
        let id = request.body["videoId"].as_str().unwrap().to_string();
        let mut player = innertube("player");
        player["videoDetails"]["videoId"] = Value::String(id.clone());
        player["videoDetails"]["title"] = Value::String(format!("Video {id}"));
        if let Some(url) = &self.thumbnail {
            player["videoDetails"]["thumbnail"]["thumbnails"] =
                json!([{ "url": url, "width": 480, "height": 360 }]);
        }
        Ok(TransportResponse::new(200, player.to_string()))
    }
}

/// Stands in for yt-dlp: each video's extractions in turn (the last one
/// repeating), recording every extraction.
#[derive(Default)]
pub struct ScriptedExtractor {
    extractions: Mutex<BTreeMap<String, VecDeque<ExtractedVideo>>>,
    failures: Mutex<BTreeMap<String, ExtractError>>,
    calls: Mutex<Vec<String>>,
}

impl ScriptedExtractor {
    pub fn script(&self, id: &str, extractions: Vec<ExtractedVideo>) {
        self.extractions
            .lock()
            .unwrap()
            .insert(id.to_string(), extractions.into());
    }

    /// Makes every extraction of `id` fail with `error`.
    pub fn fail(&self, id: &str, error: ExtractError) {
        self.failures.lock().unwrap().insert(id.to_string(), error);
    }

    pub fn calls(&self, id: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|x| *x == id)
            .count()
    }
}

#[async_trait]
impl StreamExtractor for ScriptedExtractor {
    fn name(&self) -> &'static str {
        "scripted"
    }

    async fn status(&self) -> ExtractorStatus {
        ExtractorStatus {
            name: "scripted".into(),
            available: true,
            ..ExtractorStatus::default()
        }
    }

    async fn extract(
        &self,
        video_id: &str,
        _context: &ExtractContext,
    ) -> Result<ExtractedVideo, ExtractError> {
        self.calls.lock().unwrap().push(video_id.to_string());
        if let Some(error) = self.failures.lock().unwrap().get(video_id) {
            return Err(error.clone());
        }
        let mut extractions = self.extractions.lock().unwrap();
        let queue = extractions
            .get_mut(video_id)
            .ok_or_else(|| ExtractError::NotFound {
                message: format!("Video unavailable: {video_id}"),
            })?;
        Ok(if queue.len() > 1 {
            queue.pop_front().unwrap()
        } else {
            queue.front().unwrap().clone()
        })
    }
}

/// An extraction of `id` whose only format is the captured one `format_id`
/// (`251` or `140`) at `url`, of `filesize` (`None`: sized by asking
/// googlevideo), expiring in six hours.
pub fn extracted(id: &str, format_id: &str, url: String, filesize: Option<u64>) -> ExtractedVideo {
    let normal = extraction("normal");
    let expires_at = SystemTime::now() + Duration::from_secs(6 * 60 * 60);
    let format = ExtractedFormat {
        url,
        filesize,
        expires_at: Some(expires_at),
        ..normal.format(format_id).unwrap().clone()
    };
    let mut metadata = normal.metadata;
    metadata.id = id.to_string();
    ExtractedVideo::new(metadata, vec![format])
}
