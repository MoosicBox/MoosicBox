//! WebSocket client implementation for `MoosicBox` applications.
//!
//! This crate provides a robust WebSocket client with automatic reconnection,
//! connection management, and message handling for `MoosicBox` applications.
//!
//! # Features
//!
//! * Automatic reconnection with exponential backoff on connection failures
//! * Async/await based API using tokio
//! * Message multiplexing with separate send/receive channels
//! * Graceful cancellation and connection closing
//! * Support for text, binary, and ping/pong messages
//!
//! # Examples
//!
//! ```rust,no_run
//! # use moosicbox_app_ws::{WsClient, WsMessage};
//! # use switchy_async::sync::mpsc;
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let (client, handle) = WsClient::new("ws://localhost:8080".to_string());
//! let (tx, mut rx) = mpsc::unbounded();
//!
//! // Start the websocket connection
//! tokio::spawn(async move {
//!     client.start(None, None, "default".to_string(), || {}, tx).await
//! });
//!
//! // Receive messages
//! while let Ok(msg) = rx.recv_async().await {
//!     match msg {
//!         WsMessage::TextMessage(text) => println!("Received: {}", text),
//!         WsMessage::Message(bytes) => println!("Received {} bytes", bytes.len()),
//!         WsMessage::Ping => println!("Received ping"),
//!     }
//! }
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::future::Future;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_channel::mpsc::UnboundedSender;
use futures_util::{StreamExt as _, future, pin_mut};
use switchy_async::{
    select,
    sync::mpsc::{SendError, Sender},
    time::sleep,
    util::CancellationToken,
};
use thiserror::Error;
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error, Message},
};

fn reconnect_delay(retry_attempt: u32) -> Duration {
    let exponent = retry_attempt.saturating_sub(1).min(5);
    let base_ms = 250_u64.saturating_mul(1_u64 << exponent);
    let jitter_ms = u64::from(retry_attempt.wrapping_mul(97) % 251);
    Duration::from_millis((base_ms + jitter_ms).min(10_000))
}

/// Error type for sending bytes over a websocket connection.
#[derive(Debug, Error)]
pub enum SendBytesError {
    /// An unknown error occurred during the send operation.
    #[error("Unknown {0:?}")]
    Unknown(String),
}

/// Error type for sending messages over a websocket connection.
#[derive(Debug, Error)]
pub enum SendMessageError {
    /// An unknown error occurred during the send operation.
    #[error("Unknown {0:?}")]
    Unknown(String),
}

/// Error type for websocket connection failures.
#[derive(Debug, Error)]
pub enum ConnectWsError {
    /// The websocket connection was rejected with an HTTP 401 Unauthorized response.
    #[error("Unauthorized")]
    Unauthorized,
}

/// Messages that can be sent or received over a websocket connection.
pub enum WsMessage {
    /// A text message.
    TextMessage(String),
    /// A binary message.
    Message(Bytes),
    /// A ping message.
    Ping,
}

/// Error type for websocket send operations.
#[derive(Debug, Error)]
pub enum WebsocketSendError {
    /// An unknown error occurred during the send operation.
    #[error("Unknown: {0}")]
    Unknown(String),
}

/// Trait for types that can send messages over a websocket connection.
#[async_trait]
pub trait WebsocketSender: Send + Sync {
    /// Sends a text message over the websocket connection.
    ///
    /// # Errors
    ///
    /// * Returns [`WebsocketSendError::Unknown`] if the send operation fails
    async fn send(&self, data: &str) -> Result<(), WebsocketSendError>;

    /// Sends a ping message over the websocket connection.
    ///
    /// # Errors
    ///
    /// * Returns [`WebsocketSendError::Unknown`] if the send operation fails
    async fn ping(&self) -> Result<(), WebsocketSendError>;
}

/// Debug implementation for trait objects implementing `WebsocketSender`.
impl core::fmt::Debug for dyn WebsocketSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{{WebsocketSender}}")
    }
}

