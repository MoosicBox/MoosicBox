//! What a relay serves, where, and to whom: [`RelayConfig`].
//!
//! The configuration has iroh-relay's TOML shape (with the `serde`
//! feature it reads and writes the same files), plus what only code can
//! say: an in-memory certificate ([`CertMode::Provided`]) and a custom
//! access policy ([`Access::Custom`]).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
#[cfg(feature = "toml")]
use std::path::Path;
use std::path::PathBuf;

use crate::access::Access;
use crate::cert::Certificate;

/// The HTTP port a relay binds by default.
pub const DEFAULT_HTTP_PORT: u16 = iroh_relay::defaults::DEFAULT_HTTP_PORT;
/// The HTTPS port a relay binds by default.
pub const DEFAULT_HTTPS_PORT: u16 = iroh_relay::defaults::DEFAULT_HTTPS_PORT;
/// The UDP port QUIC address discovery binds by default.
pub const DEFAULT_QUIC_PORT: u16 = iroh_relay::defaults::DEFAULT_RELAY_QUIC_PORT;
/// The port the metrics endpoint binds by default.
pub const DEFAULT_METRICS_PORT: u16 = iroh_relay::defaults::DEFAULT_METRICS_PORT;

/// Everything a relay server is started with ([`crate::Relay::spawn`]).
///
/// Its defaults are iroh-relay's, so a TOML file means the same thing to
/// both: relaying on, plain HTTP on `[::]:80`, no TLS, no QUIC address
/// discovery, no rate limits, metrics on `[::]:9090`, open to everyone.
/// [`Self::local`] and [`Self::local_tls`] are loopback relays for tests.
///
/// ```rust
/// use std::num::NonZeroU32;
/// use switchy_relay::{Access, Limits, RateLimit, RelayConfig};
///
/// // A relay behind a proxy that terminates TLS, rate limiting each client.
/// let config = RelayConfig::new()
///     .with_http_bind_addr("[::]:8080".parse().unwrap())
///     .without_metrics()
///     .with_limits(Limits::new().with_client_rx(
///         RateLimit::new(NonZeroU32::new(4 * 1024 * 1024).unwrap())
///             .with_max_burst_bytes(NonZeroU32::new(16 * 1024 * 1024).unwrap()),
///     ))
///     .with_access(Access::Everyone);
/// assert!(config.check().is_ok());
/// ```
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct RelayConfig {
    /// Whether to relay traffic between endpoints. Without it only QUIC
    /// address discovery runs (when enabled): a hole-punching helper that
    /// carries no data.
    pub enable_relay: bool,
    /// Where the HTTP server binds; `None` is `[::]:80`. Without
    /// [`Self::tls`] every service is served here; with it, only the
    /// captive portal check (`/generate_204`).
    pub http_bind_addr: Option<SocketAddr>,
    /// HTTPS (and the certificate QUIC address discovery uses); `None`
    /// serves plain HTTP only.
    pub tls: Option<TlsConfig>,
    /// Whether to run QUIC address discovery (QAD, iroh's successor to
    /// STUN): endpoints learn their public address from it over QUIC. It
    /// needs [`Self::tls`].
    pub enable_quic_addr_discovery: bool,
    /// Rate limits; `None` limits nothing.
    pub limits: Option<Limits>,
    /// Whether to serve Prometheus metrics over HTTP.
    pub enable_metrics: bool,
    /// Where metrics are served; `None` is the HTTP address's IP on
    /// [`DEFAULT_METRICS_PORT`].
    pub metrics_bind_addr: Option<SocketAddr>,
    /// How many endpoint keys the relay caches; `None` is iroh's default.
    pub key_cache_capacity: Option<usize>,
    /// Which endpoints may relay through it.
    pub access: Access,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            enable_relay: true,
            http_bind_addr: None,
            tls: None,
            enable_quic_addr_discovery: false,
            limits: None,
            enable_metrics: true,
            metrics_bind_addr: None,
            key_cache_capacity: None,
            access: Access::Everyone,
        }
    }
}

