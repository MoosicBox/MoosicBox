//! WebSockets of the async client against servers on loopback sockets, some of them tungstenite's.
// Loopback sockets: switchy's or Tokio's (the simulator's TCP cannot reach them).
#![cfg(all(
    feature = "native",
    any(feature = "net-switchy", feature = "net-tokio"),
    not(feature = "simulator")
))]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use futures_util::future::join;
use switchy_http::{
    native::{Client, Error, WsConnectError},
    ws::{CloseFrame, Message},
};
use switchy_http_wire::{Headers, Limits, Parsed, Request, Url, parse_request, ws::Upgrade};
use tungstenite::Message as Theirs;

const TIMEOUT: Duration = Duration::from_secs(20);

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

fn head(stream: &mut impl Read) -> Request {
    let mut buffer = Vec::new();
    loop {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        buffer.push(byte[0]);
        if let Parsed::Complete(head, _) = parse_request(&buffer, &Limits::DEFAULT).unwrap() {
            return head;
        }
    }
}

/// Runs `serve` with the first connection.
fn listen<T: Send + 'static>(
    serve: impl FnOnce(TcpStream) -> T + Send + 'static,
) -> (String, thread::JoinHandle<T>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        serve(stream)
    });
    (address, server)
}

fn url(address: &str) -> Url {
    Url::parse(&format!("ws://{address}/socket")).unwrap()
}

fn close(code: u16, reason: &str) -> CloseFrame {
    CloseFrame {
        code,
        reason: reason.to_owned(),
    }
}

/// Sends back what it gets until the connection is closed.
fn echo(stream: impl Read + Write) -> usize {
    let mut socket = tungstenite::accept(stream).unwrap();
    let mut count = 0;
    while let Ok(message) = socket.read() {
        if message.is_text() || message.is_binary() {
            count += 1;
            socket.send(message).unwrap();
        }
    }
    count
}

#[test]
fn another_implementation_understands_every_length() {
    common::block_on(async {
        let (address, server) = listen(echo);
        let opened = client()
            .websocket_builder(&url(&address))
            .open()
            .await
            .unwrap();
        assert_eq!(opened.remote.unwrap().to_string(), address);
        let mut socket = opened.socket;
        let lengths = [0, 1, 7, 8, 125, 126, 127, 65_535, 65_536, 300_000];
        for length in lengths {
            let text = Message::Text("\u{e9}x".repeat(length / 3));
            socket.send(text.clone()).await.unwrap();
            assert_eq!(socket.next().await.unwrap().unwrap(), text);
            let data = (0..=255).cycle().take(length).collect();
            let binary = Message::Binary(data);
            socket.send(binary.clone()).await.unwrap();
            assert_eq!(socket.next().await.unwrap().unwrap(), binary);
        }
        let done = Message::Close(Some(close(1000, "done")));
        socket.send(done.clone()).await.unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap(), done);
        assert_eq!(server.join().unwrap(), lengths.len() * 2);
    });
}

/// How much each side sends before the other reads: more than sockets hold.
const MUCH: usize = 12 * 1024 * 1024;

/// Sends much, and reads only then.
fn send_then_read(stream: impl Read + Write) -> usize {
    let mut socket = tungstenite::accept(stream).unwrap();
    socket.send(Theirs::Binary(vec![1; MUCH].into())).unwrap();
    socket.read().unwrap().len()
}

async fn both_send_much(opened: switchy_http::native::Opened) {
    let (mut reader, mut writer) = opened.socket.split();
    let received = async {
        let Some(Ok(Message::Binary(data))) = reader.next().await else {
            panic!("no message")
        };
        data.len()
    };
    let message = Message::Binary(vec![2; MUCH]);
    let (sent, received) = join(writer.send(&message), received).await;
    sent.unwrap();
    assert_eq!(received, MUCH);
}