/// Error type for closing websocket connections.
#[derive(Debug, Error)]
pub enum CloseError {
    /// An unknown error occurred during the close operation.
    #[error("Unknown {0:?}")]
    Unknown(String),
}

/// A handle to a websocket connection that allows sending messages and closing the connection.
#[derive(Clone)]
pub struct WsHandle {
    sender: Arc<RwLock<Option<UnboundedSender<WsMessage>>>>,
    cancellation_token: CancellationToken,
}

impl WsHandle {
    /// Closes the websocket connection.
    ///
    /// This method signals the websocket client to gracefully shut down by canceling
    /// the internal cancellation token. The connection will close after any pending
    /// operations complete.
    pub fn close(&self) {
        self.cancellation_token.cancel();
    }
}

#[async_trait]
impl WebsocketSender for WsHandle {
    /// Sends a text message over the websocket connection.
    ///
    /// # Errors
    ///
    /// * Returns [`WebsocketSendError::Unknown`] if the send operation fails
    ///
    /// # Panics
    ///
    /// * Panics if the internal `RwLock` is poisoned
    async fn send(&self, data: &str) -> Result<(), WebsocketSendError> {
        if let Some(sender) = self.sender.read().unwrap().as_ref() {
            sender
                .unbounded_send(WsMessage::TextMessage(data.to_string()))
                .map_err(|e| WebsocketSendError::Unknown(e.to_string()))?;
        }
        Ok(())
    }

    /// Sends a ping message over the websocket connection.
    ///
    /// # Errors
    ///
    /// * Returns [`WebsocketSendError::Unknown`] if the send operation fails
    ///
    /// # Panics
    ///
    /// * Panics if the internal `RwLock` is poisoned
    async fn ping(&self) -> Result<(), WebsocketSendError> {
        if let Some(sender) = self.sender.read().unwrap().as_ref() {
            sender
                .unbounded_send(WsMessage::Ping)
                .map_err(|e| WebsocketSendError::Unknown(e.to_string()))?;
        }
        Ok(())
    }
}

/// Percent-encodes a query parameter value, keeping only the characters
/// that never need it.
fn encode_query_value(value: &str) -> String {
    use std::fmt::Write as _;

    value.bytes().fold(String::new(), |mut encoded, byte| {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
        encoded
    })
}

/// A websocket client that manages connections and message handling.
#[derive(Clone)]
pub struct WsClient {
    url: String,
    authorization: Option<String>,
    sender: Arc<RwLock<Option<UnboundedSender<WsMessage>>>>,
    cancellation_token: CancellationToken,
}

impl WsClient {
    /// Creates a new websocket client for the given URL.
    ///
    /// Returns a tuple containing the client and a handle to control the connection.
    #[must_use]
    pub fn new(url: String) -> (Self, WsHandle) {
        Self::new_inner(url, CancellationToken::new())
    }

    fn new_inner(url: String, cancellation_token: CancellationToken) -> (Self, WsHandle) {
        let sender = Arc::new(RwLock::new(None));
        let handle = WsHandle {
            sender: sender.clone(),
            cancellation_token: cancellation_token.clone(),
        };

        (
            Self {
                url,
                authorization: None,
                sender,
                cancellation_token,
            },
            handle,
        )
    }

    /// Sets a custom cancellation token for the websocket client.
    ///
    /// This allows external cancellation of the websocket connection.
    #[must_use]
    pub fn with_cancellation_token(mut self, token: CancellationToken) -> Self {
        self.cancellation_token = token;
        self
    }

    /// Signs in to the server with an access token, sent as the
    /// `authorization` query parameter since a `WebSocket` handshake can't
    /// always carry headers.
    #[must_use]
    pub fn with_authorization(mut self, token: Option<String>) -> Self {
        self.authorization = token.filter(|token| !token.is_empty());
        self
    }

