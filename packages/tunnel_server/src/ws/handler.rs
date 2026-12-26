//! WebSocket connection handler for tunnel clients.
//!
//! This module implements the main WebSocket message loop that handles client
//! connections. It manages heartbeats, message routing (text/binary), and graceful
//! connection shutdown. The handler processes incoming WebSocket frames and routes
//! tunnel responses back through the server.

#![allow(clippy::future_not_send)]

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use actix_web::{
    dev,
    web::{Bytes, Payload},
};
use actix_ws::{AggregatedMessage, CloseReason, Closed, ProtocolError};
use futures_util::StreamExt as _;
use moosicbox_tunnel::{
    MAX_CLIENT_MESSAGE_SIZE, MAX_MESSAGE_SIZE, TunnelResponse, TunnelWsBinaryMessage,
    TunnelWsResponse,
};
use switchy_async::{sync::mpsc, task::JoinHandle};
use tokio::time::{MissedTickBehavior, error::Elapsed, interval, timeout};

use super::{
    ConnId, ConnectionRole, Msg,
    server::{
        Command,
        service::{Commander as _, CommanderError, Handle},
    },
};
use crate::{
    db::{delete_connection, upsert_connection},
    limits::Limits,
};

/// The slowest connection that still counts as alive while it takes in what
/// it was sent, in bytes per second.
const SLOWEST_CONNECTION: u64 = 32 * 1024;

/// The most extra time a connection gets to take in what it was sent.
const MAX_EXTRA_TIME: Duration = Duration::from_mins(2);

/// When something last came in over a connection.
///
/// Counts every part of a message, so a large one on a slow connection isn't
/// taken for silence.
#[derive(Clone)]
pub struct LastSeen(Rc<Cell<Instant>>);

impl LastSeen {
    /// Starts out as seen just now.
    pub fn now() -> Self {
        Self(Rc::new(Cell::new(switchy_time::instant_now())))
    }

    /// Passes `payload` on, and notes when something comes in.
    pub fn watch(&self, payload: Payload) -> dev::Payload {
        let last_seen = self.0.clone();
        let payload = payload.into_inner().inspect(move |_| {
            last_seen.set(switchy_time::instant_now());
        });
        dev::Payload::Stream {
            payload: Box::pin(payload),
        }
    }

    fn elapsed(&self) -> Duration {
        switchy_time::instant_now().duration_since(self.0.get())
    }
}

/// One end of a WebSocket connection.
struct Connection {
    ws_server: Handle,
    session: actix_ws::Session,
    conn_id: ConnId,
    client_id: String,
    role: ConnectionRole,
    profile: Option<String>,
    last_seen: LastSeen,
    limits: Limits,
    /// How many bytes were sent.
    sent: u64,
    /// How many of them the other side has, as far as its pongs tell.
    acknowledged: u64,
}

/// Handle WebSocket connection lifecycle and message routing.
///
/// This function manages the WebSocket connection for a tunnel client. It handles
/// incoming messages (ping/pong, text, binary), routes tunnel responses, maintains
/// connection health via heartbeats, and cleans up resources on disconnection.
///
/// The function runs until the connection is closed by either the client or server,
/// or until it showed no sign of life for too long.
///
/// # Errors
///
/// * Returns [`CommanderError`] if the WebSocket server has shut down.
#[allow(clippy::too_many_arguments)]
pub async fn handle_ws(
    ws_server: Handle,
    session: actix_ws::Session,
    msg_stream: actix_ws::MessageStream,
    client_id: String,
    role: ConnectionRole,
    profile: Option<String>,
    last_seen: LastSeen,
    limits: Limits,
) -> Result<(), CommanderError> {
    let (conn_tx, conn_rx) = mpsc::unbounded();
    let conn_id = ws_server.connect(&client_id, role, conn_tx).await?;
    log::debug!("Connection id: {conn_id}");

    let record = role
        .is_sender()
        .then(|| record_connection(client_id.clone(), conn_id));

    let mut connection = Connection {
        ws_server: ws_server.clone(),
        session,
        conn_id,
        client_id,
        role,
        profile,
        last_seen,
        limits,
        sent: 0,
        acknowledged: 0,
    };
    let close_reason = connection.run(msg_stream, conn_rx).await;

    log::debug!("handle_ws: disconnecting connection");
    let disconnected = ws_server.send_command(Command::Disconnect { conn: conn_id });
    if let Some(record) = record {
        forget_connection(record, conn_id);
    }

    // attempt to close connection gracefully
    log::debug!("handle_ws: closing connection");
    let _ = timeout(
        limits.heartbeat_interval,
        connection.session.close(close_reason),
    )
    .await;

    disconnected
}

