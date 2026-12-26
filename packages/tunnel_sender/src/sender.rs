//! Core tunnel sender implementation for managing WebSocket connections.
//!
//! This module provides the main [`TunnelSender`] type for establishing and maintaining
//! tunnel connections, along with [`TunnelSenderHandle`] for controlling active connections.
//! It handles HTTP request proxying, WebSocket message routing, and bidirectional
//! communication through tunnel connections.

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::BTreeMap,
    io::Cursor,
    sync::{
        Arc, LazyLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
#[cfg(feature = "base64")]
use base64::{Engine as _, engine::general_purpose};
use bytes::Bytes;
use futures_util::{
    Future, Stream, StreamExt,
    future::{self, ready},
    pin_mut,
};
use moosicbox_auth::AuthError;
use moosicbox_channel_utils::{MoosicBoxSender as _, futures_channel::PrioritizedSender};
use moosicbox_env_utils::default_env_usize;
use moosicbox_files::{
    api::AlbumCoverQuery,
    files::{
        album::{AlbumCoverError, get_album_cover},
        track::{get_media_info, parse_media_ref},
    },
    track_http::{MediaRequest, serve_media_request},
};
use moosicbox_music_api::SourceToMusicApi as _;
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_tunnel::{
    TunnelClientCount, TunnelEncoding, TunnelWsBinaryMessage, TunnelWsResponse,
};
use moosicbox_ws::{PlayerAction, WebsocketContext, WebsocketSendError, WebsocketSender};
use regex::Regex;
use serde_json::Value;
use switchy_async::util::CancellationToken;
use switchy_database::{config::ConfigDatabase, profiles::PROFILES};
use switchy_http::models::Method;
use thiserror::Error;
use tokio::{
    select,
    sync::{
        mpsc::{Receiver, Sender, channel, error::SendError},
        watch,
    },
    time::sleep,
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        Error, Message, Utf8Bytes,
        client::IntoClientRequest as _,
        handshake::client::Request,
        http::{HeaderValue, header::AUTHORIZATION},
    },
};

use super::{
    GetMediaInfoQuery, GetMediaQuery, SendBytesError, SendMessageError, TunnelMessage,
    TunnelRequestError,
};
use crate::{
    priority::{PriorityPolicy, TrafficClass},
    websocket_sender::TunnelWebsocketSender,
};

/// Error type for closing tunnel connections.
#[derive(Debug, Error)]
pub enum CloseError {
    /// Unknown error occurred during connection close.
    #[error("Unknown {0:?}")]
    Unknown(String),
}

/// Stored in [`TunnelState::remote_client_count`] until the tunnel server says
/// how many clients are connected. Tunnel servers that predate client counts
/// never say, so an unknown count is treated as "someone may be listening".
const UNKNOWN_CLIENT_COUNT: u64 = u64::MAX;

/// Which tunnel server the tunnel connects to, and the credentials it
/// connects with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelTarget {
    /// The tunnel server's HTTP address, such as `https://tunnel.example.com`.
    pub host: String,
    /// The tunnel server's WebSocket URL, such as
    /// `wss://tunnel.example.com/ws`.
    pub url: String,
    /// This server's client ID with the tunnel server.
    pub client_id: String,
    /// This server's access token with the tunnel server.
    pub access_token: String,
}

/// The request that connects to the tunnel server as `target`.
///
/// The access token shows that it's the server itself that connects, and not
/// someone with a media URL, which holds a signature token too. Tunnel servers
/// from before they checked it only look at the signature token.
///
/// # Errors
///
/// * [`Error`] if the tunnel server's URL or the access token can't be sent
fn connect_request(target: &TunnelTarget, signature_token: &str) -> Result<Request, Error> {
    let TunnelTarget {
        url,
        client_id,
        access_token,
        ..
    } = target;
    let mut request = format!(
        "{url}?clientId={client_id}&sender=true&clientCounts=true&signature={signature_token}"
    )
    .into_client_request()?;

    let mut authorization = HeaderValue::from_str(&format!("Bearer {access_token}"))
        .map_err(|e| Error::HttpFormat(e.into()))?;
    authorization.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, authorization);

    Ok(request)
}

/// Connection state shared between a [`TunnelSender`] and its handles.
#[derive(Debug)]
struct TunnelState {
    /// Whether the tunnel should be connected. The connection loop watches
    /// this to connect and disconnect at runtime.
    enabled: watch::Sender<bool>,
    /// Where the tunnel connects, or `None` until a tunnel server is set.
    /// The connection loop reconnects when this changes.
    target: watch::Sender<Option<TunnelTarget>>,
    /// Whether the tunnel is connected to the tunnel server right now.
    connected: AtomicBool,
    /// How many remote WebSocket clients the tunnel server has for this
    /// sender, or [`UNKNOWN_CLIENT_COUNT`].
    remote_client_count: AtomicU64,
}

impl TunnelState {
    fn new(enabled: bool, target: Option<TunnelTarget>) -> Self {
        Self {
            enabled: watch::Sender::new(enabled),
            target: watch::Sender::new(target),
            connected: AtomicBool::new(false),
            remote_client_count: AtomicU64::new(UNKNOWN_CLIENT_COUNT),
        }
    }

    fn remote_client_count(&self) -> Option<u64> {
        match self.remote_client_count.load(Ordering::SeqCst) {
            UNKNOWN_CLIENT_COUNT => None,
            count => Some(count),
        }
    }
}

/// Handle for controlling and interacting with a tunnel sender.
///
/// Provides methods to close the connection, turn the tunnel on and off, and
/// add player actions.
#[derive(Clone)]
pub struct TunnelSenderHandle {
    #[allow(clippy::type_complexity)]
    sender: Arc<RwLock<Option<PrioritizedSender<TunnelResponseMessage>>>>,
    cancellation_token: CancellationToken,
    player_actions: Arc<RwLock<Vec<(u64, PlayerAction)>>>,
    state: Arc<TunnelState>,
}

impl TunnelSenderHandle {
    /// Closes the tunnel connection by cancelling the cancellation token.
    ///
    /// A closed tunnel can't be started again; use [`Self::disable`] to turn
    /// it off for now.
    pub fn close(&self) {
        self.cancellation_token.cancel();
    }

    /// Turns the tunnel on. It connects to the tunnel server if it isn't
    /// already connected.
    pub fn enable(&self) {
        self.state.enabled.send_replace(true);
    }

    /// Turns the tunnel off. It disconnects from the tunnel server and stays
    /// disconnected until [`Self::enable`] is called.
    pub fn disable(&self) {
        self.state.enabled.send_replace(false);
    }

    /// Whether the tunnel is turned on.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        *self.state.enabled.borrow()
    }

    /// Points the tunnel at another tunnel server, or at none. A connected
    /// tunnel disconnects and, if it's turned on, connects to the new one.
    pub fn set_target(&self, target: Option<TunnelTarget>) {
        self.state.target.send_if_modified(|current| {
            if *current == target {
                false
            } else {
                *current = target;
                true
            }
        });
    }

    /// Which tunnel server the tunnel connects to, if one is set.
    #[must_use]
    pub fn target(&self) -> Option<TunnelTarget> {
        self.state.target.borrow().clone()
    }

    /// Whether the tunnel is connected to the tunnel server right now.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.state.connected.load(Ordering::SeqCst)
    }

    /// How many remote WebSocket clients are connected through the tunnel
    /// server, if the tunnel server has said.
    #[must_use]
    pub fn remote_client_count(&self) -> Option<u64> {
        self.state.remote_client_count()
    }

    /// Whether WebSocket events are worth sending through the tunnel: true
    /// unless the tunnel server has said no clients are connected.
    #[must_use]
    pub fn has_remote_clients(&self) -> bool {
        self.remote_client_count() != Some(0)
    }

    /// Sends a binary WebSocket message to the remote clients.
    ///
    /// Nothing is sent when the tunnel isn't connected or no remote clients
    /// are connected.
    ///
    /// # Errors
    ///
    /// * If the tunnel's outgoing message channel is closed
    ///
    /// # Panics
    ///
    /// * If the `sender` `RwLock` is poisoned
    pub fn send_binary(&self, message: TunnelWsBinaryMessage) -> Result<(), WebsocketSendError> {
        self.send_ws(TunnelResponseWs {
            message: Message::Binary(message.bytes),
            exclude_connection_ids: message.exclude_connection_ids,
            to_connection_ids: message.to_connection_ids,
        })
    }

    /// Queues a WebSocket message for the remote clients, unless nobody is
    /// there to receive it.
    fn send_ws(&self, ws: TunnelResponseWs) -> Result<(), WebsocketSendError> {
        if !self.has_remote_clients() {
            log::trace!("Not sending ws message through the tunnel: no remote clients");
            return Ok(());
        }
        if let Some(sender) = self.sender.read().unwrap().as_ref() {
            sender
                .send(TunnelResponseMessage::Ws(ws))
                .map_err(|e| WebsocketSendError::Unknown(e.to_string()))?;
        }
        Ok(())
    }

    /// Adds a player action to the tunnel sender.
    ///
    /// # Panics
    ///
    /// * If the `player_actions` `RwLock` is poisoned
    pub fn add_player_action(&self, id: u64, action: PlayerAction) {
        self.player_actions.write().unwrap().push((id, action));
    }
}

#[allow(unused)]
fn wrap_to_500<E: std::error::Error + Send + 'static>(e: E) -> TunnelRequestError {
    TunnelRequestError::InternalServerError(Box::new(e))
}

#[async_trait]
impl WebsocketSender for TunnelSenderHandle {
    /// Sends a message to a specific connection through the tunnel.
    ///
    /// # Panics
    ///
    /// * If the `sender` `RwLock` is poisoned
    async fn send(
        &self,
        conn_id: &str,
        data: &str,
    ) -> Result<(), moosicbox_ws::WebsocketSendError> {
        self.send_ws(TunnelResponseWs {
            message: data.into(),
            exclude_connection_ids: None,
            to_connection_ids: Some(vec![conn_id.parse::<u64>()?]),
        })
    }

    /// Sends a message to all connections through the tunnel.
    ///
    /// # Panics
    ///
    /// * If the `sender` `RwLock` is poisoned
    async fn send_all(&self, data: &str) -> Result<(), moosicbox_ws::WebsocketSendError> {
        self.send_ws(TunnelResponseWs {
            message: data.into(),
            exclude_connection_ids: None,
            to_connection_ids: None,
        })
    }

    /// Sends a message to all connections except the specified one through the tunnel.
    ///
    /// # Panics
    ///
    /// * If the `sender` `RwLock` is poisoned
    async fn send_all_except(
        &self,
        conn_id: &str,
        data: &str,
    ) -> Result<(), moosicbox_ws::WebsocketSendError> {
        self.send_ws(TunnelResponseWs {
            message: data.into(),
            exclude_connection_ids: Some(vec![conn_id.parse::<u64>()?]),
            to_connection_ids: None,
        })
    }

    /// Sends a ping control message through the tunnel.
    ///
    /// # Panics
    ///
    /// * If the `sender` `RwLock` is poisoned
    async fn ping(&self) -> Result<(), moosicbox_ws::WebsocketSendError> {
        if let Some(sender) = self.sender.read().unwrap().as_ref() {
            sender
                .send(TunnelResponseMessage::Ping)
                .map_err(|e| WebsocketSendError::Unknown(e.to_string()))?;
        }
        Ok(())
    }
}

