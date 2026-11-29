//! The blocking client against scripted servers on loopback sockets.
#![cfg(feature = "blocking")]
#![allow(clippy::unwrap_used)]

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::Arc,
    thread,
    time::Duration,
};

use switchy_http::blocking::{Client, Error};
use switchy_http_wire::{Limits, Parsed, Request, parse_request, redirect::Refusal};

/// Read one request head and its Content-Length body from `stream`.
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
                assert!(read > 0, "client closed mid-body");
                body.extend_from_slice(&chunk[..read]);
            }
            return Some((head, body));
        }
        let mut chunk = [0; 1024];
        let read = stream.read(&mut chunk).unwrap();
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// A server that answers each accepted connection's requests with `respond`, which sees
/// the request and returns raw response bytes. Returns the base URL and the thread, which
/// ends after `connections` connections.
fn serve(
    connections: usize,
    respond: impl Fn(&Request, &[u8]) -> Vec<u8> + Send + 'static,
) -> (String, thread::JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..connections {
            let (mut stream, _) = listener.accept().unwrap();
            while let Some((head, body)) = read_request(&mut stream) {
                let response = respond(&head, &body);
                stream.write_all(&response).unwrap();
                let close = response
                    .windows(17)
                    .any(|w| w.eq_ignore_ascii_case(b"connection: close"));
                seen.push(head);
                if close {
                    break;
                }
            }
        }
        seen
    });
    (base, handle)
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

#[test]
fn gets_a_length_delimited_body() {
    let (base, server) = serve(1, |_, _| {
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Test: yes\r\nConnection: close\r\n\r\nhello"
            .to_vec()
    });
    let mut response = client().get(&format!("{base}/path?q=1")).send().unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers().get("x-test"), Some("yes"));
    assert_eq!(response.content_length(), Some(5));
    let mut body = String::new();
    response.read_to_string(&mut body).unwrap();
    assert_eq!(body, "hello");
    let seen = server.join().unwrap();
    assert_eq!(seen[0].target, "/path?q=1");
    assert_eq!(
        seen[0].headers.get("host"),
        Some(base.trim_start_matches("http://"))
    );
    assert_eq!(seen[0].headers.get("accept"), Some("*/*"));
}

#[test]
fn reads_chunked_and_close_delimited_bodies() {
    let (base, server) = serve(2, |head, _| {
        if head.target == "/chunked" {
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n".to_vec()
        } else {
            b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nuntil close".to_vec()
        }
    });
    let client = client();
    let body = client
        .get(&format!("{base}/chunked"))
        .send()
        .unwrap()
        .bytes_limited(1024)
        .unwrap();
    assert_eq!(body, b"hello world");
    let body = client
        .get(&format!("{base}/close"))
        .send()
        .unwrap()
        .bytes_limited(1024)
        .unwrap();
    assert_eq!(body, b"until close");
    server.join().unwrap();
}

#[test]
fn reuses_keep_alive_connections() {
    // One accepted connection serves both requests.
    let (base, server) = serve(1, |head, _| {
        let close = if head.target == "/second" {
            "Connection: close\r\n"
        } else {
            ""
        };
        format!("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n{close}\r\nok").into_bytes()
    });
    let client = client();
    for path in ["/first", "/second"] {
        let body = client
            .get(&format!("{base}{path}"))
            .send()
            .unwrap()
            .bytes_limited(16)
            .unwrap();
        assert_eq!(body, b"ok");
    }
    assert_eq!(server.join().unwrap().len(), 2);
}

