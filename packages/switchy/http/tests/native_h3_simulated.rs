//! The async client's HTTP/3 on a simulated network with faults. The server speaks HTTP/1.1
//! over TCP, where it says that it also speaks HTTP/3, and that over `switchy_quic` with the
//! sans-IO `switchy_http_wire::h3`.
//!
//! Run it in a cargo invocation of its own (the simulator backend applies to the whole
//! build):
//!
//! ```sh
//! cargo test -p switchy_http --no-default-features \
//!     --features net-simulator,http3 --test native_h3_simulated
//! ```
#![cfg(all(
    feature = "net-simulator",
    feature = "http3",
    any(
        feature = "simulator",
        not(any(feature = "net-switchy", feature = "net-tokio"))
    )
))]
#![allow(clippy::unwrap_used)]

use std::{
    future::{Future, poll_fn},
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};

use switchy_async::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    runtime::Runtime,
    task::spawn,
};
use switchy_http::native::{Client, Error};
use switchy_http_wire::{
    Headers,
    h2::{request_head, response_fields},
    h3::{self, Frame, FrameReader},
};
use switchy_network::{LinkPolicy, in_node};
use switchy_quic::{Endpoint, EndpointConfig, RecvStream, SendStream};
use switchy_simulation::Context;
use switchy_tcp::{GenericTcpListener as _, SimulatorTcpListener};
use switchy_time::Instant;

const URL: &str = "https://server";

fn run<T>(seed: u64, scenario: impl Future<Output = T>) -> T {
    switchy_simulation::with_context(Context::new(seed), || {
        switchy_simulation::begin_run();
        switchy_time::simulator::set_step_multiplier(1);
        Runtime::new().block_on(async {
            // The clock moves a step whenever everything had its turn.
            let clock = spawn(poll_fn(|cx| {
                let _ = switchy_time::simulator::next_step();
                cx.waker().wake_by_ref();
                Poll::<()>::Pending
            }));
            let result = scenario.await;
            clock.abort();
            result
        })
    })
}

/// Serve HTTP/1.1, where every answer is `tcp` and has this `Alt-Svc`.
async fn serve_tcp(alt_svc: &'static str) {
    let listener = in_node("server", SimulatorTcpListener::bind("0.0.0.0:443")).await;
    let listener = listener.unwrap();
    spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while let Ok(count @ 1..) = stream.read(&mut buffer).await {
                    request.extend_from_slice(&buffer[..count]);
                    if request.ends_with(b"\r\n\r\n") {
                        request.clear();
                        let answer = format!(
                            "HTTP/1.1 200 OK\r\nalt-svc: {alt_svc}\r\ncontent-length: 3\r\n\r\ntcp"
                        );
                        if stream.write_all(answer.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                }
            });
        }
    });
}

type Wire = Arc<Mutex<h3::Connection>>;

/// What the HTTP/3 server saw.
#[derive(Default)]
struct Seen {
    connections: usize,
    requests: usize,
}

/// Serve HTTP/3 until the endpoint is closed.
async fn serve_h3() -> (Endpoint, Arc<Mutex<Seen>>) {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certified = rcgen::generate_simple_self_signed(["server".to_owned()]).unwrap();
    let key = certified.signing_key.serialize_der().try_into().unwrap();
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key)
        .unwrap();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let config = EndpointConfig::server(Arc::new(tls));
    let endpoint = in_node("server", Endpoint::bind(([0; 4], 443).into(), &config)).await;
    let endpoint = endpoint.unwrap();
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let (accepting, counted) = (endpoint.clone(), Arc::clone(&seen));
    spawn(async move {
        while let Some(connection) = accepting.accept().await {
            counted.lock().unwrap().connections += 1;
            let wire = h3::Connection::server(h3::Config::default());
            let preamble = wire.preamble();
            let wire: Wire = Arc::new(Mutex::new(wire));
            let mut ours = Vec::new();
            for bytes in preamble {
                let mut stream = connection.open_uni().await.unwrap();
                stream.write_all(&bytes).await.unwrap();
                ours.push(stream);
            }
            let ours = Arc::new(switchy_async::sync::Mutex::new(ours));
            let (from, shared) = (connection.clone(), Arc::clone(&wire));
            spawn(async move {
                while let Ok(mut stream) = from.accept_uni().await {
                    let shared = Arc::clone(&shared);
                    spawn(async move {
                        let mut buffer = [0; 100];
                        while let Ok(count @ 1..) = stream.read(&mut buffer).await {
                            let mut shared = shared.lock().unwrap();
                            shared.receive(stream.id(), &buffer[..count]).unwrap();
                        }
                    });
                }
            });
            let counted = Arc::clone(&counted);
            spawn(async move {
                while let Ok((send, receive)) = connection.accept_bi().await {
                    counted.lock().unwrap().requests += 1;
                    let number = counted.lock().unwrap().requests;
                    let (wire, ours) = (Arc::clone(&wire), Arc::clone(&ours));
                    spawn(async move {
                        // (Fails when the client goes.)
                        let _ = answer(number, send, receive, &wire, &ours).await;
                    });
                }
            });
        }
    });
    (endpoint, seen)
}

