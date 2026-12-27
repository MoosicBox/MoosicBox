//! TCP connections behave the same on every backend: the operating system's, and the run's in
//! simulation.
#![cfg(any(feature = "tokio", feature = "simulator"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    future::{Future, poll_fn},
    io::ErrorKind,
    pin::Pin,
    task::Poll,
    time::Duration,
};

use pretty_assertions::assert_eq;
use switchy_async::{
    Builder,
    io::{AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    socket::Keepalive,
    task,
    time::timeout,
};
use switchy_tcp::{
    GenericTcpListener as _, GenericTcpStream as _, ListenOptions, TcpListener, TcpStream,
};

/// Longer than anything here takes.
const LIMIT: Duration = Duration::from_secs(30);

fn run(scenario: impl Future<Output = ()>) {
    let runtime = Builder::new().enable_all().build().unwrap();
    runtime.block_on(async { timeout(LIMIT, scenario).await.expect("in time") });
}

/// Both ends of a connection: the client's, and the server's.
async fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let client = TcpStream::connect(&address).await.unwrap();
    let (server, _) = listener.accept().await.unwrap();
    (client, server)
}

#[test]
fn both_ends_agree_on_their_addresses() {
    run(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        assert_ne!(address.port(), 0);
        let client = TcpStream::connect(&address.to_string()).await.unwrap();
        let (server, from) = listener.accept().await.unwrap();
        assert_eq!(client.peer_addr().unwrap(), address);
        assert_eq!(server.local_addr().unwrap(), address);
        assert_eq!(client.local_addr().unwrap(), from);
        assert_eq!(server.peer_addr().unwrap(), from);
    });
}

#[test]
fn an_address_is_bound_once_and_free_again_after() {
    run(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let again = TcpListener::bind(&address).await.err().unwrap();
        let switchy_tcp::Error::IO(again) = again else {
            panic!("not an I/O error: {again}");
        };
        assert_eq!(again.kind(), ErrorKind::AddrInUse);
        drop(listener);
        let refused = TcpStream::connect(&address).await.err().unwrap();
        assert_eq!(refused.kind(), ErrorKind::ConnectionRefused);
        TcpListener::bind(&address).await.unwrap();
    });
}

#[test]
fn listeners_with_options_behave_like_others() {
    run(async {
        let options = ListenOptions {
            backlog: 5,
            ..ListenOptions::default()
        };
        let local = "127.0.0.1:0".parse().unwrap();
        let listener = TcpListener::bind_with(local, options).await.unwrap();
        let address = listener.local_addr().unwrap();
        let again = TcpListener::bind_with(address, options)
            .await
            .err()
            .unwrap();
        let switchy_tcp::Error::IO(again) = again else {
            panic!("not an I/O error: {again}");
        };
        assert_eq!(again.kind(), ErrorKind::AddrInUse);
        let mut client = TcpStream::connect(&address.to_string()).await.unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        for stream in [&client, &server] {
            stream.set_nodelay(true).unwrap();
            let keepalive = Keepalive {
                idle: LIMIT,
                interval: LIMIT,
                count: 4,
            };
            stream.set_keepalive(Some(keepalive)).unwrap();
            stream.set_keepalive(None).unwrap();
        }
        client.write_all(b"hello").await.unwrap();
        let mut received = [0; 5];
        server.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"hello");
        drop((client, server, listener));
        TcpListener::bind_with(address, options).await.unwrap();
    });
}

#[cfg(not(feature = "simulator"))]
#[test]
fn a_listener_on_all_addresses_takes_ipv4_unless_told_not_to() {
    run(async {
        for ipv6_only in [false, true] {
            let options = ListenOptions {
                ipv6_only,
                ..ListenOptions::default()
            };
            let all = "[::]:0".parse().unwrap();
            // (Some systems have no IPv6.)
            let Ok(listener) = TcpListener::bind_with(all, options).await else {
                return;
            };
            let port = listener.local_addr().unwrap().port();
            TcpStream::connect(&format!("[::1]:{port}")).await.unwrap();
            let by_ipv4 = TcpStream::connect(&format!("127.0.0.1:{port}")).await;
            assert_eq!(by_ipv4.is_err(), ipv6_only);
        }
    });
}

