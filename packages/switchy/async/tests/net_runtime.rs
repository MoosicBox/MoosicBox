//! `net_runtime` runs `net`'s sockets whichever backend is selected, with the settings it is
//! built with.

#![cfg(all(
    any(switchy_native_built, switchy_tokio),
    feature = "io",
    feature = "net",
    feature = "rt-multi-thread",
    feature = "time"
))]
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use switchy_async::{
    Builder, GenericRuntime,
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net_runtime::{self, runtime::Runtime, time},
};

fn runtime() -> Runtime {
    let mut builder = Builder::new_multi_thread();
    builder.worker_threads(1).thread_name("net-runtime-test");
    net_runtime::build(&builder).unwrap()
}

#[test]
fn it_is_built_beside_any_backend_and_runs_the_sockets() {
    let runtime = runtime();
    let task = runtime.spawn(async {
        let listener = switchy_async::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = net_runtime::task::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            time::sleep(Duration::from_millis(1)).await;
            stream.write_all(b"hello").await.unwrap();
        });
        let mut stream = switchy_async::net::TcpStream::connect(address)
            .await
            .unwrap();
        let mut text = [0; 5];
        let read = stream.read_exact(&mut text);
        time::timeout(Duration::from_secs(20), read)
            .await
            .unwrap()
            .unwrap();
        server.await.unwrap();
        text
    });
    assert_eq!(&GenericRuntime::block_on(&runtime, task).unwrap(), b"hello");
}

/// The port of a listener that is dropped while it waits for a connection is free at once.
#[test]
fn a_dropped_listener_frees_its_port() {
    use std::{pin::Pin, task::Poll};
    use switchy_async::net::{TcpListener, TcpStream};

    let runtime = runtime();
    let task = runtime.spawn(async {
        let mut address = "127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap();
        for _ in 0..20 {
            let listener = TcpListener::bind(address).await.unwrap();
            address = listener.local_addr().unwrap();
            let mut accept = Box::pin(listener.accept());
            std::future::poll_fn(|cx| {
                assert!(Pin::new(&mut accept).poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            drop(accept);
            drop(listener);
        }
        assert!(TcpStream::connect(address).await.is_err());
    });
    GenericRuntime::block_on(&runtime, task).unwrap();
}

/// Connections that come together are all accepted, by one accept after the other.
#[test]
fn connections_that_wait_are_all_accepted() {
    use switchy_async::net::{TcpListener, TcpStream};

    const CONNECTIONS: u8 = 60;
    let runtime = runtime();
    let task = runtime.spawn(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        for round in 0..2 {
            let clients: Vec<_> = (0..CONNECTIONS)
                .map(|number| {
                    net_runtime::task::spawn(async move {
                        let mut stream = TcpStream::connect(address).await.unwrap();
                        stream.write_all(&[number]).await.unwrap();
                        let mut answer = [0];
                        stream.read_exact(&mut answer).await.unwrap();
                        answer[0]
                    })
                })
                .collect();
            if round == 1 {
                // They wait before anybody accepts.
                time::sleep(Duration::from_millis(50)).await;
            }
            for _ in 0..CONNECTIONS {
                let accepted = time::timeout(Duration::from_secs(20), listener.accept());
                let (mut stream, _) = accepted.await.unwrap().unwrap();
                net_runtime::task::spawn(async move {
                    let mut number = [0];
                    stream.read_exact(&mut number).await.unwrap();
                    stream.write_all(&[number[0] + 1]).await.unwrap();
                });
            }
            for (number, client) in (1..).zip(clients) {
                assert_eq!(client.await.unwrap(), number);
            }
        }
    });
    GenericRuntime::block_on(&runtime, task).unwrap();
}

#[cfg(switchy_native_built)]
#[test]
fn it_has_the_settings_of_the_builder() {
    let runtime = runtime();
    let name = runtime.spawn(async { std::thread::current().name().map(str::to_owned) });
    let name = GenericRuntime::block_on(&runtime, name).unwrap().unwrap();
    assert!(name.starts_with("net-runtime-test"), "{name}");
}