impl RelayConfig {
    /// iroh-relay's defaults (see [`RelayConfig`]).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A relay on loopback for tests and examples: plain HTTP on
    /// `127.0.0.1` at a free port, no metrics, open to everyone.
    ///
    /// iroh endpoints (and `switchy_p2p`'s) accept `http://` relay URLs
    /// with no certificate to trust; what they relay is end-to-end
    /// encrypted QUIC either way.
    #[must_use]
    pub fn local() -> Self {
        Self {
            http_bind_addr: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
            enable_metrics: false,
            ..Self::default()
        }
    }

    /// A relay on loopback over HTTPS with `certificate` (see
    /// [`Certificate::self_signed`]), with QUIC address discovery, each on
    /// a free port; no metrics, open to everyone.
    ///
    /// Clients must trust `certificate`: iroh's endpoint builder takes it
    /// as a custom root (`CaTlsConfig::custom_roots`).
    #[must_use]
    pub fn local_tls(certificate: Certificate) -> Self {
        let any = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        Self {
            http_bind_addr: Some(any),
            tls: Some(
                TlsConfig::provided(certificate)
                    .with_https_bind_addr(any)
                    .with_quic_bind_addr(any),
            ),
            enable_quic_addr_discovery: true,
            enable_metrics: false,
            ..Self::default()
        }
    }

    /// This configuration relaying (`true`, the default) or only running
    /// QUIC address discovery (`false`).
    #[must_use]
    pub const fn with_relay(mut self, enable: bool) -> Self {
        self.enable_relay = enable;
        self
    }

    /// This configuration with its HTTP server on `addr`.
    #[must_use]
    pub const fn with_http_bind_addr(mut self, addr: SocketAddr) -> Self {
        self.http_bind_addr = Some(addr);
        self
    }

