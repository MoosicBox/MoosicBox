//! WebSocket connection handler implementation.
//!
//! This module provides the main WebSocket message handling loop including heartbeat monitoring,
//! message processing, and graceful connection cleanup.

use std::{cell::Cell, future::poll_fn, task::Poll, time::Duration};

use actix_web::{
    HttpRequest, HttpResponse,
    http::header::{HeaderName, HeaderValue},
    web,
};
use actix_ws::{AggregatedMessage, CloseCode, CloseReason};
use futures_util::{
    StreamExt as _,
    future::{Either, join, select},
};
use moosicbox_auth_models::DeviceRights;
use switchy_async::{pin, sync::mpsc, time::interval};

use crate::ws::{ConnId, server::WsServerHandle};

/// How often heartbeat pings are sent to WebSocket clients.
///
/// The server sends a ping every 5 seconds to verify the connection is still alive.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// How long to wait for a client response before timing out the connection.
///
/// If no pong or message is received within 10 seconds, the connection is considered dead.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

/// The largest message a client may send, whether in one frame or several.
///
/// The library's default for a frame, 64 KiB, is reached by a queue of some
/// 130 tracks. The tunnel server allows the same.
const MAX_MESSAGE_SIZE: usize = 8 * 1024 * 1024;

/// How many bytes of a client's messages may wait for those before them. More are only read
/// when some of that is done.
const MAX_WAITING: usize = 2 * MAX_MESSAGE_SIZE;

/// Tells the app that this server answers pings while it's busy with a command, so that
/// silence means a dead connection (`moosicbox_app_ws` looks for it).
const PROMPT_HEADER: HeaderName = HeaderName::from_static("moosicbox-prompt-pongs");

/// Turns `request` into a WebSocket for [`handle_ws`].
///
/// # Errors
///
/// * If `request` isn't for a WebSocket
pub fn upgrade(
    request: &HttpRequest,
    body: web::Payload,
) -> Result<(HttpResponse, actix_ws::Session, actix_ws::MessageStream), actix_web::Error> {
    let (mut response, session, messages) = actix_ws::handle(request, body)?;
    response
        .headers_mut()
        .insert(PROMPT_HEADER, HeaderValue::from_static("1"));
    Ok((response, session, messages))
}

