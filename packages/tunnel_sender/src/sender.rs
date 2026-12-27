//! Core tunnel sender implementation for managing WebSocket connections.
//!
//! This module provides the main [`TunnelSender`] type for establishing and maintaining
//! tunnel connections, along with [`TunnelSenderHandle`] for controlling active connections.
//! It handles HTTP request proxying, WebSocket message routing, and bidirectional
//! communication through tunnel connections.

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::BTreeMap,
    panic::AssertUnwindSafe,
    sync::{
        Arc, LazyLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
#[cfg(feature = "base64")]
use base64::{Engine as _, engine::general_purpose};
use bytes::Bytes;
use futures_util::{FutureExt as _, Sink, Stream, StreamExt, future::ready};
use moosicbox_auth::AuthError;
use moosicbox_auth_models::DeviceRights;
use moosicbox_channel_utils::{
    MoosicBoxSender as _,
    futures_channel::{PrioritizedReceiver, PrioritizedSender},
};
use moosicbox_env_utils::default_env_usize;
use moosicbox_files::{
    api::AlbumCoverQuery,
    files::{
        album::{AlbumCoverError, get_album_cover},
        track::{TrackInfoError, get_media_info, parse_media_ref},
    },
    track_http::{MediaRequest, serve_media_request},
};
use moosicbox_music_api::SourceToMusicApi as _;
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_tunnel::{
    PACKET_ABORTED, PACKET_LAST, PROTOCOL_HEADER, PROTOCOL_VERSION, TunnelClientCount,
    TunnelEncoding, TunnelHttpRequest, TunnelWsBinaryMessage, TunnelWsResponse,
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
        mpsc::{Receiver, Sender, channel},
        watch,
    },
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_tungstenite::tungstenite::{
    Error, Message, Utf8Bytes,
    client::IntoClientRequest as _,
    handshake::client::Request,
    http::{HeaderValue, header::AUTHORIZATION},
};

use super::{
    GetMediaInfoQuery, GetMediaQuery, SendBytesError, SendMessageError, TunnelMessage,
    TunnelRequestError,
};
use crate::{
    connection::{Connection, LastSeen, connect},
    in_flight::{InFlight, InFlightRequests, Queued},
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

/// How long the tunnel waits before it gives up, and how often it looks.
///
/// The defaults suit a real connection; tests use shorter ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TunnelTiming {
    /// How often the connection is pinged.
    pub heartbeat_interval: Duration,
    /// How long the connection may show no sign of life before it's closed
    /// and opened again.
    pub connection_timeout: Duration,
    /// How long getting a signature token, and then connecting, may take.
    pub connect_timeout: Duration,
    /// How long to wait before connecting again after a try that failed.
    pub retry_delay: Duration,
    /// How old a signature token may get before the next connection uses a
    /// new one. The tunnel server gives them 14 days.
    pub token_max_age: Duration,
    /// How long this machine's server may take to start its response.
    pub response_timeout: Duration,
    /// How long one WebSocket command may take before it's given up, since
    /// the later ones of its client wait for it.
    pub command_timeout: Duration,
}

impl Default for TunnelTiming {
    fn default() -> Self {
        Self {
            heartbeat_interval: Duration::from_secs(5),
            connection_timeout: Duration::from_secs(20),
            connect_timeout: Duration::from_secs(30),
            retry_delay: Duration::from_secs(5),
            token_max_age: Duration::from_hours(7 * 24),
            response_timeout: Duration::from_mins(2),
            command_timeout: Duration::from_mins(2),
        }
    }
}

/// A signature token the tunnel server gave out.
struct SignatureToken {
    token: String,
    /// The tunnel server it's for.
    target: TunnelTarget,
    fetched: SystemTime,
}

impl SignatureToken {
    /// Whether it can still be used for `target`. One from the future is as
    /// good as expired: the clock was changed, so its age isn't known.
    fn is_usable(&self, target: &TunnelTarget, max_age: Duration) -> bool {
        self.target == *target
            && switchy_time::now()
                .duration_since(self.fetched)
                .is_ok_and(|age| age < max_age)
    }
}

/// When to connect again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reconnect {
    Now,
    Later,
    /// Nobody reads the messages any more.
    Never,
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
    // An older tunnel server ignores it, and doesn't answer with its own
    request
        .headers_mut()
        .insert(PROTOCOL_HEADER, HeaderValue::from(PROTOCOL_VERSION));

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
    /// The HTTP request it answers, if that is still being answered.
    pub(crate) request: Option<Box<Queued>>,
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

/// What the clients that come through the tunnel may do. They all share the
/// access token of its [`TunnelTarget`], and so its rights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClientRights {
    /// The rights the token has itself.
    pub own: DeviceRights,
    /// What it may do in effect, which is everything while the server doesn't
    /// require sign-in.
    pub effective: DeviceRights,
}

/// Looks up the current rights of an access token.
type RightsOf = Arc<dyn Fn(&str) -> ClientRights + Send + Sync>;

