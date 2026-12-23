//! An [`Origin`] behind a server: the app runs as a thin client.
//!
//! Each request goes to the server over HTTP with
//! `Accept: application/vnd.hyperchad.view+json`, so a server built with
//! native-view support answers with the view itself. The server's cookies are
//! kept for this origin only and sent back with every later request.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use hyperchad_renderer::{
    Content, NATIVE_VIEW_MEDIA_TYPE, ResponseMetadata, ResponseNavigation, View,
};

use crate::live::LiveMessage;

use crate::{NavigateError, Origin, OriginFuture, RouteRequest};

/// Why a remote request failed.
#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    /// The server could not be reached or the exchange failed.
    #[error("request to {url} failed: {message}")]
    Http {
        /// The requested URL.
        url: String,
        /// What went wrong.
        message: String,
    },
    /// The server answered with an error status.
    #[error("{url} answered {status}")]
    Status {
        /// The requested URL.
        url: String,
        /// The status code.
        status: u16,
    },
    /// The server's view could not be decoded.
    #[error("{url} sent a view that could not be decoded: {source}")]
    View {
        /// The requested URL.
        url: String,
        /// The decoding error.
        source: serde_json::Error,
    },
}

/// The largest response body accepted from the server.
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

/// A server that answers an app's routes.
pub struct RemoteOrigin {
    base: String,
    client: switchy_http::native::Client,
    cookies: Mutex<BTreeMap<String, String>>,
    cookie_file: Option<std::path::PathBuf>,
    /// The cookie whose value shared-state requests echo, as the server named it.
    csrf_cookie: Mutex<Option<String>>,
    /// The app's breakpoints, as the server last sent them.
    triggers: Mutex<BTreeMap<String, hyperchad_transformer::ResponsiveTrigger>>,
    /// Headers the app adds to every request for a page (see `set_header`).
    headers: Mutex<BTreeMap<String, String>>,
}

impl std::fmt::Debug for RemoteOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Cookies can hold credentials, so only their names are shown.
        let names: Vec<String> = self.cookies().into_keys().collect();
        f.debug_struct("RemoteOrigin")
            .field("base", &self.base)
            .field("cookies", &names)
            .finish_non_exhaustive()
    }
}

impl RemoteOrigin {
    /// The server at `base` (for example `https://example.com`); request paths
    /// are appended to it.
    ///
    /// # Errors
    ///
    /// * If the HTTP client cannot be created (its TLS configuration failed)
    pub fn new(base: impl Into<String>) -> Result<Self, RemoteError> {
        let mut base = base.into();
        while base.ends_with('/') {
            base.pop();
        }
        // Redirects come back as responses: the host follows them as navigations,
        // so its history and current page stay right.
        let client = switchy_http::native::Client::builder()
            .redirect_limit(0)
            // Servers close idle connections after a few seconds (Actix after 5);
            // reusing one they already closed fails the request, so let go first.
            .pool(switchy_http::native::PoolConfig {
                idle_timeout: Some(std::time::Duration::from_secs(4)),
                ..switchy_http::native::PoolConfig::default()
            })
            .build()
            .map_err(|error| RemoteError::Http {
                url: base.clone(),
                message: error.to_string(),
            })?;
        Ok(Self {
            base,
            client,
            cookies: Mutex::new(BTreeMap::new()),
            cookie_file: None,
            csrf_cookie: Mutex::new(None),
            triggers: Mutex::new(BTreeMap::new()),
            headers: Mutex::new(BTreeMap::new()),
        })
    }

    /// Keeps the server's cookies in `path` (one `name=value` per line), so a
    /// session survives the app restarting. Cookies already in the file are
    /// loaded now; the file is rewritten whenever the server changes one.
    ///
    /// The file holds session credentials: keep it in storage only the app can
    /// read, such as Android's app-private files directory.
    #[must_use]
    pub fn with_cookie_file(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        let path = path.into();
        if let Ok(saved) = std::fs::read_to_string(&path) {
            self.set_cookies(saved.lines().filter_map(|line| {
                line.split_once('=')
                    .map(|(name, value)| (name.to_owned(), value.to_owned()))
            }));
        }
        self.cookie_file = Some(path);
        self
    }

