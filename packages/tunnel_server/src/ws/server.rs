//! WebSocket server implementation for managing tunnel connections.
//!
//! This module provides the core WebSocket server that manages client connections,
//! routes HTTP requests through tunnels, handles WebSocket message passing, and
//! coordinates connection lifecycle. It uses an async command-based architecture
//! for thread-safe operation.

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use moosicbox_tunnel::{
    MAX_MESSAGE_SIZE, TunnelAbortRequest, TunnelClientCount, TunnelRequest, TunnelResponse,
    TunnelWsBinaryMessage, TunnelWsRequest, TunnelWsResponse,
};
use moosicbox_tunnel_server::CANCELLATION_TOKEN;
use serde_json::Value;
use strum_macros::AsRefStr;
use switchy_async::sync::{
    RwLock,
    mpsc::{SendError, Sender as UnboundedSender},
    oneshot,
};
use thiserror::Error;

use crate::{
    limits::HeldBytes,
    ws::{ConnId, ConnectionRole, Msg},
};

use self::service::{Commander, CommanderError};

/// A command received by the [`WsServer`].
///
/// Commands are used to communicate with the WebSocket server asynchronously.
/// Each variant represents a different operation that can be performed on the server.
#[derive(Debug, AsRefStr)]
pub enum Command {
    /// Establish a new WebSocket connection.
    Connect {
        /// Channel sender for messages to this connection.
        conn_tx: UnboundedSender<Msg>,
        /// Response channel to send back the connection ID.
        res_tx: oneshot::Sender<ConnId>,
        /// The unique identifier for the client.
        client_id: String,
        /// What the connection is for.
        role: ConnectionRole,
    },

    /// Close an existing WebSocket connection.
    Disconnect {
        /// The connection ID to disconnect.
        conn: ConnId,
    },

    /// Start tracking a new HTTP request being tunneled.
    RequestStart {
        /// The unique identifier for this request.
        request_id: u64,
        /// The client ID of the `MoosicBox` server the request is for.
        client_id: String,
        /// Channel to send response data chunks. It is dropped once nothing
        /// more can come.
        sender: UnboundedSender<TunnelResponse>,
        /// Counts the bytes in that channel until the client takes them.
        held: Arc<HeldBytes>,
        /// Channel to send response headers. It is dropped without any if the
        /// server's connection is lost first.
        headers_sender: oneshot::Sender<RequestHeaders>,
        /// Channel to tell which connection to send the request to. It is
        /// dropped if the server isn't connected.
        started: oneshot::Sender<SenderConnection>,
    },

    /// Forget an HTTP request, and tell the server to stop answering it if it
    /// isn't done.
    RequestEnd {
        /// The unique identifier for the request that ended.
        request_id: u64,
        /// Whether the whole response came through.
        completed: bool,
    },

    /// Receive a response from a tunneled HTTP request.
    Response {
        /// The response data from the client.
        response: TunnelResponse,
        /// The connection ID that sent this response.
        conn_id: ConnId,
    },

    /// Pass a client's WebSocket message on to its `MoosicBox` server.
    WsRequest {
        /// The client connection the message came from.
        conn_id: ConnId,
        /// The client ID of the server the message is for.
        client_id: String,
        /// The message.
        body: Value,
        /// Optional profile identifier for request routing.
        profile: Option<String>,
    },

    /// Broadcast or send a WebSocket message to clients.
    WsMessage {
        /// The client ID of the sender the message came from. Only that
        /// sender's clients receive it.
        client_id: String,
        /// The WebSocket message to send.
        message: TunnelWsResponse,
    },

    /// Broadcast or send a binary WebSocket message to clients.
    WsBinaryMessage {
        /// The client ID of the sender the message came from. Only that
        /// sender's clients receive it.
        client_id: String,
        /// The binary WebSocket message to send.
        message: TunnelWsBinaryMessage,
    },

    /// Send a WebSocket response back to the originating connection.
    WsResponse {
        /// The client ID of the sender the response came from. Only one of
        /// that sender's clients can receive it.
        client_id: String,
        /// The WebSocket response to send.
        response: TunnelWsResponse,
    },

