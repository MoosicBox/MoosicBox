//! Connecting to a server without the connection's profile asks for one,
//! and choosing one reconnects with it. SQLite state is memory-only.
#![cfg(feature = "bmux")]

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use hyperchad::{
    app::AppBuilder,
    renderer::{Content, View},
    renderer_bmux::{
        actions::{RequestBody, RequestEffect, Source},
        renderer::{HostRequest, HostResponse},
    },
    transformer::{
        Container, Element,
        models::{Selector, SwapStrategy},
    },
};
use moosicbox_app_models::{Connection, ConnectionStatus};

/// A server with the profiles in `profiles`, which creates profiles when
/// asked and answers nothing else.
struct ProfileServer {
    endpoint: String,
    profiles: Arc<Mutex<Vec<String>>>,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl ProfileServer {
    fn start(profiles: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let profiles = Arc::new(Mutex::new(
            profiles.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = thread::spawn({
            let profiles = Arc::clone(&profiles);
            let requests = Arc::clone(&requests);
            let stop = Arc::clone(&stop);
            move || {
                while !stop.load(Ordering::Acquire) {
                    let Ok((mut socket, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut buffer = [0; 16384];
                    let Ok(count) = socket.read(&mut buffer) else {
                        continue;
                    };
                    let request = String::from_utf8_lossy(&buffer[..count]).into_owned();
                    let line = request.lines().next().unwrap_or_default().to_string();
                    requests.lock().unwrap().push(line.clone());

                    let (status, body) = if line.starts_with("GET /config/profiles") {
                        let names = profiles.lock().unwrap().clone();
                        let body = names
                            .iter()
                            .enumerate()
                            .map(|(id, name)| format!(r#"{{"id":{id},"name":"{name}"}}"#))
                            .collect::<Vec<_>>()
                            .join(",");
                        ("200 OK", format!("[{body}]"))
                    } else if let Some(name) = line
                        .strip_prefix("POST /config/profiles?name=")
                        .and_then(|rest| rest.split([' ', '&']).next())
                    {
                        profiles.lock().unwrap().push(name.to_string());
                        ("200 OK", format!(r#"{{"id":9,"name":"{name}"}}"#))
                    } else {
                        ("404 Not Found", String::new())
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes());
                }
            }
        });

        Self {
            endpoint,
            profiles,
            requests,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for ProfileServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap();
    }
}

fn content_view(content: Option<Content>) -> View {
    match content.unwrap() {
        Content::View(view) => *view,
        _ => panic!("native route did not return a view"),
    }
}

fn has_text(node: &Container, expected: &str) -> bool {
    matches!(&node.element, Element::Text { value } | Element::Raw { value } if value.contains(expected))
        || node.children.iter().any(|child| has_text(child, expected))
}

fn fragments_have_text(view: &View, expected: &str) -> bool {
    view.fragments
        .iter()
        .any(|fragment| has_text(&fragment.container, expected))
        || view
            .primary
            .as_ref()
            .is_some_and(|primary| has_text(primary, expected))
}

async fn wait_for_status(expected: impl Fn(&ConnectionStatus) -> bool) -> ConnectionStatus {
    for _ in 0..200 {
        let status = moosicbox_app_native::STATE.connection_status().await;
        if expected(&status) {
            return status;
        }
        switchy::unsync::time::sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "connection status never matched; last {:?}",
        moosicbox_app_native::STATE.connection_status().await
    );
}

#[test]
fn missing_profile_is_asked_for_and_creating_it_reconnects() {
    let runtime = switchy::unsync::runtime::Builder::new().build().unwrap();
    runtime.block_on(async {
        let state = moosicbox_app_state::AppState::new()
            .with_persistence_in_memory()
            .await
            .unwrap();
        moosicbox_app_native::STATE_LOCK.set(state).unwrap();
        let router = moosicbox_app_native::init();
        let app = AppBuilder::new()
            .with_router(router.clone())
            .with_runtime_handle(runtime.handle())
            .build_default_bmux()
            .unwrap();
        assert!(
            moosicbox_app_native::RENDERER
                .set(Box::new(app.renderer.clone()))
                .is_ok()
        );
        let surface = app.renderer.clone().into_embedded().unwrap();
        let request = surface
            .program
            .config()
            .host
            .request
            .as_ref()
            .unwrap()
            .clone();

        // A new standalone server has no profiles
        let server = ProfileServer::start(&[]);
        let connection = Connection {
            name: "Standalone".into(),
            api_url: server.endpoint.clone(),
            profile: None,
            token: None,
        };
        let state = &*moosicbox_app_native::STATE;
        state.add_connection(connection.clone()).await.unwrap();
        state
            .select_connection(&connection, "master")
            .await
            .unwrap();

        let status =
            wait_for_status(|status| matches!(status, ConnectionStatus::ProfileMissing { .. }))
                .await;
        assert_eq!(
            status,
            ConnectionStatus::ProfileMissing {
                profile: "master".into(),
                available: vec![],
            }
        );

        // The prompt asks to create the missing profile
        let prompt = content_view(router.navigate("/connection/profile").await.unwrap());
        assert!(fragments_have_text(&prompt, "Choose a profile"));
        assert!(fragments_have_text(&prompt, "Create profile"));

        // Settings explains instead of showing the server's error
        let music = content_view(
            router
                .navigate("/settings/music-api-settings")
                .await
                .unwrap(),
        );
        assert!(fragments_have_text(
            &music,
            "Choose a profile for this server"
        ));
        assert!(!fragments_have_text(&music, "BAD_REQUEST"));

        // Creating it saves it on the connection and reconnects with it
        let created = request(HostRequest::Http(Box::new(RequestEffect {
            source: Source {
                key: "profile-prompt".into(),
                path: Vec::new(),
                generation: 0,
            },
            url: "/connection/profile".into(),
            base_url: "/settings".into(),
            method: "POST".into(),
            body: RequestBody::UrlEncoded("profile=master".into()),
            headers: BTreeMap::from([(
                "content-type".into(),
                "application/x-www-form-urlencoded".into(),
            )]),
            target: Selector::Id("profile-prompt".into()),
            strategy: SwapStrategy::This,
            request_id: None,
            navigation: false,
        })))
        .await
        .unwrap();
        let HostResponse::Route {
            status: 200,
            view: Some(created),
            ..
        } = created
        else {
            panic!("creating the profile did not return a view")
        };
        assert!(!fragments_have_text(&created, "Choose a profile"));

        assert_eq!(*server.profiles.lock().unwrap(), ["master"]);
        assert!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.starts_with("POST /config/profiles?name=master"))
        );
        let current = state.get_current_connection().await.unwrap().unwrap();
        assert_eq!(current.profile.as_deref(), Some("master"));
        assert_eq!(
            state.get_connections().await.unwrap()[0].profile.as_deref(),
            Some("master")
        );

        // The reconnect finds the profile and goes on to the WebSocket, which
        // this server doesn't answer
        let reached_websocket = async {
            for _ in 0..200 {
                if server
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|line| line.starts_with("GET /ws"))
                {
                    return true;
                }
                switchy::unsync::time::sleep(Duration::from_millis(25)).await;
            }
            false
        };
        assert!(
            reached_websocket.await,
            "never connected the WebSocket: {:?}",
            server.requests.lock().unwrap()
        );
        let profile_checks = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with("GET /config/profiles"))
            .count();
        assert_eq!(profile_checks, 2);
        assert!(!matches!(
            state.connection_status().await,
            ConnectionStatus::ProfileMissing { .. }
        ));
    });
}
