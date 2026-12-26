//! Real relays on loopback, with real iroh endpoints through them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_p2p::iroh::{IrohConfig, IrohEndpoint, RelayMode};
use switchy_p2p::{
    Connection as _, Endpoint as _, EndpointConfig, Incoming as _, PeerAddr, PeerId, SecretKey,
    SendStream as _, TransportLimits,
};
use switchy_relay::{Access, AccessPolicy, Client, Decision, Relay, RelayConfig, RelayHandle};

const ALPN: &[u8] = b"switchy-relay-test/1";

/// `future`, or a panic naming the caller after 20 seconds.
#[track_caller]
fn within<F: Future>(future: F) -> impl Future<Output = F::Output> {
    let caller = std::panic::Location::caller();
    async move {
        tokio::time::timeout(Duration::from_secs(20), future)
            .await
            .unwrap_or_else(|_| panic!("step at {caller} timed out"))
    }
}

/// An endpoint for `secret` on `bind` only, using only `relay`.
async fn endpoint(secret: SecretKey, bind: SocketAddr, relay: &RelayHandle) -> IrohEndpoint {
    let config = IrohConfig::new(EndpointConfig::new(secret).with_protocols(vec![ALPN.to_vec()]))
        .with_relay(RelayMode::Custom {
            urls: vec![relay.url().unwrap().to_owned()],
        })
        .with_bind_addr(bind);
    IrohEndpoint::bind(&config).await.unwrap()
}

fn v4() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
}

fn v6() -> SocketAddr {
    SocketAddr::from((Ipv6Addr::LOCALHOST, 0))
}