    async fn message_handler(
        tx: Sender<WsMessage>,
        m: Message,
    ) -> Result<(), SendError<WsMessage>> {
        log::trace!("Received WebSocket message");
        tx.send_async(match m {
            Message::Text(m) => WsMessage::TextMessage(m.to_string()),
            Message::Binary(m) => WsMessage::Message(m),
            Message::Ping(_m) => WsMessage::Ping,
            Message::Pong(_m) => {
                log::trace!("Received pong");
                return Ok(());
            }
            // The connection's end: the stream ends after it, and the client
            // reconnects. Messages are handled where they're read now, so this
            // must not take the connection's task down with it.
            Message::Close(frame) => {
                log::debug!("Received close frame={frame:?}");
                return Ok(());
            }
            // Never yielded when reading; nothing to hand on
            Message::Frame(_m) => {
                log::trace!("Received raw frame");
                return Ok(());
            }
        })
        .await
    }

    /// Starts the websocket connection with automatic reconnection on failure.
    ///
    /// # Errors
    ///
    /// * Returns [`ConnectWsError::Unauthorized`] if the websocket connection is unauthorized
    ///
    /// # Panics
    ///
    /// * Panics if the internal `RwLock` is poisoned
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use moosicbox_app_ws::{WsClient, WsMessage};
    /// use switchy_async::sync::mpsc;
    ///
    /// # async fn run() -> Result<(), moosicbox_app_ws::ConnectWsError> {
    /// let (client, _handle) = WsClient::new("ws://localhost:8080".to_string());
    /// let (tx, _rx) = mpsc::unbounded::<WsMessage>();
    ///
    /// client
    ///     .start(None, None, "default".to_string(), || {}, tx)
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn start(
        &self,
        client_id: Option<String>,
        signature_token: Option<String>,
        profile: String,
        on_start: impl Fn() + Send + 'static,
        tx: Sender<WsMessage>,
    ) -> Result<(), ConnectWsError> {
        self.start_with_lifecycle(client_id, signature_token, profile, on_start, |_| {}, tx)
            .await
    }