/// Handles a WebSocket connection for a single client.
///
/// This function manages the full lifecycle of a WebSocket connection including:
/// * Registering the connection with the WebSocket server
/// * Processing incoming messages (text, binary, ping/pong)
/// * Sending outgoing messages from the server
/// * Monitoring connection health via heartbeat mechanism
/// * Gracefully closing the connection on timeout or client disconnect, or once `is_allowed`
///   says that the client may not use the server anymore, such as a signed-out device, or not
///   with the same `rights`
///
/// The client's messages are processed in order beside all the rest: one can take as long as
/// a slow `UPnP` renderer does, and pings are answered meanwhile.
///
/// The function runs until the client disconnects or times out, and what it sent is
/// processed, then performs cleanup.
#[cfg_attr(feature = "profiling", profiling::function)]
#[allow(clippy::future_not_send)]
pub async fn handle_ws(
    ws_server: WsServerHandle,
    profile: String,
    rights: DeviceRights,
    mut session: actix_ws::Session,
    msg_stream: actix_ws::MessageStream,
    is_allowed: impl Fn() -> bool,
) {
    log::debug!("connected");

    let mut msg_stream = msg_stream
        .max_frame_size(MAX_MESSAGE_SIZE)
        .aggregate_continuations()
        .max_continuation_size(MAX_MESSAGE_SIZE);

    let mut last_heartbeat = switchy_time::instant_now();
    let mut interval = interval(HEARTBEAT_INTERVAL);

    let (conn_tx, mut conn_rx) = mpsc::unbounded();

    let (message_tx, mut message_rx) = mpsc::unbounded::<String>();
    let waiting = &Cell::new(0);
    let is_allowed = &is_allowed;

    let process = async {
        // This waits for what other clients have the server do as well
        let conn_id = ws_server.connect(profile, rights, conn_tx).await;
        let mut name = None;
        while let Ok(text) = message_rx.recv_async().await {
            // It may have waited since before the client was signed out
            if is_allowed() {
                process_text_msg(&ws_server, &text, conn_id, &mut name).await;
            }
            waiting.set(waiting.get() - weight(&text));
        }
        ws_server.disconnect(conn_id).await;
    };
    let accept = move |text: String| {
        waiting.set(waiting.get() + weight(&text));
        // What receives it ends only once this is dropped
        let _ = message_tx.send(text);
    };

    let connection = async move {
        let close_reason = loop {
            #[cfg(feature = "profiling")]
            profiling::function_scope!("loop");

            // most of the futures we process need to be stack-pinned to work with select()

            let tick = interval.tick();
            pin!(tick);

            let msg_rx = conn_rx.recv_async();
            pin!(msg_rx);

            let next = poll_fn(|cx| {
                if waiting.get() > MAX_WAITING {
                    Poll::Pending
                } else {
                    msg_stream.poll_next_unpin(cx)
                }
            });
            // TODO: nested select is pretty gross for readability on the match
            let messages = select(next, msg_rx);
            pin!(messages);

            let next = select(messages, tick).await;
            // Before anything of it is done or told, and with each tick at the latest
            if !is_allowed() {
                log::info!("client isn't signed in with the same rights anymore; disconnecting");
                break Some(CloseReason::from(CloseCode::Policy));
            }

            match next {
                // commands & messages received from client
                Either::Left((Either::Left((Some(Ok(msg)), _)), _)) => {
                    // Whatever it is, the client is still there
                    last_heartbeat = switchy_time::instant_now();

                    match msg {
                        AggregatedMessage::Ping(bytes) => {
                            if session.pong(&bytes).await.is_err() {
                                break None;
                            }
                        }

                        AggregatedMessage::Pong(_) => {}

                        AggregatedMessage::Text(text) => {
                            accept(text.to_string());
                        }

                        AggregatedMessage::Binary(bytes) => {
                            binary_text(&bytes).into_iter().for_each(&accept);
                        }

                        AggregatedMessage::Close(reason) => break reason,
                    }
                }

                // client WebSocket stream error
                Either::Left((Either::Left((Some(Err(err)), _)), _)) => {
                    log_client_error(&err);
                    break None;
                }

                // client WebSocket stream ended
                Either::Left((Either::Left((None, _)), _)) => break None,

                // ws messages received from other room participants
                Either::Left((Either::Right((Ok(ws_msg), _)), _)) => {
                    if let Err(err) = session.text(ws_msg).await {
                        log::error!("Failed to send text message: {err:?}");
                    }
                }

                // all connection's message senders were dropped: the ws server
                // stopped, as when the server shuts down, so close the connection
                Either::Left((Either::Right((Err(_), _)), _)) => {
                    log::debug!("ws server stopped; closing connection");
                    break None;
                }

                // heartbeat internal tick
                Either::Right((_inst, _)) => {
                    // Nothing is read from it now, so it can't show that it's alive
                    if waiting.get() > MAX_WAITING {
                        last_heartbeat = switchy_time::instant_now();
                    }

                    // if no heartbeat ping/pong received recently, close the connection
                    if switchy_time::instant_now().duration_since(last_heartbeat) > CLIENT_TIMEOUT {
                        log::info!(
                            "client has not sent heartbeat in over {CLIENT_TIMEOUT:?}; disconnecting"
                        );
                        break None;
                    }

                    // send heartbeat ping
                    let _ = session.ping(b"").await;
                }
            }
        };

        // attempt to close connection gracefully
        let _ = session.close(close_reason).await;
    };

    // In this order the client is read from again as soon as something is done
    join(process, connection).await;
}

/// The text of a binary message, if that's what it is.
fn binary_text(bytes: &[u8]) -> Option<String> {
    std::str::from_utf8(bytes)
        .inspect_err(|e| log::warn!("unexpected binary message: {e:?}"))
        .ok()
        .map(ToString::to_string)
}

/// Logs why the client's messages can't be read.
fn log_client_error(error: &actix_ws::ProtocolError) {
    // A client going away without closing, as a startup probe
    // does, is routine; anything else is a real protocol error
    if matches!(error, actix_ws::ProtocolError::Io(_)) {
        log::debug!("client connection dropped: {error}");
    } else {
        log::error!("{error}");
    }
}

/// What a message that waits takes, even if it's empty.
const fn weight(text: &str) -> usize {
    size_of::<String>() + text.len()
}

/// Processes a text message received from a WebSocket client.
///
/// This function trims the message, optionally prefixes it with the client's name if set,
/// and forwards it to the WebSocket server for processing and potential broadcast.
async fn process_text_msg(
    ws_server: &WsServerHandle,
    text: &str,
    conn: ConnId,
    name: &mut Option<String>,
) {
    // strip leading and trailing whitespace (spaces, newlines, etc.)
    let msg = text.trim();

    // prefix message with our name, if assigned
    let msg = name
        .as_mut()
        .map_or_else(|| msg.to_owned(), |name| format!("{name}: {msg}"));

    ws_server.send_message(conn, msg).await;
}

