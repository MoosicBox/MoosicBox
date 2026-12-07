//! The stream multiplexer that turns an upgraded pipe into a [`Session`].
//!
//! Every record carries one frame:
//!
//! | type | name     | body                                              |
//! |------|----------|---------------------------------------------------|
//! | 0    | DATA     | stream `u32`, flags `u8` (1 = FIN), payload       |
//! | 1    | WINDOW   | stream `u32` (0 = the connection), increment `u32`|
//! | 2    | RESET    | stream `u32`, code `u64`                          |
//! | 3    | STOP     | stream `u32`, code `u64`                          |
//! | 4    | DONE     | stream `u32` (its reader read to the end)         |
//! | 5    | PING     | `u64`                                             |
//! | 6    | PONG     | `u64`                                             |
//! | 7    | DATAGRAM | payload                                           |
//! | 8    | CLOSE    | code `u64`, reason (the application closed it)    |
//! | 9    | ABORT    | code `u64`, reason (the transport gave up)        |
//! | 10   | SETTINGS | stream window `u32`, connection window `u32`      |
//!
//! Integers are big-endian. The dialer opens odd stream ids, the acceptor
//! even ones, each in increasing order; a stream exists for the peer once
//! a frame for it arrives (lower ids it skipped open with it).
//!
//! Flow control is credit based: a sender may have at most the receiver's
//! window of unread bytes outstanding per stream, and its connection window
//! across all of them. Credit comes back (WINDOW) as the application reads.
//! A stream nobody reads stalls alone while its unread bytes fit in the
//! connection window; enough unread streams to fill that window stall every
//! stream of the session, as on QUIC (the connection window bounds what one
//! session makes the receiver buffer).

use std::collections::{BTreeMap, VecDeque};
use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};
use switchy_async::task::JoinHandle;
use switchy_async::time::Instant;
use switchy_p2p::{
    CloseReason, ConnectionEvent, DatagramError, Detail, Details, Observer, PeerId, Recorder,
    RecvStream, RouteInfo, RouteStats, SendStream, Stopped,
};

use crate::backend::{BoxRecvStream, BoxSendStream, Session};
use crate::observe::Security;
use crate::record::{MAX_PLAINTEXT, RecordReader, RecordWriter};
use crate::upgrade::UpgradeConfig;

/// The transport code for a peer that broke the framing rules.
pub const PROTOCOL_VIOLATION: u64 = 0x0a;
/// The transport code for a peer that sent past its flow-control window.
pub const FLOW_CONTROL_ERROR: u64 = 0x03;
/// The transport code for a record that failed (to decrypt, or the pipe).
pub const TRANSPORT_FAILURE: u64 = 0x01;
/// The stream code a stream refused over the stream limit is reset with.
pub const STREAM_REFUSED: u64 = 0x02;

/// The largest datagram a session carries.
pub const MAX_DATAGRAM: usize = MAX_PLAINTEXT - 1;

const DATA_HEADER: usize = 6;
const MAX_DATA: usize = MAX_PLAINTEXT - DATA_HEADER;
/// Bytes queued for the pipe past which writers wait (and datagrams drop).
const HIGH_WATER: usize = 512 * 1024;
/// How long, after a write fails, the reader may take to find why (the
/// peer's CLOSE, or the end of the pipe) before the failure is reported.
const WRITE_FAILURE_GRACE: Duration = Duration::from_secs(1);
/// Bytes of datagrams kept unread before the oldest are dropped.
const MAX_QUEUED_DATAGRAM_BYTES: usize = 1024 * 1024;
/// Bytes queued for the pipe past which the peer is taken to be flooding
/// control frames (pings, streams to refuse) without reading the answers:
/// writers stop at [`HIGH_WATER`] and datagrams drop there, so only the
/// peer can push the queue this far.
const FLOOD: usize = 4 * HIGH_WATER;

const DATA: u8 = 0;
const WINDOW: u8 = 1;
const RESET: u8 = 2;
const STOP: u8 = 3;
const DONE: u8 = 4;
const PING: u8 = 5;
const PONG: u8 = 6;
const DATAGRAM: u8 = 7;
const CLOSE: u8 = 8;
const ABORT: u8 = 9;
const SETTINGS: u8 = 10;

const FIN: u8 = 1;

/// Wakers of every task waiting on one thing.
#[derive(Default)]
struct Wakers(Vec<Waker>);

impl Wakers {
    fn register(&mut self, waker: &Waker) {
        if !self.0.iter().any(|known| known.will_wake(waker)) {
            self.0.push(waker.clone());
        }
    }

    fn wake(&mut self) {
        for waker in self.0.drain(..) {
            waker.wake();
        }
    }
}

fn wake(slot: &mut Option<Waker>) {
    if let Some(waker) = slot.take() {
        waker.wake();
    }
}

fn register(slot: &mut Option<Waker>, waker: &Waker) {
    if !slot.as_ref().is_some_and(|known| known.will_wake(waker)) {
        *slot = Some(waker.clone());
    }
}

