//! One resumable stream's state and the task that moves its bytes between
//! the application and its carriers.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, ReadHalf, WriteHalf};
use switchy_async::sync::{Notify, mpsc, watch};
use switchy_async::task::{JoinHandle, spawn};
use switchy_async::time::{Instant, sleep, sleep_until, timeout};

use super::wire::{
    Frame, Header, MAX_FRAME, OP_RESUME, STATUS_BUSY, STATUS_OK, STATUS_UNKNOWN,
    STATUS_UNSUPPORTED, len_u64, protocol_error, reply,
};
use super::{Carrier, CarrierRecv, CarrierSend, Ledger, Opener, ResumeConfig, StreamId};
use crate::link::HoldBack;

/// A side acknowledges at least every this many bytes its application read.
const ACK_EVERY: u64 = 64 * 1024;
/// The in-memory buffer between the application and the stream's task.
pub const APP_BUFFER: usize = 64 * 1024;
/// The first wait before opening a carrier again after a failed open; it
/// doubles up to [`REOPEN_BACKOFF_MAX`].
const REOPEN_BACKOFF_MIN: Duration = Duration::from_millis(100);
const REOPEN_BACKOFF_MAX: Duration = Duration::from_secs(2);

/// What a carrier's tasks tell the stream's task, tagged with the carrier's
/// generation so a replaced carrier's news is ignored.
pub enum Event {
    Frame(u64, Frame),
    Lost(u64, io::Error),
    /// A carrier the opener opened, with how much the acceptor had
    /// received; or why it could not.
    Opened(io::Result<(Carrier, u64)>),
}

/// What the stream's task gives a carrier's writer: frames, in order; the
/// newest acknowledgement alone (each supersedes the last, so a peer that
/// keeps the carrier from moving gets one, not one per frame it sent); and
/// whether to finish.
struct Outbox {
    state: Mutex<Outgoing>,
    ready: Notify,
    /// Most bytes of frames queued at once before the carrier is given up
    /// as stalled.
    cap: usize,
}

#[derive(Default)]
struct Outgoing {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
    ack: Option<Vec<u8>>,
    /// Finish the carrier once what is queued is written: the stream is
    /// done, or no longer uses it.
    finish: bool,
    /// When the stream let go of it: what is left must be written by then.
    released: Option<Instant>,
}

impl Outgoing {
    /// What to write next, the acknowledgement first when `ack_first`.
    fn take(&mut self, ack_first: bool) -> Next {
        if ack_first && let Some(ack) = self.ack.take() {
            return Next::Write(ack, true);
        }
        if let Some(frame) = self.frames.pop_front() {
            self.bytes -= frame.len();
            return Next::Write(frame, false);
        }
        if let Some(ack) = self.ack.take() {
            return Next::Write(ack, true);
        }
        if self.finish {
            Next::Finish
        } else {
            Next::Wait
        }
    }
}

/// What a writer does next.
enum Next {
    /// These bytes; whether they are the acknowledgement.
    Write(Vec<u8>, bool),
    Finish,
    Wait,
}

impl Outbox {
    fn new(cap: usize) -> Self {
        Self {
            state: Mutex::new(Outgoing::default()),
            ready: Notify::new(),
            cap,
        }
    }

    fn state(&self) -> switchy_thread::sync::MutexGuard<'_, Outgoing> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `bytes`; `false` when the queue is past its cap (the carrier
    /// is not moving).
    fn push(&self, bytes: Vec<u8>) -> bool {
        let mut state = self.state();
        if state.finish || state.bytes + bytes.len() > self.cap {
            return state.finish;
        }
        state.bytes += bytes.len();
        state.frames.push_back(bytes);
        drop(state);
        self.ready.notify_one();
        true
    }

    /// Send `bytes` as the acknowledgement, in place of any not yet sent.
    fn ack(&self, bytes: Vec<u8>) {
        let mut state = self.state();
        if state.finish {
            return;
        }
        state.ack = Some(bytes);
        drop(state);
        self.ready.notify_one();
    }

