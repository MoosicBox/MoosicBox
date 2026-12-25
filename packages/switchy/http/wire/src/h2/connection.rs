//! The HTTP/2 connection: preface, settings, stream states, flow control and header
//! blocks (RFC 9113 sections 3-6 and 8.1).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{
    ErrorCode,
    fields::{check_request, check_response, check_trailers},
    frame::{
        self, DEFAULT_MAX_FRAME_SIZE, Frame, FrameError, MAX_MAX_FRAME_SIZE, MAX_WINDOW, PREFACE,
        Setting,
    },
    hpack::{Decoder, Encoder, Field},
};

/// The default initial window (RFC 9113 section 6.9.2).
const DEFAULT_WINDOW: u32 = 65_535;
/// How many streams we reset are remembered, so late frames on them are ignored.
const MAX_RESET_MEMORY: usize = 1024;
/// The most `CONTINUATION` frames one header block may use.
const MAX_CONTINUATIONS: usize = 512;

/// Which end of the connection this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Opens odd-numbered streams and sends the preface.
    Client,
    /// Accepts streams and expects the preface.
    Server,
}

/// Local settings and limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// `SETTINGS_HEADER_TABLE_SIZE`: the HPACK table the peer may use for us.
    pub header_table_size: u32,
    /// `SETTINGS_MAX_CONCURRENT_STREAMS`: how many streams the peer may open.
    pub max_concurrent_streams: Option<u32>,
    /// `SETTINGS_INITIAL_WINDOW_SIZE`: each stream's receive window.
    pub initial_window_size: u32,
    /// The connection's receive window, raised from 65,535 by a `WINDOW_UPDATE` after
    /// the preface.
    pub connection_window_size: u32,
    /// `SETTINGS_MAX_FRAME_SIZE`: the largest frame payload accepted.
    pub max_frame_size: u32,
    /// `SETTINGS_MAX_HEADER_LIST_SIZE`: the largest header list accepted.
    pub max_header_list_size: u32,
}

impl Config {
    /// Defaults for a client: a 4 KiB HPACK table, 1 MiB stream windows, a 4 MiB
    /// connection window, 16 KiB frames and 256 KiB header lists.
    pub const CLIENT: Self = Self {
        header_table_size: 4096,
        max_concurrent_streams: None,
        initial_window_size: 1 << 20,
        connection_window_size: 4 << 20,
        max_frame_size: DEFAULT_MAX_FRAME_SIZE,
        max_header_list_size: 256 * 1024,
    };

    /// Defaults for a server: as [`Config::CLIENT`], with at most 100 concurrent
    /// streams.
    pub const SERVER: Self = Self {
        max_concurrent_streams: Some(100),
        ..Self::CLIENT
    };
}

/// What the peer told us in its `SETTINGS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerSettings {
    /// `SETTINGS_HEADER_TABLE_SIZE`.
    pub header_table_size: u32,
    /// `SETTINGS_ENABLE_PUSH`.
    pub enable_push: bool,
    /// `SETTINGS_MAX_CONCURRENT_STREAMS` (unlimited when absent).
    pub max_concurrent_streams: Option<u32>,
    /// `SETTINGS_INITIAL_WINDOW_SIZE`.
    pub initial_window_size: u32,
    /// `SETTINGS_MAX_FRAME_SIZE`.
    pub max_frame_size: u32,
    /// `SETTINGS_MAX_HEADER_LIST_SIZE` (unlimited when absent).
    pub max_header_list_size: Option<u32>,
    /// `SETTINGS_ENABLE_CONNECT_PROTOCOL` (RFC 8441).
    pub enable_connect_protocol: bool,
}

impl Default for PeerSettings {
    fn default() -> Self {
        Self {
            header_table_size: 4096,
            enable_push: true,
            max_concurrent_streams: None,
            initial_window_size: DEFAULT_WINDOW,
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            max_header_list_size: None,
            enable_connect_protocol: false,
        }
    }
}

/// Something the peer did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The peer's `SETTINGS` arrived and were applied. The first one means the
    /// connection is established.
    Settings,
    /// The peer acknowledged our `SETTINGS`.
    SettingsAcked,
    /// A header block: a request (server), a response or informational response
    /// (client), or trailers (when the stream already had its final headers). The fields
    /// have been validated.
    Headers {
        /// The stream.
        stream: u32,
        /// The fields, pseudo-headers first.
        fields: Vec<Field>,
        /// The peer will send nothing more on the stream.
        end_stream: bool,
    },
    /// Body data. Hand the bytes back with [`Connection::release_capacity`] once they
    /// are consumed, or the stream's window closes.
    Data {
        /// The stream.
        stream: u32,
        /// The data.
        data: Vec<u8>,
        /// The peer will send nothing more on the stream.
        end_stream: bool,
    },
    /// A stream ended abnormally: reset by the peer (`remote`), by us after a stream
    /// error, or refused by a `GOAWAY` (`REFUSED_STREAM`, safe to retry).
    StreamReset {
        /// The stream.
        stream: u32,
        /// Why.
        code: ErrorCode,
        /// Whether the peer reset it.
        remote: bool,
    },
    /// The peer is closing the connection. Streams above `last_stream` that we opened
    /// were reset with `REFUSED_STREAM` events; others may finish.
    GoAway {
        /// The last of our streams the peer may process.
        last_stream: u32,
        /// Why.
        code: ErrorCode,
        /// Debug data.
        debug: Vec<u8>,
    },
    /// The peer acknowledged our `PING`.
    PingAck([u8; 8]),
    /// Send capacity grew on a stream (or the connection, stream 0).
    WindowUpdate {
        /// The stream, or 0.
        stream: u32,
    },
}

