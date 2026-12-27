//! Local sockets of a simulation run.
//!
//! A socket named by a path is an entry of the run's file system holding the socket's id, so
//! its lifetime, permissions and durability are the file system's. A named pipe lives in the
//! run's table of pipes. Both kinds work on any host.

use std::{
    collections::{BTreeMap, VecDeque},
    fmt, io,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
};

use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};
use switchy_fs::simulator::current_filesystem;
use switchy_simulation::process::Held;

use crate::Name;

/// How many bytes one direction of a connection holds before its writer waits.
pub const DEFAULT_BUFFER: usize = 8192;
/// How many connections wait to be accepted on a Unix socket before others are turned away.
pub const DEFAULT_BACKLOG: usize = 128;

/// Windows' `ERROR_PIPE_BUSY`.
const ERROR_PIPE_BUSY: i32 = 231;

/// The Unix system whose sockets [`Name::Path`] names, where they differ.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Personality {
    /// A peer that closes with data unread resets the connection: once what arrived is read,
    /// reading fails with [`io::ErrorKind::ConnectionReset`]. A connection beyond the backlog
    /// fails with [`io::ErrorKind::WouldBlock`].
    #[default]
    Linux,
    /// A peer's close always reads as the end. A connection beyond the backlog is refused.
    MacOs,
}

/// How often the run's sockets misbehave, each from `0.0` (never) to `1.0`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Faults {
    /// A read returns less than there is.
    pub short_read: f64,
    /// A write takes less than there is room for.
    pub short_write: f64,
    /// An accept fails as in a process out of file descriptors; the connection keeps waiting.
    pub accept: f64,
}

#[derive(Default)]
struct Settings {
    personality: Personality,
    faults: Faults,
    buffer: Option<usize>,
    backlog: Option<usize>,
}

/// The run's sockets.
#[derive(Default)]
struct Kernel {
    settings: Mutex<Settings>,
    /// Live listeners on paths, by the id their file system entries hold.
    sockets: Mutex<BTreeMap<u64, Arc<Queue>>>,
    /// Claimed pipe names (matched whatever their case, as Windows does).
    pipes: Mutex<BTreeMap<String, Pipe>>,
}

/// A claimed pipe name: it lasts until its last instance closes.
struct Pipe {
    instances: usize,
    /// Its listener's, while that lives.
    queue: Option<Arc<Queue>>,
}

struct Socket;
struct Connection;

fn kernel() -> Arc<Kernel> {
    switchy_simulation::state::<Kernel>()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Which Unix system the run's path-named sockets behave as.
pub fn set_personality(personality: Personality) {
    lock(&kernel().settings).personality = personality;
}

/// How the run's sockets misbehave from now on.
pub fn set_faults(faults: Faults) {
    lock(&kernel().settings).faults = faults;
}

/// How many bytes one direction of a connection made from now on holds.
///
/// # Panics
///
/// * If `bytes` is zero: nothing could ever be written
pub fn set_buffer(bytes: usize) {
    assert!(bytes > 0, "a connection must hold at least a byte");
    lock(&kernel().settings).buffer = Some(bytes);
}

/// How many connections wait on a Unix socket bound from now on.
pub fn set_backlog(connections: usize) {
    lock(&kernel().settings).backlog = Some(connections);
}

/// Whether a fault that happens at `rate` happens now.
fn strikes(rate: f64) -> bool {
    /// Rates are compared in parts of this.
    const PARTS: u32 = 1 << 24;
    if rate <= 0.0 {
        return false;
    }
    let draw = switchy_simulation::stream("switchy_local_socket")
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .below(u64::from(PARTS));
    // Below 2^24, so exact.
    u32::try_from(draw).is_ok_and(|draw| f64::from(draw) < rate * f64::from(PARTS))
}

/// From one to `most`, when a transfer is cut short at `rate`.
fn cut(most: usize, rate: f64) -> usize {
    if most > 1 && strikes(rate) {
        1 + switchy_simulation::stream("switchy_local_socket")
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .index(most - 1)
    } else {
        most
    }
}

/// Connections waiting to be accepted.
struct Queue {
    limit: usize,
    waiting: Mutex<Waiting>,
}

#[derive(Default)]
struct Waiting {
    streams: VecDeque<Stream>,
    acceptors: Vec<Waker>,
    closed: bool,
}

impl Queue {
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            waiting: Mutex::default(),
        })
    }

    /// Refuses what waits and whatever comes later.
    fn close(&self) {
        let streams = {
            let mut waiting = lock(&self.waiting);
            waiting.closed = true;
            std::mem::take(&mut waiting.streams)
        };
        // Outside the lock: closing a stream wakes its peer.
        drop(streams);
    }
}