/// Main tunnel sender that manages websocket connections and request forwarding.
///
/// Handles communication between local services and remote tunnel servers,
/// processing HTTP requests and websocket messages.
#[derive(Clone)]
pub struct TunnelSender {
    id: u64,
    sender: Arc<RwLock<Option<PrioritizedSender<TunnelResponseMessage>>>>,
    cancellation_token: CancellationToken,
    /// The HTTP requests being answered.
    in_flight: InFlightRequests,
    player_actions: Arc<RwLock<Vec<(u64, PlayerAction)>>>,
    config_db: ConfigDatabase,
    state: Arc<TunnelState>,
    priority_policy: PriorityPolicy,
    pub(crate) timing: TunnelTiming,
    rights_of: RightsOf,
    /// Passes requests on to this machine's server.
    http_client: Arc<switchy_http::Client>,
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

/// Sends what is queued, until the connection is lost.
async fn write_messages(
    messages: PrioritizedReceiver<TunnelResponseMessage>,
    write: impl Sink<Message, Error = Error>,
    max_message_size: usize,
) {
    let result = messages
        .filter_map(|message| ready(outgoing(message, max_message_size)))
        .map(Ok)
        .forward(write)
        .await;
    if let Err(err) = result {
        log::error!("Failed to send to the tunnel server: {err:?}");
    }
}

/// The frame to send for `message`, unless nobody wants it any more or it
/// can't be sent.
fn outgoing(message: TunnelResponseMessage, max_message_size: usize) -> Option<Message> {
    // The tunnel server would close the connection over it
    let fits = |size: usize| {
        if size > max_message_size {
            log::error!(
                "Dropping a message of {size} bytes: the tunnel server takes up to {max_message_size}"
            );
        }
        size <= max_message_size
    };
    // Before the work of encoding it, which only makes it longer
    if !fits(message.len()) {
        return None;
    }

    let message = match message {
        TunnelResponseMessage::Packet(packet) => {
            let aborted = packet
                .request
                .is_some_and(|queued| queued.request.abort.is_cancelled());
            log::debug!(
                "{} packet request_id={} packet_id={} size={}",
                if aborted {
                    "Skipping aborted"
                } else {
                    "Sending"
                },
                packet.request_id,
                packet.packet_id,
                packet.message.len()
            );
            if aborted {
                return None;
            }
            packet.message
        }
        TunnelResponseMessage::Ws(ws) => encode_ws_message(ws)
            .inspect_err(|err| log::error!("Dropping a ws message that isn't JSON: {err:?}"))
            .ok()?,
        TunnelResponseMessage::Ping => Message::Ping(Bytes::new()),
    };

    fits(message.len()).then_some(message)
}

/// The headers that only hold for the connection to this machine's server.
const HOP_BY_HOP_HEADERS: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The query string for `request`: as the client sent it, or put together
/// again when an older tunnel server only sent what it read from it.
fn query_string(request: &TunnelHttpRequest) -> Result<String, TunnelRequestError> {
    if let Some(query) = &request.query_string {
        return Ok(query.clone());
    }
    let pairs = match &request.query {
        Value::Null => vec![],
        Value::Object(query) => query
            .iter()
            .map(|(key, value)| {
                let value = value
                    .as_str()
                    .map_or_else(|| value.to_string(), ToString::to_string);
                (key, value)
            })
            .collect(),
        _ => {
            return Err(TunnelRequestError::InvalidQuery(
                "Expected an object".to_string(),
            ));
        }
    };
    serde_urlencoded::to_string(pairs).map_err(|e| TunnelRequestError::InvalidQuery(e.to_string()))
}

/// The status and the message that tell the client of `err`.
fn error_answer(err: &TunnelRequestError) -> (u16, String) {
    let status = err.status();
    let message = if status < 500 {
        err.to_string()
    } else {
        // Its details are only for the log
        "The server failed to answer the request".to_string()
    };
    (status, message)
}

/// The headers of a request, by their names in lower case.
fn header_map(headers: Option<&Value>) -> BTreeMap<String, String> {
    headers
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name.to_ascii_lowercase(), value.as_str()?.to_string())))
        .collect()
}

/// Cuts a response into binary packets.
struct BinaryPackets<'a> {
    tunnel: &'a TunnelSender,
    request_id: u64,
    packet_id: u32,
    /// The packet being filled.
    packet: Vec<u8>,
}

impl<'a> BinaryPackets<'a> {
    fn new(
        tunnel: &'a TunnelSender,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
    ) -> Self {
        Self {
            tunnel,
            request_id,
            packet_id: 1,
            packet: TunnelSender::packet_header(request_id, 1, 0, status, headers),
        }
    }

    /// Whether the packet has nothing to say yet.
    fn is_empty(&self) -> bool {
        self.packet_id > 1 && self.packet.len() == *BINARY_REQUEST_BUFFER_OFFSET
    }

    /// Adds `data` to the response, and sends the packets it fills.
    async fn push(&mut self, mut data: &[u8]) -> Result<(), TunnelRequestError> {
        let limit = WS_MAX_PACKET_SIZE.max(1024);
        loop {
            let room = limit.saturating_sub(self.packet.len()).min(data.len());
            let (fits, rest) = data.split_at(room);
            self.packet.extend_from_slice(fits);
            if rest.is_empty() {
                return Ok(());
            }
            data = rest;
            self.flush().await?;
        }
    }

    /// Sends the packet as it is, and starts the next one.
    async fn flush(&mut self) -> Result<(), TunnelRequestError> {
        let next_id = self.packet_id.checked_add(1).ok_or_else(|| {
            TunnelRequestError::Other("The response has too many packets".to_string())
        })?;
        let next = TunnelSender::packet_header(self.request_id, next_id, 0, 0, &BTreeMap::new());
        let packet = std::mem::replace(&mut self.packet, next);
        self.tunnel
            .send_in_turn(self.request_id, self.packet_id, packet.into())
            .await?;
        self.packet_id = next_id;
        Ok(())
    }

    /// Sends the last packet.
    async fn finish(mut self) -> Result<(), TunnelRequestError> {
        self.packet[*BINARY_REQUEST_BUFFER_OFFSET - 1] = PACKET_LAST;
        self.tunnel
            .send_in_turn(self.request_id, self.packet_id, self.packet.into())
            .await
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
    std::mem::size_of::<u64>() + // request_id
    std::mem::size_of::<u32>() + // packet_id
    std::mem::size_of::<u8>() // last
});

