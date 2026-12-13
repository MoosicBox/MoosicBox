//! TLS certificates held in memory: [`Certificate`].

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// A certificate chain and its private key, for
/// [`crate::CertMode::Provided`]. Clones share the key.
#[derive(Clone)]
pub struct Certificate {
    chain: Vec<CertificateDer<'static>>,
    key: Arc<PrivateKeyDer<'static>>,
}

impl fmt::Debug for Certificate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Certificate")
            .field("chain", &self.chain.len())
            .finish_non_exhaustive()
    }
}

impl Certificate {
    /// A new self-signed certificate for `names` (DNS names or IP
    /// addresses), with a new key. Clients must be told to trust it
    /// ([`Self::chain`]).
    ///
    /// # Errors
    ///
    /// * [`crate::Error::Tls`] when a name is not a valid subject name
    pub fn self_signed(
        names: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, crate::Error> {
        let names: Vec<String> = names.into_iter().map(Into::into).collect();
        let certified = rcgen::generate_simple_self_signed(names)
            .map_err(|error| crate::Error::Tls(error.to_string()))?;
        Ok(Self {
            chain: vec![certified.cert.der().clone()],
            key: Arc::new(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                certified.signing_key.serialize_der(),
            ))),
        })
    }

    /// A new self-signed certificate for loopback: `localhost`,
    /// `127.0.0.1` and `::1`.
    ///
    /// # Errors
    ///
    /// * [`crate::Error::Tls`] when the certificate cannot be generated
    pub fn self_signed_localhost() -> Result<Self, crate::Error> {
        Self::self_signed(["localhost", "127.0.0.1", "::1"])
    }

    /// The certificate chain (leaf first) and key in PEM.
    ///
    /// # Errors
    ///
    /// * [`crate::Error::Tls`] when either holds no certificate or key
    pub fn from_pem(chain: &[u8], key: &[u8]) -> Result<Self, crate::Error> {
        let chain = CertificateDer::pem_slice_iter(chain)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| crate::Error::Tls(format!("certificate chain: {error}")))?;
        if chain.is_empty() {
            return Err(crate::Error::Tls(
                "the certificate chain holds no certificate".into(),
            ));
        }
        let key = PrivateKeyDer::from_pem_slice(key)
            .map_err(|error| crate::Error::Tls(format!("private key: {error}")))?;
        Ok(Self::from_der(chain, key))
    }

    /// The PEM certificate chain and key in these files.
    ///
    /// # Errors
    ///
    /// * [`crate::Error::Read`] when a file cannot be read
    /// * [`crate::Error::Tls`] when either holds no certificate or key
    pub fn from_pem_files(
        chain: impl AsRef<Path>,
        key: impl AsRef<Path>,
    ) -> Result<Self, crate::Error> {
        let read = |path: &Path| {
            std::fs::read(path).map_err(|source| crate::Error::Read {
                path: path.to_path_buf(),
                source,
            })
        };
        Self::from_pem(&read(chain.as_ref())?, &read(key.as_ref())?)
    }

    /// The certificate chain (leaf first) and key in DER.
    #[must_use]
    pub fn from_der(chain: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static>) -> Self {
        Self {
            chain,
            key: Arc::new(key),
        }
    }

    /// The chain, leaf first: what a client trusts to reach a relay with
    /// a self-signed certificate.
    #[must_use]
    pub fn chain(&self) -> &[CertificateDer<'static>] {
        &self.chain
    }

    /// The chain in PEM, leaf first.
    #[must_use]
    pub fn chain_pem(&self) -> String {
        self.chain
            .iter()
            .map(|cert| pem("CERTIFICATE", cert))
            .collect()
    }

    /// A rustls server configuration serving this certificate.
    pub(crate) fn server_config(&self) -> Result<rustls::ServerConfig, crate::Error> {
        crate::server::server_config_builder()?
            .with_single_cert(self.chain.clone(), self.key.clone_key())
            .map_err(|error| crate::Error::Tls(error.to_string()))
    }
}

/// `der` as a PEM block labelled `label`.
fn pem(label: &str, der: &[u8]) -> String {
    use base64::Engine as _;

    let base64 = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in base64.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(line));
        out.push('\n');
    }
    out.push_str("-----END ");
    out.push_str(label);
    out.push_str("-----\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_self_signed_certificate_round_trips_through_pem() {
        let certificate = Certificate::self_signed_localhost().unwrap();
        let pem = certificate.chain_pem();
        assert!(pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
        let parsed = CertificateDer::pem_slice_iter(pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(parsed, certificate.chain());
    }

    #[test]
    fn a_pem_without_certificates_is_refused() {
        assert!(matches!(
            Certificate::from_pem(b"", b""),
            Err(crate::Error::Tls(_))
        ));
    }
}