/// The status code `GET url` answers with, over plain HTTP.
async fn http_status(url: &str) -> u16 {
    // Tokio's own traits for its socket: `switchy_async`'s are others in simulation.
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let rest = url.strip_prefix("http://").expect("an http:// URL");
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let mut stream = tokio::net::TcpStream::connect(authority).await.unwrap();
    stream
        .write_all(
            format!("GET /{path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8_lossy(&response);
    response
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status in {response:?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_peers_exchange_data_through_the_relay_only() {
    let relay = Relay::local().await.unwrap();
    let url = relay.url().unwrap().to_owned();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");

    // One endpoint on IPv4 loopback, the other on IPv6: neither can reach
    // the other's socket, so the relay is their only path.
    let server = endpoint(SecretKey::generate(), v4(), &relay).await;
    let client = endpoint(SecretKey::generate(), v6(), &relay).await;
    within(server.online()).await;
    within(client.online()).await;

    let accepting = {
        let server = server.clone();
        tokio::spawn(async move {
            let connection = server.accept().await.unwrap().accept().await.unwrap();
            let (mut send, mut recv) = connection.accept_bi().await.unwrap();
            let mut buffer = Vec::new();
            recv.read_to_end(&mut buffer).await.unwrap();
            send.write_all(&buffer).await.unwrap();
            send.write_all(b" back").await.unwrap();
            send.finish().unwrap();
            connection
        })
    };
    let target = PeerAddr::new(server.id()).with_relay(url.clone());
    let connection = within(client.connect(&target, ALPN, &TransportLimits::default()))
        .await
        .unwrap();
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    send.write_all(b"hello").await.unwrap();
    send.finish().unwrap();
    let mut echoed = Vec::new();
    within(recv.read_to_end(&mut echoed)).await.unwrap();
    assert_eq!(echoed, b"hello back");
    let _accepted = within(accepting).await.unwrap();

    let routes = connection.routes();
    assert!(!routes.is_empty());
    assert!(
        routes.iter().all(|route| route.kind.is_relayed()),
        "only relayed routes: {routes:?}"
    );
    let metrics = relay.metrics();
    assert!(metrics.accepts >= 2, "{metrics:?}");
    assert!(metrics.send_packets_sent > 0, "{metrics:?}");
    assert!(metrics.bytes_sent > 0, "{metrics:?}");

    client.close().await;
    server.close().await;
    relay.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_health_endpoints_answer() {
    let relay = Relay::local().await.unwrap();
    assert_eq!(http_status(&relay.ping_url().unwrap()).await, 200);
    assert_eq!(http_status(&relay.healthz_url().unwrap()).await, 200);
    assert_eq!(http_status(&relay.generate_204_url().unwrap()).await, 204);
    relay.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tls_relay_serves_https_with_its_self_signed_certificate() {
    use iroh::endpoint::presets;
    use switchy_relay::iroh_relay::tls::CaTlsConfig;

    let relay = Relay::local_tls().await.unwrap();
    let url = relay.url().unwrap().to_owned();
    assert!(url.starts_with("https://127.0.0.1:"), "{url}");
    assert!(relay.quic_addr().is_some());
    // The captive portal check stays on plain HTTP.
    assert_eq!(http_status(&relay.generate_204_url().unwrap()).await, 204);

    // An iroh endpoint trusting the certificate gets a home on it.
    let certificate = relay.certificate().unwrap().clone();
    let endpoint = iroh::Endpoint::builder(presets::Minimal)
        .relay_mode(iroh::RelayMode::Custom(iroh::RelayMap::from_iter([url
            .parse::<iroh::RelayUrl>()
            .unwrap()])))
        .ca_tls_config(CaTlsConfig::custom_roots(
            certificate.chain().iter().cloned(),
        ))
        .bind()
        .await
        .unwrap();
    within(endpoint.online()).await;
    // The relay counts a client once it starts serving it, which may be just after the client
    // sees itself connected.
    within(async {
        while relay.metrics().accepts == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    endpoint.close().await;
    relay.shutdown().await.unwrap();
}

/// Records who connected and who left.
#[derive(Debug, Default)]
struct Recorder {
    refused: Mutex<Vec<PeerId>>,
    left: Mutex<Vec<PeerId>>,
    denied: Option<PeerId>,
}

#[async_trait::async_trait]
impl AccessPolicy for Recorder {
    async fn on_connect(&self, client: &Client) -> Decision {
        if Some(client.peer) == self.denied {
            self.refused.lock().unwrap().push(client.peer);
            Decision::deny("not today")
        } else {
            Decision::Allow
        }
    }

    fn on_disconnect(&self, peer: PeerId, _connection: u64) {
        self.left.lock().unwrap().push(peer);
    }
}

/// The reason `endpoint`'s only relay refuses it, once it does.
async fn refusal(endpoint: &IrohEndpoint) -> Option<String> {
    within(async {
        loop {
            if let Some(reason) = endpoint
                .status()
                .relays
                .into_iter()
                .find_map(|relay| relay.refused)
            {
                return Some(reason);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn access_control_refuses_endpoints_it_does_not_admit() {
    let denied = SecretKey::generate();
    let recorder = Arc::new(Recorder {
        denied: Some(denied.public()),
        ..Recorder::default()
    });
    let relay = Relay::spawn(RelayConfig::local().with_access(Access::custom(recorder.clone())))
        .await
        .unwrap();

    let admitted = endpoint(SecretKey::generate(), v4(), &relay).await;
    within(admitted.online()).await;
    let refused = endpoint(denied.clone(), v4(), &relay).await;
    assert_eq!(refusal(&refused).await.as_deref(), Some("not today"));
    // The refused endpoint may retry; only it is ever refused.
    let refused_ids: BTreeSet<PeerId> = recorder.refused.lock().unwrap().iter().copied().collect();
    assert_eq!(refused_ids, BTreeSet::from([denied.public()]));

    admitted.close().await;
    refused.close().await;
    within(async {
        while !recorder.left.lock().unwrap().contains(&admitted.id()) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    relay.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_allowlist_admits_only_its_endpoints() {
    let friend = SecretKey::generate();
    let relay = Relay::spawn(RelayConfig::local().with_access(Access::allow([friend.public()])))
        .await
        .unwrap();
    let admitted = endpoint(friend, v4(), &relay).await;
    within(admitted.online()).await;
    let stranger = endpoint(SecretKey::generate(), v4(), &relay).await;
    assert!(refusal(&stranger).await.is_some());
    admitted.close().await;
    stranger.close().await;
    relay.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_closes_the_listeners() {
    let relay = Relay::local().await.unwrap();
    let addr = relay.http_addr().unwrap();
    let client = endpoint(SecretKey::generate(), v4(), &relay).await;
    within(client.online()).await;
    within(relay.shutdown()).await.unwrap();
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
    client.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_without_relaying_needs_quic_address_discovery() {
    let error = Relay::spawn(RelayConfig::local().with_relay(false))
        .await
        .unwrap_err();
    assert!(matches!(error, switchy_relay::Error::Config(_)), "{error}");
    let error = Relay::spawn(RelayConfig::local().with_quic_addr_discovery(true))
        .await
        .unwrap_err();
    assert!(matches!(error, switchy_relay::Error::Config(_)), "{error}");
}
