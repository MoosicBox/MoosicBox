//! The async client against scripted servers on loopback sockets.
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
    net::TcpListener,
    sync::Arc,
    thread,
    time::Duration,
};

use switchy_async::socket::Keepalive;
use switchy_http::native::{Client, Error};
use switchy_http_wire::{Limits, Parsed, Request, parse_request};

fn read_request(stream: &mut impl Read) -> Option<(Request, Vec<u8>)> {
    let mut buffer = Vec::new();
    loop {
        if let Parsed::Complete(head, used) = parse_request(&buffer, &Limits::DEFAULT).unwrap() {
            let length: usize = head
                .headers
                .get("content-length")
                .map_or(0, |value| value.parse().unwrap());
            let mut body = buffer[used..].to_vec();
            while body.len() < length {
                let mut chunk = [0; 1024];
                let read = stream.read(&mut chunk).unwrap();
                assert!(read > 0);
                body.extend_from_slice(&chunk[..read]);
            }
            return Some((head, body));
        }
        let mut chunk = [0; 1024];
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// One connection: answer each request with `respond` until it closes.
fn serve(
    respond: impl Fn(&Request, &[u8]) -> Vec<u8> + Send + 'static,
) -> (String, thread::JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut seen = Vec::new();
        while let Some((head, body)) = read_request(&mut stream) {
            stream.write_all(&respond(&head, &body)).unwrap();
            seen.push(head);
        }
        seen
    });
    (base, handle)
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

/// Linux lists the timer that runs for each connection: 2 is the one that asks a silent peer
/// whether it is still there.
#[cfg(target_os = "linux")]
#[test]
fn connections_ask_silent_servers_whether_they_are_there() {
    fn timer_of_client(server_port: u16) -> String {
        let connections = std::fs::read_to_string("/proc/net/tcp").unwrap();
        let peer = format!("0100007F:{server_port:04X}");
        connections
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .find(|fields| fields[2] == peer)
            .map(|fields| fields[5].split(':').next().unwrap().to_string())
            .unwrap()
    }

    let keepalive = Keepalive {
        idle: Duration::from_secs(60),
        interval: Duration::from_secs(15),
        count: 4,
    };
    common::block_on(async {
        for (keepalive, timer) in [(None, "00"), (Some(keepalive), "02")] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                read_request(&mut stream).unwrap();
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                    .unwrap();
                stream
            });
            let mut builder = Client::builder().no_proxy();
            if let Some(keepalive) = keepalive {
                builder = builder.tcp_keepalive(keepalive);
            }
            let request = builder
                .build()
                .unwrap()
                .get(&format!("http://127.0.0.1:{port}/"));
            let response = request.send().await.unwrap();
            let _stream = server.join().unwrap();
            assert_eq!(timer_of_client(port), timer, "{keepalive:?}");
            drop(response);
        }
    });
}

