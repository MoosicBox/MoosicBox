//! HTTP/2 connections for [`crate::native`]: a [`switchy_http_wire::h2::Connection`]
//! driven by one task per connection, shared by every request to the origin.
//!
//! The driver task owns the transport. Requests and response bodies talk to it through
//! the shared state: they queue frames on the connection and wake the driver, which
//! writes them, reads from the transport, and wakes the streams the peer answered. Only
//! `switchy_async` tasks and timers (those of the sockets' runtime) and std synchronisation
//! are used, so the same code runs on Tokio, switchy's own runtime and the simulator.

use std::{
    collections::{BTreeMap, VecDeque},
    future::poll_fn,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Poll, Waker},
    time::Duration,
};

use switchy_async::io::{AsyncRead, AsyncWriteExt as _, ReadBuf};
use switchy_http_wire::{
    Headers,
    h2::{self, Config, Connection, ErrorCode, Event, Field, SendError},
};

use crate::common::Error;

const READ_CHUNK: usize = 16 * 1024;

#[derive(Debug, Default)]
struct Inbox {
    head: Option<(u16, Headers)>,
    data: VecDeque<Vec<u8>>,
    end: bool,
    reset: Option<ErrorCode>,
    waker: Option<Waker>,
}

impl Inbox {
    fn wake(&mut self) {
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }
}

#[derive(Debug)]
struct State {
    connection: Connection,
    streams: BTreeMap<u32, Inbox>,
    driver: Option<Waker>,
    work: bool,
    /// Nobody can send requests any more. (Counting references would be too early: the driver
    /// may run before the last one is gone.)
    is_released: bool,
    dead: Option<String>,
}

impl State {
    fn wake_driver(&mut self) {
        self.work = true;
        if let Some(waker) = self.driver.take() {
            waker.wake();
        }
    }

    /// Forget a stream. Without any, the driver starts to count how long the connection is idle.
    fn forget(&mut self, stream: u32) -> bool {
        let was_there = self.streams.remove(&stream).is_some();
        if was_there && self.streams.is_empty() {
            self.wake_driver();
        }
        was_there
    }

    fn die(&mut self, reason: String) {
        if self.dead.is_none() {
            self.dead = Some(reason);
        }
        for inbox in self.streams.values_mut() {
            inbox.wake();
        }
    }

    fn dispatch(&mut self) {
        while let Some(event) = self.connection.next_event() {
            match event {
                Event::Headers {
                    stream,
                    fields,
                    end_stream,
                } => {
                    let Some(inbox) = self.streams.get_mut(&stream) else {
                        continue;
                    };
                    if inbox.head.is_none() {
                        match h2::response_head(&fields) {
                            // Informational responses are skipped.
                            Ok((status, _)) if status < 200 => continue,
                            Ok(head) => inbox.head = Some(head),
                            Err(_) => inbox.reset = Some(ErrorCode::ProtocolError),
                        }
                    }
                    inbox.end |= end_stream;
                    inbox.wake();
                }
                Event::Data {
                    stream,
                    data,
                    end_stream,
                } => {
                    let Some(inbox) = self.streams.get_mut(&stream) else {
                        self.connection.release_capacity(stream, data.len());
                        continue;
                    };
                    if !data.is_empty() {
                        inbox.data.push_back(data);
                    }
                    inbox.end |= end_stream;
                    inbox.wake();
                }
                Event::StreamReset { stream, code, .. } => {
                    if let Some(inbox) = self.streams.get_mut(&stream) {
                        inbox.reset = Some(code);
                        inbox.wake();
                    }
                }
                Event::GoAway { .. }
                | Event::Settings
                | Event::SettingsAcked
                | Event::PingAck(_)
                | Event::WindowUpdate { .. } => {}
            }
        }
    }
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Wakes the driver when the last handle goes, so an idle connection nobody can use
/// closes.
#[derive(Debug)]
struct Token {
    shared: Arc<Shared>,
}

impl Drop for Token {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.is_released = true;
        state.wake_driver();
    }
}

/// A shared HTTP/2 connection. Cloning shares it.
#[derive(Debug, Clone)]
pub struct H2Connection {
    token: Arc<Token>,
}