    fn save_cookies(&self, cookies: &BTreeMap<String, String>) {
        let Some(path) = &self.cookie_file else {
            return;
        };
        let mut contents = String::new();
        for (name, value) in cookies {
            contents.push_str(name);
            contents.push('=');
            contents.push_str(value);
            contents.push('\n');
        }
        if let Err(error) = std::fs::write(path, contents) {
            log::warn!(
                "remote origin: could not save cookies to {}: {error}",
                path.display()
            );
        }
    }

    /// The server's base URL.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The cookies the server set, by name.
    ///
    /// # Panics
    ///
    /// * If the cookie lock is poisoned
    #[must_use]
    pub fn cookies(&self) -> BTreeMap<String, String> {
        self.cookies.lock().unwrap().clone()
    }

    /// Seeds cookies, such as ones the app saved from an earlier session.
    ///
    /// # Panics
    ///
    /// * If the cookie lock is poisoned
    pub fn set_cookies(&self, cookies: impl IntoIterator<Item = (String, String)>) {
        self.cookies.lock().unwrap().extend(cookies);
    }

    /// Sends `name: value` with every request for a page from now on, or with
    /// `None` stops sending it: something the server should know of the app
    /// that changes while it runs, such as the device's push registration.
    /// The request's own headers win over it.
    pub fn set_header(&self, name: &str, value: Option<&str>) {
        let mut headers = self
            .headers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let name = name.to_ascii_lowercase();
        match value {
            Some(value) => headers.insert(name, value.to_owned()),
            None => headers.remove(&name),
        };
    }

    /// The app's headers (`set_header`) `request` doesn't set itself.
    fn app_headers(&self, request: &RouteRequest) -> Vec<(String, String)> {
        self.headers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(name, _)| {
                !request
                    .headers
                    .keys()
                    .any(|own| own.eq_ignore_ascii_case(name))
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    fn url(&self, request: &RouteRequest) -> String {
        let mut url = format!("{}{}", self.base, request.path);
        if !request.query.is_empty() {
            let query = qstring::QString::new(
                request
                    .query
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str()))
                    .collect(),
            );
            url.push('?');
            url.push_str(&query.to_string());
        }
        url
    }

    /// Keeps a `Set-Cookie` value for this origin, or forgets it when expired.
    fn store_cookie(&self, header: &str) {
        let mut parts = header.split(';');
        let Some((name, value)) = parts.next().and_then(|pair| pair.split_once('=')) else {
            return;
        };
        let expired = parts.any(|attribute| {
            let attribute = attribute.trim();
            attribute.split_once('=').is_some_and(|(key, value)| {
                key.eq_ignore_ascii_case("max-age") && value.trim() == "0"
            })
        });
        let mut cookies = self
            .cookies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = if expired {
            cookies.remove(name.trim()).is_some()
        } else {
            cookies
                .insert(name.trim().to_owned(), value.trim().to_owned())
                .as_deref()
                != Some(value.trim())
        };
        if changed {
            self.save_cookies(&cookies);
        }
    }

