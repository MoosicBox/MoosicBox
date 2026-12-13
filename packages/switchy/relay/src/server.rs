//! Running a relay: [`Relay::spawn`] and its [`RelayHandle`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use iroh_relay::server as iroh;

use crate::config::{CertMode, RelayConfig, TlsConfig};
use crate::{Certificate, Error};

/// Starts relay servers ([`Self::spawn`], or [`Self::local`] for tests).
#[derive(Debug)]
pub struct Relay;

impl Relay {
    /// Start a relay as `config` says. It runs on the current Tokio
    /// runtime until [`RelayHandle::shutdown`] (or the handle is dropped).
    ///
    /// # Errors
    ///
    /// * See [`RelayConfig::check`]
    /// * [`Error::Read`] or [`Error::Tls`] when a certificate cannot be read or used
    /// * [`Error::Spawn`] when a socket cannot be bound
    ///
    /// # Panics
    ///
    /// * Outside a Tokio runtime
    pub async fn spawn(config: RelayConfig) -> Result<RelayHandle, Error> {
        config.check()?;
        let metrics_addr = config.metrics_bind_addr();
        let certificate = match config.tls.as_ref().map(|tls| &tls.cert_mode) {
            Some(CertMode::Provided(certificate)) => Some(certificate.clone()),
            _ => None,
        };
        let server = iroh::Server::spawn(build(config).await?)
            .await
            .map_err(Error::Spawn)?;
        let handle = RelayHandle {
            url: relay_url(&server),
            server,
            metrics_addr,
            certificate,
        };
        log::info!(
            "switchy_relay: serving {} (http {:?}, https {:?}, quic {:?}, metrics {:?})",
            handle.url().unwrap_or("no relay"),
            handle.http_addr(),
            handle.https_addr(),
            handle.quic_addr(),
            handle.metrics_addr(),
        );
        Ok(handle)
    }

    /// Start a relay on loopback over plain HTTP ([`RelayConfig::local`]),
    /// for tests and examples: dial its [`RelayHandle::url`].
    ///
    /// # Errors
    ///
    /// * [`Error::Spawn`] when the socket cannot be bound
    pub async fn local() -> Result<RelayHandle, Error> {
        Self::spawn(RelayConfig::local()).await
    }

    /// Start a relay on loopback over HTTPS with a new self-signed
    /// certificate ([`RelayConfig::local_tls`]), with QUIC address
    /// discovery. Clients must trust [`RelayHandle::certificate`].
    ///
    /// # Errors
    ///
    /// * [`Error::Tls`] when the certificate cannot be made
    /// * [`Error::Spawn`] when a socket cannot be bound
    pub async fn local_tls() -> Result<RelayHandle, Error> {
        Self::spawn(RelayConfig::local_tls(Certificate::self_signed_localhost()?)).await
    }
}

/// A running relay. Dropping it stops the relay at once;
/// [`Self::shutdown`] stops it gracefully.
#[derive(Debug)]
pub struct RelayHandle {
    server: iroh::Server,
    url: Option<String>,
    metrics_addr: Option<SocketAddr>,
    certificate: Option<Certificate>,
}

impl RelayHandle {
    /// The URL endpoints dial it at, from the address it is bound to:
    /// `https://` with TLS, else `http://`; `None` when it does not relay
    /// (QUIC address discovery only).
    ///
    /// A relay bound to every interface is given its loopback address
    /// here. Behind a proxy or DNS name, clients dial that name instead.
    #[must_use]
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    /// Where its relay (or, with TLS, its captive portal) serves plain
    /// HTTP.
    #[must_use]
    pub fn http_addr(&self) -> Option<SocketAddr> {
        self.server.http_addr()
    }

    /// Where it serves HTTPS, with TLS.
    #[must_use]
    pub fn https_addr(&self) -> Option<SocketAddr> {
        self.server.https_addr()
    }

    /// Where it serves QUIC address discovery, when enabled.
    #[must_use]
    pub fn quic_addr(&self) -> Option<SocketAddr> {
        self.server.quic_addr()
    }

    /// Where it serves Prometheus metrics, when enabled (as configured: a
    /// port of 0 stays 0 here).
    #[must_use]
    pub const fn metrics_addr(&self) -> Option<SocketAddr> {
        self.metrics_addr
    }

    /// The URL of its `/ping` endpoint (200 when it is up; iroh measures
    /// latency with it), on the relay's own listener.
    #[must_use]
    pub fn ping_url(&self) -> Option<String> {
        self.url().map(|url| format!("{url}ping"))
    }

