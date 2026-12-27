//! The app's state against a real server on this computer.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{SinkExt as _, StreamExt as _};
use moosicbox_app_state::{AppState, ConnectionConfig};
use moosicbox_auth_models::{DeviceRights, RIGHTS_PATH, Rights};
use moosicbox_session::models::{ApiUpdateSession, UpdateSession};
use moosicbox_ws::models::{
    InboundPayload, OutboundPayload, Refused, RefusedPayload, SessionUpdatedPayload,
    UpdateSessionPayload,
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

type Socket = WebSocketStream<TcpStream>;

async fn soon<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("timed out")
}

/// Accepts the next `WebSocket`. Other requests meanwhile are noted in `requests`, and
/// find nothing.
async fn accept(listener: &TcpListener, requests: &mut Vec<String>) -> Socket {
    accept_with_rights(listener, requests, None).await
}

/// Like [`accept`], with an answer to what the device may do.
async fn accept_with_rights(
    listener: &TcpListener,
    requests: &mut Vec<String>,
    rights: Option<DeviceRights>,
) -> Socket {
    loop {
        let (mut stream, _) = soon(listener.accept()).await.unwrap();
        let mut head = [0; 256];
        let length = stream.peek(&mut head).await.unwrap();
        let head = String::from_utf8_lossy(&head[..length]).to_string();
        let path = head.split([' ', '?']).nth(1).unwrap_or_default();
        if path == "/ws" {
            return tokio_tungstenite::accept_async(stream).await.unwrap();
        }
        requests.push(path.to_string());
        let _ = stream.read(&mut [0; 4096]).await;
        let (status, body) = match rights.filter(|_| path == RIGHTS_PATH) {
            Some(rights) => ("200 OK", serde_json::to_string(&Rights { rights }).unwrap()),
            None => ("404 Not Found", String::new()),
        };
        let answer = format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(answer.as_bytes()).await;
    }
}