// One flag per protocol event, each read on its own path (a bit set, not
// a state machine to fold into an enum).
#[allow(clippy::struct_excessive_bools)]
#[derive(Default)]
struct Stream {
    // Receiving.
    buffer: VecDeque<u8>,
    /// Bytes the peer may still send before more credit.
    receive_credit: u64,
    /// Bytes read (or discarded) and not yet credited back.
    unacknowledged: u64,
    fin_received: bool,
    reset_received: Option<u64>,
    stopped: bool,
    done_sent: bool,
    read_waker: Option<Waker>,
    recv_handle: bool,
    // Sending.
    send_credit: u64,
    finished: bool,
    reset_sent: bool,
    peer_stopped: Option<u64>,
    peer_done: bool,
    write_waker: Option<Waker>,
    stopped_wakers: Wakers,
    /// Detached `stopped` futures watching it; it is kept while any are.
    watchers: usize,
    send_handle: bool,
    /// The peer opened it.
    incoming: bool,
}

impl Stream {
    fn wake_all(&mut self) {
        wake(&mut self.read_waker);
        wake(&mut self.write_waker);
        self.stopped_wakers.wake();
    }

    /// Whether the receiving side wants no more data.
    const fn discards(&self) -> bool {
        self.stopped || self.reset_received.is_some() || !self.recv_handle
    }
}

struct State {
    closed: Option<CloseReason>,
    streams: BTreeMap<u32, Stream>,
    next_local: Option<u32>,
    max_incoming_seen: u32,
    incoming_open: u32,
    accept_queue: VecDeque<u32>,
    accept_wakers: Wakers,
    closed_wakers: Wakers,
    datagrams: VecDeque<Vec<u8>>,
    datagram_bytes: usize,
    datagram_wakers: Wakers,
    outgoing: VecDeque<Vec<u8>>,
    outgoing_bytes: usize,
    writer_waker: Option<Waker>,
    drain_wakers: Wakers,
    /// The peer's per-stream window, once its settings arrived.
    peer_stream_window: Option<u64>,
    send_connection_credit: u64,
    receive_connection_credit: u64,
    connection_unacknowledged: u64,
    stats: RouteStats,
    rtt: Option<Duration>,
    ping: Option<(u64, Instant)>,
    next_ping: u64,
    frames_sent: u64,
    frames_received: u64,
    pongs_received: u64,
    recorder: Recorder<ConnectionEvent>,
}

struct Inner {
    state: Mutex<State>,
    peer: PeerId,
    protocol: Vec<u8>,
    route: RouteInfo,
    dialer: bool,
    stream_window: u64,
    connection_window: u64,
    max_incoming: u32,
    keepalive: Option<Duration>,
    idle: Option<Duration>,
    security: Security,
    observer: Observer<ConnectionEvent>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

/// Closes the session when the last handle to it (the session or one of
/// its streams) is dropped.
struct Guard(Arc<Inner>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.close(0, b"");
    }
}

/// An upgraded pipe, as a [`Session`].
pub struct MuxSession {
    inner: Arc<Inner>,
    guard: Arc<Guard>,
}

/// Start the multiplexer over an authenticated, (if need be) encrypted pipe
/// that `security` describes.
#[allow(clippy::too_many_arguments)] // Each is one fact of the handshake, passed once.
pub fn start(
    reader: RecordReader,
    writer: RecordWriter,
    dialer: bool,
    peer: PeerId,
    protocol: Vec<u8>,
    route: RouteInfo,
    security: Security,
    config: &UpgradeConfig,
) -> MuxSession {
    let recorder = Recorder::default();
    recorder.record(ConnectionEvent::PathOpened {
        path: route.clone(),
    });
    let stream_window = u64::from(config.stream_window.max(1));
    let connection_window = u64::from(config.connection_window.max(1));
    let mut settings = vec![SETTINGS];
    settings.extend_from_slice(&config.stream_window.max(1).to_be_bytes());
    settings.extend_from_slice(&config.connection_window.max(1).to_be_bytes());
    let state = State {
        closed: None,
        streams: BTreeMap::new(),
        next_local: Some(if dialer { 1 } else { 2 }),
        max_incoming_seen: 0,
        incoming_open: 0,
        accept_queue: VecDeque::new(),
        accept_wakers: Wakers::default(),
        closed_wakers: Wakers::default(),
        datagrams: VecDeque::new(),
        datagram_bytes: 0,
        datagram_wakers: Wakers::default(),
        outgoing: VecDeque::new(),
        outgoing_bytes: 0,
        writer_waker: None,
        drain_wakers: Wakers::default(),
        peer_stream_window: None,
        send_connection_credit: 0,
        receive_connection_credit: connection_window,
        connection_unacknowledged: 0,
        stats: RouteStats::default(),
        rtt: None,
        ping: None,
        next_ping: 0,
        frames_sent: 0,
        frames_received: 0,
        pongs_received: 0,
        recorder: recorder.clone(),
    };
    let inner = Arc::new(Inner {
        state: Mutex::new(state),
        peer,
        protocol,
        route,
        dialer,
        stream_window,
        connection_window,
        max_incoming: config.max_incoming_streams,
        keepalive: config.keepalive_interval,
        idle: config.idle_timeout,
        security,
        observer: recorder.observer(),
        tasks: Mutex::new(Vec::new()),
    });
    {
        let mut state = inner.lock();
        state.push(settings);
        state.push_ping();
    }
    let mut tasks = vec![switchy_async::task::spawn(read_loop(
        inner.clone(),
        reader,
        config.idle_timeout,
    ))];
    if let Some(interval) = config.keepalive_interval {
        tasks.push(switchy_async::task::spawn(keepalive_loop(
            inner.clone(),
            interval,
        )));
    }
    *inner.tasks.lock().unwrap_or_else(PoisonError::into_inner) = tasks;
    // The writer owns the end of the session: it aborts the others when done.
    switchy_async::task::spawn(write_loop(inner.clone(), writer, config.idle_timeout));
    let guard = Arc::new(Guard(inner.clone()));
    MuxSession { inner, guard }
}

