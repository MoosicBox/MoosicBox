//! WebSocket connections (RFC 6455) over any async byte stream: the client side through
//! [`crate::native::Client::websocket`], the server side through [`crate::server`].
//!
//! The framing is [`switchy_http_wire::ws`]. Reading is cancel-safe: dropping a pending
//! [`WebSocket::next`] loses nothing, so it can sit in `select!` or under a timeout.
//! Pings are returned to the caller, which answers them (or not) itself.

use std::{
    future::poll_fn,
    io,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll, Wake, Waker, ready},
};

use switchy_async::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _, ReadBuf};
pub use switchy_http_wire::ws::{CloseFrame, Message, Role, WsError};
use switchy_http_wire::ws::{Decoder, encode};

const READ_CHUNK: usize = 16 * 1024;

/// How much room a buffer keeps when nothing is in it.
const IDLE_BUFFER: usize = 64 * 1024;

/// How many bytes of masks are drawn at once.
const MASK_BLOCK: usize = 256;

/// Errors on an established WebSocket.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The peer broke the framing rules (the connection was closed with the matching code).
    #[error(transparent)]
    Protocol(#[from] WsError),
    /// The transport failed.
    #[error("io: {0}")]
    Io(#[from] io::Error),
    /// The connection was already closed.
    #[error("websocket closed")]
    Closed,
}

/// Fills `bytes` from the process's rustls crypto provider (or `ring`): RFC 6455 requires masks
/// a script cannot predict.
fn fill_random(bytes: &mut [u8]) {
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| std::sync::Arc::new(rustls::crypto::ring::default_provider()));
    // A failing system random source is unrecoverable for every TLS use too.
    provider
        .secure_random
        .fill(bytes)
        .expect("system random source");
}

/// Masks for frames, each used once.
struct Masks {
    block: [u8; MASK_BLOCK],
    used: usize,
}

impl std::fmt::Debug for Masks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Masks")
    }
}

impl Masks {
    const fn new() -> Self {
        Self {
            block: [0; MASK_BLOCK],
            used: MASK_BLOCK,
        }
    }

    fn draw(&mut self) -> [u8; 4] {
        if self.used == MASK_BLOCK {
            fill_random(&mut self.block);
            self.used = 0;
        }
        let (masks, _) = self.block.as_chunks::<4>();
        let mask = masks[self.used / 4];
        self.used += 4;
        mask
    }
}

/// A nonce for `Sec-WebSocket-Key`.
#[must_use]
pub fn nonce() -> [u8; 16] {
    let mut nonce = [0; 16];
    fill_random(&mut nonce);
    nonce
}

/// What reads messages from a stream.
#[derive(Debug)]
struct Receiver {
    decoder: Decoder,
    buffer: Vec<u8>,
}

impl Receiver {
    /// The next message of `stream`, or `None` when it ended. Waiting takes no memory.
    async fn next<S: AsyncRead + Unpin>(
        &mut self,
        stream: &mut S,
    ) -> Option<Result<Message, Error>> {
        loop {
            match self.decoder.decode(&self.buffer) {
                Ok((message, taken)) => {
                    self.buffer.drain(..taken);
                    if self.buffer.is_empty() {
                        self.buffer.shrink_to(IDLE_BUFFER);
                    }
                    if let Some(message) = message {
                        return Some(Ok(message));
                    }
                }
                Err(error) => return Some(Err(Error::Protocol(error))),
            }
            let buffer = &mut self.buffer;
            let read = poll_fn(|cx| {
                let mut chunk = [0; READ_CHUNK];
                let mut chunk = ReadBuf::new(&mut chunk);
                ready!(Pin::new(&mut *stream).poll_read(cx, &mut chunk))?;
                buffer.extend_from_slice(chunk.filled());
                Poll::Ready(Ok(chunk.filled().len()))
            });
            match read.await {
                Ok(0) => return None,
                Ok(_) => {}
                Err(error) => return Some(Err(Error::Io(error))),
            }
        }
    }
}

