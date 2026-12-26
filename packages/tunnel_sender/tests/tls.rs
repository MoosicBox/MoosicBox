//! Whose certificates the tunnel trusts: those the operating system trusts,
//! and those in `TUNNEL_CA_FILE`.
//!
//! This is one test in a file of its own, because it changes the environment
//! of its process.

use std::{
    io::{Read as _, Write as _},
    net::TcpListener,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use moosicbox_tunnel_sender::{
    TunnelMessage,
    sender::{TunnelSender, TunnelTarget, TunnelTiming},
};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivateKeyDer};
use tokio_tungstenite::tungstenite;

/// A tunnel server with a certificate of a private CA, and that CA's own
/// certificate. It gives out a token on the first connection it can use, and
/// says hello on the next.
fn tunnel_server() -> (u16, String) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(vec![]).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_certificate = ca.self_signed(&ca_key).unwrap();
    let issuer = Issuer::from_params(&ca, &ca_key);

    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .signed_by(&key, &issuer)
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
        let mut has_token = false;
        for socket in listener.incoming() {
            let connection = ServerConnection::new(config.clone()).unwrap();
            let mut stream = StreamOwned::new(connection, socket.unwrap());
            // Fails when the client doesn't trust the certificate
            if stream.conn.complete_io(&mut stream.sock).is_err() {
                continue;
            }
            if has_token {
                let mut socket = tungstenite::accept(stream).unwrap();
                socket.send("hello".into()).unwrap();
                // Until the client leaves
                while socket.read().is_ok() {}
                has_token = false;
            } else {
                let mut request = vec![];
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: application/json\r\n\
                          content-length: 13\r\n\r\n{\"token\":\"t\"}",
                    )
                    .unwrap();
                stream.conn.send_close_notify();
                let _ = stream.flush();
                has_token = true;
            }
        }
    });
    (port, ca_certificate.pem())
}

/// Whether a tunnel to the tunnel server on `port` gets its hello.
async fn connects(port: u16) -> bool {
    let database = switchy::database_connection::init_sqlite_sqlx(None)
        .await
        .unwrap();
    let (sender, handle) = TunnelSender::with_target(
        Some(TunnelTarget {
            host: format!("https://localhost:{port}"),
            url: format!("wss://localhost:{port}/ws"),
            client_id: "client".to_string(),
            access_token: "access".to_string(),
        }),
        Arc::new(database).into(),
    );
    let sender = sender.with_timing(TunnelTiming {
        retry_delay: Duration::from_millis(50),
        ..TunnelTiming::default()
    });
    let mut messages = sender.start();
    let message = tokio::time::timeout(Duration::from_secs(3), messages.recv()).await;
    handle.close();
    matches!(message, Ok(Some(TunnelMessage::Text(text))) if text == "hello")
}

fn set_env(name: &str, value: Option<&PathBuf>) {
    // SAFETY: This process has one test, on a runtime with one thread, and the
    // thread of the tunnel server doesn't use the environment.
    unsafe {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

#[test_log::test(tokio::test)]
async fn the_system_and_an_extra_ca_file_are_trusted() {
    let (port, ca) = tunnel_server();
    let file = std::env::temp_dir().join(format!("moosicbox_tunnel_ca_{}.pem", std::process::id()));
    std::fs::write(&file, ca).unwrap();
    set_env("TUNNEL_CA_FILE", None);

    assert!(!connects(port).await, "an unknown CA is trusted");

    set_env("TUNNEL_CA_FILE", Some(&file));
    assert!(connects(port).await, "the extra CA isn't trusted");
    set_env("TUNNEL_CA_FILE", None);

    // Elsewhere the system has no file that could be swapped for a test
    if cfg!(target_os = "linux") {
        set_env("SSL_CERT_FILE", Some(&file));
        assert!(connects(port).await, "the system's CA isn't trusted");
        set_env("SSL_CERT_FILE", None);
    }

    std::fs::remove_file(file).unwrap();
}