    /// This configuration serving HTTPS as `tls` says.
    #[must_use]
    pub fn with_tls(mut self, tls: TlsConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// This configuration with QUIC address discovery on or off (it needs
    /// TLS).
    #[must_use]
    pub const fn with_quic_addr_discovery(mut self, enable: bool) -> Self {
        self.enable_quic_addr_discovery = enable;
        self
    }

    /// This configuration with `limits`.
    #[must_use]
    pub const fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// This configuration serving metrics on `addr`.
    #[must_use]
    pub const fn with_metrics_bind_addr(mut self, addr: SocketAddr) -> Self {
        self.enable_metrics = true;
        self.metrics_bind_addr = Some(addr);
        self
    }

    /// This configuration serving no metrics endpoint (they are still
    /// counted: [`crate::RelayHandle::metrics`]).
    #[must_use]
    pub const fn without_metrics(mut self) -> Self {
        self.enable_metrics = false;
        self
    }

    /// This configuration caching `capacity` endpoint keys.
    #[must_use]
    pub const fn with_key_cache_capacity(mut self, capacity: usize) -> Self {
        self.key_cache_capacity = Some(capacity);
        self
    }

    /// This configuration admitting endpoints as `access` says.
    #[must_use]
    pub fn with_access(mut self, access: Access) -> Self {
        self.access = access;
        self
    }

    /// Where the HTTP server binds.
    #[must_use]
    pub fn http_bind_addr(&self) -> SocketAddr {
        self.http_bind_addr
            .unwrap_or_else(|| SocketAddr::from((Ipv6Addr::UNSPECIFIED, DEFAULT_HTTP_PORT)))
    }

    /// Where the metrics endpoint binds, when it is enabled.
    #[must_use]
    pub fn metrics_bind_addr(&self) -> Option<SocketAddr> {
        self.enable_metrics.then(|| {
            self.metrics_bind_addr.unwrap_or_else(|| {
                SocketAddr::new(self.http_bind_addr().ip(), DEFAULT_METRICS_PORT)
            })
        })
    }

    /// Where the HTTPS server binds, with TLS.
    #[must_use]
    pub fn https_bind_addr(&self) -> Option<SocketAddr> {
        self.tls.as_ref().map(|tls| {
            tls.https_bind_addr
                .unwrap_or_else(|| SocketAddr::new(self.http_bind_addr().ip(), DEFAULT_HTTPS_PORT))
        })
    }

    /// Where QUIC address discovery binds, when it is enabled (with TLS).
    #[must_use]
    pub fn quic_bind_addr(&self) -> Option<SocketAddr> {
        if !self.enable_quic_addr_discovery {
            return None;
        }
        let tls = self.tls.as_ref()?;
        Some(tls.quic_bind_addr.unwrap_or_else(|| {
            let ip: IpAddr = self
                .https_bind_addr()
                .map_or_else(|| self.http_bind_addr().ip(), |addr| addr.ip());
            SocketAddr::new(ip, DEFAULT_QUIC_PORT)
        }))
    }

    /// Check the configuration as [`crate::Relay::spawn`] does before
    /// reading certificates or binding anything.
    ///
    /// # Errors
    ///
    /// * [`crate::Error::Config`] when QUIC address discovery is on without TLS
    /// * [`crate::Error::Config`] when neither relaying nor QUIC address discovery is on
    /// * [`crate::Error::Config`] for Let's Encrypt without a hostname or contact, or
    ///   with [`TlsConfig::dangerous_http_only`]
    /// * [`crate::Error::Config`] for a shared-token access list that is empty or has an
    ///   empty token
    pub fn check(&self) -> Result<(), crate::Error> {
        if self.enable_quic_addr_discovery && self.tls.is_none() {
            return Err(crate::Error::Config(
                "QUIC address discovery needs TLS (a `tls` section)".into(),
            ));
        }
        if !self.enable_relay && !self.enable_quic_addr_discovery {
            return Err(crate::Error::Config(
                "neither relaying nor QUIC address discovery is enabled".into(),
            ));
        }
        if let Some(tls) = &self.tls {
            tls.check()?;
        }
        self.access.check()
    }

    /// The configuration a TOML file in iroh-relay's format describes.
    ///
    /// # Errors
    ///
    /// * [`crate::Error::Toml`] when `text` is not such a file
    #[cfg(feature = "toml")]
    pub fn from_toml(text: &str) -> Result<Self, crate::Error> {
        Ok(toml::from_str(text)?)
    }

    /// The configuration in TOML, in iroh-relay's format.
    ///
    /// # Errors
    ///
    /// * [`crate::Error::Config`] for what TOML cannot hold: a provided certificate
    ///   ([`CertMode::Provided`]) or a custom access policy ([`Access::Custom`])
    #[cfg(feature = "toml")]
    pub fn to_toml(&self) -> Result<String, crate::Error> {
        toml::to_string(self).map_err(|error| crate::Error::Config(error.to_string()))
    }

    /// Read a TOML file in iroh-relay's format ([`Self::from_toml`]).
    ///
    /// # Errors
    ///
    /// * [`crate::Error::Read`] when the file cannot be read
    /// * [`crate::Error::Toml`] when it is not such a file
    #[cfg(feature = "toml")]
    pub fn load(path: impl AsRef<Path>) -> Result<Self, crate::Error> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|source| crate::Error::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml(&text)
    }
}

/// How a relay gets its certificate.
///
/// In TOML (`tls.cert_mode`) these are `"Manual"`, `"LetsEncrypt"` and
/// `"Reloading"`, as in iroh-relay; [`Self::Provided`] exists only in code.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CertMode {
    /// A PEM certificate chain and key read from files once, at start
    /// ([`TlsConfig::cert_path`], [`TlsConfig::key_path`]).
    #[default]
    Manual,
    /// Certificates from Let's Encrypt (or another ACME directory, see
    /// [`TlsConfig::acme_directory_url`]) for [`TlsConfig::hostname`],
    /// cached in [`TlsConfig::cert_dir`].
    LetsEncrypt,
    /// Like [`Self::Manual`], read again every few minutes so a renewed
    /// certificate is picked up without a restart.
    Reloading,
    /// This certificate, held in memory.
    #[cfg_attr(feature = "serde", serde(skip))]
    Provided(Certificate),
}