    async fn send(&self, request: RouteRequest) -> Result<Option<Content>, RemoteError> {
        let url = self.url(&request);
        let method = request.method.to_string();
        let mut builder = self.client.request(&method, &url);
        for (name, value) in self.app_headers(&request) {
            builder = builder.header(&name, &value);
        }
        for (name, value) in &request.headers {
            if !matches!(
                name.to_ascii_lowercase().as_str(),
                "accept" | "cookie" | "host" | "content-length"
            ) {
                builder = builder.header(name, value);
            }
        }
        builder = builder.header("accept", NATIVE_VIEW_MEDIA_TYPE);
        let mut cookies = self.cookies();
        cookies.extend(request.cookies.clone());
        if !cookies.is_empty() {
            let header = cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("; ");
            builder = builder.header("cookie", &header);
        }
        // A change carries the CSRF token as a browser's would: proxies that
        // admit a change only from a page of the app's own (by `Sec-Fetch-Site`,
        // which only a browser sends) can admit this client by it, as no other
        // site's page can add it.
        if !matches!(
            request.method,
            switchy::http::models::Method::Get | switchy::http::models::Method::Head
        ) && let Some(token) = self.csrf_token()
        {
            builder = builder.header(hyperchad_renderer::CSRF_TOKEN_HEADER, &token);
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.to_vec());
        }
        let http = |error: switchy_http::native::Error| RemoteError::Http {
            url: url.clone(),
            message: error.to_string(),
        };
        let response = builder.send().await.map_err(http)?;
        for cookie in response.headers().get_all("set-cookie") {
            self.store_cookie(&String::from_utf8_lossy(cookie));
        }
        if let Some(triggers) = response
            .headers()
            .get(hyperchad_renderer::NATIVE_TRIGGERS_HEADER)
            .and_then(|json| serde_json::from_str(json).ok())
        {
            *self
                .triggers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = triggers;
        }
        if let Some(name) = response
            .headers()
            .get(hyperchad_renderer::NATIVE_CSRF_COOKIE_HEADER)
        {
            *self
                .csrf_cookie
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(name.to_owned());
        }
        let status = response.status();
        if status == 204 {
            return Ok(None);
        }
        if (300..400).contains(&status)
            && let Some(location) = response.headers().get("location")
        {
            return Ok(Some(Content::View(Box::new(self.redirect(location)))));
        }
        if !(200..300).contains(&status) {
            return Err(RemoteError::Status { url, status });
        }
        let content_type = response
            .headers()
            .get("content-type")
            .unwrap_or_default()
            .to_owned();
        let body = response
            .bytes_limited(MAX_RESPONSE_BYTES)
            .await
            .map_err(http)?;
        if content_type.starts_with(NATIVE_VIEW_MEDIA_TYPE) {
            let view: View = serde_json::from_slice(&body)
                .map_err(|source| RemoteError::View { url, source })?;
            Ok(Some(Content::View(Box::new(view))))
        } else {
            Ok(Some(Content::Raw {
                data: body.into(),
                content_type,
            }))
        }
    }

    /// A redirect the host follows: within this origin as an app path, anywhere
    /// else as an external link.
    fn redirect(&self, location: &str) -> View {
        let navigation = location.strip_prefix(&self.base).map_or_else(
            || {
                if location.starts_with('/') && !location.starts_with("//") {
                    ResponseNavigation::Internal(location.to_owned())
                } else {
                    ResponseNavigation::External(location.to_owned())
                }
            },
            |path| {
                ResponseNavigation::Internal(if path.is_empty() {
                    "/".to_owned()
                } else {
                    path.to_owned()
                })
            },
        );
        View {
            response: ResponseMetadata {
                navigation: Some(navigation),
                ..ResponseMetadata::default()
            },
            ..View::default()
        }
    }
}

/// The server's shared-state stream and its command endpoint.
const LIVE_STREAM_PATH: &str = "/$shared-state/transport/sse";
const LIVE_COMMAND_PATH: &str = "/$shared-state/transport";
/// The longest wait between reconnection attempts.
const MAX_LIVE_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);

/// A unique id for one live stream, as the web runtime makes one per tab.
fn live_session_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("native-{nanos:x}-{next}")
}