impl State {
    fn push(&mut self, frame: Vec<u8>) {
        self.outgoing_bytes += frame.len();
        self.outgoing.push_back(frame);
        wake(&mut self.writer_waker);
    }

    fn push_ping(&mut self) {
        let id = self.next_ping;
        self.next_ping += 1;
        self.ping = Some((id, Instant::now()));
        let mut frame = vec![PING];
        frame.extend_from_slice(&id.to_be_bytes());
        self.push(frame);
    }

    /// Credit `bytes` read or discarded back to the connection.
    fn credit_connection(&mut self, bytes: u64, window: u64) {
        if bytes == 0 {
            return;
        }
        self.connection_unacknowledged += bytes;
        if self.connection_unacknowledged >= window / 2 {
            let increment = self.connection_unacknowledged.min(u64::from(u32::MAX));
            self.connection_unacknowledged -= increment;
            self.receive_connection_credit += increment;
            self.push(window_frame(0, increment));
        }
    }

    /// End the session; `frame` (CLOSE or ABORT) tells the peer.
    fn shut(&mut self, reason: CloseReason, frame: Option<Vec<u8>>) {
        if self.closed.is_some() {
            return;
        }
        log::debug!("switchy_connect session closed: {reason}");
        self.recorder.record(ConnectionEvent::Closed {
            reason: reason.clone(),
        });
        self.recorder.close();
        self.closed = Some(reason);
        if let Some(frame) = frame {
            self.push(frame);
        } else {
            self.outgoing.clear();
            self.outgoing_bytes = 0;
        }
        for stream in self.streams.values_mut() {
            stream.wake_all();
        }
        self.accept_wakers.wake();
        self.closed_wakers.wake();
        self.datagram_wakers.wake();
        self.drain_wakers.wake();
        wake(&mut self.writer_waker);
    }

    fn abort(&mut self, code: u64, reason: &str) {
        log::debug!("switchy_connect session aborting: {reason}");
        let mut frame = vec![ABORT];
        frame.extend_from_slice(&code.to_be_bytes());
        frame.extend_from_slice(reason.as_bytes());
        self.shut(
            CloseReason::TransportError {
                code,
                reason: reason.to_string(),
            },
            Some(frame),
        );
    }
}

fn window_frame(stream: u32, increment: u64) -> Vec<u8> {
    let mut frame = vec![WINDOW];
    frame.extend_from_slice(&stream.to_be_bytes());
    frame.extend_from_slice(&u32::try_from(increment).unwrap_or(u32::MAX).to_be_bytes());
    frame
}

fn code_frame(kind: u8, stream: u32, code: u64) -> Vec<u8> {
    let mut frame = vec![kind];
    frame.extend_from_slice(&stream.to_be_bytes());
    frame.extend_from_slice(&code.to_be_bytes());
    frame
}

fn data_frame(stream: u32, fin: bool, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(DATA_HEADER + payload.len());
    frame.push(DATA);
    frame.extend_from_slice(&stream.to_be_bytes());
    frame.push(if fin { FIN } else { 0 });
    frame.extend_from_slice(payload);
    frame
}

/// A frame's body, read field by field.
struct Body<'a>(&'a [u8]);