#[cfg(all(test, feature = "sqlite-sqlx", not(feature = "simulator")))]
mod tests {
    use std::{
        net::SocketAddr,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use actix_web::{App, HttpServer};
    use futures_util::SinkExt as _;
    use switchy_database::{Database, config::ConfigDatabase};
    use tokio::net::TcpStream;
    use tokio_tungstenite::{
        MaybeTlsStream, WebSocketStream,
        tungstenite::{Message, protocol::frame::coding::CloseCode as ClientCloseCode},
    };

    use super::*;
    use crate::ws::server::WsServer;

    type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

    async fn soon<F: Future>(future: F) -> F::Output {
        tokio::time::timeout(Duration::from_secs(10), future)
            .await
            .expect("timed out")
    }

    async fn ws_server() -> (WsServer, WsServerHandle) {
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let database: ConfigDatabase = Arc::new(database as Box<dyn Database>).into();
        WsServer::new(database)
    }

    /// Starts an HTTP server that passes everything on to `handle` while `allowed`.
    fn serve(handle: WsServerHandle, allowed: Arc<AtomicBool>) -> SocketAddr {
        let server = HttpServer::new(move || {
            let handle = handle.clone();
            let allowed = allowed.clone();
            App::new().route(
                "/ws",
                web::get().to(move |request: HttpRequest, body: web::Payload| {
                    let handle = handle.clone();
                    let allowed = allowed.clone();
                    async move {
                        let (response, session, messages) = upgrade(&request, body)?;
                        let profile = "test".to_string();
                        let is_allowed = move || allowed.load(Ordering::SeqCst);
                        actix_web::rt::spawn(handle_ws(
                            handle,
                            profile,
                            DeviceRights::Full,
                            session,
                            messages,
                            is_allowed,
                        ));
                        Ok::<_, actix_web::Error>(response)
                    }
                }),
            )
        })
        .workers(1)
        .bind("127.0.0.1:0")
        .unwrap();
        let address = server.addrs()[0];
        actix_web::rt::spawn(server.run());
        address
    }

    /// A client of a server that passes everything on to `handle`.
    async fn connect(handle: WsServerHandle) -> Client {
        connect_while(handle, Arc::new(AtomicBool::new(true))).await
    }

    /// A client that may use the server while `allowed`.
    async fn connect_while(handle: WsServerHandle, allowed: Arc<AtomicBool>) -> Client {
        let address = serve(handle, allowed);
        let (client, response) = tokio_tungstenite::connect_async(format!("ws://{address}/ws"))
            .await
            .unwrap();
        assert!(response.headers().contains_key("moosicbox-prompt-pongs"));
        client
    }

    /// Whether the server answers a ping.
    async fn answers(client: &mut Client) -> bool {
        client.send(Message::Ping("ping".into())).await.unwrap();
        soon(async {
            while let Some(Ok(message)) = client.next().await {
                if matches!(message, Message::Pong(payload) if payload == "ping") {
                    return true;
                }
            }
            false
        })
        .await
    }

    #[test_log::test(actix_web::test)]
    async fn a_queue_of_5000_tracks_is_taken() {
        let (ws_server, handle) = ws_server().await;
        actix_web::rt::spawn(ws_server.run());
        let mut client = connect(handle).await;

        // As large as an update with such a queue, but it needs no database
        let queue = "x".repeat(5000 * 500);
        let message = format!(r#"{{"type":"PING","queue":"{queue}"}}"#);
        client.send(Message::text(message)).await.unwrap();
        assert!(answers(&mut client).await, "the server hung up");
    }

    #[test_log::test(actix_web::test)]
    async fn pings_are_answered_while_the_server_is_busy() {
        let (ws_server, handle) = ws_server().await;
        let mut client = connect(handle).await;
        // The server does something only while this is polled
        let run = ws_server.run();
        pin!(run);

        // First its connection has to wait, then its message
        for _ in 0..2 {
            assert!(answers(&mut client).await);
            let text = r#"{"type":"GET_CONNECTION_ID"}"#;
            client.send(Message::text(text)).await.unwrap();
            assert!(answers(&mut client).await);

            let told = soon(select(run.as_mut(), Box::pin(next_text(&mut client)))).await;
            let Either::Right((told, _)) = told else {
                panic!("the server stopped");
            };
            assert!(told.contains("CONNECTION_ID"), "{told}");
        }
    }

    #[test_log::test(actix_web::test)]
    async fn a_client_that_is_signed_out_is_hung_up_on() {
        let (ws_server, handle) = ws_server().await;
        actix_web::rt::spawn(ws_server.run());
        // One asks for something afterwards, the other only listens
        for asks in [true, false] {
            let allowed = Arc::new(AtomicBool::new(true));
            let mut client = connect_while(handle.clone(), allowed.clone()).await;
            assert!(answers(&mut client).await);

            allowed.store(false, Ordering::SeqCst);
            if asks {
                let text = r#"{"type":"GET_CONNECTION_ID"}"#;
                client.send(Message::text(text)).await.unwrap();
            }
            let closed = soon(async {
                while let Some(Ok(message)) = client.next().await {
                    match message {
                        Message::Close(reason) => return reason,
                        Message::Text(text) => assert!(!asks, "it was told {text}"),
                        _ => {}
                    }
                }
                None
            })
            .await;
            assert_eq!(closed.map(|x| x.code), Some(ClientCloseCode::Policy));
        }
    }

    async fn next_text(client: &mut Client) -> String {
        while let Some(Ok(message)) = client.next().await {
            if let Message::Text(text) = message {
                return text.to_string();
            }
        }
        String::new()
    }
}