    /// Finish the carrier after what is queued.
    fn finish(&self) {
        self.state().finish = true;
        self.ready.notify_one();
    }

    /// The stream let go of the carrier: finish it, after what is queued
    /// unless `discard`, within `stall` from now.
    fn release(&self, discard: bool, stall: Duration) {
        let mut state = self.state();
        if discard {
            state.frames.clear();
            state.bytes = 0;
            state.ack = None;
        }
        state.finish = true;
        state.released.get_or_insert_with(|| Instant::now() + stall);
        drop(state);
        self.ready.notify_one();
    }

    /// What to write next, the acknowledgement first when `ack_first`;
    /// with when it must be written by, once released.
    fn next(&self, ack_first: bool) -> (Next, Option<Instant>) {
        let mut state = self.state();
        let released = state.released;
        let next = state.take(ack_first);
        drop(state);
        (next, released)
    }
}

/// A new carrier for an accepted stream, with how much the opener had
/// received.
pub struct Attach {
    pub carrier: Carrier,
    pub received: u64,
}

/// The carrier a stream uses now.
struct Current {
    generation: u64,
    route: u32,
    out: Arc<Outbox>,
    reader: JoinHandle<()>,
    stall: Duration,
}

impl Current {
    /// Stop using the carrier: what was queued for it is dropped (a new
    /// carrier sends it again), and it is finished.
    fn retire(self) {
        self.out.release(true, self.stall);
    }
}

impl Drop for Current {
    fn drop(&mut self) {
        // The writer finishes what it was given, within the stall limit;
        // the reader stops reading.
        self.out.release(false, self.stall);
        self.reader.abort();
    }
}

/// Write what `out` is given to `send`, each write within `stall` (a
/// carrier that takes nothing for that long is lost), until it finishes.
async fn write_carrier(
    mut send: CarrierSend,
    out: Arc<Outbox>,
    events: mpsc::UnboundedSender<Event>,
    generation: u64,
    stall: Duration,
) {
    let mut ack_first = false;
    loop {
        let (next, released) = out.next(ack_first);
        let limit = released.map_or(stall, |by| by.saturating_duration_since(Instant::now()));
        match next {
            // An acknowledgement after every frame, so it is never stuck
            // behind a long queue.
            Next::Write(bytes, ack) => match timeout(limit, send.write_all(&bytes)).await {
                Ok(Ok(())) => ack_first = !ack,
                Ok(Err(error)) => {
                    let _ = events.send(Event::Lost(generation, error));
                    return;
                }
                Err(_) => {
                    let error = io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the carrier took nothing within the resume window",
                    );
                    let _ = events.send(Event::Lost(generation, error));
                    return;
                }
            },
            Next::Finish => break,
            Next::Wait => out.ready.notified().await,
        }
    }
    // Replaced or done: finish it, so the peer reads a clean end.
    let _ = timeout(stall, send.shutdown()).await;
}

async fn read_carrier(
    mut recv: CarrierRecv,
    events: mpsc::UnboundedSender<Event>,
    generation: u64,
) {
    loop {
        match Frame::read(&mut recv).await {
            Ok(Some(frame)) => {
                if events.send(Event::Frame(generation, frame)).is_err() {
                    return;
                }
            }
            Ok(None) => {
                let error = io::Error::new(io::ErrorKind::UnexpectedEof, "the carrier ended");
                let _ = events.send(Event::Lost(generation, error));
                return;
            }
            Err(error) => {
                let _ = events.send(Event::Lost(generation, error));
                return;
            }
        }
    }
}

/// Which side of the stream a task is.
pub enum Side {
    /// Opens carriers, and moves to the link's current route when it
    /// changes.
    Opener(Arc<dyn Opener>),
    /// Takes carriers the opener opened.
    Acceptor(mpsc::UnboundedReceiver<Attach>),
}

/// How far a side's writing got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sending {
    /// The application may write more.
    Open,
    /// The application finished writing (at offset `written`).
    Ended,
    /// The peer has read everything, the end included.
    Acknowledged,
}

/// Why a stream's task ends.
pub enum Ending {
    Done,
    Failed(io::Error),
}

