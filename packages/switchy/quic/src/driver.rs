//! The task that carries datagrams between a socket and a [`Core`].

use std::collections::{BTreeMap, VecDeque};
use std::future::{Future, poll_fn};
use std::io;
use std::net::SocketAddr;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use switchy_async::io::ReadBuf;
use switchy_udp::UdpSocket;

use crate::core::{Closed, Core, Event, Id, StreamEvent};
use crate::error::Error;

/// Datagrams handled before others get their turn.
const TURN: usize = 64;
/// Larger ones are not sent to us: we say so in the handshake.
const RECEIVE: usize = 2048;

/// What became of a stream at the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    NotYet,
    /// It has everything.
    Delivered,
    /// It stopped reading, with this code.
    Stopped(u64),
}

/// What waits for something of one connection.
#[derive(Default)]
pub struct Waiting {
    pub is_connected: bool,
    /// Whether it was begun by the peer.
    is_theirs: bool,
    pub closed: Option<Error>,
    /// Whether nobody has it any more.
    pub is_dropped: bool,
    /// Those who wait for it to connect, to close, or for streams.
    pub any: Vec<Waker>,
    pub readers: BTreeMap<u64, Waker>,
    pub writers: BTreeMap<u64, Waker>,
    /// What became of each stream that is written to.
    pub ends: BTreeMap<u64, End>,
    /// The number of the next stream of the peer that is accepted, of those both send on.
    pub next_accepted: u64,
}

impl Waiting {
    /// Move all who wait to `woken`.
    fn wake_all(&mut self, woken: &mut Vec<Waker>) {
        woken.append(&mut self.any);
        woken.extend(std::mem::take(&mut self.readers).into_values());
        woken.extend(std::mem::take(&mut self.writers).into_values());
    }

    fn take(&mut self, event: StreamEvent, woken: &mut Vec<Waker>) {
        match event {
            StreamEvent::Opened(_) | StreamEvent::MayOpen(_) => woken.append(&mut self.any),
            StreamEvent::Readable(stream) => woken.extend(self.readers.remove(&stream)),
            StreamEvent::Writable(stream) => woken.extend(self.writers.remove(&stream)),
            StreamEvent::Stopped(stream, code) => self.end(stream, End::Stopped(code), woken),
            StreamEvent::Delivered(stream) => self.end(stream, End::Delivered, woken),
        }
    }

    fn end(&mut self, stream: u64, how: End, woken: &mut Vec<Waker>) {
        // (What the peer does to a stream that is not accepted yet is of interest once it is.)
        let is_to_come = (stream & 3 == u64::from(!self.is_theirs)) && stream >= self.next_accepted;
        if is_to_come || self.ends.contains_key(&stream) {
            self.ends.insert(stream, how);
            woken.append(&mut self.any);
        }
        woken.extend(self.writers.remove(&stream));
    }
}

/// Wake `waker` too, unless it is among `wakers` already.
pub fn register(wakers: &mut Vec<Waker>, waker: &Waker) {
    if !wakers.iter().any(|known| known.will_wake(waker)) {
        wakers.push(waker.clone());
    }
}

pub struct State {
    pub core: Box<dyn Core>,
    pub connections: BTreeMap<Id, Waiting>,
    /// Clients that connected and are not accepted yet.
    pub incoming: VecDeque<Id>,
    pub acceptors: Vec<Waker>,
    driver: Option<Waker>,
    /// Whether there is work for a driver that is not waiting.
    has_work: bool,
    /// Whether nobody has the endpoint any more.
    pub is_dropped: bool,
    pub closed: Option<Error>,
    /// Those to wake once the state is not locked any more (see [`Locked`]).
    pub woken: Vec<Waker>,
}

impl State {
    pub fn wake_driver(&mut self) {
        self.has_work = true;
        self.woken.extend(self.driver.take());
    }

