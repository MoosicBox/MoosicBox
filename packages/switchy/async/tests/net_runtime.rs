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

/// A port of this machine that nobody listens on refuses at once, on Windows too. (Tokio leaves
/// it to the system, which tries for two seconds there.)
#[cfg(any(switchy_native_built, not(windows)))]
#[test]
fn a_refused_connection_is_known_soon() {
    use switchy_async::net::{TcpListener, TcpStream};

    let runtime = runtime();
    let task = runtime.spawn(async {
        for address in ["127.0.0.1:0", "[::1]:0"] {
            // (Not every machine has IPv6.)
            let Ok(listener) = TcpListener::bind(address).await else {
                continue;
            };
            let address = listener.local_addr().unwrap();
            drop(listener);
            let start = std::time::Instant::now();
            let error = TcpStream::connect(address).await.unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused);
            assert!(start.elapsed() < Duration::from_millis(1500));
        }
    });
    GenericRuntime::block_on(&runtime, task).unwrap();
}

/// What the other side does not read does not count as written, however much is offered at once.
/// (On Windows, Tokio's sockets take all of it.)
#[cfg(any(switchy_native_built, not(windows)))]
#[test]
fn a_large_write_waits_for_its_reader() {
    use switchy_async::net::{TcpListener, TcpStream};

    const SIZE: usize = 64 * 1024 * 1024;
    let runtime = runtime();
    let task = runtime.spawn(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut writer = TcpStream::connect(address).await.unwrap();
        let (mut reader, _) = listener.accept().await.unwrap();
        let data: Vec<u8> = (0..251).cycle().take(SIZE).collect();
        let mut written = 0;
        while written < SIZE {
            let write = writer.write(&data[written..]);
            let Ok(count) = time::timeout(Duration::from_millis(300), write).await else {
                break;
            };
            written += count.unwrap();
        }
        assert!(written < SIZE);
        let rest = net_runtime::task::spawn(async move {
            writer.write_all(&data[written..]).await.unwrap();
            writer.shutdown().await.unwrap();
        });
        let mut read = Vec::new();
        reader.read_to_end(&mut read).await.unwrap();
        rest.await.unwrap();
        assert_eq!(read.len(), SIZE);
        assert!(read.iter().copied().eq((0..251).cycle().take(SIZE)));
    });
    GenericRuntime::block_on(&runtime, task).unwrap();
}

/// Runs `test`, which must end.
fn in_time(test: impl FnOnce() + Send + 'static) {
    let (done, is_done) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        test();
        done.send(()).unwrap();
    });
    let result = is_done.recv_timeout(Duration::from_secs(60));
    assert_ne!(
        result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        "it hangs"
    );
    thread.join().unwrap();
}

/// Wakers may drop what woke them, as those of a runtime that shuts down do.
#[test]
fn a_waker_can_drop_the_listener() {
    use std::{
        sync::{Arc, Mutex, mpsc},
        task::{Context, Wake, Waker},
    };
    use switchy_async::net::{TcpListener, TcpStream};

    struct Dropper {
        listener: Mutex<Option<Arc<TcpListener>>>,
        dropped: mpsc::Sender<bool>,
    }

    impl Wake for Dropper {
        fn wake(self: Arc<Self>) {
            let listener = self.listener.lock().unwrap().take();
            let is_last = listener.is_some_and(|listener| Arc::into_inner(listener).is_some());
            self.dropped.send(is_last).unwrap();
        }
    }

    in_time(|| {
        let runtime = runtime();
        let task = runtime.spawn(async {
            let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let other_address = other.local_addr().unwrap();
            for _ in 0..20 {
                let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
                let address = listener.local_addr().unwrap();
                let (dropped, is_dropped) = mpsc::channel();
                let waker = Waker::from(Arc::new(Dropper {
                    listener: Mutex::new(Some(Arc::clone(&listener))),
                    dropped,
                }));
                let polled = listener.poll_accept(&mut Context::from_waker(&waker));
                assert!(polled.is_pending());
                drop((listener, waker));
                let client = std::net::TcpStream::connect(address).unwrap();
                while let Err(error) = is_dropped.try_recv().map(|is_last| assert!(is_last)) {
                    assert_eq!(error, mpsc::TryRecvError::Empty);
                    time::sleep(Duration::from_millis(1)).await;
                }
                drop(client);
                // Others go on.
                let client = net_runtime::task::spawn(TcpStream::connect(other_address));
                other.accept().await.unwrap();
                client.await.unwrap().unwrap();
            }
        });
        GenericRuntime::block_on(&runtime, task).unwrap();
    });
}

/// A runtime ends while connections arrive at its listeners.
#[test]
fn a_runtime_ends_while_connections_arrive() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use switchy_async::net::TcpListener;

    in_time(|| {
        for round in 0..20 {
            let runtime = runtime();
            let bind = runtime.spawn(TcpListener::bind("127.0.0.1:0"));
            let listener = GenericRuntime::block_on(&runtime, bind).unwrap().unwrap();
            let address = listener.local_addr().unwrap();
            runtime.spawn(async move { while listener.accept().await.is_ok() {} });
            let is_over = Arc::new(AtomicBool::new(false));
            let clients: Vec<_> = (0..4)
                .map(|_| {
                    let is_over = Arc::clone(&is_over);
                    std::thread::spawn(move || {
                        while !is_over.load(Ordering::Relaxed) {
                            // (It fails once the listener is gone.)
                            let limit = Duration::from_millis(100);
                            let _ = std::net::TcpStream::connect_timeout(&address, limit);
                        }
                    })
                })
                .collect();
            std::thread::sleep(Duration::from_millis(round % 5));
            drop(runtime);
            is_over.store(true, Ordering::Relaxed);
            for client in clients {
                client.join().unwrap();
            }
        }
    });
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
