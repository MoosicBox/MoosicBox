//! HTTP/3 connections for [`crate::native`]: a [`switchy_quic::Connection`] shared by every
//! request to the origin, each on a stream of its own.
//!
//! Requests read and write their streams themselves. What they share, the
//! [`switchy_http_wire::h3::Connection`], has a task that sends what it has to say and one for
//! each stream that the server tells it something on.

use std::{
    future::{Future as _, poll_fn},
    io,
    net::SocketAddr,
    ops::{Deref, DerefMut},
    pin::{Pin, pin},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker, ready},
    time::Duration,
};

use switchy_async::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use switchy_http_wire::{
    Headers,
    h2::{self, Field},
    h3::{self, Frame, FrameReader, qpack::DecodeError},
};
use switchy_quic::{Closed, EndpointConfig, RecvStream, SendStream, StreamError};

use crate::common::Error;
use crate::net::rt::{task::spawn, time::timeout};

const READ_CHUNK: usize = 16 * 1024;
/// How long a connection may hear nothing before it is given up. The server is asked whether
/// it is still there after half of that.
const SILENCE: Duration = Duration::from_secs(30);

/// Why a request got no response.
#[derive(Debug)]
pub enum Failure {
    /// The server did not process it.
    Refused,
    /// The connection ended.
    Lost(Error),
    /// Anything else.
    Failed(Error),
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Refused => Self::Http3("request refused by the server".to_owned()),
            Failure::Lost(error) | Failure::Failed(error) => error,
        }
    }
}

struct State {
    wire: h3::Connection,
    /// How many requests are under way.
    active: usize,
    /// The task that sends what `wire` has to say.
    driver: Option<Waker>,
    /// The task has something to look at.
    has_work: bool,
    /// Requests whose fields wait for others to arrive.
    waiting: Vec<Waker>,
    /// Those to wake once the state is not locked any more (see [`Locked`]).
    woken: Vec<Waker>,
}

impl State {
    fn wake_driver(&mut self) {
        self.has_work = true;
        self.woken.extend(self.driver.take());
    }
}

/// The locked state. Who is to be woken is woken once it is unlocked: a runtime that ends
/// cancels a task that is woken there and then, which drops the task's requests, and those lock
/// the state.
struct Locked<'a>(Option<MutexGuard<'a, State>>);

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

struct Shared {
    quic: switchy_quic::Connection,
    state: Mutex<State>,
}

impl Shared {
    fn lock(&self) -> Locked<'_> {
        Locked(Some(
            self.state.lock().unwrap_or_else(PoisonError::into_inner),
        ))
    }

    /// The server broke the protocol.
    fn abort(&self, error: h3::Error) -> Error {
        self.quic.close(error.code, error.reason.as_bytes());
        Error::Http3(error.to_string())
    }
}

/// Closes the connection when nobody can use it any more.
struct Token(Arc<Shared>);

impl Drop for Token {
    fn drop(&mut self) {
        self.0.quic.close(h3::NO_ERROR, b"");
    }
}

/// A shared HTTP/3 connection. Cloning shares it.
#[derive(Clone)]
pub struct H3Connection(Arc<Token>);

impl std::fmt::Debug for H3Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("H3Connection")
            .field(&self.shared().quic.remote_addr())
            .finish()
    }
}

impl H3Connection {
    /// Connect to the first of `addresses` that answers, as `name`. `tls` offers `h3`.
    pub async fn connect(
        addresses: &[SocketAddr],
        name: &str,
        tls: Arc<rustls::ClientConfig>,
    ) -> Result<(Self, SocketAddr), Error> {
        let mut config = EndpointConfig::client(tls);
        config.transport.max_idle = SILENCE;
        config.transport.keep_alive = Some(SILENCE / 2);
        // (A server opens no such streams.)
        config.transport.max_streams_both = 0;
        let mut last = None;
        for address in addresses {
            match switchy_quic::connect(*address, name, &config).await {
                Ok(quic) => {
                    let state = State {
                        wire: h3::Connection::client(h3::Config::default()),
                        active: 0,
                        driver: None,
                        has_work: true,
                        waiting: Vec::new(),
                        woken: Vec::new(),
                    };
                    let shared = Arc::new(Shared {
                        quic,
                        state: Mutex::new(state),
                    });
                    return Ok((Self(Arc::new(Token(shared))), *address));
                }
                Err(error) => last = Some(error),
            }
        }
        Err(Error::Connect(last.map_or_else(
            || io::ErrorKind::AddrNotAvailable.into(),
            io::Error::other,
        )))
    }