#[test]
fn a_split_socket_reads_while_it_writes() {
    common::block_on(async {
        let (address, server) = listen(send_then_read);
        let opened = client()
            .websocket_builder(&url(&address))
            .open()
            .await
            .unwrap();
        both_send_much(opened).await;
        assert_eq!(server.join().unwrap(), MUCH);
    });
}

fn tls() -> (Arc<rustls::ServerConfig>, Arc<rustls::ClientConfig>) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _};
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certs = CertificateDer::pem_slice_iter(include_bytes!("fixtures/localhost.pem"))
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_slice(include_bytes!("fixtures/localhost.key")).unwrap();
    let server = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(include_bytes!("fixtures/ca.pem")) {
        roots.add(cert.unwrap()).unwrap();
    }
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (Arc::new(server), Arc::new(client))
}

fn accept_tls(
    config: Arc<rustls::ServerConfig>,
    stream: TcpStream,
) -> rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
    rustls::StreamOwned::new(rustls::ServerConnection::new(config).unwrap(), stream)
}

#[test]
fn a_split_socket_reads_while_it_writes_over_tls() {
    common::block_on(async {
        let (server_tls, client_tls) = tls();
        let (address, server) =
            listen(move |stream| send_then_read(accept_tls(server_tls, stream)));
        let port = address.rsplit(':').next().unwrap();
        let url = Url::parse(&format!("wss://localhost:{port}/")).unwrap();
        let client = Client::builder()
            .no_proxy()
            .tls_config(client_tls)
            .build()
            .unwrap();
        both_send_much(client.websocket_builder(&url).open().await.unwrap()).await;
        assert_eq!(server.join().unwrap(), MUCH);
    });
}

#[test]
fn the_halves_leave_answers_to_the_writer() {
    common::block_on(async {
        let (address, server) = listen(|stream| {
            let mut socket = tungstenite::accept(stream).unwrap();
            socket.send(Theirs::Ping(b"p".to_vec().into())).unwrap();
            assert_eq!(socket.read().unwrap(), Theirs::Pong(b"p".to_vec().into()));
            let frame = tungstenite::protocol::CloseFrame {
                code: 1012.into(),
                reason: "restart".into(),
            };
            socket.close(Some(frame)).unwrap();
            let Theirs::Close(Some(answer)) = socket.read().unwrap() else {
                panic!("no close")
            };
            u16::from(answer.code)
        });
        let opened = client()
            .websocket_builder(&url(&address))
            .open()
            .await
            .unwrap();
        let (mut reader, mut writer) = opened.socket.split();
        assert_eq!(
            reader.next().await.unwrap().unwrap(),
            Message::Ping(b"p".to_vec())
        );
        writer.send(&Message::Pong(b"p".to_vec())).await.unwrap();
        let Message::Close(Some(frame)) = reader.next().await.unwrap().unwrap() else {
            panic!("no close")
        };
        assert_eq!(frame, close(1012, "restart"));
        assert!(reader.next().await.is_none());
        assert!(!writer.sent_close());
        writer.answer_close(Some(&frame)).await.unwrap();
        writer.answer_close(Some(&frame)).await.unwrap();
        assert!(writer.sent_close());
        let late = writer.send(&Message::Text("late".into())).await;
        assert!(matches!(late, Err(switchy_http::ws::Error::Closed)));
        assert_eq!(server.join().unwrap(), 1012);
    });
}

/// A proxy: answers `CONNECT` and is then the server itself.
fn proxied(mut stream: TcpStream) -> (Request, TcpStream) {
    let request = head(&mut stream);
    stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
    (request, stream)
}

