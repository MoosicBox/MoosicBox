//! A certificate authority in `EXTRA_CA_FILE` is trusted for all the app does with its
//! server.
//!
//! This is one test in a file of its own, because it changes the environment of its
//! process.

use std::{
    collections::BTreeSet,
    io::{Read as _, Write as _},
    net::TcpListener,
    sync::{Arc, mpsc},
    time::Duration,
};

use moosicbox_app_state::{AppState, ConnectionConfig};
use rcgen::{CertificateParams, KeyPair};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivateKeyDer};
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

/// A server with a certificate that only it knows, which tells the paths it is asked
/// for. Returns its port and the certificate.
fn server(paths: mpsc::Sender<String>) -> (u16, String) {
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.der().clone()],
            PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
        )
        .unwrap();
    let config = Arc::new(config);

    let listener = TcpListener::bind("localhost:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let connection = ServerConnection::new(config.clone()).unwrap();
            let mut stream = StreamOwned::new(connection, socket.unwrap());
            let mut request = vec![];
            let mut byte = [0];
            // Ends early when the client doesn't trust the certificate
            while !request.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) {
                request.push(byte[0]);
            }
            let request = String::from_utf8(request).unwrap();
            let Some(path) = request.split([' ', '?']).nth(1) else {
                continue;
            };
            let key = request
                .lines()
                .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "));
            let answer = key.map_or_else(
                || {
                    "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        .to_string()
                },
                |key| {
                    let accept = derive_accept_key(key.as_bytes());
                    format!(
                        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                    )
                },
            );
            let _ = stream.write_all(answer.as_bytes());
            stream.conn.send_close_notify();
            let _ = stream.flush();
            if paths.send(path.to_string()).is_err() {
                return;
            }
        }
    });
    (port, certificate.pem())
}

#[test_log::test(tokio::test)]
async fn an_extra_ca_file_is_trusted_for_requests_and_the_websocket() {
    let (paths, asked) = mpsc::channel();
    let (port, certificate) = server(paths);
    let file = std::env::temp_dir().join(format!("moosicbox_extra_ca_{}.pem", std::process::id()));
    // One that is none must not keep the others from being used, or crash the app
    let invalid = "-----BEGIN CERTIFICATE-----\nbm9wZQ==\n-----END CERTIFICATE-----\n";
    std::fs::write(&file, format!("{invalid}{certificate}")).unwrap();
    // SAFETY: This process has one test, on a runtime with one thread, and the thread of
    // the server doesn't use the environment.
    unsafe { std::env::set_var("EXTRA_CA_FILE", &file) };

    let state = AppState::new();
    let url = format!("https://localhost:{port}");
    let config = ConnectionConfig::new(url, "master", "test").unwrap();
    state.activate_connection(config).await.unwrap();

    let mut seen = BTreeSet::new();
    for _ in 0..100 {
        seen.extend(asked.try_iter());
        if seen.contains("/ws") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    std::fs::remove_file(file).unwrap();
    assert!(seen.contains("/ws"), "{seen:?}");
    assert!(seen.contains("/config/profiles"), "{seen:?}");
}