/// One logical stream's state, apart from its IO.
pub struct Stream {
    id: StreamId,
    /// Its kind's counters in the ledger.
    kind: usize,
    /// The most own bytes held unacknowledged (the kind's window).
    window: usize,
    /// How long a carrier may take nothing before it is given up (the
    /// resume window).
    stall: Duration,
    /// What every stream of this link side shares.
    ledger: Arc<Ledger>,
    /// Own bytes not yet acknowledged, from offset `acked`.
    unacked: VecDeque<u8>,
    acked: u64,
    /// Own bytes taken from the application so far.
    written: u64,
    /// Bytes the application wrote that the window or the link budget has
    /// no room for yet: the stream holds them back.
    parked: Option<Vec<u8>>,
    /// The link's report that this stream holds data back, when it has one.
    hold_back: Option<HoldBack>,
    /// Whether it reports holding data back now.
    held: bool,
    /// How far this side's writing got.
    sending: Sending,
    /// The peer's bytes received in order so far.
    received: u64,
    /// The peer's bytes received but not yet read by the application.
    pub(super) pending: VecDeque<u8>,
    delivered: u64,
    ack_sent: u64,
    peer_end: Option<u64>,
    /// The application's reading side has been told the peer finished.
    app_shut: bool,
    current: Option<Current>,
    generation: u64,
    /// When the stream lost its carrier (for the resume window).
    lost_at: Option<Instant>,
    /// A carrier is being opened (opener).
    reopening: bool,
    events: mpsc::UnboundedSender<Event>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // What it still held is no longer held.
        self.ledger.release(self.kind, self.unacked.len());
        self.set_held(false);
        self.ledger.closed(self.kind);
    }
}

impl Stream {
    /// A stream of the kind at ledger index `kind`, with that kind's
    /// `window`.
    pub fn new(
        id: StreamId,
        (kind, window): (usize, usize),
        stall: Duration,
        ledger: Arc<Ledger>,
        hold_back: Option<HoldBack>,
        events: mpsc::UnboundedSender<Event>,
    ) -> Self {
        ledger.opened(kind);
        Self {
            id,
            kind,
            window,
            stall,
            ledger,
            unacked: VecDeque::new(),
            acked: 0,
            written: 0,
            parked: None,
            hold_back,
            held: false,
            sending: Sending::Open,
            received: 0,
            pending: VecDeque::new(),
            delivered: 0,
            ack_sent: 0,
            peer_end: None,
            app_shut: false,
            current: None,
            generation: 0,
            lost_at: None,
            reopening: false,
            events,
        }
    }

    fn app_done(&self) -> bool {
        self.sending != Sending::Open
    }

    fn done(&self) -> bool {
        self.sending == Sending::Acknowledged && self.app_shut
    }

    fn send(&self, frame: &Frame) {
        self.send_raw(frame.encode());
    }

    fn send_raw(&self, bytes: Vec<u8>) {
        if let Some(current) = &self.current
            && !current.out.push(bytes)
        {
            // Never more than a window and a resend of it is queued unless
            // the carrier stopped moving: give it up (the stream resumes on
            // another).
            let error = io::Error::new(io::ErrorKind::TimedOut, "the carrier stopped taking bytes");
            let _ = self.events.send(Event::Lost(current.generation, error));
        }
    }

    /// Take `bytes` the application wrote.
    fn wrote(&mut self, bytes: &[u8]) {
        self.send(&Frame::Data {
            offset: self.written,
            bytes: bytes.to_vec(),
        });
        self.unacked.extend(bytes);
        self.ledger.hold(self.kind, bytes.len());
        self.written += len_u64(bytes.len());
    }

    /// Report whether the stream holds data back (to the link, and in the
    /// ledger).
    fn set_held(&mut self, held: bool) {
        if self.held == held {
            return;
        }
        self.held = held;
        // The ledger first: whoever sees the link's report sees its count.
        self.ledger.held_back(self.kind, held);
        if let Some(hold_back) = &self.hold_back {
            hold_back.set(held);
        }
    }

