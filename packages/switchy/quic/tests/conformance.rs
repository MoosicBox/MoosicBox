//! Every backend passes the suite, on the runtime the build has: also in simulation.
#![cfg(feature = "test-utils")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod common;

use switchy_async::Builder;
use switchy_async::task::{spawn, yield_now};
use switchy_quic::{Backend, Endpoint, conformance, connect};

fn run(client: Backend, server: Backend) {
    let (mut one, mut other) = common::configs();
    (one.backend, other.backend) = (client, server);
    let runtime = Builder::new().enable_all().build().unwrap();
    runtime.block_on(conformance::run_all(&one, &other));
}

/// Nothing in the build but the feature simulates time (which would hollow these tests out).
#[test]
fn time_is_real_unless_simulated() {
    let start = switchy_async::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let has_passed = switchy_async::time::Instant::now() > start;
    assert_eq!(has_passed, !cfg!(feature = "simulator"));
}

/// Tasks that use a connection may end with their runtime, before or after its own task.
#[test]
fn a_runtime_ends_with_connections_in_use() {
    let (client, server) = common::configs();
    for _ in 0..20 {
        let runtime = Builder::new().enable_all().build().unwrap();
        runtime.block_on(async {
            let any = ([127, 0, 0, 1], 0).into();
            let endpoint = Endpoint::bind(any, &server).await.unwrap();
            let accepting = endpoint.clone();
            let accept = spawn(async move { accepting.accept().await.unwrap() });
            let address = endpoint.local_addr();
            let one = connect(address, conformance::NAME, &client).await.unwrap();
            let other = accept.await.unwrap();
            for connection in [one, other] {
                for _ in 0..3 {
                    let (mut send, receive) = connection.open_bi().await.unwrap();
                    let connection = connection.clone();
                    spawn(async move {
                        let _all = (&mut send, receive);
                        connection.closed().await;
                    });
                }
            }
            yield_now().await;
        });
        drop(runtime);
    }
}

#[test]
fn ours() {
    run(Backend::Ours, Backend::Ours);
}

#[cfg(all(feature = "quinn", not(feature = "simulator")))]
#[test]
fn quinn() {
    run(Backend::Quinn, Backend::Quinn);
    run(Backend::Ours, Backend::Quinn);
    run(Backend::Quinn, Backend::Ours);
}

#[cfg(all(feature = "noq", not(feature = "simulator")))]
#[test]
fn noq() {
    run(Backend::Noq, Backend::Noq);
    run(Backend::Ours, Backend::Noq);
    run(Backend::Noq, Backend::Ours);
}
