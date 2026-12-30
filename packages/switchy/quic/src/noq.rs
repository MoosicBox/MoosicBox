//! The backend of `noq-proto`.

use std::num::NonZeroUsize;

use noq_proto::{FourTuple, PathId};

crate::adapter::adapter! {
    /// The protocol by `noq-proto`.
    Noq, noq_proto,
    endpoint: |config, server| noq_proto::Endpoint::new(config, server, true),
    handle: |endpoint: &mut noq_proto::Endpoint, now, from, bytes, buffer| {
        endpoint.handle(now, FourTuple::new(from, None), None, bytes, buffer)
    },
    transmit: |connection: &mut noq_proto::Connection, now, out| {
        connection.poll_transmit(now, NonZeroUsize::MIN, out)
    },
    remote: |connection: &noq_proto::Connection| {
        connection.network_path(PathId::ZERO).ok().map(|path| path.remote())
    },
    stats: |connection: &mut noq_proto::Connection| {
        let all = connection.stats();
        let path = connection.path_stats(PathId::ZERO).unwrap_or_default();
        Stats {
            rtt: path.rtt,
            window: path.cwnd,
            datagram: connection.current_mtu().into(),
            sent: all.sent_packets,
            lost: all.lost_packets,
            received: all.udp_rx.datagrams,
        }
    },
}