impl Body<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|[byte]| byte)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_be_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_be_bytes)
    }

    fn end(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait until the session closes.
    async fn closed(&self) -> CloseReason {
        poll_fn(|cx| {
            let mut state = self.lock();
            if let Some(reason) = &state.closed {
                return Poll::Ready(reason.clone());
            }
            state.closed_wakers.register(cx.waker());
            Poll::Pending
        })
        .await
    }

    fn close(&self, code: u64, reason: &[u8]) {
        let mut frame = vec![CLOSE];
        frame.extend_from_slice(&code.to_be_bytes());
        frame.extend_from_slice(&reason[..reason.len().min(MAX_PLAINTEXT - 9)]);
        self.lock().shut(CloseReason::LocallyClosed, Some(frame));
    }

    const fn is_incoming(&self, id: u32) -> bool {
        // The dialer opens odd ids, so the peer's are even, and the reverse.
        id.is_multiple_of(2) == self.dialer
    }

    /// Apply one frame from the peer; `Err` is a protocol violation.
    fn receive(&self, frame: &[u8]) -> Result<(), (u64, String)> {
        let violation = || (PROTOCOL_VIOLATION, "malformed frame".to_string());
        let (&kind, body) = frame.split_first().ok_or_else(violation)?;
        let mut body = Body(body);
        let mut state = self.lock();
        if state.closed.is_some() {
            return Ok(());
        }
        match kind {
            DATA => {
                let id = body.u32().ok_or_else(violation)?;
                let fin = body.u8().ok_or_else(violation)? & FIN != 0;
                self.receive_data(&mut state, id, fin, body.0)?;
            }
            WINDOW | RESET | STOP | DONE => self.receive_stream_control(&mut state, kind, body)?,
            PING => {
                let id = body.u64().ok_or_else(violation)?;
                body.end().ok_or_else(violation)?;
                // Pongs are best effort: none while the queue is backed up.
                if state.outgoing_bytes < HIGH_WATER {
                    let mut frame = vec![PONG];
                    frame.extend_from_slice(&id.to_be_bytes());
                    state.push(frame);
                }
            }
            PONG => {
                let id = body.u64().ok_or_else(violation)?;
                body.end().ok_or_else(violation)?;
                if let Some((sent, at)) = state.ping
                    && sent == id
                {
                    state.rtt = Some(at.elapsed());
                    state.ping = None;
                    state.pongs_received += 1;
                }
            }
            DATAGRAM => {
                // Datagrams are unreliable: past the limit, drop the oldest.
                while state.datagram_bytes + body.0.len() > MAX_QUEUED_DATAGRAM_BYTES
                    && let Some(dropped) = state.datagrams.pop_front()
                {
                    state.datagram_bytes -= dropped.len();
                }
                state.datagram_bytes += body.0.len();
                state.datagrams.push_back(body.0.to_vec());
                state.datagram_wakers.wake();
            }
            CLOSE | ABORT => {
                let code = body.u64().ok_or_else(violation)?;
                let reason = body.0.to_vec();
                let reason = if kind == CLOSE {
                    CloseReason::ApplicationClosed { code, reason }
                } else {
                    CloseReason::ConnectionClosed { code, reason }
                };
                state.shut(reason, None);
            }
            SETTINGS => {
                let stream_window = u64::from(body.u32().ok_or_else(violation)?);
                let connection_window = u64::from(body.u32().ok_or_else(violation)?);
                body.end().ok_or_else(violation)?;
                if state.peer_stream_window.is_some() {
                    return Err((PROTOCOL_VIOLATION, "settings sent twice".into()));
                }
                state.peer_stream_window = Some(stream_window);
                state.send_connection_credit = state
                    .send_connection_credit
                    .saturating_add(connection_window);
                for stream in state.streams.values_mut() {
                    stream.send_credit = stream.send_credit.saturating_add(stream_window);
                    wake(&mut stream.write_waker);
                }
            }
            _ => return Err((PROTOCOL_VIOLATION, format!("unknown frame type {kind}"))),
        }
        drop(state);
        Ok(())
    }

    /// Apply a frame about one stream's flow or end.
    fn receive_stream_control(
        &self,
        state: &mut State,
        kind: u8,
        mut body: Body<'_>,
    ) -> Result<(), (u64, String)> {
        let violation = || (PROTOCOL_VIOLATION, "malformed frame".to_string());
        let id = body.u32().ok_or_else(violation)?;
        match kind {
            WINDOW => {
                let increment = u64::from(body.u32().ok_or_else(violation)?);
                body.end().ok_or_else(violation)?;
                if id == 0 {
                    state.send_connection_credit =
                        state.send_connection_credit.saturating_add(increment);
                    for stream in state.streams.values_mut() {
                        wake(&mut stream.write_waker);
                    }
                } else if let Some(stream) = self.stream(state, id)? {
                    stream.send_credit = stream.send_credit.saturating_add(increment);
                    wake(&mut stream.write_waker);
                }
            }
            RESET => {
                let code = body.u64().ok_or_else(violation)?;
                body.end().ok_or_else(violation)?;
                let mut discarded = 0;
                if let Some(stream) = self.stream(state, id)?
                    && stream.reset_received.is_none()
                    && !stream.fin_received
                {
                    stream.reset_received = Some(code);
                    discarded = stream.buffer.len() as u64;
                    stream.buffer.clear();
                    wake(&mut stream.read_waker);
                }
                state.credit_connection(discarded, self.connection_window);
            }
            STOP => {
                let code = body.u64().ok_or_else(violation)?;
                body.end().ok_or_else(violation)?;
                if let Some(stream) = self.stream(state, id)?
                    && stream.peer_stopped.is_none()
                {
                    stream.peer_stopped = Some(code);
                    wake(&mut stream.write_waker);
                    stream.stopped_wakers.wake();
                }
            }
            DONE => {
                body.end().ok_or_else(violation)?;
                if let Some(stream) = self.stream(state, id)? {
                    stream.peer_done = true;
                    stream.stopped_wakers.wake();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn receive_data(
        &self,
        state: &mut State,
        id: u32,
        fin: bool,
        payload: &[u8],
    ) -> Result<(), (u64, String)> {
        let length = payload.len() as u64;
        if length > state.receive_connection_credit {
            return Err((FLOW_CONTROL_ERROR, "data past the connection window".into()));
        }
        state.receive_connection_credit -= length;
        let mut discard = length;
        if let Some(stream) = self.stream(state, id)?
            && !stream.fin_received
        {
            if stream.discards() {
                stream.fin_received |= fin;
            } else {
                if length > stream.receive_credit {
                    return Err((
                        FLOW_CONTROL_ERROR,
                        format!("data past stream {id}'s window"),
                    ));
                }
                stream.receive_credit -= length;
                stream.buffer.extend(payload);
                stream.fin_received = fin;
                discard = 0;
                wake(&mut stream.read_waker);
            }
        }
        state.credit_connection(discard, self.connection_window);
        Ok(())
    }

    /// The stream a frame names, opening it (and the peer's lower ids it
    /// skipped) when it is the peer's and new; `None` for one already gone.
    fn stream<'a>(
        &self,
        state: &'a mut State,
        id: u32,
    ) -> Result<Option<&'a mut Stream>, (u64, String)> {
        if id == 0 {
            return Err((PROTOCOL_VIOLATION, "stream 0".into()));
        }
        if self.is_incoming(id) && id > state.max_incoming_seen {
            let first = if state.max_incoming_seen == 0 {
                if self.dialer { 2 } else { 1 }
            } else {
                state.max_incoming_seen + 2
            };
            if u64::from((id - first) / 2) >= u64::from(self.max_incoming.max(1)) * 2 {
                return Err((PROTOCOL_VIOLATION, "stream id skips too far".into()));
            }
            state.max_incoming_seen = id;
            for new in (first..=id).step_by(2) {
                if state.incoming_open >= self.max_incoming {
                    log::debug!("switchy_connect: refusing stream {new} over the stream limit");
                    state.push(code_frame(STOP, new, STREAM_REFUSED));
                    state.push(code_frame(RESET, new, STREAM_REFUSED));
                    continue;
                }
                state.incoming_open += 1;
                let send_credit = state.peer_stream_window.unwrap_or(0);
                state.streams.insert(
                    new,
                    Stream {
                        receive_credit: self.stream_window,
                        send_credit,
                        recv_handle: true,
                        send_handle: true,
                        incoming: true,
                        ..Stream::default()
                    },
                );
                state.accept_queue.push_back(new);
            }
            state.accept_wakers.wake();
        }
        Ok(state.streams.get_mut(&id))
    }

    /// Forget a stream once neither of its halves is held.
    fn release(state: &mut State, id: u32, connection_window: u64) {
        let Some(stream) = state.streams.get(&id) else {
            return;
        };
        if stream.send_handle || stream.recv_handle || stream.watchers > 0 {
            return;
        }
        let stream = state.streams.remove(&id).expect("checked above");
        if stream.incoming {
            state.incoming_open -= 1;
        }
        state.credit_connection(stream.buffer.len() as u64, connection_window);
    }

    fn routes(&self) -> Vec<RouteInfo> {
        let state = self.lock();
        vec![RouteInfo {
            rtt: state.rtt,
            stats: Some(state.stats),
            ..self.route.clone()
        }]
    }

    /// The session's own measurements and settings, by name (see
    /// [`Session::details`] on [`MuxSession`]).
    fn details(&self) -> Details {
        let state = self.lock();
        let mut details = Details::new();
        let mut put = |name: &str, value: Detail| {
            details.insert(name.to_string(), value);
        };
        put("multiplexer", "switchy_connect".into());
        put("dialer", self.dialer.into());
        put("stream_window", Detail::Bytes(self.stream_window));
        put("connection_window", Detail::Bytes(self.connection_window));
        if let Some(window) = state.peer_stream_window {
            put("peer_stream_window", Detail::Bytes(window));
        }
        put(
            "send_connection_credit",
            Detail::Bytes(state.send_connection_credit),
        );
        put("max_incoming_streams", u64::from(self.max_incoming).into());
        put("streams", (state.streams.len() as u64).into());
        put(
            "incoming_streams_open",
            u64::from(state.incoming_open).into(),
        );
        put("frames_sent", state.frames_sent.into());
        put("frames_received", state.frames_received.into());
        put("queued_bytes", Detail::Bytes(state.outgoing_bytes as u64));
        put("pings_sent", state.next_ping.into());
        put("pongs_received", state.pongs_received.into());
        if let Some(rtt) = state.rtt {
            put("rtt", rtt.into());
        }
        if let Some(keepalive) = self.keepalive {
            put("keepalive_interval", keepalive.into());
        }
        if let Some(idle) = self.idle {
            put("idle_timeout", idle.into());
        }
        drop(state);
        details
    }

    fn halves(self: &Arc<Self>, guard: &Arc<Guard>, id: u32) -> (BoxSendStream, BoxRecvStream) {
        (
            Box::pin(MuxSendStream {
                inner: self.clone(),
                guard: guard.clone(),
                id,
            }),
            Box::pin(MuxRecvStream {
                inner: self.clone(),
                _guard: guard.clone(),
                id,
            }),
        )
    }
}

async fn read_loop(inner: Arc<Inner>, mut reader: RecordReader, idle: Option<Duration>) {
    loop {
        let record = if let Some(idle) = idle {
            let Ok(record) = switchy_async::time::timeout(idle, reader.read(MAX_PLAINTEXT)).await
            else {
                inner.lock().shut(CloseReason::TimedOut, None);
                return;
            };
            record
        } else {
            reader.read(MAX_PLAINTEXT).await
        };
        match record {
            Ok(Some((frame, wire))) => {
                {
                    let mut state = inner.lock();
                    state.stats.bytes_received += wire as u64;
                    state.frames_received += 1;
                }
                if let Err((code, reason)) = inner.receive(&frame) {
                    inner.lock().abort(code, &reason);
                    return;
                }
                let mut state = inner.lock();
                if state.outgoing_bytes > FLOOD {
                    state.abort(PROTOCOL_VIOLATION, "the peer floods without reading");
                }
                if state.closed.is_some() {
                    return;
                }
                drop(state);
            }
            Ok(None) => {
                inner.lock().shut(CloseReason::Reset, None);
                return;
            }
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                // Tampered, reordered, or oversized: tell the peer (it may
                // still read), and stop trusting anything from it.
                inner.lock().abort(TRANSPORT_FAILURE, &error.to_string());
                return;
            }
            Err(error) => {
                let reason = if matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::BrokenPipe
                ) {
                    CloseReason::Reset
                } else {
                    CloseReason::TransportError {
                        code: TRANSPORT_FAILURE,
                        reason: error.to_string(),
                    }
                };
                inner.lock().shut(reason, None);
                return;
            }
        }
    }
}