    /// Start to speak HTTP/3. `guard` is held until the connection ends, which it does after
    /// `idle_timeout` without requests.
    pub fn start<G: Send + 'static>(&self, guard: G, idle_timeout: Option<Duration>) {
        let shared = Arc::clone(self.shared());
        spawn(async move {
            // (Fails when the connection ended.)
            let _ = drive(&shared, idle_timeout).await;
            drop(guard);
        });
        let shared = Arc::clone(self.shared());
        spawn(async move {
            while let Ok(stream) = shared.quic.accept_uni().await {
                spawn(listen(Arc::clone(&shared), stream));
            }
        });
    }

    fn shared(&self) -> &Arc<Shared> {
        &self.0.0
    }

    /// Whether a new request can be sent on this connection.
    pub fn is_usable(&self) -> bool {
        self.shared().quic.close_reason().is_none()
            && self.shared().lock().wire.going_away().is_none()
    }

    /// Whether the connection ended because nothing arrived any more.
    pub fn is_cut_off(&self) -> bool {
        matches!(
            self.shared().quic.close_reason(),
            Some(switchy_quic::Error::Closed(Closed::TimedOut) | switchy_quic::Error::Io(..))
        )
    }

    /// Send a request, and wait for the head of the response.
    pub async fn send(
        &self,
        fields: &[Field],
        body: &[u8],
        is_head: bool,
    ) -> Result<(u16, Headers, H3Stream), Failure> {
        let shared = self.shared();
        // (Nothing was sent if this fails.)
        let opened = shared.quic.open_bi().await;
        let (send, receive) = opened.map_err(|_| Failure::Refused)?;
        let id = receive.id();
        let mut upload = Vec::new();
        {
            let mut state = shared.lock();
            state.active += 1;
            let is_taken = state.wire.encode_fields(id, fields, &mut upload);
            state.wake_driver();
            drop(state);
            if !is_taken {
                self.release();
                return Err(Failure::Failed(Error::Http3(
                    "the server takes no fields that large".to_owned(),
                )));
            }
        }
        if !body.is_empty() {
            h3::encode_frame_head(body.len(), &mut upload);
            upload.extend_from_slice(body);
        }
        let mut stream = H3Stream {
            connection: self.clone(),
            send: Some(send),
            upload,
            uploaded: 0,
            receive,
            reader: FrameReader::new(256 * 1024),
            buffer: vec![0; READ_CHUNK],
            unread: 0..0,
            section: None,
            left: None,
            stage: Stage::Head,
        };
        let (status, headers) = poll_fn(|cx| stream.poll_head(cx)).await?;
        let length = headers.get("content-length");
        stream.left = length
            .filter(|_| !is_head && status != 304)
            .and_then(|length| length.parse().ok());
        Ok((status, headers, stream))
    }

    fn release(&self) {
        let mut state = self.shared().lock();
        state.active -= 1;
        state.wake_driver();
    }

    /// Why reading or writing stream `id` failed.
    fn failure(&self, id: u64, error: &io::Error) -> Failure {
        let shared = self.shared();
        match StreamError::of(error) {
            Some(StreamError::Reset(h3::REQUEST_REJECTED)) => Failure::Refused,
            Some(StreamError::Reset(code)) => {
                Failure::Failed(Error::Http3(format!("stream reset: {code:#x}")))
            }
            _ if (shared.lock().wire.going_away()).is_some_and(|first| id >= first) => {
                Failure::Refused
            }
            _ => Failure::Lost(Error::Http3(error.to_string())),
        }
    }
}

