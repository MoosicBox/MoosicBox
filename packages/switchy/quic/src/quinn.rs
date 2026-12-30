//! The backend of `quinn-proto`.

crate::adapter::adapter! {
    /// The protocol by `quinn-proto`.
    Quinn, quinn_proto,
    endpoint: |config, server| quinn_proto::Endpoint::new(config, server, true, None),
    handle: |endpoint: &mut quinn_proto::Endpoint, now, from, bytes, buffer| {
        endpoint.handle(now, from, None, None, bytes, buffer)
    },
    transmit: |connection: &mut quinn_proto::Connection, now, out| {
        connection.poll_transmit(now, 1, out)
    },
    remote: |connection: &quinn_proto::Connection| Some(connection.remote_address()),
    stats: |connection: &mut quinn_proto::Connection| {
        let stats = connection.stats();
        Stats {
            rtt: stats.path.rtt,
            window: stats.path.cwnd,
            datagram: stats.path.current_mtu.into(),
            sent: stats.path.sent_packets,
            lost: stats.path.lost_packets,
            received: stats.udp_rx.datagrams,
        }
    },
}