    /// Why nothing works any more on the connection `id`.
    pub fn closed(&self, id: Id) -> Option<Error> {
        self.connections.get(&id).map_or_else(
            || Some(self.closed.clone().unwrap_or(Error::Closed(Closed::Here))),
            |connection| connection.closed.clone(),
        )
    }

    fn take_events(&mut self) {
        while let Some((id, event)) = self.core.event() {
            let is_new = !self.connections.contains_key(&id);
            let connection = self.connections.entry(id).or_default();
            match event {
                Event::Connected => {
                    connection.is_connected = true;
                    self.woken.append(&mut connection.any);
                    // (Those begun here are known already.)
                    if is_new {
                        connection.is_theirs = true;
                        self.incoming.push_back(id);
                        self.woken.append(&mut self.acceptors);
                    }
                }
                Event::Stream(event) => connection.take(event, &mut self.woken),
                Event::Closed(why) => {
                    connection.closed = Some(why.into());
                    connection.wake_all(&mut self.woken);
                    if connection.is_dropped || is_new {
                        self.connections.remove(&id);
                    }
                }
            }
        }
    }

    /// Nothing can be sent or received any more.
    fn fail(&mut self, error: &Error) {
        self.closed.get_or_insert_with(|| error.clone());
        for connection in self.connections.values_mut() {
            connection.closed.get_or_insert_with(|| error.clone());
            connection.wake_all(&mut self.woken);
        }
        self.woken.append(&mut self.acceptors);
    }
}

pub struct Shared {
    state: Mutex<State>,
    pub local: SocketAddr,
}

impl Shared {
    pub fn lock(&self) -> Locked<'_> {
        Locked(Some(
            self.state.lock().unwrap_or_else(PoisonError::into_inner),
        ))
    }
}

/// The locked state. Who is to be woken is woken once it is unlocked: a runtime that ends
/// cancels a task that is woken there and then, which drops the task's streams, and those lock
/// the state.
pub struct Locked<'a>(Option<MutexGuard<'a, State>>);

impl Deref for Locked<'_> {
    type Target = State;

    fn deref(&self) -> &State {
        self.0.as_ref().expect("it is locked until dropped")
    }
}

impl DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut State {
        self.0.as_mut().expect("it is locked until dropped")
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        let woken = (self.0.take()).map_or_default(|mut state| std::mem::take(&mut state.woken));
        woken.into_iter().for_each(Waker::wake);
    }
}

/// Start carrying datagrams for `core`. If `peer` is given, `socket` is connected to it.
pub fn start(
    core: Box<dyn Core>,
    socket: UdpSocket,
    peer: Option<SocketAddr>,
) -> io::Result<Arc<Shared>> {
    let shared = Arc::new(Shared {
        local: socket.local_addr()?,
        state: Mutex::new(State {
            core,
            connections: BTreeMap::new(),
            incoming: VecDeque::new(),
            acceptors: Vec::new(),
            driver: None,
            has_work: false,
            is_dropped: false,
            closed: None,
            woken: Vec::new(),
        }),
    });
    let mut driver = Driver {
        shared: shared.clone(),
        socket,
        peer,
        sleep: None,
        buffer: vec![0; RECEIVE],
        out: Vec::with_capacity(RECEIVE),
        unsent: None,
    };
    switchy_async::task::spawn(async move { poll_fn(|cx| driver.poll(cx)).await });
    Ok(shared)
}

struct Driver {
    shared: Arc<Shared>,
    socket: UdpSocket,
    peer: Option<SocketAddr>,
    sleep: Option<(Instant, Pin<Box<switchy_async::time::Sleep>>)>,
    buffer: Vec<u8>,
    out: Vec<u8>,
    /// Whom `out` is still to be sent to.
    unsent: Option<SocketAddr>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        // (Its runtime may end before those who use it.)
        self.shared.lock().fail(&Error::Endpoint);
    }
}

