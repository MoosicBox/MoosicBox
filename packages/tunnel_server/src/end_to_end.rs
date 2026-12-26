//! The whole way of a request, over loopback: a client, a TCP proxy that can
//! lose the connection, the tunnel server, the tunnel sender, and a small web
//! server in the place of the `MoosicBox` server.

#![allow(clippy::future_not_send)]

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use actix_web::{
    App, HttpRequest, HttpResponse, HttpServer, body::SizedStream, dev::ServerHandle,
    error::ErrorUnauthorized, web,
};
use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{SinkExt as _, StreamExt as _, stream};
use moosicbox_media_api::{MediaApis, test_utils::FakeVideoApi};
use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
use moosicbox_music_models::ApiSource;
use moosicbox_tunnel::{LEGACY_MAX_MESSAGE_SIZE, MAX_CLIENT_MESSAGE_SIZE, MAX_MESSAGE_SIZE};
use moosicbox_tunnel_sender::sender::{
    TunnelSender, TunnelSenderHandle, TunnelTarget, TunnelTiming,
};
use moosicbox_video_models::{Video, VideoSource};
use moosicbox_ws::{WebsocketSendError, WebsocketSender};
use serde_json::{Value, json};
use switchy_async::{runtime::Handle, sync::mpsc};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, copy, copy_bidirectional},
    net::{TcpSocket, TcpStream},
    sync::broadcast,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest as _},
};

use crate::{
    api,
    auth::hash_token,
    db,
    limits::Limits,
    tests::{TURN, start_ws_server},
};

/// How much `/large` sends at a time.
const PART: usize = 64 * 1024;
const MIB: usize = 1024 * 1024;

const HEARTBEAT: Duration = Duration::from_millis(200);
const TIMEOUT: Duration = Duration::from_secs(1);

const LIMITS: Limits = Limits {
    response_timeout: TIMEOUT,
    heartbeat_interval: HEARTBEAT,
    connection_timeout: TIMEOUT,
    max_held_bytes: usize::MAX,
};

const TIMING: TunnelTiming = TunnelTiming {
    heartbeat_interval: HEARTBEAT,
    connection_timeout: TIMEOUT,
    connect_timeout: Duration::from_secs(5),
    retry_delay: Duration::from_millis(100),
    token_max_age: Duration::from_hours(1),
    response_timeout: Duration::from_secs(30),
    command_timeout: Duration::from_secs(30),
};

/// What a [`Proxy`] does to the connections it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trouble {
    /// Closes them.
    Drop,
    /// Passes nothing on any more, but leaves them open.
    Freeze,
}

/// Passes connections on to a port, until told to make trouble.
struct Proxy {
    port: u16,
    trouble: broadcast::Sender<Trouble>,
}

/// Copies `from` to `to` at `rate` bytes per second.
async fn copy_slowly(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    rate: u32,
) -> std::io::Result<()> {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let size = from.read(&mut buffer).await?;
        if size == 0 {
            return Ok(());
        }
        sleep(Duration::from_secs(1) * u32::try_from(size).unwrap() / rate).await;
        to.write_all(&buffer[..size]).await?;
    }
}

impl Proxy {
    fn new(target: u16) -> Self {
        Self::with_rate(target, None)
    }

    /// Passes on up to `rate` bytes per second of what the sender sends.
    fn with_rate(target: u16, rate: Option<u32>) -> Self {
        let socket = TcpSocket::new_v4().unwrap();
        if rate.is_some() {
            // Not much is on its way then
            socket.set_recv_buffer_size(64 * 1024).unwrap();
        }
        socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
        let listener = socket.listen(16).unwrap();
        let port = listener.local_addr().unwrap().port();
        let trouble = broadcast::Sender::new(8);

        let sender = trouble.clone();
        spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let mut trouble = sender.subscribe();
                spawn(async move {
                    let mut server = TcpStream::connect(("127.0.0.1", target)).await.unwrap();
                    let copy = async {
                        if let Some(rate) = rate {
                            let (from_client, mut to_client) = client.split();
                            let (mut from_server, to_server) = server.split();
                            tokio::select! {
                                _ = copy_slowly(from_client, to_server, rate) => {}
                                _ = copy(&mut from_server, &mut to_client) => {}
                            }
                        } else {
                            let _ = copy_bidirectional(&mut client, &mut server).await;
                        }
                    };
                    tokio::select! {
                        () = copy => {}
                        trouble = trouble.recv() => {
                            if trouble == Ok(Trouble::Freeze) {
                                std::future::pending::<()>().await;
                            }
                        }
                    }
                });
            }
        });
        Self { port, trouble }
    }

    fn make(&self, trouble: Trouble) {
        self.trouble.send(trouble).unwrap();
    }
}

fn spawn(future: impl Future<Output = ()> + Send + 'static) {
    Handle::current().spawn_with_name("test", future);
}

/// What the `MoosicBox` server broadcasts to its own clients: the session and
/// the position of each `SET_SEEK`. Session 1 is slow.
#[derive(Clone, Default)]
struct Broadcasts(Arc<Mutex<Vec<(u64, u64)>>>);