/// Message types that can be sent through the tunnel.
pub enum TunnelResponseMessage {
    /// A packet response for a specific tunnel request.
    Packet(TunnelResponsePacket),
    /// A WebSocket message with connection filtering.
    Ws(TunnelResponseWs),
    /// A ping control message.
    Ping,
}

impl TunnelResponseMessage {
    /// What kind of message this is, which decides how soon it's sent.
    #[must_use]
    pub const fn class(&self) -> TrafficClass {
        match self {
            Self::Packet(packet) => packet.class,
            Self::Ws(_) => TrafficClass::Ws,
            Self::Ping => TrafficClass::Control,
        }
    }

    /// How many bytes this message is.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Packet(packet) => packet.message.len(),
            Self::Ws(ws) => ws.message.len(),
            Self::Ping => 0,
        }
    }

    /// Whether this message has no bytes, such as a ping.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Wraps `sender` so the waiting messages go out in the order `policy` says.
fn prioritized(
    sender: PrioritizedSender<TunnelResponseMessage>,
    policy: PriorityPolicy,
) -> PrioritizedSender<TunnelResponseMessage> {
    sender.with_priority(move |message: &TunnelResponseMessage| {
        let class = message.class();
        let len = message.len();
        log::trace!("determining priority for {class} message: len={len}");
        policy.priority(class, len)
    })
}

/// A packet response for a specific tunnel request.
pub struct TunnelResponsePacket {
    /// The unique identifier for the tunnel request.
    pub request_id: u64,
    /// The sequence number of this packet in the response stream.
    pub packet_id: u32,
    /// The WebSocket message to send.
    pub message: Message,
    /// Whether to broadcast this packet to all connections.
    pub broadcast: bool,
    /// Optional connection ID to exclude from broadcast.
    pub except_id: Option<u64>,
    /// Optional connection ID to send exclusively to.
    pub only_id: Option<u64>,
    /// What kind of response this packet is part of.
    pub class: TrafficClass,
}

/// A websocket response with connection filtering options.
pub struct TunnelResponseWs {
    /// The WebSocket message to send.
    pub message: Message,
    /// Connection IDs to exclude from receiving this message.
    pub exclude_connection_ids: Option<Vec<u64>>,
    /// Connection IDs that should exclusively receive this message.
    pub to_connection_ids: Option<Vec<u64>>,
}

/// Main tunnel sender that manages websocket connections and request forwarding.
///
/// Handles communication between local services and remote tunnel servers,
/// processing HTTP requests and websocket messages.
#[derive(Clone)]
pub struct TunnelSender {
    id: u64,
    sender: Arc<RwLock<Option<PrioritizedSender<TunnelResponseMessage>>>>,
    cancellation_token: CancellationToken,
    abort_request_tokens: Arc<RwLock<BTreeMap<u64, CancellationToken>>>,
    player_actions: Arc<RwLock<Vec<(u64, PlayerAction)>>>,
    config_db: ConfigDatabase,
    state: Arc<TunnelState>,
    priority_policy: PriorityPolicy,
    /// The [`TrafficClass`] of each HTTP request being answered.
    request_classes: Arc<RwLock<BTreeMap<u64, TrafficClass>>>,
}

/// Turns a WebSocket message for the remote clients into the frame the tunnel
/// server expects: text messages are wrapped in a [`TunnelWsResponse`], and
/// binary messages in a [`TunnelWsBinaryMessage`] frame so the tunnel server
/// can tell them apart from HTTP response packets.
fn encode_ws_message(ws: TunnelResponseWs) -> Result<Message, serde_json::Error> {
    match ws.message {
        Message::Binary(bytes) => {
            log::debug!(
                "Sending binary ws message to={:?} exclude={:?} size={}",
                ws.to_connection_ids,
                ws.exclude_connection_ids,
                bytes.len(),
            );
            TunnelWsBinaryMessage {
                exclude_connection_ids: ws.exclude_connection_ids,
                to_connection_ids: ws.to_connection_ids,
                bytes,
            }
            .to_frame()
            .map(Message::Binary)
        }
        Message::Text(text) => {
            if log::log_enabled!(log::Level::Trace) {
                log::trace!(
                    "Sending ws message to={:?} exclude={:?} size={} message={text}",
                    ws.to_connection_ids,
                    ws.exclude_connection_ids,
                    text.len(),
                );
            } else {
                log::debug!(
                    "Sending ws message to={:?} exclude={:?} size={}",
                    ws.to_connection_ids,
                    ws.exclude_connection_ids,
                    text.len(),
                );
            }
            let body: Value = serde_json::from_str(text.as_str())?;
            let text = serde_json::to_string(&TunnelWsResponse {
                request_id: moosicbox_tunnel::WS_MESSAGE_REQUEST_ID,
                body,
                exclude_connection_ids: ws.exclude_connection_ids,
                to_connection_ids: ws.to_connection_ids,
            })?;
            Ok(Message::Text(Utf8Bytes::from(text)))
        }
        message => Ok(message),
    }
}

/// Resolves once the tunnel is turned off or pointed at another tunnel
/// server, so a connection, or an attempt at one, should stop.
async fn interrupted(
    enabled: &mut watch::Receiver<bool>,
    target: &mut watch::Receiver<Option<TunnelTarget>>,
) {
    select!(
        _ = enabled.wait_for(|enabled| !*enabled) => {}
        _ = target.changed() => {}
    );
}

static BINARY_REQUEST_BUFFER_OFFSET: LazyLock<usize> = LazyLock::new(|| {
    std::mem::size_of::<usize>() + // request_id
    std::mem::size_of::<u32>() + // packet_id
    std::mem::size_of::<u8>() // last
});

static DEFAULT_WS_MAX_PACKET_SIZE: usize = 1024 * 64;
static WS_MAX_PACKET_SIZE: usize =
    default_env_usize!("WS_MAX_PACKET_SIZE", DEFAULT_WS_MAX_PACKET_SIZE);

impl TunnelSender {
    /// Creates a new tunnel sender with the specified connection parameters.
    ///
    /// Returns both the sender and a handle for controlling it.
    #[must_use]
    pub fn new(
        host: String,
        url: String,
        client_id: String,
        access_token: String,
        config_db: ConfigDatabase,
    ) -> (Self, TunnelSenderHandle) {
        Self::with_target(
            Some(TunnelTarget {
                host,
                url,
                client_id,
                access_token,
            }),
            config_db,
        )
    }

    /// Creates a new tunnel sender that connects to `target`, or that waits
    /// for one to be set with [`TunnelSenderHandle::set_target`].
    ///
    /// Returns both the sender and a handle for controlling it.
    #[must_use]
    pub fn with_target(
        target: Option<TunnelTarget>,
        config_db: ConfigDatabase,
    ) -> (Self, TunnelSenderHandle) {
        let sender = Arc::new(RwLock::new(None));
        let cancellation_token = CancellationToken::new();
        let id = switchy_random::rng().next_u64();
        let player_actions = Arc::new(RwLock::new(vec![]));
        let state = Arc::new(TunnelState::new(true, target));
        let handle = TunnelSenderHandle {
            sender: sender.clone(),
            cancellation_token: cancellation_token.clone(),
            player_actions: player_actions.clone(),
            state: state.clone(),
        };

        (
            Self {
                id,
                sender,
                cancellation_token,
                abort_request_tokens: Arc::new(RwLock::new(BTreeMap::new())),
                player_actions,
                config_db,
                state,
                priority_policy: PriorityPolicy::default(),
                request_classes: Arc::new(RwLock::new(BTreeMap::new())),
            },
            handle,
        )
    }

    /// Sets which waiting messages are sent first. See [`PriorityPolicy`].
    #[must_use]
    pub const fn with_priority_policy(mut self, policy: PriorityPolicy) -> Self {
        self.priority_policy = policy;
        self
    }

    /// Sets a custom cancellation token for the tunnel sender.
    ///
    /// Replaces the default cancellation token with the provided one, allowing
    /// external control over the tunnel lifecycle.
    #[must_use]
    pub fn with_cancellation_token(mut self, token: CancellationToken) -> Self {
        self.cancellation_token = token;
        self
    }

    /// Sets whether the tunnel starts turned on. It is on by default.
    ///
    /// A tunnel that starts off waits for [`TunnelSenderHandle::enable`]
    /// before it connects.
    #[must_use]
    pub fn with_enabled(self, enabled: bool) -> Self {
        self.state.enabled.send_replace(enabled);
        self
    }

    /// Adds a player action to be tracked by the tunnel sender.
    ///
    /// # Panics
    ///
    /// * If the `player_actions` `RwLock` is poisoned
    #[must_use]
    pub fn add_player_action(self, id: u64, action: PlayerAction) -> Self {
        self.player_actions.write().unwrap().push((id, action));
        self
    }

    async fn message_handler(
        tx: Sender<TunnelMessage>,
        m: Message,
    ) -> Result<(), SendError<TunnelMessage>> {
        log::trace!("Message from tunnel ws server: {m:?}");
        tx.send(match m {
            Message::Text(m) => TunnelMessage::Text(m.to_string()),
            Message::Binary(m) => TunnelMessage::Binary(m),
            Message::Ping(m) => TunnelMessage::Ping(m.to_vec()),
            Message::Pong(m) => TunnelMessage::Pong(m.to_vec()),
            Message::Close(_m) => TunnelMessage::Close,
            Message::Frame(m) => TunnelMessage::Frame(m),
        })
        .await
    }

    /// Starts the tunnel connection and returns a receiver for incoming messages.
    ///
    /// Initiates the WebSocket connection to the tunnel server and returns a channel
    /// receiver for processing incoming tunnel messages.
    #[must_use]
    pub fn start(&self) -> Receiver<TunnelMessage> {
        self.start_tunnel(Self::message_handler)
    }

    fn is_request_aborted(
        request_id: u64,
        tokens: &Arc<RwLock<BTreeMap<u64, CancellationToken>>>,
    ) -> bool {
        if let Some(token) = tokens.read().unwrap().get(&request_id) {
            return token.is_cancelled();
        }
        false
    }

