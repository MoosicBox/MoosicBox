//! WebSocket server implementation for managing tunnel connections.
//!
//! This module provides the core WebSocket server that manages client connections,
//! routes HTTP requests through tunnels, handles WebSocket message passing, and
//! coordinates connection lifecycle. It uses an async command-based architecture
//! for thread-safe operation.

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use moosicbox_tunnel::{
    TunnelAbortRequest, TunnelClientCount, TunnelRequest, TunnelResponse, TunnelWsBinaryMessage,
    TunnelWsRequest, TunnelWsResponse,
};
use moosicbox_tunnel_server::CANCELLATION_TOKEN;
use serde_json::Value;
use strum_macros::AsRefStr;
use switchy_async::sync::{
    RwLock,
    mpsc::{SendError, Sender as UnboundedSender},
    oneshot,
};
use switchy_async::util::CancellationToken;
use thiserror::Error;

use crate::db::{DatabaseError, delete_connection, select_connection, upsert_connection};
use crate::ws::{ConnId, ConnectionRole, Msg};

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
        /// Channel to send response data chunks.
        sender: UnboundedSender<TunnelResponse>,
        /// Channel to send response headers.
        headers_sender: oneshot::Sender<RequestHeaders>,
        /// Token used to abort the request if needed.
        abort_request_token: CancellationToken,
    },

    /// Mark an HTTP request as completed and clean up resources.
    RequestEnd {
        /// The unique identifier for the request that ended.
        request_id: u64,
    },

    /// Receive a response from a tunneled HTTP request.
    Response {
        /// The response data from the client.
        response: TunnelResponse,
        /// The connection ID that sent this response.
        conn_id: ConnId,
    },

    /// Send a WebSocket request to a client.
    WsRequest {
        /// The unique identifier for this WebSocket request.
        request_id: u64,
        /// The connection ID that initiated this request.
        conn_id: ConnId,
        /// The unique identifier for the target client.
        client_id: String,
        /// The request body as a JSON string.
        body: String,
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
pub mod service {
    moosicbox_async_service::async_service!(super::Command, super::WsServer);
}

#[moosicbox_async_service::async_trait]
impl service::Processor for service::Service {
    type Error = service::Error;

    async fn on_start(&mut self) -> Result<(), Self::Error> {
        self.token = CANCELLATION_TOKEN.clone();
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    async fn process_command(
        ctx: Arc<RwLock<WsServer>>,
        command: Command,
    ) -> Result<(), Self::Error> {
        log::debug!("process_command command={command}");
        match command {
            Command::Connect {
                client_id,
                conn_tx,
                res_tx,
                role,
            } => {
                let mut binding = ctx.write().await;
                let response = binding.connect(client_id, role, conn_tx).await;
                drop(binding);
                match response {
                    Ok(id) => {
                        log::info!("Successfully connected id={id}");
                        if let Err(error) = res_tx.send(id) {
                            log::error!("Failed to connect {error:?}");
                        }
                    }
                    Err(err) => log::error!("Failed to connect {err:?}"),
                }
            }

            Command::Disconnect { conn } => {
                let mut binding = ctx.write().await;
                let response = binding.disconnect(conn).await;
                drop(binding);
                if let Err(err) = response {
                    log::error!("Failed to disconnect {err:?}");
                }
            }

            Command::RequestStart {
                request_id,
                sender,
                headers_sender,
                abort_request_token,
            } => {
                let mut ctx = ctx.write().await;
                ctx.senders.insert(request_id, sender);
                ctx.headers_senders.insert(request_id, headers_sender);
                ctx.abort_request_tokens
                    .insert(request_id, abort_request_token);
                drop(ctx);
            }

            Command::RequestEnd { request_id } => {
                let mut ctx = ctx.write().await;
                ctx.senders.remove(&request_id);
                ctx.headers_senders.remove(&request_id);
                ctx.abort_request_tokens.remove(&request_id);
                drop(ctx);
            }

            Command::Response { response, conn_id } => {
                let request_id = response.request_id;
                log::debug!("process_command: Handling response for request_id={request_id}");

                if let (Some(status), Some(headers)) = (response.status, &response.headers) {
                    log::debug!(
                        "process_command: Response request_id={request_id} status={status} headers={headers:?}"
                    );
                    let headers_senders = {
                        let mut ctx = ctx.write().await;
                        let headers_senders = ctx.headers_senders.remove(&request_id);
                        drop(ctx);
                        headers_senders
                    };
                    if let Some(sender) = headers_senders {
                        if sender
                            .send(RequestHeaders {
                                status,
                                headers: headers.clone(),
                            })
                            .is_err()
                        {
                            log::warn!(
                                "process_command: Header sender dropped for request_id={request_id}"
                            );
                            {
                                let mut ctx = ctx.write().await;
                                ctx.headers_senders.remove(&request_id);
                                drop(ctx);
                            }
                            let response = ctx.read().await.abort_request(conn_id, request_id);
                            if let Err(err) = response {
                                log::error!(
                                    "process_command: Failed to abort request_id={request_id}: {err:?}"
                                );
                            }
                        }
                    } else {
                        log::error!(
                            "process_command: unexpected binary message request_id={request_id} (size {})",
                            response.bytes.len()
                        );
                    }
                }

                let sender = ctx.read().await.senders.get(&request_id).cloned();

                if let Some(sender) = sender {
                    let packet_id = response.packet_id;
                    let last = response.last;
                    let status = response.status;
                    log::trace!(
                        "process_command: Sending response for request_id={request_id} packet_id={packet_id} last={last} status={status:?}"
                    );
                    if sender.send(response).is_err() {
                        log::debug!("process_command: Sender dropped for request_id={request_id}");
                        let mut binding = ctx.write().await;
                        binding.senders.remove(&request_id);
                        drop(binding);
                        let response = ctx.read().await.abort_request(conn_id, request_id);
                        if let Err(err) = response {
                            log::error!(
                                "process_command: Failed to abort request_id={request_id} {err:?}"
                            );
                        }
                    } else {
                        log::trace!(
                            "process_command: Sent response for request_id={request_id} packet_id={packet_id} last={last} status={status:?}"
                        );
                    }
                } else {
                    log::error!(
                        "process_command: unexpected binary message request_id={request_id} (size {})",
                        response.bytes.len()
                    );
                }
            }

            Command::WsRequest {
                conn_id,
                client_id,
                request_id,
                body,
                profile,
            } => match get_connection_id(&client_id).await {
                Ok(client_conn_id) => {
                    let value: Value = serde_json::from_str(&body).unwrap();
                    let body = TunnelRequest::Ws(TunnelWsRequest {
                        conn_id,
                        request_id,
                        body: value,
                        connection_id: None,
                        profile,
                    });
                    let binding = ctx.read().await;
                    let response = binding
                        .send_message_to(client_conn_id, serde_json::to_string(&body).unwrap());
                    drop(binding);

                    if let Err(error) = response {
                        log::error!("Failed to send WsRequest to {client_conn_id}: {error:?}");
                    }
                    let mut binding = ctx.write().await;
                    binding.ws_requests.insert(request_id, conn_id);
                    drop(binding);
                }
                Err(err) => {
                    log::error!("Failed to get connection id: {err:?}");
                }
            },

            Command::WsMessage { client_id, message } => {
                ctx.read().await.route_ws_message(
                    &client_id,
                    &message.body.to_string().into(),
                    message.to_connection_ids.as_deref(),
                    message.exclude_connection_ids.as_deref(),
                );
            }

            Command::WsBinaryMessage { client_id, message } => {
                ctx.read().await.route_ws_message(
                    &client_id,
                    &message.bytes.into(),
                    message.to_connection_ids.as_deref(),
                    message.exclude_connection_ids.as_deref(),
                );
            }

            Command::WsResponse { response } => {
                let binding = ctx.read().await;
                let ws_id = binding.ws_requests.get(&response.request_id).copied();
                drop(binding);
                if let Some(ws_id) = ws_id {
                    let binding = ctx.read().await;
                    let response = binding.send_message_to(ws_id, response.body.to_string());
                    drop(binding);
                    if let Err(error) = response {
                        log::error!("Failed to send WsResponse to {ws_id}: {error:?}");
                    }
                } else {
                    log::error!("unexpected ws response {}", response.request_id);
                }
            }

            Command::Message { conn, msg } => {
                let binding = ctx.read().await;
                let response = binding.send_message_to(conn, msg.clone());
                drop(binding);
                if let Err(error) = response {
                    log::error!("Failed to send message to {conn}: {msg:?}: {error:?}");
                }
            }
        }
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
    /// Sender connections that asked to be told their client count.
    client_count_senders: BTreeSet<ConnId>,
    /// Map of request IDs to their response data senders.
    senders: BTreeMap<u64, UnboundedSender<TunnelResponse>>,
    /// Map of request IDs to their response headers senders.
    headers_senders: BTreeMap<u64, oneshot::Sender<RequestHeaders>>,
    /// Map of request IDs to their abort tokens for cancellation.
    abort_request_tokens: BTreeMap<u64, CancellationToken>,

    /// Tracks total number of historical connections established.
    visitor_count: Arc<AtomicUsize>,

    /// Map of WebSocket request IDs to the connection IDs that initiated them.
    ws_requests: BTreeMap<u64, ConnId>,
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
    pub fn new() -> Self {
        Self {
            sessions: BTreeMap::new(),
            clients: BTreeMap::new(),
            client_ids: BTreeMap::new(),
            client_count_senders: BTreeSet::new(),
            senders: BTreeMap::new(),
            headers_senders: BTreeMap::new(),
            abort_request_tokens: BTreeMap::new(),
            visitor_count: Arc::new(AtomicUsize::new(0)),
            ws_requests: BTreeMap::new(),
        }
    }

    fn abort_request(&self, id: ConnId, request_id: u64) -> Result<(), WebsocketMessageError> {
        log::debug!("Aborting request {request_id} (conn_id={id})");
        if let Some(abort_token) = self.abort_request_tokens.get(&request_id) {
            abort_token.cancel();
        } else {
            log::debug!("No abort token for request {request_id}");
        }
        let body = TunnelRequest::Abort(TunnelAbortRequest { request_id });
        self.send_message_to(id, serde_json::to_string(&body).unwrap())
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
    async fn connect(
        &mut self,
        client_id: String,
        role: ConnectionRole,
        tx: UnboundedSender<Msg>,
    ) -> Result<ConnId, DatabaseError> {
        // register session with random connection ID
        let id = switchy_random::rng().next_u64();

        log::debug!("connect: Someone joined {id} role={role:?}");

        self.sessions.insert(id, tx.clone());

        if let ConnectionRole::Sender { client_counts } = role {
            log::info!("connect: Adding sender connection client_id={client_id} conn_id={id}");
            upsert_connection(&client_id, &id.to_string()).await?;
            CACHE_CONNECTIONS_MAP
                .write()
                .unwrap()
                .insert(client_id.clone(), id);
            if client_counts {
                self.client_count_senders.insert(id);
                // Let the sender know straight away whether anyone is listening.
                self.send_client_count(id, &client_id);
            }
        } else {
            log::info!("connect: Adding client connection client_id={client_id} conn_id={id}");
            self.add_client(id, client_id, tx);
        }

        let count = self.visitor_count.fetch_add(1, Ordering::SeqCst) + 1;
        log::debug!("connect: Visitor count: {count}");

        // send id back
        Ok(id)
    }

    /// Unregister connection from room map and invoke ws api disconnect.
    async fn disconnect(&mut self, conn_id: ConnId) -> Result<(), DatabaseError> {
        log::debug!("disconnect: Someone disconnected {conn_id}");
        let count = self.visitor_count.fetch_sub(1, Ordering::SeqCst) - 1;
        log::debug!("disconnect: Visitor count: {count}");

        // Forget the connection before touching the database so a database
        // error can't leave a dead connection counted as connected.
        self.remove_connection(conn_id);

        CACHE_CONNECTIONS_MAP
            .write()
            .unwrap()
            .retain(|client_id, id| {
                if *id == conn_id {
                    log::info!(
                        "disconnect: Removed sender connection client_id={client_id} conn_id={id}"
                    );
                    false
                } else {
                    log::trace!(
                        "disconnect: Retained sender connection client_id={client_id} conn_id={id}"
                    );
                    true
                }
            });

        delete_connection(&conn_id.to_string()).await?;

        Ok(())
    }

    /// Track a client connection and tell its sender how many clients it has.
    fn add_client(&mut self, id: ConnId, client_id: String, tx: UnboundedSender<Msg>) {
        self.clients.insert(id, tx);
        self.client_ids.insert(id, client_id);
        self.notify_client_count(&self.client_ids[&id]);
    }

    /// Forget a connection. If it was a client, tell its sender how many
    /// clients it has left.
    fn remove_connection(&mut self, conn_id: ConnId) {
        if self.sessions.remove(&conn_id).is_some() {
            log::debug!("disconnect: Removed session conn_id={conn_id}");
        }
        if self.clients.remove(&conn_id).is_some() {
            log::info!("disconnect: Removed client connection conn_id={conn_id}");
        }
        self.client_count_senders.remove(&conn_id);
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
        let sender_conn_id = CACHE_CONNECTIONS_MAP
            .read()
            .unwrap()
            .get(client_id)
            .copied();
        if let Some(sender_conn_id) = sender_conn_id {
            self.send_client_count(sender_conn_id, client_id);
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

/// Errors that can occur when processing WebSocket requests.
#[derive(Debug, Error)]
pub enum WsRequestError {
    /// Database operation failed.
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// Errors that can occur when looking up a connection ID.
#[derive(Error, Debug)]
pub enum ConnectionIdError {
    /// The connection ID string could not be parsed.
    #[error("Invalid Connection ID '{0}'")]
    Invalid(String),
    /// No connection was found for the specified client ID.
    #[error("Connection ID not found for client_id '{0}'")]
    NotFound(String),
    /// Database operation failed.
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

static CACHE_CONNECTIONS_MAP: LazyLock<std::sync::RwLock<BTreeMap<String, ConnId>>> =
    LazyLock::new(|| std::sync::RwLock::new(BTreeMap::new()));

impl service::Handle {
    /// Register client message sender and obtain connection ID.
    ///
    /// Establishes a new WebSocket connection with the server and returns a unique
    /// connection ID. The connection can be either a sender (handling HTTP requests)
    /// or a client (initiating WebSocket requests).
    ///
    /// # Errors
    ///
    /// * Returns [`CommanderError`] if the server command channel is closed or the server panicked.
    ///
    /// # Panics
    ///
    /// * Panics if the connection response channel is dropped before receiving the connection ID.
    pub async fn connect(
        &self,
        client_id: &str,
        role: ConnectionRole,
        conn_tx: UnboundedSender<Msg>,
    ) -> Result<ConnId, CommanderError> {
        let (res_tx, res_rx) = oneshot::channel();
        // unwrap: ws server should not have been dropped
        self.send_command_async(Command::Connect {
            conn_tx,
            res_tx,
            client_id: client_id.to_string(),
            role,
        })
        .await?;

        Ok(res_rx.await.unwrap())
    }

    /// Send a WebSocket request to a client connection.
    ///
    /// Routes a WebSocket request from one connection to another client's connection.
    /// The request is assigned a unique request ID for tracking the response.
    ///
    /// # Errors
    ///
    /// * Returns [`WsRequestError`] if the database operation fails.
    ///
    /// # Panics
    ///
    /// * Panics if sending the command to the server fails.
    pub async fn ws_request(
        &self,
        conn_id: ConnId,
        client_id: &str,
        profile: Option<String>,
        msg: impl Into<String> + Send,
    ) -> Result<(), WsRequestError> {
        let request_id = switchy_random::rng().next_u64();

        self.send_command_async(Command::WsRequest {
            request_id,
            conn_id,
            client_id: client_id.to_string(),
            body: msg.into(),
            profile,
        })
        .await
        .unwrap();
        Ok(())
    }

    /// Broadcast or send a WebSocket message to client connections.
    ///
    /// Sends a WebSocket message from the sender for `client_id` to specific
    /// connections (via `to_connection_ids`), to all except specific
    /// connections (via `exclude_connection_ids`), or to all of its clients.
    /// Clients of other client IDs never receive it.
    ///
    /// # Errors
    ///
    /// * Returns [`WsRequestError`] if the database operation fails.
    ///
    /// # Panics
    ///
    /// * Panics if sending the command to the server fails.
    pub async fn ws_message(
        &self,
        client_id: &str,
        message: TunnelWsResponse,
    ) -> Result<(), WsRequestError> {
        self.send_command_async(Command::WsMessage {
            client_id: client_id.to_string(),
            message,
        })
        .await
        .unwrap();

        Ok(())
    }

    /// Broadcast or send a binary WebSocket message to client connections.
    ///
    /// Routed the same way as [`Self::ws_message`].
    ///
    /// # Errors
    ///
    /// * Returns [`CommanderError`] if the server command channel is closed.
    pub async fn ws_binary_message(
        &self,
        client_id: &str,
        message: TunnelWsBinaryMessage,
    ) -> Result<(), CommanderError> {
        self.send_command_async(Command::WsBinaryMessage {
            client_id: client_id.to_string(),
            message,
        })
        .await
    }

    /// Send a WebSocket response back to the originating connection.
    ///
    /// Routes a WebSocket response back to the connection that initiated the request,
    /// identified by the request ID in the response.
    ///
    /// # Errors
    ///
    /// * Returns [`WsRequestError`] if the database operation fails.
    ///
    /// # Panics
    ///
    /// * Panics if sending the command to the server fails.
    pub async fn ws_response(&self, response: TunnelWsResponse) -> Result<(), WsRequestError> {
        self.send_command_async(Command::WsResponse { response })
            .await
            .unwrap();

        Ok(())
    }

    /// Unregister message sender and clean up connection resources.
    ///
    /// Removes the connection from the server and cleans up all associated state
    /// including database records and in-memory caches.
    ///
    /// # Panics
    ///
    /// * Panics if sending the disconnect command to the server fails.
    pub async fn disconnect(&self, conn: ConnId) {
        // unwrap: ws server should not have been dropped
        self.send_command_async(Command::Disconnect { conn })
            .await
            .unwrap();
    }

    /// Send an HTTP tunnel response to the request handler.
    ///
    /// Routes a response chunk from the client back to the HTTP request handler
    /// that is waiting for the response. This is used for streaming HTTP responses
    /// through the WebSocket tunnel.
    ///
    /// # Panics
    ///
    /// * Panics if sending the response command to the server fails.
    pub async fn response(&self, conn_id: ConnId, response: TunnelResponse) {
        self.send_command_async(Command::Response { conn_id, response })
            .await
            .unwrap();
    }
}

/// Look up the connection ID for a given client ID.
///
/// This function first checks an in-memory cache, and if not found, queries the
/// database to find the connection ID associated with the client ID.
///
/// # Errors
///
/// * [`ConnectionIdError::NotFound`] - No connection exists for the given client ID.
/// * [`ConnectionIdError::Invalid`] - The stored connection ID could not be parsed.
/// * [`ConnectionIdError::Database`] - Database query failed.
///
/// # Panics
///
/// Panics if the connection cache lock is poisoned.
pub async fn get_connection_id(client_id: &str) -> Result<ConnId, ConnectionIdError> {
    let existing = {
        let lock = CACHE_CONNECTIONS_MAP.read().unwrap();
        lock.get(client_id).copied()
    };
    if let Some(conn_id) = existing {
        Ok(conn_id)
    } else {
        let tunnel_ws_id = select_connection(client_id)
            .await?
            .ok_or_else(|| ConnectionIdError::NotFound(client_id.to_string()))?
            .tunnel_ws_id;

        let conn_id = tunnel_ws_id
            .parse::<ConnId>()
            .map_err(|_| ConnectionIdError::Invalid(tunnel_ws_id))?;

        CACHE_CONNECTIONS_MAP
            .write()
            .unwrap()
            .insert(client_id.to_string(), conn_id);

        Ok(conn_id)
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_tunnel::TunnelClientCount;
    use switchy_async::sync::mpsc;

    use super::*;

    /// Registers a sender connection for `client_id` without touching the
    /// database, and returns its message receiver.
    fn add_sender(server: &mut WsServer, conn_id: ConnId, client_id: &str) -> mpsc::Receiver<Msg> {
        let (tx, rx) = mpsc::unbounded();
        server.sessions.insert(conn_id, tx);
        server.client_count_senders.insert(conn_id);
        CACHE_CONNECTIONS_MAP
            .write()
            .unwrap()
            .insert(client_id.to_string(), conn_id);
        rx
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