/// What writes frames to a stream.
#[derive(Debug)]
struct Sender {
    /// `None`: a server, whose frames have no masks.
    masks: Option<Box<Masks>>,
    sent_close: bool,
}

impl Sender {
    fn new(role: Role) -> Self {
        Self {
            masks: (role == Role::Client).then(|| Box::new(Masks::new())),
            sent_close: false,
        }
    }

    fn mask(&mut self) -> Option<[u8; 4]> {
        self.masks.as_mut().map(|masks| masks.draw())
    }

    async fn send<S: AsyncWrite + Unpin>(
        &mut self,
        stream: &mut S,
        message: &Message,
    ) -> Result<(), Error> {
        if self.sent_close {
            return Err(Error::Closed);
        }
        self.sent_close = matches!(message, Message::Close(_));
        let mut frame = Vec::new();
        encode(message, self.mask(), &mut frame);
        write(stream, &frame).await
    }

    async fn send_binary<S: AsyncWrite + Unpin>(
        &mut self,
        stream: &mut S,
        data: &[u8],
    ) -> Result<(), Error> {
        if self.sent_close {
            return Err(Error::Closed);
        }
        let mut frame = Vec::with_capacity(data.len() + 14);
        switchy_http_wire::ws::encode_binary(data, self.mask(), &mut frame);
        write(stream, &frame).await
    }

    async fn close<S: AsyncWrite + Unpin>(
        &mut self,
        stream: &mut S,
        frame: Option<CloseFrame>,
    ) -> Result<(), Error> {
        if !self.sent_close {
            self.send(stream, &Message::Close(frame)).await?;
        }
        stream.shutdown().await?;
        Ok(())
    }
}

async fn write<S: AsyncWrite + Unpin>(stream: &mut S, frame: &[u8]) -> Result<(), Error> {
    stream.write_all(frame).await?;
    stream.flush().await?;
    Ok(())
}

/// The close for a peer that broke the rules.
const fn close_of(error: WsError) -> Message {
    Message::Close(Some(CloseFrame {
        code: error.close_code(),
        reason: String::new(),
    }))
}

/// A close with the code of what the peer said, which answers it.
fn echo(frame: Option<&CloseFrame>) -> Message {
    Message::Close(frame.map(|frame| CloseFrame {
        code: frame.code,
        reason: String::new(),
    }))
}