    /// Send a direct message to a specific connection.
    Message {
        /// The message content to send.
        msg: Msg,
        /// The target connection ID.
        conn: ConnId,
    },
}

impl std::fmt::Display for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Async service wrapper types for [`WsServer`] commands and handle operations.
///
/// Commands are handled one at a time, in the order they came, so a client's
/// messages keep their order. None of them may wait for anything slow, since
/// that would hold up all connections.
pub mod service {
    moosicbox_async_service::async_service_sequential!(super::Command, super::WsServer);
}

#[moosicbox_async_service::async_trait]
impl service::Processor for service::Service {
    type Error = service::Error;

    async fn on_start(&mut self) -> Result<(), Self::Error> {
        self.token = CANCELLATION_TOKEN.clone();
        Ok(())
    }

    async fn process_command(
        ctx: Arc<RwLock<WsServer>>,
        command: Command,
    ) -> Result<(), Self::Error> {
        log::trace!("process_command command={command}");
        ctx.write().await.process(command);
        Ok(())
    }
}

/// HTTP response headers from a tunneled request.
///
/// Contains the status code and headers that were received from the client
/// handling the tunneled HTTP request.
#[derive(Debug)]
pub struct RequestHeaders {
    /// HTTP status code of the response.
    pub status: u16,
    /// HTTP headers of the response as key-value pairs.
    pub headers: BTreeMap<String, String>,
}

/// WebSocket server managing tunnel connections and HTTP request proxying.
///
/// The server maintains active WebSocket connections from clients and routes HTTP
/// requests through those connections. It handles both sender connections (which
/// respond to HTTP requests) and client connections (which can initiate WebSocket
/// requests).
#[derive(Debug)]
pub struct WsServer {
    /// Map of all connection IDs to their message senders (both senders and clients).
    sessions: BTreeMap<ConnId, UnboundedSender<Msg>>,
    /// Map of client connection IDs to their message senders.
    clients: BTreeMap<ConnId, UnboundedSender<Msg>>,
    /// Map of client connection IDs to the client ID (the `MoosicBox` server)
    /// they are connected to.
    client_ids: BTreeMap<ConnId, String>,
    /// Map of client IDs to the connections of that `MoosicBox` server, the
    /// newest last. That one gets the requests, and the one before it takes
    /// over when it closes.
    sender_conns: BTreeMap<String, Vec<SenderConnection>>,
    /// Sender connections that asked to be told their client count.
    client_count_senders: BTreeSet<ConnId>,
    /// Map of request IDs to the HTTP requests in flight.
    requests: BTreeMap<u64, PendingRequest>,
}

/// The connection of a `MoosicBox` server that answers requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderConnection {
    /// The connection ID.
    pub conn_id: ConnId,
    /// The version of the tunnel protocol the server speaks.
    pub protocol: u32,
}

/// An HTTP request whose response isn't complete.
#[derive(Debug)]
struct PendingRequest {
    /// The connection the request was sent to, and that has to answer it.
    conn_id: ConnId,
    sender: UnboundedSender<TunnelResponse>,
    held: Arc<HeldBytes>,
    /// Taken once the headers came.
    headers_sender: Option<oneshot::Sender<RequestHeaders>>,
}

