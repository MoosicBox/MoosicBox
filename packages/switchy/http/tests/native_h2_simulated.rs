//! The async client's HTTP/2 (prior knowledge) under the switchy simulator: simulated
//! TCP from `switchy_tcp`, the simulator runtime and clock. The server is an async task
//! on a simulated listener running the sans-IO `switchy_http_wire::h2::Connection`.
//!
//! Run it in a cargo invocation of its own (the simulator backend applies to the whole
//! build):
//!
//! ```sh
//! cargo test -p switchy_http --no-default-features \
//!     --features net-simulator,http2 --test native_h2_simulated
//! ```
#![cfg(all(
    feature = "net-simulator",
    feature = "http2",
    any(
        feature = "simulator",
        not(any(feature = "net-switchy", feature = "net-tokio"))
    )
))]
#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use switchy_async::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    runtime, task,
};
use switchy_http::native::Client;
use switchy_http_wire::{
    Headers,
    h2::{Config, Connection, Event, RequestHead, request_head, response_fields},
};
use switchy_tcp::{GenericTcpListener as _, SimulatorTcpListener, SimulatorTcpStream};

/// Serve HTTP/2 on one simulated connection: echo the path (GET) or the body (POST).
async fn serve_h2(mut stream: SimulatorTcpStream) {
    let mut connection = Connection::server(Config::SERVER);
    let mut requests: BTreeMap<u32, (RequestHead, Vec<u8>)> = BTreeMap::new();
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let output = connection.take_output();
        if !output.is_empty() && stream.write_all(&output).await.is_err() {
            return;
        }
        let read = match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        if connection.receive(&buffer[..read]).is_err() {
            let _ = stream.write_all(&connection.take_output()).await;
            return;
        }
        while let Some(event) = connection.next_event() {
            let (id, end) = match event {
                Event::Headers {
                    stream,
                    fields,
                    end_stream,
                } => {
                    requests.insert(stream, (request_head(&fields).unwrap(), Vec::new()));
                    (stream, end_stream)
                }
                Event::Data {
                    stream,
                    data,
                    end_stream,
                } => {
                    connection.release_capacity(stream, data.len());
                    if let Some((_, body)) = requests.get_mut(&stream) {
                        body.extend_from_slice(&data);
                    }
                    (stream, end_stream)
                }
                _ => continue,
            };
            if end && let Some((head, body)) = requests.remove(&id) {
                let (status, reply) = if head.method == "POST" {
                    (201, body)
                } else {
                    (200, head.path.as_bytes().to_vec())
                };
                let mut headers = Headers::new();
                headers
                    .append("content-length", reply.len().to_string())
                    .unwrap();
                connection
                    .send_response(id, &response_fields(status, &headers), reply.is_empty())
                    .unwrap();
                if !reply.is_empty() {
                    connection.send_data(id, &reply, true).unwrap();
                }
            }
        }
    }
}

#[test]
fn http2_prior_knowledge_over_simulated_tcp() {
    let runtime = runtime::Runtime::new();
    runtime.block_on(async {
        let listener = SimulatorTcpListener::bind("127.0.0.1:8080").await.unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&accepted);
        // One connection is expected; the task ends with it, so the runtime can finish.
        task::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                serve_h2(stream).await;
            }
        });
        let client = Client::builder()
            .no_proxy()
            .http2_prior_knowledge(true)
            .build()
            .unwrap();
        // Several requests in flight at once share one multiplexed connection.
        let mut requests = Vec::new();
        for i in 0..8 {
            let client = client.clone();
            requests.push(task::spawn(async move {
                let response = client
                    .get(&format!("http://127.0.0.1:8080/item/{i}"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.http_version(), "HTTP/2");
                assert_eq!(response.status(), 200);
                let body = response.bytes_limited(1024).await.unwrap();
                assert_eq!(body, format!("/item/{i}").into_bytes());
            }));
        }
        for request in requests {
            request.await.unwrap();
        }
        // A request body larger than the initial flow-control window.
        let big: Vec<u8> = (0..200_000_u32).map(|i| i.to_le_bytes()[0]).collect();
        let response = client
            .post("http://127.0.0.1:8080/upload")
            .body(big.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
        assert_eq!(response.bytes_limited(1 << 20).await.unwrap(), big);
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        // Dropping the client closes the connection, which ends the server task.
        drop(client);
    });
    runtime.wait().unwrap();
}

#[test]
fn an_unused_connection_ends() {
    let runtime = runtime::Runtime::new();
    runtime.block_on(async {
        let listener = SimulatorTcpListener::bind("127.0.0.1:8081").await.unwrap();
        let ended = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&ended);
        task::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            serve_h2(stream).await;
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let client = Client::builder()
            .no_proxy()
            .http2_prior_knowledge(true)
            .build()
            .unwrap();
        let response = client.get("http://127.0.0.1:8081/").send().await.unwrap();
        assert_eq!(response.bytes_limited(10).await.unwrap(), b"/");
        // Longer than the pool keeps one. The clock moves a step whenever we wait, and steps
        // are small, so that everything has its turn in time.
        switchy_time::simulator::set_step_multiplier(1);
        let start = switchy_time::Instant::now();
        while start.elapsed().as_secs() < 100 {
            let _ = switchy_time::simulator::next_step();
            task::yield_now().await;
        }
        assert_eq!(ended.load(Ordering::SeqCst), 1);
        assert_eq!(client.open_connections("http://127.0.0.1:8081"), 0);
    });
}
