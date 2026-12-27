//! App and server on the simulated network, with an echo service in place of the server's HTTP
//! service.

use std::{collections::BTreeSet, net::SocketAddr, time::Duration};

use moosicbox_direct_connection::{
    DirectClient, DirectConnection, DirectServer, OpenError, PeerAddr, PeerId, SecretKey,
};
use pretty_assertions::assert_eq;
use switchy_async::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    sync::watch,
    time::{sleep, timeout},
};
use switchy_connect::{
    Link,
    admission::{Admitted, PeerInfo},
    node::Node,
    p2p::P2pBackend,
};
use switchy_p2p::{
    Endpoint as _, EndpointConfig,
    simulator::{SimEndpoint, SimEndpointConfig, SimRelay, node_hint, relay_url, simulate},
};
use switchy_tcp::{GenericTcpListener as _, TcpListener, TcpStream};

const RELAY: &str = "relay";

/// The network as the machine `node` sees it.
async fn network(node: &str, key: &SecretKey) -> P2pBackend<SimEndpoint> {
    let config = SimEndpointConfig::new(node, EndpointConfig::new(key.clone())).with_relay(RELAY);
    let endpoint = SimEndpoint::bind(config).unwrap();
    endpoint.online().await;
    P2pBackend::new(endpoint)
}

/// A service that sends back all it gets.
async fn echo_service() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    switchy_async::task::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            switchy_async::task::spawn(async move {
                let (mut read, mut write) = switchy_async::io::split(stream);
                let _ = switchy_async::io::copy(&mut read, &mut write).await;
                let _ = write.shutdown().await;
            });
        }
    });
    addr
}

/// A server that knows only `device`, and where to reach it.
async fn server(device: &SecretKey) -> (DirectServer, PeerAddr) {
    server_for(watch::channel([device.public()].into()).1).await
}

/// A server that knows `devices`, and where to reach it.
async fn server_for(devices: watch::Receiver<BTreeSet<PeerId>>) -> (DirectServer, PeerAddr) {
    let key = SecretKey::generate();
    let addr = PeerAddr::new(key.public())
        .with_hint(node_hint("server"))
        .with_relay(relay_url(RELAY));
    let network = network("server", &key).await;
    let server = DirectServer::start(key, network, devices, echo_service().await);
    (server, addr)
}

/// The device known by `key`, on the machine `app`.
async fn app(key: SecretKey) -> DirectClient {
    app_on("app", key).await
}

async fn app_on(machine: &str, key: SecretKey) -> DirectClient {
    let network = network(machine, &key).await;
    DirectClient::new(key, network)
}

async fn connect(connection: &DirectConnection) -> TcpStream {
    let url = connection.url();
    TcpStream::connect(url.strip_prefix("http://").unwrap())
        .await
        .unwrap()
}

async fn assert_echoes(stream: &mut TcpStream, message: &str) {
    stream.write_all(message.as_bytes()).await.unwrap();
    let mut echoed = vec![0; message.len()];
    timeout(Duration::from_secs(30), stream.read_exact(&mut echoed))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(String::from_utf8(echoed).unwrap(), message);
}

/// Checks that `stream` ends within a few seconds.
async fn assert_ends(stream: &mut TcpStream) {
    assert_ends_within(stream, Duration::from_secs(5)).await;
}

async fn assert_ends_within(stream: &mut TcpStream, limit: Duration) {
    let mut rest = vec![];
    let _ = timeout(limit, stream.read_to_end(&mut rest))
        .await
        .expect("the stream should end");
    assert_eq!(rest, b"");
}

#[test]
fn connections_go_on_through_a_relay_when_the_direct_way_is_lost() {
    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let key = SecretKey::generate();
        let (_server, addr) = server(&key).await;
        let connection = app(key).await.open(addr).await.unwrap();

        // Several at once that stay open both ways, as WebSockets do
        let mut streams = [connect(&connection).await, connect(&connection).await];
        for stream in &mut streams {
            assert_echoes(stream, "at home").await;
        }

        switchy_network::partition(["app"], ["server"]);
        for stream in &mut streams {
            assert_echoes(stream, "on the road").await;
        }

        switchy_network::heal();
        sleep(Duration::from_secs(10)).await;
        for stream in &mut streams {
            assert_echoes(stream, "at home again").await;
        }
    });
}