/// An established WebSocket over `S`.
#[derive(Debug)]
pub struct WebSocket<S> {
    stream: S,
    receiver: Receiver,
    sender: Sender,
    protocol: Option<String>,
    received_close: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin> WebSocket<S> {
    /// Wrap a stream that has completed the opening handshake. `buffered` holds bytes read
    /// past the handshake; frames over `max_frame` and messages over `max_message` bytes
    /// are refused with close code 1009.
    #[must_use]
    pub fn new(
        stream: S,
        role: Role,
        buffered: Vec<u8>,
        protocol: Option<String>,
        max_frame: usize,
        max_message: usize,
    ) -> Self {
        Self {
            stream,
            receiver: Receiver {
                decoder: Decoder::new(role, max_frame, max_message),
                buffer: buffered,
            },
            sender: Sender::new(role),
            protocol,
            received_close: false,
        }
    }

    /// The negotiated subprotocol.
    #[must_use]
    pub fn protocol(&self) -> Option<&str> {
        self.protocol.as_deref()
    }

    /// Send a message.
    ///
    /// # Errors
    ///
    /// * [`Error::Closed`] after a close was sent or received
    /// * [`Error::Io`] if the transport fails
    pub async fn send(&mut self, message: Message) -> Result<(), Error> {
        self.sender.send(&mut self.stream, &message).await
    }

    /// Send a binary message from borrowed data (no copy into a [`Message`]).
    ///
    /// # Errors
    ///
    /// * As [`WebSocket::send`]
    pub async fn send_binary(&mut self, data: &[u8]) -> Result<(), Error> {
        self.sender.send_binary(&mut self.stream, data).await
    }

    /// The next message; `None` once the peer has closed the connection.
    ///
    /// A received close is returned as [`Message::Close`] (and answered with an echo); the
    /// call after it returns `None`.
    pub async fn next(&mut self) -> Option<Result<Message, Error>> {
        if self.received_close {
            return None;
        }
        let Some(received) = self.receiver.next(&mut self.stream).await else {
            self.received_close = true;
            return None;
        };
        let answer = match &received {
            Ok(Message::Close(frame)) => echo(frame.as_ref()),
            Err(Error::Protocol(error)) => close_of(*error),
            _ => return Some(received),
        };
        self.received_close = true;
        // (A close that was sent before needs no other.)
        let _ = self.send(answer).await;
        Some(received)
    }

    /// Send a close (if none was sent) and shut the transport down.
    ///
    /// # Errors
    ///
    /// * [`Error::Io`] if the transport fails
    pub async fn close(&mut self, frame: Option<CloseFrame>) -> Result<(), Error> {
        self.sender.close(&mut self.stream, frame).await
    }

    /// Splits the connection, so that one task can read while another writes: two sides that
    /// both send much would otherwise wait for each other.
    pub fn split(self) -> (Reader<S>, Writer<S>) {
        let (stream, other) = Half::pair(self.stream);
        let reader = Reader {
            stream,
            receiver: self.receiver,
            is_over: self.received_close,
        };
        let writer = Writer {
            stream: other,
            sender: self.sender,
        };
        (reader, writer)
    }

    /// The underlying stream.
    pub fn into_inner(self) -> S {
        self.stream
    }
}

/// Who waits for a stream that two halves use.
///
/// Reading TLS can write, too, and then only the waker of the reader would know when there is
/// room again. So whatever happens on the stream wakes both that wait.
#[derive(Debug, Default)]
struct Waiting {
    reader: Mutex<Option<Waker>>,
    writer: Mutex<Option<Waker>>,
}

impl Waiting {
    fn wake_all(&self) {
        for slot in [&self.reader, &self.writer] {
            let waker = (slot.lock().unwrap_or_else(PoisonError::into_inner)).take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }
}

impl Wake for Waiting {
    fn wake(self: Arc<Self>) {
        self.wake_all();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.wake_all();
    }
}

/// One of two users of a stream, which is locked only while it is polled.
#[derive(Debug)]
struct Half<S> {
    stream: Arc<Mutex<S>>,
    waiting: Arc<Waiting>,
    /// Wakes `waiting`.
    waker: Waker,
}

impl<S: Unpin> Half<S> {
    /// Both halves of `stream`.
    fn pair(stream: S) -> (Self, Self) {
        let stream = Arc::new(Mutex::new(stream));
        let waiting = Arc::new(Waiting::default());
        let half = || Self {
            stream: Arc::clone(&stream),
            waiting: Arc::clone(&waiting),
            waker: Waker::from(Arc::clone(&waiting)),
        };
        (half(), half())
    }

