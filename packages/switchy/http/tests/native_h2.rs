//! The async client's HTTP/2: ALPN over TLS, prior knowledge over cleartext,
//! multiplexing on one connection, flow control on large bodies, request bodies, and
//! fallback to HTTP/1.1. The servers are blocking threads running the sans-IO
//! `switchy_http_wire::h2::Connection`.
// Loopback sockets: switchy's or Tokio's (the simulator's TCP cannot reach them).
#![cfg(all(
    feature = "native",
    feature = "http2",
    any(feature = "net-switchy", feature = "net-tokio"),
    not(feature = "simulator")
))]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use switchy_http::native::{Client, Error};
use switchy_http_wire::{
    Headers,
    h2::{Config, Connection, Event, RequestHead, request_head, response_fields},
};

const CA: &[u8] = include_bytes!("fixtures/ca.pem");
const CERT: &[u8] = include_bytes!("fixtures/localhost.pem");
const KEY: &[u8] = include_bytes!("fixtures/localhost.key");

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn server_config(alpn: &[&[u8]]) -> Arc<rustls::ServerConfig> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _};
    let certs = CertificateDer::pem_slice_iter(CERT)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_slice(KEY).unwrap();
    let mut config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Arc::new(config)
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

type Respond = dyn Fn(&RequestHead, &[u8]) -> (u16, Vec<u8>) + Send + Sync;

/// Serve one HTTP/2 connection until the peer goes away.
fn serve_h2(mut stream: impl Read + Write, respond: &Respond) {
    let mut connection = Connection::server(Config::SERVER);
    let mut requests: BTreeMap<u32, (RequestHead, Vec<u8>)> = BTreeMap::new();
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let output = connection.take_output();
        if !output.is_empty() {
            if stream.write_all(&output).is_err() {
                return;
            }
            let _ = stream.flush();
        }
        let read = match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        if connection.receive(&buffer[..read]).is_err() {
            let _ = stream.write_all(&connection.take_output());
            return;
        }
        while let Some(event) = connection.next_event() {
            let (id, end) = match event {
                Event::Headers {
                    stream,
                    fields,
                    end_stream,
                } => {
                    requests.insert(stream, (request_head(&fields).unwrap(), Vec::new()));
                    (stream, end_stream)
                }
                Event::Data {
                    stream,
                    data,
                    end_stream,
                } => {
                    connection.release_capacity(stream, data.len());
                    if let Some((_, body)) = requests.get_mut(&stream) {
                        body.extend_from_slice(&data);
                    }
                    (stream, end_stream)
                }
                _ => continue,
            };
            if end && let Some((head, body)) = requests.remove(&id) {
                let (status, reply) = respond(&head, &body);
                let mut headers = Headers::new();
                headers
                    .append("content-length", reply.len().to_string())
                    .unwrap();
                headers.append("x-path", &head.path).unwrap();
                connection
                    .send_response(id, &response_fields(status, &headers), reply.is_empty())
                    .unwrap();
                if !reply.is_empty() {
                    connection.send_data(id, &reply, true).unwrap();
                }
            }
        }
    }
}

/// A TLS server offering `alpn`, counting accepted connections. HTTP/2 connections
/// are served with `respond`; HTTP/1.1 ones get a fixed answer.
fn tls_server(alpn: &'static [&'static [u8]], respond: Arc<Respond>) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    let config = server_config(alpn);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            counter.fetch_add(1, Ordering::SeqCst);
            let config = Arc::clone(&config);
            let respond = Arc::clone(&respond);
            thread::spawn(move || {
                let mut tls = rustls::StreamOwned::new(
                    rustls::ServerConnection::new(config).unwrap(),
                    stream,
                );
                while tls.conn.is_handshaking() {
                    if tls.conn.complete_io(&mut tls.sock).is_err() {
                        return;
                    }
                }
                if tls.conn.alpn_protocol() == Some(b"h2") {
                    serve_h2(tls, &*respond);
                } else {
                    let mut buffer = [0; 4096];
                    let _ = tls.read(&mut buffer);
                    let _ = tls.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nh1",
                    );
                    tls.conn.send_close_notify();
                    let _ = tls.flush();
                }
            });
        }
    });
    (port, accepted)
}

/// A cleartext HTTP/2 server (prior knowledge).
fn h2c_server(respond: Arc<Respond>) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            counter.fetch_add(1, Ordering::SeqCst);
            let respond = Arc::clone(&respond);
            thread::spawn(move || serve_h2(stream, &*respond));
        }
    });
    (port, accepted)
}