/// Notes the connection in the database. Nothing waits for that, since the
/// tunnel works without it.
fn record_connection(client_id: String, conn_id: ConnId) -> JoinHandle<()> {
    switchy_async::runtime::Handle::current().spawn_with_name(
        "tunnel_server_record_connection",
        async move {
            if let Err(err) = upsert_connection(&client_id, &conn_id.to_string()).await {
                log::error!("Failed to record connection conn_id={conn_id}: {err:?}");
            }
        },
    )
}

/// Removes the connection from the database again, once it is in there.
fn forget_connection(record: JoinHandle<()>, conn_id: ConnId) {
    switchy_async::runtime::Handle::current().spawn_with_name(
        "tunnel_server_forget_connection",
        async move {
            let _ = record.await;
            if let Err(err) = delete_connection(&conn_id.to_string()).await {
                log::error!("Failed to remove connection conn_id={conn_id}: {err:?}");
            }
        },
    );
}

impl Connection {
    /// Passes messages on in both directions until the connection ends, and
    /// returns why it did, if there is something to tell.
    async fn run(
        &mut self,
        msg_stream: actix_ws::MessageStream,
        mut conn_rx: mpsc::Receiver<Msg>,
    ) -> Option<CloseReason> {
        let max_size = if self.role.is_sender() {
            MAX_MESSAGE_SIZE
        } else {
            MAX_CLIENT_MESSAGE_SIZE
        };
        let mut msg_stream = msg_stream
            .max_frame_size(max_size)
            .aggregate_continuations()
            .max_continuation_size(max_size);

        let mut heartbeat = interval(self.limits.heartbeat_interval);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            let open = tokio::select! {
                msg = msg_stream.recv() => match msg {
                    Some(Ok(AggregatedMessage::Close(reason))) => return reason,
                    Some(Ok(msg)) => self.receive(msg).await,
                    Some(Err(err)) => return self.refuse(&err),
                    None => {
                        log::debug!("WebSocket stream ended conn_id='{}'", self.conn_id);
                        false
                    }
                },
                msg = conn_rx.recv_async() => match msg {
                    Ok(msg) => self.send(msg).await,
                    // The WebSocket server has shut down.
                    Err(_) => false,
                },
                _ = heartbeat.tick() => self.check_heartbeat().await,
            };
            if !open {
                return None;
            }
        }
    }

    /// Logs why the other side can't be understood, and returns what to tell
    /// it.
    fn refuse(&self, err: &ProtocolError) -> Option<CloseReason> {
        log::error!(
            "WebSocket stream error conn_id='{}' client_id='{}': {err}",
            self.conn_id,
            self.client_id
        );
        matches!(err, ProtocolError::Overflow).then(|| actix_ws::CloseCode::Size.into())
    }

    /// How long the connection may be silent. It gets more time while it
    /// takes in a lot of data, since its answers only come after that.
    fn patience(&self) -> Duration {
        let outstanding = self.sent.saturating_sub(self.acknowledged);
        let extra = Duration::from_secs(outstanding / SLOWEST_CONNECTION).min(MAX_EXTRA_TIME);
        self.limits.connection_timeout + extra
    }

    /// Whether the connection is still alive. Pings it if so.
    async fn check_heartbeat(&mut self) -> bool {
        let silence = self.last_seen.elapsed();
        let patience = self.patience();
        if silence > patience {
            log::info!(
                "No sign of life from conn_id='{}' client_id='{}' for {silence:?}; disconnecting",
                self.conn_id,
                self.client_id
            );
            return false;
        }
        // The pong repeats this, which tells how much has arrived.
        let sent = self.sent.to_be_bytes();
        let result = timeout(patience, self.session.ping(&sent)).await;
        self.check_sent(&result)
    }

    /// Sends a message, and returns whether the connection is still open.
    async fn send(&mut self, msg: Msg) -> bool {
        self.sent += msg.size() as u64;
        let patience = self.patience();
        let result = match msg {
            Msg::Text(text) => timeout(patience, self.session.text(text)).await,
            Msg::Binary(bytes) => timeout(patience, self.session.binary(bytes)).await,
        };
        self.check_sent(&result)
    }

    fn check_sent(&self, result: &Result<Result<(), Closed>, Elapsed>) -> bool {
        let reason = match result {
            Ok(Ok(())) => return true,
            Ok(Err(_)) => "it is closed",
            Err(_) => "it takes nothing in",
        };
        log::info!(
            "Can't send to conn_id='{}' client_id='{}': {reason}; disconnecting",
            self.conn_id,
            self.client_id
        );
        false
    }

    /// Handles a message from the other side, and returns whether the
    /// connection is still open.
    async fn receive(&mut self, msg: AggregatedMessage) -> bool {
        let command = match msg {
            AggregatedMessage::Ping(bytes) => {
                let result = timeout(self.patience(), self.session.pong(&bytes)).await;
                return self.check_sent(&result);
            }
            AggregatedMessage::Pong(bytes) => {
                if let Ok(bytes) = <[u8; 8]>::try_from(bytes.as_ref()) {
                    self.acknowledged = u64::from_be_bytes(bytes).min(self.sent);
                }
                None
            }
            AggregatedMessage::Text(text) if self.role.is_sender() => self.sender_text(&text),
            AggregatedMessage::Text(text) => self.client_text(&text),
            AggregatedMessage::Binary(bytes) if self.role.is_sender() => self.sender_binary(bytes),
            AggregatedMessage::Binary(bytes) => {
                // The MoosicBox server's WebSocket API only speaks JSON text.
                log::warn!(
                    "Ignoring binary message from client conn_id='{}' client_id='{}' (size {})",
                    self.conn_id,
                    self.client_id,
                    bytes.len()
                );
                None
            }
            AggregatedMessage::Close(_) => return false,
        };

        // An error means that the WebSocket server has shut down.
        command.is_none_or(|command| self.ws_server.send_command(command).is_ok())
    }

    fn sender_text(&self, text: &str) -> Option<Command> {
        #[cfg(feature = "base64")]
        if let Ok(response) = TunnelResponse::try_from(text) {
            return Some(Command::Response {
                response,
                conn_id: self.conn_id,
            });
        }

        match serde_json::from_str::<TunnelWsResponse>(text) {
            Ok(message) if message.request_id == moosicbox_tunnel::WS_MESSAGE_REQUEST_ID => {
                Some(Command::WsMessage {
                    client_id: self.client_id.clone(),
                    message,
                })
            }
            Ok(response) => Some(Command::WsResponse {
                client_id: self.client_id.clone(),
                response,
            }),
            Err(err) => {
                log::error!("Invalid TunnelWsResponse (size {}): {err}", text.len());
                None
            }
        }
    }

    fn client_text(&self, text: &str) -> Option<Command> {
        match serde_json::from_str(text) {
            Ok(body) => Some(Command::WsRequest {
                conn_id: self.conn_id,
                client_id: self.client_id.clone(),
                body,
                profile: self.profile.clone(),
            }),
            Err(err) => {
                log::warn!(
                    "Ignoring message from client conn_id='{}' (size {}): {err}",
                    self.conn_id,
                    text.len()
                );
                None
            }
        }
    }

    fn sender_binary(&self, bytes: Bytes) -> Option<Command> {
        if TunnelWsBinaryMessage::is_ws_message(&bytes) {
            return match TunnelWsBinaryMessage::try_from(bytes) {
                Ok(message) => Some(Command::WsBinaryMessage {
                    client_id: self.client_id.clone(),
                    message,
                }),
                Err(err) => {
                    log::error!("Invalid binary ws message: {err:?}");
                    None
                }
            };
        }
        match TunnelResponse::try_from(bytes) {
            Ok(response) => Some(Command::Response {
                response,
                conn_id: self.conn_id,
            }),
            Err(err) => {
                log::error!("Invalid binary tunnel response: {err:?}");
                None
            }
        }
    }
}