async fn write_loop(inner: Arc<Inner>, mut writer: RecordWriter, idle: Option<Duration>) {
    loop {
        let next = poll_fn(|cx| {
            let mut state = inner.lock();
            if let Some(frame) = state.outgoing.pop_front() {
                state.outgoing_bytes -= frame.len();
                if state.outgoing_bytes < HIGH_WATER {
                    state.drain_wakers.wake();
                }
                return Poll::Ready(Some((frame, state.outgoing.is_empty())));
            }
            if state.closed.is_some() {
                return Poll::Ready(None);
            }
            register(&mut state.writer_waker, cx.waker());
            Poll::Pending
        })
        .await;
        let Some((frame, last)) = next else {
            break;
        };
        let write = async {
            let wire = writer.write(&frame).await?;
            if last {
                writer.flush().await?;
            }
            Ok::<_, io::Error>(wire)
        };
        let written = match idle {
            Some(idle) => switchy_async::time::timeout(idle, write)
                .await
                .unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "pipe stalled"))),
            None => write.await,
        };
        match written {
            Ok(wire) => {
                let mut state = inner.lock();
                state.stats.bytes_sent += wire as u64;
                state.frames_sent += 1;
            }
            Err(error) => {
                let reason = if error.kind() == io::ErrorKind::TimedOut {
                    CloseReason::TimedOut
                } else {
                    CloseReason::TransportError {
                        code: TRANSPORT_FAILURE,
                        reason: error.to_string(),
                    }
                };
                // The peer may have closed the session and its pipe: what it
                // sent before is still to be read, and says why. Give the
                // reader a moment to find it before reporting the failure.
                let _ = switchy_async::time::timeout(WRITE_FAILURE_GRACE, inner.closed()).await;
                inner.lock().shut(reason, None);
                break;
            }
        }
    }
    let _ = writer.flush().await;
    let _ = writer.shutdown().await;
    let tasks = std::mem::take(&mut *inner.tasks.lock().unwrap_or_else(PoisonError::into_inner));
    for task in tasks {
        task.abort();
    }
}