fn echo_path() -> Arc<Respond> {
    Arc::new(|head, body| {
        if head.method == "POST" {
            (201, body.to_vec())
        } else {
            (200, head.path.as_bytes().to_vec())
        }
    })
}

#[test]
fn alpn_negotiates_h2_and_multiplexes() {
    common::block_on(async {
        let (port, accepted) = tls_server(&[b"h2", b"http/1.1"], echo_path());
        let client = Client::builder()
            .no_proxy()
            .tls_config(client_config())
            .build()
            .unwrap();
        let requests = (0..20).map(|i| {
            let client = client.clone();
            async move {
                let response = client
                    .get(&format!("https://localhost:{port}/item/{i}"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.http_version(), "HTTP/2");
                assert_eq!(response.status(), 200);
                let path = format!("/item/{i}");
                assert_eq!(response.headers().get("x-path"), Some(path.as_str()));
                response.bytes_limited(1024).await.unwrap()
            }
        });
        let bodies = futures_util::future::join_all(requests).await;
        for (i, body) in bodies.iter().enumerate() {
            assert_eq!(body, format!("/item/{i}").as_bytes());
        }
        // Every request shared one connection.
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        assert_eq!(
            client.open_connections(&format!("https://localhost:{port}")),
            1
        );
    });
}

#[test]
fn alpn_falls_back_to_http11() {
    common::block_on(async {
        let (port, _) = tls_server(&[b"http/1.1"], echo_path());
        let client = Client::builder()
            .no_proxy()
            .tls_config(client_config())
            .build()
            .unwrap();
        let response = client
            .get(&format!("https://localhost:{port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.http_version(), "HTTP/1.1");
        assert_eq!(response.bytes_limited(16).await.unwrap(), b"h1");
    });
}

#[test]
fn http2_can_be_disabled() {
    common::block_on(async {
        let (port, _) = tls_server(&[b"h2", b"http/1.1"], echo_path());
        let client = Client::builder()
            .no_proxy()
            .tls_config(client_config())
            .http2(false)
            .build()
            .unwrap();
        let response = client
            .get(&format!("https://localhost:{port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.http_version(), "HTTP/1.1");
    });
}

#[test]
fn prior_knowledge_large_bodies_and_uploads() {
    common::block_on(async {
        let big: Arc<Respond> = Arc::new(|head, body| match head.path.as_str() {
            "/big" => (200, (0..3_000_000u32).map(|i| (i % 251) as u8).collect()),
            "/upload" => (200, body.len().to_string().into_bytes()),
            "/empty" => (204, Vec::new()),
            _ => (404, Vec::new()),
        });
        let (port, accepted) = h2c_server(big);
        let client = Client::builder()
            .no_proxy()
            .http2_prior_knowledge(true)
            .build()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        // 3 MB is larger than the stream window, so the client must keep granting it.
        let body = client
            .get(&format!("{base}/big"))
            .send()
            .await
            .unwrap()
            .bytes_limited(4_000_000)
            .await
            .unwrap();
        assert_eq!(body.len(), 3_000_000);
        assert!(body.iter().enumerate().all(|(i, &b)| b == (i % 251) as u8));
        // A request body larger than the server's initial window.
        let upload = client
            .post(&format!("{base}/upload"))
            .body(vec![9; 200_000])
            .send()
            .await
            .unwrap()
            .bytes_limited(64)
            .await
            .unwrap();
        assert_eq!(upload, b"200000");
        let empty = client.get(&format!("{base}/empty")).send().await.unwrap();
        assert_eq!(empty.status(), 204);
        assert_eq!(empty.content_length(), Some(0));
        let missing = client.get(&format!("{base}/nope")).send().await.unwrap();
        assert_eq!(missing.status(), 404);
        // A response dropped unread cancels its stream; the connection carries on.
        let dropped = client.get(&format!("{base}/big")).send().await.unwrap();
        drop(dropped);
        let again = client.get(&format!("{base}/upload")).send().await.unwrap();
        assert_eq!(again.status(), 200);
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn a_kept_connection_is_used_only_where_its_address_is_allowed() {
    common::block_on(async {
        let (port, accepted) = h2c_server(echo_path());
        let builder = Client::builder().no_proxy().http2_prior_knowledge(true);
        let client = builder.build().unwrap();
        let url = format!("http://127.0.0.1:{port}/a");
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.remote_addr().unwrap().port(), port);
        let refused = client.get(&url).connect_to(|_| false).send().await;
        assert!(matches!(refused, Err(Error::Address(_))), "{refused:?}");
        let allowed = client.get(&url).connect_to(|_| true).send().await.unwrap();
        assert_eq!(allowed.remote_addr(), response.remote_addr());
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    });
}
