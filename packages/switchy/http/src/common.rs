//! What the native clients share: errors, proxies from the environment, and TLS setup.

use std::{io, sync::Arc};

use switchy_http_wire::{Scheme, Url, redirect};

/// Errors from the native clients.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The URL could not be parsed or is not http(s).
    #[error("invalid URL: {0}")]
    Url(switchy_http_wire::Error),
    /// The request was refused before sending (for example `https_only`).
    #[error("request refused: {0}")]
    Refused(&'static str),
    /// Resolving or connecting to the server failed.
    #[error("connect: {0}")]
    Connect(io::Error),
    /// The request may not connect to this address, the first that its host has.
    #[error("connecting to {0} is not allowed")]
    Address(std::net::IpAddr),
    /// The deadline or connect timeout elapsed.
    #[error("timed out")]
    Timeout,
    /// TLS setup or the handshake failed (including certificate verification).
    #[error("tls: {0}")]
    Tls(rustls::Error),
    /// Reading or writing the connection failed.
    #[error("io: {0}")]
    Io(io::Error),
    /// The server broke the protocol.
    #[error("protocol: {0}")]
    Protocol(switchy_http_wire::Error),
    /// A redirect could not be followed.
    #[error("redirect: {0}")]
    Redirect(redirect::Refusal),
    /// The HTTP/2 connection or stream failed (a reset, `GOAWAY`, or protocol error).
    #[error("HTTP/2: {0}")]
    Http2(String),
    /// The HTTP/3 connection or stream failed.
    #[error("HTTP/3: {0}")]
    Http3(String),
    /// The response body could not be content-decoded (`gzip`, `deflate`).
    #[error("content decoding: {0}")]
    ContentDecoding(String),
    /// The response status is a client or server error ([`Response::error_for_status`]).
    #[error("HTTP status {0}")]
    Status(u16),
}

impl Error {
    /// Whether a timeout elapsed.
    #[must_use]
    pub const fn is_timeout(&self) -> bool {
        matches!(self, Self::Timeout)
    }

    /// Whether connecting (resolving, TCP, proxy tunnel or TLS handshake) failed.
    #[must_use]
    pub const fn is_connect(&self) -> bool {
        matches!(self, Self::Connect(_) | Self::Tls(_))
    }

    /// Classify an I/O error from a connection: timeouts, protocol and TLS errors carried
    /// inside it get their own variants.
    #[must_use]
    pub fn io(error: io::Error) -> Self {
        if matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ) {
            return Self::Timeout;
        }
        if let Some(inner) = error.get_ref() {
            if let Some(wire) = inner.downcast_ref::<switchy_http_wire::Error>() {
                return Self::Protocol(*wire);
            }
            if let Some(tls) = inner.downcast_ref::<rustls::Error>() {
                return Self::Tls(tls.clone());
            }
        }
        Self::Io(error)
    }
}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Timeout => Self::new(io::ErrorKind::TimedOut, error),
            Error::Io(error) => error,
            other => Self::other(other),
        }
    }
}

/// A proxy from `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY`.
#[derive(Debug, Clone, Default)]
pub struct Proxies {
    pub http: Option<Url>,
    pub https: Option<Url>,
    pub no_proxy: Vec<String>,
}

fn env(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    })
}

impl Proxies {
    pub fn from_env() -> Self {
        let parse = |value: Option<String>| {
            value.and_then(|value| {
                let value = if value.contains("://") {
                    value
                } else {
                    format!("http://{value}")
                };
                Url::parse(&value)
                    .ok()
                    .filter(|url| url.scheme() == Scheme::Http)
            })
        };
        let all = env(&["ALL_PROXY", "all_proxy"]);
        // `HTTP_PROXY` is ignored in CGI environments (httpoxy), as curl and reqwest do.
        let cgi = std::env::var_os("REQUEST_METHOD").is_some();
        let http = if cgi {
            None
        } else {
            env(&["http_proxy", "HTTP_PROXY"])
        };
        Self {
            http: parse(http.or_else(|| all.clone())),
            https: parse(env(&["https_proxy", "HTTPS_PROXY"]).or(all)),
            no_proxy: env(&["no_proxy", "NO_PROXY"]).map_or_default(|list| {
                list.split(',')
                    .map(|entry| entry.trim().trim_start_matches('.').to_ascii_lowercase())
                    .filter(|entry| !entry.is_empty())
                    .collect()
            }),
        }
    }