    /// The URL of its `/healthz` endpoint (200 with a JSON status), on the
    /// relay's own listener.
    #[must_use]
    pub fn healthz_url(&self) -> Option<String> {
        self.url().map(|url| format!("{url}healthz"))
    }

    /// The URL of its captive portal check, `/generate_204` (204), always
    /// over plain HTTP.
    #[must_use]
    pub fn generate_204_url(&self) -> Option<String> {
        self.http_addr()
            .map(|addr| format!("http://{}/generate_204", dialable(addr)))
    }

    /// The certificate it serves when it was given one in memory
    /// ([`CertMode::Provided`]): what clients trust to reach a relay with
    /// a self-signed certificate.
    #[must_use]
    pub const fn certificate(&self) -> Option<&Certificate> {
        self.certificate.as_ref()
    }

    /// Its counters now.
    #[must_use]
    pub fn metrics(&self) -> Metrics {
        Metrics::from_iroh(&self.server.metrics().server)
    }

    /// iroh-relay's server, for what this API does not cover (its live
    /// metrics registry, its relay service).
    #[must_use]
    pub const fn as_iroh(&self) -> &iroh::Server {
        &self.server
    }

    /// Wait until it stops on its own (a task failed), without asking it
    /// to.
    ///
    /// # Errors
    ///
    /// * [`Error::Server`] with why it stopped, when it failed
    pub async fn stopped(&mut self) -> Result<(), Error> {
        match self.server.join().await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(Error::Server(error.to_string())),
            Err(error) => Err(Error::Server(error.to_string())),
        }
    }

    /// Stop it: close its listeners and connections, and wait until every
    /// task has ended.
    ///
    /// # Errors
    ///
    /// * [`Error::Server`] when a task failed while stopping
    pub async fn shutdown(self) -> Result<(), Error> {
        let url = self.url().map(ToOwned::to_owned);
        self.server
            .shutdown()
            .await
            .map_err(|error| Error::Server(error.to_string()))?;
        log::info!(
            "switchy_relay: stopped {}",
            url.as_deref().unwrap_or("the relay")
        );
        Ok(())
    }
}

/// The URL a relay serves at, by its bound addresses.
fn relay_url(server: &iroh::Server) -> Option<String> {
    server.relay_service()?;
    server
        .https_addr()
        .map(|addr| format!("https://{}/", dialable(addr)))
        .or_else(|| {
            server
                .http_addr()
                .map(|addr| format!("http://{}/", dialable(addr)))
        })
}

/// `addr` as a client dials it: an unspecified IP becomes loopback.
const fn dialable(addr: SocketAddr) -> SocketAddr {
    let ip = match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, addr.port())
}

/// A relay's counters at one moment ([`RelayHandle::metrics`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Metrics {
    /// Datagram bytes sent to clients.
    pub bytes_sent: u64,
    /// Datagram bytes received from clients.
    pub bytes_recv: u64,
    /// Datagram packets relayed to clients.
    pub send_packets_sent: u64,
    /// Datagram packets received from clients.
    pub send_packets_recv: u64,
    /// Datagram packets dropped.
    pub send_packets_dropped: u64,
    /// Client connections admitted.
    pub accepts: u64,
    /// Client connections ended.
    pub disconnects: u64,
    /// Distinct endpoint ids seen.
    pub unique_client_keys: u64,
    /// Bytes held back by the per-client rate limit.
    pub bytes_rx_ratelimited_total: u64,
    /// Connections the per-client rate limit held back.
    pub conns_rx_ratelimited_total: u64,
    /// QUIC address discovery connections.
    pub qad_connections: u64,
    /// HTTP connections accepted.
    pub http_connections: u64,
}

impl Metrics {
    fn from_iroh(metrics: &iroh::Metrics) -> Self {
        Self {
            bytes_sent: metrics.bytes_sent.get(),
            bytes_recv: metrics.bytes_recv.get(),
            send_packets_sent: metrics.send_packets_sent.get(),
            send_packets_recv: metrics.send_packets_recv.get(),
            send_packets_dropped: metrics.send_packets_dropped.get(),
            accepts: metrics.accepts.get(),
            disconnects: metrics.disconnects.get(),
            unique_client_keys: metrics.unique_client_keys.get(),
            bytes_rx_ratelimited_total: metrics.bytes_rx_ratelimited_total.get(),
            conns_rx_ratelimited_total: metrics.conns_rx_ratelimited_total.get(),
            qad_connections: metrics.qad_connections.get(),
            http_connections: metrics.http_connections.get(),
        }
    }
}