async fn answer(
    number: usize,
    mut send: SendStream,
    mut receive: RecvStream,
    wire: &Wire,
    ours: &switchy_async::sync::Mutex<Vec<SendStream>>,
) -> std::io::Result<()> {
    let id = receive.id();
    let mut reader = FrameReader::new(10_000);
    let mut buffer = vec![0; 5000];
    let (mut path, mut body) = (String::new(), Vec::new());
    loop {
        let count = receive.read(&mut buffer).await?;
        let mut input = &buffer[..count];
        while let Some(frame) = reader.next(&mut input).unwrap() {
            match frame {
                Frame::Headers(section) => {
                    // (The client never has us wait.)
                    let fields = wire.lock().unwrap().decode_fields(id, &section);
                    path = request_head(&fields.unwrap().unwrap()).unwrap().path;
                }
                Frame::Data(bytes) => body.extend_from_slice(bytes),
                other => panic!("{other:?}"),
            }
        }
        if count == 0 || (path == "/early" && !body.is_empty()) {
            break;
        }
    }
    if path == "/twice" && number.is_multiple_of(2) {
        return send.reset(h3::REQUEST_REJECTED);
    }
    if path == "/reset" {
        return send.reset(h3::REQUEST_CANCELLED);
    }
    if path == "/silent" {
        poll_fn(|_| Poll::<()>::Pending).await;
    }
    if path == "/slow" {
        switchy_async::time::sleep(Duration::from_secs(100)).await;
    }
    if path == "/early" {
        receive.stop(h3::NO_ERROR)?;
    }
    let reply = if body.is_empty() || path == "/early" {
        path.clone().into_bytes()
    } else {
        body
    };
    let mut headers = Headers::new();
    let length = reply.len() + usize::from(path == "/short");
    headers
        .append("content-length", length.to_string())
        .unwrap();
    headers.append("server", "simulated/1.0").unwrap();
    let mut out = Vec::new();
    // Informational, which clients skip.
    assert!(wire.lock().unwrap().encode_fields(
        id,
        &response_fields(103, &Headers::new()),
        &mut out
    ));
    let fields = response_fields(200, &headers);
    assert!(wire.lock().unwrap().encode_fields(id, &fields, &mut out));
    for part in reply.chunks(1000) {
        h3::encode_frame(&Frame::Data(part), &mut out);
    }
    let output = wire.lock().unwrap().take_output();
    for (stream, bytes) in ours.lock().await[1..].iter_mut().zip(output) {
        stream.write_all(&bytes).await?;
    }
    send.write_all(&out).await?;
    send.finish()
}

fn client() -> Client {
    let builder = Client::builder().timeout(Duration::from_mins(5));
    builder.no_proxy().build().unwrap()
}

/// Ask for `path`: the protocol and what came.
async fn get(client: &Client, path: &str) -> Result<(&'static str, String), Error> {
    let request = client.get(&format!("{URL}{path}"));
    let response = in_node("client", request.send()).await?;
    let version = response.http_version();
    let body = response.bytes_limited(1000).await?;
    Ok((version, String::from_utf8(body).unwrap()))
}

fn over_tcp() -> (&'static str, String) {
    ("HTTP/1.1", "tcp".to_owned())
}

fn over_h3(path: &str) -> (&'static str, String) {
    ("HTTP/3", path.to_owned())
}

