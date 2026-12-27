//! Direct connections from the app, beside the tunnel.
//!
//! An experiment that is off unless `DIRECT_CONNECTIONS` turns it on, and that only works on the
//! simulated network so far. See `spec/p2p/app-to-server.md`.

// Like actix's services, which stay on the thread that made them
#![allow(clippy::future_not_send)]

use std::{
    collections::BTreeSet,
    io,
    net::{Ipv4Addr, SocketAddr},
};

use actix_web::{
    App, Error,
    body::MessageBody,
    dev::{ServiceFactory, ServiceRequest, ServiceResponse},
    http::header::{self, HeaderValue},
    middleware::{Next, from_fn},
};
use moosicbox_direct_connection::{DirectServer, PeerId, SecretKey};
use switchy_async::{task::JoinHandle, util::CancellationToken};
use switchy_connect::p2p::P2pBackend;
use switchy_p2p::{
    EndpointConfig,
    simulator::{PORT, SimEndpoint, SimEndpointConfig},
};
use thiserror::Error;

use crate::http_server::simulated;

/// Turns direct connections on.
const ENABLED: &str = "DIRECT_CONNECTIONS";
/// The server's secret key, as 64 hex digits. Devices know the server by its public key.
const KEY: &str = "DIRECT_CONNECTIONS_KEY";
/// The public keys of the devices that may connect, separated by commas.
const DEVICES: &str = "DIRECT_CONNECTIONS_DEVICES";

/// Why direct connections can't be used.
#[derive(Debug, Error)]
pub enum DirectError {
    /// The server has no usable key.
    #[error("{KEY} must be 64 hex digits")]
    Key,
    /// A device's key can't be read.
    #[error("{DEVICES} has '{0}', which isn't a device's public key")]
    Device(String),
    /// The network can't be used.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Who connects to whom.
#[derive(Debug)]
struct Settings {
    key: SecretKey,
    devices: BTreeSet<PeerId>,
}

impl Settings {
    /// The settings in the environment `var` reads, or `None` if direct connections are off.
    fn read(var: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, DirectError> {
        let enabled = var(ENABLED).is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "on"
            )
        });
        if !enabled {
            return Ok(None);
        }

        let mut key = [0; 32];
        hex::decode_to_slice(var(KEY).unwrap_or_default().trim(), &mut key)
            .map_err(|_| DirectError::Key)?;
        let devices = var(DEVICES)
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|device| !device.is_empty())
            .map(|device| {
                device
                    .parse()
                    .map_err(|_| DirectError::Device(device.to_string()))
            })
            .collect::<Result<_, _>>()?;

        Ok(Some(Self {
            key: SecretKey::from_bytes(&key),
            devices,
        }))
    }
}

/// Lets the devices in the settings reach `app` directly until `stop` is cancelled, if direct
/// connections are turned on. The returned task ends once they are closed.
///
/// # Errors
///
/// * If the settings can't be read
/// * If the network can't be used
pub async fn start<T, B>(
    app: impl FnOnce() -> App<T> + Send + 'static,
    stop: CancellationToken,
) -> Result<Option<JoinHandle<()>>, DirectError>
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
    let Some(Settings { key, devices }) = Settings::read(|name| switchy_env::var(name).ok())?
    else {
        return Ok(None);
    };

    let network = SimEndpointConfig::here(EndpointConfig::new(key.clone()))
        .with_bind_addr((Ipv4Addr::UNSPECIFIED, PORT).into());
    let endpoint = SimEndpoint::bind(network).map_err(io::Error::from)?;
    let (http, _, service) = start_http(app).await?;
    let server = DirectServer::start(key, P2pBackend::new(endpoint), devices, service);
    log::info!("Devices can connect directly to {:?}", server.addr());

    let closed =
        switchy_async::runtime::Handle::current().spawn_with_name("server: direct", async move {
            stop.cancelled().await;
            server.close().await;
            http.stop(false).await;
        });
    Ok(Some(closed))
}

/// Serves `app` to requests from direct connections, on an address of its own.
///
/// They come from this machine, whoever sent them. With an address of their own, all of them
/// are known to be from elsewhere, so none is taken for a request of a program here, which
/// could let others into the server for good.
async fn start_http<T, B>(
    app: impl FnOnce() -> App<T> + Send + 'static,
) -> io::Result<(
    simulated::StopHandle,
    JoinHandle<io::Result<()>>,
    SocketAddr,
)>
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
    simulated::start("127.0.0.1:0".to_string(), || {
        app().wrap(from_fn(mark_forwarded))
    })
    .await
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
    use std::collections::BTreeMap;

    use super::*;

    fn read(vars: &[(&str, &str)]) -> Result<Option<Settings>, DirectError> {
        let vars = vars.iter().copied().collect::<BTreeMap<_, _>>();
        Settings::read(|name| vars.get(name).map(ToString::to_string))
    }

    #[test]
    fn direct_connections_are_off_until_turned_on() {
        let key = "07".repeat(32);

        assert!(read(&[]).unwrap().is_none());
        assert!(read(&[(KEY, &key)]).unwrap().is_none());
        assert!(read(&[(ENABLED, "false"), (KEY, &key)]).unwrap().is_none());
        assert!(read(&[(ENABLED, "true"), (KEY, &key)]).unwrap().is_some());
    }

    #[test]
    fn nobody_may_connect_unless_named() {
        let key = "07".repeat(32);
        let device = SecretKey::from_bytes(&[1; 32]).public();
        let on = [(ENABLED, "1"), (KEY, key.as_str())];

        let settings = read(&on).unwrap().unwrap();
        assert!(settings.devices.is_empty());

        let devices = format!(" {device}, ");
        let settings = read(&[on[0], on[1], (DEVICES, &devices)]).unwrap().unwrap();
        assert_eq!(settings.devices, BTreeSet::from([device]));
    }

    #[test]
    fn settings_that_cannot_be_read_are_errors() {
        let key = "07".repeat(32);

        for vars in [
            vec![(ENABLED, "1")],
            vec![(ENABLED, "1"), (KEY, "07")],
            vec![(ENABLED, "1"), (KEY, &key), (DEVICES, "phone")],
        ] {
            assert!(read(&vars).is_err(), "{vars:?}");
        }
    }

    #[cfg(feature = "tunnel")]
    #[switchy_async::test(real_time)]
    async fn requests_of_devices_are_not_taken_for_ones_of_this_machine() {
        use std::sync::Arc;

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
                .app_data(web::Data::new(auth))
                .route("/", web::get().to(|_: SignedInOrBuiltIn| async { "" }))
        };
        let (local, _, local_addr) = simulated::start("127.0.0.1:0".to_string(), app.clone())
            .await
            .unwrap();
        let (direct, _, direct_addr) = start_http(app).await.unwrap();

        assert_eq!(status(local_addr).await, "200");
        assert_eq!(status(direct_addr).await, "401");

        local.stop(true).await;
        direct.stop(true).await;
    }
}