/// How often [`CertMode::Reloading`] reads its files again.
pub const CERT_RELOAD_INTERVAL: Duration = iroh::DEFAULT_CERT_RELOAD_INTERVAL;

/// A rustls server configuration builder on `ring`, as iroh-relay uses.
pub fn server_config_builder()
-> Result<rustls::ConfigBuilder<rustls::ServerConfig, rustls::server::WantsServerCert>, Error> {
    Ok(rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| Error::Tls(error.to_string()))?
    .with_no_client_auth())
}

/// `tls`'s certificate as iroh-relay takes it.
async fn cert_config(tls: &TlsConfig) -> Result<iroh::CertConfig, Error> {
    Ok(match &tls.cert_mode {
        CertMode::Manual => iroh::CertConfig::Manual {
            server_config: Certificate::from_pem_files(tls.cert_path(), tls.key_path())?
                .server_config()?,
        },
        CertMode::Provided(certificate) => iroh::CertConfig::Manual {
            server_config: certificate.server_config()?,
        },
        CertMode::Reloading => {
            let builder = server_config_builder()?;
            let resolver = iroh::reloading_resolver(
                builder.crypto_provider(),
                tls.cert_path(),
                tls.key_path(),
                CERT_RELOAD_INTERVAL,
            )
            .await
            .map_err(|error| Error::Tls(format!("{error:#}")))?;
            iroh::CertConfig::Manual {
                server_config: builder.with_cert_resolver(resolver),
            }
        }
        CertMode::LetsEncrypt => {
            let acme = tls.acme_directory_url.clone().map_or_else(
                || iroh::AcmeConfig::letsencrypt(tls.prod_tls),
                iroh::AcmeConfig::new,
            );
            let contact = tls.contact.clone().unwrap_or_default();
            iroh::CertConfig::LetsEncrypt {
                acme_config: acme
                    .domains(tls.hostname.clone())
                    .contact(vec![format!("mailto:{contact}")])
                    .cache_path(tls.cert_dir()),
                server_config_builder: server_config_builder()?,
            }
        }
    })
}

/// `config` as iroh-relay's server configuration.
async fn build(config: RelayConfig) -> Result<iroh::ServerConfig, Error> {
    let metrics_addr = config.metrics_bind_addr();
    let https_addr = config.https_bind_addr();
    let quic_addr = config.quic_bind_addr();
    let (tls, mut quic) = match &config.tls {
        Some(tls_config) => {
            let cert = cert_config(tls_config).await?;
            let mut quic = quic_addr.map(iroh::QuicConfig::new);
            if tls_config.dangerous_http_only {
                // HTTP only; the certificate serves QUIC address discovery.
                if let Some(quic) = &mut quic {
                    let iroh::CertConfig::Manual { server_config } = cert else {
                        return Err(Error::Config(
                            "dangerous_http_only needs a certificate it can hand to QUIC address \
                             discovery (not Let's Encrypt)"
                                .into(),
                        ));
                    };
                    quic.server_config = Some(server_config);
                }
                (None, quic)
            } else {
                let https_addr = https_addr.ok_or_else(|| {
                    Error::Config("TLS is configured but has no HTTPS address".into())
                })?;
                (Some(iroh::TlsConfig::new(https_addr, cert)), quic)
            }
        }
        None => (None, None),
    };

    let mut limits = iroh::Limits::default();
    if let Some(configured) = &config.limits {
        limits.accept_conn_limit = configured.accept_conn_limit;
        limits.accept_conn_burst = configured.accept_conn_burst;
        limits.client_rx = configured.client_rx().map(|rx| {
            let mut limit = iroh::ClientRateLimit::new(rx.bytes_per_second);
            limit.max_burst_bytes = rx.max_burst_bytes;
            limit
        });
    }

    let mut server = iroh::ServerConfig::default();
    if config.enable_relay {
        let mut relay = iroh::RelayConfig::new(config.http_bind_addr());
        relay.tls = tls;
        relay.limits = limits;
        relay.key_cache_capacity = config.key_cache_capacity;
        relay.access = config.access.into_iroh();
        server.relay = Some(relay);
    } else if let (Some(quic), Some(tls)) = (quic.as_mut(), tls) {
        // Without the relay, QUIC address discovery still needs the
        // certificate the relay's HTTPS server would have carried.
        let iroh::CertConfig::Manual { server_config } = tls.cert else {
            return Err(Error::Config(
                "QUIC address discovery without relaying needs a certificate it can use directly \
                 (not Let's Encrypt)"
                    .into(),
            ));
        };
        quic.server_config = Some(server_config);
    }
    server.quic = quic;
    server.metrics_addr = metrics_addr;
    Ok(server)
}