/// Why sending on a connection failed.
pub enum OpenError {
    /// The connection cannot take another stream now; use another connection.
    Unavailable,
    /// The request itself is invalid.
    Failed(Error),
}

impl H2Connection {
    /// Start HTTP/2 on `transport` (after ALPN chose `h2`, or with prior knowledge) and
    /// spawn its driver. `guard` is held until the connection ends. The connection closes
    /// after `idle_timeout` without streams.
    pub fn start<T, G>(transport: T, guard: G, idle_timeout: Option<Duration>) -> Self
    where
        T: AsyncRead + switchy_async::io::AsyncWrite + Unpin + Send + 'static,
        G: Send + 'static,
    {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                connection: Connection::client(Config::CLIENT),
                streams: BTreeMap::new(),
                driver: None,
                work: true,
                is_released: false,
                dead: None,
            }),
        });
        let driver = Arc::clone(&shared);
        crate::net::rt::task::spawn(async move {
            let reason = drive(&driver, transport, idle_timeout).await;
            driver.lock().die(reason);
            drop(guard);
        });
        Self {
            token: Arc::new(Token { shared }),
        }
    }

    /// Whether a new request can be sent on this connection.
    pub fn is_usable(&self) -> bool {
        let state = self.token.shared.lock();
        state.dead.is_none() && state.connection.can_open_stream()
    }

    /// Open a stream for a request and queue its body.
    pub fn send(&self, fields: &[Field], body: &[u8]) -> Result<u32, OpenError> {
        let mut state = self.token.shared.lock();
        if state.dead.is_some() {
            return Err(OpenError::Unavailable);
        }
        let id = match state.connection.send_request(fields, body.is_empty()) {
            Ok(id) => id,
            Err(
                SendError::Closed
                | SendError::GoingAway
                | SendError::StreamLimit
                | SendError::StreamIdsExhausted,
            ) => return Err(OpenError::Unavailable),
            Err(other) => return Err(OpenError::Failed(Error::Http2(other.to_string()))),
        };
        if !body.is_empty()
            && let Err(error) = state.connection.send_data(id, body, true)
        {
            return Err(OpenError::Failed(Error::Http2(error.to_string())));
        }
        state.streams.insert(id, Inbox::default());
        state.wake_driver();
        drop(state);
        Ok(id)
    }

    /// Wait for the final response head of `stream`. A stream the server refused
    /// (`REFUSED_STREAM`, or above a `GOAWAY`'s last stream) is reported as
    /// `Err(None)`: it was not processed and may be retried elsewhere.
    pub async fn head(&self, stream: u32) -> Result<(u16, Headers), Option<Error>> {
        poll_fn(|cx| {
            let mut state = self.token.shared.lock();
            let dead = state.dead.clone();
            let Some(inbox) = state.streams.get_mut(&stream) else {
                return Poll::Ready(Err(Some(Error::Http2("stream closed".to_owned()))));
            };
            if let Some(head) = inbox.head.take() {
                // Leave a marker so the body knows the head was taken.
                inbox.head = Some((head.0, Headers::new()));
                return Poll::Ready(Ok(head));
            }
            if let Some(code) = inbox.reset {
                state.forget(stream);
                return Poll::Ready(Err(if code == ErrorCode::RefusedStream {
                    None
                } else {
                    Some(Error::Http2(format!("stream reset: {code}")))
                }));
            }
            if let Some(reason) = dead {
                state.forget(stream);
                return Poll::Ready(Err(Some(Error::Http2(reason))));
            }
            inbox.waker = Some(cx.waker().clone());
            drop(state);
            Poll::Pending
        })
        .await
    }

    /// The next piece of `stream`'s body, or `None` at its end. Consumed bytes are
    /// handed back to flow control.
    pub async fn data(&self, stream: u32) -> Result<Option<Vec<u8>>, Error> {
        poll_fn(|cx| {
            let mut state = self.token.shared.lock();
            let dead = state.dead.clone();
            let Some(inbox) = state.streams.get_mut(&stream) else {
                return Poll::Ready(Ok(None));
            };
            if let Some(chunk) = inbox.data.pop_front() {
                let len = chunk.len();
                let finished = inbox.end && inbox.data.is_empty();
                if finished {
                    state.forget(stream);
                }
                state.connection.release_capacity(stream, len);
                if state.connection.has_output() {
                    state.wake_driver();
                }
                return Poll::Ready(Ok(Some(chunk)));
            }
            if inbox.end {
                state.forget(stream);
                return Poll::Ready(Ok(None));
            }
            if let Some(code) = inbox.reset {
                state.forget(stream);
                return Poll::Ready(Err(Error::Http2(format!("stream reset: {code}"))));
            }
            if let Some(reason) = dead {
                state.forget(stream);
                return Poll::Ready(Err(Error::Http2(reason)));
            }
            inbox.waker = Some(cx.waker().clone());
            drop(state);
            Poll::Pending
        })
        .await
    }

    /// Stop waiting for `stream`: reset it with `CANCEL` if it is still open.
    pub fn cancel(&self, stream: u32) {
        let mut state = self.token.shared.lock();
        if state.forget(stream) {
            state.connection.reset(stream, ErrorCode::Cancel);
            state.wake_driver();
        }
    }
}