#[cfg(feature = "json")]
#[test]
fn posts_json_and_streams_a_chunked_answer() {
    common::block_on(async {
        let (base, server) = serve(|head, body| {
            if head.target == "/again" {
                return b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_vec();
            }
            assert_eq!(head.method, "POST");
            assert_eq!(head.headers.get("authorization"), Some("Bearer key"));
            assert_eq!(head.headers.get("content-type"), Some("application/json"));
            assert_eq!(body, br#"{"a":1}"#);
            b"HTTP/1.1 200 OK\r\nX-Flag: 1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n".to_vec()
        });
        let client = client();
        let mut response = client
            .post(&format!("{base}/start"))
            .bearer_auth("key")
            .json(&serde_json::json!({"a": 1}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers().get("x-flag"), Some("1"));
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.unwrap() {
            body.extend_from_slice(&chunk);
        }
        assert_eq!(body, b"abcde");
        // The connection went back to the pool: the second request reuses it.
        let response = client.get(&format!("{base}/again")).send().await.unwrap();
        assert_eq!(response.status(), 204);
        drop(response);
        drop(client);
        let seen = server.join().unwrap();
        assert_eq!(seen.len(), 2);
    });
}

#[cfg(feature = "json")]
#[test]
fn posts_a_url_encoded_form_of_pairs_or_a_map() {
    common::block_on(async {
        let (base, server) = serve(|head, body| {
            assert_eq!(
                head.headers.get("content-type"),
                Some("application/x-www-form-urlencoded")
            );
            // Pairs keep their order; a JSON object's keys come sorted.
            let expected: &[u8] = if head.target == "/pairs" {
                b"grant_type=jwt+bearer&assertion=a%26b%3Dc"
            } else {
                b"assertion=a%26b%3Dc&grant_type=jwt+bearer"
            };
            assert_eq!(body, expected);
            b"HTTP/1.1 204 No Content\r\n\r\n".to_vec()
        });
        let client = client();
        let pairs = client
            .post(&format!("{base}/pairs"))
            .form(&[("grant_type", "jwt bearer"), ("assertion", "a&b=c")])
            .send()
            .await
            .unwrap();
        assert_eq!(pairs.status(), 204);
        drop(pairs);
        let map = client
            .post(&format!("{base}/map"))
            .form(&serde_json::json!({"grant_type": "jwt bearer", "assertion": "a&b=c"}))
            .send()
            .await
            .unwrap();
        assert_eq!(map.status(), 204);
        drop(map);
        drop(client);
        assert_eq!(server.join().unwrap().len(), 2);
    });
}

#[cfg(feature = "json")]
#[test]
fn a_form_that_cannot_be_url_encoded_fails_the_request() {
    common::block_on(async {
        let result = client()
            .post("http://127.0.0.1:9/never")
            .form(&serde_json::json!({"nested": {"a": 1}}))
            .send()
            .await;
        assert!(result.is_err());
    });
}

#[test]
fn redirects_can_be_disabled_and_bodies_bounded() {
    common::block_on(async {
        let (base, server) = serve(|head, _| {
            if head.target == "/redirect" {
                b"HTTP/1.1 307 R\r\nLocation: /x\r\nContent-Length: 0\r\n\r\n".to_vec()
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789"
                    .to_vec()
            }
        });
        let client = Client::builder()
            .no_proxy()
            .redirect_limit(0)
            .build()
            .unwrap();
        let response = client
            .get(&format!("{base}/redirect"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 307);
        assert_eq!(response.bytes_limited(0).await.unwrap(), b"");
        let error = client
            .get(&format!("{base}/big"))
            .send()
            .await
            .unwrap()
            .bytes_limited(4)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            Error::Protocol(switchy_http_wire::Error::BodyTooLarge)
        ));
        drop(client);
        server.join().unwrap();
    });
}

#[test]
fn the_deadline_bounds_a_silent_server() {
    common::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest);
        });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let error = client
            .get(&format!("http://{address}/"))
            .send()
            .await
            .unwrap_err();
        assert!(error.is_timeout(), "{error:?}");
        drop(client);
        server.join().unwrap();
    });
}

#[test]
fn connection_refused_is_a_connect_error() {
    common::block_on(async {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let error = client()
            .get(&format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap_err();
        assert!(error.is_connect(), "{error:?}");
    });
}

#[test]
fn upgrades_hand_over_the_connection() {
    common::block_on(async {
        use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (base, server) = serve(|_, _| {
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: echo\r\nConnection: Upgrade\r\n\r\nearly"
                .to_vec()
        });
        let response = client()
            .get(&base)
            .header("Upgrade", "echo")
            .header("Connection", "Upgrade")
            .send()
            .await
            .unwrap();
        let (head, mut transport, early) = response.upgrade().unwrap();
        assert_eq!(head.status, 101);
        assert_eq!(early, b"early");
        transport.shutdown().await.unwrap();
        let mut rest = Vec::new();
        let _ = transport.read_to_end(&mut rest).await;
        server.join().unwrap();
    });
}

// ---- TLS through switchy_rustls on both ends ----

const CA: &[u8] = include_bytes!("fixtures/ca.pem");
const CERT: &[u8] = include_bytes!("fixtures/localhost.pem");
const KEY: &[u8] = include_bytes!("fixtures/localhost.key");

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn server_config() -> Arc<rustls::ServerConfig> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _};
    let certs = CertificateDer::pem_slice_iter(CERT)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_slice(KEY).unwrap();
    Arc::new(
        rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap(),
    )
}