/// Global events with their JSON values, and a channel with its revision.
type Inbound = (Vec<(&'static str, String)>, Option<(String, u64)>);

/// The `shared-state-*` events an inbound transport message becomes, as the web
/// runtime dispatches them, and its channel and revision when it has them.
fn inbound_events(message: &serde_json::Value) -> Inbound {
    let Some((variant, value)) = message.as_object().and_then(|object| object.iter().next()) else {
        return (Vec::new(), None);
    };
    let json = value.to_string();
    let position = value
        .get("channel_id")
        .and_then(serde_json::Value::as_str)
        .zip(value.get("revision").and_then(serde_json::Value::as_u64));
    let events = match variant.as_str() {
        "Snapshot" => vec![
            ("shared-state-snapshot", json.clone()),
            ("shared-state-update", json),
        ],
        "Event" => vec![
            ("shared-state-event", json.clone()),
            ("shared-state-update", json),
        ],
        "CommandAccepted" => vec![("shared-state-command-accepted", json)],
        "CommandRejected" => vec![("shared-state-command-rejected", json)],
        "Pong" => vec![("shared-state-pong", json)],
        _ => Vec::new(),
    };
    (
        events,
        position.map(|(channel, revision)| (channel.to_owned(), revision)),
    )
}

impl RemoteOrigin {
    fn cookie_header(&self) -> Option<String> {
        let cookies = self.cookies();
        (!cookies.is_empty()).then(|| {
            cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }

    /// Asks the server to send `channel`'s events on the stream `session`;
    /// false if the server refused (say, the stream was opened for someone who
    /// has since signed out, or in as someone else).
    /// The CSRF token the server last gave, from the cookie it named.
    fn csrf_token(&self) -> Option<String> {
        let name = self
            .csrf_cookie
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        self.cookies().get(&name).cloned()
    }

    async fn subscribe(&self, session: &str, channel: &str, last_seen: Option<u64>) -> bool {
        let body = serde_json::json!({
            "Subscribe": { "channel_id": channel, "last_seen_revision": last_seen },
        });
        let url = format!("{}{LIVE_COMMAND_PATH}?session_id={session}", self.base);
        let mut builder = self
            .client
            .request("POST", &url)
            .header("content-type", "application/json")
            .body(body.to_string().into_bytes());
        if let Some(cookies) = self.cookie_header() {
            builder = builder.header("cookie", &cookies);
        }
        if let Some(token) = self.csrf_token() {
            builder = builder.header(hyperchad_renderer::CSRF_TOKEN_HEADER, &token);
        }
        match builder.send().await {
            Ok(response) if response.status() < 400 => true,
            Ok(response) => {
                log::warn!(
                    "live: subscribing to {channel} answered {}",
                    response.status()
                );
                // A client error won't change on this stream; a server error
                // may pass.
                response.status() >= 500
            }
            Err(error) => {
                log::warn!("live: subscribing to {channel} failed: {error}");
                true
            }
        }
    }

    /// One stream: subscribes the channels and forwards messages until the stream
    /// ends (`Ok(true)`) or `channels` closes (`Ok(false)`).
    async fn stream_once(
        &self,
        channels: &flume::Receiver<BTreeSet<String>>,
        current: &mut BTreeSet<String>,
        revisions: &mut BTreeMap<String, u64>,
        sink: &(dyn Fn(LiveMessage) + Send + Sync),
    ) -> Result<bool, String> {
        let session = live_session_id();
        let url = format!("{}{LIVE_STREAM_PATH}?session_id={session}", self.base);
        let mut builder = self.client.get(&url).header("accept", "text/event-stream");
        if let Some(cookies) = self.cookie_header() {
            builder = builder.header("cookie", &cookies);
        }
        let mut response = builder.send().await.map_err(|error| error.to_string())?;
        if response.status() >= 400 {
            return Err(format!("stream answered {}", response.status()));
        }
        sink(LiveMessage::Connected);
        for channel in current.iter() {
            if !self
                .subscribe(&session, channel, revisions.get(channel).copied())
                .await
            {
                return Err(format!("{channel} refused"));
            }
        }
        let mut buffer = String::new();
        loop {
            let chunk = futures::future::select(
                Box::pin(response.chunk()),
                Box::pin(channels.recv_async()),
            )
            .await;
            match chunk {
                futures::future::Either::Left((Ok(Some(bytes)), _)) => {
                    buffer.push_str(&String::from_utf8_lossy(&bytes));
                    // Events end at a blank line; their `data:` lines carry JSON.
                    while let Some(end) = buffer.find("\n\n") {
                        let event: String = buffer.drain(..end + 2).collect();
                        let data: String = event
                            .lines()
                            .filter_map(|line| line.strip_prefix("data:"))
                            .map(str::trim_start)
                            .collect::<Vec<_>>()
                            .join("\n");
                        let Ok(message) = serde_json::from_str(&data) else {
                            continue;
                        };
                        let (events, position) = inbound_events(&message);
                        if let Some((channel, revision)) = position {
                            if revisions
                                .get(&channel)
                                .is_some_and(|seen| *seen >= revision)
                            {
                                continue;
                            }
                            revisions.insert(channel, revision);
                        }
                        for (name, value) in events {
                            sink(LiveMessage::Event {
                                name: name.to_owned(),
                                value,
                            });
                        }
                    }
                }
                futures::future::Either::Left((Ok(None), _)) => return Ok(true),
                futures::future::Either::Left((Err(error), _)) => return Err(error.to_string()),
                futures::future::Either::Right((Ok(next), _)) => {
                    // A channel refused on this stream: a new one, with the
                    // cookies the app has now, may be allowed it.
                    let added = next.difference(current).cloned().collect::<Vec<_>>();
                    *current = next;
                    for channel in &added {
                        if !self
                            .subscribe(&session, channel, revisions.get(channel).copied())
                            .await
                        {
                            return Err(format!("{channel} refused"));
                        }
                    }
                }
                futures::future::Either::Right((Err(_), _)) => return Ok(false),
            }
        }
    }
}

impl crate::live::LiveSource for RemoteOrigin {
    fn run<'a>(
        &'a self,
        channels: flume::Receiver<BTreeSet<String>>,
        sink: Box<dyn Fn(LiveMessage) + Send + Sync + 'a>,
    ) -> std::pin::Pin<Box<dyn futures::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let mut revisions = BTreeMap::new();
            let mut backoff = std::time::Duration::from_secs(1);
            // Nothing to follow until the page names a channel.
            let Ok(mut current) = channels.recv_async().await else {
                return;
            };
            loop {
                match self
                    .stream_once(&channels, &mut current, &mut revisions, &*sink)
                    .await
                {
                    Ok(false) => return,
                    Ok(true) => backoff = std::time::Duration::from_secs(1),
                    Err(error) => log::debug!("live: {error}"),
                }
                sink(LiveMessage::Disconnected);
                switchy_async::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_LIVE_BACKOFF);
                // Take the newest channels seen while waiting.
                while let Ok(next) = channels.try_recv() {
                    current = next;
                }
                if channels.is_disconnected() && channels.is_empty() {
                    return;
                }
            }
        })
    }
}

