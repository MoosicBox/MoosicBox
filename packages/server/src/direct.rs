//! Direct connections from the app, beside the tunnel.
//!
//! An experiment that is off unless `DIRECT_CONNECTIONS` turns it on. Devices that are signed in
//! exchange keys with the server, and can connect until they're signed out. In a simulation the
//! connections run on the simulated network. See `spec/p2p/app-to-server.md`.

// Like actix's services, which stay on the thread that made them
#![allow(clippy::future_not_send)]

mod devices;

use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use actix_web::{
    App, Error,
    body::MessageBody,
    dev::{ServiceFactory, ServiceRequest, ServiceResponse},
    http::header::{self, HeaderValue},
    middleware::{Next, from_fn},
};
use moosicbox_direct_connection::DirectServer;
#[cfg(feature = "simulator")]
use moosicbox_direct_connection::SecretKey;
use switchy_async::{task::JoinHandle, util::CancellationToken};
use thiserror::Error;

pub use devices::{Devices, device_key_resource};

use crate::http_server::ServerHandle;

/// Turns direct connections on.
const ENABLED: &str = "DIRECT_CONNECTIONS";

/// Why direct connections can't be used.
#[derive(Debug, Error)]
pub enum DirectError {
    /// The server's address isn't an IP address.
    #[error("direct connections need an IP address to listen on, not '{0}'")]
    Address(String),
    /// The network can't be used.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Whether direct connections are turned on.
pub fn enabled() -> bool {
    switchy_env::var(ENABLED).is_ok_and(|value| is_on(&value))
}

fn is_on(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}

/// Lets `devices` reach `app`, served by `workers` threads (or one per CPU), directly until `stop`
/// is cancelled. They arrive on the UDP port with the number of the server's own. The returned task
/// ends once they are closed.
///
/// # Errors
///
/// * If the server's address isn't an IP address
/// * If the network can't be used
pub async fn start<T, B>(
    devices: Arc<Devices>,
    app: impl Fn() -> App<T> + Clone + Send + 'static,
    addr: &str,
    port: u16,
    workers: Option<usize>,
    stop: CancellationToken,
) -> Result<JoinHandle<()>, DirectError>
where
    T: ServiceFactory<
            ServiceRequest,
            Config = (),
            Response = ServiceResponse<B>,
            Error = Error,
            InitError = (),
        > + 'static,
    B: MessageBody + 'static,
{
    let ip = addr
        .parse::<IpAddr>()
        .map_err(|_| DirectError::Address(addr.to_string()))?;

    let key = devices.key().clone();
    let listen = SocketAddr::new(ip, port);
    #[cfg(feature = "simulator")]
    let network = simulated_network(key.clone(), listen)?;
    #[cfg(not(feature = "simulator"))]
    let network = moosicbox_direct_connection::iroh::network(key.clone(), Some(listen)).await?;
    let (http, service) = start_http(app, workers).await?;
    let server = DirectServer::start(key, network, devices.admitted(), service);
    devices.listening_on(port);
    log::info!("Devices can connect directly to {:?}", server.addr());

    let closed =
        switchy_async::runtime::Handle::current().spawn_with_name("server: direct", async move {
            switchy_async::select! {
                () = stop.cancelled() => {}
                () = devices.follow_sign_outs() => {}
            }
            server.close().await;
            http.stop(false).await;
        });
    Ok(closed)
}

/// The simulated network, where devices find the server by its name, at the usual port.
#[cfg(feature = "simulator")]
fn simulated_network(
    key: SecretKey,
    listen: SocketAddr,
) -> io::Result<impl moosicbox_direct_connection::Backend> {
    use switchy_p2p::{
        EndpointConfig,
        simulator::{PORT, SimEndpoint, SimEndpointConfig},
    };

    let config = SimEndpointConfig::here(EndpointConfig::new(key))
        .with_bind_addr((listen.ip(), PORT).into());
    let endpoint = SimEndpoint::bind(config).map_err(io::Error::from)?;
    Ok(switchy_connect::p2p::P2pBackend::new(endpoint))
}

/// Serves `app` to requests from direct connections, on an address of its own, by `workers`
/// threads, or one per CPU.
///
/// They come from this machine, whoever sent them. With an address of their own, all of them
/// are known to be from elsewhere, so none is taken for a request of a program here, which
/// could let others into the server for good.
fn start_http<T, B>(
    app: impl Fn() -> App<T> + Clone + Send + 'static,
    #[cfg_attr(feature = "simulator", allow(unused))] workers: Option<usize>,
) -> impl Future<Output = io::Result<(ServerHandle, SocketAddr)>>
where
    T: ServiceFactory<
            ServiceRequest,
            Config = (),
            Response = ServiceResponse<B>,
            Error = Error,
            InitError = (),
        > + 'static,
    B: MessageBody + 'static,
{
    let app = move || app().wrap(from_fn(mark_forwarded));

    #[cfg(feature = "simulator")]
    return async {
        let (handle, _, addr) =
            crate::http_server::simulated::start("127.0.0.1:0".to_string(), app).await?;
        Ok((handle.into(), addr))
    };
    #[cfg(not(feature = "simulator"))]
    return async move {
        // The server stops it, after it has closed the connections
        let mut server = actix_web::HttpServer::new(app)
            .disable_signals()
            .bind(("127.0.0.1", 0))?;
        if let Some(workers) = workers {
            server = server.workers(workers);
        }
        let addr = server.addrs()[0];
        let server = server.run();
        let handle = server.handle().into();
        switchy_async::runtime::Handle::current().spawn_with_name("server: direct http", server);
        Ok((handle, addr))
    };
}

/// Says that the request was passed on for another device, as a proxy does (RFC 7239).
async fn mark_forwarded(
    mut request: ServiceRequest,
    next: Next<impl MessageBody>,
) -> Result<ServiceResponse<impl MessageBody>, Error> {
    request.headers_mut().insert(
        header::FORWARDED,
        HeaderValue::from_static("for=_direct-connection"),
    );
    next.call(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_yes_turns_direct_connections_on() {
        for value in ["true", "1", " Yes ", "ON"] {
            assert!(is_on(value), "{value}");
        }
        for value in ["", "false", "0", "no", "off", "maybe"] {
            assert!(!is_on(value), "{value}");
        }
    }

    #[cfg(all(feature = "simulator", feature = "tunnel"))]
    #[switchy_async::test(real_time)]
    async fn requests_of_devices_are_not_taken_for_ones_of_this_machine() {
        use std::sync::Arc;

        use crate::http_server::simulated;
        use actix_web::web;
        use moosicbox_auth::{DeviceAuth, SignedInOrBuiltIn};
        use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use switchy_database::{Database, simulator::SimulationDatabase};

        async fn status(addr: SocketAddr) -> String {
            let mut stream = switchy_tcp::SimulatorTcpStream::connect(&addr.to_string())
                .await
                .unwrap();
            stream.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            response.split(' ').nth(1).unwrap().to_string()
        }

        // A server built into an app trusts the programs of its machine
        let database = SimulationDatabase::new().unwrap();
        moosicbox_schema::migrate_config(&database).await.unwrap();
        let config_db = Arc::new(Box::new(database) as Box<dyn Database>).into();
        let auth = DeviceAuth::init(config_db, None, true).await.unwrap();
        let app = move || {
            App::new()
                .app_data(web::Data::new(auth.clone()))
                .route("/", web::get().to(|_: SignedInOrBuiltIn| async { "" }))
        };
        let (local, _, local_addr) = simulated::start("127.0.0.1:0".to_string(), app.clone())
            .await
            .unwrap();
        let (direct, direct_addr) = start_http(app, None).await.unwrap();

        assert_eq!(status(local_addr).await, "200");
        assert_eq!(status(direct_addr).await, "401");

        local.stop(true).await;
        direct.stop(true).await;
    }
}

/// On this machine's real network, over links that carry a request and stay open.
#[cfg(all(test, feature = "sqlite-sqlx", not(feature = "simulator")))]
pub mod network_tests {
    use std::{net::UdpSocket, time::Duration};

    use actix_web::web;
    use moosicbox_auth::DeviceAuth;
    use moosicbox_auth_models::TokenRequest;
    use moosicbox_direct_connection::{
        DirectClient, DirectConnection, OpenError, PeerAddr, SecretKey, iroh,
    };
    use switchy_database::{config::ConfigDatabase, query::FilterableQuery as _};
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpStream,
        time::timeout,
    };

    use super::*;

    /// An app that devices reach directly.
    pub struct Server {
        devices: Arc<Devices>,
        addr: PeerAddr,
        stop: CancellationToken,
        closed: JoinHandle<()>,
    }

    impl Server {
        pub async fn start<T, B>(
            db: ConfigDatabase,
            auth: &DeviceAuth,
            app: impl Fn() -> App<T> + Clone + Send + 'static,
        ) -> Self
        where
            T: ServiceFactory<
                    ServiceRequest,
                    Config = (),
                    Response = ServiceResponse<B>,
                    Error = Error,
                    InitError = (),
                > + 'static,
            B: MessageBody + 'static,
        {
            let devices = Arc::new(Devices::load(db, auth).await.unwrap());
            let addr = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr();
            let addr = addr.unwrap();
            let stop = CancellationToken::new();
            let closed = start(
                devices.clone(),
                app,
                "127.0.0.1",
                addr.port(),
                Some(1),
                stop.clone(),
            )
            .await
            .unwrap();
            let addr = iroh::server_at(devices.key().public(), addr);
            Self {
                devices,
                addr,
                stop,
                closed,
            }
        }

        /// Connects the signed-in device `id`, with a new key.
        pub async fn connect(&self, id: &str) -> (DirectClient, DirectConnection) {
            let key = SecretKey::generate();
            self.devices.register(id, key.public()).await.unwrap();
            let here = SocketAddr::from(([127, 0, 0, 1], 0));
            let network = iroh::network(key.clone(), Some(here)).await.unwrap();
            let device = DirectClient::new(key, network);
            let connection = device.open(self.addr.clone()).await.unwrap();
            (device, connection)
        }

        pub async fn stop(self) {
            self.stop.cancel();
            self.closed.await.unwrap();
        }
    }

    async fn get(stream: &mut TcpStream) {
        let request = b"GET / HTTP/1.1\r\nhost: moosicbox\r\n\r\n";
        stream.write_all(request).await.unwrap();
        let mut answer = [0; 15];
        stream.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"HTTP/1.1 200 OK");
    }