impl Broadcasts {
    fn get(&self) -> Vec<(u64, u64)> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait]
impl WebsocketSender for Broadcasts {
    async fn send(&self, _: &str, _: &str) -> Result<(), WebsocketSendError> {
        Ok(())
    }

    async fn send_all(&self, _: &str) -> Result<(), WebsocketSendError> {
        Ok(())
    }

    async fn send_all_except(&self, _: &str, data: &str) -> Result<(), WebsocketSendError> {
        let data: Value = serde_json::from_str(data).unwrap();
        let session = data["payload"]["sessionId"].as_u64().unwrap();
        let seek = data["payload"]["seek"].as_u64().unwrap();
        if session == 1 {
            // The later ones are faster, so they would win a race
            sleep(Duration::from_millis(100 / (seek + 1))).await;
        }
        self.0.lock().unwrap().push((session, seek));
        Ok(())
    }

    async fn ping(&self) -> Result<(), WebsocketSendError> {
        Ok(())
    }
}

/// Answers with what it was asked.
async fn echo(req: HttpRequest, body: Bytes) -> HttpResponse {
    let headers = req
        .headers()
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
        .collect::<BTreeMap<_, _>>();
    HttpResponse::Ok()
        .insert_header(("etag", "\"echo\""))
        .json(json!({
            "method": req.method().as_str(),
            "path": req.path(),
            "query": req.query_string(),
            "headers": headers,
            "body": body.to_vec(),
        }))
}

/// Sends half of what it promised.
async fn cut(with_length: web::Path<bool>) -> HttpResponse {
    let parts = stream::iter([
        Ok(Bytes::from(vec![1; 100_000])),
        Err(std::io::Error::other("the disk is gone")),
    ]);
    if *with_length {
        HttpResponse::Ok().body(SizedStream::new(200_000, parts))
    } else {
        HttpResponse::Ok().streaming(parts)
    }
}

/// Sends something every now and then, forever.
async fn endless() -> HttpResponse {
    HttpResponse::Ok().streaming(stream::unfold((), |()| async {
        sleep(Duration::from_millis(20)).await;
        Some((Ok::<_, std::io::Error>(Bytes::from_static(b"tick")), ()))
    }))
}

/// Sends `size` bytes as fast as they are taken, and counts them.
async fn large(size: web::Path<usize>, sent: web::Data<AtomicUsize>) -> HttpResponse {
    let size = *size;
    let parts = stream::iter(0..size.div_ceil(PART)).map(move |i| {
        let part = PART.min(size - i * PART);
        sent.fetch_add(part, Ordering::SeqCst);
        Ok::<_, std::io::Error>(Bytes::from(vec![7; part]))
    });
    HttpResponse::Ok().body(SizedStream::new(size as u64, parts))
}

async fn size(body: Bytes) -> String {
    body.len().to_string()
}

async fn hang() -> HttpResponse {
    std::future::pending().await
}

/// Runs a web server on a free port.
macro_rules! serve {
    ($configure:expr) => {{
        let configure = $configure;
        let server = HttpServer::new(move || App::new().configure(configure.clone()))
            .workers(1)
            .shutdown_timeout(0)
            .bind("127.0.0.1:0")
            .unwrap();
        let port = server.addrs()[0].port();
        let server = server.run();
        let handle = server.handle();
        spawn(async move { server.await.unwrap() });
        (port, handle)
    }};
}

/// Everything between a client and the web server.
struct Tunnel {
    /// Where clients connect.
    port: u16,
    /// Between the sender and the tunnel server.
    proxy: Proxy,
    sender: TunnelSender,
    handle: TunnelSenderHandle,
    broadcasts: Broadcasts,
    /// How many bytes `/large` has sent.
    sent: web::Data<AtomicUsize>,
    service_port: u16,
    servers: Vec<ServerHandle>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.handle.close();
        for server in &self.servers {
            drop(server.stop(false));
        }
    }
}

impl Tunnel {
    async fn start(limits: Limits) -> Self {
        Self::with_rate(limits, None).await
    }

    /// A tunnel that takes up to `rate` bytes per second from the sender.
    async fn with_rate(limits: Limits, rate: Option<u32>) -> Self {
        start_ws_server().await;
        db::insert_client_access_token("mine", &hash_token("access"))
            .await
            .unwrap();
        let (port, tunnel_server) = serve!(move |config: &mut web::ServiceConfig| {
            config
                .app_data(web::Data::new(limits))
                .configure(api::configure);
        });
        let sent = web::Data::new(AtomicUsize::new(0));
        let counter = sent.clone();
        let (service_port, web_server) = serve!(move |config: &mut web::ServiceConfig| {
            config
                .app_data(counter.clone())
                .route("/large/{size}", web::get().to(large))
                .route("/cut/{with_length}", web::get().to(cut))
                .route("/endless", web::get().to(endless))
                .route("/hang", web::get().to(hang))
                .route("/size", web::post().to(size))
                .app_data(web::PayloadConfig::new(moosicbox_tunnel::MAX_BODY_SIZE))
                .default_service(web::to(echo));
        });
        let proxy = Proxy::with_rate(port, rate);

        let timing = TunnelTiming {
            connection_timeout: limits.connection_timeout,
            ..TIMING
        };
        let (sender, handle, broadcasts) = start_sender(proxy.port, service_port, timing).await;
        let tunnel = Self {
            port,
            proxy,
            sender,
            handle,
            broadcasts,
            sent,
            service_port,
            servers: vec![tunnel_server, web_server],
        };
        tunnel.connected().await;
        tunnel
    }