impl Origin for RemoteOrigin {
    fn responsive_triggers(&self) -> BTreeMap<String, hyperchad_transformer::ResponsiveTrigger> {
        self.triggers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn request(&self, request: RouteRequest) -> OriginFuture<'_> {
        Box::pin(async move {
            self.send(request)
                .await
                .map_err(|error| NavigateError::Handler(Box::new(error)))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    use super::*;
    use crate::live::LiveSource as _;

    /// A one-request HTTP server answering with `response`; returns its base URL
    /// and a receiver for the raw request it got.
    fn serve_once(response: String) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(&String::from_utf8_lossy(&body));
            sent.send(request).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
        });
        (base, received)
    }

    fn view_response(view: &View, extra_headers: &str) -> String {
        let body = serde_json::to_string(view).unwrap();
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {NATIVE_VIEW_MEDIA_TYPE}\r\ncontent-length: {}\r\n{extra_headers}connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn requests_ask_for_views_and_keep_the_servers_cookies() {
        let view = View {
            primary: Some(hyperchad_transformer::Container {
                str_id: Some("remote-page".into()),
                ..hyperchad_transformer::Container::default()
            }),
            title: Some("Remote".into()),
            ..View::default()
        };
        let (base, received) = serve_once(view_response(
            &view,
            "set-cookie: session=abc123; Path=/; HttpOnly\r\n",
        ));
        let origin = RemoteOrigin::new(format!("{base}/")).unwrap();
        let mut request =
            RouteRequest::from_path("/game/7?tab=board", crate::RequestInfo::default());
        request.cookies.insert("theme".into(), "dark".into());
        let Some(Content::View(answered)) = origin.request(request).await.unwrap() else {
            panic!("expected a view");
        };
        assert_eq!(
            answered.primary.unwrap().str_id.as_deref(),
            Some("remote-page")
        );
        assert_eq!(answered.title.as_deref(), Some("Remote"));
        let sent = received.recv().unwrap().to_ascii_lowercase();
        assert!(sent.starts_with("get /game/7?tab=board http/1.1"), "{sent}");
        assert!(
            sent.contains(&format!("accept: {NATIVE_VIEW_MEDIA_TYPE}")),
            "{sent}"
        );
        assert!(sent.contains("cookie: theme=dark"), "{sent}");
        assert_eq!(
            origin.cookies().get("session").map(String::as_str),
            Some("abc123")
        );
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn the_apps_headers_go_with_every_page_request_until_cleared() {
        let origin = |base| {
            let origin = RemoteOrigin::new(base).unwrap();
            origin.set_header("X-Push-Registration", Some("fcm:abc"));
            origin.set_header("x-gone", Some("1"));
            origin.set_header("X-Gone", None);
            origin
        };
        let (base, received) = serve_once(view_response(&View::default(), ""));
        origin(base)
            .request(RouteRequest::from_path("/", crate::RequestInfo::default()))
            .await
            .unwrap();
        let sent = received.recv().unwrap().to_ascii_lowercase();
        assert!(sent.contains("x-push-registration: fcm:abc"), "{sent}");
        assert!(!sent.contains("x-gone"), "{sent}");

        // The request's own header wins.
        let (base, received) = serve_once(view_response(&View::default(), ""));
        let mut request = RouteRequest::from_path("/", crate::RequestInfo::default());
        request
            .headers
            .insert("x-push-registration".into(), "fcm:own".into());
        origin(base).request(request).await.unwrap();
        let sent = received.recv().unwrap().to_ascii_lowercase();
        assert!(sent.contains("x-push-registration: fcm:own"), "{sent}");
        assert!(!sent.contains("fcm:abc"), "{sent}");
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn stored_cookies_go_back_and_expired_ones_are_forgotten() {
        let (base, received) = serve_once(view_response(
            &View::default(),
            "set-cookie: session=; Max-Age=0\r\n",
        ));
        let origin = RemoteOrigin::new(base).unwrap();
        origin.set_cookies([("session".to_owned(), "abc123".to_owned())]);
        origin
            .request(RouteRequest::from_path(
                "/logout",
                crate::RequestInfo::default(),
            ))
            .await
            .unwrap();
        assert!(
            received
                .recv()
                .unwrap()
                .to_ascii_lowercase()
                .contains("cookie: session=abc123")
        );
        assert!(origin.cookies().is_empty());
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn changes_carry_the_csrf_token_and_reads_do_not() {
        for (method, carries) in [
            (switchy::http::models::Method::Post, true),
            (switchy::http::models::Method::Get, false),
        ] {
            let (base, received) = serve_once(view_response(&View::default(), ""));
            let origin = RemoteOrigin::new(base).unwrap();
            origin.set_cookies([("app-csrf".to_owned(), "token-1".to_owned())]);
            *origin.csrf_cookie.lock().unwrap() = Some("app-csrf".to_owned());
            let mut request =
                RouteRequest::from_path("/games/7/compose", crate::RequestInfo::default());
            request.method = method;
            origin.request(request).await.unwrap();
            let sent = received.recv().unwrap().to_ascii_lowercase();
            assert_eq!(
                sent.contains("x-hyperchad-csrf-token: token-1"),
                carries,
                "{sent}"
            );
        }
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn redirects_become_navigations_the_host_follows() {
        let (base, _received) = serve_once(
            "HTTP/1.1 303 See Other\r\nlocation: /lobby\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".into(),
        );
        let Some(Content::View(view)) = RemoteOrigin::new(base)
            .unwrap()
            .request(RouteRequest::from_path(
                "/login",
                crate::RequestInfo::default(),
            ))
            .await
            .unwrap()
        else {
            panic!("expected a redirect view");
        };
        assert_eq!(
            view.response.navigation,
            Some(ResponseNavigation::Internal("/lobby".into()))
        );
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn a_cookie_file_keeps_the_session_across_restarts() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("cookies");
        let (base, _received) = serve_once(view_response(
            &View::default(),
            "set-cookie: session=abc123; HttpOnly\r\n",
        ));
        RemoteOrigin::new(&base)
            .unwrap()
            .with_cookie_file(&file)
            .request(RouteRequest::from_path(
                "/login",
                crate::RequestInfo::default(),
            ))
            .await
            .unwrap();
        // A new origin, as after the app restarts, starts with the saved session.
        let restarted = RemoteOrigin::new(&base).unwrap().with_cookie_file(&file);
        assert_eq!(
            restarted.cookies().get("session").map(String::as_str),
            Some("abc123")
        );
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn live_updates_subscribe_the_pages_channels_and_deliver_their_events() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (subscribed, subscriptions) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    head.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                if head.starts_with("POST") {
                    subscribed
                        .send(format!("{head}{}", String::from_utf8_lossy(&body)))
                        .unwrap();
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                        .unwrap();
                } else {
                    // The stream: one event once the subscription arrived, then end.
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")
                        .unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    stream
                        .write_all(
                            b"data: {\"Event\":{\"channel_id\":\"game:1\",\"revision\":3}}\n\n",
                        )
                        .unwrap();
                }
            }
        });
        let origin = RemoteOrigin::new(&base).unwrap();
        origin.set_cookies([("app-csrf".to_owned(), "token-1".to_owned())]);
        *origin.csrf_cookie.lock().unwrap() = Some("app-csrf".to_owned());
        let (channels, receiver) = flume::unbounded();
        channels
            .send(BTreeSet::from(["game:1".to_owned()]))
            .unwrap();
        let messages = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = messages.clone();
        let run = origin.run(
            receiver,
            Box::new(move |message| seen.lock().unwrap().push(message)),
        );
        // It reconnects until its channels close; give it time for one stream.
        switchy_async::time::timeout(std::time::Duration::from_secs(2), run)
            .await
            .ok();
        drop(channels);
        let subscription = subscriptions.recv().unwrap().to_ascii_lowercase();
        assert!(
            subscription.contains("x-hyperchad-csrf-token: token-1"),
            "{subscription}"
        );
        assert!(
            subscription.contains("\"channel_id\":\"game:1\""),
            "{subscription}"
        );
        let messages = messages.lock().unwrap().clone();
        assert_eq!(messages[0], LiveMessage::Connected);
        assert!(messages.contains(&LiveMessage::Event {
            name: "shared-state-event".into(),
            value: "{\"channel_id\":\"game:1\",\"revision\":3}".into(),
        }));
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn error_statuses_fail_the_request() {
        let (base, _received) = serve_once(
            "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                .into(),
        );
        let error = RemoteOrigin::new(base)
            .unwrap()
            .request(RouteRequest::from_path("/", crate::RequestInfo::default()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("500"), "{error}");
    }
}
