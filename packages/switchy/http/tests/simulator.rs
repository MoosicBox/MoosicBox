//! `switchy_http::Client` in a simulation: real HTTP between the hosts of a run.
#![cfg(all(feature = "simulator", feature = "server"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    future::{Future, pending},
    pin::pin,
    task::{Poll, Waker},
    time::Duration,
};

use switchy_async::{runtime::Runtime, task};
use switchy_http::{
    Client, Error, SimulatorClientBuilder,
    models::StatusCode,
    native,
    net::TcpListener,
    server::{self, Reply, Request, Response, ServerConfig},
};
use switchy_network::{LinkPolicy, in_node};

/// Run `scenario` as a run of its own, whose clock moves whenever it waits.
fn run(scenario: impl Future<Output = ()> + 'static) {
    switchy_simulation::with_context(switchy_simulation::Context::new(1), || {
        switchy_time::simulator::set_step_multiplier(1);
        Runtime::new().block_on(async move {
            let clock = task::spawn(async {
                loop {
                    let _ = switchy_time::simulator::next_step();
                    task::yield_now().await;
                }
            });
            {
                let mut scenario = pin!(scenario);
                std::future::poll_fn(|cx| scenario.as_mut().poll(cx)).await;
            }
            clock.abort();
        });
    });
}

async fn answer(request: Request) -> Reply {
    match (request.method(), request.path()) {
        ("GET", "/moved") => Response::status(302)
            .header("Location", "/echo?after=move")
            .into(),
        ("GET", "/missing") => Response::status(404).into(),
        ("GET", "/never") => pending().await,
        (method, _) => {
            let agent = request.header("User-Agent").unwrap_or("none");
            let mut said = format!("{method} {} {agent}\n", request.head.target).into_bytes();
            said.extend_from_slice(&request.body);
            Response::body(200, "text/plain", said)
                .header("Set-Cookie", "a=1")
                .header("Set-Cookie", "b=2")
                .into()
        }
    }
}

/// Serve on `port` of the host `name`.
async fn serve(name: &'static str, port: u16) {
    let listener = in_node(name, TcpListener::bind(format!("0.0.0.0:{port}")))
        .await
        .unwrap();
    task::spawn(in_node(name, async move {
        server::serve(listener, ServerConfig::default(), answer, pending()).await
    }));
}

#[test]
fn a_request_reaches_the_host_it_names_and_brings_back_its_answer() {
    run(in_node("client", async {
        serve("api", 80).await;
        let client = SimulatorClientBuilder::new()
            .user_agent("sim")
            .build()
            .unwrap();
        let mut response = client
            .post("http://api/echo")
            .query_param("name", "a b&c")
            .query_param_opt("left-out", None)
            .body("payload".into())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::Ok);
        assert_eq!(response.headers()["content-type"], "text/plain");
        assert_eq!(response.header_values("set-cookie"), ["a=1", "b=2"]);
        assert_eq!(
            response.text().await.unwrap(),
            "POST /echo?name=a+b%26c sim\npayload"
        );

        // Redirects are followed, and a status is no error.
        let moved = client.get("http://api/moved").send().await.unwrap();
        assert_eq!(moved.text().await.unwrap(), "GET /echo?after=move sim\n");
        let missing = client.get("http://api/missing").send().await.unwrap();
        assert_eq!(missing.status(), StatusCode::NotFound);
        assert_eq!(missing.bytes().await.unwrap().len(), 0);
    }));
}

#[test]
fn a_request_nobody_answers_fails() {
    run(in_node("client", async {
        serve("api", 80).await;
        let client = Client::new();
        for url in ["http://nobody/", "http://api:81/"] {
            let error = client.get(url).send().await.err().unwrap();
            assert!(error.is_connect(), "{url}: {error:?}");
        }
        let error = client.get("not a url").send().await.err().unwrap();
        assert!(matches!(error, Error::Native(native::Error::Url(_))));
        let error = client
            .get("http://api/never")
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .err()
            .unwrap();
        assert!(error.is_timeout(), "{error:?}");
    }));
}

#[test]
fn https_is_served_like_http_on_its_own_port() {
    run(in_node("client", async {
        serve("api", 443).await;
        let response = Client::new().get("https://api/").send().await.unwrap();
        assert_eq!(response.text().await.unwrap(), "GET / none\n");
    }));
}

#[test]
fn requests_meet_the_networks_faults() {
    run(in_node("client", async {
        serve("api", 80).await;
        switchy_network::set_default_policy(
            LinkPolicy::reliable()
                .with_latency(Duration::from_millis(20), Duration::from_millis(20)),
        );
        let client = Client::new();
        let start = switchy_time::now();
        client.get("http://api/").send().await.unwrap();
        let took = switchy_time::now().duration_since(start).unwrap();
        // Connecting takes a round trip, and the request another.
        assert!(took >= Duration::from_millis(80), "{took:?}");

        switchy_network::partition(["client"], ["api"]);
        let request = client
            .get("http://api/")
            .timeout(Duration::from_secs(1))
            .send();
        assert!(request.await.err().unwrap().is_timeout());
        switchy_network::heal();
        client.get("http://api/").send().await.unwrap();

        switchy_network::node_down("api");
        let error = client.get("http://api/").send().await.err().unwrap();
        assert!(!error.is_timeout(), "{error:?}");
    }));
}

#[test]
fn a_client_is_ready_outside_a_run_too() {
    // As a static's client is: nothing of the system is read to make one.
    let client = Client::default();
    let mut request = pin!(client.get("http://nobody/").send());
    let mut cx = std::task::Context::from_waker(Waker::noop());
    assert!(matches!(
        request.as_mut().poll(&mut cx),
        Poll::Ready(Err(_))
    ));
}

#[cfg(feature = "stream")]
#[test]
fn a_body_streams() {
    use futures_util::TryStreamExt as _;

    run(in_node("client", async {
        serve("api", 80).await;
        let body = vec![b'x'; 1 << 20];
        let client = Client::new();
        let response = client
            .post("http://api/")
            .body(body.clone().into())
            .send()
            .await;
        let chunks: Vec<_> = response
            .unwrap()
            .bytes_stream()
            .try_collect()
            .await
            .unwrap();
        assert!(chunks.len() > 1, "in one piece");
        assert!(chunks.concat().ends_with(&body));
    }));
}

#[cfg(feature = "json")]
#[test]
fn json_goes_both_ways() {
    run(in_node("client", async {
        serve("api", 80).await;
        let sent = serde_json::json!({"name": "test"});
        let response = Client::new().post("http://api/").json(&sent).send().await;
        let text = response.unwrap().text().await.unwrap();
        assert_eq!(text.lines().last(), Some(r#"{"name":"test"}"#));
    }));
}