#[test]
fn a_server_refuses_devices_it_does_not_know() {
    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let (_server, addr) = server(&SecretKey::generate()).await;

        let refused = app(SecretKey::generate()).await.open(addr).await;

        assert!(
            matches!(refused, Err(OpenError::UnknownDevice)),
            "{refused:?}"
        );
    });
}

#[test]
fn a_removed_device_loses_its_connections_and_the_others_keep_theirs() {
    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let (phone, laptop) = (SecretKey::generate(), SecretKey::generate());
        let (devices, known) = watch::channel(BTreeSet::from([laptop.public()]));
        let (_server, addr) = server_for(known).await;
        let phone_id = phone.public();
        let phone = app_on("phone", phone).await;
        let laptop = app_on("laptop", laptop).await;

        // Known from the moment it's added
        let refused = phone.open(addr.clone()).await;
        assert!(
            matches!(refused, Err(OpenError::UnknownDevice)),
            "{refused:?}"
        );
        devices.send_modify(|devices| {
            devices.insert(phone_id);
        });
        let on_phone = phone.open(addr.clone()).await.unwrap();
        let on_laptop = laptop.open(addr.clone()).await.unwrap();
        let mut phone_stream = connect(&on_phone).await;
        let mut laptop_stream = connect(&on_laptop).await;
        assert_echoes(&mut phone_stream, "phone").await;
        assert_echoes(&mut laptop_stream, "laptop").await;

        devices.send_modify(|devices| {
            devices.remove(&phone_id);
        });
        // The answer to the request that removed it still arrives
        assert_echoes(&mut phone_stream, "signed out").await;
        assert_ends(&mut phone_stream).await;
        let refused = phone.open(addr).await;
        assert!(
            matches!(refused, Err(OpenError::UnknownDevice)),
            "{refused:?}"
        );
        assert_echoes(&mut laptop_stream, "still here").await;
    });
}

#[test]
fn another_server_at_the_same_address_is_not_taken_for_the_right_one() {
    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let key = SecretKey::generate();
        let (_other, _) = server(&key).await;
        let expected = PeerAddr::new(SecretKey::generate().public()).with_hint(node_hint("server"));

        let refused = app(key).await.open(expected).await;

        assert!(
            matches!(refused, Err(OpenError::Unreachable(_))),
            "{refused:?}"
        );
    });
}

#[test]
fn closing_either_end_ends_its_connections() {
    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let key = SecretKey::generate();
        let (server, addr) = server(&key).await;
        let app = app(key).await;

        let connection = app.open(addr.clone()).await.unwrap();
        let mut stream = connect(&connection).await;
        assert_echoes(&mut stream, "hello").await;
        let url = connection.url();
        drop(connection);
        assert_ends(&mut stream).await;
        let again = TcpStream::connect(url.strip_prefix("http://").unwrap()).await;
        assert!(again.is_err(), "the address should be gone");

        let connection = app.open(addr).await.unwrap();
        let mut stream = connect(&connection).await;
        assert_echoes(&mut stream, "hello").await;
        server.close().await;
        assert_ends(&mut stream).await;
    });
}

#[test]
fn a_large_file_arrives_whole_when_the_route_changes_and_the_app_finishes_first() {
    const SIZE: usize = 8 * 1024 * 1024;

    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let key = SecretKey::generate();
        let (_server, addr) = server(&key).await;
        let connection = app(key).await.open(addr).await.unwrap();
        let (mut read, mut write) = switchy_async::io::split(connect(&connection).await);

        // A pattern that no block size divides, so that lost or repeated blocks show
        let sent = (0..SIZE)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect::<Vec<_>>();
        let file = sent.clone();
        let writing = switchy_async::task::spawn(async move {
            write.write_all(&file).await.unwrap();
            // Its end is the only thing the service still waits for
            write.shutdown().await.unwrap();
        });

        let mut received = vec![0; SIZE / 4];
        read.read_exact(&mut received).await.unwrap();
        assert!(!writing.is_finished(), "the route should change meanwhile");
        switchy_network::partition(["app"], ["server"]);
        timeout(Duration::from_mins(2), read.read_to_end(&mut received))
            .await
            .expect("the file should arrive")
            .unwrap();

        writing.await.unwrap();
        assert!(received == sent, "{} of {SIZE} bytes", received.len());
    });
}