#[test]
fn a_reset_connection_fails_at_the_peer() {
    run(async {
        let (mut client, mut server) = pair().await;
        client.write_all(b"lost or not").await.unwrap();
        client.reset_on_close().unwrap();
        drop(client);
        let error = server.read_to_end(&mut Vec::new()).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ConnectionReset);
    });
}

#[test]
fn a_connection_shut_down_one_way_still_carries_the_other() {
    run(async {
        let (mut client, mut server) = pair().await;
        client.write_all(b"request").await.unwrap();
        client.shutdown().await.unwrap();
        // The peer reads what was sent before the end, then the end, again and again.
        let mut request = Vec::new();
        server.read_to_end(&mut request).await.unwrap();
        assert_eq!(request, b"request");
        assert_eq!(server.read(&mut [0; 8]).await.unwrap(), 0);

        server.write_all(b"response").await.unwrap();
        drop(server);
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        assert_eq!(response, b"response");
    });
}

#[test]
fn nothing_is_written_after_a_shutdown() {
    run(async {
        let (mut client, _server) = pair().await;
        client.shutdown().await.unwrap();
        let error = client.write_all(b"more").await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::BrokenPipe);
    });
}

#[test]
fn dropping_the_write_half_ends_what_the_peer_reads() {
    run(async {
        let (client, mut server) = pair().await;
        let (mut read, mut write) = client.into_split();
        write.write_all(b"last").await.unwrap();
        drop(write);
        let mut received = Vec::new();
        server.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, b"last");
        server.write_all(b"heard").await.unwrap();
        let mut answer = [0; 5];
        read.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"heard");
    });
}

#[test]
fn writing_to_a_peer_that_is_gone_fails_in_the_end() {
    run(async {
        let (mut client, server) = pair().await;
        drop(server);
        // A system may take a few writes before it hears that nobody reads them.
        let error = loop {
            if let Err(error) = client.write_all(b"anyone?").await {
                break error;
            }
            task::yield_now().await;
        };
        assert!(
            matches!(
                error.kind(),
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
            ),
            "{error:?}"
        );
    });
}

#[test]
fn a_peer_that_does_not_read_holds_its_writer_back() {
    run(async {
        let (mut client, mut server) = pair().await;
        let chunk = vec![7; 64 * 1024];
        let mut sent = 0;
        // Write until a write waits.
        while let Some(count) = poll_fn(|cx| match Pin::new(&mut client).poll_write(cx, &chunk) {
            Poll::Ready(count) => Poll::Ready(Some(count.unwrap())),
            Poll::Pending => Poll::Ready(None),
        })
        .await
        {
            sent += count;
            assert!(sent < 1 << 30, "nothing holds the writer back");
        }

        // It goes on once the peer reads.
        let writer = task::spawn(async move {
            client.write_all(b"the end").await.unwrap();
            client.shutdown().await.unwrap();
        });
        let mut received = Vec::new();
        server.read_to_end(&mut received).await.unwrap();
        writer.await.unwrap();
        assert_eq!(received.len(), sent + 7);
        assert!(received.ends_with(b"the end"));
        assert!(received[..sent].iter().all(|byte| *byte == 7));
    });
}

#[test]
fn a_read_into_nothing_takes_nothing() {
    run(async {
        let (mut client, mut server) = pair().await;
        client.write_all(b"kept").await.unwrap();
        assert_eq!(server.read(&mut []).await.unwrap(), 0);
        let mut buffer = [0; 4];
        server.read_exact(&mut buffer).await.unwrap();
        assert_eq!(&buffer, b"kept");
    });
}