/// Send what the connection has to say until it ends.
async fn drive(shared: &Shared, idle_timeout: Option<Duration>) -> io::Result<()> {
    let mut ours = Vec::new();
    let preamble = shared.lock().wire.preamble();
    for bytes in preamble {
        let mut stream = shared.quic.open_uni().await?;
        stream.write_all(&bytes).await?;
        ours.push(stream);
    }
    let mut closed = pin!(shared.quic.closed());
    loop {
        let output = poll_fn(|cx| {
            if closed.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            let mut state = shared.lock();
            // (Also if there is nothing to send: how long it may be idle has to be counted anew.)
            if std::mem::take(&mut state.has_work) {
                return Poll::Ready(Some(state.wire.take_output()));
            }
            state.driver = Some(cx.waker().clone());
            Poll::Pending
        });
        let is_idle = shared.lock().active == 0;
        let output = match idle_timeout.filter(|_| is_idle) {
            Some(limit) => {
                let Ok(output) = timeout(limit, output).await else {
                    if shared.lock().active == 0 {
                        shared.quic.close(h3::NO_ERROR, b"idle");
                    }
                    continue;
                };
                output
            }
            None => output.await,
        };
        let Some(output) = output else {
            return Ok(());
        };
        for (stream, bytes) in ours[1..].iter_mut().zip(output) {
            if !bytes.is_empty() {
                stream.write_all(&bytes).await?;
            }
        }
    }
}