/// One direction of a connection.
struct Channel {
    capacity: usize,
    state: Mutex<Flow>,
}

#[derive(Default)]
struct Flow {
    bytes: VecDeque<u8>,
    /// Its writer finished.
    ended: bool,
    /// Its reader is gone.
    unread: bool,
    /// Its writer closed with data of the other direction unread, on a system that says so.
    reset: bool,
    reader: Option<Waker>,
    writer: Option<Waker>,
}

impl Channel {
    fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            capacity,
            state: Mutex::default(),
        })
    }

    /// Its writer writes no more.
    fn finish(&self, reset: bool) {
        let reader = {
            let mut flow = lock(&self.state);
            flow.ended = true;
            flow.reset |= reset;
            flow.reader.take()
        };
        wake(reader);
    }
}

/// Wakes who waits, once the lock it was kept under is released.
fn wake(waker: Option<Waker>) {
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// A bound socket or claimed pipe name, accepting connections.
pub struct Listener {
    kernel: Arc<Kernel>,
    queue: Arc<Queue>,
    name: Bound,
    _open: Held,
}

/// What a listener is bound to.
#[derive(Clone)]
enum Bound {
    Socket(u64),
    Pipe(String),
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("Listener");
        match &self.name {
            Bound::Socket(id) => debug.field("socket", id),
            Bound::Pipe(name) => debug.field("pipe", name),
        };
        debug.finish_non_exhaustive()
    }
}

/// How pipe names are compared.
fn pipe_key(name: &str) -> String {
    name.to_lowercase()
}

impl Listener {
    /// Binds or claims `name`.
    ///
    /// Dropping the listener leaves a socket's path behind; a pipe's name is free again once
    /// the listener and every connection it accepted are dropped.
    ///
    /// # Errors
    ///
    /// * If the path exists ([`io::ErrorKind::AddrInUse`]) or cannot be created
    /// * If the pipe name is claimed ([`io::ErrorKind::PermissionDenied`])
    pub fn bind(name: &Name) -> io::Result<Self> {
        let kernel = kernel();
        match name {
            Name::Path(path) => {
                let id = switchy_simulation::next_id::<Socket>();
                switchy_fs::simulator::bind_socket(path, id).map_err(|error| {
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        io::Error::new(
                            io::ErrorKind::AddrInUse,
                            format!("address in use: {}", path.display()),
                        )
                    } else {
                        error
                    }
                })?;
                let backlog = lock(&kernel.settings).backlog.unwrap_or(DEFAULT_BACKLOG);
                let queue = Queue::new(backlog);
                lock(&kernel.sockets).insert(id, Arc::clone(&queue));
                Ok(Self::new(kernel, queue, Bound::Socket(id)))
            }
            Name::Pipe(name) => {
                let key = pipe_key(name);
                // One client may take the waiting instance before the server accepts it.
                let queue = Queue::new(1);
                {
                    let mut pipes = lock(&kernel.pipes);
                    if pipes.contains_key(&key) {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            format!("the pipe name {name} is claimed"),
                        ));
                    }
                    pipes.insert(
                        key.clone(),
                        Pipe {
                            instances: 1,
                            queue: Some(Arc::clone(&queue)),
                        },
                    );
                }
                Ok(Self::new(kernel, queue, Bound::Pipe(key)))
            }
        }
    }

    fn new(kernel: Arc<Kernel>, queue: Arc<Queue>, name: Bound) -> Self {
        let open = {
            let (kernel, queue, name) = (Arc::clone(&kernel), Arc::clone(&queue), name.clone());
            Held::new(move || {
                match &name {
                    Bound::Socket(id) => {
                        lock(&kernel.sockets).remove(id);
                    }
                    Bound::Pipe(key) => {
                        if let Some(pipe) = lock(&kernel.pipes).get_mut(key) {
                            pipe.queue = None;
                        }
                        close_instance(&kernel, key);
                    }
                }
                queue.close();
            })
        };
        Self {
            kernel,
            queue,
            name,
            _open: open,
        }
    }

    /// Waits for a connection.
    ///
    /// # Errors
    ///
    /// * If the accept [fault](Faults::accept) strikes
    pub async fn accept(&self) -> io::Result<Stream> {
        std::future::poll_fn(|cx| self.poll_accept(cx)).await
    }

    /// Polls for a connection.
    ///
    /// # Errors
    ///
    /// * If the accept [fault](Faults::accept) strikes
    pub fn poll_accept(&self, cx: &Context<'_>) -> Poll<io::Result<Stream>> {
        let rate = lock(&self.kernel.settings).faults.accept;
        let mut stream = loop {
            let mut waiting = lock(&self.queue.waiting);
            if waiting.streams.is_empty() {
                if !waiting.acceptors.iter().any(|w| w.will_wake(cx.waker())) {
                    waiting.acceptors.push(cx.waker().clone());
                }
                return Poll::Pending;
            }
            if strikes(rate) {
                return Poll::Ready(Err(io::Error::other(
                    "too many open files (injected fault)",
                )));
            }
            let next = waiting.streams.pop_front();
            drop(waiting);
            // A pipe client that left before it was accepted never connected; a socket's is
            // accepted, with what it sent.
            if let Some(stream) = next
                && (matches!(self.name, Bound::Socket(_)) || !stream.peer_left())
            {
                break stream;
            }
        };
        if let Bound::Pipe(key) = &self.name {
            // The accepted instance and the one that replaces it.
            if let Some(pipe) = lock(&self.kernel.pipes).get_mut(key) {
                pipe.instances += 1;
            }
            *lock(&stream.instance) = Some(key.clone());
        }
        stream.open.pass_to_current();
        Poll::Ready(Ok(stream))
    }
}

