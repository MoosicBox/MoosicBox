//! The server on real sockets. The async side dials out to a blocking peer and serves on
//! that connection (HTTP roles do not follow TCP roles), so no async listener is needed.
// Loopback sockets: switchy's or Tokio's (the simulator's TCP cannot reach them).
#![cfg(all(
    feature = "server",
    any(feature = "net-switchy", feature = "net-tokio"),
    not(feature = "simulator")
))]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

use switchy_http::server::{Reply, Request, Response, ServerConfig, serve_connection};
use switchy_http_wire::{
    Limits, Parsed, parse_response,
    ws::{Decoder, Message, Role, encode},
};

/// Run `client` on a blocking socket while the async side serves `handler` on it.
async fn exchange<H, F>(
    config: ServerConfig,
    handler: H,
    client: impl FnOnce(std::net::TcpStream) -> Vec<u8> + Send + 'static,
) -> Vec<u8>
where
    H: Fn(Request) -> F + Sync,
    F: Future<Output = Reply> + Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let peer = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        client(stream)
    });
    let stream = switchy_http::net::connect("127.0.0.1", address.port())
        .await
        .unwrap();
    let _ = serve_connection(Box::new(stream), address, config, &handler).await;
    peer.join().unwrap()
}

fn read_all(mut stream: std::net::TcpStream) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out);
    out
}

async fn echo(request: Request) -> Reply {
    Response::body(
        200,
        "text/plain",
        format!(
            "{} {} {}",
            request.method(),
            request.path(),
            request.body.len()
        ),
    )
    .into()
}

#[test]
fn keep_alive_requests_and_bodies() {
    common::block_on(async {
        let out = exchange(ServerConfig::default(), echo, |mut stream| {
            stream
                .write_all(b"GET /a?x=1 HTTP/1.1\r\nHost: h\r\n\r\nPOST /b HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\nPOST /c HTTP/1.1\r\nHost: h\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi")
                .unwrap();
            read_all(stream)
        })
        .await;
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.matches("HTTP/1.1 200 OK").count(), 3, "{text}");
        assert!(text.contains("GET /a 0"));
        assert!(text.contains("POST /b 3"));
        assert!(text.contains("Connection: close\r\n"));
        assert!(text.ends_with("POST /c 2"));
    });
}

#[test]
fn smuggling_framings_are_refused_and_closed() {
    common::block_on(async {
        for (request, status) in [
            (
                &b"POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\nGET /smuggled HTTP/1.1\r\nHost: h\r\n\r\n"[..],
                "400",
            ),
            (b"POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab", "400"),
            (b"GET / HTTP/1.1\r\nHost: h\r\nX: a\r\n b\r\n\r\n", "400"),
            (b"GET / HTTP/1.1\r\nHost : h\r\n\r\n", "400"),
            (b"GET / HTTP/1.1\nHost: h\n\n", "400"),
            (b"GET / HTTP/2.0\r\nHost: h\r\n\r\n", "505"),
            (b"POST / HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: gzip, chunked\r\n\r\n", "501"),
        ] {
            let out = exchange(ServerConfig::default(), echo, move |mut stream| {
                stream.write_all(request).unwrap();
                read_all(stream)
            })
            .await;
            let text = String::from_utf8_lossy(&out).into_owned();
            assert!(text.starts_with(&format!("HTTP/1.1 {status} ")), "{text}");
            // Exactly one response: nothing smuggled behind the refused request is served.
            assert_eq!(text.matches("HTTP/1.1").count(), 1, "{text}");
            assert!(!text.contains("/smuggled"));
        }
    });
}

#[test]
fn oversized_bodies_and_heads_are_refused() {
    common::block_on(async {
        let config = ServerConfig {
            max_body: 4,
            limits: Limits {
                max_head_bytes: 256,
                ..Limits::DEFAULT
            },
            ..ServerConfig::default()
        };
        let out = exchange(config, echo, |mut stream| {
            stream
                .write_all(b"POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 5\r\n\r\nhello")
                .unwrap();
            read_all(stream)
        })
        .await;
        assert!(out.starts_with(b"HTTP/1.1 413 "));
        let out = exchange(config, echo, |mut stream| {
            let mut request = b"GET / HTTP/1.1\r\nHost: h\r\nX: ".to_vec();
            request.extend(std::iter::repeat_n(b'a', 400));
            let _ = stream.write_all(&request);
            read_all(stream)
        })
        .await;
        assert!(
            out.starts_with(b"HTTP/1.1 431 "),
            "{}",
            String::from_utf8_lossy(&out)
        );
    });
}

