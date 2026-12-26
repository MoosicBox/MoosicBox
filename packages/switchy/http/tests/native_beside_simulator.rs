//! The async client on switchy's sockets in a build that also selects the simulator backend
//! (without this crate's own `simulator`): the sockets need a native runtime, and the client's deadlines
//! and tasks follow them onto it rather than the simulator's, whose timers never elapse
//! there (and woke their task on every poll, which starved the runtime's I/O).
//!
//! ```sh
//! cargo test -p switchy_http --no-default-features --features native,net-switchy,net-simulator \
//!     --test native_beside_simulator
//! ```
#![cfg(all(
    feature = "net-switchy",
    feature = "net-simulator",
    not(feature = "simulator")
))]
#![allow(clippy::unwrap_used)]

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::mpsc,
    thread,
    time::Duration,
};

use switchy_async::GenericRuntime as _;
use switchy_http::native::{Client, Error};

/// Answer one request on a loopback socket with `reply` (or nothing, holding the
/// connection open until the client gives up, for `None`).
fn serve(reply: Option<&'static [u8]>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0; 4096];
        let _ = stream.read(&mut buffer).unwrap();
        match reply {
            Some(reply) => stream.write_all(reply).unwrap(),
            // Hold the connection until the client closes it.
            None => while stream.read(&mut buffer).is_ok_and(|read| read > 0) {},
        }
    });
    base
}

/// Run `probe` on a thread of its own: a hang fails the test instead of the harness.
fn bounded(probe: impl FnOnce() + Send + 'static) {
    let (done, finished) = mpsc::channel();
    let thread = thread::spawn(move || {
        probe();
        done.send(()).unwrap();
    });
    finished
        .recv_timeout(Duration::from_secs(30))
        .expect("the request finished");
    thread.join().unwrap();
}

#[test]
fn a_request_with_a_deadline_completes_on_the_native_runtime() {
    bounded(|| {
        let base = serve(Some(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
        ));
        let runtime = switchy_async::native::runtime::Runtime::new();
        let body = runtime.block_on(async move {
            let client = Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap();
            let response = client.get(&format!("{base}/a")).send().await.unwrap();
            response.bytes_limited(100).await.unwrap()
        });
        assert_eq!(body, b"hello");
    });
}

#[test]
fn the_deadline_elapses_on_the_native_runtime() {
    bounded(|| {
        let base = serve(None);
        let runtime = switchy_async::native::runtime::Runtime::new();
        let error = runtime.block_on(async move {
            let client = Client::builder()
                .no_proxy()
                .timeout(Duration::from_millis(200))
                .build()
                .unwrap();
            client
                .get(&format!("{base}/silent"))
                .send()
                .await
                .unwrap_err()
        });
        assert!(matches!(error, Error::Timeout), "{error:?}");
    });
}