/// Errors that can occur when sending WebSocket messages.
#[derive(Debug, Error)]
pub enum WebsocketMessageError {
    /// The specified connection ID is not currently connected.
    #[error("Session {0} not connected")]
    NoSession(ConnId),
    /// Failed to send a message through the WebSocket channel.
    #[error(transparent)]
    WebsocketSend(#[from] SendError<Msg>),
}

impl WsServer {
    /// Create a new WebSocket server instance.
    ///
    /// Initializes an empty server with no active connections. The server is ready
    /// to accept WebSocket connections and route HTTP requests through tunnel connections.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            sessions: BTreeMap::new(),
            clients: BTreeMap::new(),
            client_ids: BTreeMap::new(),
            sender_conns: BTreeMap::new(),
            client_count_senders: BTreeSet::new(),
            requests: BTreeMap::new(),
        }
    }

    fn process(&mut self, command: Command) {
        match command {
            Command::Connect {
                client_id,
                conn_tx,
                res_tx,
                role,
            } => {
                let id = self.connect(client_id, role, conn_tx);
                if res_tx.send(id).is_err() {
                    log::debug!("Connection id={id} was gone before it was registered");
                    self.remove_connection(id);
                }
            }

            Command::Disconnect { conn } => self.remove_connection(conn),

            Command::RequestStart {
                request_id,
                client_id,
                sender,
                held,
                headers_sender,
                started,
            } => {
                let Some(connection) = self.newest_sender(&client_id) else {
                    log::warn!(
                        "No server connected for request_id={request_id} client_id={client_id}"
                    );
                    return;
                };
                self.requests.insert(
                    request_id,
                    PendingRequest {
                        conn_id: connection.conn_id,
                        sender,
                        held,
                        headers_sender: Some(headers_sender),
                    },
                );
                // An error means that the request has just ended, and says so itself.
                let _ = started.send(connection);
            }

            Command::RequestEnd {
                request_id,
                completed,
            } => self.end_request(request_id, completed),

            Command::Response { response, conn_id } => self.handle_response(conn_id, response),

            Command::WsRequest {
                conn_id,
                client_id,
                body,
                profile,
            } => self.forward_ws_request(conn_id, &client_id, body, profile),

            Command::WsMessage { client_id, message } => self.route_ws_message(
                &client_id,
                &message.body.to_string().into(),
                message.to_connection_ids.as_deref(),
                message.exclude_connection_ids.as_deref(),
            ),

            Command::WsBinaryMessage { client_id, message } => self.route_ws_message(
                &client_id,
                &message.bytes.into(),
                message.to_connection_ids.as_deref(),
                message.exclude_connection_ids.as_deref(),
            ),

            Command::WsResponse {
                client_id,
                response,
            } => {
                let conn_id = response.request_id;
                if self.client_ids.get(&conn_id) != Some(&client_id) {
                    log::debug!("Dropping ws response for {conn_id}, which is gone");
                    return;
                }
                if let Err(error) = self.send_message_to(conn_id, response.body.to_string()) {
                    log::error!("Failed to send WsResponse to {conn_id}: {error}");
                }
            }

            Command::Message { conn, msg } => {
                let size = msg.size();
                if let Err(error) = self.send_message_to(conn, msg) {
                    log::error!("Failed to send message to {conn} size={size}: {error}");
                }
            }
        }
    }

    fn forward_ws_request(
        &self,
        conn_id: ConnId,
        client_id: &str,
        body: Value,
        profile: Option<String>,
    ) {
        let Some(sender) = self.newest_sender(client_id) else {
            log::warn!("No server connected for ws request client_id={client_id}");
            return;
        };
        // The server repeats the request ID in its answer, so the client's
        // connection ID is all it takes to find the way back.
        let request = TunnelRequest::Ws(TunnelWsRequest {
            conn_id,
            request_id: conn_id,
            body,
            connection_id: None,
            profile,
        });
        let message = serde_json::to_string(&request).expect("TunnelRequest serializes");
        if message.len() > MAX_MESSAGE_SIZE {
            log::error!(
                "Dropping ws request from {conn_id}: {} bytes are more than {MAX_MESSAGE_SIZE}",
                message.len()
            );
            return;
        }
        if let Err(error) = self.send_message_to(sender.conn_id, message) {
            log::error!("Failed to send WsRequest to {}: {error}", sender.conn_id);
        }
    }

    fn handle_response(&mut self, conn_id: ConnId, mut response: TunnelResponse) {
        let request_id = response.request_id;

        // Packets still come for a while after a request was aborted.
        let Some(request) = self.requests.get_mut(&request_id) else {
            log::debug!("Dropping response packet for request_id={request_id}, which has ended");
            // The start of a response nobody asked for on this connection: the
            // sender read the request before it had to connect again
            if response.packet_id == 1 {
                self.abort_response(conn_id, request_id);
            }
            return;
        };
        if request.conn_id != conn_id {
            log::warn!("Connection {conn_id} answered request_id={request_id} of another one");
            return;
        }

        if let Some(status) = response.status
            && let Some(headers) = response.headers.take()
            && let Some(headers_sender) = request.headers_sender.take()
        {
            log::debug!("Response request_id={request_id} status={status} headers={headers:?}");
            // An error means that the request has just ended, and says so itself.
            let _ = headers_sender.send(RequestHeaders { status, headers });
        }
        let last = response.last;
        let too_much = request.held.add(response.bytes.len());
        let _ = request.sender.send(response);

        if let Some(held) = too_much
            && !last
        {
            log::error!(
                "Ending request_id={request_id}: its client is too slow, and {held} bytes wait for \
                 it (MAX_HELD_BYTES)"
            );
            // The client still gets what is held, and then sees that the
            // response is cut off
            self.end_request(request_id, false);
        }
    }

    /// The connection of the server `client_id` that gets its requests.
    fn newest_sender(&self, client_id: &str) -> Option<SenderConnection> {
        self.sender_conns.get(client_id)?.last().copied()
    }

    fn end_request(&mut self, request_id: u64, completed: bool) {
        let Some(request) = self.requests.remove(&request_id) else {
            return;
        };
        log::debug!("Request {request_id} ended completed={completed}");
        if !completed {
            self.abort_response(request.conn_id, request_id);
        }
    }

    /// Tells the sender `conn_id` to stop answering a request.
    fn abort_response(&self, conn_id: ConnId, request_id: u64) {
        let abort = TunnelRequest::Abort(TunnelAbortRequest { request_id });
        let message = serde_json::to_string(&abort).expect("TunnelRequest serializes");
        if let Err(error) = self.send_message_to(conn_id, message) {
            log::debug!("Failed to abort request_id={request_id}: {error}");
        }
    }

    /// Send message directly to the user.
    fn send_message_to(
        &self,
        id: ConnId,
        msg: impl Into<Msg>,
    ) -> Result<(), WebsocketMessageError> {
        if let Some(session) = self.sessions.get(&id) {
            let message = msg.into();
            log::debug!("Sending message to {id} size={}", message.size());
            // errors if client disconnected abruptly and hasn't been timed-out yet
            Ok(session.send(message)?)
        } else {
            Err(WebsocketMessageError::NoSession(id))
        }
    }

    /// Send a WebSocket message from the sender for `client_id` to the
    /// clients it is addressed to: the listed connections if there are any,
    /// otherwise every one of its clients except the excluded ones.
    ///
    /// Only clients connected for `client_id` receive the message, so one
    /// `MoosicBox` server's events never reach another server's clients. A
    /// client that can't be reached doesn't stop the others from receiving it.
    fn route_ws_message(
        &self,
        client_id: &str,
        msg: &Msg,
        to_connection_ids: Option<&[ConnId]>,
        exclude_connection_ids: Option<&[ConnId]>,
    ) {
        log::debug!(
            "Routing ws message client_id={client_id} to={to_connection_ids:?} exclude={exclude_connection_ids:?} size={}",
            msg.size()
        );
        let recipients = self
            .client_ids
            .iter()
            .filter(|(_, id)| id.as_str() == client_id)
            .map(|(conn_id, _)| *conn_id)
            .filter(|conn_id| {
                to_connection_ids
                    .as_ref()
                    .is_none_or(|ids| ids.contains(conn_id))
            })
            .filter(|conn_id| {
                exclude_connection_ids
                    .as_ref()
                    .is_none_or(|ids| !ids.contains(conn_id))
            });

        for conn_id in recipients {
            let Some(client) = self.clients.get(&conn_id) else {
                continue;
            };
            // errors if client disconnected abruptly and hasn't been timed-out yet
            if let Err(error) = client.send(msg.clone()) {
                log::error!("Failed to send ws message to {conn_id}: {error:?}");
            }
        }
    }

    /// Register new session and assign unique ID to this session
    fn connect(
        &mut self,
        client_id: String,
        role: ConnectionRole,
        tx: UnboundedSender<Msg>,
    ) -> ConnId {
        // Register session with random connection ID. It is never 0, which
        // stands for "all clients" where a request ID is expected.
        let id = switchy_random::rng().next_u64().max(1);

        self.sessions.insert(id, tx.clone());

        if let ConnectionRole::Sender {
            client_counts,
            protocol,
        } = role
        {
            log::info!(
                "connect: Adding sender connection client_id={client_id} conn_id={id} protocol={protocol}"
            );
            let connection = SenderConnection {
                conn_id: id,
                protocol,
            };
            self.sender_conns
                .entry(client_id.clone())
                .or_default()
                .push(connection);
            if client_counts {
                self.client_count_senders.insert(id);
                // Let the sender know straight away whether anyone is listening.
                self.send_client_count(id, &client_id);
            }
        } else {
            log::info!("connect: Adding client connection client_id={client_id} conn_id={id}");
            self.add_client(id, client_id, tx);
        }

        log::debug!("connect: {} connections", self.sessions.len());
        id
    }

    /// Track a client connection and tell its sender how many clients it has.
    fn add_client(&mut self, id: ConnId, client_id: String, tx: UnboundedSender<Msg>) {
        self.clients.insert(id, tx);
        self.client_ids.insert(id, client_id);
        self.notify_client_count(&self.client_ids[&id]);
    }

    /// Forget a connection. If it was a client, tell its sender how many
    /// clients it has left. If it was a sender, the requests it didn't answer
    /// yet fail.
    fn remove_connection(&mut self, conn_id: ConnId) {
        if self.sessions.remove(&conn_id).is_some() {
            log::debug!(
                "disconnect: Removed session conn_id={conn_id}, {} left",
                self.sessions.len()
            );
        }
        if self.clients.remove(&conn_id).is_some() {
            log::info!("disconnect: Removed client connection conn_id={conn_id}");
        }
        self.client_count_senders.remove(&conn_id);
        let mut taken_over = None;
        self.sender_conns.retain(|client_id, senders| {
            let Some(index) = senders.iter().position(|x| x.conn_id == conn_id) else {
                return true;
            };
            senders.remove(index);
            log::info!(
                "disconnect: Removed sender connection client_id={client_id} conn_id={conn_id}, {} left",
                senders.len()
            );
            if index > 0 && index == senders.len() {
                taken_over = Some(client_id.clone());
            }
            !senders.is_empty()
        });
        if let Some(client_id) = taken_over {
            // It wasn't told while another one was newer
            self.notify_client_count(&client_id);
        }
        // Dropping their channels tells the requests that nothing more comes.
        self.requests
            .retain(|_, request| request.conn_id != conn_id);
        if let Some(client_id) = self.client_ids.remove(&conn_id) {
            self.notify_client_count(&client_id);
        }
    }

    /// How many clients are connected for a client ID.
    fn client_count(&self, client_id: &str) -> u64 {
        self.client_ids
            .values()
            .filter(|id| id.as_str() == client_id)
            .count() as u64
    }

    /// Tell the sender connected for `client_id`, if any, how many clients it
    /// has.
    fn notify_client_count(&self, client_id: &str) {
        if let Some(sender) = self.newest_sender(client_id) {
            self.send_client_count(sender.conn_id, client_id);
        }
    }

    /// Send the sender connection `sender_conn_id` its current client count,
    /// if it asked for client counts.
    fn send_client_count(&self, sender_conn_id: ConnId, client_id: &str) {
        if !self.client_count_senders.contains(&sender_conn_id) {
            return;
        }
        let count = self.client_count(client_id);
        log::debug!(
            "Sending client count client_id={client_id} conn_id={sender_conn_id} count={count}"
        );
        let message =
            serde_json::to_string(&TunnelRequest::ClientCount(TunnelClientCount { count }))
                .expect("TunnelRequest serializes");
        if let Err(error) = self.send_message_to(sender_conn_id, message) {
            log::debug!("Failed to send client count to {sender_conn_id}: {error:?}");
        }
    }
}