enum Wake {
    Work,
    Read(usize),
}

/// Run the connection until it ends, returning why.
async fn drive<T>(shared: &Arc<Shared>, mut transport: T, idle_timeout: Option<Duration>) -> String
where
    T: AsyncRead + switchy_async::io::AsyncWrite + Unpin,
{
    let mut buffer = vec![0; READ_CHUNK];
    loop {
        let (output, closed, idle, is_released) = {
            let mut state = shared.lock();
            (
                state.connection.take_output(),
                state.connection.is_closed(),
                state.streams.is_empty() && state.connection.active_streams() == 0,
                state.is_released,
            )
        };
        if !output.is_empty() {
            if let Err(error) = transport.write_all(&output).await {
                return format!("write failed: {error}");
            }
            if let Err(error) = transport.flush().await {
                return format!("write failed: {error}");
            }
        }
        if closed {
            return "connection closed".to_owned();
        }
        if idle && is_released {
            let output = {
                let mut state = shared.lock();
                state.connection.go_away(ErrorCode::NoError, b"");
                state.dead = Some("connection released".to_owned());
                state.connection.take_output()
            };
            let _ = transport.write_all(&output).await;
            let _ = transport.flush().await;
            return "connection released".to_owned();
        }
        let wait = poll_fn(|cx| {
            {
                let mut state = shared.lock();
                if state.work {
                    state.work = false;
                    return Poll::Ready(Ok(Wake::Work));
                }
                state.driver = Some(cx.waker().clone());
            }
            let mut read = ReadBuf::new(&mut buffer);
            match Pin::new(&mut transport).poll_read(cx, &mut read) {
                Poll::Ready(Ok(())) => Poll::Ready(Ok(Wake::Read(read.filled().len()))),
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                Poll::Pending => Poll::Pending,
            }
        });
        let woke = match idle_timeout.filter(|_| idle) {
            Some(timeout) => {
                if let Ok(woke) = crate::net::rt::time::timeout(timeout, wait).await {
                    woke
                } else {
                    let output = {
                        let mut state = shared.lock();
                        state.connection.go_away(ErrorCode::NoError, b"idle");
                        state.dead = Some("idle timeout".to_owned());
                        state.connection.take_output()
                    };
                    let _ = transport.write_all(&output).await;
                    let _ = transport.flush().await;
                    return "idle timeout".to_owned();
                }
            }
            None => wait.await,
        };
        match woke {
            Ok(Wake::Work) => {}
            Ok(Wake::Read(0)) => return "connection closed by the server".to_owned(),
            Ok(Wake::Read(read)) => {
                let failed = {
                    let mut state = shared.lock();
                    let result = state.connection.receive(&buffer[..read]);
                    state.dispatch();
                    let failed = result
                        .err()
                        .map(|error| (error, state.connection.take_output()));
                    drop(state);
                    failed
                };
                if let Some((error, output)) = failed {
                    let _ = transport.write_all(&output).await;
                    let _ = transport.flush().await;
                    return error.to_string();
                }
            }
            Err(error) => return format!("read failed: {error}"),
        }
    }
}