/// How long the start of a packet waits for more to send along with it.
const PACKET_DELAY: Duration = Duration::from_millis(50);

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
                in_flight: InFlightRequests::default(),
                player_actions,
                config_db,
                state,
                priority_policy: PriorityPolicy::default(),
                timing: TunnelTiming::default(),
                rights_of: Arc::new(|_| ClientRights::default()),
                http_client: Arc::new(switchy_http::Client::new()),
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

    /// Sets how long the tunnel waits before it gives up. See
    /// [`TunnelTiming`].
    #[must_use]
    pub const fn with_timing(mut self, timing: TunnelTiming) -> Self {
        self.timing = timing;
        self
    }

    /// Has `rights_of` say what the clients with an access token may do. It's
    /// asked for each request, so that a change counts at once. Without it,
    /// they have full rights.
    #[must_use]
    pub fn with_rights(
        mut self,
        rights_of: impl Fn(&str) -> ClientRights + Send + Sync + 'static,
    ) -> Self {
        self.rights_of = Arc::new(rights_of);
        self
    }

    /// What the clients may do right now.
    fn client_rights(&self) -> ClientRights {
        self.state
            .target
            .borrow()
            .as_ref()
            .map_or_else(ClientRights::default, |target| {
                (self.rights_of)(&target.access_token)
            })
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

    /// How many HTTP requests are being answered right now.
    #[must_use]
    pub fn requests_in_flight(&self) -> usize {
        self.in_flight.len()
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

    /// Connects to the tunnel server, and returns a receiver for what it sends.
    ///
    /// The tunnel stays connected until it's closed or the receiver is
    /// dropped: a connection that is lost, or shows no sign of life, is opened
    /// again. [`Self::serve`] answers the messages.
    #[must_use]
    pub fn start(&self) -> Receiver<TunnelMessage> {
        let (tx, rx) = channel(1024);
        let tunnel = self.clone();

        switchy_async::runtime::Handle::current().spawn_with_name("tunnel_sender", async move {
            select!(
                () = tunnel.stay_connected(&tx) => {}
                () = tunnel.cancellation_token.cancelled() => {}
            );
            tunnel.disconnected();
            log::debug!("Tunnel closed");
        });

        rx
    }

    /// Connects whenever the tunnel is turned on, has a tunnel server, and
    /// isn't connected.
    async fn stay_connected(&self, messages: &Sender<TunnelMessage>) {
        let mut enabled_rx = self.state.enabled.subscribe();
        let mut target_rx = self.state.target.subscribe();
        let mut token = None;

        loop {
            let enabled = *enabled_rx.borrow_and_update();
            let target = target_rx.borrow_and_update().clone();
            let Some(target) = target.filter(|_| enabled) else {
                if enabled {
                    log::info!("No tunnel server is set; waiting for one");
                } else {
                    log::info!("Tunnel is turned off; waiting for it to be turned on");
                }
                select!(
                    _ = enabled_rx.changed() => {}
                    _ = target_rx.changed() => {}
                );
                continue;
            };

            let reconnect = select!(
                reconnect = self.connect_once(&target, &mut token, messages) => reconnect,
                () = interrupted(&mut enabled_rx, &mut target_rx) => {
                    log::info!("Tunnel turned off or changed; closing connection");
                    Reconnect::Now
                }
            );
            self.disconnected();

            match reconnect {
                Reconnect::Now => {}
                Reconnect::Later => select!(
                    () = sleep(self.timing.retry_delay) => {}
                    () = interrupted(&mut enabled_rx, &mut target_rx) => {}
                ),
                Reconnect::Never => return,
            }
        }
    }

    /// Clears what belonged to the connection that is gone.
    fn disconnected(&self) {
        self.sender.write().unwrap().take();
        self.state.connected.store(false, Ordering::SeqCst);
        // A new connection hears its client count from the tunnel server;
        // until then, assume someone may be listening
        self.state
            .remote_client_count
            .store(UNKNOWN_CLIENT_COUNT, Ordering::SeqCst);
        // The tunnel server has already told the clients
        self.in_flight.abort_all();
    }

    /// Connects to `target` and stays until the connection is lost.
    ///
    /// Uses `token` if it still can, and leaves the one it used there unless
    /// the tunnel server refused it.
    async fn connect_once(
        &self,
        target: &TunnelTarget,
        token: &mut Option<SignatureToken>,
        messages: &Sender<TunnelMessage>,
    ) -> Reconnect {
        let kept = token
            .take()
            .filter(|token| token.is_usable(target, self.timing.token_max_age));
        let was_kept = kept.is_some();
        let current = match kept {
            Some(token) => token,
            None => match self.fetch_token(target).await {
                Some(token) => token,
                None => return Reconnect::Later,
            },
        };

        log::debug!("Connecting to websocket...");
        let connection = timeout(self.timing.connect_timeout, async {
            connect(connect_request(target, &current.token)?).await
        })
        .await;

        let connection = match connection {
            Ok(Ok(connection)) => {
                token.replace(current);
                connection
            }
            Ok(Err(Error::Http(response))) => {
                let status = response.status().as_u16();
                log::error!(
                    "The tunnel server refused the connection ({status}): {}",
                    String::from_utf8_lossy(response.body().as_deref().unwrap_or_default())
                );
                if !matches!(status, 401 | 403) {
                    token.replace(current);
                } else if was_kept {
                    log::info!("Trying again with a new signature token");
                    return Reconnect::Now;
                }
                return Reconnect::Later;
            }
            Ok(Err(err)) => {
                log::error!("Failed to connect to websocket server: {err:?}");
                token.replace(current);
                return Reconnect::Later;
            }
            Err(_) => {
                log::error!("Connecting to the websocket server took too long");
                token.replace(current);
                return Reconnect::Later;
            }
        };

        log::info!("Connected to the tunnel server");
        let connected = switchy_time::instant_now();
        self.run_connection(connection, messages).await;
        log::info!("WebSocket connection closed");

        if messages.is_closed() {
            Reconnect::Never
        } else if switchy_time::instant_now().duration_since(connected) < self.timing.retry_delay {
            // Don't keep a tunnel server busy that closes every connection
            Reconnect::Later
        } else {
            Reconnect::Now
        }
    }

    async fn fetch_token(&self, target: &TunnelTarget) -> Option<SignatureToken> {
        let TunnelTarget {
            host,
            client_id,
            access_token,
            ..
        } = target;
        log::debug!("Fetching signature token from {host}...");
        let fetched = switchy_time::now();
        let response = timeout(
            self.timing.connect_timeout,
            moosicbox_auth::fetch_signature_token(host, client_id, access_token),
        )
        .await;

        match response {
            Ok(Ok(Some(token))) => {
                return Some(SignatureToken {
                    token,
                    target: target.clone(),
                    fetched,
                });
            }
            Ok(Ok(None)) => log::error!("Failed to fetch token, no response"),
            Ok(Err(AuthError::Unauthorized)) => {
                log::error!("Unauthorized response from fetch_signature_token");
            }
            Ok(Err(err)) => log::error!("Failed to fetch signature token: {err:?}"),
            Err(_) => log::error!("Fetching a signature token took too long"),
        }
        None
    }

    /// Passes messages on in both directions until the connection is lost.
    async fn run_connection(&self, connection: Connection, messages: &Sender<TunnelMessage>) {
        let Connection {
            stream,
            last_seen,
            max_message_size,
        } = connection;
        let (tx, rx) = moosicbox_channel_utils::futures_channel::unbounded();
        let tx = prioritized(tx, self.priority_policy.clone());

        self.sender.write().unwrap().replace(tx.clone());
        self.state.connected.store(true, Ordering::SeqCst);

        let (write, read) = stream.split();
        select!(
            () = write_messages(rx, write, max_message_size) => {}
            () = self.read_messages(read, messages, &last_seen) => {}
            () = self.keep_alive(&tx, &last_seen) => {}
        );
    }

    /// Passes on what comes in, in order.
    async fn read_messages(
        &self,
        mut read: impl Stream<Item = Result<Message, Error>> + Unpin,
        messages: &Sender<TunnelMessage>,
        last_seen: &LastSeen,
    ) {
        while let Some(message) = read.next().await {
            let message = match message {
                Ok(message) => message,
                Err(err) => {
                    log::error!("Lost the connection to the tunnel server: {err:?}");
                    return;
                }
            };
            log::trace!("Message from tunnel ws server: {message:?}");

            let message = match message {
                Message::Text(text) => {
                    if let Some(TunnelClientCount { count }) =
                        TunnelClientCount::from_message(&text)
                    {
                        log::debug!("Tunnel server has {count} remote client(s)");
                        self.state
                            .remote_client_count
                            .store(count, Ordering::SeqCst);
                        continue;
                    }
                    TunnelMessage::Text(text.to_string())
                }
                Message::Binary(bytes) => TunnelMessage::Binary(bytes),
                Message::Ping(bytes) => TunnelMessage::Ping(bytes.to_vec()),
                Message::Pong(bytes) => TunnelMessage::Pong(bytes.to_vec()),
                Message::Close(_) => TunnelMessage::Close,
                Message::Frame(frame) => TunnelMessage::Frame(frame),
            };

            // Nothing is read while this waits, which isn't the tunnel
            // server's silence
            let permit = loop {
                select!(
                    permit = messages.reserve() => break permit,
                    () = sleep(self.timing.heartbeat_interval) => last_seen.touch(),
                );
            };
            last_seen.touch();
            match permit {
                Ok(permit) => permit.send(message),
                Err(_) => return,
            }
        }
    }

    /// Pings the tunnel server, and returns once nothing comes back.
    async fn keep_alive(
        &self,
        sender: &PrioritizedSender<TunnelResponseMessage>,
        last_seen: &LastSeen,
    ) {
        loop {
            sleep(self.timing.heartbeat_interval).await;

            let silence = last_seen.elapsed();
            if silence >= self.timing.connection_timeout {
                log::warn!("No sign of life from the tunnel server for {silence:?}");
                return;
            }
            if let Err(err) = sender.send(TunnelResponseMessage::Ping) {
                log::error!("Failed to ping the tunnel server: {err:?}");
                return;
            }
        }
    }

    /// Queues one packet of the response to `request_id` once enough of the
    /// earlier ones are sent. A large response then neither fills the memory
    /// nor keeps the others waiting until all of it is through.
    async fn send_in_turn(
        &self,
        request_id: u64,
        packet_id: u32,
        message: Message,
    ) -> Result<(), TunnelRequestError> {
        let queued = match self.in_flight.get(request_id) {
            Some(request) => Some(Queued::in_turn(request, message.len()).await),
            None => None,
        };
        self.send_packet(request_id, packet_id, message, queued)
            .map_err(|err| wrap_to_500(SendBytesError::Unknown(err)))
    }

    /// Queues one packet of the response to `request_id`.
    fn send_packet(
        &self,
        request_id: u64,
        packet_id: u32,
        message: Message,
        queued: Option<Queued>,
    ) -> Result<(), String> {
        let class = queued
            .as_ref()
            .map_or(TrafficClass::Api, |queued| queued.request.class);
        if let Some(queued) = &queued {
            queued.request.packet_sent(packet_id);
        }

        self.sender
            .read()
            .unwrap()
            .as_ref()
            .ok_or("The tunnel is not connected")?
            .send(TunnelResponseMessage::Packet(TunnelResponsePacket {
                request_id,
                packet_id,
                broadcast: true,
                except_id: None,
                only_id: None,
                message,
                class,
                request: queued.map(Box::new),
            }))
            .map_err(|err| format!("{err:?}"))
    }

    /// Sends raw bytes through the tunnel for a specific request.
    ///
    /// It doesn't wait for earlier packets to be sent.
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
        self.send_packet(
            request_id,
            packet_id,
            Message::Binary(Bytes::from(bytes.into())),
            self.in_flight.get(request_id).map(Queued::at_once),
        )
        .map_err(|err| SendBytesError::Unknown(format!("Failed to send_bytes: {err}")))
    }

    /// Sends a text message through the tunnel for a specific request.
    ///
    /// It doesn't wait for earlier packets to be sent.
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
        self.send_packet(
            request_id,
            packet_id,
            Message::Text(Utf8Bytes::from(message.into())),
            self.in_flight.get(request_id).map(Queued::at_once),
        )
        .map_err(|err| SendMessageError::Unknown(format!("Failed to send_message: {err}")))
    }

    /// Sends a whole response.
    async fn send(
        &self,
        request_id: u64,
        status: u16,
        mut headers: BTreeMap<String, String>,
        body: &[u8],
        encoding: TunnelEncoding,
    ) -> Result<(), TunnelRequestError> {
        headers.insert("content-length".to_string(), body.len().to_string());

        match encoding {
            TunnelEncoding::Binary => self.send_binary(request_id, status, &headers, body).await,
            #[cfg(feature = "base64")]
            TunnelEncoding::Base64 => self.send_base64(request_id, status, &headers, body).await,
        }
    }

    /// Ends the response to `request` with an error `status`, or if
    /// a part of it is already on its way, by saying that the rest won't come.
    async fn send_error(
        &self,
        request_id: u64,
        encoding: TunnelEncoding,
        request: &InFlight,
        (status, message): (u16, String),
    ) -> Result<(), TunnelRequestError> {
        let last_packet = request.last_packet();
        if last_packet == 0 {
            let headers = BTreeMap::from([(
                "content-type".to_string(),
                "text/plain; charset=utf-8".to_string(),
            )]);
            return self
                .send(request_id, status, headers, message.as_bytes(), encoding)
                .await;
        }

        let packet_id = last_packet.saturating_add(1);
        let packet =
            Self::packet_header(request_id, packet_id, PACKET_ABORTED, 0, &BTreeMap::new());
        self.send_bytes(request_id, packet_id, packet)
            .map_err(wrap_to_500)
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

    /// The start of a binary packet. The first packet has the status and the
    /// headers of the response in it.
    fn packet_header(
        request_id: u64,
        packet_id: u32,
        last: u8,
        status: u16,
        headers: &BTreeMap<String, String>,
    ) -> Vec<u8> {
        let mut packet = vec![];
        packet.extend_from_slice(&request_id.to_be_bytes());
        packet.extend_from_slice(&packet_id.to_be_bytes());
        packet.push(last);

        moosicbox_assert::assert!(
            packet.len() == *BINARY_REQUEST_BUFFER_OFFSET,
            "Invalid binary request buffer offset {} != {}",
            packet.len(),
            *BINARY_REQUEST_BUFFER_OFFSET
        );

        if packet_id == 1 {
            let headers = serde_json::to_string(headers).unwrap();
            let headers_len = u32::try_from(headers.len()).unwrap();
            packet.extend_from_slice(&status.to_be_bytes());
            packet.extend_from_slice(&headers_len.to_be_bytes());
            packet.extend_from_slice(headers.as_bytes());
        }

        packet
    }

    async fn send_binary_stream<E: std::error::Error + Sized>(
        &self,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
        mut stream: impl Stream<Item = Result<Bytes, E>> + std::marker::Unpin + Send,
    ) -> Result<(), TunnelRequestError> {
        let mut packets = BinaryPackets::new(self, request_id, status, headers);
        // When to send the packet even if it isn't full
        let mut deadline = Instant::now() + PACKET_DELAY;

        loop {
            let next = if packets.is_empty() {
                let next = stream.next().await;
                deadline = Instant::now() + PACKET_DELAY;
                next
            } else if let Ok(next) = timeout_at(deadline, stream.next()).await {
                next
            } else {
                packets.flush().await?;
                continue;
            };

            match next {
                Some(Ok(data)) => packets.push(&data).await?,
                Some(Err(err)) => {
                    return Err(TunnelRequestError::Request(format!(
                        "The response was cut short: {err}"
                    )));
                }
                None => return packets.finish().await,
            }
        }
    }

    async fn send_binary(
        &self,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
        body: &[u8],
    ) -> Result<(), TunnelRequestError> {
        let mut packets = BinaryPackets::new(self, request_id, status, headers);
        packets.push(body).await?;
        packets.finish().await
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
    async fn send_base64(
        &self,
        request_id: u64,
        status: u16,
        headers: &BTreeMap<String, String>,
        mut reader: impl std::io::Read + Send,
    ) -> Result<(), TunnelRequestError> {
        use std::cmp::min;

        let buf_size = 1024 * 32;
        let mut overflow_buf = String::new();

        let mut bytes_read = 0_usize;
        let mut packet_id = 0_u32;

        loop {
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
                    self.send_in_turn(request_id, packet_id, format!("{prefix}{data}").into())
                        .await?;

                    if size == 0 {
                        while !overflow_buf.is_empty() {
                            let base64 = std::mem::take(&mut overflow_buf);
                            let end = min(base64.len(), buf_size - prefix.len());
                            let data = &base64[..end];
                            overflow_buf.push_str(&base64[end..]);
                            packet_id += 1;
                            let prefix = format!("{request_id}|{packet_id}|");
                            self.send_in_turn(
                                request_id,
                                packet_id,
                                format!("{prefix}{data}").into(),
                            )
                            .await?;
                        }

                        packet_id += 1;
                        let prefix = format!("{request_id}|{packet_id}|");
                        self.send_in_turn(request_id, packet_id, prefix.into())
                            .await?;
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
                        return Err(TunnelRequestError::Request(format!(
                            "The response was cut short: {err}"
                        )));
                    }
                    None => {
                        log::debug!("Received None");
                        break;
                    }
                }
            }

            let end = min(buf.len(), buf_size - prefix.len());
            let data = &buf[..end];
            self.send_in_turn(request_id, packet_id, format!("{prefix}{data}").into())
                .await?;

            if buf.is_empty() {
                let prefix = format!("{request_id}|{packet_id}|");
                self.send_in_turn(request_id, packet_id, prefix.into())
                    .await?;
                break Ok(());
            }
        }
    }

    /// Has this machine's server on `service_port` answer `request`.
    async fn proxy_localhost_request(
        &self,
        service_port: u16,
        request: TunnelHttpRequest,
    ) -> Result<(), TunnelRequestError> {
        let mut url = format!("http://127.0.0.1:{service_port}/{}", request.path);
        let query = query_string(&request)?;
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }

        let mut builder = self
            .http_client
            .request(request.method, &url)
            // A kept connection may be closed just as it's used again
            .header("connection", "close");

        for (name, value) in header_map(request.headers.as_ref()) {
            builder = builder.header(&name, &value);
        }
        if let Some(profile) = &request.profile {
            builder = builder.header("moosicbox-profile", profile);
        }
        builder = builder.header("user-agent", "MOOSICBOX_TUNNEL");
        // The tunnel server already checked who the request is from, and
        // this only goes to this server's own address
        for (name, value) in moosicbox_auth::internal_headers(self.client_rights().own)
            .into_iter()
            .flatten()
        {
            builder = builder.header(name, value);
        }

        if let Some(body) = request.body {
            builder = builder.body(body);
        } else if let Some(payload) = &request.payload {
            builder = builder.json(payload);
        }

        let mut response = timeout(self.timing.response_timeout, builder.send())
            .await
            .map_err(|_| TunnelRequestError::Timeout)?
            // The query may hold a token, and errors are logged
            .map_err(switchy_http::Error::without_url)?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter(|(name, _)| !HOP_BY_HOP_HEADERS.contains(&name.to_ascii_lowercase().as_str()))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();

        self.send_stream(
            request.request_id,
            status,
            &headers,
            response
                .bytes_stream()
                .map(|part| part.map_err(switchy_http::Error::without_url)),
            request.encoding,
        )
        .await
    }

    /// Adds `request` to those being answered, so it can be aborted.
    pub(crate) fn add_request(&self, request: &TunnelHttpRequest) -> Arc<InFlight> {
        self.in_flight.add(request.request_id, &request.path)
    }

    /// Processes an HTTP tunnel request, forwarding it through the tunnel connection.
    ///
    /// Handles various routes including track streaming, album covers, and proxy requests.
    ///
    /// The client gets an answer in any case: when this fails, that is an
    /// error status, or the end of a response that is cut short.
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
    /// * If the server on `service_port` takes too long to answer.
    /// * If downstream APIs, HTTP forwarding, streaming, serialization, I/O, regex, or task joins fail.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// # use moosicbox_tunnel::{TunnelEncoding, TunnelHttpRequest};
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
    ///         TunnelHttpRequest {
    ///             request_id: 42,
    ///             method: Method::Get,
    ///             path: "files/media/info".to_string(),
    ///             query: json!({"type": "TRACK", "id": "123"}),
    ///             query_string: Some("type=TRACK&id=123".to_string()),
    ///             payload: None,
    ///             body: None,
    ///             headers: None,
    ///             encoding: TunnelEncoding::Binary,
    ///             profile: Some("default".to_string()),
    ///         },
    ///     )
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn tunnel_request(
        &self,
        service_port: u16,
        request: TunnelHttpRequest,
    ) -> Result<(), TunnelRequestError> {
        let in_flight = self.add_request(&request);
        self.answer_request(service_port, request, &in_flight).await
    }

    /// Answers `request`, which [`Self::add_request`] returned `in_flight` for.
    pub(crate) async fn answer_request(
        &self,
        service_port: u16,
        request: TunnelHttpRequest,
        in_flight: &InFlight,
    ) -> Result<(), TunnelRequestError> {
        let request_id = request.request_id;
        let encoding = request.encoding;
        let answer = AssertUnwindSafe(self.route_request(service_port, request)).catch_unwind();

        let result = select!(
            () = in_flight.abort.cancelled() => {
                log::debug!("Request {request_id} was aborted");
                return Ok(());
            }
            result = answer => result.unwrap_or_else(|_| {
                Err(TunnelRequestError::Other("Answering the request panicked".to_string()))
            }),
        );

        let error = result.as_ref().err().map(error_answer);
        if let Some(error) = error
            && let Err(err) = self
                .send_error(request_id, encoding, in_flight, error)
                .await
        {
            log::error!("Failed to tell the client that request {request_id} failed: {err:?}");
        }
        result
    }

    /// Answers `request` here, or passes it on to this machine's server.
    async fn route_request(
        &self,
        service_port: u16,
        request: TunnelHttpRequest,
    ) -> Result<(), TunnelRequestError> {
        static ALBUM_COVER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^files/albums/(\d+)/(\d+)x(\d+)$").unwrap());

        let path = request.path.to_lowercase();
        match (path.as_str(), request.method) {
            ("files/media", Method::Get) => self.send_media(request).await,
            ("files/media/info", Method::Get) => self.send_media_info(request).await,
            ("files/media", Method::Head) => {
                self.proxy_localhost_request(service_port, request).await
            }
            ("files/media" | "files/media/info", _) => Err(TunnelRequestError::UnsupportedMethod),
            _ => {
                if let Some(captures) = ALBUM_COVER.captures(&request.path)
                    && request.method != Method::Head
                {
                    if request.method != Method::Get {
                        return Err(TunnelRequestError::UnsupportedMethod);
                    }
                    let (_, [album_id, width, height]) = captures.extract();
                    self.send_album_cover(&request, album_id, width, height)
                        .await
                } else {
                    self.proxy_localhost_request(service_port, request).await
                }
            }
        }
    }

    /// Answers a `files/media` request with the response the HTTP endpoint
    /// sends: tiers, exact ranges, time seeks, and errors that end the body
    /// (K21).
    async fn send_media(&self, request: TunnelHttpRequest) -> Result<(), TunnelRequestError> {
        let TunnelHttpRequest {
            request_id,
            query,
            headers,
            profile,
            encoding,
            ..
        } = request;
        let query = serde_json::from_value::<GetMediaQuery>(query)
            .map_err(|e| TunnelRequestError::InvalidQuery(e.to_string()))?;
        let request_headers = header_map(headers.as_ref());
        let header = move |name: &str| request_headers.get(&name.to_ascii_lowercase()).cloned();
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
        let media_apis = media_apis(profile.as_deref())?;

        match serve_media_request(&media_apis, request).await {
            Ok(response) => {
                let mut headers: BTreeMap<String, String> = response.headers.into_iter().collect();
                if let Some(length) = response.length {
                    headers.insert("content-length".to_string(), length.to_string());
                }
                self.send_stream(
                    request_id,
                    response.status,
                    &headers,
                    response.body,
                    encoding,
                )
                .await
            }
            Err(error) => {
                log::error!("Failed to serve media: {error}");
                self.send(
                    request_id,
                    error.status(),
                    BTreeMap::new(),
                    error.to_string().as_bytes(),
                    encoding,
                )
                .await
            }
        }
    }

    /// Answers a `files/media/info` request.
    async fn send_media_info(&self, request: TunnelHttpRequest) -> Result<(), TunnelRequestError> {
        let query = serde_json::from_value::<GetMediaInfoQuery>(request.query)
            .map_err(|e| TunnelRequestError::InvalidQuery(e.to_string()))?;
        let media_apis = media_apis(request.profile.as_deref())?;
        let media = parse_media_ref(query.kind, &query.id, query.source.as_deref())
            .map_err(|error| TunnelRequestError::BadRequest(error.to_string()))?;

        let info = get_media_info(&media_apis, &media)
            .await
            .map_err(|error| match error {
                TrackInfoError::MediaNotFound(_) | TrackInfoError::NotFound(_) => {
                    TunnelRequestError::NotFound(error.to_string())
                }
                TrackInfoError::MediaApi(
                    moosicbox_media_api::Error::ApiNotFound { .. }
                    | moosicbox_media_api::Error::SourceNotFound(_),
                ) => TunnelRequestError::BadRequest(error.to_string()),
                _ => wrap_to_500(error),
            })?;

        let headers =
            BTreeMap::from([("content-type".to_string(), "application/json".to_string())]);
        self.send(
            request.request_id,
            200,
            headers,
            &serde_json::to_vec(&info)?,
            request.encoding,
        )
        .await
    }

    /// Answers a `files/albums/{album_id}/{width}x{height}` request.
    async fn send_album_cover(
        &self,
        request: &TunnelHttpRequest,
        album_id: &str,
        width: &str,
        height: &str,
    ) -> Result<(), TunnelRequestError> {
        use moosicbox_image::{Encoding, image::try_resize_local_file_async};

        // The largest size either side may have
        let size = |value: &str, name: &str| {
            value
                .parse::<u16>()
                .map_err(|_| TunnelRequestError::BadRequest(format!("Bad {name}")))
        };

        let query = serde_json::from_value::<AlbumCoverQuery>(request.query.clone())
            .map_err(|e| TunnelRequestError::InvalidQuery(e.to_string()))?;
        let source = query.source.unwrap_or_else(ApiSource::library);
        let album_id = if source.is_library() {
            album_id
                .parse::<u64>()
                .map(Id::Number)
                .map_err(|_| TunnelRequestError::BadRequest("Invalid album_id".into()))?
        } else {
            Id::String(album_id.to_owned())
        };
        let width = size(width, "width")?;
        let height = size(height, "height")?;

        let music_apis = media_apis(request.profile.as_deref())?.music_apis();
        let db = request
            .profile
            .as_ref()
            .and_then(|profile| PROFILES.get(profile))
            .ok_or(TunnelRequestError::MissingProfile)?;
        let api = music_apis
            .get(&source)
            .ok_or_else(|| TunnelRequestError::BadRequest("Invalid source".to_string()))?;

        let album = api
            .album(&album_id)
            .await
            .map_err(|e| TunnelRequestError::NotFound(format!("Failed to get album: {e:?}")))?
            .ok_or_else(|| TunnelRequestError::NotFound(format!("Album not found: {album_id}")))?;

        let path = get_album_cover(&**api, &db, &album, width.max(height).into())
            .await
            .map_err(|e| match e {
                AlbumCoverError::NotFound(_) => TunnelRequestError::NotFound(e.to_string()),
                _ => wrap_to_500(e),
            })?;

        let resize = |encoding| {
            let path = path.clone();
            async move {
                try_resize_local_file_async(width.into(), height.into(), &path, encoding, 80)
                    .await
                    .map_err(|e| wrap_to_500(AlbumCoverError::File(path.clone(), e.to_string())))
            }
        };
        let (content_type, resized) = if let Some(resized) = resize(Encoding::Webp).await? {
            ("image/webp", resized)
        } else {
            let resized = resize(Encoding::Jpeg).await?.ok_or_else(|| {
                wrap_to_500(AlbumCoverError::File(
                    path.clone(),
                    "No cover from Option".to_string(),
                ))
            })?;
            ("image/jpeg", resized)
        };

        let headers = BTreeMap::from([
            ("content-type".to_string(), content_type.to_string()),
            (
                "cache-control".to_string(),
                format!("max-age={}", 86400u32 * 14),
            ),
        ]);
        self.send(request.request_id, 200, headers, &resized, request.encoding)
            .await
    }

    /// Processes a websocket tunnel request, handling player actions and message forwarding.
    ///
    /// The request takes effect even if the tunnel was disconnected since it
    /// came in; only the replies to it are lost then.
    ///
    /// # Panics
    ///
    /// * If any of the relevant `RwLock`s are poisoned.
    ///
    /// # Errors
    ///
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
            rights: self.client_rights().effective,
        };
        let packet_id = 1_u32;
        log::debug!(
            "Processing tunnel ws request request_id={request_id} packet_id={packet_id} conn_id={conn_id}"
        );
        let sender = TunnelWebsocketSender {
            id: self.id,
            propagate_id: conn_id,
            packet_id,
            request_id,
            root_sender: sender,
            // Without a connection, a sender that leads nowhere
            tunnel_sender: self
                .sender
                .read()
                .unwrap()
                .clone()
                .unwrap_or_else(|| moosicbox_channel_utils::futures_channel::unbounded().0),
            profile,
        };
        moosicbox_ws::process_message(&self.config_db, value, context, &sender).await?;
        log::debug!("Processed tunnel ws request {request_id} {packet_id}");
        Ok(())
    }

    /// Stops answering an HTTP tunnel request that nobody waits for any more.
    pub fn abort_request(&self, request_id: u64) {
        if let Some(request) = self.in_flight.get(request_id) {
            request.abort.cancel();
        }
    }
}