#[test]
fn websocket_upgrade_selects_a_protocol_and_echoes() {
    common::block_on(async {
        let handler = |request: Request| async move {
            let upgrade = match switchy_http::server::websocket_upgrade(&request) {
                Ok(upgrade) => upgrade,
                Err(response) => return response.into(),
            };
            let protocol = upgrade.select(&["v1"]);
            Reply::Upgrade {
                upgrade,
                protocol,
                max_frame: 64,
                max_message: 64,
                on_upgrade: Box::new(|mut socket| {
                    Box::pin(async move {
                        while let Some(Ok(message)) = socket.next().await {
                            if matches!(message, Message::Close(_)) {
                                break;
                            }
                            socket.send(message).await.unwrap();
                        }
                    })
                }),
            }
        };
        let out = exchange(ServerConfig::default(), handler, |mut stream| {
            stream
                .write_all(b"GET /ws HTTP/1.1\r\nHost: h\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: v0, v1\r\n\r\n")
                .unwrap();
            let mut buffer = Vec::new();
            let head = loop {
                let mut chunk = [0; 1024];
                let read = stream.read(&mut chunk).unwrap();
                buffer.extend_from_slice(&chunk[..read]);
                if let Parsed::Complete(head, used) = parse_response(&buffer, &Limits::DEFAULT).unwrap() {
                    buffer.drain(..used);
                    break head;
                }
            };
            assert_eq!(head.status, 101);
            assert_eq!(head.headers.get("sec-websocket-accept"), Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
            assert_eq!(head.headers.get("sec-websocket-protocol"), Some("v1"));
            let mut frames = Vec::new();
            encode(&Message::Text("echo me".into()), Some([1, 2, 3, 4]), &mut frames);
            // A fragment, whose rest comes when the server has answered what is before it.
            frames.extend_from_slice(b"\x01\x82\0\0\0\0in");
            stream.write_all(&frames).unwrap();
            let mut echo = [0; 9];
            stream.read_exact(&mut echo).unwrap();
            assert_eq!(&echo, b"\x81\x07echo me");
            buffer.extend_from_slice(&echo);
            frames.clear();
            frames.extend_from_slice(b"\x80\x87\0\0\0\0 pieces");
            // An oversized frame ends the session with close code 1009.
            encode(&Message::Binary(vec![0; 100]), Some([1, 2, 3, 4]), &mut frames);
            stream.write_all(&frames).unwrap();
            let mut decoder = Decoder::new(Role::Client, 1024, 1024);
            let mut messages = Vec::new();
            loop {
                let (message, taken) = decoder.decode(&buffer).unwrap();
                buffer.drain(..taken);
                if let Some(message) = message {
                    let close = matches!(message, Message::Close(_));
                    messages.push(message);
                    if close {
                        break;
                    }
                    continue;
                }
                let mut chunk = [0; 1024];
                let read = stream.read(&mut chunk).unwrap();
                assert!(read > 0);
                buffer.extend_from_slice(&chunk[..read]);
            }
            format!("{messages:?}").into_bytes()
        })
        .await;
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Text(\"echo me\")"), "{text}");
        assert!(text.contains("Text(\"in pieces\")"), "{text}");
        assert!(text.contains("code: 1009"), "{text}");
    });
}

#[test]
fn bad_websocket_versions_get_426() {
    common::block_on(async {
        let handler = |request: Request| async move {
            match switchy_http::server::websocket_upgrade(&request) {
                Ok(_) => Response::status(500).into(),
                Err(response) => response.into(),
            }
        };
        let out = exchange(ServerConfig::default(), handler, |mut stream| {
            stream
                .write_all(b"GET /ws HTTP/1.1\r\nHost: h\r\nUpgrade: websocket\r\nConnection: Upgrade, close\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 8\r\n\r\n")
                .unwrap();
            read_all(stream)
        })
        .await;
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 426 "), "{text}");
        assert!(text.contains("Sec-WebSocket-Version: 13"));
    });
}

/// Out of file descriptors twice, then a connection, then nothing more.
struct Starved(std::sync::Mutex<(u32, Option<switchy_async::io::DuplexStream>)>);

impl switchy_http::server::Acceptor for Starved {
    async fn accept(
        &self,
    ) -> std::io::Result<(switchy_http::server::Connection, std::net::SocketAddr)> {
        let connection = {
            let mut state = self.0.lock().unwrap();
            if state.0 > 0 {
                state.0 -= 1;
                return Err(std::io::Error::other("too many open files"));
            }
            state.1.take()
        };
        match connection {
            Some(connection) => Ok((Box::new(connection), ([127, 0, 0, 1], 1).into())),
            None => std::future::pending().await,
        }
    }
}

#[test]
fn a_failed_accept_does_not_end_the_server() {
    use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};

    common::block_on(async {
        let (mut client, connection) = switchy_async::io::duplex(4096);
        let mut out = String::new();
        switchy_http::server::serve(
            Starved(std::sync::Mutex::new((2, Some(connection)))),
            ServerConfig::default(),
            echo,
            async {
                client
                    .write_all(b"GET /a HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
                client.read_to_string(&mut out).await.unwrap();
            },
        )
        .await
        .unwrap();
        assert!(out.ends_with("GET /a 0"), "{out}");
    });
}