async fn receive(socket: &mut Socket) -> InboundPayload {
    loop {
        if let Message::Text(text) = soon(socket.next()).await.unwrap().unwrap() {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

async fn connect(state: &AppState, listener: &TcpListener) {
    let url = format!("http://{}", listener.local_addr().unwrap());
    let config = ConnectionConfig::new(url, "master", "test").unwrap();
    state.activate_connection(config).await.unwrap();
}

fn update(set: impl FnOnce(&mut UpdateSession)) -> InboundPayload {
    let mut payload = UpdateSession {
        session_id: 1,
        profile: "master".to_string(),
        ..UpdateSession::default()
    };
    set(&mut payload);
    InboundPayload::UpdateSession(UpdateSessionPayload { payload })
}

#[test_log::test(tokio::test(flavor = "multi_thread"))]
async fn commands_made_while_the_server_restarts_arrive_and_the_state_is_loaded_again() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let state = AppState::new();
    connect(&state, &listener).await;
    let mut socket = accept(&listener, &mut vec![]).await;
    assert!(matches!(
        receive(&mut socket).await,
        InboundPayload::GetConnectionId(_)
    ));

    drop((socket, listener));
    // Until the app noticed
    tokio::time::sleep(Duration::from_millis(100)).await;
    for step in 1..=10 {
        let message = update(|x| x.volume = Some(f64::from(step) / 10.0));
        state.queue_ws_message(message, true).await.unwrap();
    }
    let message = update(|x| x.playing = Some(false));
    state.queue_ws_message(message, true).await.unwrap();

    let listener = TcpListener::bind(address).await.unwrap();
    let mut socket = accept(&listener, &mut vec![]).await;
    let mut updates = vec![];
    // Its answer has the sessions, with what the commands did
    while let InboundPayload::UpdateSession(update) = receive(&mut socket).await {
        updates.push((update.payload.volume, update.payload.playing));
    }
    assert_eq!(updates, [(Some(1.0), None), (None, Some(false))]);

    let mut requests = vec![];
    let _ = tokio::time::timeout(Duration::from_secs(1), accept(&listener, &mut requests)).await;
    assert!(
        requests.iter().any(|path| path.starts_with("/audio-zone")),
        "the zones weren't loaded again: {requests:?}"
    );
}

#[test_log::test(tokio::test(flavor = "multi_thread", worker_threads = 4))]
async fn updates_of_the_server_are_applied_in_the_order_they_came() {
    const UPDATES: u16 = 200;

    let applied = Arc::new(Mutex::new(vec![]));
    let state = AppState::new().with_on_before_handle_playback_update_listener({
        let applied = applied.clone();
        move |update| {
            let applied = applied.clone();
            async move {
                let position = update.position.unwrap();
                // The earlier, the longer
                tokio::time::sleep(Duration::from_micros(u64::from(UPDATES - position))).await;
                applied.lock().unwrap().push(position);
            }
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    connect(&state, &listener).await;
    let mut socket = accept(&listener, &mut vec![]).await;

    for position in 0..UPDATES {
        let update = OutboundPayload::SessionUpdated(SessionUpdatedPayload {
            payload: ApiUpdateSession {
                session_id: 1,
                profile: "master".to_string(),
                position: Some(position),
                ..ApiUpdateSession::default()
            },
        });
        let text = serde_json::to_string(&update).unwrap();
        socket.send(Message::text(text)).await.unwrap();
    }

    soon(async {
        while applied.lock().unwrap().len() < usize::from(UPDATES) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(*applied.lock().unwrap(), (0..UPDATES).collect::<Vec<_>>());
}

#[test_log::test(tokio::test(flavor = "multi_thread"))]
async fn a_device_keeps_to_its_rights_and_learns_of_new_ones_when_it_connects() {
    let told = Arc::new(Mutex::new(vec![]));
    let state = AppState::new().with_on_rights_updated_listener({
        let told = told.clone();
        move |rights| {
            told.lock().unwrap().push(rights);
            async {}
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    connect(&state, &listener).await;

    let mut requests = vec![];
    for rights in [DeviceRights::ListenOnly, DeviceRights::Player] {
        // The server ends the connection of a device whose rights change
        let socket = accept_with_rights(&listener, &mut requests, Some(rights)).await;
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            accept_with_rights(&listener, &mut requests, Some(rights)),
        )
        .await;
        assert_eq!(state.rights(), rights);
        assert!(state.server_has_rights());
        assert_eq!(told.lock().unwrap().last(), Some(&rights));

        let sent = state
            .queue_ws_message(update(|x| x.playing = Some(true)), false)
            .await;
        assert_eq!(sent.is_ok(), rights == DeviceRights::Player);
        if rights == DeviceRights::ListenOnly {
            assert!(
                !requests.iter().any(|path| path.contains("register")),
                "it offered its outputs: {requests:?}"
            );
        }
        drop(socket);
    }

    // A server that refuses something knows better
    let mut socket = accept_with_rights(&listener, &mut requests, None).await;
    let refused = OutboundPayload::Refused(RefusedPayload {
        payload: Refused {
            message_type: "UPDATE_SESSION".to_string(),
            rights: DeviceRights::ListenOnly,
            required_rights: DeviceRights::Player,
            message: "no".to_string(),
        },
    });
    let _ = tokio::time::timeout(Duration::from_secs(1), accept(&listener, &mut requests)).await;
    assert_eq!(state.rights(), DeviceRights::Full);
    let refused = serde_json::to_string(&refused).unwrap();
    socket.send(Message::text(refused)).await.unwrap();
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        accept_with_rights(&listener, &mut requests, Some(DeviceRights::ListenOnly)),
    )
    .await;
    assert_eq!(state.rights(), DeviceRights::ListenOnly);
    drop(socket);

    // As for a server from before there were rights
    let _socket = accept(&listener, &mut requests).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), accept(&listener, &mut requests)).await;
    assert_eq!(state.rights(), DeviceRights::Full);
    assert!(!state.server_has_rights());
}