#[test]
fn proxies_get_a_tunnel_with_and_without_tls() {
    common::block_on(async {
        for secure in [false, true] {
            let (server_tls, client_tls) = tls();
            let (address, server) = listen(move |stream| {
                let (request, stream) = proxied(stream);
                if secure {
                    echo(accept_tls(server_tls, stream));
                } else {
                    echo(stream);
                }
                request
            });
            let client = Client::builder()
                .proxy(&format!("http://user:pass@{address}"))
                .unwrap()
                .tls_config(client_tls)
                .build()
                .unwrap();
            let scheme = if secure { "wss" } else { "ws" };
            let url = Url::parse(&format!("{scheme}://localhost/x")).unwrap();
            // (The proxy looks the name up, so its address is not for the rule.)
            let opened = client
                .websocket_builder(&url)
                .connect_to(|_| false)
                .open()
                .await
                .unwrap();
            assert_eq!(opened.remote, None);
            let mut socket = opened.socket;
            let message = Message::Text("through".into());
            socket.send(message.clone()).await.unwrap();
            assert_eq!(socket.next().await.unwrap().unwrap(), message);
            drop(socket);
            let request = server.join().unwrap();
            assert_eq!(request.method, "CONNECT");
            let port = if secure { 443 } else { 80 };
            assert_eq!(request.target, format!("localhost:{port}"));
            assert!(request.headers.contains("proxy-authorization"));
        }
    });
}

#[test]
fn addresses_that_are_not_allowed_get_no_connection() {
    common::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = url(&listener.local_addr().unwrap().to_string());
        let refused = client()
            .websocket_builder(&url)
            .connect_to(|address| !address.is_loopback())
            .timeout(TIMEOUT)
            .open()
            .await
            .unwrap_err();
        let WsConnectError::Http(Error::Address(address)) = refused else {
            panic!("{refused:?}")
        };
        assert!(address.is_loopback());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
}

#[test]
fn refusals_come_with_their_head() {
    common::block_on(async {
        let (address, server) = listen(|mut stream| {
            let request = head(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 403 Forbidden\r\nSet-Cookie: a=1\r\nContent-Length: 0\r\n\r\n",
                )
                .unwrap();
            request
        });
        let mut headers = Headers::new();
        headers.append("Origin", "https://a.example").unwrap();
        let refused = client()
            .websocket_builder(&url(&address))
            .headers(headers)
            .protocol("one")
            .protocol("two")
            .open()
            .await
            .unwrap_err();
        let WsConnectError::Refused(answer) = refused else {
            panic!("{refused:?}")
        };
        assert_eq!(answer.status, 403);
        assert_eq!(answer.headers.get("set-cookie"), Some("a=1"));
        let request = server.join().unwrap();
        assert_eq!(request.headers.get("origin"), Some("https://a.example"));
        let upgrade = Upgrade::from_request(&request).unwrap();
        assert_eq!(upgrade.protocols, ["one", "two"]);
    });
}

#[test]
fn servers_that_do_not_answer_are_left_at_the_deadline() {
    common::block_on(async {
        let (address, server) = listen(|mut stream| {
            head(&mut stream);
            stream.write_all(b"HTTP/1.1 101 Switch").unwrap();
            // Until the client goes.
            stream.read(&mut [0]).unwrap_or(0)
        });
        let start = Instant::now();
        let error = client()
            .websocket_builder(&url(&address))
            .timeout(Duration::from_millis(200))
            .open()
            .await
            .unwrap_err();
        assert!(matches!(error, WsConnectError::Http(Error::Timeout)));
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(server.join().unwrap(), 0);
    });
}

#[test]
fn an_open_socket_has_no_deadline() {
    common::block_on(async {
        let (address, server) = listen(|stream| {
            let mut socket = tungstenite::accept(stream).unwrap();
            thread::sleep(Duration::from_millis(600));
            socket.send(Theirs::text("late")).unwrap();
        });
        let opened = client()
            .websocket_builder(&url(&address))
            .timeout(Duration::from_millis(300))
            .open()
            .await
            .unwrap();
        let mut socket = opened.socket;
        let message = socket.next().await.unwrap().unwrap();
        assert_eq!(message, Message::Text("late".into()));
        server.join().unwrap();
    });
}