    /// The application finished writing.
    fn finished_writing(&mut self) {
        self.sending = Sending::Ended;
        self.send(&Frame::End {
            offset: self.written,
        });
    }

    fn ack(&mut self) {
        let end = self.peer_end == Some(self.delivered) && self.pending.is_empty();
        if let Some(current) = &self.current {
            current.out.ack(
                Frame::Ack {
                    delivered: self.delivered,
                    end,
                }
                .encode(),
            );
        }
        self.ack_sent = self.delivered;
    }

    /// The application read `count` pending bytes.
    fn read_by_app(&mut self, count: usize) {
        self.pending.drain(..count);
        self.ledger.delivered(self.kind, count);
        self.delivered += len_u64(count);
        if self.delivered - self.ack_sent >= ACK_EVERY || self.pending.is_empty() {
            self.ack();
        }
    }

    /// Drop own bytes the peer has, up to `offset`.
    fn acknowledged(&mut self, offset: u64) -> io::Result<()> {
        if offset > self.written {
            return Err(protocol_error("acknowledged bytes never sent"));
        }
        if offset > self.acked {
            let count = usize::try_from(offset - self.acked)
                .map_err(|_| protocol_error("acknowledgement out of range"))?;
            let count = count.min(self.unacked.len());
            self.unacked.drain(..count);
            self.ledger.release(self.kind, count);
            self.acked = offset;
        }
        Ok(())
    }

    pub(super) fn frame(&mut self, frame: Frame) -> io::Result<Option<Ending>> {
        match frame {
            Frame::Data { offset, bytes } => {
                if offset > self.received {
                    return Err(protocol_error("data past what was received"));
                }
                let end = offset + len_u64(bytes.len());
                if self.peer_end.is_some_and(|peer_end| end > peer_end) {
                    return Err(protocol_error("data past the end"));
                }
                if end > self.received {
                    let skip = usize::try_from(self.received - offset)
                        .map_err(|_| protocol_error("data out of range"))?;
                    self.pending.extend(&bytes[skip..]);
                    self.received = end;
                }
                // The peer may hold at most a window unacknowledged, twice
                // across a resume.
                if self.pending.len() > 2 * self.window + MAX_FRAME {
                    return Err(protocol_error("the peer overran the window"));
                }
            }
            Frame::Ack { delivered, end } => {
                self.acknowledged(delivered)?;
                if end && self.sending == Sending::Ended && delivered == self.written {
                    self.sending = Sending::Acknowledged;
                }
            }
            Frame::End { offset } => {
                if offset < self.received || self.peer_end.is_some_and(|known| known != offset) {
                    return Err(protocol_error("an end before received data"));
                }
                self.peer_end = Some(offset);
            }
            Frame::Reset => {
                return Ok(Some(Ending::Failed(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "the peer reset the stream",
                ))));
            }
        }
        Ok(None)
    }

    /// Carry on over `carrier`, from `received`, what the peer has.
    pub fn attach(&mut self, carrier: Carrier, received: u64, answer: bool) -> io::Result<()> {
        self.acknowledged(received)?;
        self.generation += 1;
        let generation = self.generation;
        // A window and a resend of it, with room for the frames' headers.
        let out = Arc::new(Outbox::new(2 * (self.window + MAX_FRAME)));
        let Carrier { route, send, recv } = carrier;
        drop(spawn(write_carrier(
            send,
            Arc::clone(&out),
            self.events.clone(),
            generation,
            self.stall,
        )));
        let reader = spawn(read_carrier(recv, self.events.clone(), generation));
        // Replacing the old carrier finishes it, and drops what it had not
        // yet written (this one sends it again).
        if let Some(old) = self.current.replace(Current {
            generation,
            route,
            out,
            reader,
            stall: self.stall,
        }) {
            old.retire();
        }
        self.lost_at = None;
        if answer {
            self.send_raw(reply(STATUS_OK, self.received));
        }
        // Everything the peer has not received, again.
        let unacked: Vec<u8> = self.unacked.iter().copied().collect();
        let mut offset = self.acked;
        for chunk in unacked.chunks(MAX_FRAME) {
            self.send(&Frame::Data {
                offset,
                bytes: chunk.to_vec(),
            });
            offset += len_u64(chunk.len());
        }
        if self.app_done() {
            self.send(&Frame::End {
                offset: self.written,
            });
        }
        self.ack();
        Ok(())
    }

    fn lose(&mut self) {
        if let Some(lost) = self.current.take() {
            lost.retire();
        }
        self.lost_at.get_or_insert_with(Instant::now);
    }

    /// Whether the application may write more now: within the stream's
    /// window, and within the link's budget (or holding less than a frame,
    /// so every stream moves however full the budget is).
    fn can_take(&self) -> bool {
        !self.app_done()
            && self.unacked.len() < self.window
            && (self.unacked.len() < MAX_FRAME || self.ledger.has_room())
    }

    /// Whether only the link's budget keeps the application from writing.
    fn waits_for_budget(&self) -> bool {
        !self.app_done() && self.unacked.len() < self.window && !self.can_take()
    }

    const fn resume_header(&self) -> Header {
        Header {
            op: OP_RESUME,
            id: self.id,
            received: self.received,
            kind: 0,
        }
    }
}