    /// Starts the websocket connection and reports reconnect attempts.
    ///
    /// `on_reconnect` receives the one-based retry attempt after a failed
    /// handshake. Cancellation prevents further callback publication.
    ///
    /// # Errors
    ///
    /// * Returns [`ConnectWsError::Unauthorized`] if authentication is rejected
    pub async fn start_with_lifecycle(
        &self,
        client_id: Option<String>,
        signature_token: Option<String>,
        profile: String,
        on_start: impl Fn() + Send + 'static,
        on_reconnect: impl Fn(u32) + Send + 'static,
        tx: Sender<WsMessage>,
    ) -> Result<(), ConnectWsError> {
        self.start_handler(
            client_id,
            signature_token,
            profile,
            Self::message_handler,
            on_start,
            on_reconnect,
            tx,
        )
        .await
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::cognitive_complexity
    )]
    async fn start_handler<T, O>(
        &self,
        client_id: Option<String>,
        signature_token: Option<String>,
        profile: String,
        handler: fn(sender: Sender<T>, m: Message) -> O,
        on_start: impl Fn() + Send + 'static,
        on_reconnect: impl Fn(u32) + Send + 'static,
        tx: Sender<T>,
    ) -> Result<(), ConnectWsError>
    where
        T: Send + 'static,
        O: Future<Output = Result<(), SendError<T>>> + Send + 'static,
    {
        let url = self.url.clone();
        let sender_arc = self.sender.clone();
        let cancellation_token = self.cancellation_token.clone();

        let mut retry_attempt = 0_u32;

        loop {
            let close_token = CancellationToken::new();

            let (txf, rxf) = futures_channel::mpsc::unbounded();

            sender_arc.write().unwrap().replace(txf.clone());

            let profile_param = format!("?moosicboxProfile={profile}");
            let client_id_param = client_id
                .as_ref()
                .map_or_else(String::new, |id| format!("&clientId={id}"));
            let signature_token_param = if client_id.is_some() {
                signature_token
                    .as_ref()
                    .map_or_else(String::new, |token| format!("&signature={token}"))
            } else {
                String::new()
            };
            let authorization_param = self
                .authorization
                .as_deref()
                .map_or_else(String::new, |token| {
                    format!("&authorization={}", encode_query_value(token))
                });
            let url = format!(
                "{url}{profile_param}{client_id_param}{signature_token_param}{authorization_param}"
            );
            log::debug!("Connecting to WebSocket server");
            #[allow(clippy::redundant_pub_crate)]
            match select!(
                resp = connect_async(url) => resp,
                () = cancellation_token.cancelled() => {
                    log::debug!("Cancelling connect");
                    break;
                }
            ) {
                Ok((ws_stream, _)) => {
                    log::debug!("WebSocket handshake has been successfully completed");
                    on_start();

                    if retry_attempt > 0 {
                        log::info!("WebSocket successfully reconnected");
                        retry_attempt = 0;
                    }

                    let (write, read) = ws_stream.split();

                    let ws_writer = rxf
                        .map(|message| match message {
                            WsMessage::TextMessage(message) => {
                                moosicbox_logging::debug_or_trace!(
                                    ("Sending text packet from request"),
                                    ("Sending text packet from request message={message}")
                                );
                                Ok(Message::Text(message.into()))
                            }
                            WsMessage::Message(bytes) => {
                                log::debug!("Sending packet from request");
                                Ok(Message::Binary(bytes.to_vec().into()))
                            }
                            WsMessage::Ping => {
                                log::trace!("Sending ping");
                                Ok(Message::Ping(vec![].into()))
                            }
                        })
                        .forward(write);

                    let ws_reader = read.for_each(|m| async {
                        let m = match m {
                            Ok(m) => m,
                            Err(e) => {
                                log::error!("Send Loop error: {e:?}");
                                close_token.cancel();
                                return;
                            }
                        };

                        // In the order they arrive: a download that starts and
                        // fails at once must be heard starting, then failing
                        if let Err(e) = handler(tx.clone(), m).await {
                            log::error!("Handler Send Loop error: {e:?}");
                            close_token.cancel();
                        }
                    });

                    let pinger = switchy_async::runtime::Handle::current().spawn_with_name("ws: pinger", {
                        let txf = txf.clone();
                        let close_token = close_token.clone();
                        let cancellation_token = cancellation_token.clone();

                        async move {
                            loop {
                                select!(
                                    () = close_token.cancelled() => { break; }
                                    () = cancellation_token.cancelled() => { break; }
                                    () = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
                                        log::trace!("Sending ping to server");
                                        if let Err(e) = txf.unbounded_send(WsMessage::Ping) {
                                            log::error!("Pinger Send Loop error: {e:?}");
                                            close_token.cancel();
                                            break;
                                        }
                                    }
                                );
                            }
                        }
                    });

                    pin_mut!(ws_writer, ws_reader);
                    select!(
                        () = close_token.cancelled() => {}
                        () = cancellation_token.cancelled() => {}
                        _ = future::select(ws_writer, ws_reader) => {}
                    );
                    if !close_token.is_cancelled() {
                        close_token.cancel();
                    }
                    log::debug!("start_handler: Waiting for pinger to finish...");
                    if let Err(e) = pinger.await {
                        log::warn!("start_handler: Pinger failed to finish: {e:?}");
                    }
                    log::info!("WebSocket connection closed");
                }
                Err(Error::Http(response)) if response.status() == StatusCode::UNAUTHORIZED => {
                    log::warn!("WebSocket authentication required");
                    return Err(ConnectWsError::Unauthorized);
                }
                Err(err) => {
                    retry_attempt = retry_attempt.saturating_add(1);
                    on_reconnect(retry_attempt);
                    if retry_attempt == 1 {
                        log::warn!("WebSocket connection unavailable; reconnecting");
                    } else {
                        log::debug!("WebSocket reconnect attempt {retry_attempt} failed: {err}");
                    }
                    if let Error::Http(response) = err {
                        log::warn!(
                            "WebSocket handshake rejected with status {}",
                            response.status()
                        );
                    } else {
                        log::debug!("Failed to connect to websocket server: {err}");
                    }
                }
            }

            if retry_attempt > 0 {
                let delay = reconnect_delay(retry_attempt);
                select!(
                    () = sleep(delay) => {}
                    () = cancellation_token.cancelled() => {
                        log::debug!("Cancelling retry");
                        break;
                    }
                );
            }
        }

        log::debug!("Handler closed");

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use super::*;
    use switchy_async::sync::mpsc;

    #[test]
    fn test_reconnect_delay_is_bounded_and_increases() {
        let first = reconnect_delay(1);
        let second = reconnect_delay(2);
        let late = reconnect_delay(100);

        assert!(second > first);
        assert!(late <= Duration::from_secs(10));
        assert!(first >= Duration::from_millis(250));
    }

    #[test_log::test]
    fn test_authentication_rejection_is_terminal_without_reconnect() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
                let address = listener.local_addr().unwrap();
                let server = std::thread::spawn(move || {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = [0_u8; 1024];
                    assert!(stream.read(&mut request).unwrap() > 0);
                    stream
                        .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                        .unwrap();
                });
                let (client, _handle) = WsClient::new(format!("ws://{address}"));
                let reconnects = Arc::new(std::sync::atomic::AtomicU32::new(0));
                let callback_reconnects = reconnects.clone();
                let (tx, _rx) = mpsc::unbounded();

                let result = client
                    .start_with_lifecycle(
                        None,
                        None,
                        "master".to_string(),
                        || {},
                        move |_| {
                            callback_reconnects.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        },
                        tx,
                    )
                    .await;

                server.join().unwrap();
                assert!(matches!(result, Err(ConnectWsError::Unauthorized)));
                assert_eq!(reconnects.load(std::sync::atomic::Ordering::SeqCst), 0);
            });
    }

    #[test_log::test]
    fn test_successful_recovery_resets_retry_state_and_settles() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
                let address = listener.local_addr().unwrap();
                let server = std::thread::spawn(move || {
                    let (mut first, _) = listener.accept().unwrap();
                    let mut request = [0_u8; 1024];
                    assert!(first.read(&mut request).unwrap() > 0);
                    first
                        .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                        .unwrap();

                    let (mut second, _) = listener.accept().unwrap();
                    let mut request = [0_u8; 4096];
                    let length = second.read(&mut request).unwrap();
                    let request = std::str::from_utf8(&request[..length]).unwrap();
                    let key = request
                        .lines()
                        .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
                        .expect("Missing WebSocket key");
                    let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(
                        key.as_bytes(),
                    );
                    second
                        .write_all(
                            format!(
                                "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                            )
                            .as_bytes(),
                        )
                        .unwrap();
                });
                let (client, handle) = WsClient::new(format!("ws://{address}"));
                let starts = Arc::new(std::sync::atomic::AtomicU32::new(0));
                let callback_starts = starts.clone();
                let reconnects = Arc::new(std::sync::atomic::AtomicU32::new(0));
                let callback_reconnects = reconnects.clone();
                let callback_handle = handle.clone();
                let (tx, _rx) = mpsc::unbounded();

                let result = switchy_async::time::timeout(
                    Duration::from_secs(2),
                    client.start_with_lifecycle(
                        None,
                        None,
                        "master".to_string(),
                        move || {
                            callback_starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            callback_handle.close();
                        },
                        move |attempt| {
                            callback_reconnects.store(attempt, std::sync::atomic::Ordering::SeqCst);
                        },
                        tx,
                    ),
                )
                .await
                .expect("WebSocket recovery timed out");

                server.join().unwrap();
                result.expect("WebSocket recovery failed");
                assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);
                assert_eq!(reconnects.load(std::sync::atomic::Ordering::SeqCst), 1);
            });
    }

    /// How many messages the ordering test sends.
    const MESSAGES: usize = 200;

    /// Messages reach the receiver in the order the server sent them, on a
    /// runtime of many threads (a download's "started" must not arrive
    /// after its "failed").
    #[test_log::test]
    fn test_messages_arrive_in_the_order_they_were_sent() {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
                let address = listener.local_addr().unwrap();
                let server = std::thread::spawn(move || {
                    let mut stream = accept_websocket(&listener);
                    let frames: Vec<u8> = (0..MESSAGES)
                        .flat_map(|index| text_frame(&index.to_string()))
                        .collect();
                    stream.write_all(&frames).unwrap();
                    let mut buffer = [0_u8; 64];
                    // Held open until the client has read them all
                    let _ = stream.read(&mut buffer);
                });
                let (client, handle) = WsClient::new(format!("ws://{address}"));
                let (tx, mut rx) = mpsc::unbounded();
                let task = switchy_async::runtime::Handle::current().spawn_with_name(
                    "ws order test",
                    async move {
                        client
                            .start(None, None, "master".to_string(), || {}, tx)
                            .await
                    },
                );

                let mut received = vec![];
                while received.len() < MESSAGES {
                    let message =
                        switchy_async::time::timeout(Duration::from_secs(5), rx.recv_async())
                            .await
                            .expect("timed out waiting for a message")
                            .unwrap();
                    if let WsMessage::TextMessage(text) = message {
                        received.push(text.parse::<usize>().unwrap());
                    }
                }
                handle.close();
                let _ = switchy_async::time::timeout(Duration::from_secs(2), task).await;
                server.join().unwrap();

                assert_eq!(received, (0..MESSAGES).collect::<Vec<_>>());
            });
    }

    /// Accepts one WebSocket connection on `listener` and answers its
    /// handshake, as a server would.
    fn accept_websocket(listener: &std::net::TcpListener) -> std::net::TcpStream {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = vec![];
        let mut buffer = [0_u8; 4096];
        while !request.ends_with(b"\r\n\r\n") {
            let length = stream.read(&mut buffer).unwrap();
            assert!(length > 0, "The client hung up before its request ended");
            request.extend_from_slice(&buffer[..length]);
        }
        let request = std::str::from_utf8(&request).unwrap();
        let key = request
            .lines()
            .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
            .unwrap_or_else(|| panic!("Missing WebSocket key in {request:?}"));
        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
        stream
            .write_all(
                format!(
                    "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        stream
    }

    /// An unmasked text frame, as a server sends it.
    fn text_frame(text: &str) -> Vec<u8> {
        let mut frame = vec![0x81, u8::try_from(text.len()).unwrap()];
        frame.extend_from_slice(text.as_bytes());
        frame
    }

    /// The server closing the connection (a close frame) doesn't take the
    /// client down: it connects again and goes on handing messages on.
    #[test_log::test]
    fn test_a_server_closing_the_connection_is_reconnected_to() {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
                let address = listener.local_addr().unwrap();
                let server = std::thread::spawn(move || {
                    let mut first = accept_websocket(&listener);
                    let mut frames = text_frame("before");
                    // A close frame with no status
                    frames.extend_from_slice(&[0x88, 0x00]);
                    first.write_all(&frames).unwrap();
                    let mut buffer = [0_u8; 64];
                    // The client's close in reply, then the connection's end
                    let _ = first.read(&mut buffer);
                    drop(first);
                    let mut second = accept_websocket(&listener);
                    second.write_all(&text_frame("after")).unwrap();
                    // Held open until the client has read it
                    let _ = second.read(&mut buffer);
                });
                let (client, handle) = WsClient::new(format!("ws://{address}"));
                let (tx, mut rx) = mpsc::unbounded();
                let task = switchy_async::runtime::Handle::current().spawn_with_name(
                    "ws close test",
                    async move {
                        client
                            .start(None, None, "master".to_string(), || {}, tx)
                            .await
                    },
                );

                let mut received = vec![];
                while received.len() < 2 {
                    let message =
                        switchy_async::time::timeout(Duration::from_secs(5), rx.recv_async())
                            .await
                            .expect("timed out waiting for a message")
                            .unwrap();
                    if let WsMessage::TextMessage(text) = message {
                        received.push(text);
                    }
                }
                handle.close();
                let finished = switchy_async::time::timeout(Duration::from_secs(2), task)
                    .await
                    .expect("the client didn't stop when closed");
                assert!(finished.is_ok(), "the client's task failed: {finished:?}");
                server.join().unwrap();

                assert_eq!(received, ["before", "after"]);
            });
    }

    #[test_log::test(switchy_async::test)]
    async fn test_reconnect_cancellation_settles_promptly() {
        let (client, handle) = WsClient::new("ws://127.0.0.1:0".to_string());
        let (tx, _rx) = mpsc::unbounded();
        let task = switchy_async::runtime::Handle::current().spawn_with_name(
            "ws reconnect cancellation test",
            async move {
                client
                    .start(None, None, "master".to_string(), || {}, tx)
                    .await
            },
        );

        switchy_async::time::sleep(Duration::from_millis(50)).await;
        handle.close();

        switchy_async::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("WebSocket retry did not settle after cancellation")
            .expect("WebSocket retry task failed")
            .expect("WebSocket retry returned an unexpected error");
    }

    #[test_log::test(switchy_async::test)]
    async fn test_reconnect_callback_precedes_cancellation() {
        let (client, handle) = WsClient::new("ws://127.0.0.1:0".to_string());
        let attempts = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let callback_attempts = attempts.clone();
        let (tx, _rx) = mpsc::unbounded();
        let task = switchy_async::runtime::Handle::current().spawn_with_name(
            "ws reconnect callback test",
            async move {
                client
                    .start_with_lifecycle(
                        None,
                        None,
                        "master".to_string(),
                        || {},
                        move |attempt| {
                            callback_attempts.store(attempt, std::sync::atomic::Ordering::SeqCst);
                        },
                        tx,
                    )
                    .await
            },
        );

        switchy_async::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
        handle.close();

        switchy_async::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("WebSocket retry did not settle after cancellation")
            .expect("WebSocket retry task failed")
            .expect("WebSocket retry returned an unexpected error");
    }

    #[test_log::test(switchy_async::test)]
    async fn test_message_handler_text_message() {
        let (tx, mut rx) = mpsc::unbounded();
        let text = "hello world".to_string();
        let message = Message::Text(text.clone().into());

        let result = WsClient::message_handler(tx, message).await;

        assert!(result.is_ok());
        let received = rx.recv_async().await.unwrap();
        match received {
            WsMessage::TextMessage(s) => assert_eq!(s, text),
            _ => panic!("Expected TextMessage"),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_message_handler_binary_message() {
        let (tx, mut rx) = mpsc::unbounded();
        let data = vec![1u8, 2, 3, 4, 5];
        let message = Message::Binary(data.clone().into());

        let result = WsClient::message_handler(tx, message).await;

        assert!(result.is_ok());
        let received = rx.recv_async().await.unwrap();
        match received {
            WsMessage::Message(bytes) => assert_eq!(bytes.as_ref(), &data[..]),
            _ => panic!("Expected Message with bytes"),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_message_handler_ping() {
        let (tx, mut rx) = mpsc::unbounded();
        let message = Message::Ping(vec![].into());

        let result = WsClient::message_handler(tx, message).await;

        assert!(result.is_ok());
        let received = rx.recv_async().await.unwrap();
        assert!(matches!(received, WsMessage::Ping));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_message_handler_pong_returns_ok_without_sending() {
        let (tx, mut rx) = mpsc::unbounded();
        let message = Message::Pong(vec![].into());

        let result = WsClient::message_handler(tx, message).await;

        assert!(result.is_ok());
        // Pong messages should not be forwarded
        assert!(rx.try_recv().is_err());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_message_handler_close_returns_ok_without_sending() {
        let (tx, mut rx) = mpsc::unbounded();
        let message = Message::Close(None);

        let result = WsClient::message_handler(tx, message).await;

        assert!(result.is_ok());
        // The server closing is not a message for the app
        assert!(rx.try_recv().is_err());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_ws_handle_send_with_no_sender() {
        let handle = WsHandle {
            sender: Arc::new(RwLock::new(None)),
            cancellation_token: CancellationToken::new(),
        };

        // Send should succeed silently when there's no sender
        let result = handle.send("test message").await;
        assert!(result.is_ok());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_ws_handle_send_with_active_sender() {
        let (tx, mut rx) = futures_channel::mpsc::unbounded();
        let handle = WsHandle {
            sender: Arc::new(RwLock::new(Some(tx))),
            cancellation_token: CancellationToken::new(),
        };

        let result = handle.send("test message").await;

        assert!(result.is_ok());
        let received = rx.try_recv().unwrap();
        match received {
            WsMessage::TextMessage(s) => assert_eq!(s, "test message"),
            _ => panic!("Expected TextMessage"),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_ws_handle_send_with_closed_channel() {
        let (tx, rx) = futures_channel::mpsc::unbounded();
        // Close the receiver to simulate channel being closed
        drop(rx);

        let handle = WsHandle {
            sender: Arc::new(RwLock::new(Some(tx))),
            cancellation_token: CancellationToken::new(),
        };

        let result = handle.send("test message").await;

        assert!(result.is_err());
        match result {
            Err(WebsocketSendError::Unknown(msg)) => {
                assert!(msg.contains("send"));
            }
            _ => panic!("Expected Unknown error"),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_ws_handle_ping_with_no_sender() {
        let handle = WsHandle {
            sender: Arc::new(RwLock::new(None)),
            cancellation_token: CancellationToken::new(),
        };

        // Ping should succeed silently when there's no sender
        let result = handle.ping().await;
        assert!(result.is_ok());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_ws_handle_ping_with_active_sender() {
        let (tx, mut rx) = futures_channel::mpsc::unbounded();
        let handle = WsHandle {
            sender: Arc::new(RwLock::new(Some(tx))),
            cancellation_token: CancellationToken::new(),
        };

        let result = handle.ping().await;

        assert!(result.is_ok());
        let received = rx.try_recv().unwrap();
        assert!(matches!(received, WsMessage::Ping));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_ws_handle_ping_with_closed_channel() {
        let (tx, rx) = futures_channel::mpsc::unbounded();
        // Close the receiver to simulate channel being closed
        drop(rx);

        let handle = WsHandle {
            sender: Arc::new(RwLock::new(Some(tx))),
            cancellation_token: CancellationToken::new(),
        };

        let result = handle.ping().await;

        assert!(result.is_err());
        match result {
            Err(WebsocketSendError::Unknown(msg)) => {
                assert!(msg.contains("send"));
            }
            _ => panic!("Expected Unknown error"),
        }
    }

    #[test_log::test]
    fn test_ws_handle_close_cancels_token() {
        let token = CancellationToken::new();
        let handle = WsHandle {
            sender: Arc::new(RwLock::new(None)),
            cancellation_token: token.clone(),
        };

        assert!(!token.is_cancelled());
        handle.close();
        assert!(token.is_cancelled());
    }

    #[test_log::test]
    fn test_ws_client_new_returns_client_and_handle_with_shared_state() {
        let (client, handle) = WsClient::new("ws://localhost:8080".to_string());

        // Verify the URL is set correctly
        assert_eq!(client.url, "ws://localhost:8080");

        // Verify sender is initially None
        assert!(client.sender.read().unwrap().is_none());
        assert!(handle.sender.read().unwrap().is_none());

        // Verify they share the same sender Arc
        assert!(Arc::ptr_eq(&client.sender, &handle.sender));
    }

    #[test_log::test]
    fn test_ws_client_with_cancellation_token_replaces_token() {
        let (client, _handle) = WsClient::new("ws://localhost:8080".to_string());
        let new_token = CancellationToken::new();

        // Create a new client with a different token
        let client_with_token = client.with_cancellation_token(new_token.clone());

        // Verify the new token is used
        new_token.cancel();
        assert!(client_with_token.cancellation_token.is_cancelled());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_message_handler_returns_error_when_channel_closed() {
        let (tx, rx) = mpsc::unbounded();
        // Close the receiver to simulate channel being closed
        drop(rx);

        let message = Message::Text("test".to_string().into());
        let result = WsClient::message_handler(tx, message).await;

        // Should return an error when the channel is closed
        assert!(result.is_err());
    }
}