/// The media APIs of `profile`.
fn media_apis(profile: Option<&str>) -> Result<moosicbox_media_api::MediaApis, TunnelRequestError> {
    profile
        .and_then(|profile| moosicbox_media_api::profiles::PROFILES.get(profile))
        .ok_or(TunnelRequestError::MissingProfile)
}

#[cfg(test)]
mod tests {
    use moosicbox_media_api::{MediaApis, test_utils::FakeVideoApi};
    use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
    use moosicbox_video_models::{ChannelRef, Video, VideoSource};

    use super::*;
    use crate::in_flight;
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
        assert_eq!(request.headers()[PROTOCOL_HEADER], "2");
    }

    #[test_log::test]
    fn test_packet_header_first_packet() {
        let request_id = 12345_u64;
        let packet_id = 1_u32;
        let last = 0;
        let status = 200_u16;
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());

        let buf = TunnelSender::packet_header(request_id, packet_id, last, status, &headers);
        let offset = buf.len();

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
    fn test_packet_header_subsequent_packet() {
        let request_id = 67890_u64;
        let packet_id = 5_u32;
        let last = PACKET_LAST;
        let status = 200_u16;
        let headers = BTreeMap::new();

        let buf = TunnelSender::packet_header(request_id, packet_id, last, status, &headers);
        let offset = buf.len();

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
    fn test_packet_header_with_empty_headers() {
        let request_id = 1_u64;
        let packet_id = 1_u32;
        let last = 0;
        let status = 404_u16;
        let headers = BTreeMap::new();

        let buf = TunnelSender::packet_header(request_id, packet_id, last, status, &headers);
        let offset = buf.len();

        // Even with empty headers, JSON serialization produces "{}"
        // Verify the headers length is stored
        let headers_len = u32::from_be_bytes(buf[15..19].try_into().unwrap());
        assert_eq!(headers_len, 2); // "{}" = 2 bytes

        // Verify offset accounts for empty headers
        assert!(offset > 19);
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
    fn packets_of_an_aborted_request_are_skipped() {
        let requests = InFlightRequests::default();
        let (aborted, active) = (requests.add(1, "a"), requests.add(2, "b"));
        let queued = |request| Some(Box::new(Queued::at_once(request)));
        let packet = |request_id, request| {
            TunnelResponseMessage::Packet(TunnelResponsePacket {
                request_id,
                packet_id: 1,
                message: Message::Binary(Bytes::from_static(&[1])),
                broadcast: true,
                except_id: None,
                only_id: None,
                class: TrafficClass::Api,
                request,
            })
        };
        aborted.abort.cancel();

        assert_eq!(outgoing(packet(1, queued(aborted)), 1024), None);
        assert!(outgoing(packet(2, queued(active)), 1024).is_some());
        assert!(outgoing(packet(3, None), 1024).is_some());
    }

    #[test_log::test]
    fn a_message_the_tunnel_server_cant_take_is_dropped() {
        assert!(outgoing(ws_event("{\"a\":1}"), 1024).is_some());
        assert_eq!(outgoing(ws_event("{\"a\":1}"), 10), None);
        assert_eq!(outgoing(ws_event("not json"), 1024), None);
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
            request: None,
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
        let (tx, mut rx) = moosicbox_channel_utils::futures_channel::unbounded();
        sender.sender.write().unwrap().replace(tx);
        let _request = sender.in_flight.add(7, "files/media");

        sender.send_bytes(7, 1, vec![]).unwrap();
        sender.send_message(8, 1, "").unwrap();

        assert_eq!(describe(&queued(&mut rx)), vec!["audio:7:1", "api:8:1"]);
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

    /// A request as an older tunnel server sends it, without the query as the
    /// client wrote it.
    fn http_request(
        request_id: u64,
        method: Method,
        path: &str,
        query: Value,
    ) -> TunnelHttpRequest {
        TunnelHttpRequest {
            request_id,
            method,
            path: path.to_string(),
            query,
            query_string: None,
            payload: None,
            body: None,
            headers: None,
            encoding: TunnelEncoding::Binary,
            profile: Some(TUNNEL_MEDIA_PROFILE.to_string()),
        }
    }

    #[test_log::test]
    fn a_query_is_kept_or_escaped_again() {
        let mut request = http_request(
            1,
            Method::Get,
            "search",
            serde_json::json!({"query": "R&B #1 100%+", "limit": 5}),
        );
        assert_eq!(
            query_string(&request).unwrap(),
            "limit=5&query=R%26B+%231+100%25%2B"
        );

        request.query_string = Some("a=1&a=%26&b".to_string());
        assert_eq!(query_string(&request).unwrap(), "a=1&a=%26&b");
    }

    /// Collects what clients are sent.
    #[derive(Debug, Clone, Default)]
    struct Told(Arc<std::sync::Mutex<Vec<(String, Value)>>>);

    #[async_trait]
    impl WebsocketSender for Told {
        async fn send(&self, connection_id: &str, data: &str) -> Result<(), WebsocketSendError> {
            let message = serde_json::from_str(data).unwrap();
            self.0
                .lock()
                .unwrap()
                .push((connection_id.to_string(), message));
            Ok(())
        }

        async fn send_all(&self, _: &str) -> Result<(), WebsocketSendError> {
            Ok(())
        }

        async fn send_all_except(&self, _: &str, _: &str) -> Result<(), WebsocketSendError> {
            Ok(())
        }

        async fn ping(&self) -> Result<(), WebsocketSendError> {
            Ok(())
        }
    }

    #[test_log::test(tokio::test)]
    async fn clients_have_the_current_rights_of_the_tunnels_token() {
        let rights = Arc::new(RwLock::new(ClientRights::default()));
        let (sender, _handle) =
            TunnelSender::with_target(Some(target("wss://one.example.com/ws")), config_db().await);
        let sender = sender.with_rights({
            let rights = rights.clone();
            move |token| {
                assert_eq!(token, "token");
                *rights.read().unwrap()
            }
        });
        let refused = async |rights_now| {
            *rights.write().unwrap() = rights_now;
            let seek = serde_json::json!({
                "type": "SET_SEEK",
                "payload": {
                    "sessionId": 1,
                    "profile": "none",
                    "playbackTarget": {"type": "AUDIO_ZONE", "audioZoneId": 1},
                    "seek": 1,
                },
            });
            let told = Told::default();
            // What it does with it otherwise doesn't matter here
            let _ = sender.ws_request(5, 1, seek, None, told.clone()).await;
            told.0
                .lock()
                .unwrap()
                .iter()
                .any(|(to, message)| to == "5" && message["type"] == "REFUSED")
        };

        let limited = DeviceRights::ListenOnly;
        let full = DeviceRights::Full;
        assert!(!refused(ClientRights::default()).await);
        assert!(
            refused(ClientRights {
                own: limited,
                effective: limited
            })
            .await
        );
        // Without sign-in, anyone may do it
        assert!(
            !refused(ClientRights {
                own: limited,
                effective: full
            })
            .await
        );
    }

    #[test_log::test(tokio::test)]
    async fn a_response_is_cut_into_packets() {
        let (sender, _handle) = TunnelSender::with_target(None, config_db().await);
        let (tx, mut rx) = moosicbox_channel_utils::futures_channel::unbounded();
        sender.sender.write().unwrap().replace(tx);
        let body = (0..300_000_u32)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect::<Vec<_>>();

        sender
            .send(1, 200, BTreeMap::new(), &body, TunnelEncoding::Binary)
            .await
            .unwrap();

        let responses = responses(&mut rx);
        assert_eq!(response(&responses, 1), (200, body));
        assert_eq!(responses.len(), 5);
        assert_eq!(
            responses.iter().map(|x| x.last).collect::<Vec<_>>(),
            [false, false, false, false, true]
        );
        assert_eq!(
            responses[0].headers.as_ref().unwrap()["content-length"],
            "300000"
        );
    }

    /// Sends an endless response, and returns how many bytes of it are queued
    /// while none are sent, and how many more after those are.
    async fn queued_of_an_endless_response(encoding: TunnelEncoding) -> [usize; 2] {
        let (sender, _handle) = TunnelSender::with_target(None, config_db().await);
        let (tx, mut rx) = moosicbox_channel_utils::futures_channel::unbounded();
        sender.sender.write().unwrap().replace(tx);
        let _request = sender.in_flight.add(1, "file");
        let part = Ok::<_, std::io::Error>(Bytes::from(vec![7; 10_000]));
        let stream = futures_util::stream::repeat_with(|| part.as_ref().unwrap().clone()).map(Ok);
        let headers = BTreeMap::new();
        let mut answer =
            Box::pin(sender.send_stream::<std::io::Error>(1, 200, &headers, stream, encoding));

        let mut sizes = [0; 2];
        for size in &mut sizes {
            // It gets nowhere for as long as nothing is sent
            timeout(Duration::from_millis(200), &mut answer)
                .await
                .unwrap_err();
            *size = queued(&mut rx).iter().map(TunnelResponseMessage::len).sum();
        }
        sizes
    }

    #[test_log::test(tokio::test)]
    async fn a_large_response_waits_for_its_earlier_packets_to_be_sent() {
        let window = in_flight::WINDOW as usize;
        for encoding in [
            TunnelEncoding::Binary,
            #[cfg(feature = "base64")]
            TunnelEncoding::Base64,
        ] {
            for size in queued_of_an_endless_response(encoding).await {
                assert!(
                    (window / 2..=window).contains(&size),
                    "{encoding:?}: {size}"
                );
            }
        }
    }

    #[test_log::test(tokio::test)]
    async fn an_error_doesnt_tell_the_query() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // The first answer is cut off, and then nobody listens any more
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0; 1024];
            assert_ne!(std::io::Read::read(&mut socket, &mut request).unwrap(), 0);
            std::io::Write::write_all(
                &mut socket,
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhalf",
            )
            .unwrap();
        });
        let (sender, _handle) = TunnelSender::with_target(None, config_db().await);
        let (tx, _rx) = moosicbox_channel_utils::futures_channel::unbounded();
        sender.sender.write().unwrap().replace(tx);

        for expected in ["cut short", "Connect"] {
            let query = serde_json::json!({"magicToken": "secret"});
            let request = http_request(1, Method::Get, "auth/magic-token", query);
            let error = sender.tunnel_request(port, request).await.unwrap_err();

            let error = format!("{error:?} {error}");
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("secret"), "{error}");
        }
        server.join().unwrap();
    }

    #[test_log::test(tokio::test)]
    async fn a_response_that_fails_halfway_ends_as_aborted() {
        let (sender, _handle) = TunnelSender::with_target(None, config_db().await);
        let (tx, mut rx) = moosicbox_channel_utils::futures_channel::unbounded();
        sender.sender.write().unwrap().replace(tx);
        let request = sender.in_flight.add(1, "file");
        let stream = futures_util::stream::iter([
            Ok(Bytes::from(vec![7; 100_000])),
            Err(std::io::Error::other("the disk is gone")),
        ]);

        let err = sender
            .send_stream(1, 200, &BTreeMap::new(), stream, TunnelEncoding::Binary)
            .await
            .unwrap_err();
        sender
            .send_error(1, TunnelEncoding::Binary, &request, error_answer(&err))
            .await
            .unwrap();

        let responses = responses(&mut rx);
        assert_eq!(responses[0].status, Some(200));
        let end = responses.last().unwrap();
        assert!(end.aborted);
        assert_eq!(end.packet_id, u32::try_from(responses.len()).unwrap());
        assert!(responses.iter().all(|response| !response.last));
    }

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
            sender.tunnel_request(8080, http_request(request_id, Method::Get, path, query))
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
        // The client hears of it too
        let (status, body) = response(&responses, 4);
        assert_eq!(status, 400);
        assert!(String::from_utf8(body).unwrap().contains("Nowhere"));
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
                http_request(
                    1,
                    Method::Post,
                    "files/media/prefetch",
                    serde_json::json!({"type": "VIDEO", "id": "v1", "source": "Youtube"}),
                ),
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
