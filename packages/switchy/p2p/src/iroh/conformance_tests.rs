//! The `switchy_p2p` conformance suite against the iroh backend, over local
//! endpoint pairs (loopback, relays disabled).
//!
//! The suite spawns and times out through `switchy_async`'s selected
//! runtime, so it runs here only when that runtime is Tokio (without the
//! `simulator` feature); iroh runs only on Tokio.

use async_trait::async_trait;

use super::IrohEndpoint;
use super::test_utils::bind_local_pair;
use crate::conformance::{self, Harness};

/// Two local iroh endpoints that reach each other over loopback.
struct LocalPair;

#[async_trait]
impl Harness for LocalPair {
    type Endpoint = IrohEndpoint;

    async fn pair(&self) -> (IrohEndpoint, IrohEndpoint) {
        bind_local_pair(Vec::new())
            .await
            .expect("bind two local iroh endpoints")
    }
}

macro_rules! conformance_tests {
    ($($test:ident),* $(,)?) => {
        $(
            #[test_log::test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
            async fn $test() {
                conformance::$test(&LocalPair).await;
            }
        )*
    };
}

conformance_tests!(
    connect_and_accept,
    wrong_protocol_is_refused,
    wrong_peer_id_is_refused,
    bidirectional_round_trip,
    large_transfer,
    many_concurrent_streams,
    reset_and_stop_codes,
    stopped_outlives_its_stream,
    close_reaches_the_peer,
    endpoint_close_ends_accept,
    routes_are_reported,
    datagrams,
    dial_and_accept_are_observable,
    refused_protocol_is_observable,
    close_is_observable,
    routes_are_observable,
    history_outlives_the_connection,
    subscribe_and_replay,
    abandoned_dial_and_accept_are_observable,
    refusal_reason_is_observable,
    dial_tags_are_observable,
);
