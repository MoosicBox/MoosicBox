//! WebSocket connections (RFC 6455) over any async byte stream: the client side through
//! [`crate::native::Client::websocket`], the server side through [`crate::server`].
//!
//! The framing is [`switchy_http_wire::ws`]. Reading is cancel-safe: dropping a pending
//! [`WebSocket::next`] loses nothing, so it can sit in `select!` or under a timeout.
//! Pings are returned to the caller, which answers them (or not) itself.

use std::io;

use switchy_async::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
pub use switchy_http_wire::ws::{CloseFrame, Message, Role, WsError};
use switchy_http_wire::ws::{Decoder, encode};

const READ_CHUNK: usize = 16 * 1024;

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

/// Fills masking keys from the process's rustls crypto provider (or `ring`): RFC 6455
/// requires masks a script cannot predict.
fn mask() -> [u8; 4] {
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| std::sync::Arc::new(rustls::crypto::ring::default_provider()));
    let mut key = [0; 4];
    // A failing system random source is unrecoverable for every TLS use too.
    provider
        .secure_random
        .fill(&mut key)
        .expect("system random source");
    key
}

/// A nonce for `Sec-WebSocket-Key`.
#[must_use]
pub fn nonce() -> [u8; 16] {
    let mut nonce = [0; 16];
    for chunk in nonce.chunks_mut(4) {
        chunk.copy_from_slice(&mask());
    }
    nonce
}

/// An established WebSocket over `S`.
#[derive(Debug)]
pub struct WebSocket<S> {
    stream: S,
    role: Role,
    decoder: Decoder,
    buffer: Vec<u8>,
    protocol: Option<String>,
    sent_close: bool,
    received_close: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin> WebSocket<S> {
    /// Wrap a stream that has completed the opening handshake. `buffered` holds bytes read
    /// past the handshake; frames over `max_frame` and messages over `max_message` bytes
    /// are refused with close code 1009.
    #[must_use]
    pub const fn new(
        stream: S,
        role: Role,
        buffered: Vec<u8>,
        protocol: Option<String>,
        max_frame: usize,
        max_message: usize,
    ) -> Self {
        Self {
            stream,
            role,
            decoder: Decoder::new(role, max_frame, max_message),
            buffer: buffered,
            protocol,
            sent_close: false,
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
        if self.sent_close {
            return Err(Error::Closed);
        }
        if matches!(message, Message::Close(_)) {
            self.sent_close = true;
        }
        let mut frame = Vec::new();
        encode(&message, (self.role == Role::Client).then(mask), &mut frame);
        self.stream.write_all(&frame).await?;
        self.stream.flush().await?;
        Ok(())
    }

    /// Send a binary message from borrowed data (no copy into a [`Message`]).
    ///
    /// # Errors
    ///
    /// * As [`WebSocket::send`]
    pub async fn send_binary(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.sent_close {
            return Err(Error::Closed);
        }
        let mut frame = Vec::with_capacity(data.len() + 14);
        switchy_http_wire::ws::encode_binary(
            data,
            (self.role == Role::Client).then(mask),
            &mut frame,
        );
        self.stream.write_all(&frame).await?;
        self.stream.flush().await?;
        Ok(())
    }

    /// The next message; `None` once the peer has closed the connection.
    ///
    /// A received close is returned as [`Message::Close`] (and answered with an echo); the
    /// call after it returns `None`.
    pub async fn next(&mut self) -> Option<Result<Message, Error>> {
        if self.received_close {
            return None;
        }
        loop {
            let decoded = self.decoder.decode(&self.buffer).map(|(message, taken)| {
                self.buffer.drain(..taken);
                message
            });
            match decoded {
                Ok(Some(message)) => {
                    if let Message::Close(frame) = &message {
                        self.received_close = true;
                        if !self.sent_close {
                            let echo = Message::Close(frame.as_ref().map(|frame| CloseFrame {
                                code: frame.code,
                                reason: String::new(),
                            }));
                            let _ = self.send(echo).await;
                        }
                    }
                    return Some(Ok(message));
                }
                Ok(None) => {}
                Err(error) => {
                    self.received_close = true;
                    if !self.sent_close {
                        let _ = self
                            .send(Message::Close(Some(CloseFrame {
                                code: error.close_code(),
                                reason: String::new(),
                            })))
                            .await;
                    }
                    return Some(Err(Error::Protocol(error)));
                }
            }
            let mut chunk = vec![0; READ_CHUNK];
            match self.stream.read(&mut chunk).await {
                Ok(0) => {
                    self.received_close = true;
                    return None;
                }
                Ok(read) => self.buffer.extend_from_slice(&chunk[..read]),
                Err(error) => return Some(Err(Error::Io(error))),
            }
        }
    }

    /// Send a close (if none was sent) and shut the transport down.
    ///
    /// # Errors
    ///
    /// * [`Error::Io`] if the transport fails
    pub async fn close(&mut self, frame: Option<CloseFrame>) -> Result<(), Error> {
        if !self.sent_close {
            self.send(Message::Close(frame)).await?;
        }
        self.stream.shutdown().await?;
        Ok(())
    }

    /// The underlying stream.
    pub fn into_inner(self) -> S {
        self.stream
    }
}