async fn keepalive_loop(inner: Arc<Inner>, interval: Duration) {
    loop {
        switchy_async::time::sleep(interval).await;
        let mut state = inner.lock();
        if state.closed.is_some() {
            return;
        }
        state.push_ping();
    }
}

fn closed_error(reason: &CloseReason) -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, reason.clone())
}

#[async_trait]
impl Session for MuxSession {
    fn peer(&self) -> PeerId {
        self.inner.peer
    }

    fn protocol(&self) -> Vec<u8> {
        self.inner.protocol.clone()
    }

    fn routes(&self) -> Vec<RouteInfo> {
        self.inner.routes()
    }

    /// Records [`ConnectionEvent::PathOpened`] for its pipe when it starts
    /// and [`ConnectionEvent::Closed`] when it ends.
    fn observer(&self) -> Option<Observer<ConnectionEvent>> {
        Some(self.inner.observer.clone())
    }

    /// `multiplexer`, `dialer`, `stream_window`, `connection_window`,
    /// `peer_stream_window`, `send_connection_credit`,
    /// `max_incoming_streams`, `streams`, `incoming_streams_open`,
    /// `frames_sent`, `frames_received`, `queued_bytes`, `pings_sent`,
    /// `pongs_received`, `rtt`, `keepalive_interval`, `idle_timeout`.
    fn details(&self) -> Details {
        self.inner.details()
    }

    fn security(&self) -> Security {
        self.inner.security.clone()
    }

