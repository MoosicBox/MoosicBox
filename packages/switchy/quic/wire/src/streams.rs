//! The streams of a connection and how much may be sent on them (RFC 9000 sections 2 to 4).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;

use crate::buffer::{Receiving, Sending};
use crate::crypto::Side;
use crate::error::Code;
use crate::frame::{Direction, Frame};
use crate::params::Parameters;
use crate::varint;

/// Room for the largest frame that is not a stream's data.
const CONTROL: usize = 32;

/// What happened to a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEvent {
    /// The peer opened streams: see [`crate::endpoint::Endpoint::accept_stream`].
    Opened(Direction),
    /// More streams may be opened.
    MayOpen(Direction),
    /// A read that had to wait may go on.
    Readable(u64),
    /// A write that had to wait may go on.
    Writable(u64),
    /// The peer stopped reading, with this code.
    Stopped(u64, u64),
    /// The peer has everything that was sent.
    Delivered(u64),
}

/// Why nothing was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    /// Nothing is there yet.
    #[error("nothing to read yet")]
    Blocked,
    /// The peer abandoned the stream, with this code.
    #[error("the peer reset the stream with code {0}")]
    Reset(u64),
    /// It was read to its end, stopped, or never there.
    #[error("the stream is closed")]
    Closed,
}

/// Why nothing was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WriteError {
    /// There is no room yet.
    #[error("no room to write yet")]
    Blocked,
    /// The peer stopped reading, with this code.
    #[error("the peer stopped the stream with code {0}")]
    Stopped(u64),
    /// It was finished, reset, or never there.
    #[error("the stream is closed")]
    Closed,
}