    #[allow(clippy::too_many_lines)]
    fn start_tunnel<T, O>(&self, handler: fn(sender: Sender<T>, m: Message) -> O) -> Receiver<T>
    where
        T: Send + 'static,
        O: Future<Output = Result<(), SendError<T>>> + Send + 'static,
    {
        let (tx, rx) = channel(1024);

        let sender_arc = self.sender.clone();
        let abort_request_tokens = self.abort_request_tokens.clone();
        let cancellation_token = self.cancellation_token.clone();
        let state = self.state.clone();
        let priority_policy = self.priority_policy.clone();

        switchy_async::runtime::Handle::current().spawn_with_name("tunnel_sender", async move {
            let mut enabled_rx = state.enabled.subscribe();
            let mut target_rx = state.target.subscribe();
            // The signature token, and the tunnel server it's for
            let mut token: Option<(TunnelTarget, String)> = None;
            let mut just_retried = false;

            loop {
                let enabled = *enabled_rx.borrow_and_update();
                let target = target_rx.borrow_and_update().clone();
                let Some(target) = target.filter(|_| enabled) else {
                    sender_arc.write().unwrap().take();
                    if enabled {
                        log::info!("No tunnel server is set; waiting for one");
                    } else {
                        log::info!("Tunnel is turned off; waiting for it to be turned on");
                    }
                    select!(
                        _ = enabled_rx.changed() => {}
                        _ = target_rx.changed() => {}
                        () = cancellation_token.cancelled() => break,
                    );
                    just_retried = false;
                    continue;
                };
                let TunnelTarget { host, client_id, access_token, .. } = &target;

                let token = if let Some((_, token)) = token.as_ref().filter(|(for_target, _)| *for_target == target) {
                    token.clone()
                } else {
                    log::debug!("Fetching signature token from {host}...");
                    match select!(
                        resp = moosicbox_auth::fetch_signature_token(host, client_id, access_token) => resp,
                        () = cancellation_token.cancelled() => {
                            log::debug!("Cancelling fetch");
                            break;
                        }
                    ) {
                        Ok(Some(fetched)) => token.insert((target.clone(), fetched)).1.clone(),
                        result => {
                            match result {
                                Ok(_) => log::error!("Failed to fetch token, no response"),
                                Err(AuthError::Unauthorized) => {
                                    log::error!("Unauthorized response from fetch_signature_token");
                                }
                                Err(err) => log::error!("Failed to fetch signature token: {err:?}"),
                            }
                            select!(
                                () = sleep(Duration::from_secs(5)) => {}
                                () = cancellation_token.cancelled() => {
                                    log::debug!("Cancelling retry");
                                    break;
                                }
                                () = interrupted(&mut enabled_rx, &mut target_rx) => {
                                    log::info!("Tunnel turned off or changed while fetching its token");
                                }
                            );
                            continue;
                        }
                    }
                };

                let close_token = CancellationToken::new();

                let (txf, rxf) = moosicbox_channel_utils::futures_channel::unbounded();
                let txf = prioritized(txf, priority_policy.clone());

                sender_arc.write().unwrap().replace(txf.clone());
                // A new connection hears its client count from the tunnel
                // server; until then, assume someone may be listening.
                state
                    .remote_client_count
                    .store(UNKNOWN_CLIENT_COUNT, Ordering::SeqCst);

                log::debug!("Connecting to websocket...");

                match select!(
                    resp = async { connect_async(connect_request(&target, &token)?).await } => resp,
                    () = cancellation_token.cancelled() => {
                        log::debug!("Cancelling connect");
                        break;
                    }
                    () = interrupted(&mut enabled_rx, &mut target_rx) => {
                        log::info!("Tunnel turned off or changed while connecting");
                        sender_arc.write().unwrap().take();
                        continue;
                    }
                ) {
                    Ok((ws_stream, _)) => {
                        log::debug!("WebSocket handshake has been successfully completed");
                        state.connected.store(true, Ordering::SeqCst);

                        if just_retried {
                            log::info!("WebSocket successfully reconnected");
                            just_retried = false;
                        }

                        let (write, read) = ws_stream.split();

                        let ws_writer = rxf
                                .filter(|message| {
                                    match message {
                                        TunnelResponseMessage::Packet(packet) => {
                                            if Self::is_request_aborted(packet.request_id, &abort_request_tokens) {
                                                log::debug!(
                                                    "Not sending packet from aborted request request_id={} packet_id={} size={}",
                                                    packet.request_id,
                                                    packet.packet_id,
                                                    packet.message.len()
                                                );
                                                return ready(false);
                                            }
                                        },
                                        TunnelResponseMessage::Ws(_ws) => {}
                                        TunnelResponseMessage::Ping => {}
                                    }

                                    ready(true)
                                })
                                .map(|message| {
                                    match message {
                                        TunnelResponseMessage::Packet(packet) => {
                                            log::debug!(
                                                "Sending packet from request request_id={} packet_id={} size={}",
                                                packet.request_id,
                                                packet.packet_id,
                                                packet.message.len()
                                            );
                                            Ok(packet.message)
                                        },
                                        TunnelResponseMessage::Ws(ws) => {
                                            encode_ws_message(ws).map_err(|e| {
                                                log::error!("Serde error occurred: {e:?}");
                                                tokio_tungstenite::tungstenite::Error::AlreadyClosed
                                            })
                                        },
                                        TunnelResponseMessage::Ping => {
                                            log::trace!("Sending ping");
                                            Ok(Message::Ping(Bytes::new()))
                                        }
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

                            // Handled here, in order, rather than in a spawned
                            // task so an older count can't overwrite a newer one.
                            if let Message::Text(text) = &m
                                && let Some(TunnelClientCount { count }) =
                                    TunnelClientCount::from_message(text)
                            {
                                log::debug!("Tunnel server has {count} remote client(s)");
                                state.remote_client_count.store(count, Ordering::SeqCst);
                                return;
                            }

                            switchy_async::runtime::Handle::current().spawn_with_name("tunnel_sender: Process WS message", {
                                let tx = tx.clone();
                                let close_token = close_token.clone();

                                async move {
                                    if let Err(e) = handler(tx.clone(), m).await {
                                        log::error!("Handler Send Loop error: {e:?}");
                                        close_token.cancel();
                                    }
                                }
                            });
                        });

                        let pinger = switchy_async::runtime::Handle::current().spawn_with_name("tunnel_sender: pinger", {
                            let txf = txf.clone();
                            let close_token = close_token.clone();
                            let cancellation_token = cancellation_token.clone();

                            async move {
                                loop {
                                    select!(
                                        () = close_token.cancelled() => { break; }
                                        () = cancellation_token.cancelled() => { break; }
                                        () = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
                                            log::trace!("Sending ping to tunnel");
                                            if let Err(e) = txf.send(TunnelResponseMessage::Ping) {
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
                        // Turned off or pointed elsewhere, so reconnect (or
                        // wait) right away rather than after a retry delay
                        let switched = select!(
                            () = close_token.cancelled() => false,
                            () = cancellation_token.cancelled() => false,
                            () = interrupted(&mut enabled_rx, &mut target_rx) => {
                                log::info!("Tunnel turned off or changed; closing connection");
                                true
                            }
                            _ = future::select(ws_writer, ws_reader) => false,
                        );
                        if !close_token.is_cancelled() {
                            close_token.cancel();
                        }
                        log::debug!("start_tunnel: Waiting for pinger to finish...");
                        if let Err(e) = pinger.await {
                            log::warn!("start_tunnel: Pinger failed to finish: {e:?}");
                        }
                        state.connected.store(false, Ordering::SeqCst);
                        // The count belonged to the closed connection.
                        state
                            .remote_client_count
                            .store(UNKNOWN_CLIENT_COUNT, Ordering::SeqCst);
                        log::info!("WebSocket connection closed");

                        if switched {
                            sender_arc.write().unwrap().take();
                            just_retried = false;
                            continue;
                        }
                    }
                    Err(err) => {
                        if let Error::Http(response) = err {
                            if let Ok(body) =
                                std::str::from_utf8(response.body().as_ref().unwrap_or(&vec![]))
                            {
                                log::error!("error ({}): {body}", response.status());
                            } else {
                                log::error!("body: (unable to get body)");
                            }
                        } else {
                            log::error!("Failed to connect to websocket server: {err:?}");
                        }
                    }
                }

                if just_retried {
                    select!(
                        () = sleep(Duration::from_secs(5)) => {}
                        () = cancellation_token.cancelled() => {
                            log::debug!("Cancelling retry");
                            break;
                        }
                        () = interrupted(&mut enabled_rx, &mut target_rx) => {
                            log::info!("Tunnel turned off or changed while waiting to reconnect");
                            sender_arc.write().unwrap().take();
                        }
                    );
                } else {
                    just_retried = true;
                }
            }

            state.connected.store(false, Ordering::SeqCst);
            log::debug!("Tunnel closed");
        });

        rx
    }

    /// The [`TrafficClass`] of the response to `request_id`: what its path
    /// says, or [`TrafficClass::Api`] for a request that isn't being
    /// answered by [`Self::tunnel_request`].
    fn request_class(&self, request_id: u64) -> TrafficClass {
        self.request_classes
            .read()
            .unwrap()
            .get(&request_id)
            .copied()
            .unwrap_or(TrafficClass::Api)
    }

    /// Sends raw bytes through the tunnel for a specific request.
    ///
    /// # Panics
    ///
    /// * If the `Sender` `RwLock` is poisoned
    ///
    /// # Errors
    ///
    /// * If no active tunnel sender is available.
    /// * If the tunnel response channel rejects the packet.
    pub fn send_bytes(
        &self,
        request_id: u64,
        packet_id: u32,
        bytes: impl Into<Vec<u8>>,
    ) -> Result<(), SendBytesError> {
        if let Some(sender) = self.sender.read().unwrap().as_ref() {
            sender
                .send(TunnelResponseMessage::Packet(TunnelResponsePacket {
                    request_id,
                    packet_id,
                    broadcast: true,
                    except_id: None,
                    only_id: None,
                    message: Message::Binary(Bytes::from(bytes.into())),
                    class: self.request_class(request_id),
                }))
                .map_err(|err| SendBytesError::Unknown(format!("Failed to send_bytes: {err:?}")))?;
        } else {
            return Err(SendBytesError::Unknown(
                "Failed to get sender for send_bytes".into(),
            ));
        }

        Ok(())
    }

    /// Sends a text message through the tunnel for a specific request.
    ///
    /// # Panics
    ///
    /// * If the `Sender` `RwLock` is poisoned
    ///
    /// # Errors
    ///
    /// * If no active tunnel sender is available.
    /// * If the tunnel response channel rejects the packet.
    pub fn send_message(
        &self,
        request_id: u64,
        packet_id: u32,
        message: impl Into<String>,
    ) -> Result<(), SendMessageError> {
        if let Some(sender) = self.sender.read().unwrap().as_ref() {
            sender
                .send(TunnelResponseMessage::Packet(TunnelResponsePacket {
                    request_id,
                    packet_id,
                    broadcast: true,
                    except_id: None,
                    only_id: None,
                    message: Message::Text(Utf8Bytes::from(message.into())),
                    class: self.request_class(request_id),
                }))
                .map_err(|err| {
                    SendMessageError::Unknown(format!("Failed to send_message: {err:?}"))
                })?;
        } else {
            return Err(SendMessageError::Unknown(
                "Failed to get sender for send_message".into(),
            ));
        }

        Ok(())
    }

    #[allow(clippy::unnecessary_wraps)]
    fn send(
        &self,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
        reader: impl std::io::Read,
        encoding: TunnelEncoding,
    ) -> Result<(), TunnelRequestError> {
        match encoding {
            TunnelEncoding::Binary => {
                self.send_binary(request_id, status, headers, reader);
                Ok(())
            }
            #[cfg(feature = "base64")]
            TunnelEncoding::Base64 => self.send_base64(request_id, status, headers, reader),
        }
    }

    async fn send_stream<E: std::error::Error + Sized>(
        &self,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
        stream: impl Stream<Item = Result<Bytes, E>> + std::marker::Unpin + Send,
        encoding: TunnelEncoding,
    ) -> Result<(), TunnelRequestError> {
        match encoding {
            TunnelEncoding::Binary => {
                self.send_binary_stream(request_id, status, headers, stream)
                    .await
            }
            #[cfg(feature = "base64")]
            TunnelEncoding::Base64 => {
                self.send_base64_stream(request_id, status, headers, stream)
                    .await
            }
        }
    }

    fn init_binary_request_buffer(
        request_id: u64,
        packet_id: u32,
        last: bool,
        status: u16,
        headers: &BTreeMap<String, String>,
        buf: &mut [u8],
    ) -> usize {
        let mut offset = 0_usize;

        let id_bytes = request_id.to_be_bytes();
        let len = id_bytes.len();
        buf[..len].copy_from_slice(&id_bytes);
        offset += len;

        let packet_id_bytes = packet_id.to_be_bytes();
        let len = packet_id_bytes.len();
        buf[offset..(offset + len)].copy_from_slice(&packet_id_bytes);
        offset += len;

        let last_bytes = u8::from(last).to_be_bytes();
        let len = last_bytes.len();
        buf[offset..(offset + len)].copy_from_slice(&last_bytes);
        offset += len;

        moosicbox_assert::assert!(
            offset == *BINARY_REQUEST_BUFFER_OFFSET,
            "Invalid binary request buffer offset {offset} != {}",
            *BINARY_REQUEST_BUFFER_OFFSET
        );

        if packet_id == 1 {
            let status_bytes = status.to_be_bytes();
            let len = status_bytes.len();
            buf[offset..(offset + len)].copy_from_slice(&status_bytes);
            offset += len;
            let headers = serde_json::to_string(&headers).unwrap();
            let headers_bytes = headers.as_bytes();
            let headers_len = u32::try_from(headers_bytes.len()).unwrap();
            let headers_len_bytes = headers_len.to_be_bytes();
            let len = headers_len_bytes.len();
            buf[offset..(offset + len)].copy_from_slice(&headers_len_bytes);
            offset += len;
            let len = headers_len as usize;
            buf[offset..(offset + len)].copy_from_slice(headers_bytes);
            offset += len;
        }

        offset
    }

    #[allow(clippy::too_many_lines)]
    async fn send_binary_stream<E: std::error::Error + Sized>(
        &self,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
        mut stream: impl Stream<Item = Result<Bytes, E>> + std::marker::Unpin + Send,
    ) -> Result<(), TunnelRequestError> {
        let mut bytes_read = 0_usize;
        let mut packet_id = 1_u32;
        let mut left_over: Option<Vec<u8>> = None;
        let mut last = false;

        while !last {
            if Self::is_request_aborted(request_id, &self.abort_request_tokens) {
                log::debug!("Aborting send_binary_stream");
                break;
            }
            let mut buf = vec![0_u8; WS_MAX_PACKET_SIZE];
            let header_offset = Self::init_binary_request_buffer(
                request_id, packet_id, false, status, headers, &mut buf,
            );
            let mut offset = header_offset;

            if let Some(mut left_over_str) = left_over.take() {
                if left_over_str.len() + offset > buf.len() {
                    left_over.replace(left_over_str.split_off(buf.len() - offset));
                }
                let len = left_over_str.len();
                buf[offset..offset + len].copy_from_slice(&left_over_str);
                offset += len;
            }

            let mut packet_bytes_read = 0;

            if left_over.is_none() {
                loop {
                    match stream.next().await {
                        Some(Ok(data)) => {
                            let size = data.len();
                            bytes_read += size;
                            packet_bytes_read += size;
                            if offset + size <= WS_MAX_PACKET_SIZE {
                                buf[offset..offset + size].copy_from_slice(&data);
                                offset += size;
                            } else {
                                let size_left_to_add = WS_MAX_PACKET_SIZE - offset;
                                buf[offset..WS_MAX_PACKET_SIZE]
                                    .copy_from_slice(&data[..size_left_to_add]);
                                left_over = Some(data[size_left_to_add..].to_vec());
                                offset = WS_MAX_PACKET_SIZE;
                                break;
                            }
                        }
                        Some(Err(err)) => {
                            log::error!("Failed to read bytes: {err:?}");
                            return Ok(());
                        }
                        None => {
                            log::debug!("Received None");
                            buf[*BINARY_REQUEST_BUFFER_OFFSET - 1] = 1;
                            last = true;
                            break;
                        }
                    }
                }
            }

            log::debug!(
                "[{request_id}]: Read {packet_bytes_read} bytes ({bytes_read} total) last={last}"
            );

            let bytes = &buf[..offset];
            if let Err(err) = self.send_bytes(request_id, packet_id, bytes) {
                log::error!("Failed to send bytes: {err:?}");
                break;
            }
            packet_id += 1;
        }

        Ok(())
    }

    fn send_binary(
        &self,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
        mut reader: impl std::io::Read,
    ) {
        let mut bytes_read = 0_usize;
        let mut packet_id = 0_u32;
        let mut last = false;

        while !last {
            if Self::is_request_aborted(request_id, &self.abort_request_tokens) {
                log::debug!("Aborting send_binary");
                break;
            }
            packet_id += 1;
            let mut buf = vec![0_u8; WS_MAX_PACKET_SIZE];
            let offset = Self::init_binary_request_buffer(
                request_id, packet_id, false, status, headers, &mut buf,
            );

            let mut read = 0;

            while offset + read < WS_MAX_PACKET_SIZE {
                match reader.read(&mut buf[offset + read..]) {
                    Ok(size) => {
                        if size == 0 {
                            buf[*BINARY_REQUEST_BUFFER_OFFSET - 1] = 1;
                            last = true;
                            break;
                        }

                        bytes_read += size;
                        read += size;
                        log::debug!("Read {size} bytes ({bytes_read} total)");
                    }
                    Err(_err) => break,
                }
            }

            let bytes = &buf[..(read + offset)];
            if let Err(err) = self.send_bytes(request_id, packet_id, bytes) {
                log::error!("Failed to send bytes: {err:?}");
                break;
            }
        }
    }

    #[cfg(feature = "base64")]
    fn init_base64_request_buffer(
        request_id: u64,
        packet_id: u32,
        status: u16,
        headers: &BTreeMap<String, String>,
        buf: &mut String,
        overflow_buf: &mut String,
    ) -> String {
        if !overflow_buf.is_empty() {
            overflow_buf.push_str(buf);
            *buf = (*overflow_buf).clone();
            "".clone_into(overflow_buf);
        }

        let mut prefix = format!("{request_id}|{packet_id}|");
        if packet_id == 1 {
            prefix.push_str(&status.to_string());
            let mut headers_base64 =
                general_purpose::STANDARD.encode(serde_json::to_string(&headers).unwrap());
            headers_base64.insert(0, '{');
            headers_base64.push('}');
            prefix.push_str(&headers_base64);
        }

        prefix
    }

    #[cfg(feature = "base64")]
    fn send_base64(
        &self,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
        mut reader: impl std::io::Read,
    ) -> Result<(), TunnelRequestError> {
        use std::cmp::min;

        let buf_size = 1024 * 32;
        let mut overflow_buf = String::new();

        let mut bytes_read = 0_usize;
        let mut packet_id = 0_u32;

        loop {
            if Self::is_request_aborted(request_id, &self.abort_request_tokens) {
                log::debug!("Aborting send_base64");
                break Ok(());
            }
            let mut buf = vec![0_u8; buf_size];
            match reader.read(&mut buf) {
                Ok(size) => {
                    packet_id += 1;
                    bytes_read += size;
                    log::debug!("Read {bytes_read} bytes");
                    let bytes = &buf[..size];
                    let mut prefix = format!("{request_id}|{packet_id}|");
                    let mut base64 = general_purpose::STANDARD.encode(bytes);

                    if packet_id == 1 {
                        prefix.push_str(&status.to_string());
                        let mut headers_base64 = general_purpose::STANDARD
                            .encode(serde_json::to_string(&headers).map_err(wrap_to_500)?);
                        headers_base64.insert(0, '{');
                        headers_base64.push('}');
                        headers_base64.push_str(&base64);
                        base64 = headers_base64;
                    }

                    if !overflow_buf.is_empty() {
                        overflow_buf.push_str(&base64);
                        base64 = std::mem::take(&mut overflow_buf);
                    }
                    let end = min(base64.len(), buf_size - prefix.len());
                    let data = &base64[..end];
                    overflow_buf.push_str(&base64[end..]);
                    self.send_message(request_id, packet_id, format!("{prefix}{data}"))
                        .map_err(wrap_to_500)?;

                    if size == 0 {
                        while !overflow_buf.is_empty() {
                            let base64 = std::mem::take(&mut overflow_buf);
                            let end = min(base64.len(), buf_size - prefix.len());
                            let data = &base64[..end];
                            overflow_buf.push_str(&base64[end..]);
                            packet_id += 1;
                            let prefix = format!("{request_id}|{packet_id}|");
                            self.send_message(request_id, packet_id, format!("{prefix}{data}"))
                                .map_err(wrap_to_500)?;
                        }

                        packet_id += 1;
                        let prefix = format!("{request_id}|{packet_id}|");
                        self.send_message(request_id, packet_id, prefix)
                            .map_err(wrap_to_500)?;
                        break Ok(());
                    }
                }
                Err(err) => break Err(err.into()),
            }
        }
    }

    #[cfg(feature = "base64")]
    async fn send_base64_stream<E: std::error::Error + Sized>(
        &self,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
        mut stream: impl Stream<Item = Result<Bytes, E>> + std::marker::Unpin + Send,
    ) -> Result<(), TunnelRequestError> {
        use std::cmp::min;

        let buf_size = 1024 * 32;
        let mut overflow_buf = String::new();

        let mut bytes_read = 0_usize;
        let mut packet_id = 0_u32;

        loop {
            if Self::is_request_aborted(request_id, &self.abort_request_tokens) {
                log::debug!("Aborting send_base64_stream");
                break Ok(());
            }
            packet_id += 1;

            let mut buf = String::new();

            let prefix = Self::init_base64_request_buffer(
                request_id,
                packet_id,
                status,
                headers,
                &mut buf,
                &mut overflow_buf,
            );
            let size_offset = prefix.len();

            loop {
                match stream.next().await {
                    Some(Ok(data)) => {
                        let size = data.len();
                        bytes_read += size;
                        log::debug!("Read {bytes_read} bytes");
                        let encoded = general_purpose::STANDARD.encode(data);
                        if encoded.len() + buf.len() <= buf_size - size_offset {
                            buf.push_str(&encoded);
                            if buf.len() == buf_size - size_offset {
                                break;
                            }
                        } else {
                            overflow_buf.push_str(&encoded[buf_size - size_offset - buf.len()..]);
                            buf.push_str(&encoded[..buf_size - size_offset - buf.len()]);
                            break;
                        }
                    }
                    Some(Err(err)) => {
                        log::error!("Failed to read bytes: {err:?}");
                        return Ok(());
                    }
                    None => {
                        log::debug!("Received None");
                        break;
                    }
                }
            }

            let end = min(buf.len(), buf_size - prefix.len());
            let data = &buf[..end];
            self.send_message(request_id, packet_id, format!("{prefix}{data}"))
                .map_err(wrap_to_500)?;

            if buf.is_empty() {
                let prefix = format!("{request_id}|{packet_id}|");
                self.send_message(request_id, packet_id, prefix)
                    .map_err(wrap_to_500)?;
                break Ok(());
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn proxy_localhost_request(
        &self,
        service_port: u16,
        request_id: u64,
        method: Method,
        path: String,
        query: Value,
        payload: Option<Value>,
        headers: Option<Value>,
        profile: Option<String>,
        encoding: TunnelEncoding,
    ) -> Result<(), TunnelRequestError> {
        let host = format!("http://127.0.0.1:{service_port}");
        let mut query_string = query
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| {
                format!(
                    "{key}={}",
                    if value.is_string() {
                        value.as_str().unwrap().to_string()
                    } else {
                        value.to_string()
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("&");

        if !query_string.is_empty() {
            query_string.insert(0, '?');
        }

        let url = format!("{host}/{path}{query_string}");

        self.proxy_request(
            &url, request_id, method, payload, headers, profile, encoding,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn proxy_request(
        &self,
        url: &str,
        request_id: u64,
        method: Method,
        payload: Option<Value>,
        headers: Option<Value>,
        profile: Option<String>,
        encoding: TunnelEncoding,
    ) -> Result<(), TunnelRequestError> {
        let mut response = self
            .http_request(url, method, payload, headers, profile, true)
            .await?;

        let headers = response
            .headers()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();

        self.send_stream(
            request_id,
            response.status().as_u16(),
            &headers,
            response.bytes_stream(),
            encoding,
        )
        .await
    }

    async fn http_request(
        &self,
        url: &str,
        method: Method,
        payload: Option<Value>,
        headers: Option<Value>,
        profile: Option<String>,
        user_agent_header: bool,
    ) -> Result<switchy_http::Response, switchy_http::Error> {
        let client = switchy_http::Client::new();

        let mut builder = client.request(method, url);

        if let Some(headers) = headers {
            for (key, value) in headers.as_object().unwrap() {
                builder = builder.header(key, value.as_str().unwrap());
            }
        }

        if let Some(profile) = profile {
            builder = builder.header("moosicbox-profile", &profile);
        }

        if user_agent_header {
            builder = builder.header("user-agent", "MOOSICBOX_TUNNEL");

            // The tunnel server already checked who the request is from, and
            // this only goes to this server's own address
            if let Some(secret) = moosicbox_auth::internal_auth_secret() {
                builder = builder.header(moosicbox_auth::INTERNAL_AUTH_HEADER, secret);
            }
        }

        if let Some(body) = payload {
            builder = builder.json(&body);
        }

        builder.send().await
    }

    /// Processes an HTTP tunnel request, forwarding it through the tunnel connection.
    ///
    /// Handles various routes including track streaming, album covers, and proxy requests.
    ///
    /// # Panics
    ///
    /// * If any of the relevant `RwLock`s are poisoned
    ///
    /// # Errors
    ///
    /// * If `path` expects query parameters and `query` cannot be deserialized for that route.
    /// * If request data is malformed (for example, invalid byte-range syntax).
    /// * If the route requires a `profile` and none is available.
    /// * If the route or method is unsupported by the tunnel sender.
    /// * If downstream APIs, HTTP forwarding, streaming, serialization, I/O, regex, or task joins fail.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use moosicbox_tunnel::TunnelEncoding;
    /// # use moosicbox_tunnel_sender::sender::TunnelSender;
    /// # use serde_json::json;
    /// # use switchy_database::config::ConfigDatabase;
    /// # use switchy_http::models::Method;
    /// # async fn example(config_db: ConfigDatabase) -> Result<(), Box<dyn std::error::Error>> {
    /// let (sender, _handle) = TunnelSender::new(
    ///     "https://example.com".to_string(),
    ///     "wss://example.com/tunnel".to_string(),
    ///     "client-id".to_string(),
    ///     "access-token".to_string(),
    ///     config_db,
    /// );
    ///
    /// sender
    ///     .tunnel_request(
    ///         8080,
    ///         42,
    ///         Method::Get,
    ///         "files/media/info".to_string(),
    ///         json!({"type": "TRACK", "id": "123"}),
    ///         None,
    ///         None,
    ///         Some("default".to_string()),
    ///         TunnelEncoding::Binary,
    ///     )
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    #[allow(clippy::too_many_arguments)]
    pub async fn tunnel_request(
        &self,
        service_port: u16,
        request_id: u64,
        method: Method,
        path: String,
        query: Value,
        payload: Option<Value>,
        headers: Option<Value>,
        profile: Option<String>,
        encoding: TunnelEncoding,
    ) -> Result<(), TunnelRequestError> {
        // Its packets are prioritized by what's asked for. Each is
        // prioritized as it's queued, so the class can go once all are.
        self.request_classes
            .write()
            .unwrap()
            .insert(request_id, TrafficClass::for_path(&path));

        let result = self
            .answer_tunnel_request(
                service_port,
                request_id,
                method,
                path,
                query,
                payload,
                headers,
                profile,
                encoding,
            )
            .await;

        self.request_classes.write().unwrap().remove(&request_id);

        result
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::cognitive_complexity
    )]
    async fn answer_tunnel_request(
        &self,
        service_port: u16,
        request_id: u64,
        method: Method,
        path: String,
        query: Value,
        payload: Option<Value>,
        headers: Option<Value>,
        profile: Option<String>,
        encoding: TunnelEncoding,
    ) -> Result<(), TunnelRequestError> {
        let abort_token = CancellationToken::new();

        {
            self.abort_request_tokens
                .write()
                .unwrap()
                .insert(request_id, abort_token.clone());
        }

        let db = profile.as_ref().and_then(|x| PROFILES.get(x));
        let media_apis = profile
            .as_ref()
            .and_then(|x| moosicbox_media_api::profiles::PROFILES.get(x));
        let music_apis = media_apis
            .as_ref()
            .map(moosicbox_media_api::MediaApis::music_apis);

        match path.to_lowercase().as_str() {
            "files/media" => match method {
                Method::Get => {
                    let query = serde_json::from_value::<GetMediaQuery>(query)
                        .map_err(|e| TunnelRequestError::InvalidQuery(e.to_string()))?;
                    // The same response the HTTP endpoint sends: tiers, exact ranges, time
                    // seeks, and errors that end the body (K21).
                    let request_headers: BTreeMap<String, String> = headers
                        .as_ref()
                        .and_then(Value::as_object)
                        .map_or_default(|headers| {
                            headers
                                .iter()
                                .filter_map(|(name, value)| {
                                    value
                                        .as_str()
                                        .map(|value| (name.to_ascii_lowercase(), value.to_string()))
                                })
                                .collect()
                        });
                    let header =
                        move |name: &str| request_headers.get(&name.to_ascii_lowercase()).cloned();
                    let quality = match (query.quality, query.video) {
                        (None, None) => None,
                        (quality, video) => Some(
                            moosicbox_music_api::models::MediaQualityRequest::audio_only(
                                quality.unwrap_or_default(),
                            )
                            .with_video(video.unwrap_or_default()),
                        ),
                    };
                    let request = MediaRequest {
                        media: parse_media_ref(query.kind, &query.id, query.source.as_deref())
                            .map_err(|error| TunnelRequestError::BadRequest(error.to_string()))?,
                        quality,
                        format: query.format,
                        bitrate: query.bitrate,
                        compression_level: query.compression_level,
                        seek: query.seek,
                        header: &header,
                    };
                    let media_apis = media_apis.ok_or(TunnelRequestError::MissingProfile)?;
                    match serve_media_request(&media_apis, request).await {
                        Ok(response) => {
                            let mut response_headers: BTreeMap<String, String> =
                                response.headers.into_iter().collect();
                            if let Some(length) = response.length {
                                response_headers
                                    .insert("content-length".to_string(), length.to_string());
                            }
                            self.send_stream(
                                request_id,
                                response.status,
                                &response_headers,
                                response.body,
                                encoding,
                            )
                            .await?;
                        }
                        Err(error) => {
                            log::error!("Failed to serve media: {error}");
                            self.send(
                                request_id,
                                error.status(),
                                &BTreeMap::new(),
                                Cursor::new(error.to_string().into_bytes()),
                                encoding,
                            )?;
                        }
                    }
                    Ok(())
                }
                Method::Head => {
                    self.proxy_localhost_request(
                        service_port,
                        request_id,
                        method,
                        path,
                        query,
                        payload,
                        headers,
                        profile,
                        encoding,
                    )
                    .await
                }
                _ => Err(TunnelRequestError::UnsupportedMethod),
            },
            "files/media/info" => match method {
                Method::Get => {
                    let query = serde_json::from_value::<GetMediaInfoQuery>(query)
                        .map_err(|e| TunnelRequestError::InvalidQuery(e.to_string()))?;

                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".to_string(), "application/json".to_string());

                    let media_apis = media_apis.ok_or(TunnelRequestError::MissingProfile)?;
                    let media = parse_media_ref(query.kind, &query.id, query.source.as_deref())
                        .map_err(|error| TunnelRequestError::BadRequest(error.to_string()))?;

                    if let Ok(info) = get_media_info(&media_apis, &media).await {
                        let mut bytes: Vec<u8> = Vec::new();
                        serde_json::to_writer(&mut bytes, &info)?;
                        self.send(request_id, 200, &headers, Cursor::new(bytes), encoding)?;
                    }

                    Ok(())
                }
                _ => Err(TunnelRequestError::UnsupportedMethod),
            },
            _ => {
                let re = Regex::new(r"^files/albums/(\d+)/(\d+)x(\d+)$")?;
                if let Some(caps) = re.captures(&path) {
                    match method {
                        Method::Get => {
                            let query = serde_json::from_value::<AlbumCoverQuery>(query)
                                .map_err(|e| TunnelRequestError::InvalidQuery(e.to_string()))?;

                            let album_id_string = caps
                                .get(1)
                                .ok_or(TunnelRequestError::BadRequest("Invalid album_id".into()))?
                                .as_str();

                            let source = query.source.clone().unwrap_or_else(ApiSource::library);
                            let album_id = if source.is_library() {
                                album_id_string.parse::<u64>().map(Id::Number)
                            } else {
                                Ok(Id::String(album_id_string.to_owned()))
                            }
                            .map_err(|_| {
                                TunnelRequestError::BadRequest("Invalid album_id".into())
                            })?;

                            let width = caps
                                .get(2)
                                .ok_or(TunnelRequestError::BadRequest("Missing width".into()))?
                                .as_str()
                                .parse::<u32>()
                                .map_err(|_| TunnelRequestError::BadRequest("Bad width".into()))?;
                            let height = caps
                                .get(3)
                                .ok_or(TunnelRequestError::BadRequest("Missing height".into()))?
                                .as_str()
                                .parse::<u32>()
                                .map_err(|_| TunnelRequestError::BadRequest("Bad height".into()))?;

                            let music_apis =
                                music_apis.ok_or(TunnelRequestError::MissingProfile)?;
                            let api = music_apis
                                .get(&query.source.clone().unwrap_or_else(ApiSource::library))
                                .ok_or_else(|| {
                                    TunnelRequestError::BadRequest("Invalid source".to_string())
                                })?;

                            let album = api
                                .album(&album_id)
                                .await
                                .map_err(|e| {
                                    TunnelRequestError::NotFound(format!(
                                        "Failed to get album: {e:?}"
                                    ))
                                })?
                                .ok_or_else(|| {
                                    TunnelRequestError::NotFound(format!(
                                        "Album not found: {}",
                                        album_id.clone()
                                    ))
                                })?;

                            let path = get_album_cover(
                                &**api,
                                &db.ok_or(TunnelRequestError::MissingProfile)?,
                                &album,
                                u16::try_from(std::cmp::max(width, height)).unwrap().into(),
                            )
                            .await
                            .map_err(|e| TunnelRequestError::Request(e.to_string()))?;

                            let mut headers = BTreeMap::new();
                            let resized = {
                                use moosicbox_image::{
                                    Encoding, image::try_resize_local_file_async,
                                };
                                if let Some(resized) = try_resize_local_file_async(
                                    width,
                                    height,
                                    &path,
                                    Encoding::Webp,
                                    80,
                                )
                                .await
                                .map_err(|e| {
                                    TunnelRequestError::InternalServerError(Box::new(
                                        AlbumCoverError::File(path.clone(), e.to_string()),
                                    ))
                                })? {
                                    headers.insert(
                                        "content-type".to_string(),
                                        "image/webp".to_string(),
                                    );
                                    resized
                                } else {
                                    headers.insert(
                                        "content-type".to_string(),
                                        "image/jpeg".to_string(),
                                    );
                                    try_resize_local_file_async(
                                        width,
                                        height,
                                        &path,
                                        Encoding::Jpeg,
                                        80,
                                    )
                                    .await
                                    .map_err(|e| {
                                        TunnelRequestError::InternalServerError(Box::new(
                                            AlbumCoverError::File(path.clone(), e.to_string()),
                                        ))
                                    })?
                                    .ok_or_else(|| {
                                        TunnelRequestError::InternalServerError(Box::new(
                                            AlbumCoverError::File(
                                                path,
                                                "No cover from Option".to_string(),
                                            ),
                                        ))
                                    })?
                                }
                            };

                            headers.insert(
                                "cache-control".to_string(),
                                format!("max-age={}", 86400u32 * 14),
                            );
                            self.send(request_id, 200, &headers, Cursor::new(resized), encoding)?;

                            Ok(())
                        }
                        _ => Err(TunnelRequestError::UnsupportedMethod),
                    }
                } else {
                    self.proxy_localhost_request(
                        service_port,
                        request_id,
                        method,
                        path,
                        query,
                        payload,
                        headers,
                        profile,
                        encoding,
                    )
                    .await?;

                    Ok(())
                }
            }
        }
    }

    /// Processes a websocket tunnel request, handling player actions and message forwarding.
    ///
    /// # Panics
    ///
    /// * If any of the relevant `RwLock`s are poisoned.
    ///
    /// # Errors
    ///
    /// * If the tunnel is not connected.
    /// * If websocket message processing fails.
    /// * If a tunnel response cannot be sent to the remote side.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use moosicbox_tunnel_sender::sender::TunnelSender;
    /// # use moosicbox_ws::WebsocketSender;
    /// # use serde_json::json;
    /// # use switchy_database::config::ConfigDatabase;
    /// # async fn example<S: WebsocketSender>(config_db: ConfigDatabase, root_sender: S) -> Result<(), Box<dyn std::error::Error>> {
    /// let (sender, _handle) = TunnelSender::new(
    ///     "https://example.com".to_string(),
    ///     "wss://example.com/tunnel".to_string(),
    ///     "client-id".to_string(),
    ///     "access-token".to_string(),
    ///     config_db,
    /// );
    ///
    /// sender
    ///     .ws_request(
    ///         100,
    ///         77,
    ///         json!({"action": "ping"}),
    ///         Some("default".to_string()),
    ///         root_sender,
    ///     )
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn ws_request(
        &self,
        conn_id: u64,
        request_id: u64,
        value: Value,
        profile: Option<String>,
        sender: impl WebsocketSender,
    ) -> Result<(), TunnelRequestError> {
        let context = WebsocketContext {
            connection_id: conn_id.to_string(),
            profile: profile.clone(),
            player_actions: self.player_actions.read().unwrap().clone(),
        };
        let packet_id = 1_u32;
        log::debug!(
            "Processing tunnel ws request request_id={request_id} packet_id={packet_id} conn_id={conn_id}"
        );
        let sender =
            TunnelWebsocketSender {
                id: self.id,
                propagate_id: conn_id,
                packet_id,
                request_id,
                root_sender: sender,
                tunnel_sender: self.sender.read().unwrap().clone().ok_or_else(|| {
                    TunnelRequestError::Other("Tunnel is not connected".to_string())
                })?,
                profile,
            };
        moosicbox_ws::process_message(&self.config_db, value, context, &sender).await?;
        log::debug!("Processed tunnel ws request {request_id} {packet_id}");
        Ok(())
    }

    /// Aborts an in-progress tunnel request by cancelling its token.
    ///
    /// # Panics
    ///
    /// * If the `abort_request_tokens` `RwLock` is poisoned
    pub fn abort_request(&self, request_id: u64) {
        if let Some(token) = self.abort_request_tokens.read().unwrap().get(&request_id) {
            token.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_media_api::{MediaApis, test_utils::FakeVideoApi};
    use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
    use moosicbox_video_models::{ChannelRef, Video, VideoSource};

    use super::*;
    use pretty_assertions::assert_eq;
    use std::collections::BTreeMap;

    #[test]
    fn connecting_shows_the_signature_and_the_access_token() {
        let request = connect_request(
            &TunnelTarget {
                host: "https://tunnel.example.com".to_string(),
                url: "wss://tunnel.example.com/ws".to_string(),
                client_id: "client".to_string(),
                access_token: "access".to_string(),
            },
            "signature",
        )
        .unwrap();

        assert_eq!(
            request.uri().to_string(),
            "wss://tunnel.example.com/ws?clientId=client&sender=true&clientCounts=true\
             &signature=signature"
        );
        assert_eq!(request.headers()[AUTHORIZATION], "Bearer access");
        assert_eq!(request.headers()["upgrade"], "websocket");
    }

    #[test_log::test]
    fn test_init_binary_request_buffer_first_packet() {
        let request_id = 12345_u64;
        let packet_id = 1_u32;
        let last = false;
        let status = 200_u16;
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());

        let mut buf = vec![0_u8; 1024];
        let offset = TunnelSender::init_binary_request_buffer(
            request_id, packet_id, last, status, &headers, &mut buf,
        );

        // Verify request_id is at the start
        let stored_request_id = u64::from_be_bytes(buf[0..8].try_into().unwrap());
        assert_eq!(stored_request_id, request_id);

        // Verify packet_id
        let stored_packet_id = u32::from_be_bytes(buf[8..12].try_into().unwrap());
        assert_eq!(stored_packet_id, packet_id);

        // Verify last flag
        assert_eq!(buf[12], 0); // last = false

        // Verify status is included for packet_id = 1
        let stored_status = u16::from_be_bytes(buf[13..15].try_into().unwrap());
        assert_eq!(stored_status, status);

        // Verify offset is beyond the base header
        assert!(offset > *BINARY_REQUEST_BUFFER_OFFSET);
    }

    #[test_log::test]
    fn test_init_binary_request_buffer_subsequent_packet() {
        let request_id = 67890_u64;
        let packet_id = 5_u32;
        let last = true;
        let status = 200_u16;
        let headers = BTreeMap::new();

        let mut buf = vec![0_u8; 256];
        let offset = TunnelSender::init_binary_request_buffer(
            request_id, packet_id, last, status, &headers, &mut buf,
        );

        // Verify request_id
        let stored_request_id = u64::from_be_bytes(buf[0..8].try_into().unwrap());
        assert_eq!(stored_request_id, request_id);

        // Verify packet_id
        let stored_packet_id = u32::from_be_bytes(buf[8..12].try_into().unwrap());
        assert_eq!(stored_packet_id, packet_id);

        // Verify last flag
        assert_eq!(buf[12], 1); // last = true

        // For packet_id != 1, offset should equal BINARY_REQUEST_BUFFER_OFFSET
        assert_eq!(offset, *BINARY_REQUEST_BUFFER_OFFSET);
    }

    #[test_log::test]
    fn test_init_binary_request_buffer_with_empty_headers() {
        let request_id = 1_u64;
        let packet_id = 1_u32;
        let last = false;
        let status = 404_u16;
        let headers = BTreeMap::new();

        let mut buf = vec![0_u8; 512];
        let offset = TunnelSender::init_binary_request_buffer(
            request_id, packet_id, last, status, &headers, &mut buf,
        );

        // Even with empty headers, JSON serialization produces "{}"
        // Verify the headers length is stored
        let headers_len = u32::from_be_bytes(buf[15..19].try_into().unwrap());
        assert_eq!(headers_len, 2); // "{}" = 2 bytes

        // Verify offset accounts for empty headers
        assert!(offset > 19);
    }

    #[test_log::test]
    fn test_init_binary_request_buffer_consistent_offset() {
        let mut headers = BTreeMap::new();
        headers.insert("key1".to_string(), "value1".to_string());
        headers.insert("key2".to_string(), "value2".to_string());

        let mut buf1 = vec![0_u8; 1024];
        let offset1 =
            TunnelSender::init_binary_request_buffer(1, 1, false, 200, &headers, &mut buf1);

        let mut buf2 = vec![0_u8; 1024];
        let offset2 =
            TunnelSender::init_binary_request_buffer(1, 1, false, 200, &headers, &mut buf2);

        // Same inputs should produce same offset
        assert_eq!(offset1, offset2);
        // Buffers should be identical up to the offset
        assert_eq!(&buf1[..offset1], &buf2[..offset2]);
    }

    #[test_log::test]
    fn test_binary_request_buffer_offset_constant() {
        // Verify the BINARY_REQUEST_BUFFER_OFFSET constant is calculated correctly
        let expected_offset = std::mem::size_of::<u64>() // request_id
            + std::mem::size_of::<u32>() // packet_id
            + std::mem::size_of::<u8>(); // last
        assert_eq!(*BINARY_REQUEST_BUFFER_OFFSET, expected_offset);
        assert_eq!(*BINARY_REQUEST_BUFFER_OFFSET, 13);
    }

    #[test_log::test]
    fn test_is_request_aborted_returns_false_for_unknown_request() {
        // When a request_id doesn't exist in the tokens map, should return false
        let tokens = Arc::new(RwLock::new(BTreeMap::new()));
        let unknown_request_id = 99999_u64;

        assert!(!TunnelSender::is_request_aborted(
            unknown_request_id,
            &tokens
        ));
    }

    #[test_log::test]
    fn test_is_request_aborted_returns_false_for_uncancelled_token() {
        let tokens = Arc::new(RwLock::new(BTreeMap::new()));
        let request_id = 12345_u64;
        let token = CancellationToken::new();

        tokens.write().unwrap().insert(request_id, token);

        // Token exists but is not cancelled
        assert!(!TunnelSender::is_request_aborted(request_id, &tokens));
    }

    #[test_log::test]
    fn test_is_request_aborted_returns_true_for_cancelled_token() {
        let tokens = Arc::new(RwLock::new(BTreeMap::new()));
        let request_id = 12345_u64;
        let token = CancellationToken::new();

        // Cancel the token before checking
        token.cancel();
        tokens.write().unwrap().insert(request_id, token);

        // Token exists and is cancelled
        assert!(TunnelSender::is_request_aborted(request_id, &tokens));
    }

    #[test_log::test]
    fn test_is_request_aborted_handles_multiple_requests() {
        let tokens = Arc::new(RwLock::new(BTreeMap::new()));

        let cancelled_id = 111_u64;
        let active_id = 222_u64;

        let cancelled_token = CancellationToken::new();
        cancelled_token.cancel();

        let active_token = CancellationToken::new();

        {
            let mut tokens_guard = tokens.write().unwrap();
            tokens_guard.insert(cancelled_id, cancelled_token);
            tokens_guard.insert(active_id, active_token);
        }

        // Verify each request is checked independently
        assert!(TunnelSender::is_request_aborted(cancelled_id, &tokens));
        assert!(!TunnelSender::is_request_aborted(active_id, &tokens));
    }

    type TestReceiver =
        moosicbox_channel_utils::futures_channel::PrioritizedReceiver<TunnelResponseMessage>;

    /// A handle whose outgoing tunnel messages land in the returned receiver.
    fn connected_handle() -> (TunnelSenderHandle, TestReceiver) {
        let (tx, rx) = moosicbox_channel_utils::futures_channel::unbounded();
        let handle = TunnelSenderHandle {
            sender: Arc::new(RwLock::new(Some(tx))),
            cancellation_token: CancellationToken::new(),
            player_actions: Arc::new(RwLock::new(vec![])),
            state: Arc::new(TunnelState::new(true, None)),
        };
        (handle, rx)
    }

    fn set_client_count(handle: &TunnelSenderHandle, count: u64) {
        handle
            .state
            .remote_client_count
            .store(count, Ordering::SeqCst);
    }

    fn queued(rx: &mut TestReceiver) -> Vec<TunnelResponseMessage> {
        let waker = futures_util::task::noop_waker();
        let mut context = std::task::Context::from_waker(&waker);
        let mut messages = vec![];
        while let std::task::Poll::Ready(Some(message)) =
            std::pin::Pin::new(&mut *rx).poll_next(&mut context)
        {
            messages.push(message);
        }
        messages
    }

    #[test_log::test]
    fn tunnel_can_be_turned_off_and_on() {
        let (handle, _rx) = connected_handle();
        assert!(handle.is_enabled());

        handle.disable();
        assert!(!handle.is_enabled());

        handle.enable();
        assert!(handle.is_enabled());
        assert!(!handle.is_connected());
    }

    fn target(url: &str) -> TunnelTarget {
        TunnelTarget {
            host: "https://tunnel.example.com".to_string(),
            url: url.to_string(),
            client_id: "client".to_string(),
            access_token: "token".to_string(),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn the_tunnel_server_can_be_changed() {
        let (_sender, handle) = TunnelSender::with_target(None, config_db().await);
        assert_eq!(handle.target(), None);

        let mut changes = handle.state.target.subscribe();
        let first = target("wss://tunnel.example.com/ws");
        handle.set_target(Some(first.clone()));
        assert_eq!(handle.target(), Some(first.clone()));
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();

        // Setting the same one again doesn't make the tunnel reconnect
        handle.set_target(Some(first));
        assert!(!changes.has_changed().unwrap());

        handle.set_target(None);
        assert_eq!(handle.target(), None);
        assert!(changes.has_changed().unwrap());
    }

    #[test_log::test(switchy_async::test)]
    async fn changing_the_tunnel_server_interrupts_the_connection() {
        let (_sender, handle) =
            TunnelSender::with_target(Some(target("wss://one.example.com/ws")), config_db().await);
        let mut enabled = handle.state.enabled.subscribe();
        let mut targets = handle.state.target.subscribe();
        enabled.mark_unchanged();
        targets.mark_unchanged();

        let waiting = switchy_async::runtime::Handle::current().spawn_with_name(
            "test: interrupted",
            async move {
                interrupted(&mut enabled, &mut targets).await;
            },
        );
        handle.set_target(Some(target("wss://two.example.com/ws")));
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap();
    }

    #[test_log::test]
    fn client_count_starts_unknown() {
        let (handle, _rx) = connected_handle();
        assert_eq!(handle.remote_client_count(), None);
        assert!(handle.has_remote_clients());

        set_client_count(&handle, 0);
        assert_eq!(handle.remote_client_count(), Some(0));
        assert!(!handle.has_remote_clients());

        set_client_count(&handle, 2);
        assert!(handle.has_remote_clients());
    }

    #[test_log::test(tokio::test)]
    async fn ws_events_are_sent_while_the_client_count_is_unknown() {
        let (handle, mut rx) = connected_handle();

        handle.send_all(r#"{"a":1}"#).await.unwrap();

        assert_eq!(queued(&mut rx).len(), 1);
    }

    #[test_log::test(tokio::test)]
    async fn ws_events_are_skipped_when_no_remote_clients_are_connected() {
        let (handle, mut rx) = connected_handle();
        set_client_count(&handle, 0);

        handle.send_all(r#"{"a":1}"#).await.unwrap();
        handle.send("5", r#"{"a":1}"#).await.unwrap();
        handle.send_all_except("5", r#"{"a":1}"#).await.unwrap();
        handle
            .send_binary(TunnelWsBinaryMessage {
                exclude_connection_ids: None,
                to_connection_ids: None,
                bytes: Bytes::from_static(&[1]),
            })
            .unwrap();

        assert_eq!(queued(&mut rx).len(), 0);

        set_client_count(&handle, 1);
        handle.send_all(r#"{"a":1}"#).await.unwrap();
        assert_eq!(queued(&mut rx).len(), 1);
    }

    #[test_log::test(tokio::test)]
    async fn ws_events_are_dropped_while_the_tunnel_is_disconnected() {
        let (handle, mut rx) = connected_handle();
        handle.sender.write().unwrap().take();

        handle.send_all(r#"{"a":1}"#).await.unwrap();

        assert_eq!(queued(&mut rx).len(), 0);
    }

    #[test_log::test]
    fn binary_ws_messages_are_framed_for_the_tunnel_server() {
        let (handle, mut rx) = connected_handle();
        handle
            .send_binary(TunnelWsBinaryMessage {
                exclude_connection_ids: Some(vec![9]),
                to_connection_ids: None,
                bytes: Bytes::from_static(&[1, 2, 3]),
            })
            .unwrap();

        let mut messages = queued(&mut rx);
        assert_eq!(messages.len(), 1);
        let TunnelResponseMessage::Ws(ws) = messages.remove(0) else {
            panic!("expected a ws message");
        };
        let Message::Binary(frame) = encode_ws_message(ws).unwrap() else {
            panic!("expected a binary frame");
        };
        assert_eq!(
            TunnelWsBinaryMessage::try_from(frame).unwrap(),
            TunnelWsBinaryMessage {
                exclude_connection_ids: Some(vec![9]),
                to_connection_ids: None,
                bytes: Bytes::from_static(&[1, 2, 3]),
            }
        );
    }

    fn packet(
        request_id: u64,
        packet_id: u32,
        size: usize,
        class: TrafficClass,
    ) -> TunnelResponseMessage {
        TunnelResponseMessage::Packet(TunnelResponsePacket {
            request_id,
            packet_id,
            message: Message::Binary(Bytes::from(vec![0; size])),
            broadcast: true,
            except_id: None,
            only_id: None,
            class,
        })
    }

    fn ws_event(text: &str) -> TunnelResponseMessage {
        TunnelResponseMessage::Ws(TunnelResponseWs {
            message: text.into(),
            exclude_connection_ids: None,
            to_connection_ids: None,
        })
    }

    /// What each queued message is, in the order it came out.
    fn describe(messages: &[TunnelResponseMessage]) -> Vec<String> {
        messages
            .iter()
            .map(|message| match message {
                TunnelResponseMessage::Packet(packet) => {
                    format!(
                        "{}:{}:{}",
                        packet.class, packet.request_id, packet.packet_id
                    )
                }
                TunnelResponseMessage::Ws(ws) => format!("ws:{}", ws.message.len()),
                TunnelResponseMessage::Ping => "ping".to_string(),
            })
            .collect()
    }

    #[test_log::test]
    fn live_updates_go_ahead_of_a_queued_file_transfer() {
        let (tx, mut rx) = moosicbox_channel_utils::futures_channel::unbounded();
        let tx = prioritized(tx, PriorityPolicy::default());

        for packet_id in 1..=3 {
            tx.send(packet(1, packet_id, 65536, TrafficClass::Audio))
                .unwrap();
        }
        tx.send(packet(2, 1, 65536, TrafficClass::Image)).unwrap();
        tx.send(packet(3, 1, 300, TrafficClass::Api)).unwrap();
        tx.send(ws_event("{\"type\":\"SESSION_UPDATED\"}")).unwrap();
        tx.send(TunnelResponseMessage::Ping).unwrap();

        // The first packet was already on its way before the rest queued up
        assert_eq!(
            describe(&queued(&mut rx)),
            vec![
                "audio:1:1",
                "ping",
                "ws:26",
                "api:3:1",
                "image:2:1",
                "audio:1:2",
                "audio:1:3",
            ]
        );
    }

    #[test_log::test]
    fn the_size_only_policy_sends_the_smallest_first() {
        let (tx, mut rx) = moosicbox_channel_utils::futures_channel::unbounded();
        let tx = prioritized(tx, PriorityPolicy::size_only());

        tx.send(TunnelResponseMessage::Ping).unwrap();
        tx.send(packet(1, 1, 65536, TrafficClass::Audio)).unwrap();
        tx.send(ws_event("{\"type\":\"SESSION_UPDATED\"}")).unwrap();
        tx.send(packet(1, 2, 100, TrafficClass::Audio)).unwrap();

        assert_eq!(
            describe(&queued(&mut rx)),
            vec!["ping", "ws:26", "audio:1:2", "audio:1:1"]
        );
    }

    /// An empty config database.
    async fn config_db() -> ConfigDatabase {
        ConfigDatabase {
            database: Arc::new(
                switchy::database_connection::init_sqlite_sqlx(None)
                    .await
                    .unwrap(),
            ),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn packets_are_classed_by_their_request() {
        let (sender, _handle) = TunnelSender::new(
            "http://127.0.0.1".to_string(),
            "ws://127.0.0.1/ws".to_string(),
            "client".to_string(),
            "token".to_string(),
            config_db().await,
        );
        sender
            .request_classes
            .write()
            .unwrap()
            .insert(7, TrafficClass::for_path("files/media"));

        assert_eq!(sender.request_class(7), TrafficClass::Audio);
        assert_eq!(sender.request_class(8), TrafficClass::Api);
    }

    #[test_log::test]
    fn text_ws_messages_are_wrapped_for_the_tunnel_server() {
        let message = encode_ws_message(TunnelResponseWs {
            message: Message::Text(r#"{"a":1}"#.into()),
            exclude_connection_ids: None,
            to_connection_ids: Some(vec![4]),
        })
        .unwrap();

        let Message::Text(text) = message else {
            panic!("expected a text frame");
        };
        let response: TunnelWsResponse = serde_json::from_str(text.as_str()).unwrap();
        assert_eq!(response.request_id, 0);
        assert_eq!(response.body, serde_json::json!({"a": 1}));
        assert_eq!(response.to_connection_ids, Some(vec![4]));
    }

    #[test_log::test]
    fn test_close_error_display() {
        let error = CloseError::Unknown("connection dropped unexpectedly".to_string());
        assert_eq!(
            error.to_string(),
            "Unknown \"connection dropped unexpectedly\""
        );
    }

    #[cfg(feature = "base64")]
    mod base64_tests {
        use super::{BTreeMap, TunnelSender};
        use base64::{Engine as _, engine::general_purpose};
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_init_base64_request_buffer_first_packet_builds_correct_prefix() {
            let request_id = 12345_u64;
            let packet_id = 1_u32;
            let status = 200_u16;
            let mut headers = BTreeMap::new();
            headers.insert("content-type".to_string(), "application/json".to_string());

            let mut buf = String::new();
            let mut overflow_buf = String::new();

            let prefix = TunnelSender::init_base64_request_buffer(
                request_id,
                packet_id,
                status,
                &headers,
                &mut buf,
                &mut overflow_buf,
            );

            // First packet should include request_id, packet_id, status, and base64 headers
            assert!(prefix.starts_with("12345|1|"));
            assert!(prefix.contains("200")); // status

            // Verify headers are base64 encoded and wrapped with {}
            let parts: Vec<&str> = prefix.split("200").collect();
            assert_eq!(parts.len(), 2);
            let encoded_headers = parts[1];
            assert!(encoded_headers.starts_with('{'));
            assert!(encoded_headers.ends_with('}'));

            // Decode and verify headers
            let inner = &encoded_headers[1..encoded_headers.len() - 1];
            let decoded = general_purpose::STANDARD.decode(inner).unwrap();
            let decoded_str = String::from_utf8(decoded).unwrap();
            assert!(decoded_str.contains("content-type"));
            assert!(decoded_str.contains("application/json"));
        }

        #[test_log::test]
        fn test_init_base64_request_buffer_subsequent_packet_has_simple_prefix() {
            let request_id = 67890_u64;
            let packet_id = 5_u32; // Not first packet
            let status = 200_u16;
            let headers = BTreeMap::new();

            let mut buf = String::new();
            let mut overflow_buf = String::new();

            let prefix = TunnelSender::init_base64_request_buffer(
                request_id,
                packet_id,
                status,
                &headers,
                &mut buf,
                &mut overflow_buf,
            );

            // Subsequent packets should only have request_id|packet_id|
            assert_eq!(prefix, "67890|5|");
            // Should NOT contain status or headers
            assert!(!prefix.contains("200"));
            assert!(!prefix.contains('{'));
        }

        #[test_log::test]
        fn test_init_base64_request_buffer_handles_overflow_buffer() {
            let request_id = 11111_u64;
            let packet_id = 2_u32;
            let status = 200_u16;
            let headers = BTreeMap::new();

            let mut buf = "existing_content".to_string();
            let mut overflow_buf = "overflow_data_".to_string();

            let prefix = TunnelSender::init_base64_request_buffer(
                request_id,
                packet_id,
                status,
                &headers,
                &mut buf,
                &mut overflow_buf,
            );

            // When overflow_buf is not empty, it should prepend to buf and clear overflow_buf
            assert_eq!(overflow_buf.len(), 0);
            assert_eq!(buf, "overflow_data_existing_content");
            assert_eq!(prefix, "11111|2|");
        }

        #[test_log::test]
        fn test_init_base64_request_buffer_with_empty_headers() {
            let request_id = 1_u64;
            let packet_id = 1_u32;
            let status = 404_u16;
            let headers = BTreeMap::new();

            let mut buf = String::new();
            let mut overflow_buf = String::new();

            let prefix = TunnelSender::init_base64_request_buffer(
                request_id,
                packet_id,
                status,
                &headers,
                &mut buf,
                &mut overflow_buf,
            );

            // Should still include status and base64-encoded empty headers "{}"
            assert!(prefix.starts_with("1|1|"));
            assert!(prefix.contains("404"));

            // Find and decode the empty headers
            let parts: Vec<&str> = prefix.split("404").collect();
            let encoded_headers = parts[1];
            let inner = &encoded_headers[1..encoded_headers.len() - 1];
            let decoded = general_purpose::STANDARD.decode(inner).unwrap();
            let decoded_str = String::from_utf8(decoded).unwrap();
            assert_eq!(decoded_str, "{}");
        }

        #[test_log::test]
        fn test_init_base64_request_buffer_preserves_empty_overflow_and_buf() {
            let request_id = 999_u64;
            let packet_id = 3_u32;
            let status = 200_u16;
            let headers = BTreeMap::new();

            let mut buf = String::new();
            let mut overflow_buf = String::new();

            let _prefix = TunnelSender::init_base64_request_buffer(
                request_id,
                packet_id,
                status,
                &headers,
                &mut buf,
                &mut overflow_buf,
            );

            // When both are empty, they should remain empty
            assert_eq!(buf.len(), 0);
            assert_eq!(overflow_buf.len(), 0);
        }
    }

    const TUNNEL_MEDIA_PROFILE: &str = "tunnel_media";

    /// The responses queued in `rx`, as the tunnel server reads them.
    fn responses(rx: &mut TestReceiver) -> Vec<moosicbox_tunnel::TunnelResponse> {
        queued(rx)
            .into_iter()
            .filter_map(|message| match message {
                TunnelResponseMessage::Packet(packet) => match packet.message {
                    Message::Binary(bytes) => {
                        Some(moosicbox_tunnel::TunnelResponse::try_from(bytes).unwrap())
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// The status and body of request `request_id`'s response.
    fn response(responses: &[moosicbox_tunnel::TunnelResponse], request_id: u64) -> (u16, Vec<u8>) {
        let packets = responses
            .iter()
            .filter(|response| response.request_id == request_id)
            .collect::<Vec<_>>();
        let status = packets
            .iter()
            .find_map(|packet| packet.status)
            .expect("a status");
        let body = packets
            .iter()
            .flat_map(|packet| packet.bytes.to_vec())
            .collect();
        (status, body)
    }

    #[test_log::test(tokio::test)]
    async fn media_items_are_served_through_the_tunnel() {
        let tube = ApiSource::register("TunnelTube", "Tunnel Tube");
        let file =
            std::env::temp_dir().join(format!("moosicbox_tunnel_media_{}.bin", std::process::id()));
        std::fs::write(&file, b"the video's bytes").unwrap();
        let apis = MediaApis::from_apis(
            [],
            [FakeVideoApi::new(tube.clone())
                .with_videos(vec![Video {
                    id: Id::String("v1".to_string()),
                    title: "A video".to_string(),
                    channel: Some(ChannelRef::new(Id::String("c".to_string()), "The Channel")),
                    source: VideoSource::Api(tube.clone()),
                    api_source: tube.clone(),
                    ..Video::default()
                }])
                .with_streams(
                    "v1",
                    vec![MediaStreamSource::LocalFilePath {
                        path: file.to_string_lossy().to_string(),
                        format: StreamFormat::unknown_audio(),
                        media: MediaRef::video("v1", tube),
                    }],
                )
                .boxed()],
        );
        moosicbox_media_api::profiles::PROFILES.upsert(TUNNEL_MEDIA_PROFILE.to_string(), apis);
        let (sender, _handle) = TunnelSender::with_target(None, config_db().await);
        let (tx, mut rx) = moosicbox_channel_utils::futures_channel::unbounded();
        sender.sender.write().unwrap().replace(tx);
        let request = |request_id, path: &str, query| {
            sender.tunnel_request(
                8080,
                request_id,
                Method::Get,
                path.to_string(),
                query,
                None,
                None,
                Some(TUNNEL_MEDIA_PROFILE.to_string()),
                TunnelEncoding::Binary,
            )
        };

        request(
            1,
            "files/media/info",
            serde_json::json!({"type": "VIDEO", "id": "v1", "source": "TunnelTube"}),
        )
        .await
        .unwrap();
        request(
            2,
            "files/media",
            serde_json::json!({"type": "VIDEO", "id": "v1", "source": "TunnelTube"}),
        )
        .await
        .unwrap();
        request(
            3,
            "files/media",
            serde_json::json!({"type": "VIDEO", "id": "nope", "source": "TunnelTube"}),
        )
        .await
        .unwrap();
        let unknown = request(
            4,
            "files/media",
            serde_json::json!({"type": "VIDEO", "id": "v1", "source": "Nowhere"}),
        )
        .await;

        let responses = responses(&mut rx);
        let (status, body) = response(&responses, 1);
        assert_eq!(status, 200);
        let info: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(info["title"], "A video");
        assert_eq!(info["subtitle"], "The Channel");
        assert_eq!(info["media"]["kind"], "VIDEO");
        assert_eq!(
            response(&responses, 2),
            (200, b"the video's bytes".to_vec())
        );
        assert_eq!(response(&responses, 3).0, 404);
        assert!(
            matches!(unknown, Err(TunnelRequestError::BadRequest(ref error)) if error.contains("Nowhere")),
            "{unknown:?}"
        );
        std::fs::remove_file(file).unwrap();
    }

    /// The player's `POST /files/media/prefetch` (resolving the next queue item ahead) is
    /// relayed to the server like any route the tunnel doesn't answer itself.
    #[test_log::test(tokio::test)]
    async fn a_prefetch_is_relayed_to_the_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = vec![];
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                std::io::Read::read_exact(&mut socket, &mut byte).unwrap();
                request.push(byte[0]);
            }
            std::io::Write::write_all(
                &mut socket,
                b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            String::from_utf8(request).unwrap()
        });
        let (sender, _handle) = TunnelSender::with_target(None, config_db().await);
        let (tx, mut rx) = moosicbox_channel_utils::futures_channel::unbounded();
        sender.sender.write().unwrap().replace(tx);

        sender
            .tunnel_request(
                port,
                1,
                Method::Post,
                "files/media/prefetch".to_string(),
                serde_json::json!({"type": "VIDEO", "id": "v1", "source": "Youtube"}),
                None,
                None,
                Some(TUNNEL_MEDIA_PROFILE.to_string()),
                TunnelEncoding::Binary,
            )
            .await
            .unwrap();

        let request = server.join().unwrap();
        let line = request.lines().next().unwrap();
        assert!(line.starts_with("POST /files/media/prefetch?"), "{line}");
        for param in ["type=VIDEO", "id=v1", "source=Youtube"] {
            assert!(line.contains(param), "{line}");
        }
        assert!(
            request
                .to_ascii_lowercase()
                .contains(&format!("moosicbox-profile: {TUNNEL_MEDIA_PROFILE}")),
            "{request}"
        );
        assert_eq!(response(&responses(&mut rx), 1).0, 204);
    }
}