impl service::Handle {
    /// Register client message sender and obtain connection ID.
    ///
    /// Establishes a new WebSocket connection with the server and returns a unique
    /// connection ID. The connection can be either a sender (handling HTTP requests)
    /// or a client (initiating WebSocket requests).
    ///
    /// # Errors
    ///
    /// * Returns [`CommanderError`] if the server has shut down.
    pub async fn connect(
        &self,
        client_id: &str,
        role: ConnectionRole,
        conn_tx: UnboundedSender<Msg>,
    ) -> Result<ConnId, CommanderError> {
        let (res_tx, res_rx) = oneshot::channel();
        self.send_command(Command::Connect {
            conn_tx,
            res_tx,
            client_id: client_id.to_string(),
            role,
        })?;

        res_rx.await.map_err(|_| CommanderError::Send)
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_tunnel::TunnelClientCount;
    use switchy_async::sync::mpsc;

    use super::*;

    /// Registers a sender connection for `client_id`, and returns its message
    /// receiver.
    fn add_sender(server: &mut WsServer, conn_id: ConnId, client_id: &str) -> mpsc::Receiver<Msg> {
        let (tx, rx) = mpsc::unbounded();
        server.sessions.insert(conn_id, tx);
        server.client_count_senders.insert(conn_id);
        server
            .sender_conns
            .entry(client_id.to_string())
            .or_default()
            .push(SenderConnection {
                conn_id,
                protocol: 2,
            });
        rx
    }

    /// Starts a request to `client_id`, and returns its response packets.
    fn start_request(
        server: &mut WsServer,
        request_id: u64,
        client_id: &str,
    ) -> mpsc::Receiver<TunnelResponse> {
        let (headers_sender, _headers) = oneshot::channel();
        let (sender, packets) = mpsc::unbounded();
        let (started, _started) = oneshot::channel();
        server.process(Command::RequestStart {
            request_id,
            client_id: client_id.to_string(),
            sender,
            held: Arc::new(HeldBytes::new(6)),
            headers_sender,
            started,
        });
        packets
    }

    fn packet(request_id: u64) -> TunnelResponse {
        TunnelResponse {
            request_id,
            packet_id: 1,
            last: false,
            aborted: false,
            bytes: bytes::Bytes::from_static(b"body"),
            status: Some(200),
            headers: Some(BTreeMap::new()),
        }
    }

    #[test]
    fn a_lost_server_fails_only_its_own_requests() {
        let mut server = WsServer::new();
        let _mine_rx = add_sender(&mut server, 1, "mine");
        let _other_rx = add_sender(&mut server, 2, "other");
        let _lost = start_request(&mut server, 10, "mine");
        let _kept = start_request(&mut server, 11, "other");

        server.remove_connection(1);

        assert_eq!(server.requests.keys().collect::<Vec<_>>(), [&11]);
    }

    #[test]
    fn only_the_server_that_was_asked_can_answer() {
        let mut server = WsServer::new();
        let _mine_rx = add_sender(&mut server, 1, "mine");
        let _other_rx = add_sender(&mut server, 2, "other");
        let mut packets = start_request(&mut server, 10, "mine");

        server.handle_response(2, packet(10));
        assert!(packets.try_recv().is_err());
        server.handle_response(1, packet(10));
        assert!(packets.try_recv().is_ok());
    }

    #[test]
    fn an_unfinished_request_is_aborted_and_forgotten() {
        let mut server = WsServer::new();
        let mut rx = add_sender(&mut server, 1, "mine");
        let _done = start_request(&mut server, 10, "mine");
        let _unfinished = start_request(&mut server, 11, "mine");

        server.end_request(10, true);
        server.end_request(11, false);

        assert!(server.requests.is_empty());
        assert_eq!(
            rx.try_recv().unwrap(),
            Msg::Text(r#"{"type":"ABORT","request_id":11}"#.to_string())
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_response_nobody_waits_for_is_aborted_once() {
        let mut server = WsServer::new();
        let mut rx = add_sender(&mut server, 1, "mine");

        server.handle_response(1, packet(10));
        server.handle_response(
            1,
            TunnelResponse {
                packet_id: 2,
                ..packet(10)
            },
        );

        assert_eq!(
            rx.try_recv().unwrap(),
            Msg::Text(r#"{"type":"ABORT","request_id":10}"#.to_string())
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn nothing_is_kept_of_a_hundred_thousand_requests() {
        let mut server = WsServer::new();
        let mut rx = add_sender(&mut server, 1, "mine");

        for request_id in 1..=100_000 {
            let mut packets = start_request(&mut server, request_id, "mine");
            server.handle_response(1, packet(request_id));
            assert!(packets.try_recv().is_ok());
            server.process(Command::RequestEnd {
                request_id,
                completed: request_id % 3 != 0,
            });
            while rx.try_recv().is_ok() {}
        }

        assert_eq!(server.requests.len(), 0);
        assert_eq!(server.sessions.len(), 1);
    }

    #[test]
    fn a_reconnected_server_outlives_its_old_connection() {
        let mut server = WsServer::new();
        let _old = add_sender(&mut server, 1, "mine");
        let _new = add_sender(&mut server, 2, "mine");

        server.remove_connection(1);

        assert_eq!(server.newest_sender("mine").unwrap().conn_id, 2);
    }

    #[test]
    fn an_older_connection_takes_over_when_the_newer_one_closes() {
        let mut server = WsServer::new();
        let mut oldest = add_sender(&mut server, 1, "mine");
        let _middle = add_sender(&mut server, 2, "mine");
        let _newest = add_sender(&mut server, 3, "mine");
        let _client = add_client(&mut server, 10, "mine");

        server.remove_connection(2);
        assert_eq!(server.newest_sender("mine").unwrap().conn_id, 3);
        assert_eq!(received_counts(&mut oldest), Vec::<u64>::new());

        server.remove_connection(3);
        assert_eq!(server.newest_sender("mine").unwrap().conn_id, 1);
        assert_eq!(received_counts(&mut oldest), vec![1]);

        server.remove_connection(1);
        assert_eq!(server.newest_sender("mine"), None);
        assert!(server.sender_conns.is_empty());
    }

    #[test]
    fn a_response_that_piles_up_is_ended() {
        let mut server = WsServer::new();
        let mut rx = add_sender(&mut server, 1, "mine");
        let mut packets = start_request(&mut server, 10, "mine");

        // Each has 4 bytes, and 6 may wait
        server.handle_response(1, packet(10));
        server.requests[&10].held.remove(4);
        server.handle_response(1, packet(10));
        assert!(rx.try_recv().is_err());
        server.handle_response(1, packet(10));

        assert!(server.requests.is_empty());
        assert_eq!(
            rx.try_recv().unwrap(),
            Msg::Text(r#"{"type":"ABORT","request_id":10}"#.to_string())
        );
        // What came is still there
        for _ in 0..3 {
            assert!(packets.try_recv().is_ok());
        }
        assert!(packets.try_recv().is_err());
    }

    #[test]
    fn a_ws_response_only_reaches_the_senders_own_client() {
        let mut server = WsServer::new();
        let mut client = add_client(&mut server, 10, "mine");
        let respond = |client_id: &str| Command::WsResponse {
            client_id: client_id.to_string(),
            response: TunnelWsResponse {
                request_id: 10,
                body: serde_json::json!({"ok": true}),
                exclude_connection_ids: None,
                to_connection_ids: None,
            },
        };

        server.process(respond("other"));
        assert!(client.try_recv().is_err());
        server.process(respond("mine"));
        assert_eq!(
            client.try_recv().unwrap(),
            Msg::Text(r#"{"ok":true}"#.to_string())
        );
    }

    fn add_client(server: &mut WsServer, conn_id: ConnId, client_id: &str) -> mpsc::Receiver<Msg> {
        let (tx, rx) = mpsc::unbounded();
        server.sessions.insert(conn_id, tx.clone());
        server.add_client(conn_id, client_id.to_string(), tx);
        rx
    }

    fn received_counts(rx: &mut mpsc::Receiver<Msg>) -> Vec<u64> {
        let mut counts = vec![];
        while let Ok(msg) = rx.try_recv() {
            let Msg::Text(text) = msg else {
                panic!("expected a text message, got {msg:?}");
            };
            counts.push(
                TunnelClientCount::from_message(&text)
                    .expect("a client count message")
                    .count,
            );
        }
        counts
    }

    #[test]
    fn sender_is_told_when_its_clients_connect_and_disconnect() {
        let mut server = WsServer::new();
        let mut sender_rx = add_sender(&mut server, 1, "count-test-a");

        let _client_a = add_client(&mut server, 10, "count-test-a");
        let _client_b = add_client(&mut server, 11, "count-test-a");
        server.remove_connection(10);
        server.remove_connection(11);

        assert_eq!(received_counts(&mut sender_rx), vec![1, 2, 1, 0]);
    }

    #[test]
    fn clients_of_another_server_do_not_count() {
        let mut server = WsServer::new();
        let mut sender_rx = add_sender(&mut server, 2, "count-test-b");

        let _other = add_client(&mut server, 20, "count-test-other");
        let _mine = add_client(&mut server, 21, "count-test-b");

        assert_eq!(received_counts(&mut sender_rx), vec![1]);
        assert_eq!(server.client_count("count-test-other"), 1);
    }

    #[test]
    fn sender_gets_the_current_count_when_asked() {
        let mut server = WsServer::new();
        let _client = add_client(&mut server, 30, "count-test-c");
        let mut sender_rx = add_sender(&mut server, 3, "count-test-c");

        server.send_client_count(3, "count-test-c");

        assert_eq!(received_counts(&mut sender_rx), vec![1]);
    }

    #[test]
    fn senders_that_did_not_ask_get_no_counts() {
        let mut server = WsServer::new();
        let mut sender_rx = add_sender(&mut server, 5, "count-test-e");
        server.client_count_senders.remove(&5);

        let _client = add_client(&mut server, 40, "count-test-e");
        server.remove_connection(40);

        assert!(sender_rx.try_recv().is_err());
    }

    #[test]
    fn disconnecting_a_sender_does_not_send_a_count() {
        let mut server = WsServer::new();
        let mut sender_rx = add_sender(&mut server, 4, "count-test-d");

        server.remove_connection(4);

        assert_eq!(received_counts(&mut sender_rx), Vec::<u64>::new());
    }

    #[test]
    fn binary_ws_messages_reach_clients_as_binary() {
        let mut server = WsServer::new();
        let mut client_a = add_client(&mut server, 50, "binary-test");
        let mut client_b = add_client(&mut server, 51, "binary-test");

        server.route_ws_message(
            "binary-test",
            &bytes::Bytes::from_static(&[1, 2, 3]).into(),
            None,
            Some(&[51]),
        );

        assert_eq!(
            client_a.try_recv().unwrap(),
            Msg::Binary(bytes::Bytes::from_static(&[1, 2, 3]))
        );
        assert!(client_b.try_recv().is_err());
    }

    #[test]
    fn text_ws_messages_can_target_one_connection() {
        let mut server = WsServer::new();
        let mut client_a = add_client(&mut server, 60, "text-test");
        let mut client_b = add_client(&mut server, 61, "text-test");

        server.route_ws_message("text-test", &"hello".into(), Some(&[61]), None);

        assert!(client_a.try_recv().is_err());
        assert_eq!(client_b.try_recv().unwrap(), Msg::Text("hello".to_string()));
    }

    #[test]
    fn ws_messages_only_reach_the_senders_own_clients() {
        let mut server = WsServer::new();
        let mut mine = add_client(&mut server, 70, "scope-test-mine");
        let mut theirs = add_client(&mut server, 71, "scope-test-theirs");

        server.route_ws_message("scope-test-mine", &"everyone".into(), None, None);
        server.route_ws_message("scope-test-mine", &"all but 70".into(), None, Some(&[70]));
        server.route_ws_message("scope-test-mine", &"to 71".into(), Some(&[71]), None);

        assert_eq!(mine.try_recv().unwrap(), Msg::Text("everyone".to_string()));
        assert!(mine.try_recv().is_err());
        assert!(theirs.try_recv().is_err());
    }

    #[test]
    fn an_unreachable_client_does_not_stop_the_others() {
        let mut server = WsServer::new();
        drop(add_client(&mut server, 80, "unreachable-test"));
        let mut reachable = add_client(&mut server, 81, "unreachable-test");

        server.route_ws_message("unreachable-test", &"hi".into(), None, None);

        assert_eq!(reachable.try_recv().unwrap(), Msg::Text("hi".to_string()));
    }
}