    async fn open_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        let mut state = self.inner.lock();
        if let Some(reason) = &state.closed {
            return Err(reason.clone());
        }
        let id = state.next_local.ok_or_else(|| CloseReason::Other {
            message: "out of stream ids".into(),
        })?;
        state.next_local = id.checked_add(2);
        let send_credit = state.peer_stream_window.unwrap_or(0);
        state.streams.insert(
            id,
            Stream {
                receive_credit: self.inner.stream_window,
                send_credit,
                recv_handle: true,
                send_handle: true,
                ..Stream::default()
            },
        );
        drop(state);
        Ok(self.inner.halves(&self.guard, id))
    }

    async fn accept_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        let id = poll_fn(|cx| {
            let mut state = self.inner.lock();
            if let Some(id) = state.accept_queue.pop_front() {
                return Poll::Ready(Ok(id));
            }
            if let Some(reason) = &state.closed {
                return Poll::Ready(Err(reason.clone()));
            }
            state.accept_wakers.register(cx.waker());
            Poll::Pending
        })
        .await?;
        Ok(self.inner.halves(&self.guard, id))
    }

    fn max_datagram_size(&self) -> Option<usize> {
        Some(MAX_DATAGRAM)
    }

    fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        if data.len() > MAX_DATAGRAM {
            return Err(DatagramError::TooLarge {
                size: data.len(),
                limit: MAX_DATAGRAM,
            });
        }
        let mut state = self.inner.lock();
        if let Some(reason) = &state.closed {
            return Err(DatagramError::Closed(reason.clone()));
        }
        // Datagrams are unreliable: past the queue's high water, drop it.
        if state.outgoing_bytes < HIGH_WATER {
            let mut frame = Vec::with_capacity(1 + data.len());
            frame.push(DATAGRAM);
            frame.extend_from_slice(&data);
            state.push(frame);
        }
        drop(state);
        Ok(())
    }

    async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        poll_fn(|cx| {
            let mut state = self.inner.lock();
            if let Some(datagram) = state.datagrams.pop_front() {
                state.datagram_bytes -= datagram.len();
                return Poll::Ready(Ok(datagram));
            }
            if let Some(reason) = &state.closed {
                return Poll::Ready(Err(DatagramError::Closed(reason.clone())));
            }
            state.datagram_wakers.register(cx.waker());
            Poll::Pending
        })
        .await
    }

    fn close(&self, code: u64, reason: &[u8]) {
        self.inner.close(code, reason);
    }

    fn close_reason(&self) -> Option<CloseReason> {
        self.inner.lock().closed.clone()
    }

    async fn closed(&self) -> CloseReason {
        self.inner.closed().await
    }
}

/// A stream's sending half.
struct MuxSendStream {
    inner: Arc<Inner>,
    guard: Arc<Guard>,
    id: u32,
}

/// A stream's receiving half.
struct MuxRecvStream {
    inner: Arc<Inner>,
    _guard: Arc<Guard>,
    id: u32,
}

impl MuxSendStream {
    fn end(&self, frame: impl FnOnce(&mut Stream) -> Option<Vec<u8>>) -> io::Result<()> {
        let mut state = self.inner.lock();
        let stream = state
            .streams
            .get_mut(&self.id)
            .expect("a held half keeps its stream");
        if stream.finished || stream.reset_sent {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "stream already finished or reset",
            ));
        }
        let frame = frame(stream);
        if state.closed.is_none()
            && let Some(frame) = frame
        {
            state.push(frame);
        }
        drop(state);
        Ok(())
    }
}

impl AsyncWrite for MuxSendStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let id = self.id;
        let mut state = self.inner.lock();
        if let Some(reason) = &state.closed {
            return Poll::Ready(Err(closed_error(reason)));
        }
        let queued = state.outgoing_bytes;
        let connection_credit = state.send_connection_credit;
        let stream = state
            .streams
            .get_mut(&id)
            .expect("a held half keeps its stream");
        if stream.finished || stream.reset_sent {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "stream already finished or reset",
            )));
        }
        if let Some(code) = stream.peer_stopped {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                format!("stream stopped by peer with code {code}"),
            )));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let length = usize::try_from(stream.send_credit.min(connection_credit))
            .unwrap_or(usize::MAX)
            .min(buf.len())
            .min(MAX_DATA);
        if length == 0 {
            register(&mut stream.write_waker, cx.waker());
            return Poll::Pending;
        }
        if queued >= HIGH_WATER {
            state.drain_wakers.register(cx.waker());
            return Poll::Pending;
        }
        let stream = state.streams.get_mut(&id).expect("checked above");
        stream.send_credit -= length as u64;
        state.send_connection_credit -= length as u64;
        state.push(data_frame(id, false, &buf[..length]));
        drop(state);
        Poll::Ready(Ok(length))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let finished = {
            let state = self.inner.lock();
            state
                .streams
                .get(&self.id)
                .is_some_and(|stream| stream.finished || stream.reset_sent)
        };
        if finished {
            return Poll::Ready(Ok(()));
        }
        Poll::Ready(self.finish())
    }
}

impl SendStream for MuxSendStream {
    fn finish(&mut self) -> io::Result<()> {
        let id = self.id;
        self.end(|stream| {
            stream.finished = true;
            Some(data_frame(id, true, &[]))
        })
    }

    fn reset(&mut self, code: u64) -> io::Result<()> {
        let id = self.id;
        self.end(|stream| {
            stream.reset_sent = true;
            Some(code_frame(RESET, id, code))
        })
    }

    fn stopped(&self) -> Stopped {
        let mut state = self.inner.lock();
        if let Some(stream) = state.streams.get_mut(&self.id) {
            stream.watchers += 1;
        }
        drop(state);
        Box::pin(StoppedWatch {
            inner: self.inner.clone(),
            _guard: self.guard.clone(),
            id: self.id,
        })
    }
}

/// A detached [`SendStream::stopped`] future: it keeps its stream's state
/// (not the stream) until it is dropped.
struct StoppedWatch {
    inner: Arc<Inner>,
    _guard: Arc<Guard>,
    id: u32,
}