/// Listen to a stream on which only the server sends.
async fn listen(shared: Arc<Shared>, mut stream: RecvStream) {
    let mut buffer = vec![0; 4096];
    loop {
        let read = {
            use switchy_async::io::AsyncReadExt as _;
            stream.read(&mut buffer).await
        };
        let mut state = shared.lock();
        let result = match read {
            Ok(0) => state.wire.ended(stream.id()),
            Ok(count) => state.wire.receive(stream.id(), &buffer[..count]),
            Err(_) if shared.quic.close_reason().is_some() => return,
            Err(_) => state.wire.ended(stream.id()),
        };
        state.wake_driver();
        let waiting = std::mem::take(&mut state.waiting);
        state.woken.extend(waiting);
        drop(state);
        if let Err(error) = result {
            shared.abort(error);
        }
        if !matches!(read, Ok(1..)) {
            return;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Head,
    Body,
    /// After the trailers.
    Trailed,
    Done,
}

/// A request's stream, from which its response is read. Dropping it early gives it up.
pub struct H3Stream {
    connection: H3Connection,
    /// Where the request goes, until all of it went.
    send: Option<SendStream>,
    upload: Vec<u8>,
    uploaded: usize,
    receive: RecvStream,
    reader: FrameReader,
    buffer: Vec<u8>,
    /// What of `buffer` is not read yet.
    unread: std::ops::Range<usize>,
    /// A field section that has to be decoded next.
    section: Option<Vec<u8>>,
    /// How much of the body has to come, if the server said so.
    left: Option<u64>,
    stage: Stage,
}

impl std::fmt::Debug for H3Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("H3Stream")
            .field("id", &self.receive.id())
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

/// What comes on a response's stream.
enum Part {
    Fields(Vec<Field>),
    Data(Vec<u8>),
    End,
}

impl H3Stream {
    /// Send what there is of the request.
    fn poll_upload(&mut self, cx: &mut Context<'_>) {
        while let Some(send) = &mut self.send {
            if self.uploaded == self.upload.len() {
                let _ = send.finish();
                self.send = None;
                self.upload = Vec::new();
                break;
            }
            let rest = &self.upload[self.uploaded..];
            match Pin::new(send).poll_write(cx, rest) {
                Poll::Ready(Ok(count)) => self.uploaded += count,
                // (A server may answer without all of the request. If it did not, reading fails
                // as well.)
                Poll::Ready(Err(_)) => self.send = None,
                Poll::Pending => break,
            }
        }
    }

    fn abort(&self, error: h3::Error) -> Failure {
        Failure::Failed(self.connection.shared().abort(error))
    }

    fn poll_part(&mut self, cx: &mut Context<'_>) -> Poll<Result<Part, Failure>> {
        self.poll_upload(cx);
        let id = self.receive.id();
        loop {
            if let Some(section) = &self.section {
                let mut state = self.connection.shared().lock();
                let decoded = state.wire.decode_fields(id, section);
                state.wake_driver();
                let fields = match decoded {
                    Ok(Some(fields)) => fields,
                    Ok(None) => {
                        state.waiting.push(cx.waker().clone());
                        drop(state);
                        // (Nothing would come if the connection has ended.)
                        let shared = self.connection.shared();
                        let Some(reason) = shared.quic.close_reason() else {
                            return Poll::Pending;
                        };
                        let error = Error::Http3(reason.to_string());
                        return Poll::Ready(Err(Failure::Lost(error)));
                    }
                    Err(error) => {
                        drop(state);
                        return Poll::Ready(Err(match error {
                            DecodeError::Connection(error) => self.abort(error),
                            DecodeError::TooLarge => Failure::Failed(Error::Http3(
                                "the response's fields are too large".to_owned(),
                            )),
                        }));
                    }
                };
                drop(state);
                self.section = None;
                return Poll::Ready(Ok(Part::Fields(fields)));
            }
            let mut unread = &self.buffer[self.unread.clone()];
            let frame = self.reader.next(&mut unread);
            self.unread.start = self.unread.end - unread.len();
            match frame {
                Ok(Some(Frame::Data(bytes))) => {
                    let bytes = bytes.to_vec();
                    return Poll::Ready(Ok(Part::Data(bytes)));
                }
                Ok(Some(Frame::Headers(section))) => {
                    self.section = Some(section);
                    continue;
                }
                Ok(Some(_)) => {
                    return Poll::Ready(Err(self.abort(h3::Error {
                        code: h3::FRAME_UNEXPECTED,
                        reason: "a frame on the wrong stream",
                    })));
                }
                Ok(None) => {}
                Err(error) => return Poll::Ready(Err(self.abort(error))),
            }
            let mut read = ReadBuf::new(&mut self.buffer);
            let result = ready!(Pin::new(&mut self.receive).poll_read(cx, &mut read));
            let count = read.filled().len();
            if let Err(error) = result {
                return Poll::Ready(Err(self.connection.failure(id, &error)));
            }
            self.unread = 0..count;
            if count == 0 {
                return Poll::Ready(match self.reader.end() {
                    Ok(()) => Ok(Part::End),
                    Err(error) => Err(self.abort(error)),
                });
            }
        }
    }

    fn malformed(reason: &str) -> Failure {
        Failure::Failed(Error::Http3(format!("malformed response: {reason}")))
    }

    fn poll_head(&mut self, cx: &mut Context<'_>) -> Poll<Result<(u16, Headers), Failure>> {
        loop {
            match ready!(self.poll_part(cx))? {
                Part::Fields(fields) => match h2::response_head(&fields) {
                    // Informational responses are skipped.
                    Ok((status, _)) if status < 200 => {}
                    Ok(head) => {
                        self.stage = Stage::Body;
                        return Poll::Ready(Ok(head));
                    }
                    Err(_) => return Poll::Ready(Err(Self::malformed("its fields"))),
                },
                Part::Data(_) => {
                    return Poll::Ready(Err(self.abort(h3::Error {
                        code: h3::FRAME_UNEXPECTED,
                        reason: "content before the fields",
                    })));
                }
                Part::End => return Poll::Ready(Err(Self::malformed("there is none"))),
            }
        }
    }

    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Vec<u8>>, Failure>> {
        loop {
            if self.stage == Stage::Done {
                return Poll::Ready(Ok(None));
            }
            match ready!(self.poll_part(cx))? {
                Part::Data(bytes) if self.stage == Stage::Body => {
                    if let Some(left) = &mut self.left {
                        let Some(rest) = left.checked_sub(bytes.len() as u64) else {
                            return Poll::Ready(Err(Self::malformed("it is too long")));
                        };
                        *left = rest;
                    }
                    return Poll::Ready(Ok(Some(bytes)));
                }
                Part::Fields(_) if self.stage == Stage::Body => self.stage = Stage::Trailed,
                Part::Data(_) | Part::Fields(_) => {
                    return Poll::Ready(Err(self.abort(h3::Error {
                        code: h3::FRAME_UNEXPECTED,
                        reason: "something after the trailers",
                    })));
                }
                Part::End => {
                    self.stage = Stage::Done;
                    if self.left.is_some_and(|left| left > 0) {
                        return Poll::Ready(Err(Self::malformed("it is too short")));
                    }
                }
            }
        }
    }

    /// The next piece of the body, or `None` at its end.
    pub async fn data(&mut self) -> Result<Option<Vec<u8>>, Error> {
        Ok(poll_fn(|cx| self.poll_data(cx)).await?)
    }
}

impl Drop for H3Stream {
    fn drop(&mut self) {
        if let Some(send) = &mut self.send {
            let _ = send.reset(h3::REQUEST_CANCELLED);
        }
        if self.stage != Stage::Done {
            let _ = self.receive.stop(h3::REQUEST_CANCELLED);
            let mut state = self.connection.shared().lock();
            state.wire.cancel(self.receive.id());
        }
        self.connection.release();
    }
}