    /// Waits until the tunnel is connected, also for the tunnel server.
    async fn connected(&self) {
        until("the tunnel is connected", || {
            self.handle.remote_client_count().is_some()
        })
        .await;
    }

    async fn get(&self, path: &str) -> Answer {
        self.request("GET", path, "", &[]).await
    }

    /// Sends a request as is, so no HTTP client can tidy it up.
    async fn request(&self, method: &str, path: &str, headers: &str, body: &[u8]) -> Answer {
        let mut socket = self.send_request(method, path, headers, body).await;
        let mut answer = vec![];
        // A connection that is cut ends with an error
        let _ = timeout(Duration::from_secs(20), socket.read_to_end(&mut answer))
            .await
            .expect("the request hangs");
        Answer::parse(&answer)
    }

    async fn send_request(
        &self,
        method: &str,
        path: &str,
        headers: &str,
        body: &[u8],
    ) -> TcpStream {
        let separator = if path.contains('?') { '&' } else { '?' };
        let head = format!(
            "{method} {path}{separator}clientId=mine HTTP/1.1\r\nhost: tunnel\r\n\
             authorization: Bearer access\r\nconnection: close\r\n\
             content-length: {}\r\n{headers}\r\n",
            body.len()
        );
        let mut socket = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        socket.write_all(head.as_bytes()).await.unwrap();
        socket.write_all(body).await.unwrap();
        socket
    }

    async fn ws_client(&self) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
        let mut request = format!("ws://127.0.0.1:{}/ws?clientId=mine", self.port)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", "Bearer access".parse().unwrap());
        connect_async(request).await.unwrap().0
    }
}

async fn start_sender(
    tunnel_port: u16,
    service_port: u16,
    timing: TunnelTiming,
) -> (TunnelSender, TunnelSenderHandle, Broadcasts) {
    let database = switchy_database_connection::init_sqlite_sqlx(None)
        .await
        .unwrap();
    let (sender, handle) = TunnelSender::with_target(
        Some(TunnelTarget {
            host: format!("http://127.0.0.1:{tunnel_port}"),
            url: format!("ws://127.0.0.1:{tunnel_port}/ws"),
            client_id: "mine".to_string(),
            access_token: "access".to_string(),
        }),
        Arc::new(database).into(),
    );
    let sender = sender.with_timing(timing);
    let broadcasts = Broadcasts::default();
    let messages = sender.start();
    spawn({
        let sender = sender.clone();
        let broadcasts = broadcasts.clone();
        async move {
            let local = move || {
                let broadcasts = broadcasts.clone();
                async move { Some(broadcasts) }
            };
            sender.serve(service_port, messages, local).await;
        }
    });
    (sender, handle, broadcasts)
}

async fn until(what: &str, condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(15), "never: {what}");
        sleep(Duration::from_millis(5)).await;
    }
}

#[derive(Debug)]
struct Answer {
    status: u16,
    headers: String,
    body: Vec<u8>,
    /// Whether all of the body came.
    complete: bool,
}

impl Answer {
    fn parse(answer: &[u8]) -> Self {
        let end = answer
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("no HTTP response");
        let headers = String::from_utf8(answer[..end].to_vec())
            .unwrap()
            .to_lowercase();
        let status = headers.split(' ').nth(1).unwrap().parse().unwrap();
        let rest = &answer[end + 4..];

        let length = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "));
        let (body, complete) = if headers.contains("transfer-encoding: chunked") {
            Self::dechunk(rest)
        } else {
            let complete = length.is_none_or(|length| length.parse() == Ok(rest.len()));
            (rest.to_vec(), complete)
        };
        Self {
            status,
            headers,
            body,
            complete,
        }
    }