    pub fn for_url(&self, url: &Url) -> Option<&Url> {
        let proxy = if url.scheme().is_secure() {
            self.https.as_ref()
        } else {
            self.http.as_ref()
        }?;
        let host = url.host_str();
        let excluded = self.no_proxy.iter().any(|entry| {
            entry == "*"
                || host == *entry
                || host
                    .strip_suffix(entry.as_str())
                    .is_some_and(|prefix| prefix.ends_with('.'))
        });
        (!excluded).then_some(proxy)
    }
}

/// The process's rustls crypto provider, or `ring` with the key exchange that browsers offer
/// first.
///
/// A client sends a key share of its first group only. A server that does not take that group
/// (many large sites take no P-384, the first of rustls's own list) asks for another, which
/// costs every connection a round trip more.
fn client_provider() -> Arc<rustls::crypto::CryptoProvider> {
    use rustls::crypto::ring;

    rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| {
            Arc::new(rustls::crypto::CryptoProvider {
                kx_groups: vec![
                    ring::kx_group::X25519,
                    ring::kx_group::SECP256R1,
                    ring::kx_group::SECP384R1,
                ],
                ..ring::default_provider()
            })
        })
}

/// A TLS client configuration that verifies servers against the operating system's trust
/// store, using the process's default `rustls` crypto provider (or `ring`).
///
/// # Errors
///
/// * [`Error::Tls`] if the platform verifier cannot be set up
pub fn platform_tls() -> Result<rustls::ClientConfig, Error> {
    use rustls_platform_verifier::BuilderVerifierExt as _;

    let mut config = rustls::ClientConfig::builder_with_provider(client_provider())
        .with_safe_default_protocol_versions()
        .map_err(Error::Tls)?
        .with_platform_verifier()
        .map_err(Error::Tls)?
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

pub fn proxy_authorization(proxy: &Url) -> Option<String> {
    if proxy.username().is_empty() {
        return None;
    }
    let decode = |text: &str| percent_decode(text);
    let credentials = format!(
        "{}:{}",
        decode(proxy.username()),
        decode(proxy.password().unwrap_or_default())
    );
    Some(format!(
        "Basic {}",
        switchy_http_wire::base64_encode(credentials.as_bytes())
    ))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = text.get(index + 1..index + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first group that `hello`, a record with a `ClientHello`, has a key share of.
    fn first_share(hello: &[u8]) -> Option<u16> {
        const KEY_SHARE: u16 = 51;
        let number = |at: usize| Some(u16::from_be_bytes([*hello.get(at)?, *hello.get(at + 1)?]));
        // The headers of the record and the message, the version and the random bytes.
        let mut at = 5 + 4 + 2 + 32;
        at += 1 + usize::from(*hello.get(at)?);
        at += 2 + usize::from(number(at)?);
        at += 1 + usize::from(*hello.get(at)?);
        at += 2;
        while number(at)? != KEY_SHARE {
            at += 4 + usize::from(number(at + 2)?);
        }
        number(at + 4 + 2)
    }

    /// Most servers take it, so they need not ask for another.
    #[test]
    fn clients_send_a_share_of_x25519() {
        let config = platform_tls().unwrap();
        let name = "example.com".try_into().unwrap();
        let mut client = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let mut hello = Vec::new();
        client.write_tls(&mut hello).unwrap();
        let x25519 = u16::from(rustls::NamedGroup::X25519);
        assert_eq!(first_share(&hello), Some(x25519));
    }
}