impl Driver {
    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        let shared = self.shared.clone();
        let mut state = shared.lock();
        state.has_work = false;
        loop {
            let has_received = match self.receive(&mut state, cx) {
                Ok(has_received) => has_received,
                Err(error) => {
                    state.fail(&error.into());
                    return Poll::Ready(());
                }
            };
            let now = crate::now();
            if state.core.timeout().is_some_and(|time| time <= now) {
                state.core.on_timeout(now);
            }
            let has_sent = match self.transmit(&mut state, now, cx) {
                Ok(has_sent) => has_sent,
                Err(error) => {
                    state.fail(&error.into());
                    return Poll::Ready(());
                }
            };
            state.take_events();
            if state.is_dropped && state.core.is_empty() {
                return Poll::Ready(());
            }
            if has_received || has_sent {
                // (There may be more: let others have their turn first.)
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if !self.is_due(state.core.timeout(), now, cx) {
                break;
            }
        }
        state.driver = Some(cx.waker().clone());
        if state.has_work {
            state.wake_driver();
        }
        Poll::Pending
    }

    /// Wait until `time`. Returns whether that is past.
    fn is_due(&mut self, time: Option<Instant>, now: Instant, cx: &mut Context<'_>) -> bool {
        let Some(time) = time else {
            self.sleep = None;
            return false;
        };
        if self.sleep.as_ref().is_none_or(|(until, _)| *until != time) {
            let wait = time.saturating_duration_since(now);
            self.sleep = Some((time, Box::pin(switchy_async::time::sleep(wait))));
        }
        let is_due = self
            .sleep
            .as_mut()
            .is_some_and(|(_, sleep)| sleep.as_mut().poll(cx).is_ready());
        if is_due {
            self.sleep = None;
        }
        is_due
    }

    /// Take in what came. Returns whether there may be more.
    fn receive(&mut self, state: &mut State, cx: &mut Context<'_>) -> io::Result<bool> {
        for _ in 0..TURN {
            let mut buffer = ReadBuf::new(&mut self.buffer);
            let from = if let Some(peer) = self.peer {
                self.socket.poll_recv(cx, &mut buffer).map_ok(|()| peer)
            } else {
                self.socket.poll_recv_from(cx, &mut buffer)
            };
            match from {
                Poll::Ready(Ok(from)) => {
                    let length = buffer.filled().len();
                    let now = crate::now();
                    state.core.receive(now, from, &mut self.buffer[..length]);
                }
                Poll::Ready(Err(error)) if self.is_harmless(&error) => {}
                Poll::Ready(Err(error)) => return Err(error),
                Poll::Pending => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Whether an error says something of one peer (of many) or datagram, not of the socket.
    fn is_harmless(&self, error: &io::Error) -> bool {
        use io::ErrorKind as Kind;
        match error.kind() {
            Kind::Interrupted | Kind::WouldBlock => true,
            Kind::ConnectionRefused
            | Kind::ConnectionReset
            | Kind::HostUnreachable
            | Kind::NetworkUnreachable
            | Kind::PermissionDenied => self.peer.is_none(),
            _ => false,
        }
    }

    /// Send what there is to send. Returns whether there may be more.
    fn transmit(
        &mut self,
        state: &mut State,
        now: Instant,
        cx: &mut Context<'_>,
    ) -> io::Result<bool> {
        for _ in 0..TURN {
            let to = match self.unsent.take() {
                Some(to) => to,
                None => match state.core.transmit(now, &mut self.out) {
                    Some(to) => to,
                    None => return Ok(false),
                },
            };
            let sent = if self.peer.is_some() {
                self.socket.poll_send(cx, &self.out)
            } else {
                self.socket.poll_send_to(cx, &self.out, to)
            };
            match sent {
                Poll::Ready(Ok(_)) => {}
                Poll::Pending => {
                    self.unsent = Some(to);
                    return Ok(false);
                }
                Poll::Ready(Err(error)) if self.is_harmless(&error) => {}
                // (Out of buffers, or too large a datagram: as if it was lost.)
                Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::Other => {}
                Poll::Ready(Err(error)) => return Err(error),
            }
        }
        Ok(true)
    }
}