#[test]
fn a_server_that_says_so_is_asked_over_http3() {
    let poor = LinkPolicy::reliable()
        .with_latency(Duration::from_millis(10), Duration::from_millis(30))
        .with_loss(0.05)
        .with_reorder(true);
    let exchange = |seed, policy| {
        run(seed, async move {
            switchy_network::set_default_policy(policy);
            serve_tcp(r#"h3=":443""#).await;
            let (endpoint, seen) = serve_h3().await;
            let client = client();
            let start = Instant::now();
            assert_eq!(get(&client, "/a").await.unwrap(), over_tcp());
            let tasks: Vec<_> = (0..20)
                .map(|number| {
                    let client = client.clone();
                    spawn(async move {
                        let path = format!("/{number}");
                        let (_, body) = get(&client, &path).await.unwrap();
                        assert!(body == path || body == "tcp");
                    })
                })
                .collect();
            for task in tasks {
                task.await.unwrap();
            }
            assert_eq!(get(&client, "/b").await.unwrap(), over_h3("/b"));
            // More than any window.
            let big: Vec<u8> = (0..3_000_000_u32).map(|x| x.to_le_bytes()[0]).collect();
            let request = client.post(&format!("{URL}/upload")).body(big.clone());
            let response = in_node("client", request.send()).await.unwrap();
            assert_eq!(response.http_version(), "HTTP/3");
            assert_eq!(response.headers().get("server"), Some("simulated/1.0"));
            assert_eq!(response.content_length(), Some(3_000_000));
            assert!(response.bytes_limited(1 << 22).await.unwrap() == big);
            let seen = seen.lock().unwrap();
            assert_eq!(seen.connections, 1);
            endpoint.close(0, b"");
            (start.elapsed(), seen.requests)
        })
    };
    exchange(1, LinkPolicy::reliable());
    assert_eq!(exchange(2, poor), exchange(2, poor));
}

/// Without connections of the pool that could be used instead.
async fn known(client: &Client) {
    assert_eq!(get(client, "/first").await.unwrap(), over_tcp());
    switchy_async::time::sleep(Duration::from_secs(100)).await;
}

#[test]
fn servers_known_from_before_are_asked_over_http3_at_once() {
    run(1, async {
        let latency = Duration::from_millis(20);
        switchy_network::set_default_policy(LinkPolicy::reliable().with_latency(latency, latency));
        serve_tcp(r#"h3=":443""#).await;
        let (endpoint, seen) = serve_h3().await;
        let before = client();
        assert_eq!(get(&before, "/a").await.unwrap(), over_tcp());
        let servers = before.http3_servers();
        assert_eq!(servers.len(), 1);
        assert_eq!(
            (servers[0].authority.as_str(), servers[0].port),
            ("server", 443)
        );
        let client = self::client();
        client.restore_http3_servers(servers);
        assert_eq!(get(&client, "/b").await.unwrap(), over_h3("/b"));
        assert_eq!(seen.lock().unwrap().connections, 1);
        endpoint.close(0, b"");
    });
}

#[test]
fn requests_end_as_they_should() {
    run(1, async {
        serve_tcp(r#"h3=":443""#).await;
        let (endpoint, seen) = serve_h3().await;
        let client = client();
        known(&client).await;
        for _ in 0..4 {
            let answer = get(&client, "/twice").await.unwrap();
            assert_eq!(answer, over_h3("/twice"));
        }
        assert!(seen.lock().unwrap().requests > 4, "none was refused");
        for path in ["/reset", "/short"] {
            let error = get(&client, path).await.unwrap_err();
            assert!(matches!(error, Error::Http3(_)), "{path}: {error}");
        }
        // Answered before all of it was sent.
        let request = client
            .post(&format!("{URL}/early"))
            .body(vec![1; 9_000_000]);
        let response = in_node("client", request.send()).await.unwrap();
        assert_eq!(response.bytes_limited(100).await.unwrap(), b"/early");
        // The server thinks for longer than a connection may be silent.
        assert_eq!(get(&client, "/slow").await.unwrap(), over_h3("/slow"));
        // Given up, which harms no other.
        let request = client.get(&format!("{URL}/silent"));
        let request = request.timeout(Duration::from_secs(1));
        let given_up = in_node("client", request.send()).await;
        assert!(given_up.is_err_and(|error| error.is_timeout()));
        assert_eq!(get(&client, "/after").await.unwrap(), over_h3("/after"));
        assert_eq!(seen.lock().unwrap().connections, 1);
        // Unused, the connection ends, and there is another when it is needed.
        switchy_async::time::sleep(Duration::from_secs(80)).await;
        assert_eq!(client.open_connections(URL), 1);
        switchy_async::time::sleep(Duration::from_secs(20)).await;
        assert_eq!(client.open_connections(URL), 0);
        assert_eq!(get(&client, "/again").await.unwrap(), over_h3("/again"));
        assert_eq!(seen.lock().unwrap().connections, 2);
        endpoint.close(0, b"");
    });
}

#[test]
fn where_http3_does_not_work_it_costs_little() {
    // A closed port, which is known at once, and one that says nothing.
    for (is_bound, most) in [(false, 100), (true, 600)] {
        run(1, async {
            let latency = Duration::from_millis(20);
            switchy_network::set_default_policy(
                LinkPolicy::reliable().with_latency(latency, latency),
            );
            serve_tcp(r#"h3=":443""#).await;
            let silent = switchy_udp::UdpSocket::bind("0.0.0.0:443");
            let _silent = if is_bound {
                Some(in_node("server", silent).await.unwrap())
            } else {
                None
            };
            let client = client();
            known(&client).await;
            let start = Instant::now();
            assert_eq!(get(&client, "/").await.unwrap(), over_tcp());
            let took = start.elapsed().as_millis();
            assert!((60..most).contains(&took), "{took}");
            // It is left alone from then on, until some time has passed.
            switchy_async::time::sleep(Duration::from_secs(100)).await;
            let (endpoint, seen) = if is_bound {
                return;
            } else {
                serve_h3().await
            };
            let start = Instant::now();
            assert_eq!(get(&client, "/").await.unwrap(), over_tcp());
            assert!(start.elapsed().as_millis() < 150);
            assert_eq!(seen.lock().unwrap().connections, 0);
            switchy_async::time::sleep(Duration::from_secs(300)).await;
            // (HTTP/2 does not wait for what failed last, but that it works now is noticed.)
            assert_eq!(get(&client, "/").await.unwrap(), over_tcp());
            switchy_async::time::sleep(Duration::from_secs(100)).await;
            assert_eq!(get(&client, "/x").await.unwrap(), over_h3("/x"));
            endpoint.close(0, b"");
        });
    }
}

#[test]
fn requests_move_to_http3_without_waiting() {
    run(1, async {
        let latency = Duration::from_millis(20);
        switchy_network::set_default_policy(LinkPolicy::reliable().with_latency(latency, latency));
        serve_tcp(r#"h3=":443""#).await;
        let (endpoint, seen) = serve_h3().await;
        let client = client();
        assert_eq!(get(&client, "/a").await.unwrap(), over_tcp());
        assert_eq!(client.open_connections(URL), 1);
        // The connection that is there answers, while there is another to be.
        let start = Instant::now();
        assert_eq!(get(&client, "/b").await.unwrap(), over_tcp());
        assert!(start.elapsed().as_millis() < 60);
        switchy_async::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(client.open_connections(URL), 2);
        for path in ["/c", "/d"] {
            assert_eq!(get(&client, path).await.unwrap(), over_h3(path));
        }
        assert_eq!(seen.lock().unwrap().connections, 1);
        // It does not work any more, but the other connection still does.
        endpoint.close(0, b"");
        assert_eq!(get(&client, "/e").await.unwrap(), over_tcp());
    });
}

#[test]
fn a_connection_that_is_cut_off_is_replaced() {
    run(1, async {
        serve_tcp(r#"h3=":443""#).await;
        let (endpoint, _) = serve_h3().await;
        let client = client();
        known(&client).await;
        assert_eq!(get(&client, "/a").await.unwrap(), over_h3("/a"));
        // The server's process is another one that does not speak it.
        endpoint.close(0, b"");
        assert_eq!(get(&client, "/b").await.unwrap(), over_tcp());
    });
}

#[test]
fn it_is_only_used_when_allowed() {
    run(1, async {
        serve_tcp(r#"h3=":443""#).await;
        let (endpoint, seen) = serve_h3().await;
        let builder = Client::builder().no_proxy().http3(false);
        let without = builder.build().unwrap();
        known(&without).await;
        assert_eq!(get(&without, "/").await.unwrap(), over_tcp());
        let client = client();
        known(&client).await;
        let request = client.get(URL).connect_to(|_| false);
        let refused = in_node("client", request.send()).await;
        assert!(matches!(refused, Err(Error::Address(_))));
        assert_eq!(seen.lock().unwrap().connections, 0);
        endpoint.close(0, b"");
    });
}