    #[test_log::test(actix_web::test)]
    async fn every_way_of_signing_a_device_out_ends_its_connections() {
        let db = devices::tests::db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let app = || App::new().route("/", web::get().to(|| async { "" }));
        let server = Server::start(db.clone(), &auth, app).await;
        // One with full rights has to stay
        devices::tests::sign_in(&auth).await;

        for way in ["removed", "refresh token copied", "expired"] {
            let tokens = devices::tests::sign_in(&auth).await;
            let id = tokens.device_id.as_str();
            let (device, connection) = server.connect(id).await;
            let url = connection.url();
            let mut stream = TcpStream::connect(url.strip_prefix("http://").unwrap())
                .await
                .unwrap();
            get(&mut stream).await;

            match way {
                "removed" => assert!(auth.revoke_device(id).await.unwrap()),
                "expired" => {
                    db.update("auth_devices")
                        .value("last_used", 0)
                        .where_eq("id", id)
                        .execute(&*db)
                        .await
                        .unwrap();
                    auth.end_expired_sign_ins().await.unwrap();
                }
                _ => {
                    // The device goes on with the next tokens, and then the first are used again
                    let refresh =
                        async |token: &str| auth.token(&TokenRequest::refresh_token(token)).await;
                    let next = refresh(&tokens.refresh_token).await.unwrap();
                    refresh(&next.refresh_token).await.unwrap();
                    assert!(refresh(&tokens.refresh_token).await.is_err());
                }
            }

            // Sooner than the HTTP server closes idle connections, which is after 5 seconds
            let mut rest = Vec::new();
            let ended = timeout(Duration::from_secs(3), stream.read_to_end(&mut rest)).await;
            assert!(ended.is_ok(), "{way}: the connection should end");
            let refused = device.open(server.addr.clone()).await;
            assert!(
                matches!(refused, Err(OpenError::UnknownDevice)),
                "{way}: {refused:?}"
            );
        }

        server.stop().await;
    }
}