#[test]
fn sends_bodies_with_content_length() {
    let (base, server) = serve(1, |head, body| {
        assert_eq!(head.method, "POST");
        assert_eq!(head.headers.get("content-type"), Some("application/json"));
        assert_eq!(body, br#"{"a":1}"#);
        b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_vec()
    });
    let response = client()
        .post(&format!("{base}/submit"))
        .header("Content-Type", "application/json")
        .body(br#"{"a":1}"#.to_vec())
        .send()
        .unwrap();
    assert_eq!(response.status(), 204);
    assert_eq!(response.bytes_limited(0).unwrap(), b"");
    server.join().unwrap();
}

#[test]
fn follows_redirects_up_to_the_limit() {
    let (base, server) = serve(1, |head, body| {
        let hop: usize = head.target.trim_start_matches("/hop/").parse().unwrap();
        if hop == 0 {
            // 303 turned the POST into a GET without a body.
            assert_eq!(head.method, "GET");
            assert!(body.is_empty());
            assert!(!head.headers.contains("content-length"));
            return b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone".to_vec();
        }
        let status = if hop == 1 { 303 } else { 307 };
        format!(
            "HTTP/1.1 {status} R\r\nLocation: /hop/{}\r\nContent-Length: 3\r\n\r\nabc",
            hop - 1
        )
        .into_bytes()
    });
    let client = Client::builder()
        .no_proxy()
        .redirect_limit(5)
        .build()
        .unwrap();
    let response = client
        .post(&format!("{base}/hop/5"))
        .body(b"payload".to_vec())
        .send()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.bytes_limited(16).unwrap(), b"done");
    // 307 kept the POST and its body until the 303.
    let error = client.get(&format!("{base}/hop/6")).send().unwrap_err();
    assert!(matches!(error, Error::Redirect(Refusal::TooManyRedirects)));
    drop(client);
    let seen = server.join().unwrap();
    assert!(seen[..5].iter().all(|request| request.method == "POST"));
}

#[test]
fn redirects_are_returned_when_disabled() {
    let (base, server) = serve(1, |_, _| {
        b"HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec()
    });
    let client = Client::builder()
        .no_proxy()
        .redirect_limit(0)
        .build()
        .unwrap();
    let response = client.get(&base).send().unwrap();
    assert_eq!(response.status(), 302);
    assert_eq!(response.headers().get("location"), Some("/elsewhere"));
    server.join().unwrap();
}

#[test]
fn cross_origin_redirects_drop_credentials() {
    let (target, target_server) = serve(1, |head, _| {
        assert!(!head.headers.contains("authorization"));
        assert_eq!(head.headers.get("x-keep"), Some("1"));
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
    });
    let location = format!("{target}/landing");
    let (base, server) = serve(1, move |head, _| {
        assert_eq!(head.headers.get("authorization"), Some("Bearer secret"));
        format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .into_bytes()
    });
    let response = client()
        .get(&base)
        .header("Authorization", "Bearer secret")
        .header("X-Keep", "1")
        .send()
        .unwrap();
    assert_eq!(response.status(), 200);
    server.join().unwrap();
    target_server.join().unwrap();
}

#[test]
fn https_only_refuses_plain_http() {
    let client = Client::builder()
        .no_proxy()
        .https_only(true)
        .build()
        .unwrap();
    assert!(matches!(
        client.get("http://127.0.0.1:9/").send(),
        Err(Error::Refused("https_only"))
    ));
}

#[test]
fn error_statuses_and_bad_responses() {
    let (base, server) = serve(2, |head, _| {
        if head.target == "/missing" {
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        } else {
            b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\nConnection: close\r\n\r\nab"
                .to_vec()
        }
    });
    let client = client();
    let response = client.get(&format!("{base}/missing")).send().unwrap();
    assert!(matches!(
        response.error_for_status(),
        Err(Error::Status(404))
    ));
    assert!(matches!(
        client.get(&format!("{base}/conflict")).send(),
        Err(Error::Protocol(
            switchy_http_wire::Error::InvalidContentLength
        ))
    ));
    server.join().unwrap();
}

#[test]
fn body_limits_hold_without_reading_past_them() {
    let (base, server) = serve(1, |_, _| {
        let mut response =
            b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n".to_vec();
        response.extend_from_slice(&[b'x'; 4096]);
        response
    });
    let error = client()
        .get(&base)
        .send()
        .unwrap()
        .bytes_limited(100)
        .unwrap_err();
    assert!(matches!(
        error,
        Error::Protocol(switchy_http_wire::Error::BodyTooLarge)
    ));
    server.join().unwrap();
}

#[test]
fn truncated_bodies_are_errors() {
    let (base, server) = serve(1, |_, _| {
        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nshort".to_vec()
    });
    let error = client()
        .get(&base)
        .send()
        .unwrap()
        .bytes_limited(100)
        .unwrap_err();
    assert!(matches!(
        error,
        Error::Protocol(switchy_http_wire::Error::IncompleteBody)
    ));
    server.join().unwrap();
}

#[test]
fn the_deadline_bounds_a_silent_server() {
    // The server accepts and reads but never answers; only the client's deadline ends this.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        // Hold the connection open until the client gives up and closes it.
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
        .unwrap_err();
    assert!(error.is_timeout(), "{error:?}");
    drop(client);
    server.join().unwrap();
}

#[test]
fn connection_refused_is_a_connect_error() {
    // Bind then drop to find a port nothing listens on.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let error = client()
        .get(&format!("http://127.0.0.1:{port}/"))
        .send()
        .unwrap_err();
    assert!(error.is_connect(), "{error:?}");
}

#[test]
fn forwards_plain_http_through_a_proxy() {
    let (proxy, server) = serve(1, |head, _| {
        // Absolute form to the proxy, with its credentials.
        assert_eq!(head.target, "http://origin.example/data?x=1");
        assert_eq!(head.headers.get("host"), Some("origin.example"));
        assert_eq!(
            head.headers.get("proxy-authorization"),
            Some("Basic dXNlcjpwYXNz")
        );
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nvia".to_vec()
    });
    let proxy = proxy.replace("http://", "http://user:pass@");
    let client = Client::builder().proxy(&proxy).unwrap().build().unwrap();
    let response = client.get("http://origin.example/data?x=1").send().unwrap();
    assert_eq!(response.bytes_limited(16).unwrap(), b"vi");
    server.join().unwrap();
}

// ---- TLS ----

const CA: &[u8] = include_bytes!("fixtures/ca.pem");
const CERT: &[u8] = include_bytes!("fixtures/localhost.pem");
const KEY: &[u8] = include_bytes!("fixtures/localhost.key");

fn tls_server_config() -> Arc<rustls::ServerConfig> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _};
    let certs = CertificateDer::pem_slice_iter(CERT)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_slice(KEY).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

