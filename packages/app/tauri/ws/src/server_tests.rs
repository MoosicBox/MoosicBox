//! The client against a real server on this computer, which drops, stalls and restarts.

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use pretty_assertions::assert_eq;
use switchy_async::sync::mpsc::{Receiver, unbounded};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{
    WebSocketStream, accept_async_with_config, accept_hdr_async_with_config,
    tungstenite::{
        handshake::server::{Request, Response},
        http::HeaderValue,
        protocol::WebSocketConfig,
    },
};

use super::*;

/// Fast enough for a test.
const TIMING: Timing = Timing {
    connect: Duration::from_secs(2),
    ping: Duration::from_millis(100),
    silence: Duration::from_millis(600),
    answer: Duration::from_millis(200),
    busy: Duration::from_secs(5),
    check: Duration::from_millis(20),
    settled: Duration::from_millis(50),
};

type Socket = WebSocketStream<TcpStream>;

/// A running client.
struct App {
    handle: WsHandle,
    messages: Receiver<WsMessage>,
    connects: Arc<AtomicU32>,
    reconnects: Arc<AtomicU32>,
    task: tokio::task::JoinHandle<Result<(), ConnectWsError>>,
}

impl App {
    fn start(url: String, timing: Timing) -> Self {
        let (mut client, handle) = WsClient::new(url);
        client.timing = timing;
        let (tx, messages) = unbounded();
        let connects = Arc::new(AtomicU32::new(0));
        let reconnects = Arc::new(AtomicU32::new(0));
        let task = tokio::spawn({
            let (connects, reconnects) = (connects.clone(), reconnects.clone());
            async move {
                client
                    .start_with_lifecycle(
                        None,
                        None,
                        "master".to_string(),
                        move || {
                            connects.fetch_add(1, Ordering::SeqCst);
                        },
                        move |_| {
                            reconnects.fetch_add(1, Ordering::SeqCst);
                        },
                        tx,
                    )
                    .await
            }
        });
        Self {
            handle,
            messages,
            connects,
            reconnects,
            task,
        }
    }

    fn send(&self, text: &str) {
        self.handle.queue(OutgoingMessage::new(text)).unwrap();
    }

    fn connects(&self) -> u32 {
        self.connects.load(Ordering::SeqCst)
    }

    async fn receive(&mut self) -> String {
        loop {
            if let WsMessage::TextMessage(text) = soon(self.messages.recv_async()).await.unwrap() {
                return text;
            }
        }
    }
}

async fn soon<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

async fn listen() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/ws", listener.local_addr().unwrap());
    (listener, url)
}

/// The limits of a server that takes messages up to `size`.
fn limits(size: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(size))
        .max_frame_size(Some(size))
}

/// Accepts a connection as the real server does.
async fn accept(listener: &TcpListener) -> Socket {
    let (stream, _) = soon(listener.accept()).await.unwrap();
    #[allow(clippy::result_large_err, clippy::unnecessary_wraps)]
    let prompt = |_: &Request, mut response: Response| {
        response
            .headers_mut()
            .insert("moosicbox-prompt-pongs", HeaderValue::from_static("1"));
        Ok(response)
    };
    soon(accept_hdr_async_with_config(
        stream,
        prompt,
        Some(limits(MAX_MESSAGE_SIZE)),
    ))
    .await
    .unwrap()
}

/// Accepts a connection as a server from before the app had an [`Outbox`] does.
async fn accept_as_older(listener: &TcpListener) -> Socket {
    let (stream, _) = soon(listener.accept()).await.unwrap();
    soon(accept_async_with_config(stream, Some(limits(64 * 1024))))
        .await
        .unwrap()
}

/// The next text on `socket`, which answers pings meanwhile.
async fn receive(socket: &mut Socket) -> String {
    loop {
        if let Message::Text(text) = soon(socket.next()).await.unwrap().unwrap() {
            return text.to_string();
        }
    }
}

/// Goes on answering pings until the client leaves.
fn keep_alive(mut socket: Socket) {
    tokio::spawn(async move { while matches!(socket.next().await, Some(Ok(_))) {} });
}

