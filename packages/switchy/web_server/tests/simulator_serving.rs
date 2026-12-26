//! A simulated web server answers the hosts of its run over their network.
#![cfg(feature = "simulator")]

use std::{future::Future, rc::Rc};

use switchy_async::{runtime::Runtime, task};
use switchy_http::Client;
use switchy_http_models::{Method, StatusCode};
use switchy_network::in_node;
use switchy_web_server::{HttpResponse, Scope, WebServerBuilder};

/// Run `scenario` as the host `client` of a run of its own, whose clock moves whenever it
/// waits.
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
            in_node("client", scenario).await;
            clock.abort();
        });
    });
}

fn server() -> WebServerBuilder {
    WebServerBuilder::new().with_port(80_u16).with_scope(
        Scope::new("/users")
            .route(Method::Post, "", |request| {
                Box::pin(async move {
                    let said = format!(
                        "{} {:?} {:?} {:?}",
                        request.query_string(),
                        request.header("X-Custom"),
                        request.cookie("b"),
                        request.body(),
                    );
                    Ok(HttpResponse::text(said).with_header("X-Answer", "42"))
                })
            })
            .with_scope(Scope::new("/{id}").get("/name", |request| {
                Box::pin(async move {
                    let id = request.path_param("id").unwrap_or("nobody").to_owned();
                    Ok(HttpResponse::text(id))
                })
            })),
    )
}

#[test]
fn a_started_server_answers_until_it_stops() {
    run(async {
        let server = Rc::from(server().build_simulator());
        let serving = task::spawn_local(in_node("api", {
            let server: Rc<Box<dyn switchy_web_server_core::WebServer>> = Rc::clone(&server);
            async move { server.start().await }
        }));
        task::yield_now().await;
        let client = Client::new();

        let mut response = client
            .post("http://api/users?page=1")
            .header("x-custom", "yes")
            .header("Cookie", "a=1; b=2")
            .body("hello".into())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::Ok);
        assert_eq!(response.headers()["x-answer"], "42");
        assert_eq!(
            response.text().await.unwrap(),
            r#"page=1 Some("yes") Some("2") Some(b"hello")"#
        );
        let named = client.get("http://api/users/7/name").send().await.unwrap();
        assert_eq!(named.text().await.unwrap(), "7");
        let missing = client.get("http://api/users").send().await.unwrap();
        assert_eq!(missing.status(), StatusCode::NotFound);

        server.stop().await;
        serving.await.unwrap();
        let refused = Client::new().get("http://api/users").send().await;
        assert!(refused.err().unwrap().is_connect());
    });
}