fn trusting_test_root() -> Arc<rustls::ClientConfig> {
    use rustls::pki_types::{CertificateDer, pem::PemObject as _};
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(CA) {
        roots.add(cert.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

fn tls_serve_on(listener: TcpListener, body: &'static [u8]) -> thread::JoinHandle<Option<Request>> {
    let config = tls_server_config();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let connection = rustls::ServerConnection::new(config).unwrap();
        let mut tls = rustls::StreamOwned::new(connection, stream);
        // A client that rejects the certificate ends the handshake: no request follows.
        while tls.conn.is_handshaking() {
            if tls.conn.complete_io(&mut tls.sock).is_err() {
                return None;
            }
        }
        let (head, _) = read_request(&mut tls)?;
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        tls.write_all(&response).unwrap();
        tls.conn.send_close_notify();
        let _ = tls.flush();
        Some(head)
    })
}

fn tls_serve(body: &'static [u8]) -> (u16, thread::JoinHandle<Option<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (port, tls_serve_on(listener, body))
}

#[test]
fn https_with_a_trusted_root() {
    let (port, server) = tls_serve(b"secure");
    let client = Client::builder()
        .no_proxy()
        .https_only(true)
        .tls_config(trusting_test_root())
        .build()
        .unwrap();
    let body = client
        .get(&format!("https://localhost:{port}/x"))
        .send()
        .unwrap()
        .bytes_limited(64)
        .unwrap();
    assert_eq!(body, b"secure");
    let head = server.join().unwrap().unwrap();
    assert_eq!(
        head.headers.get("host"),
        Some(format!("localhost:{port}").as_str())
    );
}

#[test]
fn https_rejects_an_untrusted_certificate() {
    let (port, server) = tls_serve(b"never");
    // The platform trust store does not contain the test root.
    let client = Client::builder().no_proxy().build().unwrap();
    let error = client
        .get(&format!("https://localhost:{port}/"))
        .send()
        .unwrap_err();
    assert!(matches!(error, Error::Tls(_)), "{error:?}");
    drop(client);
    assert!(server.join().unwrap().is_none());
}

#[test]
fn https_rejects_a_name_the_certificate_does_not_hold() {
    // The certificate names localhost and 127.0.0.1, not ::1. Without IPv6 loopback there
    // is nothing to test.
    let Ok(listener) = TcpListener::bind("[::1]:0") else {
        return;
    };
    let port = listener.local_addr().unwrap().port();
    let server = tls_serve_on(listener, b"never");
    let client = Client::builder()
        .no_proxy()
        .tls_config(trusting_test_root())
        .build()
        .unwrap();
    let error = client
        .get(&format!("https://[::1]:{port}/"))
        .send()
        .unwrap_err();
    assert!(matches!(error, Error::Tls(_)), "{error:?}");
    drop(client);
    assert!(server.join().unwrap().is_none());
}
