//! The app reaches a real server directly, over this machine's network. The server is a process of
//! its own, and this test is the app.

// Real sockets and the simulated network don't go together
#![cfg(not(feature = "simulator"))]

use std::{
    net::{SocketAddr, TcpListener, UdpSocket},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use futures_util::{SinkExt as _, StreamExt as _};
use moosicbox_auth_models::{
    DEVICE_AUTHORIZATION_PATH, DEVICES_PATH, DeviceAuthorizationResponse, DeviceRights,
    RIGHTS_PATH, TOKEN_PATH, TokenRequest, TokenResponse,
};
use moosicbox_direct_connection::{
    DirectClient, DirectConnection, OpenError, PeerAddr, SecretKey, iroh,
    pairing::{DEVICE_KEY_PATH, DeviceKey, ServerKey},
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
    time::{sleep, timeout},
};

/// The server's process, which ends with the test.
struct Server(Child);

impl Server {
    /// A server with its files in `home` that takes `direct` connections or not.
    fn start(home: &Path, port: u16, direct: bool) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_moosicbox-server"));
        command
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("MOOSICBOX_STATE_DIR", home.join("state"))
            .env("MOOSICBOX_LOG_DIR", home.join("logs"))
            .env("BIND_ADDR", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("TUNNEL_ENABLED", "false")
            .env_remove("DIRECT_CONNECTIONS")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if direct {
            command.env("DIRECT_CONNECTIONS", "true");
        }
        Self(command.spawn().unwrap())
    }

    /// Ends it without a word to anyone, as a power cut does.
    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A port that is free for the server's HTTP service and for direct connections.
fn free_port() -> u16 {
    loop {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = tcp.local_addr().unwrap();
        if UdpSocket::bind(addr).is_ok() {
            return addr.port();
        }
    }
}

async fn device(key: &SecretKey) -> DirectClient {
    let listen = SocketAddr::from(([127, 0, 0, 1], 0));
    let network = iroh::network(key.clone(), Some(listen)).await.unwrap();
    DirectClient::new(key.clone(), network)
}

/// The app's sign-in to a server.
struct SignIn {
    device_id: String,
    access_token: String,
}

/// Signs a device in to the server at `addr`, as its first one or approved by another one with the
/// given rights.
async fn sign_in(addr: &str, approver: Option<(&SignIn, DeviceRights)>) -> SignIn {
    let pairing = ask_json(
        addr,
        "POST",
        DEVICE_AUTHORIZATION_PATH,
        None,
        r#"{"name":"Phone"}"#,
    );
    let pairing: DeviceAuthorizationResponse = serde_json::from_str(&pairing.await).unwrap();
    if let Some((approver, rights)) = approver {
        let (code, rights) = (pairing.user_code, rights.as_str());
        let path = format!("{DEVICES_PATH}/pending/{code}/approve?rights={rights}");
        ask_json(addr, "POST", &path, Some(&approver.access_token), "").await;
    }
    let request = TokenRequest::device_code(pairing.device_code);
    let request = serde_json::to_string(&request).unwrap();
    let tokens = ask_json(addr, "POST", TOKEN_PATH, None, &request).await;
    let tokens: TokenResponse = serde_json::from_str(&tokens).unwrap();
    SignIn {
        device_id: tokens.device_id,
        access_token: tokens.access_token,
    }
}

/// Exchanges keys with the server at `addr`, and returns where to connect to it.
async fn exchange_keys(addr: &str, sign_in: &SignIn, key: &SecretKey) -> PeerAddr {
    let body = serde_json::to_string(&DeviceKey::new(key, &sign_in.device_id)).unwrap();
    let token = Some(sign_in.access_token.as_str());
    let server = ask_json(addr, "PUT", DEVICE_KEY_PATH, token, &body).await;
    let server: ServerKey = serde_json::from_str(&server).unwrap();
    iroh::server_at(
        server.public_key,
        SocketAddr::from(([127, 0, 0, 1], server.port)),
    )
}

/// The body of the server's answer, which must be a success.
async fn ask_json(addr: &str, method: &str, path: &str, token: Option<&str>, body: &str) -> String {
    let answer = send(addr, &format!("{method} {path}"), token, body)
        .await
        .unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 2"), "{method} {path}: {answer}");
    body.to_string()
}

/// The answer of the server at `addr` to `request`, such as `GET /health`.
async fn ask(addr: &str, request: &str) -> std::io::Result<String> {
    send(addr, request, None, "").await
}

async fn send(
    addr: &str,
    request: &str,
    token: Option<&str>,
    body: &str,
) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(addr).await?;
    let token = token.map_or_else(String::new, |token| {
        format!("authorization: Bearer {token}\r\n")
    });
    let request = format!(
        "{request} HTTP/1.1\r\nhost: moosicbox\r\nconnection: close\r\n{token}content-type: \
         application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await?;
    Ok(answer)
}

/// Waits until the server at `addr` says that it's healthy, and returns how long that took.
async fn until_healthy(addr: &str) -> Duration {
    let start = Instant::now();
    timeout(Duration::from_secs(60), async {
        while !ask(addr, "GET /health")
            .await
            .is_ok_and(|answer| answer.contains("\"healthy\":true"))
        {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the server should answer");
    start.elapsed()
}

fn local_addr(connection: &DirectConnection) -> String {
    connection
        .url()
        .strip_prefix("http://")
        .unwrap()
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_reaches_a_server_in_another_process() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let http = format!("127.0.0.1:{port}");
    let key = SecretKey::generate();
    let app = device(&key).await;

    let mut server = Server::start(home.path(), port, true);
    until_healthy(&http).await;

    // Only signed-in devices get to exchange keys
    let owner = sign_in(&http, None).await;
    let account = sign_in(&http, Some((&owner, DeviceRights::Full))).await;
    let token = Some(account.access_token.as_str());
    let put = format!("PUT {DEVICE_KEY_PATH}");
    let sent = serde_json::to_string(&DeviceKey::new(&key, &account.device_id)).unwrap();
    let anonymous = send(&http, &put, None, &sent).await.unwrap();
    assert!(anonymous.contains(" 401 "), "{anonymous}");
    // And only with a key of their own
    let sent = serde_json::to_string(&DeviceKey::new(&key, "another device")).unwrap();
    let of_another = send(&http, &put, token, &sent).await.unwrap();
    assert!(of_another.contains(" 400 "), "{of_another}");

    let server_addr = exchange_keys(&http, &account, &key).await;
    let stranger = device(&SecretKey::generate()).await;
    assert_refused(&stranger, &server_addr).await;

    let connection = app.open(server_addr.clone()).await.unwrap();
    let direct = local_addr(&connection);
    assert_ne!(direct, http);
    until_healthy(&direct).await;

    // The API works, and so does the WebSocket
    let profile = send(&direct, "POST /config/profiles?name=test", token, "")
        .await
        .unwrap();
    assert!(profile.contains("200 OK"), "{profile}");
    let ws = format!(
        "ws://{direct}/ws?moosicboxProfile=test&authorization={}",
        account.access_token
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(ws).await.unwrap();
    let message = r#"{"type":"GET_CONNECTION_ID"}"#;
    ws.send(message.into()).await.unwrap();
    timeout(Duration::from_secs(10), async {
        while !ws
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .is_ok_and(|message| message.contains("\"CONNECTION_ID\""))
        {}
    })
    .await
    .expect("the server should answer over the WebSocket");

    // The address stays the server's when it stops without a word and starts again. The two still
    // know each other
    server.kill();
    let _server = Server::start(home.path(), port, true);
    until_healthy(&http).await;
    let took = until_healthy(&direct).await;
    println!("reached the restarted server after {took:?}");
    assert!(took < Duration::from_secs(30), "{took:?}");

    // It signs itself out this way, and gets the answer. That ends its connections, and it can't
    // come back
    let ws = format!(
        "ws://{direct}/ws?moosicboxProfile=test&authorization={}",
        account.access_token
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(ws).await.unwrap();
    let path = format!("{DEVICES_PATH}/{}", account.device_id);
    ask_json(&direct, "DELETE", &path, token, "").await;
    timeout(Duration::from_secs(5), async {
        while let Some(Ok(_)) = ws.next().await {}
    })
    .await
    .expect("the WebSocket should end");
    assert_refused(&app, &server_addr).await;
}

async fn assert_refused(device: &DirectClient, server: &PeerAddr) {
    let refused = device.open(server.clone()).await;
    assert!(
        matches!(refused, Err(OpenError::UnknownDevice)),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listen_only_device_changes_nothing_over_a_direct_connection() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let http = format!("127.0.0.1:{port}");
    let key = SecretKey::generate();
    let app = device(&key).await;
    let _server = Server::start(home.path(), port, true);
    until_healthy(&http).await;
    let owner = sign_in(&http, None).await;
    let full = Some(owner.access_token.as_str());
    ask_json(&http, "POST", "/config/profiles?name=test", full, "").await;
    let display = sign_in(&http, Some((&owner, DeviceRights::ListenOnly))).await;
    let token = Some(display.access_token.as_str());

    // It may send its key all the same
    let server_addr = exchange_keys(&http, &display, &key).await;
    let connection = app.open(server_addr).await.unwrap();
    let direct = local_addr(&connection);

    // It sees what there is
    let rights = ask_json(&direct, "GET", RIGHTS_PATH, token, "").await;
    assert!(rights.contains("LISTEN_ONLY"), "{rights}");
    let profiles = ask_json(&direct, "GET", "/config/profiles", token, "").await;
    assert!(profiles.contains("test"), "{profiles}");

    for request in [
        "POST /config/profiles?name=new",
        "DELETE /config/profiles?name=test",
        "POST /audio-zone?name=Kitchen",
        "POST /auth/magic-token",
        "POST /auth/settings",
        "POST /player/pause?moosicboxProfile=test",
        "POST /playlist/playlists?name=new&moosicboxProfile=test",
        "DELETE /session/connection?connectionId=1",
        "POST /scan/start-scan?moosicboxProfile=test",
    ] {
        // Neither with its token, nor by leaving it out or claiming to be the server itself
        let refused = send(&direct, request, token, "{}").await.unwrap();
        assert!(refused.contains(" 403 "), "{request}: {refused}");
        let anonymous = send(&direct, request, None, "{}").await.unwrap();
        assert!(anonymous.contains(" 401 "), "{request}: {anonymous}");
        let claims = "HTTP/1.1\r\nmoosicbox-internal-rights: FULL\r\nx-rest:";
        let claims = send(&direct, &format!("{request} {claims}"), token, "{}").await;
        let claims = claims.unwrap();
        assert!(claims.contains(" 403 "), "{request}: {claims}");
    }
    let after = ask_json(&direct, "GET", "/config/profiles", token, "").await;
    assert_eq!(after, profiles);

    let ws = format!(
        "ws://{direct}/ws?moosicboxProfile=test&authorization={}",
        display.access_token
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(ws).await.unwrap();
    let message = r#"{"type":"CREATE_AUDIO_ZONE","payload":{"name":"Kitchen"}}"#;
    ws.send(message.into()).await.unwrap();
    timeout(Duration::from_secs(10), async {
        while !ws
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .is_ok_and(|message| message.contains("\"REFUSED\""))
        {}
    })
    .await
    .expect("the server should refuse the message");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_takes_no_direct_connections_unless_told_to() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();

    let _server = Server::start(home.path(), port, false);
    until_healthy(&format!("127.0.0.1:{port}")).await;

    // Its port is still free
    UdpSocket::bind(("127.0.0.1", port)).unwrap();
}
