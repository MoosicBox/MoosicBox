//! What every backend has to do, on every runtime, as async functions.
//!
//! [`run_all`] runs them with endpoints of the configurations it is given: the client's has to
//! trust the server's certificate for [`NAME`], and both have the protocol [`PROTOCOL`]. Each
//! panics if the backend does not do what it should.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_async::task::spawn;
use switchy_async::time::timeout;

use crate::core::Closed;
use crate::{Connection, Endpoint, EndpointConfig, Error, RecvStream, SendStream, StreamError};

/// The server's name.
pub const NAME: &str = "server.test";
/// The protocol both sides speak.
pub const PROTOCOL: &[u8] = b"switchy-quic-test";
/// Longer than any of this takes.
const LIMIT: Duration = Duration::from_secs(60);

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    timeout(LIMIT, future)
        .await
        .unwrap_or_else(|_| panic!("{what} takes too long"))
}

fn local() -> SocketAddr {
    (Ipv4Addr::LOCALHOST, 0).into()
}

fn pattern(seed: usize, length: usize) -> Vec<u8> {
    (0..length)
        .map(|at| u8::try_from((at * 31 + at / 251 + seed) & 0xff).unwrap_or(0))
        .collect()
}

/// Two connected ends, with the server's endpoint.
struct Pair {
    client: Connection,
    server: Connection,
    endpoint: Endpoint,
}

async fn pair(client: &EndpointConfig, server: &EndpointConfig) -> Pair {
    let endpoint = Endpoint::bind(local(), server).await.expect("a socket");
    let accept = spawn({
        let endpoint = endpoint.clone();
        async move { endpoint.accept().await }
    });
    let address = endpoint.local_addr();
    let client = within("connecting", crate::connect(address, NAME, client))
        .await
        .expect("a connection");
    let server = within("accepting", accept)
        .await
        .expect("the task ends")
        .expect("a client");
    Pair {
        client,
        server,
        endpoint,
    }
}

async fn read_all(receive: &mut RecvStream) -> std::io::Result<Vec<u8>> {
    let mut all = Vec::new();
    within("reading", receive.read_to_end(&mut all)).await?;
    Ok(all)
}

async fn write_all(send: &mut SendStream, bytes: &[u8]) {
    within("writing", send.write_all(bytes))
        .await
        .expect("it can be written");
}