/// A relay's HTTPS server and certificate (the TOML `tls` section).
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct TlsConfig {
    /// Where the HTTPS server binds; `None` is the HTTP address's IP on
    /// [`DEFAULT_HTTPS_PORT`].
    pub https_bind_addr: Option<SocketAddr>,
    /// Where QUIC address discovery binds; `None` is the HTTPS address's
    /// IP on [`DEFAULT_QUIC_PORT`].
    pub quic_bind_addr: Option<SocketAddr>,
    /// The hostnames to get Let's Encrypt certificates for (a string or a
    /// list in TOML).
    #[cfg_attr(
        feature = "serde",
        serde(deserialize_with = "crate::config::one_or_many")
    )]
    pub hostname: Vec<String>,
    /// How the certificate is obtained.
    pub cert_mode: CertMode,
    /// Where Let's Encrypt certificates are cached, and where manual ones
    /// are read from by default; `None` is the working directory.
    pub cert_dir: Option<PathBuf>,
    /// The PEM certificate chain to read; `None` is
    /// `<cert_dir>/default.crt`.
    pub manual_cert_path: Option<PathBuf>,
    /// The PEM private key to read; `None` is `<cert_dir>/default.key`.
    pub manual_key_path: Option<PathBuf>,
    /// Let's Encrypt's production directory (`true`, the default) or its
    /// staging one.
    pub prod_tls: bool,
    /// The contact email for Let's Encrypt.
    pub contact: Option<String>,
    /// An ACME directory to use instead of Let's Encrypt's (iroh-relay
    /// reads it from `IROH_RELAY_ACME_URL`).
    pub acme_directory_url: Option<String>,
    /// Serve plain HTTP even though TLS is configured, using the
    /// certificate for QUIC address discovery only (iroh-relay's `--dev`).
    /// Never set this for a real deployment.
    pub dangerous_http_only: bool,
}

impl Default for TlsConfig {
    fn default() -> Self {
        Self {
            https_bind_addr: None,
            quic_bind_addr: None,
            hostname: Vec::new(),
            cert_mode: CertMode::Manual,
            cert_dir: None,
            manual_cert_path: None,
            manual_key_path: None,
            prod_tls: true,
            contact: None,
            acme_directory_url: None,
            dangerous_http_only: false,
        }
    }
}

impl TlsConfig {
    /// TLS with a PEM certificate chain and key read from files at start.
    #[must_use]
    pub fn manual(cert_path: impl Into<PathBuf>, key_path: impl Into<PathBuf>) -> Self {
        Self {
            cert_mode: CertMode::Manual,
            manual_cert_path: Some(cert_path.into()),
            manual_key_path: Some(key_path.into()),
            ..Self::default()
        }
    }

    /// TLS with a PEM certificate chain and key read from files and read
    /// again periodically, so renewals need no restart.
    #[must_use]
    pub fn reloading(cert_path: impl Into<PathBuf>, key_path: impl Into<PathBuf>) -> Self {
        Self {
            cert_mode: CertMode::Reloading,
            ..Self::manual(cert_path, key_path)
        }
    }