    fn poll<T>(
        &self,
        slot: &Mutex<Option<Waker>>,
        cx: &Context<'_>,
        poll: impl FnOnce(Pin<&mut S>, &mut Context<'_>) -> Poll<T>,
    ) -> Poll<T> {
        // (Before the poll, as the wake can come during it.)
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(cx.waker().clone());
        let mut stream = (self.stream.lock()).unwrap_or_else(PoisonError::into_inner);
        poll(
            Pin::new(&mut *stream),
            &mut Context::from_waker(&self.waker),
        )
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Half<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.poll(&self.waiting.reader, cx, |stream, cx| {
            stream.poll_read(cx, buf)
        })
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Half<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll(&self.waiting.writer, cx, |stream, cx| {
            stream.poll_write(cx, buf)
        })
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll(&self.waiting.writer, cx, AsyncWrite::poll_flush)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll(&self.waiting.writer, cx, AsyncWrite::poll_shutdown)
    }
}

/// The half of a [`WebSocket`] that reads.
#[derive(Debug)]
pub struct Reader<S> {
    stream: Half<S>,
    receiver: Receiver,
    is_over: bool,
}

impl<S: AsyncRead + Unpin> Reader<S> {
    /// The next message; `None` after a close, an error or the end of the connection. Reading is
    /// cancel-safe.
    ///
    /// Nothing is answered here: the [`Writer`] has to answer pings, a [`Message::Close`] (see
    /// [`Writer::answer_close`]) and an [`Error::Protocol`] (with its close code).
    pub async fn next(&mut self) -> Option<Result<Message, Error>> {
        if self.is_over {
            return None;
        }
        let received = self.receiver.next(&mut self.stream).await;
        self.is_over =
            !matches!(received, Some(Ok(ref message)) if !matches!(message, Message::Close(_)));
        received
    }
}

/// The half of a [`WebSocket`] that writes.
///
/// A send that was dropped before it ended may have written a part of its frame, so nothing else
/// can be sent then.
#[derive(Debug)]
pub struct Writer<S> {
    stream: Half<S>,
    sender: Sender,
}

impl<S: AsyncWrite + Unpin> Writer<S> {
    /// Send a message.
    ///
    /// # Errors
    ///
    /// * [`Error::Closed`] after a close was sent
    /// * [`Error::Io`] if the transport fails
    pub async fn send(&mut self, message: &Message) -> Result<(), Error> {
        self.sender.send(&mut self.stream, message).await
    }

    /// Answer the close that the [`Reader`] got, if none was sent before.
    ///
    /// # Errors
    ///
    /// * [`Error::Io`] if the transport fails
    pub async fn answer_close(&mut self, received: Option<&CloseFrame>) -> Result<(), Error> {
        match self.send(&echo(received)).await {
            Err(Error::Closed) => Ok(()),
            sent => sent,
        }
    }

    /// Whether a close was sent.
    #[must_use]
    pub const fn sent_close(&self) -> bool {
        self.sender.sent_close
    }

    /// Send a close (if none was sent) and shut the transport down.
    ///
    /// # Errors
    ///
    /// * [`Error::Io`] if the transport fails
    pub async fn close(&mut self, frame: Option<CloseFrame>) -> Result<(), Error> {
        self.sender.close(&mut self.stream, frame).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A stream without data and without room that knows one waker: the last.
    #[derive(Debug, Default)]
    struct OneWaker(Option<Waker>);

    impl AsyncRead for OneWaker {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            self.0 = Some(cx.waker().clone());
            Poll::Pending
        }
    }

    impl AsyncWrite for OneWaker {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.0 = Some(cx.waker().clone());
            Poll::Pending
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[derive(Default)]
    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn what_happens_on_the_stream_wakes_both_halves() {
        for reader_is_last in [true, false] {
            let (mut reader, mut writer) = Half::pair(OneWaker::default());
            let counts = [Arc::new(Count::default()), Arc::new(Count::default())];
            let [read, write] = counts.each_ref().map(|count| Waker::from(count.clone()));
            for reads in [!reader_is_last, reader_is_last] {
                if reads {
                    let mut buffer = [0; 8];
                    let mut buffer = ReadBuf::new(&mut buffer);
                    let polled = Pin::new(&mut reader)
                        .poll_read(&mut Context::from_waker(&read), &mut buffer);
                    assert!(polled.is_pending());
                } else {
                    let polled = Pin::new(&mut writer)
                        .poll_write(&mut Context::from_waker(&write), b"frame");
                    assert!(polled.is_pending());
                }
            }
            let waker = reader.stream.lock().unwrap().0.take().expect("a waker");
            waker.wake();
            assert_eq!(counts.map(|count| count.0.load(Ordering::SeqCst)), [1, 1]);
        }
    }
}