/// What a sent packet said about streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Data(u64, Range<u64>, bool),
    Reset(u64),
    Stop(u64),
    MaxData,
    MaxStreamData(u64),
    MaxStreams(Direction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fin {
    Open,
    /// The end is to be sent.
    Queued,
    Sent,
    Acked,
}

#[derive(Debug)]
struct Outgoing {
    data: Sending,
    limit: u64,
    fin: Fin,
    reset: Option<u64>,
    stopped: Option<u64>,
    /// Whether it is in the queue of those with something to send.
    queued: bool,
    /// Whether a write waits.
    waiting: bool,
}

#[derive(Debug, Default)]
struct Incoming {
    data: Receiving,
    /// The end of what was received.
    highest: u64,
    limit: u64,
    /// Where the stream ends, once that is known.
    end: Option<u64>,
    reset: Option<u64>,
    stopped: Option<u64>,
    /// Whether a read waits.
    waiting: bool,
}

#[derive(Debug, Default)]
struct Stream {
    send: Option<Outgoing>,
    receive: Option<Incoming>,
}

/// What this side allows the other.
#[derive(Debug, Clone, Copy)]
pub struct Windows {
    pub connection: u64,
    pub stream: u64,
    /// Bytes that are kept to be sent again.
    pub send: u64,
    pub both: u64,
    pub one: u64,
}

/// The streams of one direction that one side opens.
#[derive(Debug, Default, Clone, Copy)]
struct Count {
    opened: u64,
    /// Those the caller took (of the peer's).
    accepted: u64,
    limit: u64,
    /// Whether the caller waits for one.
    waiting: bool,
}

#[derive(Debug)]
pub struct Streams {
    side: Side,
    windows: Windows,
    all: BTreeMap<u64, Stream>,
    ours: [Count; 2],
    theirs: [Count; 2],
    /// How much of each kind of stream the peer lets us send at first: those we open, those it
    /// opens, those in one direction.
    initial: [u64; 3],
    /// The streams with something to send, in turns.
    queue: VecDeque<u64>,
    /// What may be sent on all streams, and what was written.
    limit: u64,
    written: u64,
    /// What is kept of it.
    kept: u64,
    /// What was received on all streams, what of it is done with, and what may be.
    received: u64,
    consumed: u64,
    granted: u64,
    // What to send.
    resets: BTreeSet<u64>,
    stops: BTreeSet<u64>,
    grants: BTreeSet<u64>,
    grant_data: bool,
    grant_more: [bool; 2],
    blocked_data: Option<u64>,
    blocked: BTreeMap<u64, u64>,
    pub events: VecDeque<StreamEvent>,
}

const fn index(direction: Direction) -> usize {
    match direction {
        Direction::Both => 0,
        Direction::One => 1,
    }
}

const fn direction_of(id: u64) -> Direction {
    if id & 2 == 0 {
        Direction::Both
    } else {
        Direction::One
    }
}

impl Outgoing {
    const fn new(limit: u64) -> Self {
        Self {
            data: Sending::new(),
            limit,
            fin: Fin::Open,
            reset: None,
            stopped: None,
            queued: false,
            waiting: false,
        }
    }

    fn has_more(&self) -> bool {
        self.reset.is_none() && (self.data.has_more() || self.fin == Fin::Queued)
    }
}

impl Incoming {
    fn new(limit: u64) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    /// Whether a read has an answer.
    fn is_ready(&self) -> bool {
        self.data.is_readable() || self.reset.is_some() || self.end == Some(self.data.position())
    }
}

impl Streams {
    pub fn new(side: Side, windows: Windows) -> Self {
        let theirs = |limit| Count {
            limit,
            ..Count::default()
        };
        Self {
            side,
            windows,
            all: BTreeMap::new(),
            ours: [Count::default(); 2],
            theirs: [theirs(windows.both), theirs(windows.one)],
            initial: [0; 3],
            queue: VecDeque::new(),
            limit: 0,
            written: 0,
            kept: 0,
            received: 0,
            consumed: 0,
            granted: windows.connection,
            resets: BTreeSet::new(),
            stops: BTreeSet::new(),
            grants: BTreeSet::new(),
            grant_data: false,
            grant_more: [false; 2],
            blocked_data: None,
            blocked: BTreeMap::new(),
            events: VecDeque::new(),
        }
    }

    /// The peer said what it allows.
    pub fn set_peer(&mut self, peer: &Parameters) {
        self.limit = peer.max_data;
        self.initial = [
            peer.max_stream_data_remote,
            peer.max_stream_data_local,
            peer.max_stream_data_one,
        ];
        for (direction, limit) in [
            (Direction::Both, peer.max_streams_both),
            (Direction::One, peer.max_streams_one),
        ] {
            self.allow_streams(direction, limit);
        }
    }

    const fn is_ours(&self, id: u64) -> bool {
        (id & 1 == 0) == matches!(self.side, Side::Client)
    }

    const fn id(&self, ours: bool, direction: Direction, number: u64) -> u64 {
        let by_server = matches!(self.side, Side::Server) == ours;
        number << 2 | (index(direction) as u64) << 1 | by_server as u64
    }

    fn create(&mut self, id: u64) {
        let ours = self.is_ours(id);
        let one = direction_of(id) == Direction::One;
        let send = match (ours, one) {
            (true, false) => Some(self.initial[0]),
            (false, false) => Some(self.initial[1]),
            (true, true) => Some(self.initial[2]),
            (false, true) => None,
        };
        let stream = Stream {
            send: send.map(Outgoing::new),
            receive: (!(ours && one)).then(|| Incoming::new(self.windows.stream)),
        };
        self.all.insert(id, stream);
    }

    // What the caller does.

    /// Open a stream; `None` (and an event later) if the peer allows no more.
    pub fn open(&mut self, direction: Direction) -> Option<u64> {
        let count = &mut self.ours[index(direction)];
        if count.opened >= count.limit {
            count.waiting = true;
            return None;
        }
        let number = count.opened;
        count.opened += 1;
        let id = self.id(true, direction, number);
        self.create(id);
        Some(id)
    }

    /// The next stream the peer opened.
    pub const fn accept(&mut self, direction: Direction) -> Option<u64> {
        let count = &mut self.theirs[index(direction)];
        if count.accepted >= count.opened {
            return None;
        }
        let number = count.accepted;
        count.accepted += 1;
        Some(self.id(false, direction, number))
    }

    pub fn write(&mut self, id: u64, bytes: &[u8]) -> Result<usize, WriteError> {
        let stream = self.all.get_mut(&id).ok_or(WriteError::Closed)?;
        let send = stream.send.as_mut().ok_or(WriteError::Closed)?;
        if let Some(code) = send.stopped {
            return Err(WriteError::Stopped(code));
        }
        if send.fin != Fin::Open || send.reset.is_some() {
            return Err(WriteError::Closed);
        }
        if bytes.is_empty() {
            return Ok(0);
        }
        let of_stream = send.limit - send.data.end();
        let of_connection = self.limit - self.written;
        let of_memory = self.windows.send.saturating_sub(self.kept);
        let room = of_stream.min(of_connection).min(of_memory);
        if room == 0 {
            send.waiting = true;
            if of_stream == 0 {
                self.blocked.insert(id, send.limit);
            }
            if of_connection == 0 {
                self.blocked_data = Some(self.limit);
            }
            return Err(WriteError::Blocked);
        }
        let count = usize::try_from(room).map_or(bytes.len(), |room| room.min(bytes.len()));
        send.data.write(&bytes[..count]);
        self.written += count as u64;
        self.kept += count as u64;
        self.enqueue(id);
        Ok(count)
    }

    /// End the stream.
    pub fn finish(&mut self, id: u64) -> Result<(), WriteError> {
        let stream = self.all.get_mut(&id).ok_or(WriteError::Closed)?;
        let send = stream.send.as_mut().ok_or(WriteError::Closed)?;
        if let Some(code) = send.stopped {
            return Err(WriteError::Stopped(code));
        }
        if send.fin != Fin::Open || send.reset.is_some() {
            return Err(WriteError::Closed);
        }
        send.fin = Fin::Queued;
        self.enqueue(id);
        Ok(())
    }

    /// Abandon what is sent.
    pub fn reset(&mut self, id: u64, code: u64) -> Result<(), WriteError> {
        let stream = self.all.get_mut(&id).ok_or(WriteError::Closed)?;
        let send = stream.send.as_mut().ok_or(WriteError::Closed)?;
        if send.fin == Fin::Acked || send.reset.is_some() {
            return Err(WriteError::Closed);
        }
        send.reset = Some(code);
        self.kept -= send.data.clear() as u64;
        self.resets.insert(id);
        self.blocked.remove(&id);
        self.wake_writers();
        Ok(())
    }

    /// Read what is there. No bytes (for a buffer with room) are the end.
    pub fn read(&mut self, id: u64, out: &mut [u8]) -> Result<usize, ReadError> {
        let stream = self.all.get_mut(&id).ok_or(ReadError::Closed)?;
        let receive = stream.receive.as_mut().ok_or(ReadError::Closed)?;
        if receive.stopped.is_some() {
            return Err(ReadError::Closed);
        }
        if let Some(code) = receive.reset {
            stream.receive = None;
            self.drop_if_done(id);
            return Err(ReadError::Reset(code));
        }
        if out.is_empty() {
            return Ok(0);
        }
        let count = receive.data.read(out);
        if count == 0 {
            if receive.end != Some(receive.data.position()) {
                receive.waiting = true;
                return Err(ReadError::Blocked);
            }
            stream.receive = None;
            self.drop_if_done(id);
            return Ok(0);
        }
        let window = self.windows.stream;
        let next = receive.data.position() + window;
        if receive.end.is_none() && next - receive.limit >= window / 4 {
            self.grants.insert(id);
        }
        self.consume(count as u64);
        Ok(count)
    }

    /// Read no more.
    pub fn stop(&mut self, id: u64, code: u64) -> Result<(), ReadError> {
        let stream = self.all.get_mut(&id).ok_or(ReadError::Closed)?;
        let receive = stream.receive.as_mut().ok_or(ReadError::Closed)?;
        if receive.stopped.is_some() {
            return Err(ReadError::Closed);
        }
        let unread = receive.highest - receive.data.position();
        let is_over = receive.reset.is_some() || receive.end == Some(receive.highest);
        if receive.reset.is_none() {
            self.consume(unread);
        }
        let stream = self.all.get_mut(&id).ok_or(ReadError::Closed)?;
        self.grants.remove(&id);
        if is_over {
            stream.receive = None;
            self.drop_if_done(id);
        } else if let Some(receive) = &mut stream.receive {
            receive.data.clear();
            receive.stopped = Some(code);
            self.stops.insert(id);
        }
        Ok(())
    }

    // What the peer does.

    /// The stream of a frame from the peer: `None` if it is over. `sends` is whether the frame
    /// comes from the side that sends on it.
    fn find(&mut self, id: u64, sends: bool) -> Result<Option<&mut Stream>, Code> {
        let ours = self.is_ours(id);
        let direction = direction_of(id);
        if direction == Direction::One && ours == sends {
            return Err(Code::StreamState);
        }
        let number = id >> 2;
        if ours {
            if number >= self.ours[index(direction)].opened {
                return Err(Code::StreamState);
            }
        } else {
            let count = self.theirs[index(direction)];
            if number >= count.limit {
                return Err(Code::StreamLimit);
            }
            if number >= count.opened {
                for number in count.opened..=number {
                    self.create(self.id(false, direction, number));
                }
                self.theirs[index(direction)].opened = number + 1;
                self.events.push_back(StreamEvent::Opened(direction));
            }
        }
        Ok(self.all.get_mut(&id))
    }

    /// Take in a frame about streams. Returns whether it was one.
    pub fn receive(&mut self, frame: &Frame<'_>) -> Result<bool, Code> {
        match *frame {
            Frame::Stream {
                id,
                offset,
                data,
                fin,
            } => self.data(id, offset, data, fin)?,
            Frame::ResetStream {
                id,
                code,
                final_size,
            } => self.was_reset(id, code, final_size)?,
            Frame::StopSending { id, code } => {
                let stream = self.find(id, false)?;
                if let Some(send) = stream.and_then(|stream| stream.send.as_mut())
                    && send.stopped.is_none()
                    && send.fin != Fin::Acked
                {
                    send.stopped = Some(code);
                    self.events.push_back(StreamEvent::Stopped(id, code));
                    // (Which is to be answered with a reset, if it is not one already.)
                    let _ = self.reset(id, code);
                }
            }
            Frame::MaxData(limit) => {
                self.limit = self.limit.max(limit);
                self.wake_writers();
            }
            Frame::MaxStreamData { id, limit } => {
                let stream = self.find(id, false)?;
                if let Some(send) = stream.and_then(|stream| stream.send.as_mut())
                    && limit > send.limit
                {
                    send.limit = limit;
                    self.wake_writers();
                }
            }
            Frame::MaxStreams { direction, limit } => self.allow_streams(direction, limit),
            Frame::StreamDataBlocked { id, .. } => {
                self.find(id, true)?;
            }
            Frame::DataBlocked(_) | Frame::StreamsBlocked { .. } => {}
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn data(&mut self, id: u64, offset: u64, data: &[u8], fin: bool) -> Result<(), Code> {
        let room = self.granted - self.received;
        let stream = self.find(id, true)?;
        let Some(receive) = stream.and_then(|stream| stream.receive.as_mut()) else {
            return Ok(());
        };
        let end = offset + data.len() as u64;
        let new = end.saturating_sub(receive.highest);
        match receive.end {
            Some(known) if end > known || fin && end != known => return Err(Code::FinalSize),
            None if fin && end < receive.highest => return Err(Code::FinalSize),
            _ => {}
        }
        if end > receive.limit || new > room {
            return Err(Code::FlowControl);
        }
        receive.highest = receive.highest.max(end);
        if fin {
            receive.end = Some(end);
        }
        let is_stopped = receive.stopped.is_some();
        if receive.reset.is_none() && !is_stopped {
            receive
                .data
                .insert(offset, data)
                .map_err(|_| Code::Internal)?;
            if receive.waiting && receive.is_ready() {
                receive.waiting = false;
                self.events.push_back(StreamEvent::Readable(id));
            }
        }
        self.received += new;
        if is_stopped {
            self.consume(new);
            self.drop_stopped(id);
        }
        Ok(())
    }

    fn was_reset(&mut self, id: u64, code: u64, size: u64) -> Result<(), Code> {
        let room = self.granted - self.received;
        let stream = self.find(id, true)?;
        let Some(receive) = stream.and_then(|stream| stream.receive.as_mut()) else {
            return Ok(());
        };
        if size < receive.highest || receive.end.is_some_and(|end| end != size) {
            return Err(Code::FinalSize);
        }
        let new = size - receive.highest;
        if size > receive.limit || new > room {
            return Err(Code::FlowControl);
        }
        if receive.reset.is_some() {
            return Ok(());
        }
        let is_stopped = receive.stopped.is_some();
        // (What was stopped is counted already.)
        let unread = if is_stopped {
            new
        } else {
            size - receive.data.position()
        };
        receive.highest = size;
        receive.end = Some(size);
        receive.reset = Some(code);
        receive.data.clear();
        if receive.waiting {
            receive.waiting = false;
            self.events.push_back(StreamEvent::Readable(id));
        }
        self.grants.remove(&id);
        self.received += new;
        self.consume(unread);
        if is_stopped {
            self.drop_stopped(id);
        }
        Ok(())
    }

    fn allow_streams(&mut self, direction: Direction, limit: u64) {
        let count = &mut self.ours[index(direction)];
        if limit > count.limit {
            count.limit = limit;
            if count.waiting {
                count.waiting = false;
                self.events.push_back(StreamEvent::MayOpen(direction));
            }
        }
    }

    /// Tell writes that wait that there is room.
    fn wake_writers(&mut self) {
        if self.limit == self.written || self.kept >= self.windows.send {
            return;
        }
        for (id, stream) in &mut self.all {
            if let Some(send) = &mut stream.send
                && send.waiting
                && (send.limit > send.data.end() || send.reset.is_some())
            {
                send.waiting = false;
                self.events.push_back(StreamEvent::Writable(*id));
            }
        }
    }

    /// `count` received bytes no longer take room.
    const fn consume(&mut self, count: u64) {
        self.consumed += count;
        let next = self.consumed + self.windows.connection;
        if next - self.granted >= self.windows.connection / 4 {
            self.grant_data = true;
        }
    }

    /// A stream that was stopped is over once its end is known.
    fn drop_stopped(&mut self, id: u64) {
        if let Some(stream) = self.all.get_mut(&id)
            && let Some(receive) = &stream.receive
            && (receive.reset.is_some() || receive.end == Some(receive.highest))
        {
            stream.receive = None;
            self.stops.remove(&id);
            self.drop_if_done(id);
        }
    }

    fn drop_if_done(&mut self, id: u64) {
        let Some(stream) = self.all.get(&id) else {
            return;
        };
        if stream.send.is_some() || stream.receive.is_some() {
            return;
        }
        self.all.remove(&id);
        self.blocked.remove(&id);
        if !self.is_ours(id) {
            // Another may take its place.
            let direction = direction_of(id);
            self.theirs[index(direction)].limit += 1;
            self.grant_more[index(direction)] = true;
        }
    }

    // What packets carry.

    fn enqueue(&mut self, id: u64) {
        if let Some(send) = self.all.get_mut(&id).and_then(|it| it.send.as_mut())
            && send.has_more()
            && !send.queued
        {
            send.queued = true;
            self.queue.push_back(id);
        }
    }

    pub fn has_more(&self) -> bool {
        self.has_control() || !self.queue.is_empty()
    }

    fn has_control(&self) -> bool {
        self.grant_data
            || self.grant_more != [false; 2]
            || self.blocked_data.is_some()
            || !(self.grants.is_empty()
                && self.resets.is_empty()
                && self.stops.is_empty()
                && self.blocked.is_empty())
    }

    /// Append frames to `out` until it has `end` bytes or there is nothing more to say.
    pub fn fill(&mut self, out: &mut Vec<u8>, end: usize, records: &mut Vec<Record>) {
        while out.len() + CONTROL <= end
            && let Some((frame, record)) = self.next_control()
        {
            frame.put(out);
            records.extend(record);
        }
        while let Some(id) = self.queue.front().copied() {
            let Some(send) = self.all.get_mut(&id).and_then(|it| it.send.as_mut()) else {
                self.queue.pop_front();
                continue;
            };
            if !send.has_more() {
                send.queued = false;
                self.queue.pop_front();
                continue;
            }
            let offset = send.data.next_offset();
            let overhead = Frame::stream_overhead(id, offset);
            // (Pieces of a few bytes are not worth their frame, unless that is all.)
            let least = overhead + usize::from(send.data.has_more()) * send.data.len().min(32);
            if out.len() + least > end {
                return;
            }
            let range = send.data.take(end - out.len() - overhead);
            let fin = send.fin != Fin::Open && range.end == send.data.end();
            put_stream(out, id, &range, fin, &send.data);
            if fin && send.fin == Fin::Queued {
                send.fin = Fin::Sent;
            }
            records.push(Record::Data(id, range, fin));
            // The next one's turn.
            self.queue.pop_front();
            if send.has_more() {
                self.queue.push_back(id);
            } else {
                send.queued = false;
            }
        }
    }

    fn next_control(&mut self) -> Option<(Frame<'static>, Option<Record>)> {
        if self.grant_data {
            self.grant_data = false;
            self.granted = self.consumed + self.windows.connection;
            return Some((Frame::MaxData(self.granted), Some(Record::MaxData)));
        }
        for direction in [Direction::Both, Direction::One] {
            if std::mem::take(&mut self.grant_more[index(direction)]) {
                let limit = self.theirs[index(direction)].limit;
                let frame = Frame::MaxStreams { direction, limit };
                return Some((frame, Some(Record::MaxStreams(direction))));
            }
        }
        while let Some(id) = self.grants.pop_first() {
            let window = self.windows.stream;
            let stream = self.all.get_mut(&id);
            if let Some(receive) = stream.and_then(|stream| stream.receive.as_mut())
                && receive.end.is_none()
                && receive.stopped.is_none()
            {
                receive.limit = receive.data.position() + window;
                let limit = receive.limit;
                let frame = Frame::MaxStreamData { id, limit };
                return Some((frame, Some(Record::MaxStreamData(id))));
            }
        }
        while let Some(id) = self.resets.pop_first() {
            let stream = self.all.get(&id).and_then(|stream| stream.send.as_ref());
            if let Some(send) = stream
                && let Some(code) = send.reset
            {
                let final_size = send.data.end();
                let frame = Frame::ResetStream {
                    id,
                    code,
                    final_size,
                };
                return Some((frame, Some(Record::Reset(id))));
            }
        }
        while let Some(id) = self.stops.pop_first() {
            let stream = self.all.get(&id).and_then(|stream| stream.receive.as_ref());
            if let Some(code) = stream.and_then(|receive| receive.stopped) {
                return Some((Frame::StopSending { id, code }, Some(Record::Stop(id))));
            }
        }
        if let Some(limit) = self.blocked_data.take() {
            return Some((Frame::DataBlocked(limit), None));
        }
        let (id, limit) = self.blocked.pop_first()?;
        Some((Frame::StreamDataBlocked { id, limit }, None))
    }

    /// The peer has what `record` tells of.
    pub fn acked(&mut self, record: Record) {
        let (Record::Data(id, ..) | Record::Reset(id)) = record else {
            return;
        };
        let Some(stream) = self.all.get_mut(&id) else {
            return;
        };
        let Some(send) = &mut stream.send else {
            return;
        };
        let is_over = if let Record::Data(_, range, fin) = record {
            if send.reset.is_some() {
                return;
            }
            self.kept -= send.data.acked(range) as u64;
            if fin {
                send.fin = Fin::Acked;
            }
            let is_over = send.fin == Fin::Acked && send.data.is_empty();
            if is_over {
                self.events.push_back(StreamEvent::Delivered(id));
            }
            is_over
        } else {
            true
        };
        if is_over {
            stream.send = None;
            self.drop_if_done(id);
        }
        self.wake_writers();
    }

    /// What `record` tells of has to be said again.
    pub fn lost(&mut self, record: Record) {
        match record {
            Record::Data(id, range, fin) => {
                let stream = self
                    .all
                    .get_mut(&id)
                    .and_then(|stream| stream.send.as_mut());
                if let Some(send) = stream
                    && send.reset.is_none()
                {
                    send.data.lost(range);
                    if fin && send.fin == Fin::Sent {
                        send.fin = Fin::Queued;
                    }
                    self.enqueue(id);
                }
            }
            Record::Reset(id) => {
                self.resets.insert(id);
            }
            Record::Stop(id) => {
                self.stops.insert(id);
            }
            Record::MaxData => self.grant_data = true,
            Record::MaxStreamData(id) => {
                self.grants.insert(id);
            }
            Record::MaxStreams(direction) => self.grant_more[index(direction)] = true,
        }
    }
}

fn put_stream(out: &mut Vec<u8>, id: u64, range: &Range<u64>, fin: bool, from: &Sending) {
    let has_offset = range.start > 0;
    varint::put(out, 0x0a | u64::from(has_offset) << 2 | u64::from(fin));
    varint::put(out, id);
    if has_offset {
        varint::put(out, range.start);
    }
    varint::put(out, range.end - range.start);
    from.copy(range.clone(), out);
}