fn client_config() -> Arc<rustls::ClientConfig> {
    use rustls::pki_types::{CertificateDer, pem::PemObject as _};
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(CA) {
        roots.add(cert.unwrap()).unwrap();
    }
    Arc::new(
        rustls::ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// A blocking TLS server thread answering one request.
fn tls_serve() -> (u16, thread::JoinHandle<Option<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = server_config();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut tls =
            rustls::StreamOwned::new(rustls::ServerConnection::new(config).unwrap(), stream);
        while tls.conn.is_handshaking() {
            if tls.conn.complete_io(&mut tls.sock).is_err() {
                return None;
            }
        }
        let (head, _) = read_request(&mut tls)?;
        tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecure")
            .unwrap();
        tls.conn.send_close_notify();
        let _ = tls.flush();
        Some(head)
    });
    (port, handle)
}

#[test]
fn https_with_a_trusted_root() {
    common::block_on(async {
        let (port, server) = tls_serve();
        let client = Client::builder()
            .no_proxy()
            .https_only(true)
            .tls_config(client_config())
            .build()
            .unwrap();
        let body = client
            .get(&format!("https://localhost:{port}/secret"))
            .send()
            .await
            .unwrap()
            .bytes_limited(64)
            .await
            .unwrap();
        assert_eq!(body, b"secure");
        assert_eq!(server.join().unwrap().unwrap().target, "/secret");
    });
}

#[test]
fn https_rejects_an_untrusted_certificate() {
    common::block_on(async {
        let (port, server) = tls_serve();
        // The platform trust store does not hold the test root.
        let error = client()
            .get(&format!("https://localhost:{port}/"))
            .send()
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Tls(_)), "{error:?}");
        assert!(server.join().unwrap().is_none());
    });
}

#[test]
fn async_tls_server_side() {
    common::block_on(async {
        // TLS roles do not follow TCP roles: the async end dials out and then accepts TLS, so the
        // test needs no async listener. The blocking thread is the TLS client.
        use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
            let connection = rustls::ClientConnection::new(client_config(), name).unwrap();
            let mut tls = rustls::StreamOwned::new(connection, stream);
            tls.write_all(b"ping").unwrap();
            let mut reply = Vec::new();
            tls.read_to_end(&mut reply).unwrap();
            reply
        });
        let socket = switchy_http::net::connect("127.0.0.1", address.port())
            .await
            .unwrap();
        let mut tls = switchy_rustls::accept(server_config(), socket)
            .await
            .unwrap();
        let mut request = [0; 4];
        tls.read_exact(&mut request).await.unwrap();
        assert_eq!(&request, b"ping");
        tls.write_all(b"pong").await.unwrap();
        // A clean close_notify ends the client's read without an error.
        tls.shutdown().await.unwrap();
        assert_eq!(client.join().unwrap(), b"pong");
    });
}

// ---- WebSocket ----

