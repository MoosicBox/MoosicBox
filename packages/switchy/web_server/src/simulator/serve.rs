//! A simulated web server's hosts: its routes answer real HTTP on the simulation run's
//! network, like the server it stands in for does on the system's.

use std::{
    future::Future,
    pin::Pin,
    str::FromStr as _,
    sync::{Arc, Mutex, PoisonError},
};

use switchy_async::util::CancellationToken;
use switchy_http::{
    net::TcpListener,
    server::{self, Reply, ServerConfig},
};
use switchy_http_models::Method;
use switchy_web_server_core::WebServer;

use super::{SimulationRequest, SimulationResponse, SimulatorWebServer};
use crate::WebServerBuilder;

/// A [`SimulatorWebServer`] with an address to serve it on.
struct Served {
    address: String,
    server: Arc<SimulatorWebServer>,
    /// Ends the serving that `start` began.
    running: Arc<Mutex<Option<CancellationToken>>>,
}

pub(super) fn build(builder: WebServerBuilder) -> Box<dyn WebServer> {
    let mut server = SimulatorWebServer::new(builder.scopes);
    server.static_files = builder.static_files;
    for scope in server.scopes.clone() {
        server.register_scope(&scope);
    }
    Box::new(Served {
        address: format!("{}:{}", builder.addr, builder.port),
        server: Arc::new(server),
        running: Arc::default(),
    })
}

impl WebServer for Served {
    /// Serve on the address, on the host of the run that polls this, until stopped.
    ///
    /// # Panics
    ///
    /// * If the address cannot be bound, as the real server does
    fn start(&self) -> Pin<Box<dyn Future<Output = ()>>> {
        let address = self.address.clone();
        let server = Arc::clone(&self.server);
        let stopped = CancellationToken::new();
        let previous = self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(stopped.clone());
        if let Some(previous) = previous {
            previous.cancel();
        }
        Box::pin(async move {
            let listener = TcpListener::bind(address.as_str())
                .await
                .unwrap_or_else(|error| panic!("cannot serve on {address}: {error}"));
            log::info!("Simulator web server started on {address}");
            let handler = move |request| {
                let server = Arc::clone(&server);
                async move { answer(&server, request).await }
            };
            let serving = server::serve(
                listener,
                ServerConfig::default(),
                handler,
                stopped.cancelled(),
            );
            if let Err(error) = serving.await {
                log::error!("Simulator web server on {address} failed: {error}");
            }
            log::info!("Simulator web server on {address} stopped");
        })
    }

    fn stop(&self) -> Pin<Box<dyn Future<Output = ()>>> {
        let running = Arc::clone(&self.running);
        Box::pin(async move {
            let running = running
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(running) = running {
                running.cancel();
            }
        })
    }
}

async fn answer(server: &SimulatorWebServer, request: server::Request) -> Reply {
    let Ok(method) = Method::from_str(request.method()) else {
        return server::Response::status(501).into();
    };
    let is_routed = server.find_route(method, request.path()).is_some();
    let response = if !is_routed && matches!(method, Method::Get | Method::Head) {
        server.serve_static_file(request.path()).await
    } else {
        None
    };
    let response = match response {
        Some(response) => response,
        None => {
            server
                .process_request(into_simulation_request(method, request))
                .await
        }
    };
    into_reply(response)
}

fn into_simulation_request(method: Method, request: server::Request) -> SimulationRequest {
    let (path, query) = request
        .head
        .target
        .split_once('?')
        .unwrap_or((&request.head.target, ""));
    let headers = request
        .head
        .headers
        .iter()
        .filter_map(|(name, value)| {
            let value = std::str::from_utf8(value).ok()?;
            Some((name.to_ascii_lowercase(), value.to_owned()))
        })
        .collect();
    let cookies = request
        .head
        .headers
        .get_all("cookie")
        .filter_map(|cookies| std::str::from_utf8(cookies).ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
    let mut simulated = SimulationRequest::new(method, path)
        .with_query_string(query)
        .with_cookies(cookies)
        .with_remote_addr(request.peer.to_string());
    simulated.headers = headers;
    if !request.body.is_empty() {
        simulated.body = Some(request.body.into());
    }
    simulated
}

fn into_reply(response: SimulationResponse) -> Reply {
    let mut reply = server::Response::status(response.status);
    for (name, value) in &response.headers {
        if let Err(error) = reply.head.headers.append(name, value) {
            log::error!("A handler answered with an invalid header {name:?}: {error}");
            return server::Response::status(500).into();
        }
    }
    if let Some(body) = response.body {
        reply = reply.with_body(body);
    }
    reply.into()
}
