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

#[cfg(switchy_native_built)]
#[test]
fn it_has_the_settings_of_the_builder() {
    let runtime = runtime();
    let name = runtime.spawn(async { std::thread::current().name().map(str::to_owned) });
    let name = GenericRuntime::block_on(&runtime, name).unwrap().unwrap();
    assert!(name.starts_with("net-runtime-test"), "{name}");
}
