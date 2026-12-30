//! The async client's HTTP/3 over loopback, with another implementation (`h3` on `quinn`) as
//! the server. A blocking HTTP/1.1 server says where that is.
// Loopback sockets: switchy's or Tokio's (the simulator's cannot reach them).
#![cfg(all(
    feature = "http3",
    any(feature = "net-switchy", feature = "net-tokio"),
    not(feature = "simulator")
))]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    io::{Read as _, Write as _},
    net::{Ipv4Addr, TcpListener},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use bytes::{Buf as _, Bytes};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _};
use switchy_http::native::{Client, Error};

const CA: &[u8] = include_bytes!("fixtures/ca.pem");
const CERT: &[u8] = include_bytes!("fixtures/localhost.pem");
const KEY: &[u8] = include_bytes!("fixtures/localhost.key");

fn server_config(protocol: &[u8]) -> rustls::ServerConfig {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certificates = CertificateDer::pem_slice_iter(CERT)
        .collect::<Result<_, _>>()
        .unwrap();
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certificates, PrivateKeyDer::from_pem_slice(KEY).unwrap())
        .unwrap();
    config.alpn_protocols = vec![protocol.to_vec()];
    config
}

fn client() -> Client {
    let mut roots = rustls::RootCertStore::empty();
    for certificate in CertificateDer::pem_slice_iter(CA) {
        roots.add(certificate.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let builder = Client::builder().no_proxy().tls_config(Arc::new(config));
    builder.timeout(Duration::from_secs(20)).build().unwrap()
}

/// Serve HTTP/3 with `h3`: GETs get their path, POSTs their body, with trailers. Returns the
/// port and the count of requests.
fn serve_h3() -> (u16, Arc<AtomicUsize>) {
    let (tell, told) = std::sync::mpsc::channel();
    let count = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&count);
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let tls = quinn::crypto::rustls::QuicServerConfig::try_from(server_config(b"h3"));
            let config = quinn::ServerConfig::with_crypto(Arc::new(tls.unwrap()));
            let endpoint = quinn::Endpoint::server(config, (Ipv4Addr::LOCALHOST, 0).into());
            let endpoint = endpoint.unwrap();
            tell.send(endpoint.local_addr().unwrap().port()).unwrap();
            while let Some(incoming) = endpoint.accept().await {
                let counted = Arc::clone(&counted);
                tokio::spawn(async move {
                    let connection = h3_quinn::Connection::new(incoming.await.unwrap());
                    let mut connection = h3::server::Connection::<_, Bytes>::new(connection)
                        .await
                        .unwrap();
                    while let Ok(Some(request)) = connection.accept().await {
                        counted.fetch_add(1, Ordering::SeqCst);
                        tokio::spawn(async move {
                            let (request, mut stream) = request.resolve_request().await.unwrap();
                            let mut body = request.uri().path().as_bytes().to_vec();
                            if request.method() == "POST" {
                                body.clear();
                                while let Some(mut part) = stream.recv_data().await.unwrap() {
                                    body.extend_from_slice(&part.copy_to_bytes(part.remaining()));
                                }
                            }
                            let response = http::Response::builder()
                                .header("x-agent", &request.headers()["user-agent"])
                                .header("content-length", body.len())
                                .body(())
                                .unwrap();
                            stream.send_response(response).await.unwrap();
                            if request.method() != "HEAD" {
                                stream.send_data(body.into()).await.unwrap();
                                let mut trailers = http::HeaderMap::new();
                                trailers.insert("x-end", "1".parse().unwrap());
                                stream.send_trailers(trailers).await.unwrap();
                            }
                            stream.finish().await.unwrap();
                        });
                    }
                });
            }
        });
    });
    (told.recv().unwrap(), count)
}

/// Serve HTTP/1.1 over TLS, saying that HTTP/3 is at `h3_port`. Each connection takes one
/// request.
fn serve_h1(h3_port: u16) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let config = Arc::new(server_config(b"http/1.1"));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let connection = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
            let mut stream = rustls::StreamOwned::new(connection, stream.unwrap());
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && stream.read_exact(&mut byte).is_ok() {
                request.push(byte[0]);
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nconnection: close\r\nalt-svc: h3=\":{h3_port}\"; ma=60\r\n\
                 content-length: 3\r\n\r\ntcp"
            );
            stream.conn.send_close_notify();
            let _ = stream.flush();
        }
    });
    url
}

#[test]
fn another_implementation_understands_us() {
    let (port, count) = serve_h3();
    let url = serve_h1(port);
    common::block_on(async {
        let client = client();
        let first = client.get(&url).send().await.unwrap();
        assert_eq!(first.http_version(), "HTTP/1.1");
        assert_eq!(first.bytes_limited(10).await.unwrap(), b"tcp");
        for number in 0..50 {
            let request = client.get(&format!("{url}/{number}"));
            let request = request.header("user-agent", "someone with a long name");
            let response = request.send().await.unwrap();
            assert_eq!(response.http_version(), "HTTP/3");
            let agent = response.headers().get("x-agent");
            assert_eq!(agent, Some("someone with a long name"));
            let body = response.bytes_limited(10).await.unwrap();
            assert_eq!(body, format!("/{number}").as_bytes());
        }
        let big: Vec<u8> = (0..5_000_000_u32).map(|x| x.to_le_bytes()[0]).collect();
        let request = client
            .post(&url)
            .header("user-agent", "x")
            .body(big.clone());
        let response = request.send().await.unwrap();
        assert_eq!(response.content_length(), Some(5_000_000));
        assert!(response.bytes_limited(1 << 23).await.unwrap() == big);
        let request = client.request("HEAD", &format!("{url}/head"));
        let response = request.header("user-agent", "x").send().await.unwrap();
        assert_eq!(response.headers().get("content-length"), Some("5"));
        assert_eq!(response.bytes_limited(0).await.unwrap(), b"");
        assert_eq!(count.load(Ordering::SeqCst), 52);
        assert_eq!(client.open_connections(&url), 1);
        let too_large = client.get(&url).header("x-large", &"x".repeat(1 << 20));
        assert!(!matches!(too_large.send().await, Err(Error::Timeout)));
    });
}