/// Answer every stream with what comes on it.
fn echo(connection: Connection) {
    spawn(async move {
        while let Ok((mut send, mut receive)) = connection.accept_bi().await {
            spawn(async move {
                let mut buffer = vec![0; 16 * 1024];
                while let Ok(count) = receive.read(&mut buffer).await {
                    if count == 0 || send.write_all(&buffer[..count]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
}

/// Run every test.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn run_all(client: &EndpointConfig, server: &EndpointConfig) {
    both_ends_know_each_other(client, server).await;
    streams_go_both_ways(client, server).await;
    many_streams_share_a_connection(client, server).await;
    one_way_streams(client, server).await;
    codes_get_across(client, server).await;
    closing_tells_the_peer(client, server).await;
    dropping_ends_what_is_dropped(client, server).await;
    one_endpoint_has_many_connections(client, server).await;
    nobody_there_is_noticed(client).await;
    a_closed_endpoint_accepts_nobody(client, server).await;
}

/// Names, protocols and addresses are what they are.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn both_ends_know_each_other(client: &EndpointConfig, server: &EndpointConfig) {
    let pair = pair(client, server).await;
    assert_eq!(pair.client.protocol().as_deref(), Some(PROTOCOL));
    assert_eq!(pair.server.protocol().as_deref(), Some(PROTOCOL));
    assert_eq!(pair.server.server_name().as_deref(), Some(NAME));
    assert_eq!(pair.client.remote_addr(), pair.endpoint.local_addr());
    assert_eq!(pair.server.remote_addr().ip(), local().ip());
    assert!(pair.client.stats().is_some_and(|stats| stats.received > 0));
    assert_eq!(pair.client.close_reason(), None);
}

/// A stream carries bytes both ways, more than any window, and ends.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn streams_go_both_ways(client: &EndpointConfig, server: &EndpointConfig) {
    let pair = pair(client, server).await;
    echo(pair.server.clone());
    let (mut send, mut receive) = pair.client.open_bi().await.expect("a stream");
    let bytes = pattern(1, 5_000_000);
    let writer = spawn({
        let bytes = bytes.clone();
        async move {
            write_all(&mut send, &bytes).await;
            send.finish().expect("it can be finished");
            assert!(send.finish().is_err(), "once");
            within("delivering", send.stopped()).await
        }
    });
    let echoed = read_all(&mut receive).await.expect("everything");
    assert!(echoed == bytes, "{} of {} bytes", echoed.len(), bytes.len());
    assert_eq!(writer.await.expect("the task ends"), Ok(None));
    let mut buffer = [0; 1];
    assert_eq!(
        receive.read(&mut buffer).await.ok(),
        Some(0),
        "it stays over"
    );
}

/// More streams than may be open at once each get what is theirs.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn many_streams_share_a_connection(client: &EndpointConfig, server: &EndpointConfig) {
    let mut server = server.clone();
    server.transport.max_streams_both = 10;
    let pair = pair(client, &server).await;
    echo(pair.server.clone());
    let tasks: Vec<_> = (0..100)
        .map(|number| {
            let connection = pair.client.clone();
            spawn(async move {
                let opened = within("opening", connection.open_bi()).await;
                let (mut send, mut receive) = opened.expect("a stream");
                let bytes = pattern(number, 1000 + number * 100);
                write_all(&mut send, &bytes).await;
                send.finish().expect("it can be finished");
                assert!(read_all(&mut receive).await.expect("everything") == bytes);
            })
        })
        .collect();
    for task in tasks {
        task.await.expect("the task ends");
    }
}

/// Streams on which one side sends, opened by either.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn one_way_streams(client: &EndpointConfig, server: &EndpointConfig) {
    let pair = pair(client, server).await;
    for (from, to) in [(&pair.client, &pair.server), (&pair.server, &pair.client)] {
        let mut send = from.open_uni().await.expect("a stream");
        write_all(&mut send, b"one way").await;
        within("shutting down", send.shutdown())
            .await
            .expect("it can be shut down");
        let mut receive = within("accepting", to.accept_uni())
            .await
            .expect("a stream");
        assert_eq!(receive.id(), send.id());
        assert_eq!(
            read_all(&mut receive).await.ok().as_deref(),
            Some(&b"one way"[..])
        );
    }
}

/// Resetting and stopping a stream tells the peer why.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn codes_get_across(client: &EndpointConfig, server: &EndpointConfig) {
    let pair = pair(client, server).await;
    let (mut send, mut receive) = pair.client.open_bi().await.expect("a stream");
    write_all(&mut send, b"never mind").await;
    let accepted = within("accepting", pair.server.accept_bi()).await;
    let (mut answer, mut question) = accepted.expect("a stream");
    let mut buffer = [0; 10];
    let read = within("reading", question.read_exact(&mut buffer)).await;
    assert!(read.is_ok());
    send.reset(1 << 40).expect("it can be reset");
    let error = read_all(&mut question).await.expect_err("it was reset");
    assert_eq!(StreamError::of(&error), Some(StreamError::Reset(1 << 40)));
    receive.stop(77).expect("it can be stopped");
    assert_eq!(within("stopping", answer.stopped()).await, Ok(Some(77)));
    let error = answer.write(b"x").await.expect_err("it was stopped");
    assert_eq!(StreamError::of(&error), Some(StreamError::Stopped(77)));
}

/// Closing a connection tells the peer why, and everything on it fails.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn closing_tells_the_peer(client: &EndpointConfig, server: &EndpointConfig) {
    let pair = pair(client, server).await;
    let (_send, mut receive) = pair.client.open_bi().await.expect("a stream");
    let waiting = spawn(async move { receive.read(&mut [0; 1]).await });
    pair.server.close(5, b"enough");
    let why = Error::Closed(Closed::ByPeer {
        code: 5,
        reason: b"enough".to_vec(),
    });
    assert_eq!(within("closing", pair.client.closed()).await, why);
    assert!(waiting.await.expect("the task ends").is_err());
    assert_eq!(pair.client.open_bi().await.err(), Some(why));
    let here = Error::Closed(Closed::Here);
    assert_eq!(within("closing", pair.server.closed()).await, here);
}