#[test_log::test(tokio::test)]
async fn messages_made_while_the_server_restarts_arrive_in_order() {
    let (listener, url) = listen().await;
    let address = listener.local_addr().unwrap();
    let app = App::start(url, TIMING);
    let mut socket = accept(&listener).await;
    app.send("1");
    assert_eq!(receive(&mut socket).await, "1");
    // Until its confirmation arrived
    soon(async {
        while !app.handle.outbox.is_empty() {
            let _ = tokio::time::timeout(Duration::from_millis(10), socket.next()).await;
        }
    })
    .await;

    drop((socket, listener));
    soon(async {
        while app.reconnects.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    for text in ["2", "3", "4"] {
        app.send(text);
    }

    let listener = TcpListener::bind(address).await.unwrap();
    let mut socket = accept(&listener).await;
    for text in ["2", "3", "4"] {
        assert_eq!(receive(&mut socket).await, text);
    }
}

#[test_log::test(tokio::test)]
async fn a_server_that_stalls_is_left_and_gets_its_messages_again() {
    let (listener, url) = listen().await;
    let app = App::start(url, TIMING);
    // Open, but nobody reads or answers
    let stalled = accept(&listener).await;
    let started = Moment::now();
    app.send("pause");

    let mut socket = accept(&listener).await;
    assert!(started.elapsed() >= Duration::from_millis(500));
    assert_eq!(receive(&mut socket).await, "pause");
    assert_eq!(app.connects(), 2);
    drop(stalled);
}

#[test_log::test(tokio::test)]
async fn a_quiet_server_that_answers_is_kept() {
    let (listener, url) = listen().await;
    // Long enough that a machine that stalls isn't taken for a server that does
    let silence = Duration::from_secs(2);
    let app = App::start(url, Timing { silence, ..TIMING });
    keep_alive(accept(&listener).await);

    tokio::time::sleep(silence * 2).await;
    assert_eq!(app.connects(), 1);
}

#[test_log::test(tokio::test)]
async fn an_older_server_that_is_slow_with_a_command_is_waited_for() {
    let (listener, url) = listen().await;
    let app = App::start(url, TIMING);
    let mut socket = accept_as_older(&listener).await;
    app.send("play");
    assert_eq!(receive(&mut socket).await, "play");

    // It answers nothing until it's done
    tokio::time::sleep(TIMING.silence * 3).await;
    let next = tokio::time::timeout(Duration::from_secs(1), receive(&mut socket)).await;
    assert!(next.is_err(), "sent again: {next:?}");
    assert!(app.handle.outbox.is_empty(), "not confirmed");
    assert_eq!(app.connects(), 1);
}

#[test_log::test(tokio::test)]
async fn a_message_an_older_server_hangs_up_on_is_given_up_and_those_behind_it_arrive() {
    let (listener, url) = listen().await;
    let app = App::start(url, TIMING);
    app.send(&"x".repeat(100 * 1024));
    app.send("pause");

    let mut connections = 0;
    let arrived = loop {
        let mut socket = accept_as_older(&listener).await;
        connections += 1;
        let message = soon(async {
            while let Some(Ok(message)) = socket.next().await {
                if message.is_text() {
                    return Some(message);
                }
            }
            None
        })
        .await;
        if let Some(message) = message {
            break message;
        }
    };
    assert_eq!(arrived, Message::text("pause"));
    assert_eq!(connections, 3);
}

#[test_log::test(tokio::test)]
async fn a_connection_that_outlived_sleep_is_kept() {
    let (listener, url) = listen().await;
    let (mut client, _handle) = WsClient::new(url.clone());
    client.timing = Timing {
        answer: Duration::from_secs(5),
        silence: Duration::from_secs(5),
        ..TIMING
    };
    let (connection, socket) = tokio::join!(client.connect(&url), accept(&listener));
    let connection = connection.unwrap();
    keep_alive(socket);
    let minute = Duration::from_mins(1);
    connection.last_seen.forget(minute);
    let last_seen = connection.last_seen.clone();
    let surroundings = Surroundings::new(Some(connection.server)).slept(minute);

    let (tx, _rx) = unbounded();
    let running = client.run_connection(connection, surroundings, &tx);
    let ended = tokio::time::timeout(Duration::from_secs(1), running).await;
    assert!(ended.is_err(), "it was replaced: {ended:?}");
    assert!(last_seen.elapsed() < minute, "it wasn't asked");
}

#[test_log::test(tokio::test)]
async fn a_change_of_network_replaces_a_dead_connection_quickly() {
    let (client, _handle) = WsClient::new(String::new());
    let client = WsClient {
        timing: Timing {
            silence: Duration::from_mins(1),
            ..TIMING
        },
        ..client
    };
    let (listener, url) = listen().await;
    let (connection, stalled) = tokio::join!(client.connect(&url), accept(&listener));
    let connection = connection.unwrap();
    // As if it came from a network that is gone
    let before = Surroundings::new(None).with_server(connection.server);

    let started = Moment::now();
    soon(client.watch(&connection.last_seen, before, true)).await;
    assert!(started.elapsed() >= TIMING.answer);
    drop(stalled);
}

#[test_log::test(tokio::test)]
async fn a_queue_of_5000_tracks_passes_both_ways() {
    let (listener, url) = listen().await;
    let mut app = App::start(url, TIMING);
    let mut socket = accept(&listener).await;
    let queue = format!("[{}]", vec!["x".repeat(500); 5000].join(","));

    app.send(&queue);
    assert_eq!(receive(&mut socket).await, queue);
    soon(socket.send(Message::text(queue.clone())))
        .await
        .unwrap();
    keep_alive(socket);
    assert_eq!(app.receive().await, queue);
    assert_eq!(app.connects(), 1);
}

#[test_log::test(tokio::test)]
async fn messages_over_the_limit_are_an_error_and_no_loop() {
    let (listener, url) = listen().await;
    let app = App::start(url, TIMING);
    let mut socket = accept(&listener).await;

    let result = app.handle.send(&"x".repeat(MAX_MESSAGE_SIZE + 1)).await;
    assert!(matches!(result, Err(WebsocketSendError::TooLarge(_))));
    app.send("still here");
    assert_eq!(receive(&mut socket).await, "still here");

    let _ = soon(socket.send(Message::text(
        "x".repeat(connection::MAX_INCOMING_MESSAGE_SIZE + 1),
    )))
    .await;
    assert!(matches!(
        soon(app.task).await.unwrap(),
        Err(ConnectWsError::MessageTooLarge(_))
    ));
    assert_eq!(app.connects.load(Ordering::SeqCst), 1);
}

#[test_log::test(tokio::test)]
async fn a_server_that_hangs_up_at_once_is_not_hammered() {
    let (listener, url) = listen().await;
    let app = App::start(
        url,
        Timing {
            settled: Duration::from_secs(5),
            ..TIMING
        },
    );
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            drop(accept(&listener).await);
        }
    })
    .await;
    assert!((2..=4).contains(&app.connects()), "{}", app.connects());
}