/// One instance of a pipe closed: with the last, its name goes.
fn close_instance(kernel: &Kernel, key: &str) {
    let mut pipes = lock(&kernel.pipes);
    if let Some(pipe) = pipes.get_mut(key) {
        pipe.instances -= 1;
        if pipe.instances == 0 {
            pipes.remove(key);
        }
    }
}

/// The queue of the listener whose socket is at `path`, if the run's user may connect to it.
fn listener_at(kernel: &Kernel, path: &Path) -> io::Result<Arc<Queue>> {
    let id = switchy_fs::simulator::socket_at(path)?;
    id.and_then(|id| lock(&kernel.sockets).get(&id).cloned())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("nothing listens at {}", path.display()),
            )
        })
}

/// A connection.
pub struct Stream {
    kernel: Arc<Kernel>,
    /// Which connection, for the run's digest.
    id: u64,
    inbound: Arc<Channel>,
    outbound: Arc<Channel>,
    /// The peer's user, on a system with user ids.
    peer_uid: Option<u32>,
    /// The pipe instance this is the server's end of.
    instance: Arc<Mutex<Option<String>>>,
    server: bool,
    open: Held,
}

impl fmt::Debug for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stream")
            .field("id", &self.id)
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl Stream {
    /// Connects to the listener at `name`.
    ///
    /// # Errors
    ///
    /// * If nothing is at the path or claimed the pipe name ([`io::ErrorKind::NotFound`])
    /// * If nothing listens at the path ([`io::ErrorKind::ConnectionRefused`]), or its mode
    ///   does not let this user connect ([`io::ErrorKind::PermissionDenied`])
    /// * If too many connections wait at the path (see [`Personality`])
    /// * If another client has the pipe's waiting instance (raw os error 231)
    pub async fn connect(name: &Name) -> io::Result<Self> {
        std::future::poll_fn(|_| Poll::Ready(Self::connect_now(name))).await
    }

    fn connect_now(name: &Name) -> io::Result<Self> {
        let kernel = kernel();
        let (personality, buffer) = {
            let settings = lock(&kernel.settings);
            (
                settings.personality,
                settings.buffer.unwrap_or(DEFAULT_BUFFER),
            )
        };
        let (queue, full, is_path) = match name {
            Name::Path(path) => {
                let queue = listener_at(&kernel, path)?;
                let full = match personality {
                    Personality::Linux => io::ErrorKind::WouldBlock,
                    Personality::MacOs => io::ErrorKind::ConnectionRefused,
                };
                (queue, io::Error::from(full), true)
            }
            Name::Pipe(pipe) => {
                let queue = lock(&kernel.pipes)
                    .get(&pipe_key(pipe))
                    .map(|pipe| pipe.queue.clone())
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, format!("no pipe is named {name}"))
                    })?;
                let busy = io::Error::from_raw_os_error(ERROR_PIPE_BUSY);
                // Instances still in use keep the name, but none waits for a client.
                let Some(queue) = queue else {
                    return Err(busy);
                };
                (queue, busy, false)
            }
        };

        let uid = is_path.then(|| current_filesystem().credentials().0);
        let to_server = Channel::new(buffer);
        let to_client = Channel::new(buffer);
        let id = switchy_simulation::next_id::<Connection>();
        // Whether a close with data unread resets the peer.
        let resets = is_path && personality == Personality::Linux;
        let end = |inbound: &Arc<Channel>, outbound: &Arc<Channel>, server| {
            let instance = Arc::<Mutex<Option<String>>>::default();
            let close = {
                let (kernel, instance) = (Arc::clone(&kernel), Arc::clone(&instance));
                let (inbound, outbound) = (Arc::clone(inbound), Arc::clone(outbound));
                move || {
                    let (writer, unread) = {
                        let mut flow = lock(&inbound.state);
                        flow.unread = true;
                        (flow.writer.take(), !flow.bytes.is_empty())
                    };
                    wake(writer);
                    outbound.finish(unread && resets);
                    let instance = lock(&instance).take();
                    if let Some(key) = instance {
                        close_instance(&kernel, &key);
                    }
                }
            };
            Self {
                kernel: Arc::clone(&kernel),
                id,
                inbound: Arc::clone(inbound),
                outbound: Arc::clone(outbound),
                peer_uid: uid,
                instance,
                server,
                open: Held::by_nobody(close),
            }
        };
        let mut client = end(&to_client, &to_server, false);
        client.open.pass_to_current();
        let server = end(&to_server, &to_client, true);

        let acceptors = {
            let mut waiting = lock(&queue.waiting);
            if waiting.closed {
                drop(waiting);
                return Err(io::Error::from(io::ErrorKind::ConnectionRefused));
            }
            if waiting.streams.len() >= queue.limit {
                drop(waiting);
                return Err(full);
            }
            waiting.streams.push_back(server);
            std::mem::take(&mut waiting.acceptors)
        };
        for acceptor in acceptors {
            acceptor.wake();
        }
        switchy_simulation::observe("switchy_local_socket", "connect", &id.to_le_bytes());
        Ok(client)
    }

    /// The user the peer runs as.
    ///
    /// # Errors
    ///
    /// * If the connection is a named pipe's: Windows has no user ids
    pub fn peer_uid(&self) -> io::Result<u32> {
        self.peer_uid.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "named pipes have no peer user id",
            )
        })
    }

    /// Whether the peer closed its end.
    fn peer_left(&self) -> bool {
        lock(&self.outbound.state).unread
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let rate = lock(&self.kernel.settings).faults.short_read;
        let writer = {
            let mut flow = lock(&self.inbound.state);
            if flow.bytes.is_empty() && buf.remaining() > 0 {
                if std::mem::take(&mut flow.reset) {
                    return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
                }
                if flow.ended {
                    return Poll::Ready(Ok(()));
                }
                flow.reader = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let most = buf.remaining().min(flow.bytes.len());
            let taken: Vec<u8> = flow.bytes.drain(..cut(most, rate)).collect();
            let writer = flow.writer.take();
            drop(flow);
            switchy_simulation::observe(
                "switchy_local_socket",
                if self.server {
                    "server read"
                } else {
                    "client read"
                },
                &taken,
            );
            buf.put_slice(&taken);
            writer
        };
        wake(writer);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let rate = lock(&self.kernel.settings).faults.short_write;
        let (written, reader) = {
            let mut flow = lock(&self.outbound.state);
            if flow.unread || flow.ended {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            if buf.is_empty() {
                return Poll::Ready(Ok(0));
            }
            let room = self.outbound.capacity - flow.bytes.len();
            if room == 0 {
                flow.writer = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let written = cut(room.min(buf.len()), rate);
            flow.bytes.extend(&buf[..written]);
            (written, flow.reader.take())
        };
        wake(reader);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // A pipe has no half-close: its end is seen when it is dropped.
        if self.peer_uid.is_some() {
            self.outbound.finish(false);
        }
        Poll::Ready(Ok(()))
    }
}