    fn dechunk(mut rest: &[u8]) -> (Vec<u8>, bool) {
        let mut body = vec![];
        while let Some(end) = rest.windows(2).position(|window| window == b"\r\n") {
            let size = std::str::from_utf8(&rest[..end]).unwrap();
            let size = usize::from_str_radix(size, 16).unwrap();
            rest = &rest[end + 2..];
            if size == 0 {
                return (body, true);
            }
            if rest.len() < size + 2 {
                body.extend_from_slice(rest);
                break;
            }
            body.extend_from_slice(&rest[..size]);
            rest = &rest[size + 2..];
        }
        (body, false)
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

#[actix_web::test]
async fn requests_and_answers_arrive_as_they_were_sent() {
    let _turn = TURN.lock().await;
    let tunnel = Tunnel::start(LIMITS).await;

    let query = "q=R%26B%20%231%2B2+100%25&tag=a&tag=b&empty=&flag&u=%C3%A9";
    let body = (0..=255).collect::<Vec<u8>>();
    let headers = "content-type: application/octet-stream\r\nif-none-match: \"abc\"\r\n\
                   if-range: \"abc\"\r\nrange: bytes=0-1\r\naccept: text/html\r\n\
                   accept: text/plain\r\nx-secret: no\r\n";
    let answer = tunnel
        .request("PUT", &format!("/a%2Fb/c%20d?{query}"), headers, &body)
        .await;

    assert_eq!(answer.status, 200, "{answer:?}");
    assert!(answer.complete);
    assert!(answer.headers.contains("etag: \"echo\""));
    let echo = answer.json();
    assert_eq!(echo["method"], "PUT");
    assert_eq!(echo["path"], "/a%2Fb/c%20d");
    assert_eq!(echo["query"], format!("{query}&clientId=mine"));
    assert_eq!(echo["body"], json!(body));
    let headers = &echo["headers"];
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(headers["if-none-match"], "\"abc\"");
    assert_eq!(headers["if-range"], "\"abc\"");
    assert_eq!(headers["range"], "bytes=0-1");
    assert_eq!(headers["accept"], "text/html, text/plain");
    assert_eq!(headers["x-secret"], Value::Null);
    assert_eq!(headers["authorization"], Value::Null);

    let mut large = vec![7; moosicbox_tunnel::MAX_BODY_SIZE];
    let answer = tunnel.request("POST", "/size", "", &large).await;
    assert_eq!(
        answer.body,
        large.len().to_string().as_bytes(),
        "{answer:?}"
    );
    large.push(7);
    let answer = tunnel.request("POST", "/size", "", &large).await;
    assert_eq!(answer.status, 413);

    let answer = tunnel
        .request("POST", "/x", "accept: caf\u{e9}\r\n", &[])
        .await;
    assert_eq!(answer.status, 400, "a header that isn't plain text");
    assert_eq!(tunnel.get("/x").await.status, 200);
}

#[actix_web::test]
async fn every_failure_gets_an_answer() {
    let _turn = TURN.lock().await;
    let tunnel = Tunnel::start(LIMITS).await;

    // Answered by the sender itself
    let media = tunnel.get("/files/media/info?type=TRACK&id=1").await;
    assert_eq!(media.status, 400, "no profile: {media:?}");
    let cover = tunnel.get("/files/albums/1/99999999x1").await;
    assert_eq!(cover.status, 401, "covers need a signature: {cover:?}");
    let method = tunnel.request("POST", "/files/media/info", "", &[]).await;
    assert_eq!(method.status, 405, "{method:?}");

    let hanging = tunnel.get("/hang").await;
    assert_eq!(hanging.status, 504, "{hanging:?}");
    until("the sender gives up as well", || {
        tunnel.sender.requests_in_flight() == 0
    })
    .await;

    for path in ["/cut/true", "/cut/false"] {
        let answer = tunnel.get(path).await;
        assert_eq!(answer.status, 200, "{path}");
        assert!(!answer.body.is_empty(), "{path}");
        assert!(!answer.complete, "{path} looks complete");
    }

    // The server behind the tunnel goes away
    tunnel.servers[1].stop(false).await;
    let answer = tunnel.get("/x").await;
    assert_eq!(answer.status, 502, "{answer:?}");

    // And then the tunnel itself
    tunnel.handle.disable();
    until("the tunnel is off", || !tunnel.handle.is_connected()).await;
    sleep(HEARTBEAT).await;
    assert_eq!(tunnel.get("/x").await.status, 424);
}

#[actix_web::test]
async fn a_lost_connection_ends_its_requests_and_is_opened_again() {
    let _turn = TURN.lock().await;
    // No request ends because it takes too long
    let tunnel = Tunnel::start(Limits {
        response_timeout: Duration::from_secs(60),
        ..LIMITS
    })
    .await;

    for trouble in [Trouble::Drop, Trouble::Freeze] {
        let hanging = tunnel.get("/hang");
        let download = tunnel.get("/endless");
        let make_trouble = async {
            sleep(Duration::from_millis(500)).await;
            tunnel.proxy.make(trouble);
        };
        let start = Instant::now();
        let (hanging, download, ()) = tokio::join!(hanging, download, make_trouble);

        assert_eq!(hanging.status, 502, "{trouble:?}: {hanging:?}");
        assert_eq!(download.status, 200);
        assert_ne!(download.body.len(), 0);
        assert!(!download.complete);
        assert!(start.elapsed() < Duration::from_secs(5));

        until("the tunnel is back", || {
            tunnel.handle.remote_client_count().is_some() && tunnel.sender.requests_in_flight() == 0
        })
        .await;
        assert_eq!(tunnel.get("/x").await.status, 200);
    }
}

#[actix_web::test]
async fn an_older_connection_answers_once_the_newer_one_is_gone() {
    let _turn = TURN.lock().await;
    let tunnel = Tunnel::start(LIMITS).await;

    let (_, newer, _) = start_sender(tunnel.port, tunnel.service_port, TIMING).await;
    until("the newer one is connected", || {
        newer.remote_client_count().is_some()
    })
    .await;
    let _client = tunnel.ws_client().await;
    until("the newer one hears of the client", || {
        newer.remote_client_count() == Some(1)
    })
    .await;
    assert_eq!(tunnel.handle.remote_client_count(), Some(0));

    newer.close();

    until("the older one hears of the client", || {
        tunnel.handle.remote_client_count() == Some(1)
    })
    .await;
    assert_eq!(tunnel.get("/x").await.status, 200);
}

#[actix_web::test]
async fn a_large_download_leaves_room_for_another_one() {
    let _turn = TURN.lock().await;
    // The large one alone would take 32 seconds
    let rate = 4 * MIB;
    let limits = Limits {
        response_timeout: Duration::from_secs(5),
        ..LIMITS
    };
    let tunnel = Tunnel::with_rate(limits, Some(u32::try_from(rate).unwrap())).await;
    let large = 128 * MIB;
    let mut socket = tunnel
        .send_request("GET", &format!("/large/{large}"), "", &[])
        .await;
    let received = AtomicUsize::new(0);
    let download = async {
        let mut buffer = vec![0; PART];
        loop {
            let size = socket.read(&mut buffer).await.unwrap();
            assert_ne!(size, 0, "the large download was cut off");
            received.fetch_add(size, Ordering::SeqCst);
        }
    };
    let other = async {
        sleep(Duration::from_secs(1)).await;
        // Not read long before it can be sent
        let sent = tunnel.sent.load(Ordering::SeqCst);
        let waiting = sent.saturating_sub(received.load(Ordering::SeqCst));
        assert!(waiting < 16 * MIB, "{waiting} bytes wait");

        let answer = tunnel.get(&format!("/large/{MIB}")).await;
        assert_eq!(answer.status, 200, "{}", answer.headers);
        assert!(answer.complete);
        assert_eq!(answer.body.len(), MIB);
    };

    tokio::select! {
        () = download => {}
        () = other => {}
    }

    assert!(tunnel.sent.load(Ordering::SeqCst) < large);
}

#[actix_web::test]
async fn a_client_that_reads_too_slowly_is_cut_off() {
    let _turn = TURN.lock().await;
    let tunnel = Tunnel::start(Limits {
        max_held_bytes: MIB,
        ..LIMITS
    })
    .await;
    let large = 256 * MIB;

    // Reads nothing at first
    let mut socket = tunnel
        .send_request("GET", &format!("/large/{large}"), "", &[])
        .await;
    until("the download starts", || {
        tunnel.sent.load(Ordering::SeqCst) > 0
    })
    .await;
    until("the sender is told to stop", || {
        tunnel.sender.requests_in_flight() == 0
    })
    .await;
    assert!(tunnel.sent.load(Ordering::SeqCst) < large);

    let mut answer = vec![];
    let _ = timeout(Duration::from_secs(20), socket.read_to_end(&mut answer))
        .await
        .expect("the request hangs");
    let answer = Answer::parse(&answer);
    assert_eq!(answer.status, 200);
    assert!(!answer.complete);
    // It got what was held
    assert!(answer.body.len() > MIB, "{}", answer.body.len());
    assert_eq!(tunnel.get("/x").await.status, 200);
}

#[actix_web::test]
async fn parts_of_a_media_file_arrive() {
    let _turn = TURN.lock().await;
    let tunnel = Tunnel::start(LIMITS).await;
    db::insert_signature_token("mine", &hash_token("signature"))
        .await
        .unwrap();
    let bytes = (0..2_000_000_u32)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect::<Vec<_>>();
    let file = std::env::temp_dir().join(format!("moosicbox_tunnel_{}.bin", std::process::id()));
    std::fs::write(&file, &bytes).unwrap();
    let tube = ApiSource::register("EndToEndTube", "End to End Tube");
    let apis = MediaApis::from_apis(
        [],
        [FakeVideoApi::new(tube.clone())
            .with_videos(vec![Video {
                id: "v1".into(),
                title: "A video".to_string(),
                source: VideoSource::Api(tube.clone()),
                api_source: tube.clone(),
                ..Video::default()
            }])
            .with_streams(
                "v1",
                vec![MediaStreamSource::LocalFilePath {
                    path: file.to_string_lossy().to_string(),
                    format: StreamFormat::unknown_audio(),
                    media: MediaRef::video("v1", tube),
                }],
            )
            .boxed()],
    );
    moosicbox_media_api::profiles::PROFILES.upsert("end_to_end".to_string(), apis);
    let get = |range: &'static str| {
        let tunnel = &tunnel;
        async move {
            let path = "/files/media?type=VIDEO&id=v1&source=EndToEndTube&signature=signature";
            let headers = format!("moosicbox-profile: end_to_end\r\n{range}");
            tunnel.request("GET", path, &headers, &[]).await
        }
    };

    let whole = get("").await;
    assert_eq!(
        (whole.status, whole.complete),
        (200, true),
        "{}",
        whole.headers
    );
    assert!(whole.body == bytes, "the file changed on its way");

    let part = get("range: bytes=100000-1499999\r\n").await;
    assert_eq!(
        (part.status, part.complete),
        (206, true),
        "{}",
        part.headers
    );
    assert!(
        part.headers
            .contains("content-range: bytes 100000-1499999/2000000"),
        "{}",
        part.headers
    );
    assert!(part.body == bytes[100_000..1_500_000], "another part came");

    let end = get("range: bytes=-5\r\n").await;
    assert_eq!(
        (end.status, end.body.as_slice()),
        (206, &bytes[1_999_995..])
    );
    let beyond = get("range: bytes=2000000-\r\n").await;
    assert_eq!(beyond.status, 416, "{beyond:?}");
    std::fs::remove_file(file).unwrap();
}

#[actix_web::test]
async fn a_refused_token_is_replaced_at_once() {
    let _turn = TURN.lock().await;
    let retry_delay = Duration::from_secs(2);
    let tunnel = OlderTunnel::start(TunnelTiming {
        retry_delay,
        ..TIMING
    })
    .await;
    // Long enough for the connection to be taken for a good one
    sleep(retry_delay).await;
    assert_eq!(tunnel.server.connected_with(), [1]);

    // A token that still works is used again
    tunnel.proxy.make(Trouble::Drop);
    tunnel.connections(2).await;
    assert_eq!(tunnel.server.connected_with(), [1, 1]);
    sleep(retry_delay).await;

    // As if its 14 days were over
    tunnel.server.expired.store(1, Ordering::SeqCst);
    let start = Instant::now();
    tunnel.proxy.make(Trouble::Drop);
    tunnel.connections(3).await;
    assert!(start.elapsed() < retry_delay, "{:?}", start.elapsed());
    assert_eq!(tunnel.server.connected_with(), [1, 1, 2]);
}

#[actix_web::test]
async fn an_old_token_is_renewed_before_it_expires() {
    let _turn = TURN.lock().await;
    let tunnel = OlderTunnel::start(TunnelTiming {
        token_max_age: Duration::from_millis(1),
        ..TIMING
    })
    .await;

    tunnel.proxy.make(Trouble::Drop);
    tunnel.connections(2).await;

    assert_eq!(tunnel.server.connected_with(), [1, 2]);
}

/// A queue as the players send it.
fn queue(tracks: usize) -> Value {
    (0..tracks)
        .map(|id| {
            json!({
                "type": "TRACK",
                "trackId": id,
                "number": id % 20,
                "title": format!("The title of track {id}"),
                "duration": 215.5,
                "album": format!("The album of track {id}"),
                "albumId": id / 10,
                "albumType": "LP",
                "dateReleased": "2001-02-03T00:00:00Z",
                "artist": "An artist with a name",
                "artistId": id / 100,
                "containsCover": true,
                "blur": false,
                "format": "FLAC",
                "bitDepth": 24,
                "sampleRate": 96_000,
                "channels": 2,
                "trackSource": "LOCAL",
                "apiSource": "Library",
            })
        })
        .collect()
}

/// Moves `session` to `seek`, with `extra` along in the message.
fn set_seek(session: u64, seek: u64, extra: &Value) -> Message {
    json!({
        "type": "SET_SEEK",
        "payload": {
            "sessionId": session,
            "profile": "default",
            "playbackTarget": {"type": "AUDIO_ZONE", "audioZoneId": 1},
            "seek": seek,
        },
        "extra": extra,
    })
    .to_string()
    .into()
}

#[actix_web::test]
async fn long_queues_pass_and_messages_have_a_limit() {
    let _turn = TURN.lock().await;
    // So much JSON keeps the only thread busy for a while
    let tunnel = Tunnel::start(Limits {
        connection_timeout: Duration::from_secs(20),
        ..LIMITS
    })
    .await;
    let mut client = tunnel.ws_client().await;
    until("the client is counted", || {
        tunnel.handle.remote_client_count() == Some(1)
    })
    .await;
    let queue = queue(5_000);

    // From the player to the server
    let message = set_seek(2, 7, &queue);
    assert!(message.len() > 1_000_000, "{}", message.len());
    client.send(message).await.unwrap();
    until("the command arrives", || {
        tunnel.broadcasts.get() == [(2, 7)]
    })
    .await;

    // And from the server to the player. One that is too long is left out
    // without harm to the rest
    let too_long = json!({"tracks": "x".repeat(MAX_MESSAGE_SIZE)});
    tunnel.handle.send_all(&too_long.to_string()).await.unwrap();
    let event = json!({"type": "SESSIONS", "payload": queue});
    tunnel.handle.send_all(&event.to_string()).await.unwrap();
    let received = timeout(Duration::from_secs(10), async {
        loop {
            if let Message::Text(text) = client.next().await.unwrap().unwrap() {
                break serde_json::from_str::<Value>(&text).unwrap();
            }
        }
    });
    let received = received.await.expect("the queue doesn't arrive");
    assert!(received == event, "the queue changed on its way");

    // A player that sends too much only loses its own connection
    let too_long = json!("x".repeat(MAX_CLIENT_MESSAGE_SIZE));
    let _ = client.send(set_seek(2, 8, &too_long)).await;
    until("the client is gone", || {
        tunnel.handle.remote_client_count() == Some(0)
    })
    .await;
    assert_eq!(tunnel.broadcasts.get(), [(2, 7)]);
    assert_eq!(tunnel.get("/x").await.status, 200);
}

#[actix_web::test]
async fn commands_keep_their_order_and_a_slow_one_only_holds_up_its_own() {
    let _turn = TURN.lock().await;
    let tunnel = Tunnel::start(LIMITS).await;
    let mut slow = tunnel.ws_client().await;
    let mut quick = tunnel.ws_client().await;

    for seek in 0..50 {
        slow.send(set_seek(1, seek, &Value::Null)).await.unwrap();
    }
    for seek in 0..50 {
        quick.send(set_seek(2, seek, &Value::Null)).await.unwrap();
    }
    // The first slow command takes 100 ms, and no request waits for it
    assert_eq!(tunnel.get("/x").await.status, 200);
    until("all commands ran", || tunnel.broadcasts.get().len() == 100).await;

    let broadcasts = tunnel.broadcasts.get();
    for session in [1, 2] {
        let order = broadcasts
            .iter()
            .filter(|(id, _)| *id == session)
            .map(|(_, seek)| *seek)
            .collect::<Vec<_>>();
        assert_eq!(order, (0..50).collect::<Vec<_>>(), "session {session}");
    }
    let last_quick = broadcasts.iter().position(|x| *x == (2, 49)).unwrap();
    let last_slow = broadcasts.iter().position(|x| *x == (1, 49)).unwrap();
    assert!(last_quick < last_slow, "{broadcasts:?}");
}

/// The resident memory of this process, in KiB, where that can be told.
fn resident_memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// `TUNNEL_TEST_REQUESTS` makes it send more requests, to watch the memory.
#[actix_web::test]
async fn finished_and_aborted_requests_leave_nothing_behind() {
    let _turn = TURN.lock().await;
    let requests = switchy_env::var_parse_or("TUNNEL_TEST_REQUESTS", 2_000_usize);
    let tunnel = Tunnel::start(LIMITS).await;

    for part in 0..10 {
        stream::iter(0..requests / 10)
            .for_each_concurrent(16, |i| {
                let tunnel = &tunnel;
                async move {
                    if i % 10 == 0 {
                        // Leaves in the middle of it
                        let mut socket = tunnel.send_request("GET", "/endless", "", &[]).await;
                        socket.read_exact(&mut [0; 16]).await.unwrap();
                    } else {
                        assert_eq!(tunnel.get("/x").await.status, 200);
                    }
                }
            })
            .await;
        println!(
            "{} requests: {:?} KiB",
            (part + 1) * (requests / 10),
            resident_memory()
        );
    }

    until("no request is left", || {
        tunnel.sender.requests_in_flight() == 0
    })
    .await;
}

/// A `MoosicBox` server from before the protocol had a version.
#[actix_web::test]
async fn an_older_server_still_works() {
    let _turn = TURN.lock().await;
    let tunnel = Tunnel::start(LIMITS).await;
    tunnel.handle.disable();
    until("the tunnel is off", || !tunnel.handle.is_connected()).await;
    let url = format!(
        "ws://127.0.0.1:{}/ws?clientId=mine&sender=true",
        tunnel.port
    );
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer access".parse().unwrap());
    let (mut server, _) = connect_async(request).await.unwrap();
    // The other one may only just be gone
    sleep(HEARTBEAT).await;

    let answer = tunnel.request(
        "POST",
        "/x?a=b%26c",
        "content-type: application/json\r\naccept: a/b\r\n",
        b"{\"d\": 1}",
    );
    let respond = async {
        let request = loop {
            if let Message::Text(text) = server.next().await.unwrap().unwrap() {
                break serde_json::from_str::<Value>(&text).unwrap();
            }
        };
        assert_eq!(request["type"], "HTTP");
        assert_eq!(request["query"], json!({"a": "b&c", "clientId": "mine"}));
        assert_eq!(request["payload"], json!({"d": 1}));
        assert_eq!(request["headers"], json!({"accept": "a/b"}));

        // The last packet comes first
        let id = request["request_id"].as_u64().unwrap();
        let packet = |packet_id: u32, last: u8, rest: &[u8]| {
            let mut packet = id.to_be_bytes().to_vec();
            packet.extend_from_slice(&packet_id.to_be_bytes());
            packet.push(last);
            packet.extend_from_slice(rest);
            Message::Binary(packet.into())
        };
        server.send(packet(2, 1, b"lo")).await.unwrap();
        server
            .send(packet(1, 0, b"\x00\xc9\x00\x00\x00\x02{}hel"))
            .await
            .unwrap();
    };
    let (answer, ()) = tokio::join!(answer, respond);

    assert_eq!(answer.status, 201, "{answer:?}");
    assert_eq!(answer.body, b"hello");
    assert!(answer.complete);
}

/// A tunnel server from before the protocol had a version. It checks the
/// signature token of the sender, not its access token, and only takes frames
/// of up to 64 KiB.
struct OlderTunnelServer {
    /// How many tokens it gave out.
    tokens: AtomicUsize,
    /// How many of them, from the first on, it refuses by now.
    expired: AtomicUsize,
    /// The number of the token of each connection.
    connected_with: Mutex<Vec<usize>>,
    /// What comes in, other than pings.
    received: mpsc::Sender<actix_ws::Message>,
}

impl OlderTunnelServer {
    fn connected_with(&self) -> Vec<usize> {
        self.connected_with.lock().unwrap().clone()
    }
}

async fn older_token(server: web::Data<OlderTunnelServer>) -> web::Json<Value> {
    let token = server.tokens.fetch_add(1, Ordering::SeqCst) + 1;
    web::Json(json!({"token": token.to_string()}))
}

async fn older_websocket(
    req: HttpRequest,
    body: web::Payload,
    server: web::Data<OlderTunnelServer>,
) -> actix_web::Result<HttpResponse> {
    let (_, token) = req.query_string().split_once("signature=").unwrap();
    let token = token.parse().unwrap();
    if token <= server.expired.load(Ordering::SeqCst) {
        return Err(ErrorUnauthorized("Unauthorized"));
    }

    let (response, mut session, mut stream) = actix_ws::handle(&req, body)?;
    server.connected_with.lock().unwrap().push(token);
    let request = json!({
        "type": "HTTP",
        "request_id": 5,
        "method": "GET",
        "path": "x",
        "query": {"q": "R&B"},
        "payload": null,
        "headers": null,
        "encoding": "BINARY",
        "profile": null,
    });
    actix_web::rt::spawn(async move {
        session.text(request.to_string()).await.unwrap();
        while let Some(Ok(message)) = stream.recv().await {
            match message {
                actix_ws::Message::Ping(bytes) => {
                    let _ = session.pong(&bytes).await;
                }
                message => drop(server.received.send(message)),
            }
        }
    });
    Ok(response)
}

/// A sender that is connected to an [`OlderTunnelServer`].
struct OlderTunnel {
    server: web::Data<OlderTunnelServer>,
    received: mpsc::Receiver<actix_ws::Message>,
    proxy: Proxy,
    handle: TunnelSenderHandle,
    servers: [ServerHandle; 2],
}

impl Drop for OlderTunnel {
    fn drop(&mut self) {
        self.handle.close();
        for server in &self.servers {
            drop(server.stop(false));
        }
    }
}

impl OlderTunnel {
    async fn start(timing: TunnelTiming) -> Self {
        let (sender, received) = mpsc::unbounded();
        let server = web::Data::new(OlderTunnelServer {
            tokens: AtomicUsize::new(0),
            expired: AtomicUsize::new(0),
            connected_with: Mutex::default(),
            received: sender,
        });
        let (port, tunnel_server) = serve!({
            let server = server.clone();
            move |config: &mut web::ServiceConfig| {
                config
                    .app_data(server.clone())
                    .route("/auth/signature-token", web::post().to(older_token))
                    .route("/ws", web::get().to(older_websocket));
            }
        });
        let (service_port, web_server) = serve!(|config: &mut web::ServiceConfig| {
            config.default_service(web::to(echo));
        });
        let proxy = Proxy::new(port);
        let (_, handle, _) = start_sender(proxy.port, service_port, timing).await;
        let tunnel = Self {
            server,
            received,
            proxy,
            handle,
            servers: [tunnel_server, web_server],
        };
        tunnel.connections(1).await;
        tunnel
    }