#[test]
fn connections_past_the_limit_wait_for_one_to_end() {
    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let key = SecretKey::generate();
        let (_server, addr) = server(&key).await;
        let connection = app(key).await.open(addr).await.unwrap();

        let mut streams = vec![];
        for _ in 0..64 {
            let mut stream = connect(&connection).await;
            assert_echoes(&mut stream, "one of many").await;
            streams.push(stream);
        }
        let mut waiting = connect(&connection).await;
        waiting.write_all(b"last").await.unwrap();
        let mut echoed = [0; 4];
        let early = timeout(Duration::from_secs(5), waiting.read_exact(&mut echoed)).await;
        assert!(early.is_err(), "{early:?}");

        streams.pop();
        timeout(Duration::from_secs(5), waiting.read_exact(&mut echoed))
            .await
            .expect("there is room now")
            .unwrap();
        assert_eq!(&echoed, b"last");
    });
}

/// A server that takes links of `protocol` only, and what it does with them is up to the test.
async fn bare_server(machine: &str, protocol: &[u8]) -> (Node, PeerAddr) {
    let key = SecretKey::generate();
    let addr = PeerAddr::new(key.public()).with_hint(node_hint(machine));
    let node = Node::builder(key.clone())
        .protocol(protocol)
        .backend(network(machine, &key).await)
        .admission(|_: &PeerInfo| Ok(Admitted::new()))
        .build();
    (node, addr)
}

#[test]
fn a_link_lasts_as_long_as_its_connections() {
    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let (server, addr) = bare_server("server", b"moosicbox/1").await;
        let (other, other_addr) = bare_server("other", b"moosicbox/1").await;
        let app = app(SecretKey::generate()).await;
        let ends = async |link: &Link| timeout(Duration::from_secs(5), link.closed()).await.is_ok();

        let first = app.open(addr.clone()).await.unwrap();
        let second = app.open(addr.clone()).await.unwrap();
        let link = server.accept().await.unwrap();
        let _other = app.open(other_addr).await.unwrap();
        let other_link = other.accept().await.unwrap();

        drop(first);
        assert!(!ends(&link).await, "the second connection needs it");
        drop(second);
        assert!(ends(&link).await, "nobody needs it");
        assert!(!ends(&other_link).await, "it's another server's");

        // The server can be opened again
        let _again = app.open(addr).await.unwrap();
        let link = server.accept().await.unwrap();
        assert!(!ends(&link).await);
    });
}

#[test]
fn a_server_of_another_version_is_told_from_one_that_is_away() {
    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let (_server, addr) = bare_server("server", b"moosicbox/2").await;

        let refused = app(SecretKey::generate()).await.open(addr).await;

        assert!(
            matches!(refused, Err(OpenError::Unsupported)),
            "{refused:?}"
        );
    });
}

#[test]
fn a_dropped_server_lets_nobody_in() {
    simulate(1, || async {
        let _relay = SimRelay::spawn(RELAY, None).unwrap();
        let key = SecretKey::generate();
        let (server, addr) = server(&key).await;
        let app = app(key).await;
        let connection = app.open(addr).await.unwrap();
        let mut stream = connect(&connection).await;
        assert_echoes(&mut stream, "hello").await;

        drop(server);

        assert_ends(&mut stream).await;
        // It tries to reach the server again first
        let mut stream = connect(&connection).await;
        assert_ends_within(&mut stream, Duration::from_secs(30)).await;
    });
}