/// A dropped sending half is finished, a dropped receiving half stopped, and a connection closed.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn dropping_ends_what_is_dropped(client: &EndpointConfig, server: &EndpointConfig) {
    let Pair {
        client,
        server,
        endpoint: _endpoint,
    } = pair(client, server).await;
    let (mut send, receive) = client.open_bi().await.expect("a stream");
    write_all(&mut send, b"bye").await;
    drop(send);
    drop(receive);
    let (answer, mut question) = within("accepting", server.accept_bi())
        .await
        .expect("a stream");
    assert_eq!(
        read_all(&mut question).await.ok().as_deref(),
        Some(&b"bye"[..])
    );
    assert_eq!(within("stopping", answer.stopped()).await, Ok(Some(0)));
    drop(client);
    let closed = within("closing", server.closed()).await;
    assert!(
        matches!(closed, Error::Closed(Closed::ByPeer { code: 0, .. })),
        "{closed:?}"
    );
}

/// Connections of one endpoint, some to each other, do not mix.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn one_endpoint_has_many_connections(client: &EndpointConfig, server: &EndpointConfig) {
    let endpoint = Endpoint::bind(local(), server).await.expect("a socket");
    let address = endpoint.local_addr();
    let accepting = endpoint.clone();
    spawn(async move {
        while let Some(connection) = accepting.accept().await {
            echo(connection);
        }
    });
    let from = Endpoint::bind(local(), client).await.expect("a socket");
    let tasks: Vec<_> = (0..20)
        .map(|number| {
            let from = from.clone();
            spawn(async move {
                let connected = within("connecting", from.connect(address, NAME)).await;
                let connection = connected.expect("a connection");
                let (mut send, mut receive) = connection.open_bi().await.expect("a stream");
                let bytes = pattern(number, 20_000);
                write_all(&mut send, &bytes).await;
                drop(send);
                assert!(read_all(&mut receive).await.expect("everything") == bytes);
            })
        })
        .collect();
    for task in tasks {
        task.await.expect("the task ends");
    }
    endpoint.close(0, b"");
}

/// Connecting to a port without a socket fails, and soon where the system tells.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn nobody_there_is_noticed(client: &EndpointConfig) {
    let gone = switchy_udp::UdpSocket::bind(local()).await;
    let address = gone
        .and_then(|socket| socket.local_addr())
        .expect("an address");
    let mut client = client.clone();
    client.transport.handshake_timeout = Duration::from_secs(5);
    client.transport.max_idle = Duration::from_secs(5);
    let connected = within("failing", crate::connect(address, NAME, &client)).await;
    let error = connected.expect_err("nobody is there");
    assert!(
        matches!(&error, Error::Io(..) | Error::Closed(Closed::TimedOut)),
        "{error:?}"
    );
}

/// Closing an endpoint closes its connections and ends waiting for clients.
///
/// # Panics
///
/// * If the backend does not do what it should
pub async fn a_closed_endpoint_accepts_nobody(client: &EndpointConfig, server: &EndpointConfig) {
    let pair = pair(client, server).await;
    let waiting = spawn({
        let endpoint = pair.endpoint.clone();
        async move { endpoint.accept().await.is_none() }
    });
    pair.endpoint.close(3, b"closing");
    assert!(within("ending", waiting).await.expect("the task ends"));
    let why = Closed::ByPeer {
        code: 3,
        reason: b"closing".to_vec(),
    };
    assert_eq!(
        within("closing", pair.client.closed()).await,
        Error::Closed(why)
    );
}