/// The connection failed; a `GOAWAY` with this code is in the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionError {
    /// The error code sent to the peer.
    pub code: ErrorCode,
    /// What happened.
    pub reason: &'static str,
}

impl std::fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HTTP/2 connection error {}: {}", self.code, self.reason)
    }
}

impl std::error::Error for ConnectionError {}

/// Why a send could not be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// The connection has failed or closed.
    Closed,
    /// A `GOAWAY` was sent or received; no new streams.
    GoingAway,
    /// The peer's `SETTINGS_MAX_CONCURRENT_STREAMS` is reached.
    StreamLimit,
    /// Stream identifiers are used up; open a new connection.
    StreamIdsExhausted,
    /// The stream is not open, or this side of it is closed.
    StreamClosed,
    /// The operation does not belong to this role (a server opening a request).
    WrongRole,
    /// The fields are not a valid message.
    Malformed(&'static str),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => f.write_str("connection closed"),
            Self::GoingAway => f.write_str("connection going away"),
            Self::StreamLimit => f.write_str("concurrent stream limit reached"),
            Self::StreamIdsExhausted => f.write_str("stream identifiers exhausted"),
            Self::StreamClosed => f.write_str("stream closed"),
            Self::WrongRole => f.write_str("not allowed for this role"),
            Self::Malformed(reason) => write!(f, "malformed message: {reason}"),
        }
    }
}

impl std::error::Error for SendError {}

/// A stream's state (RFC 9113 section 5.1). Streams in neither map nor reserved states
/// are idle or closed; push is disabled, so the reserved states never occur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamState {
    /// Both sides may send.
    Open,
    /// We sent `END_STREAM`.
    HalfClosedLocal,
    /// The peer sent `END_STREAM`.
    HalfClosedRemote,
    /// Not open (never opened, finished, or reset).
    Closed,
}

// Independent per-stream protocol flags, not a mode that an enum would express better.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
struct Stream {
    local_closed: bool,
    remote_closed: bool,
    send_window: i64,
    recv_window: i64,
    /// Received and handed to the application but not yet released.
    unreleased: u32,
    /// Released but not yet announced in a `WINDOW_UPDATE`.
    unannounced: u32,
    pending: VecDeque<u8>,
    /// Send `END_STREAM` once `pending` drains (or send `trailers`).
    end_after_pending: bool,
    trailers: Option<Vec<Field>>,
    /// The final (non-1xx) response or the request has been received.
    final_headers: bool,
    /// A HEAD request (client): response bodies are empty whatever the length says.
    head_request: bool,
    content_length: Option<u64>,
    received: u64,
}

