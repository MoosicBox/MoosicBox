//! Whose certificates the app trusts: those the operating system trusts, and those of
//! the extra certificate authorities.
//!
//! This is one test in a file of its own, because it changes the environment of its
//! process.

use std::{net::TcpListener, path::Path, sync::Arc, time::Duration};

use moosicbox_app_ws::{WsClient, WsMessage, open};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivateKeyDer};
use switchy_async::sync::mpsc;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest as _};

/// A server with a certificate of a private CA, which says hello. Returns its port and
/// the CA's own certificate.
fn server() -> (u16, rcgen::Certificate) {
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
        for socket in listener.incoming() {
            let connection = ServerConnection::new(config.clone()).unwrap();
            let mut stream = StreamOwned::new(connection, socket.unwrap());
            // Fails when the client doesn't trust the certificate
            if stream.conn.complete_io(&mut stream.sock).is_err() {
                continue;
            }
            let mut socket = tungstenite::accept(stream).unwrap();
            socket.send("hello".into()).unwrap();
            // Until the client leaves
            while socket.read().is_ok() {}
        }
    });
    (port, ca_certificate)
}

/// Whether a client that trusts `extra` as well gets the hello of the server on `port`.
async fn connects(port: u16, extra: &[Vec<u8>]) -> bool {
    let (client, _handle) = WsClient::new(format!("wss://localhost:{port}/ws"));
    let client = client.with_root_certificates(extra.to_vec());
    let (tx, mut rx) = mpsc::unbounded();
    tokio::select! {
        result = client.start(None, None, "master".to_string(), || {}, tx) => {
            panic!("the client stopped: {result:?}")
        }
        message = rx.recv_async() => {
            matches!(message, Ok(WsMessage::TextMessage(text)) if text == "hello")
        }
        () = tokio::time::sleep(Duration::from_secs(3)) => false,
    }
}

fn set_system_store(file: Option<&Path>) {
    // SAFETY: This process has one test, on a runtime with one thread, and the thread of
    // the server doesn't use the environment.
    unsafe {
        match file {
            Some(file) => std::env::set_var("SSL_CERT_FILE", file),
            None => std::env::remove_var("SSL_CERT_FILE"),
        }
    }
}

#[test_log::test(tokio::test)]
async fn the_system_and_extra_certificate_authorities_are_trusted() {
    let (port, ca) = server();
    let extra = [ca.der().to_vec()];

    assert!(!connects(port, &[]).await, "an unknown CA is trusted");
    assert!(connects(port, &extra).await, "the extra CA isn't");

    let request = || format!("wss://localhost:{port}/ws").into_client_request();
    assert!(open(request().unwrap(), &[]).await.is_err());
    assert!(open(request().unwrap(), &extra).await.is_ok());

    // Elsewhere the system has no file that could be swapped for a test
    if cfg!(target_os = "linux") {
        let file =
            std::env::temp_dir().join(format!("moosicbox_app_ca_{}.pem", std::process::id()));
        std::fs::write(&file, ca.pem()).unwrap();
        set_system_store(Some(&file));
        assert!(connects(port, &[]).await, "the system's CA isn't trusted");
        set_system_store(None);
        std::fs::remove_file(file).unwrap();
    }
}