/// Open a carrier on `opener`'s link, waiting at most `limit`: for a route
/// while the link has none, and for the route's stream credit (QUIC makes
/// an opener past it wait), so a carrier that cannot be had fails visibly
/// instead of waiting for good.
pub async fn open_carrier(opener: &dyn Opener, limit: Duration) -> io::Result<Carrier> {
    timeout(limit, opener.open()).await.map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "no carrier could be opened on the link in time",
        )
    })?
}

/// Open a carrier for an existing stream (waiting at most the resume
/// window for it) and resume it on it.
pub async fn reopen(
    opener: Arc<dyn Opener>,
    header: Header,
    config: &ResumeConfig,
) -> io::Result<(Carrier, u64)> {
    let mut carrier = open_carrier(opener.as_ref(), config.resume_window).await?;
    let received = handshake(&mut carrier, &header, config).await?;
    Ok((carrier, received))
}

/// Write `header` on `carrier` and read the answer: how much the acceptor
/// had received.
pub async fn handshake(
    carrier: &mut Carrier,
    header: &Header,
    config: &ResumeConfig,
) -> io::Result<u64> {
    let exchange = async {
        carrier.send.write_all(&header.encode(config.tag)).await?;
        carrier.send.flush().await?;
        let status = carrier.recv.read_u8().await?;
        let received = carrier.recv.read_u64().await?;
        match status {
            STATUS_OK => Ok(received),
            STATUS_UNKNOWN => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the peer no longer has the stream",
            )),
            STATUS_BUSY => Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "the peer has too many streams",
            )),
            STATUS_UNSUPPORTED => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the peer does not take streams of this kind",
            )),
            _ => Err(protocol_error("unknown resumable stream status")),
        }
    };
    timeout(config.handshake_timeout, exchange)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the stream handshake timed out"))?
}

/// The application's ends of a stream's in-memory duplex, as its task holds
/// them.
struct AppIo {
    read: ReadHalf<DuplexStream>,
    write: WriteHalf<DuplexStream>,
}

/// What a stream's task runs with.
pub struct Driven {
    pub stream: Stream,
    pub events: mpsc::UnboundedReceiver<Event>,
    pub side: Side,
    /// Changes whenever the link's routes do; closed when the link closes.
    pub changes: watch::Receiver<u64>,
    pub config: Arc<ResumeConfig>,
}

