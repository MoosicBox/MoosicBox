//! Helpers for tests over iroh endpoints: local endpoints dialed by their
//! loopback addresses (no relays, no address lookup) and, with the
//! `test-utils` feature, local relay servers.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};

use super::{IrohConfig, IrohEndpoint, RelayMode};
use crate::addr::PeerAddr;
use crate::endpoint::{Endpoint as _, EndpointConfig};
use crate::identity::SecretKey;

/// A configuration for an endpoint on loopback only, without relays,
/// accepting `protocols`.
#[must_use]
pub fn local_config(protocols: Vec<Vec<u8>>) -> IrohConfig {
    IrohConfig::new(EndpointConfig::new(SecretKey::generate()).with_protocols(protocols))
        .with_relay(RelayMode::Disabled)
        .with_bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
}

/// Bind an endpoint on loopback only, without relays, accepting `protocols`.
///
/// # Errors
///
/// * The endpoint could not be bound
pub async fn bind_local(protocols: Vec<Vec<u8>>) -> io::Result<IrohEndpoint> {
    IrohEndpoint::bind(&local_config(protocols)).await
}

/// Bind two local endpoints, both accepting `protocols`; each reaches the
/// other at [`local_addr`].
///
/// # Errors
///
/// * An endpoint could not be bound
pub async fn bind_local_pair(protocols: Vec<Vec<u8>>) -> io::Result<(IrohEndpoint, IrohEndpoint)> {
    Ok((
        bind_local(protocols.clone()).await?,
        bind_local(protocols).await?,
    ))
}

/// Where `endpoint` is dialed locally: its id and its bound sockets.
#[must_use]
pub fn local_addr(endpoint: &IrohEndpoint) -> PeerAddr {
    super::direct_addr(endpoint.id(), endpoint.bound_sockets())
}

#[cfg(feature = "iroh-test-relay")]
pub use self::relay::{LocalRelay, local_relay};

#[cfg(feature = "iroh-test-relay")]
mod relay {
    use std::io;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;

    use iroh_relay::server::{
        Access, AccessControl, ClientRequest, RelayConfig, Server, ServerConfig,
    };

    /// A relay that refuses everyone.
    #[derive(Debug)]
    struct Refuse(String);

    impl AccessControl for Refuse {
        fn on_connect(
            &self,
            _request: &ClientRequest,
        ) -> impl std::future::Future<Output = Access> + Send {
            std::future::ready(Access::Deny {
                reason: Some(self.0.clone()),
            })
        }
    }

    /// A relay server on loopback, over plain HTTP. Dropping it stops it.
    #[derive(Debug)]
    pub struct LocalRelay {
        server: Server,
        url: String,
    }

    impl LocalRelay {
        /// Its URL.
        #[must_use]
        pub fn url(&self) -> &str {
            &self.url
        }

        /// Stop it.
        ///
        /// # Errors
        ///
        /// * The server failed while stopping
        pub async fn shutdown(self) -> io::Result<()> {
            self.server.shutdown().await.map_err(io::Error::other)
        }
    }

    /// Start a relay server on loopback; with `refuse`, it refuses every
    /// endpoint with that reason.
    ///
    /// # Errors
    ///
    /// * The server could not start
    pub async fn local_relay(refuse: Option<&str>) -> io::Result<LocalRelay> {
        let mut relay = RelayConfig::new(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        if let Some(reason) = refuse {
            relay.access = Arc::new(Refuse(reason.to_owned()));
        }
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        let server = Server::spawn(config).await.map_err(io::Error::other)?;
        let addr = server
            .http_addr()
            .ok_or_else(|| io::Error::other("the relay server has no HTTP address"))?;
        // As iroh writes relay URLs.
        let url = super::super::convert::relay_url(&format!("http://{addr}"))?.to_string();
        Ok(LocalRelay { server, url })
    }
}