#[test]
fn websocket_round_trip_with_subprotocol_and_close() {
    common::block_on(async {
        use switchy_http::ws::{CloseFrame, Message};
        use switchy_http_wire::ws::{Decoder, Role, Upgrade, encode};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (request, _) = read_request(&mut stream).unwrap();
            assert_eq!(request.headers.get("authorization"), Some("Bearer k"));
            let upgrade = Upgrade::from_request(&request).unwrap();
            let protocol = upgrade.select(&["v1"]);
            let mut bytes = Vec::new();
            upgrade.accept(protocol.as_deref()).encode(&mut bytes);
            // A frame right behind the 101 must reach the client too.
            encode(&Message::Text("hello".into()), None, &mut bytes);
            stream.write_all(&bytes).unwrap();
            let mut decoder = Decoder::new(Role::Server, 1024, 1024);
            let mut buffer = Vec::new();
            let mut received = Vec::new();
            loop {
                let (message, taken) = decoder.decode(&buffer).unwrap();
                buffer.drain(..taken);
                if let Some(message) = message {
                    let close = matches!(message, Message::Close(_));
                    let mut out = Vec::new();
                    match &message {
                        Message::Ping(data) => encode(&Message::Pong(data.clone()), None, &mut out),
                        Message::Binary(_) | Message::Text(_) => encode(&message, None, &mut out),
                        other => encode(other, None, &mut out),
                    }
                    stream.write_all(&out).unwrap();
                    received.push(message);
                    if close {
                        return received;
                    }
                    continue;
                }
                let mut chunk = [0; 1024];
                let read = stream.read(&mut chunk).unwrap();
                assert!(read > 0);
                buffer.extend_from_slice(&chunk[..read]);
            }
        });
        let mut headers = switchy_http_wire::Headers::new();
        headers.append("Authorization", "Bearer k").unwrap();
        let url = switchy_http_wire::Url::parse(&format!("ws://{address}/socket")).unwrap();
        let (mut socket, head) = client()
            .websocket(&url, &["v0", "v1"], &headers, 1024, 1024)
            .await
            .unwrap();
        assert_eq!(head.status, 101);
        assert_eq!(socket.protocol(), Some("v1"));
        assert_eq!(
            socket.next().await.unwrap().unwrap(),
            Message::Text("hello".into())
        );
        socket.send(Message::Binary(vec![1, 2, 3])).await.unwrap();
        assert_eq!(
            socket.next().await.unwrap().unwrap(),
            Message::Binary(vec![1, 2, 3])
        );
        socket.send(Message::Ping(b"p".to_vec())).await.unwrap();
        assert_eq!(
            socket.next().await.unwrap().unwrap(),
            Message::Pong(b"p".to_vec())
        );
        let close = CloseFrame {
            code: 1000,
            reason: "done".into(),
        };
        socket
            .send(Message::Close(Some(close.clone())))
            .await
            .unwrap();
        assert!(matches!(
            socket.send(Message::Text("late".into())).await,
            Err(switchy_http::ws::Error::Closed)
        ));
        assert_eq!(
            socket.next().await.unwrap().unwrap(),
            Message::Close(Some(close))
        );
        assert!(socket.next().await.is_none());
        let received = server.join().unwrap();
        assert_eq!(received.len(), 3);
    });
}

#[test]
fn websocket_fragments_may_arrive_apart() {
    common::block_on(async {
        use switchy_http::ws::Message;
        use switchy_http_wire::ws::Upgrade;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_nodelay(true).unwrap();
            let (request, _) = read_request(&mut stream).unwrap();
            let upgrade = Upgrade::from_request(&request).unwrap();
            let mut bytes = Vec::new();
            upgrade.accept(None).encode(&mut bytes);
            stream.write_all(&bytes).unwrap();
            // Each fragment comes with a ping before it, whose pong says that the client goes on
            // to read the fragment. The next comes only then.
            for fragment in [&b"\x89\x00\x01\x03one"[..], b"\x89\x00\x00\x03two"] {
                stream.write_all(fragment).unwrap();
                let mut pong = [0; 6];
                stream.read_exact(&mut pong).unwrap();
                assert_eq!(pong[..2], [0x8a, 0x80]);
            }
            stream.write_all(b"\x80\x05three\x88\x00").unwrap();
        });
        let url = switchy_http_wire::Url::parse(&format!("ws://{address}/")).unwrap();
        let (mut socket, _) = client()
            .websocket(&url, &[], &switchy_http_wire::Headers::new(), 1024, 1024)
            .await
            .unwrap();
        for _ in 0..2 {
            let ping = socket.next().await.unwrap().unwrap();
            assert_eq!(ping, Message::Ping(Vec::new()));
            socket.send(Message::Pong(Vec::new())).await.unwrap();
        }
        let message = socket.next().await.unwrap().unwrap();
        assert_eq!(message, Message::Text("onetwothree".into()));
        let close = socket.next().await.unwrap().unwrap();
        assert_eq!(close, Message::Close(None));
        server.join().unwrap();
    });
}

#[test]
fn websocket_rejections_report_the_status() {
    common::block_on(async {
        let (base, server) = serve(|_, _| {
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        });
        let url = switchy_http_wire::Url::parse(&base.replace("http://", "ws://")).unwrap();
        let error = client()
            .websocket(&url, &[], &switchy_http_wire::Headers::new(), 1024, 1024)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            switchy_http::native::WsConnectError::Rejected(401)
        ));
        server.join().unwrap();
    });
}