/// Move one stream's bytes between the application and its carriers until
/// it is done or fails.
// One state machine over the stream's every input (the application, the
// carrier, new carriers, route changes, the resume deadline); split up, its
// branches would share all of its state through arguments.
#[allow(clippy::too_many_lines)]
async fn drive(driven: Driven, mut app: AppIo) -> Ending {
    let Driven {
        mut stream,
        mut events,
        mut side,
        mut changes,
        config,
    } = driven;
    let window = config.resume_window;
    let mut buffer = vec![0; MAX_FRAME];
    let mut freed = stream.ledger.freed.subscribe();
    let mut link_closed = false;
    let mut backoff = REOPEN_BACKOFF_MIN;
    loop {
        if stream.done() {
            if let Some(current) = &stream.current {
                current.out.finish();
            }
            return Ending::Done;
        }
        // Bytes held back go out as soon as there is room.
        if stream.can_take()
            && let Some(parked) = stream.parked.take()
        {
            stream.wrote(&parked);
            continue;
        }
        stream.set_held(stream.parked.is_some());
        // Tell the application the peer finished, once it read everything.
        if !stream.app_shut
            && stream.pending.is_empty()
            && stream.peer_end == Some(stream.delivered)
        {
            let _ = app.write.shutdown().await;
            stream.app_shut = true;
            stream.ack();
            continue;
        }
        let deadline = stream.lost_at.map(|lost_at| lost_at + window);
        if link_closed && stream.current.is_none() && !stream.reopening {
            return Ending::Failed(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the link closed",
            ));
        }
        let can_take = stream.can_take();
        // With no room, one read more is held back, so the stream knows
        // (and reports) that the application has data waiting.
        let can_read = can_take || (!stream.app_done() && stream.parked.is_none());
        let budget_wait = stream.waits_for_budget();
        let writable = !stream.pending.is_empty();
        let opener = matches!(side, Side::Opener(_));
        switchy_async::select! {
            read = app.read.read(&mut buffer), if can_read => match read {
                Ok(0) | Err(_) => stream.finished_writing(),
                Ok(count) if can_take => stream.wrote(&buffer[..count]),
                Ok(count) => stream.parked = Some(buffer[..count].to_vec()),
            },
            written = app.write.write(stream.pending.as_slices().0), if writable => match written {
                Ok(count) if count > 0 => stream.read_by_app(count),
                _ => {
                    // The application dropped its end.
                    stream.send(&Frame::Reset);
                    return Ending::Failed(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "the application closed the stream",
                    ));
                }
            },
            event = events.recv() => {
                let Some(event) = event else {
                    // Unreachable: the stream holds a sender.
                    return Ending::Failed(io::Error::other("the stream's events ended"));
                };
                match event {
                    Event::Frame(generation, frame) => {
                        if stream.current.as_ref().is_some_and(|current| current.generation == generation) {
                            match stream.frame(frame) {
                                Ok(None) => {}
                                Ok(Some(ending)) => return ending,
                                Err(error) => {
                                    stream.send(&Frame::Reset);
                                    return Ending::Failed(error);
                                }
                            }
                        }
                    }
                    Event::Lost(generation, error) => {
                        if stream.current.as_ref().is_some_and(|current| current.generation == generation) {
                            log::debug!("resumable stream: carrier lost: {error}");
                            stream.lose();
                            if let Side::Opener(opener) = &side
                                && !stream.reopening
                            {
                                start_reopen(&mut stream, opener, Duration::ZERO, &config);
                            }
                        }
                    }
                    Event::Opened(result) => {
                        stream.reopening = false;
                        match result {
                            Ok((carrier, received)) => {
                                backoff = REOPEN_BACKOFF_MIN;
                                if let Err(error) = stream.attach(carrier, received, false) {
                                    stream.send(&Frame::Reset);
                                    return Ending::Failed(error);
                                }
                            }
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                                // The acceptor finished: it had everything,
                                // the end included, if this side had too.
                                if stream.app_done() && stream.app_shut {
                                    return Ending::Done;
                                }
                                return Ending::Failed(error);
                            }
                            Err(error) => {
                                log::debug!("resumable stream: reopening failed: {error}");
                                if stream.current.is_none()
                                    && let Side::Opener(opener) = &side
                                    && !link_closed
                                {
                                    start_reopen(&mut stream, opener, backoff, &config);
                                    backoff = (backoff * 2).min(REOPEN_BACKOFF_MAX);
                                }
                            }
                        }
                    }
                }
            },
            attach = next_attach(&mut side), if !opener => match attach {
                Some(Attach { carrier, received }) => {
                    if let Err(error) = stream.attach(carrier, received, true) {
                        stream.send(&Frame::Reset);
                        return Ending::Failed(error);
                    }
                }
                None => link_closed = true,
            },
            _ = freed.changed(), if budget_wait => {
                // Acknowledgements freed some of the link's budget.
            },
            routes = changes.changed(), if !link_closed => {
                if routes.is_err() {
                    link_closed = true;
                } else if let Side::Opener(opener) = &side
                    && !stream.reopening
                    && let Some(current) = &stream.current
                    && opener.current_route().is_some_and(|route| route != current.route)
                {
                    // The link moved: follow it, make-before-break.
                    start_reopen(&mut stream, opener, Duration::ZERO, &config);
                }
            },
            () = sleep_until_deadline(deadline), if deadline.is_some() => {
                return Ending::Failed(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "no carrier came back within the resume window",
                ));
            },
        }
    }
}