impl Stream {
    fn new(send_window: u32, recv_window: u32) -> Self {
        Self {
            local_closed: false,
            remote_closed: false,
            send_window: i64::from(send_window),
            recv_window: i64::from(recv_window),
            unreleased: 0,
            unannounced: 0,
            pending: VecDeque::new(),
            end_after_pending: false,
            trailers: None,
            final_headers: false,
            head_request: false,
            content_length: None,
            received: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct HeaderBlock {
    stream: u32,
    fragments: Vec<u8>,
    end_stream: bool,
    continuations: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Server: waiting for the 24-byte client preface.
    Preface,
    /// Waiting for the peer's first `SETTINGS`.
    Settings,
    Open,
    Closed,
}

/// One HTTP/2 connection, either role. See the [module docs](super).
#[derive(Debug, Clone)]
pub struct Connection {
    role: Role,
    config: Config,
    phase: Phase,
    input: Vec<u8>,
    output: Vec<u8>,
    events: VecDeque<Event>,
    encoder: Encoder,
    decoder: Decoder,
    peer: PeerSettings,
    /// Our `SETTINGS` frames not yet acknowledged.
    unacked_settings: usize,
    streams: BTreeMap<u32, Stream>,
    next_stream: u32,
    last_peer_stream: u32,
    send_window: i64,
    recv_window: i64,
    conn_unannounced: u32,
    block: Option<HeaderBlock>,
    goaway_received: Option<u32>,
    goaway_sent: Option<u32>,
    reset: BTreeSet<u32>,
    reset_order: VecDeque<u32>,
    /// The stream after the last one served, for round-robin data scheduling.
    cursor: u32,
}

impl Connection {
    /// A client connection: the preface, our `SETTINGS` and the connection window
    /// update are queued as output.
    #[must_use]
    pub fn client(config: Config) -> Self {
        Self::new(Role::Client, config)
    }

    /// A server connection, expecting the client preface first; our `SETTINGS` are
    /// queued as output.
    #[must_use]
    pub fn server(config: Config) -> Self {
        Self::new(Role::Server, config)
    }

    fn new(role: Role, config: Config) -> Self {
        let config = Config {
            max_frame_size: config
                .max_frame_size
                .clamp(DEFAULT_MAX_FRAME_SIZE, MAX_MAX_FRAME_SIZE),
            initial_window_size: config.initial_window_size.min(MAX_WINDOW),
            connection_window_size: config
                .connection_window_size
                .clamp(DEFAULT_WINDOW, MAX_WINDOW),
            ..config
        };
        // Until our SETTINGS are acknowledged the peer may use the default table size.
        let mut decoder = Decoder::new(4096);
        decoder.set_max_header_list_size(config.max_header_list_size as usize);
        let mut connection = Self {
            role,
            config,
            phase: match role {
                Role::Client => Phase::Settings,
                Role::Server => Phase::Preface,
            },
            input: Vec::new(),
            output: Vec::new(),
            events: VecDeque::new(),
            encoder: Encoder::new(),
            decoder,
            peer: PeerSettings::default(),
            unacked_settings: 0,
            streams: BTreeMap::new(),
            next_stream: match role {
                Role::Client => 1,
                Role::Server => 2,
            },
            last_peer_stream: 0,
            send_window: i64::from(DEFAULT_WINDOW),
            recv_window: i64::from(config.connection_window_size),
            conn_unannounced: 0,
            block: None,
            goaway_received: None,
            goaway_sent: None,
            reset: BTreeSet::new(),
            reset_order: VecDeque::new(),
            cursor: 0,
        };
        if role == Role::Client {
            connection.output.extend_from_slice(PREFACE);
        }
        let mut settings = Vec::new();
        if config.header_table_size != 4096 {
            settings.push(Setting::HeaderTableSize(config.header_table_size));
        }
        if role == Role::Client {
            settings.push(Setting::EnablePush(0));
        }
        if let Some(max) = config.max_concurrent_streams {
            settings.push(Setting::MaxConcurrentStreams(max));
        }
        if config.initial_window_size != DEFAULT_WINDOW {
            settings.push(Setting::InitialWindowSize(config.initial_window_size));
        }
        if config.max_frame_size != DEFAULT_MAX_FRAME_SIZE {
            settings.push(Setting::MaxFrameSize(config.max_frame_size));
        }
        settings.push(Setting::MaxHeaderListSize(config.max_header_list_size));
        connection.write(&Frame::Settings {
            ack: false,
            settings,
        });
        connection.unacked_settings = 1;
        if config.connection_window_size > DEFAULT_WINDOW {
            connection.write(&Frame::WindowUpdate {
                stream: 0,
                increment: config.connection_window_size - DEFAULT_WINDOW,
            });
        }
        connection
    }

    /// This connection's role.
    #[must_use]
    pub const fn role(&self) -> Role {
        self.role
    }

    /// The peer's settings as last received.
    #[must_use]
    pub const fn peer_settings(&self) -> &PeerSettings {
        &self.peer
    }

    /// Whether the peer's first `SETTINGS` has arrived.
    #[must_use]
    pub fn is_established(&self) -> bool {
        self.phase == Phase::Open
    }

    /// Whether the connection has failed or both sides have sent `GOAWAY` and no
    /// streams remain.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.phase == Phase::Closed
            || ((self.goaway_received.is_some() || self.goaway_sent.is_some())
                && self.streams.is_empty())
    }

    /// Whether a new stream can be opened now.
    #[must_use]
    pub fn can_open_stream(&self) -> bool {
        self.phase != Phase::Closed
            && self.goaway_received.is_none()
            && self.goaway_sent.is_none()
            && self.next_stream <= MAX_WINDOW
            && self
                .peer
                .max_concurrent_streams
                .is_none_or(|max| self.local_streams() < max as usize)
    }

    /// How many streams are open (in any open or half-closed state).
    #[must_use]
    pub const fn active_streams(&self) -> usize {
        self.streams.len()
    }

    fn local_streams(&self) -> usize {
        let parity = u32::from(self.role == Role::Client);
        self.streams.keys().filter(|id| *id % 2 == parity).count()
    }

    fn peer_streams(&self) -> usize {
        self.streams.len() - self.local_streams()
    }

    /// The state of a stream.
    #[must_use]
    pub fn stream_state(&self, stream: u32) -> StreamState {
        match self.streams.get(&stream) {
            None => StreamState::Closed,
            Some(s) if s.local_closed => StreamState::HalfClosedLocal,
            Some(s) if s.remote_closed => StreamState::HalfClosedRemote,
            Some(_) => StreamState::Open,
        }
    }

    /// Bytes queued on a stream waiting for flow-control window.
    #[must_use]
    pub fn pending_send(&self, stream: u32) -> usize {
        self.streams.get(&stream).map_or(0, |s| s.pending.len())
    }

    /// The next event, if any.
    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Bytes to write to the transport, emptying the output.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// Whether there are bytes to write.
    #[must_use]
    pub const fn has_output(&self) -> bool {
        !self.output.is_empty()
    }

    fn write(&mut self, frame: &Frame) {
        frame.encode(&mut self.output);
    }

    // ---- sending ----

    /// Open a stream with a request (client only). With `end_stream` the request has no
    /// body; otherwise send it with [`Connection::send_data`].
    ///
    /// # Errors
    ///
    /// * [`SendError::WrongRole`] on a server
    /// * [`SendError::Malformed`] if `fields` are not a valid request
    /// * [`SendError::Closed`], [`SendError::GoingAway`], [`SendError::StreamLimit`] or
    ///   [`SendError::StreamIdsExhausted`] if no stream can be opened
    pub fn send_request(&mut self, fields: &[Field], end_stream: bool) -> Result<u32, SendError> {
        if self.role != Role::Client {
            return Err(SendError::WrongRole);
        }
        check_request(fields).map_err(SendError::Malformed)?;
        if self.phase == Phase::Closed {
            return Err(SendError::Closed);
        }
        if self.goaway_received.is_some() || self.goaway_sent.is_some() {
            return Err(SendError::GoingAway);
        }
        if self.next_stream > MAX_WINDOW {
            return Err(SendError::StreamIdsExhausted);
        }
        if !self.can_open_stream() {
            return Err(SendError::StreamLimit);
        }
        let id = self.next_stream;
        self.next_stream += 2;
        let mut stream = Stream::new(
            self.peer.initial_window_size,
            self.config.initial_window_size,
        );
        stream.head_request = fields
            .iter()
            .any(|f| f.name == b":method" && f.value == b"HEAD");
        stream.local_closed = end_stream;
        self.streams.insert(id, stream);
        self.write_headers(id, fields, end_stream);
        Ok(id)
    }

    /// Send a response's header block on a stream the peer opened (server only), or an
    /// informational (1xx) response before it.
    ///
    /// # Errors
    ///
    /// * [`SendError::WrongRole`] on a client
    /// * [`SendError::Malformed`] if `fields` are not a valid response
    /// * [`SendError::StreamClosed`] if the stream is not open for sending
    pub fn send_response(
        &mut self,
        stream: u32,
        fields: &[Field],
        end_stream: bool,
    ) -> Result<(), SendError> {
        if self.role != Role::Server {
            return Err(SendError::WrongRole);
        }
        let status = check_response(fields).map_err(SendError::Malformed)?;
        if status < 200 && end_stream {
            return Err(SendError::Malformed(
                "informational response ending the stream",
            ));
        }
        self.send_block(stream, fields, end_stream)
    }

    /// Send trailers, ending the stream after any queued data.
    ///
    /// # Errors
    ///
    /// * [`SendError::Malformed`] if `fields` contain pseudo-headers
    /// * [`SendError::StreamClosed`] if the stream is not open for sending
    pub fn send_trailers(&mut self, stream: u32, fields: Vec<Field>) -> Result<(), SendError> {
        check_trailers(&fields).map_err(SendError::Malformed)?;
        let state = self
            .streams
            .get_mut(&stream)
            .ok_or(SendError::StreamClosed)?;
        if state.local_closed || state.end_after_pending {
            return Err(SendError::StreamClosed);
        }
        state.end_after_pending = true;
        state.trailers = Some(fields);
        self.flush();
        Ok(())
    }

    fn send_block(
        &mut self,
        stream: u32,
        fields: &[Field],
        end_stream: bool,
    ) -> Result<(), SendError> {
        if self.phase == Phase::Closed {
            return Err(SendError::Closed);
        }
        let state = self
            .streams
            .get_mut(&stream)
            .ok_or(SendError::StreamClosed)?;
        if state.local_closed || state.end_after_pending {
            return Err(SendError::StreamClosed);
        }
        if end_stream {
            state.local_closed = true;
        }
        self.write_headers(stream, fields, end_stream);
        if end_stream {
            self.close_if_done(stream);
        }
        Ok(())
    }

    /// Encode a header block and write it as `HEADERS` plus `CONTINUATION`s within the
    /// peer's frame size.
    fn write_headers(&mut self, stream: u32, fields: &[Field], end_stream: bool) {
        let mut block = Vec::new();
        self.encoder.encode(fields, &mut block);
        let max = self.peer.max_frame_size as usize;
        let mut chunks = block.chunks(max.max(1));
        let first = chunks.next().unwrap_or_default().to_vec();
        let rest: Vec<&[u8]> = chunks.collect();
        self.write(&Frame::Headers {
            stream,
            fragment: first,
            end_stream,
            end_headers: rest.is_empty(),
            priority: None,
        });
        let count = rest.len();
        for (index, chunk) in rest.into_iter().enumerate() {
            frame::Frame::Continuation {
                stream,
                fragment: chunk.to_vec(),
                end_headers: index + 1 == count,
            }
            .encode(&mut self.output);
        }
    }

    /// Queue body data on a stream; it is written as flow control allows (check
    /// [`Connection::pending_send`] for backpressure). With `end_stream` the stream's
    /// sending side closes once the data is out.
    ///
    /// # Errors
    ///
    /// * [`SendError::StreamClosed`] if the stream is not open for sending
    /// * [`SendError::Closed`] if the connection failed
    pub fn send_data(
        &mut self,
        stream: u32,
        data: &[u8],
        end_stream: bool,
    ) -> Result<(), SendError> {
        if self.phase == Phase::Closed {
            return Err(SendError::Closed);
        }
        let state = self
            .streams
            .get_mut(&stream)
            .ok_or(SendError::StreamClosed)?;
        if state.local_closed || state.end_after_pending {
            return Err(SendError::StreamClosed);
        }
        state.pending.extend(data);
        state.end_after_pending = end_stream;
        self.flush();
        Ok(())
    }

    /// Write queued data while the windows allow, round-robin across streams.
    fn flush(&mut self) {
        if self.phase == Phase::Closed {
            return;
        }
        let max_frame = self.peer.max_frame_size as usize;
        loop {
            let mut progressed = false;
            let ids: Vec<u32> = self
                .streams
                .range(self.cursor..)
                .chain(self.streams.range(..self.cursor))
                .filter(|(_, s)| !s.local_closed && (!s.pending.is_empty() || s.end_after_pending))
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                let Some(stream) = self.streams.get_mut(&id) else {
                    continue;
                };
                let window = stream.send_window.min(self.send_window).max(0);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let take = stream.pending.len().min(window as usize).min(max_frame);
                if take == 0 && !stream.pending.is_empty() {
                    continue;
                }
                let data: Vec<u8> = stream.pending.drain(..take).collect();
                let taken = i64::try_from(take).unwrap_or(i64::MAX);
                stream.send_window -= taken;
                self.send_window -= taken;
                let finished = stream.pending.is_empty() && stream.end_after_pending;
                let trailers = if finished {
                    stream.trailers.take()
                } else {
                    None
                };
                let end_stream = finished && trailers.is_none();
                if finished {
                    stream.local_closed = true;
                }
                if take > 0 || end_stream {
                    self.write(&Frame::Data {
                        stream: id,
                        data,
                        end_stream,
                        flow_len: 0,
                    });
                }
                if let Some(trailers) = trailers {
                    self.write_headers(id, &trailers, true);
                }
                self.cursor = id + 1;
                progressed = true;
                if finished {
                    self.close_if_done(id);
                }
            }
            if !progressed || self.send_window <= 0 {
                break;
            }
        }
    }

    /// Hand back `len` bytes of received data on `stream` after consuming them, so the
    /// peer may send more. Unknown or closed streams are ignored.
    pub fn release_capacity(&mut self, stream: u32, len: usize) {
        let Some(state) = self.streams.get_mut(&stream) else {
            return;
        };
        let len = u32::try_from(len).unwrap_or(u32::MAX).min(state.unreleased);
        state.unreleased -= len;
        if state.remote_closed {
            return;
        }
        state.unannounced += len;
        if state.unannounced >= self.config.initial_window_size / 2 {
            let increment = state.unannounced;
            state.unannounced = 0;
            state.recv_window += i64::from(increment);
            self.write(&Frame::WindowUpdate { stream, increment });
        }
    }

    /// Credit the connection window for received bytes. The connection window is
    /// released as data arrives; each stream's window bounds what is buffered.
    fn release_connection(&mut self, len: u32) {
        self.conn_unannounced += len;
        if self.conn_unannounced >= self.config.connection_window_size / 2 {
            let increment = self.conn_unannounced;
            self.conn_unannounced = 0;
            self.recv_window += i64::from(increment);
            self.write(&Frame::WindowUpdate {
                stream: 0,
                increment,
            });
        }
    }

    /// Reset a stream with `code` (for example `CANCEL` when the response is no longer
    /// wanted). Unknown streams are ignored.
    pub fn reset(&mut self, stream: u32, code: ErrorCode) {
        if self.phase == Phase::Closed || self.streams.remove(&stream).is_none() {
            return;
        }
        self.write(&Frame::RstStream { stream, code });
        self.remember_reset(stream);
    }

    /// Send a `PING`; the answer arrives as [`Event::PingAck`].
    pub fn ping(&mut self, data: [u8; 8]) {
        if self.phase != Phase::Closed {
            self.write(&Frame::Ping { ack: false, data });
        }
    }

    /// Start a graceful shutdown: no new streams in either direction; open ones may
    /// finish.
    pub fn go_away(&mut self, code: ErrorCode, debug: &[u8]) {
        if self.phase == Phase::Closed || self.goaway_sent.is_some() {
            return;
        }
        self.goaway_sent = Some(self.last_peer_stream);
        self.write(&Frame::GoAway {
            last_stream: self.last_peer_stream,
            code,
            debug: debug.to_vec(),
        });
    }

    // ---- receiving ----

    /// Feed bytes read from the transport. Events and any frames to answer with (such
    /// as `SETTINGS` and `PING` acknowledgements and window updates) are queued.
    ///
    /// # Errors
    ///
    /// * [`ConnectionError`] for a connection error; a `GOAWAY` is queued as output and
    ///   the connection is closed
    pub fn receive(&mut self, bytes: &[u8]) -> Result<(), ConnectionError> {
        if self.phase == Phase::Closed {
            return Err(ConnectionError {
                code: ErrorCode::NoError,
                reason: "connection closed",
            });
        }
        self.input.extend_from_slice(bytes);
        let mut offset = 0;
        let result = self.process(&mut offset);
        self.input.drain(..offset);
        if let Err(error) = result {
            self.fail(error);
            return Err(error);
        }
        self.flush();
        Ok(())
    }

    fn process(&mut self, offset: &mut usize) -> Result<(), ConnectionError> {
        if self.phase == Phase::Preface {
            let available = self.input.len().min(PREFACE.len());
            if self.input[..available] != PREFACE[..available] {
                return Err(conn(ErrorCode::ProtocolError, "invalid connection preface"));
            }
            if available < PREFACE.len() {
                return Ok(());
            }
            *offset = PREFACE.len();
            self.phase = Phase::Settings;
        }
        loop {
            let parsed = frame::parse_frame(&self.input[*offset..], self.config.max_frame_size);
            let (frame, used) = match parsed {
                Ok(Some(found)) => found,
                Ok(None) => return Ok(()),
                Err(FrameError {
                    stream: Some(stream),
                    code,
                    ..
                }) => {
                    // A stream-level framing error (PRIORITY of the wrong size).
                    let header = frame::FrameHeader::parse(&self.input[*offset..]);
                    *offset += frame::HEADER_LEN + header.map_or(0, |h| h.length as usize);
                    self.stream_error(stream, code);
                    continue;
                }
                Err(error) => return Err(conn(error.code, error.reason)),
            };
            *offset += used;
            self.handle(frame)?;
            if self.phase == Phase::Closed {
                return Ok(());
            }
        }
    }

    fn fail(&mut self, error: ConnectionError) {
        if self.phase != Phase::Closed {
            self.write(&Frame::GoAway {
                last_stream: self.last_peer_stream,
                code: error.code,
                debug: error.reason.as_bytes().to_vec(),
            });
            self.phase = Phase::Closed;
        }
    }

    fn remember_reset(&mut self, stream: u32) {
        if self.reset.insert(stream) {
            self.reset_order.push_back(stream);
            if self.reset_order.len() > MAX_RESET_MEMORY
                && let Some(old) = self.reset_order.pop_front()
            {
                self.reset.remove(&old);
            }
        }
    }

    /// Reset a stream after a stream error (RFC 9113 section 5.4.2).
    fn stream_error(&mut self, stream: u32, code: ErrorCode) {
        self.streams.remove(&stream);
        self.write(&Frame::RstStream { stream, code });
        self.remember_reset(stream);
        self.events.push_back(Event::StreamReset {
            stream,
            code,
            remote: false,
        });
    }

    fn close_if_done(&mut self, stream: u32) {
        if self
            .streams
            .get(&stream)
            .is_some_and(|s| s.local_closed && s.remote_closed)
        {
            self.streams.remove(&stream);
        }
    }

    const fn is_local_id(&self, stream: u32) -> bool {
        (stream % 2 == 1) == matches!(self.role, Role::Client)
    }

    /// Whether `stream` (not currently open) has never been used.
    const fn is_idle(&self, stream: u32) -> bool {
        if self.is_local_id(stream) {
            stream >= self.next_stream
        } else {
            stream > self.last_peer_stream
        }
    }

    #[allow(clippy::too_many_lines)]
    fn handle(&mut self, frame: Frame) -> Result<(), ConnectionError> {
        if let Some(block) = &self.block {
            let same =
                matches!(&frame, Frame::Continuation { stream, .. } if *stream == block.stream);
            if !same {
                return Err(conn(
                    ErrorCode::ProtocolError,
                    "frame other than CONTINUATION inside a header block",
                ));
            }
        }
        if self.phase == Phase::Settings && !matches!(frame, Frame::Settings { ack: false, .. }) {
            return Err(conn(
                ErrorCode::ProtocolError,
                "first frame from the peer is not SETTINGS",
            ));
        }
        match frame {
            Frame::Settings { ack: true, .. } => {
                if self.unacked_settings > 0 {
                    self.unacked_settings -= 1;
                    self.decoder
                        .set_max_allowed_table_size(self.config.header_table_size as usize);
                }
                self.events.push_back(Event::SettingsAcked);
            }
            Frame::Settings {
                ack: false,
                settings,
            } => {
                self.apply_settings(&settings)?;
                self.write(&Frame::Settings {
                    ack: true,
                    settings: Vec::new(),
                });
                self.phase = Phase::Open;
                self.events.push_back(Event::Settings);
            }
            Frame::Ping { ack, data } => {
                if ack {
                    self.events.push_back(Event::PingAck(data));
                } else {
                    self.write(&Frame::Ping { ack: true, data });
                }
            }
            Frame::GoAway {
                last_stream,
                code,
                debug,
            } => {
                if let Some(previous) = self.goaway_received
                    && last_stream > previous
                {
                    return Err(conn(ErrorCode::ProtocolError, "GOAWAY raised last stream"));
                }
                self.goaway_received = Some(last_stream);
                let refused: Vec<u32> = self
                    .streams
                    .keys()
                    .copied()
                    .filter(|&id| self.is_local_id(id) && id > last_stream)
                    .collect();
                for stream in refused {
                    self.streams.remove(&stream);
                    self.events.push_back(Event::StreamReset {
                        stream,
                        code: ErrorCode::RefusedStream,
                        remote: true,
                    });
                }
                self.events.push_back(Event::GoAway {
                    last_stream,
                    code,
                    debug,
                });
            }
            Frame::WindowUpdate {
                stream: 0,
                increment,
            } => {
                if increment == 0 {
                    return Err(conn(ErrorCode::ProtocolError, "WINDOW_UPDATE of 0"));
                }
                self.send_window += i64::from(increment);
                if self.send_window > i64::from(MAX_WINDOW) {
                    return Err(conn(
                        ErrorCode::FlowControlError,
                        "connection window overflow",
                    ));
                }
                self.events.push_back(Event::WindowUpdate { stream: 0 });
            }
            Frame::WindowUpdate { stream, increment } => {
                if let Some(state) = self.streams.get_mut(&stream) {
                    if increment == 0 {
                        self.stream_error(stream, ErrorCode::ProtocolError);
                        return Ok(());
                    }
                    state.send_window += i64::from(increment);
                    if state.send_window > i64::from(MAX_WINDOW) {
                        self.stream_error(stream, ErrorCode::FlowControlError);
                        return Ok(());
                    }
                    self.events.push_back(Event::WindowUpdate { stream });
                } else if self.is_idle(stream) {
                    return Err(conn(
                        ErrorCode::ProtocolError,
                        "WINDOW_UPDATE on an idle stream",
                    ));
                }
            }
            Frame::RstStream { stream, code } => {
                if self.streams.remove(&stream).is_some() {
                    self.events.push_back(Event::StreamReset {
                        stream,
                        code,
                        remote: true,
                    });
                } else if self.is_idle(stream) {
                    return Err(conn(
                        ErrorCode::ProtocolError,
                        "RST_STREAM on an idle stream",
                    ));
                }
            }
            Frame::Priority { stream, priority } => {
                if priority.dependency == stream {
                    self.stream_error(stream, ErrorCode::ProtocolError);
                }
            }
            Frame::PushPromise { .. } => {
                return Err(conn(
                    ErrorCode::ProtocolError,
                    "PUSH_PROMISE received with push disabled",
                ));
            }
            Frame::Data {
                stream,
                data,
                end_stream,
                flow_len,
            } => self.on_data(stream, data, end_stream, flow_len)?,
            Frame::Headers {
                stream,
                fragment,
                end_stream,
                end_headers,
                priority,
            } => {
                if priority.is_some_and(|p| p.dependency == stream) {
                    // Still decode the block to keep HPACK in step, then reset.
                    let mut fields = Vec::new();
                    if end_headers {
                        self.decode_block(&fragment, &mut fields)?;
                        self.stream_error(stream, ErrorCode::ProtocolError);
                        return Ok(());
                    }
                }
                if end_headers {
                    self.on_headers(stream, &fragment, end_stream)?;
                } else {
                    self.check_block_size(fragment.len())?;
                    self.block = Some(HeaderBlock {
                        stream,
                        fragments: fragment,
                        end_stream,
                        continuations: 0,
                    });
                }
            }
            Frame::Continuation {
                stream,
                fragment,
                end_headers,
            } => {
                let Some(mut block) = self.block.take() else {
                    return Err(conn(
                        ErrorCode::ProtocolError,
                        "CONTINUATION without HEADERS",
                    ));
                };
                block.continuations += 1;
                if block.continuations > MAX_CONTINUATIONS {
                    return Err(conn(
                        ErrorCode::EnhanceYourCalm,
                        "too many CONTINUATION frames",
                    ));
                }
                self.check_block_size(block.fragments.len() + fragment.len())?;
                block.fragments.extend_from_slice(&fragment);
                if end_headers {
                    self.on_headers(stream, &block.fragments, block.end_stream)?;
                } else {
                    self.block = Some(block);
                }
            }
            Frame::Unknown { .. } => {}
        }
        Ok(())
    }

    const fn check_block_size(&self, len: usize) -> Result<(), ConnectionError> {
        if len > self.config.max_header_list_size as usize * 2 + 4096 {
            return Err(conn(ErrorCode::EnhanceYourCalm, "header block too large"));
        }
        Ok(())
    }

    fn apply_settings(&mut self, settings: &[Setting]) -> Result<(), ConnectionError> {
        for setting in settings {
            match *setting {
                Setting::HeaderTableSize(size) => {
                    self.peer.header_table_size = size;
                    self.encoder.set_peer_max_table_size(size as usize);
                }
                Setting::EnablePush(value) => {
                    if value > 1 || (self.role == Role::Client && value == 1) {
                        return Err(conn(
                            ErrorCode::ProtocolError,
                            "invalid SETTINGS_ENABLE_PUSH",
                        ));
                    }
                    self.peer.enable_push = value == 1;
                }
                Setting::MaxConcurrentStreams(max) => self.peer.max_concurrent_streams = Some(max),
                Setting::InitialWindowSize(size) => {
                    if size > MAX_WINDOW {
                        return Err(conn(
                            ErrorCode::FlowControlError,
                            "SETTINGS_INITIAL_WINDOW_SIZE over 2^31-1",
                        ));
                    }
                    let delta = i64::from(size) - i64::from(self.peer.initial_window_size);
                    self.peer.initial_window_size = size;
                    for stream in self.streams.values_mut() {
                        stream.send_window += delta;
                        if stream.send_window > i64::from(MAX_WINDOW) {
                            return Err(conn(
                                ErrorCode::FlowControlError,
                                "stream window overflow",
                            ));
                        }
                    }
                    if delta > 0 {
                        self.events.extend(
                            self.streams
                                .keys()
                                .map(|&stream| Event::WindowUpdate { stream }),
                        );
                    }
                }
                Setting::MaxFrameSize(size) => {
                    if !(DEFAULT_MAX_FRAME_SIZE..=MAX_MAX_FRAME_SIZE).contains(&size) {
                        return Err(conn(
                            ErrorCode::ProtocolError,
                            "invalid SETTINGS_MAX_FRAME_SIZE",
                        ));
                    }
                    self.peer.max_frame_size = size;
                }
                Setting::MaxHeaderListSize(size) => self.peer.max_header_list_size = Some(size),
                Setting::EnableConnectProtocol(value) => {
                    if value > 1 {
                        return Err(conn(
                            ErrorCode::ProtocolError,
                            "invalid SETTINGS_ENABLE_CONNECT_PROTOCOL",
                        ));
                    }
                    self.peer.enable_connect_protocol = value == 1;
                }
                Setting::NoRfc7540Priorities(_) | Setting::Unknown(..) => {}
            }
        }
        Ok(())
    }

    fn on_data(
        &mut self,
        stream: u32,
        data: Vec<u8>,
        end_stream: bool,
        flow_len: u32,
    ) -> Result<(), ConnectionError> {
        if i64::from(flow_len) > self.recv_window {
            return Err(conn(
                ErrorCode::FlowControlError,
                "connection window exceeded",
            ));
        }
        self.recv_window -= i64::from(flow_len);
        // The connection window is credited back as data arrives (see release_connection).
        self.release_connection(flow_len);
        let Some(state) = self.streams.get_mut(&stream) else {
            if self.is_idle(stream) {
                return Err(conn(ErrorCode::ProtocolError, "DATA on an idle stream"));
            }
            if self.reset.contains(&stream) {
                return Ok(());
            }
            return Err(conn(ErrorCode::StreamClosed, "DATA on a closed stream"));
        };
        if state.remote_closed {
            self.stream_error(stream, ErrorCode::StreamClosed);
            return Ok(());
        }
        if !state.final_headers {
            self.stream_error(stream, ErrorCode::ProtocolError);
            return Ok(());
        }
        if i64::from(flow_len) > state.recv_window {
            self.stream_error(stream, ErrorCode::FlowControlError);
            return Ok(());
        }
        state.recv_window -= i64::from(flow_len);
        // Padding is never handed to the application, so release it now.
        #[allow(clippy::cast_possible_truncation)]
        let padding = flow_len - data.len() as u32;
        #[allow(clippy::cast_possible_truncation)]
        let len = data.len() as u32;
        state.unreleased += len;
        state.received += u64::from(len);
        let length_ok = match state.content_length {
            Some(expected) => {
                state.received <= expected && (!end_stream || state.received == expected)
            }
            None => true,
        };
        if !length_ok {
            self.stream_error(stream, ErrorCode::ProtocolError);
            return Ok(());
        }
        if end_stream {
            state.remote_closed = true;
        }
        if padding > 0 {
            state.unreleased += padding;
            self.release_capacity(stream, padding as usize);
        }
        self.events.push_back(Event::Data {
            stream,
            data,
            end_stream,
        });
        if end_stream {
            self.close_if_done(stream);
        }
        Ok(())
    }

    fn decode_block(
        &mut self,
        block: &[u8],
        fields: &mut Vec<Field>,
    ) -> Result<bool, ConnectionError> {
        match self.decoder.decode(block, fields) {
            Ok(()) => Ok(true),
            Err(super::hpack::HpackError::HeaderListTooLarge) => Ok(false),
            Err(_) => Err(conn(ErrorCode::CompressionError, "HPACK decoding failed")),
        }
    }

    fn on_headers(
        &mut self,
        stream: u32,
        block: &[u8],
        end_stream: bool,
    ) -> Result<(), ConnectionError> {
        let mut fields = Vec::new();
        let fits = self.decode_block(block, &mut fields)?;
        if !self.streams.contains_key(&stream) {
            return self.on_new_stream(stream, fields, fits, end_stream);
        }
        if !fits {
            self.stream_error(stream, ErrorCode::ProtocolError);
            return Ok(());
        }
        let role = self.role;
        let Some(state) = self.streams.get_mut(&stream) else {
            return Ok(());
        };
        if state.remote_closed {
            self.stream_error(stream, ErrorCode::StreamClosed);
            return Ok(());
        }
        let valid = if state.final_headers {
            // Trailers end the stream and carry no pseudo-headers.
            end_stream && check_trailers(&fields).is_ok()
        } else {
            debug_assert_eq!(role, Role::Client);
            match check_response(&fields) {
                Ok(101) | Err(_) => false,
                Ok(status) if status < 200 => !end_stream,
                Ok(status) => {
                    state.final_headers = true;
                    if !state.head_request && status != 204 && status != 304 {
                        state.content_length = content_length(&fields);
                        if end_stream && state.content_length.is_some_and(|len| len > 0) {
                            state.content_length = Some(u64::MAX);
                        }
                    }
                    true
                }
            }
        };
        if !valid || state.content_length == Some(u64::MAX) {
            self.stream_error(stream, ErrorCode::ProtocolError);
            return Ok(());
        }
        if end_stream {
            state.remote_closed = true;
        }
        self.events.push_back(Event::Headers {
            stream,
            fields,
            end_stream,
        });
        if end_stream {
            self.close_if_done(stream);
        }
        Ok(())
    }

    fn on_new_stream(
        &mut self,
        stream: u32,
        fields: Vec<Field>,
        fits: bool,
        end_stream: bool,
    ) -> Result<(), ConnectionError> {
        if !self.is_idle(stream) {
            if self.reset.contains(&stream) {
                return Ok(());
            }
            return Err(conn(ErrorCode::StreamClosed, "HEADERS on a closed stream"));
        }
        if self.role == Role::Client || self.is_local_id(stream) {
            return Err(conn(
                ErrorCode::ProtocolError,
                "HEADERS opening a stream the peer may not open",
            ));
        }
        self.last_peer_stream = stream;
        if self.goaway_sent.is_some_and(|last| stream > last) {
            return Ok(());
        }
        if self
            .config
            .max_concurrent_streams
            .is_some_and(|max| self.peer_streams() >= max as usize)
        {
            self.stream_error(stream, ErrorCode::RefusedStream);
            return Ok(());
        }
        if !fits || check_request(&fields).is_err() {
            self.stream_error(stream, ErrorCode::ProtocolError);
            return Ok(());
        }
        let mut state = Stream::new(
            self.peer.initial_window_size,
            self.config.initial_window_size,
        );
        state.final_headers = true;
        state.content_length = content_length(&fields);
        if end_stream && state.content_length.is_some_and(|len| len > 0) {
            self.stream_error(stream, ErrorCode::ProtocolError);
            return Ok(());
        }
        state.remote_closed = end_stream;
        self.streams.insert(stream, state);
        self.events.push_back(Event::Headers {
            stream,
            fields,
            end_stream,
        });
        Ok(())
    }
}

fn content_length(fields: &[Field]) -> Option<u64> {
    let mut found: Option<u64> = None;
    for field in fields.iter().filter(|f| f.name == b"content-length") {
        let value = std::str::from_utf8(&field.value).ok()?.parse().ok()?;
        if found.is_some_and(|previous| previous != value) {
            return Some(u64::MAX);
        }
        found = Some(value);
    }
    found
}

const fn conn(code: ErrorCode, reason: &'static str) -> ConnectionError {
    ConnectionError { code, reason }
}