    /// TLS with Let's Encrypt certificates for `hostnames`, registered to
    /// `contact` (an email address) and cached in `cache_dir`.
    #[must_use]
    pub fn lets_encrypt(
        hostnames: impl IntoIterator<Item = impl Into<String>>,
        contact: impl Into<String>,
        cache_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            cert_mode: CertMode::LetsEncrypt,
            hostname: hostnames.into_iter().map(Into::into).collect(),
            contact: Some(contact.into()),
            cert_dir: Some(cache_dir.into()),
            ..Self::default()
        }
    }

    /// TLS with `certificate`, held in memory.
    #[must_use]
    pub fn provided(certificate: Certificate) -> Self {
        Self {
            cert_mode: CertMode::Provided(certificate),
            ..Self::default()
        }
    }

    /// This configuration with its HTTPS server on `addr`.
    #[must_use]
    pub const fn with_https_bind_addr(mut self, addr: SocketAddr) -> Self {
        self.https_bind_addr = Some(addr);
        self
    }

    /// This configuration with QUIC address discovery on `addr`.
    #[must_use]
    pub const fn with_quic_bind_addr(mut self, addr: SocketAddr) -> Self {
        self.quic_bind_addr = Some(addr);
        self
    }

    /// This configuration using Let's Encrypt's staging directory.
    #[must_use]
    pub const fn with_staging(mut self) -> Self {
        self.prod_tls = false;
        self
    }

    /// This configuration getting certificates from the ACME directory at
    /// `url` instead of Let's Encrypt's.
    #[must_use]
    pub fn with_acme_directory_url(mut self, url: impl Into<String>) -> Self {
        self.acme_directory_url = Some(url.into());
        self
    }

    /// The directory certificates are cached in or read from.
    #[must_use]
    pub fn cert_dir(&self) -> PathBuf {
        self.cert_dir.clone().unwrap_or_else(|| PathBuf::from("."))
    }

    /// The certificate chain file of [`CertMode::Manual`] and
    /// [`CertMode::Reloading`].
    #[must_use]
    pub fn cert_path(&self) -> PathBuf {
        self.manual_cert_path
            .clone()
            .unwrap_or_else(|| self.cert_dir().join("default.crt"))
    }

    /// The private key file of [`CertMode::Manual`] and
    /// [`CertMode::Reloading`].
    #[must_use]
    pub fn key_path(&self) -> PathBuf {
        self.manual_key_path
            .clone()
            .unwrap_or_else(|| self.cert_dir().join("default.key"))
    }

    fn check(&self) -> Result<(), crate::Error> {
        if matches!(self.cert_mode, CertMode::LetsEncrypt) {
            if self.hostname.is_empty() {
                return Err(crate::Error::Config(
                    "Let's Encrypt needs at least one hostname".into(),
                ));
            }
            if self.contact.is_none() {
                return Err(crate::Error::Config(
                    "Let's Encrypt needs a contact email".into(),
                ));
            }
            if self.dangerous_http_only {
                return Err(crate::Error::Config(
                    "Let's Encrypt cannot be used with dangerous_http_only".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Rate limits (the TOML `limits` section).
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct Limits {
    /// New connections accepted per second. iroh-relay 1.5 reads but does
    /// not enforce it.
    pub accept_conn_limit: Option<f64>,
    /// New connections accepted in a burst. iroh-relay 1.5 reads but does
    /// not enforce it.
    pub accept_conn_burst: Option<usize>,
    /// Limits on each client.
    pub client: Option<ClientLimits>,
}

impl Limits {
    /// No limits.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// These limits with each client's incoming traffic limited to `rx`.
    #[must_use]
    pub const fn with_client_rx(mut self, rx: RateLimit) -> Self {
        self.client = Some(ClientLimits { rx: Some(rx) });
        self
    }

    /// These limits with new connections limited to `per_second`, in
    /// bursts of `burst` (iroh-relay 1.5 does not enforce these yet).
    #[must_use]
    pub const fn with_accept_conn(mut self, per_second: f64, burst: usize) -> Self {
        self.accept_conn_limit = Some(per_second);
        self.accept_conn_burst = Some(burst);
        self
    }

    /// Each client's incoming rate limit, if any.
    #[must_use]
    pub fn client_rx(&self) -> Option<RateLimit> {
        self.client.as_ref().and_then(|client| client.rx)
    }
}

/// Limits on each client (the TOML `limits.client` section).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct ClientLimits {
    /// What the relay reads from each client.
    pub rx: Option<RateLimit>,
}

/// A token-bucket byte rate (the TOML `limits.client.rx` section): a
/// steady rate, and a burst it may exceed it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RateLimit {
    /// The steady rate, in bytes per second.
    pub bytes_per_second: NonZeroU32,
    /// The most bytes read in one burst; `None` is iroh's default.
    #[cfg_attr(feature = "serde", serde(default))]
    pub max_burst_bytes: Option<NonZeroU32>,
}

impl RateLimit {
    /// `bytes_per_second`, with iroh's default burst.
    #[must_use]
    pub const fn new(bytes_per_second: NonZeroU32) -> Self {
        Self {
            bytes_per_second,
            max_burst_bytes: None,
        }
    }

    /// This rate with bursts of up to `bytes`.
    #[must_use]
    pub const fn with_max_burst_bytes(mut self, bytes: NonZeroU32) -> Self {
        self.max_burst_bytes = Some(bytes);
        self
    }
}

/// A string or a list of strings, as iroh-relay reads `tls.hostname`.
#[cfg(feature = "serde")]
fn one_or_many<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(
        match <OneOrMany as serde::Deserialize>::deserialize(deserializer)? {
            OneOrMany::One(one) => vec![one],
            OneOrMany::Many(many) => many,
        },
    )
}