    /// Waits until the sender has connected `count` times in all.
    async fn connections(&self, count: usize) {
        until("the sender connects", || {
            self.server.connected_with().len() >= count
        })
        .await;
    }

    async fn receive(&mut self) -> actix_ws::Message {
        timeout(Duration::from_secs(10), self.received.recv_async())
            .await
            .expect("nothing arrives")
            .unwrap()
    }
}

#[actix_web::test]
async fn an_older_tunnel_server_still_works() {
    let _turn = TURN.lock().await;
    let mut tunnel = OlderTunnel::start(TIMING).await;

    let actix_ws::Message::Binary(packet) = tunnel.receive().await else {
        panic!("expected an answer");
    };
    let response = moosicbox_tunnel::TunnelResponse::try_from(packet).unwrap();
    assert_eq!((response.request_id, response.status), (5, Some(200)));
    let echo: Value = serde_json::from_slice(&response.bytes).unwrap();
    assert_eq!(echo["query"], "q=R%26B");

    // More than it can take would make it close the connection
    let too_long = json!("x".repeat(LEGACY_MAX_MESSAGE_SIZE));
    tunnel.handle.send_all(&too_long.to_string()).await.unwrap();
    tunnel.handle.send_all("\"short\"").await.unwrap();
    let actix_ws::Message::Text(text) = tunnel.receive().await else {
        panic!("expected an event");
    };
    assert!(text.contains("short"));
    assert_eq!(tunnel.server.connected_with(), [1]);
}
