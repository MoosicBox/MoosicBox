//! `quinn-proto` as a backend, and `noq-proto`, which began as a copy of it and is used the same
//! way but for a few signatures.

/// Define the backend `$name` over the crate `$proto`. What differs is given as closures.
macro_rules! adapter {
    (
        $(#[$doc:meta])*
        $name:ident, $proto:ident,
        endpoint: $endpoint:expr,
        handle: $handle:expr,
        transmit: $transmit:expr,
        remote: $remote:expr,
        stats: $stats:expr $(,)?
    ) => {
        use std::collections::{BTreeMap, BTreeSet, VecDeque};
        use std::net::SocketAddr;
        use std::sync::Arc;
        use std::time::Instant;

        use bytes::{Bytes, BytesMut};
        use $proto::{
            ConnectionError, ConnectionHandle, DatagramEvent, Dir, StreamId, VarInt,
            crypto::rustls::{HandshakeData, QuicClientConfig, QuicServerConfig},
        };
        use switchy_quic_wire::error::Code;

        use crate::EndpointConfig;
        use crate::core::{
            Closed, Config, Core, Direction, Event, Id, ReadError, Stats, StreamEvent, WriteError,
        };

        struct Connection {
            inner: $proto::Connection,
            handle: ConnectionHandle,
            events: VecDeque<Event>,
            /// How streams ended whose last bytes were read, until that is asked for: they are
            /// gone from `inner`.
            ends: BTreeMap<u64, Result<(), ReadError>>,
            is_connected: bool,
            is_closed: bool,
        }

        $(#[$doc])*
        pub struct $name {
            endpoint: $proto::Endpoint,
            client: Option<$proto::ClientConfig>,
            max_connections: usize,
            max_unvalidated: usize,
            connections: BTreeMap<Id, Connection>,
            by_handle: BTreeMap<usize, Id>,
            next: u64,
            timers: BTreeSet<(Instant, Id)>,
            timer_of: BTreeMap<Id, Instant>,
            ready: BTreeSet<Id>,
            eventful: BTreeSet<Id>,
            replies: Vec<(SocketAddr, Vec<u8>)>,
        }

        fn varint(value: u64) -> VarInt {
            VarInt::from_u64(value).unwrap_or(VarInt::MAX)
        }

        fn stream_id(stream: u64) -> StreamId {
            StreamId::from(varint(stream))
        }

        const fn dir(direction: Direction) -> Dir {
            match direction {
                Direction::Both => Dir::Bi,
                Direction::One => Dir::Uni,
            }
        }

        const fn direction(dir: Dir) -> Direction {
            match dir {
                Dir::Bi => Direction::Both,
                Dir::Uni => Direction::One,
            }
        }

        fn number(id: StreamId) -> u64 {
            VarInt::from(id).into_inner()
        }

        fn transport(config: &Config) -> $proto::TransportConfig {
            let mut transport = $proto::TransportConfig::default();
            let idle = (!config.max_idle.is_zero())
                .then(|| $proto::IdleTimeout::try_from(config.max_idle).ok())
                .flatten();
            transport
                .max_idle_timeout(idle)
                .keep_alive_interval(config.keep_alive)
                .receive_window(varint(config.receive_window))
                .stream_receive_window(varint(config.stream_receive_window))
                .send_window(config.send_window)
                .max_concurrent_bidi_streams(varint(config.max_streams_both))
                .max_concurrent_uni_streams(varint(config.max_streams_one))
                .datagram_receive_buffer_size(None)
                .initial_rtt(config.initial_rtt)
                .initial_mtu(1200);
            let most = u16::try_from(config.max_datagram).unwrap_or(1452);
            transport.mtu_discovery_config((most > 1200).then(|| {
                let mut discovery = $proto::MtuDiscoveryConfig::default();
                discovery.upper_bound(most);
                discovery
            }));
            transport
        }

        fn closed(error: ConnectionError) -> Closed {
            match error {
                ConnectionError::VersionMismatch => Closed::Version,
                ConnectionError::TransportError(error) => Closed::Failed {
                    code: Code::from_number(u64::from(error.code)),
                    reason: error.reason,
                },
                ConnectionError::ConnectionClosed(close) => Closed::Refused {
                    code: u64::from(close.error_code),
                    reason: close.reason.to_vec(),
                },
                ConnectionError::ApplicationClosed(close) => Closed::ByPeer {
                    code: close.error_code.into_inner(),
                    reason: close.reason.to_vec(),
                },
                ConnectionError::Reset => Closed::Reset,
                ConnectionError::TimedOut => Closed::TimedOut,
                ConnectionError::LocallyClosed => Closed::Here,
                other => Closed::Failed {
                    code: Code::Internal,
                    reason: other.to_string(),
                },
            }
        }

        fn translate(event: $proto::Event) -> Option<Event> {
            use $proto::StreamEvent as From;
            Some(match event {
                $proto::Event::Connected => Event::Connected,
                $proto::Event::ConnectionLost { reason } => Event::Closed(closed(reason)),
                $proto::Event::Stream(event) => Event::Stream(match event {
                    From::Opened { dir } => StreamEvent::Opened(direction(dir)),
                    From::Readable { id } => StreamEvent::Readable(number(id)),
                    From::Writable { id } => StreamEvent::Writable(number(id)),
                    From::Finished { id } => StreamEvent::Delivered(number(id)),
                    From::Stopped { id, error_code } => {
                        StreamEvent::Stopped(number(id), error_code.into_inner())
                    }
                    From::Available { dir } => StreamEvent::MayOpen(direction(dir)),
                }),
                _ => return None,
            })
        }

        impl $name {
            /// The connections of a socket.
            ///
            /// # Errors
            ///
            /// * If a TLS configuration is not fit for QUIC
            pub fn new(config: &EndpointConfig) -> Result<Self, String> {
                let shared = Arc::new(transport(&config.transport));
                let client = config
                    .client
                    .clone()
                    .map(|client| {
                        let crypto = QuicClientConfig::try_from(client)
                            .map_err(|error| error.to_string())?;
                        let mut client = $proto::ClientConfig::new(Arc::new(crypto));
                        client.transport_config(shared.clone());
                        Ok::<_, String>(client)
                    })
                    .transpose()?;
                let server = config
                    .server
                    .clone()
                    .map(|server| {
                        let crypto = QuicServerConfig::try_from(server)
                            .map_err(|error| error.to_string())?;
                        let mut server =
                            $proto::ServerConfig::with_crypto(Arc::new(crypto));
                        server.transport_config(shared.clone()).migration(false);
                        Ok::<_, String>(Arc::new(server))
                    })
                    .transpose()?;
                let config_of_endpoint = Arc::new($proto::EndpointConfig::default());
                Ok(Self {
                    endpoint: $endpoint(config_of_endpoint, server),
                    client,
                    max_connections: config.max_connections,
                    max_unvalidated: config.max_unvalidated,
                    connections: BTreeMap::new(),
                    by_handle: BTreeMap::new(),
                    next: 0,
                    timers: BTreeSet::new(),
                    timer_of: BTreeMap::new(),
                    ready: BTreeSet::new(),
                    eventful: BTreeSet::new(),
                    replies: Vec::new(),
                })
            }

            fn add(&mut self, handle: ConnectionHandle, inner: $proto::Connection) -> Id {
                let id = Id(self.next);
                self.next += 1;
                self.by_handle.insert(handle.0, id);
                self.connections.insert(
                    id,
                    Connection {
                        inner,
                        handle,
                        events: VecDeque::new(),
                        ends: BTreeMap::new(),
                        is_connected: false,
                        is_closed: false,
                    },
                );
                self.settle(id);
                id
            }

            /// Pass on what a connection and the endpoint have to tell each other.
            fn settle(&mut self, id: Id) {
                let Some(connection) = self.connections.get_mut(&id) else {
                    return;
                };
                while let Some(event) = connection.inner.poll_endpoint_events() {
                    if let Some(answer) = self.endpoint.handle_event(connection.handle, event) {
                        connection.inner.handle_event(answer);
                    }
                }
                while let Some(event) = connection.inner.poll() {
                    let Some(event) = translate(event) else {
                        continue;
                    };
                    if connection.is_closed {
                        continue;
                    }
                    connection.is_connected |= event == Event::Connected;
                    if matches!(event, Event::Closed(_)) {
                        connection.is_closed = true;
                        connection.events.clear();
                    }
                    connection.events.push_back(event);
                }
                self.ready.insert(id);
                self.eventful.insert(id);
                self.set_timer(id);
            }

            fn set_timer(&mut self, id: Id) {
                let connection = self.connections.get_mut(&id);
                let next = connection.and_then(|connection| connection.inner.poll_timeout());
                if self.timer_of.get(&id).copied() == next {
                    return;
                }
                if let Some(old) = self.timer_of.remove(&id) {
                    self.timers.remove(&(old, id));
                }
                if let Some(next) = next {
                    self.timer_of.insert(id, next);
                    self.timers.insert((next, id));
                }
            }

            fn alive(&mut self, id: Id) -> Option<&mut $proto::Connection> {
                self.connections
                    .get_mut(&id)
                    .filter(|connection| !connection.is_closed)
                    .map(|connection| &mut connection.inner)
            }

            fn handshakes(&self) -> usize {
                self.connections
                    .values()
                    .filter(|it| !it.is_connected && !it.is_closed)
                    .count()
            }

            fn reply(&mut self, to: SocketAddr, size: usize, bytes: &[u8]) {
                if self.replies.len() < 64 {
                    self.replies.push((to, bytes[..size].to_vec()));
                }
            }

            fn begin(&mut self, now: Instant, incoming: $proto::Incoming) {
                let from = incoming.remote_address();
                let mut buffer = Vec::new();
                if self.connections.len() >= self.max_connections {
                    self.endpoint.ignore(incoming);
                    return;
                }
                if self.handshakes() >= self.max_unvalidated && incoming.may_retry() {
                    if let Ok(transmit) = self.endpoint.retry(incoming, &mut buffer) {
                        self.reply(from, transmit.size, &buffer);
                    }
                    return;
                }
                match self.endpoint.accept(incoming, now, &mut buffer, None) {
                    Ok((handle, inner)) => {
                        self.add(handle, inner);
                    }
                    Err(error) => {
                        if let Some(transmit) = &error.response {
                            self.reply(from, transmit.size, &buffer);
                        }
                    }
                }
            }
        }

        impl Core for $name {
            fn connect(
                &mut self,
                now: Instant,
                remote: SocketAddr,
                name: &str,
            ) -> Result<Id, String> {
                let client = self.client.clone().ok_or(crate::NO_CLIENT)?;
                let (handle, inner) = self
                    .endpoint
                    .connect(now, client, remote, name)
                    .map_err(|error| error.to_string())?;
                Ok(self.add(handle, inner))
            }

            fn stop_accepting(&mut self) {
                self.endpoint.set_server_config(None);
            }

            fn receive(&mut self, now: Instant, from: SocketAddr, datagram: &mut [u8]) {
                let mut buffer = Vec::new();
                let bytes = BytesMut::from(&*datagram);
                let event = $handle(&mut self.endpoint, now, from, bytes, &mut buffer);
                match event {
                    Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                        if let Some(id) = self.by_handle.get(&handle.0).copied() {
                            if let Some(connection) = self.connections.get_mut(&id) {
                                connection.inner.handle_event(event);
                            }
                            self.settle(id);
                        }
                    }
                    Some(DatagramEvent::NewConnection(incoming)) => self.begin(now, incoming),
                    Some(DatagramEvent::Response(transmit)) => {
                        self.reply(transmit.destination, transmit.size, &buffer);
                    }
                    None => {}
                }
            }

            fn transmit(&mut self, now: Instant, out: &mut Vec<u8>) -> Option<SocketAddr> {
                out.clear();
                if let Some((to, datagram)) = self.replies.pop() {
                    out.extend_from_slice(&datagram);
                    return Some(to);
                }
                while let Some(id) = self.ready.first().copied() {
                    if let Some(connection) = self.connections.get_mut(&id) {
                        let transmit = $transmit(&mut connection.inner, now, out);
                        self.set_timer(id);
                        if let Some(transmit) = transmit {
                            out.truncate(transmit.size);
                            return Some(transmit.destination);
                        }
                    }
                    self.ready.remove(&id);
                }
                None
            }

            fn timeout(&self) -> Option<Instant> {
                self.timers.first().map(|(time, _)| *time)
            }

            fn on_timeout(&mut self, now: Instant) {
                while let Some((time, id)) = self.timers.first().copied()
                    && time <= now
                {
                    self.timers.remove(&(time, id));
                    self.timer_of.remove(&id);
                    if let Some(connection) = self.connections.get_mut(&id) {
                        connection.inner.handle_timeout(now);
                    }
                    self.settle(id);
                }
            }

            fn event(&mut self) -> Option<(Id, Event)> {
                while let Some(id) = self.eventful.first().copied() {
                    if let Some(connection) = self.connections.get_mut(&id) {
                        if let Some(event) = connection.events.pop_front() {
                            return Some((id, event));
                        }
                        if connection.inner.is_drained() {
                            self.by_handle.remove(&connection.handle.0);
                            self.connections.remove(&id);
                            self.set_timer(id);
                        }
                    }
                    self.eventful.remove(&id);
                }
                None
            }

            fn is_empty(&self) -> bool {
                self.connections.is_empty()
            }

            fn open(&mut self, id: Id, direction: Direction) -> Option<u64> {
                let stream = self.alive(id)?.streams().open(dir(direction))?;
                Some(number(stream))
            }

            fn accept(&mut self, id: Id, direction: Direction) -> Option<u64> {
                let stream = self.alive(id)?.streams().accept(dir(direction))?;
                self.settle(id);
                Some(number(stream))
            }

            fn write(&mut self, id: Id, stream: u64, bytes: &[u8]) -> Result<usize, WriteError> {
                let connection = self.alive(id).ok_or(WriteError::Closed)?;
                let written = connection
                    .send_stream(stream_id(stream))
                    .write(bytes)
                    .map_err(|error| match error {
                        $proto::WriteError::Blocked => WriteError::Blocked,
                        $proto::WriteError::Stopped(code) => {
                            WriteError::Stopped(code.into_inner())
                        }
                        $proto::WriteError::ClosedStream => WriteError::Closed,
                    });
                self.settle(id);
                written
            }

            fn finish(&mut self, id: Id, stream: u64) -> Result<(), WriteError> {
                let connection = self.alive(id).ok_or(WriteError::Closed)?;
                let finished = connection
                    .send_stream(stream_id(stream))
                    .finish()
                    .map_err(|error| match error {
                        $proto::FinishError::Stopped(code) => {
                            WriteError::Stopped(code.into_inner())
                        }
                        $proto::FinishError::ClosedStream => WriteError::Closed,
                    });
                self.settle(id);
                finished
            }

            fn reset(&mut self, id: Id, stream: u64, code: u64) -> Result<(), WriteError> {
                let connection = self.alive(id).ok_or(WriteError::Closed)?;
                let reset = connection
                    .send_stream(stream_id(stream))
                    .reset(varint(code))
                    .map_err(|_| WriteError::Closed);
                self.settle(id);
                reset
            }

            fn read(
                &mut self,
                id: Id,
                stream: u64,
                out: &mut [u8],
            ) -> Result<usize, ReadError> {
                let connection = self
                    .connections
                    .get_mut(&id)
                    .filter(|connection| !connection.is_closed)
                    .ok_or(ReadError::Closed)?;
                if let Some(end) = connection.ends.remove(&stream) {
                    return end.map(|()| 0);
                }
                let mut receive = connection.inner.recv_stream(stream_id(stream));
                let mut chunks = receive.read(true).map_err(|_| ReadError::Closed)?;
                let mut read = 0;
                let mut result = Ok(());
                while read < out.len() {
                    let end = match chunks.next(out.len() - read) {
                        Ok(Some(chunk)) => {
                            out[read..][..chunk.bytes.len()].copy_from_slice(&chunk.bytes);
                            read += chunk.bytes.len();
                            continue;
                        }
                        Ok(None) => Ok(()),
                        Err($proto::ReadError::Blocked) => Err(ReadError::Blocked),
                        Err($proto::ReadError::Reset(code)) => {
                            Err(ReadError::Reset(code.into_inner()))
                        }
                    };
                    if read == 0 {
                        result = end;
                    } else if end != Err(ReadError::Blocked) {
                        // (What was read comes first.)
                        connection.ends.insert(stream, end);
                    }
                    break;
                }
                let _ = chunks.finalize();
                self.settle(id);
                result.map(|()| read)
            }

            fn stop(&mut self, id: Id, stream: u64, code: u64) -> Result<(), ReadError> {
                let connection = self.connections.get_mut(&id).ok_or(ReadError::Closed)?;
                if connection.ends.remove(&stream).is_some() {
                    return Ok(());
                }
                let connection = self.alive(id).ok_or(ReadError::Closed)?;
                let stopped = connection
                    .recv_stream(stream_id(stream))
                    .stop(varint(code))
                    .map_err(|_| ReadError::Closed);
                self.settle(id);
                stopped
            }

            fn close(&mut self, now: Instant, id: Id, code: u64, reason: &[u8]) {
                let Some(connection) = self.connections.get_mut(&id) else {
                    return;
                };
                if connection.is_closed {
                    return;
                }
                let reason = Bytes::copy_from_slice(&reason[..reason.len().min(256)]);
                connection.inner.close(now, varint(code), reason);
                connection.is_closed = true;
                connection.events.clear();
                connection.events.push_back(Event::Closed(Closed::Here));
                self.settle(id);
            }

            fn remote(&self, id: Id) -> Option<SocketAddr> {
                let connection = self.connections.get(&id)?;
                $remote(&connection.inner)
            }

            fn protocol(&self, id: Id) -> Option<Vec<u8>> {
                self.handshake(id)?.protocol
            }

            fn server_name(&self, id: Id) -> Option<String> {
                self.handshake(id)?.server_name
            }

            fn certificates(&self, id: Id) -> Vec<Vec<u8>> {
                self.connections
                    .get(&id)
                    .and_then(|connection| connection.inner.crypto_session().peer_identity())
                    .and_then(|identity| {
                        identity
                            .downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
                            .ok()
                    })
                    .map_or_else(Vec::new, |certificates| {
                        certificates.iter().map(|it| it.to_vec()).collect()
                    })
            }

            fn stats(&mut self, id: Id) -> Option<Stats> {
                let inner = &mut self.connections.get_mut(&id)?.inner;
                Some($stats(inner))
            }
        }

        impl $name {
            fn handshake(&self, id: Id) -> Option<HandshakeData> {
                let session = self.connections.get(&id)?.inner.crypto_session();
                Some(*session.handshake_data()?.downcast().ok()?)
            }
        }
    };
}
pub(crate) use adapter;