async fn next_attach(side: &mut Side) -> Option<Attach> {
    match side {
        Side::Acceptor(attaches) => attaches.recv().await,
        Side::Opener(_) => std::future::pending().await,
    }
}

async fn sleep_until_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// Open a carrier for `stream` after `delay`, reporting how it went as
/// [`Event::Opened`].
fn start_reopen(
    stream: &mut Stream,
    opener: &Arc<dyn Opener>,
    delay: Duration,
    config: &Arc<ResumeConfig>,
) {
    stream.reopening = true;
    let header = stream.resume_header();
    let events = stream.events.clone();
    let opener = Arc::clone(opener);
    let config = Arc::clone(config);
    drop(spawn(async move {
        if !delay.is_zero() {
            sleep(delay).await;
        }
        let result = reopen(opener, header, &config).await;
        let _ = events.send(Event::Opened(result));
    }));
}

/// Run a stream's task over `app`; `on_end` runs when it ends.
pub fn spawn_stream(driven: Driven, app: DuplexStream, on_end: impl FnOnce() + Send + 'static) {
    let (read, write) = switchy_async::io::split(app);
    drop(spawn(async move {
        let ending = drive(driven, AppIo { read, write }).await;
        if let Ending::Failed(error) = ending {
            log::debug!("resumable stream failed: {error}");
        }
        on_end();
    }));
}

#[cfg(test)]
mod outbox_tests {
    use super::*;

    fn written(out: &Outbox, ack_first: bool) -> Option<(Vec<u8>, bool)> {
        match out.next(ack_first).0 {
            Next::Write(bytes, ack) => Some((bytes, ack)),
            Next::Finish | Next::Wait => None,
        }
    }

    #[test]
    fn acknowledgements_coalesce_into_the_newest() {
        let out = Outbox::new(1024);
        for delivered in 0..10_000_u32 {
            out.ack(delivered.to_be_bytes().to_vec());
        }
        assert_eq!(
            written(&out, false),
            Some((9999_u32.to_be_bytes().to_vec(), true))
        );
        assert!(written(&out, false).is_none());
    }

    #[test]
    fn frames_go_in_order_with_an_ack_after_each() {
        let out = Outbox::new(1024);
        assert!(out.push(b"reply".to_vec()));
        assert!(out.push(b"data".to_vec()));
        out.ack(b"ack".to_vec());
        assert_eq!(written(&out, false), Some((b"reply".to_vec(), false)));
        assert_eq!(written(&out, true), Some((b"ack".to_vec(), true)));
        assert_eq!(written(&out, false), Some((b"data".to_vec(), false)));
        out.finish();
        assert!(matches!(out.next(true).0, Next::Finish));
    }

    #[switchy_async::test]
    async fn a_queue_past_its_cap_is_refused_and_a_retired_one_dropped() {
        let out = Outbox::new(8);
        assert!(out.push(vec![0; 6]));
        assert!(!out.push(vec![0; 6]));
        out.ack(b"ack".to_vec());
        out.release(true, Duration::from_secs(1));
        let (next, released) = out.next(false);
        assert!(matches!(next, Next::Finish));
        assert!(released.is_some());
        // Pushes after it is done go nowhere, without complaint.
        assert!(out.push(vec![0; 64]));
    }
}