impl Future for StoppedWatch {
    type Output = Result<Option<u64>, CloseReason>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.inner.lock();
        let closed = state.closed.clone();
        let poll = match state.streams.get_mut(&self.id) {
            None => Poll::Ready(Err(closed.unwrap_or(CloseReason::LocallyClosed))),
            Some(stream) => {
                if let Some(code) = stream.peer_stopped {
                    Poll::Ready(Ok(Some(code)))
                } else if stream.peer_done {
                    Poll::Ready(Ok(None))
                } else if let Some(reason) = closed {
                    Poll::Ready(Err(reason))
                } else {
                    stream.stopped_wakers.register(cx.waker());
                    Poll::Pending
                }
            }
        };
        drop(state);
        poll
    }
}

impl Drop for StoppedWatch {
    fn drop(&mut self) {
        let mut state = self.inner.lock();
        if let Some(stream) = state.streams.get_mut(&self.id) {
            stream.watchers = stream.watchers.saturating_sub(1);
        }
        Inner::release(&mut state, self.id, self.inner.connection_window);
        drop(state);
    }
}

impl Drop for MuxSendStream {
    fn drop(&mut self) {
        let mut state = self.inner.lock();
        let Some(stream) = state.streams.get_mut(&self.id) else {
            return;
        };
        stream.send_handle = false;
        // Dropping a stream that was neither finished nor reset finishes it.
        let finish = !stream.finished && !stream.reset_sent;
        stream.finished = true;
        if finish && state.closed.is_none() {
            state.push(data_frame(self.id, true, &[]));
        }
        Inner::release(&mut state, self.id, self.inner.connection_window);
        drop(state);
    }
}

impl AsyncRead for MuxRecvStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut state = self.inner.lock();
        let read = self.read_locked(&mut state, cx, buf);
        drop(state);
        read
    }
}

impl MuxRecvStream {
    fn read_locked(
        &self,
        state: &mut State,
        cx: &Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let id = self.id;
        let stream_window = self.inner.stream_window;
        let connection_window = self.inner.connection_window;
        let closed = state.closed.clone();
        let stream = state
            .streams
            .get_mut(&id)
            .expect("a held half keeps its stream");
        if stream.stopped {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "stream stopped",
            )));
        }
        if let Some(code) = stream.reset_received {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                format!("stream reset by peer with code {code}"),
            )));
        }
        if !stream.buffer.is_empty() {
            let length = stream.buffer.len().min(buf.remaining());
            let (front, back) = stream.buffer.as_slices();
            let from_front = length.min(front.len());
            buf.put_slice(&front[..from_front]);
            buf.put_slice(&back[..length - from_front]);
            stream.buffer.drain(..length);
            let mut window = None;
            if !stream.fin_received {
                stream.unacknowledged += length as u64;
                if stream.unacknowledged >= stream_window / 2 {
                    let increment = stream.unacknowledged.min(u64::from(u32::MAX));
                    stream.unacknowledged -= increment;
                    stream.receive_credit += increment;
                    window = Some(window_frame(id, increment));
                }
            }
            if closed.is_none() {
                if let Some(window) = window {
                    state.push(window);
                }
                state.credit_connection(length as u64, connection_window);
            }
            return Poll::Ready(Ok(()));
        }
        if stream.fin_received {
            if !stream.done_sent {
                stream.done_sent = true;
                if closed.is_none() {
                    let mut frame = vec![DONE];
                    frame.extend_from_slice(&id.to_be_bytes());
                    state.push(frame);
                }
            }
            return Poll::Ready(Ok(()));
        }
        if let Some(reason) = closed {
            return Poll::Ready(Err(closed_error(&reason)));
        }
        register(&mut stream.read_waker, cx.waker());
        Poll::Pending
    }
}

impl RecvStream for MuxRecvStream {
    fn stop(&mut self, code: u64) -> io::Result<()> {
        let mut state = self.inner.lock();
        let stream = state
            .streams
            .get_mut(&self.id)
            .expect("a held half keeps its stream");
        if stream.stopped || stream.done_sent {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "stream already stopped or finished",
            ));
        }
        stream.stopped = true;
        let discarded = stream.buffer.len() as u64;
        stream.buffer.clear();
        if state.closed.is_none() {
            state.push(code_frame(STOP, self.id, code));
            state.credit_connection(discarded, self.inner.connection_window);
        }
        drop(state);
        Ok(())
    }
}

impl Drop for MuxRecvStream {
    fn drop(&mut self) {
        let mut state = self.inner.lock();
        let Some(stream) = state.streams.get_mut(&self.id) else {
            return;
        };
        stream.recv_handle = false;
        // Dropping a stream that was not read to the end stops it.
        let stop = !stream.stopped && !stream.done_sent && stream.reset_received.is_none();
        stream.stopped = true;
        let discarded = stream.buffer.len() as u64;
        stream.buffer.clear();
        if state.closed.is_none() {
            if stop {
                state.push(code_frame(STOP, self.id, 0));
            }
            state.credit_connection(discarded, self.inner.connection_window);
        }
        Inner::release(&mut state, self.id, self.inner.connection_window);
        drop(state);
    }
}
