//! Reqwest HTTP client backend implementation.
//!
//! This module provides a production-ready HTTP client backend using the `reqwest` crate.
//! It implements the generic HTTP traits defined in the parent module, allowing real network
//! requests to be made.
//!
//! This module is only available when the `reqwest` feature is enabled.
//!
//! # Usage
//!
//! Use the exported types from the parent crate (`switchy_http::Client`, etc.) rather than
//! accessing this module directly. The parent crate automatically selects the appropriate
//! backend based on enabled features.

use std::{collections::BTreeMap, marker::PhantomData, sync::LazyLock, time::Duration};

use async_trait::async_trait;
use bytes::Bytes;
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, pem::PemObject as _},
};

use crate::{
    Error, GenericClient, GenericClientBuilder, GenericRequestBuilder, GenericResponse, Method,
    StatusCode,
};

/// The certificate authorities (DER) to trust on top of the operating system's, from the PEM
/// file that the environment variable `EXTRA_CA_FILE` names, if any.
///
/// Every client of this module trusts them. This is for those who make TLS connections in
/// other ways. The file is read once. What can't be used of it is logged and left out,
/// which only makes for fewer servers that are trusted.
///
/// Without effect on Android, where the system has to know them.
#[must_use]
pub fn extra_ca_certificates() -> &'static [Vec<u8>] {
    static CERTIFICATES: LazyLock<Vec<Vec<u8>>> = LazyLock::new(|| {
        let Some(path) = std::env::var_os("EXTRA_CA_FILE").filter(|path| !path.is_empty()) else {
            return vec![];
        };
        if cfg!(target_os = "android") {
            log::warn!("EXTRA_CA_FILE has no effect on Android; add the CA to the system");
            return vec![];
        }
        match std::fs::read(&path) {
            Ok(pem) => valid_certificates(&pem),
            Err(e) => {
                log::error!("Can't read EXTRA_CA_FILE {}: {e}", path.display());
                vec![]
            }
        }
    });
    &CERTIFICATES
}

/// The certificates in `pem` that a client can take.
fn valid_certificates(pem: &[u8]) -> Vec<Vec<u8>> {
    let mut store = RootCertStore::empty();
    let mut certificates = vec![];
    for (index, certificate) in CertificateDer::pem_slice_iter(pem).enumerate() {
        let number = index + 1;
        match certificate {
            Ok(certificate) => match store.add(certificate.clone()) {
                Ok(()) => certificates.push(certificate.to_vec()),
                Err(e) => log::error!("Certificate {number} in EXTRA_CA_FILE is invalid: {e}"),
            },
            Err(e) => log::error!("Can't read certificate {number} in EXTRA_CA_FILE: {e}"),
        }
    }
    if certificates.is_empty() {
        log::error!("EXTRA_CA_FILE has no certificate that can be used. It has to be a PEM file");
    }
    certificates
}

/// Reqwest HTTP client wrapper.
///
/// This client wraps a `reqwest::Client` to provide the generic HTTP client interface
/// for making real network requests.
pub struct Client(reqwest::Client);

impl Client {
    /// Create a new reqwest HTTP client wrapper.
    #[must_use]
    pub const fn new(client: reqwest::Client) -> Self {
        Self(client)
    }
}

impl GenericClient<crate::ReqwestRequestBuilder> for Client {
    fn request(&self, method: Method, url: &str) -> crate::ReqwestRequestBuilder {
        crate::RequestBuilderWrapper(
            RequestBuilder(Some(self.0.request(method.into(), url))),
            PhantomData,
        )
    }
}

/// Builder for constructing a reqwest HTTP client.
///
/// Options left unset keep `reqwest`'s defaults (no timeouts, no `User-Agent`).
#[derive(Debug, Default)]
pub struct ClientBuilder {
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    user_agent: Option<String>,
    root_certificates: Option<Vec<u8>>,
}

impl ClientBuilder {
    const fn empty() -> Self {
        Self {
            timeout: None,
            connect_timeout: None,
            user_agent: None,
            root_certificates: None,
        }
    }
}

impl crate::ReqwestClientBuilder {
    /// Create a new client builder for configuring the reqwest HTTP client.
    #[must_use]
    pub const fn new() -> Self {
        Self(ClientBuilder::empty(), PhantomData, PhantomData)
    }
}

impl GenericClientBuilder<crate::ReqwestRequestBuilder, crate::ReqwestClient> for ClientBuilder {
    fn timeout(&mut self, timeout: Duration) {
        self.timeout = Some(timeout);
    }

    fn connect_timeout(&mut self, timeout: Duration) {
        self.connect_timeout = Some(timeout);
    }

    fn user_agent(&mut self, user_agent: &str) {
        self.user_agent = Some(user_agent.to_owned());
    }

    fn root_certificates(&mut self, pem: &[u8]) {
        self.root_certificates = Some(pem.to_vec());
    }

    fn build(self) -> Result<crate::ReqwestClient, Error> {
        let mut builder = reqwest::Client::builder();
        if let Some(timeout) = self.timeout {
            builder = builder.timeout(timeout);
        }
        if let Some(timeout) = self.connect_timeout {
            builder = builder.connect_timeout(timeout);
        }
        if let Some(user_agent) = self.user_agent {
            builder = builder.user_agent(user_agent);
        }
        for certificate in extra_ca_certificates() {
            builder = builder.tls_certs_merge([reqwest::Certificate::from_der(certificate)?]);
        }
        if let Some(pem) = self.root_certificates {
            builder = builder.tls_certs_merge(reqwest::Certificate::from_pem_bundle(&pem)?);
        }
        Ok(crate::ClientWrapper(Client(builder.build()?), PhantomData))
    }
}

/// Request builder for reqwest HTTP client.
///
/// This builder wraps a `reqwest::RequestBuilder` and provides methods for configuring
/// HTTP requests before sending them.
pub struct RequestBuilder(Option<reqwest::RequestBuilder>);

#[async_trait]
impl GenericRequestBuilder<crate::ReqwestResponse> for RequestBuilder {
    fn header(&mut self, name: &str, value: &str) {
        let builder = self.0.take().unwrap();
        self.0 = Some(builder.header(name, value));
    }

    fn query_param(&mut self, name: &str, value: &str) {
        let builder = self.0.take().unwrap();
        self.0 = Some(builder.query(&[(name, value)]));
    }

    fn query_param_opt(&mut self, name: &str, value: Option<&str>) {
        if let Some(value) = value {
            self.query_param(name, value);
        }
    }

    fn query_params(&mut self, params: &[(&str, &str)]) {
        for (key, value) in params {
            self.query_param(key, value);
        }
    }

    fn body(&mut self, body: Bytes) {
        let builder = self.0.take().unwrap();
        self.0 = Some(builder.body(body));
    }

    fn timeout(&mut self, timeout: Duration) {
        let builder = self.0.take().unwrap();
        self.0 = Some(builder.timeout(timeout));
    }

    async fn send(&mut self) -> Result<crate::ReqwestResponse, Error> {
        let builder = self.0.take().unwrap();
        Ok(crate::ResponseWrapper(Response {
            headers: None,
            inner: Some(builder.send().await?),
        }))
    }
}

/// HTTP response from reqwest client.
///
/// This response wraps a `reqwest::Response` and provides methods for accessing
/// the response status, headers, and body in various formats.
pub struct Response {
    headers: Option<BTreeMap<String, String>>,
    inner: Option<reqwest::Response>,
}

#[async_trait]
impl GenericResponse for Response {
    fn status(&self) -> StatusCode {
        self.inner.as_ref().unwrap().status().into()
    }

    fn headers(&mut self) -> &BTreeMap<String, String> {
        if self.headers.is_none() {
            self.headers = Some(headers_to_btree(self.inner.as_ref().unwrap().headers()));
        }

        self.headers.as_ref().unwrap()
    }

    fn header_values(&mut self, name: &str) -> Vec<String> {
        header_values(self.inner.as_ref().unwrap().headers(), name)
    }

    async fn text(&mut self) -> Result<String, Error> {
        let response = self.inner.take().unwrap();
        Ok(response.text().await?)
    }

    async fn bytes(&mut self) -> Result<Bytes, Error> {
        let response = self.inner.take().unwrap();
        Ok(response.bytes().await?)
    }

    #[cfg(feature = "stream")]
    fn bytes_stream(
        &mut self,
    ) -> std::pin::Pin<Box<dyn futures_core::Stream<Item = Result<Bytes, Error>> + Send>> {
        use futures_util::TryStreamExt as _;

        let response = self.inner.take().unwrap();
        Box::pin(response.bytes_stream().map_err(Into::into))
    }
}

/// Every UTF-8 value of the header `name` (case-insensitive), in order.
fn header_values(headers: &reqwest::header::HeaderMap, name: &str) -> Vec<String> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(ToString::to_string)
        .collect()
}

fn headers_to_btree(value: &reqwest::header::HeaderMap) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();

    for (key, value) in value {
        if let Ok(value) = value.to_str() {
            headers.insert(key.to_string(), value.to_string());
        }
    }

    headers
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderValue;

    use super::*;

    #[test_log::test]
    fn test_headers_to_btree_empty() {
        let header_map = reqwest::header::HeaderMap::new();
        let result = headers_to_btree(&header_map);
        assert!(result.is_empty());
    }

    #[test_log::test]
    fn test_headers_to_btree_single_header() {
        let mut header_map = reqwest::header::HeaderMap::new();
        header_map.insert("content-type", "application/json".parse().unwrap());
        let result = headers_to_btree(&header_map);
        assert_eq!(result.len(), 1);
        assert_eq!(
            result.get("content-type"),
            Some(&"application/json".to_string())
        );
    }

    #[test_log::test]
    fn test_headers_to_btree_multiple_headers() {
        let mut header_map = reqwest::header::HeaderMap::new();
        header_map.insert("content-type", "application/json".parse().unwrap());
        header_map.insert("authorization", "Bearer token".parse().unwrap());
        let result = headers_to_btree(&header_map);
        assert_eq!(result.len(), 2);
        assert_eq!(
            result.get("content-type"),
            Some(&"application/json".to_string())
        );
        assert_eq!(
            result.get("authorization"),
            Some(&"Bearer token".to_string())
        );
    }

    #[test_log::test]
    fn test_headers_to_btree_sorted_order() {
        let mut header_map = reqwest::header::HeaderMap::new();
        header_map.insert("zebra", "value1".parse().unwrap());
        header_map.insert("alpha", "value2".parse().unwrap());
        header_map.insert("middle", "value3".parse().unwrap());
        let result = headers_to_btree(&header_map);
        let keys: Vec<&String> = result.keys().collect();
        assert_eq!(keys, vec!["alpha", "middle", "zebra"]);
    }

    #[test_log::test]
    fn test_headers_to_btree_skips_non_utf8_values() {
        let mut header_map = reqwest::header::HeaderMap::new();
        // Add a valid UTF-8 header
        header_map.insert("valid", "utf8-value".parse().unwrap());
        // Add a header with non-UTF8 bytes (to_str() will return Err)
        let non_utf8_value = HeaderValue::from_bytes(&[0x80, 0x81, 0x82]).unwrap();
        header_map.insert("invalid", non_utf8_value);
        // Add another valid header
        header_map.insert("also-valid", "another-value".parse().unwrap());

        let result = headers_to_btree(&header_map);

        // Only the valid UTF-8 headers should be present
        assert_eq!(result.len(), 2);
        assert_eq!(result.get("valid"), Some(&"utf8-value".to_string()));
        assert_eq!(result.get("also-valid"), Some(&"another-value".to_string()));
        // The invalid header should be skipped
        assert!(!result.contains_key("invalid"));
    }

    #[test_log::test]
    fn test_header_values_keeps_every_repeated_value_in_order() {
        let mut header_map = reqwest::header::HeaderMap::new();
        header_map.append("set-cookie", "a=1; Path=/".parse().unwrap());
        header_map.append("set-cookie", "b=2; Path=/".parse().unwrap());
        header_map.append(
            "set-cookie",
            HeaderValue::from_bytes(&[0x80, 0x81]).unwrap(),
        );
        header_map.insert("content-type", "text/plain".parse().unwrap());

        assert_eq!(
            header_values(&header_map, "Set-Cookie"),
            vec!["a=1; Path=/".to_string(), "b=2; Path=/".to_string()]
        );
        assert_eq!(
            header_values(&header_map, "content-type"),
            vec!["text/plain".to_string()]
        );
        assert_eq!(header_values(&header_map, "missing"), Vec::<String>::new());
        // The map keeps one value per name.
        assert_eq!(headers_to_btree(&header_map).len(), 2);
    }

    #[test_log::test]
    fn test_client_new() {
        let reqwest_client = reqwest::Client::new();
        let _client = Client::new(reqwest_client);
        // If we get here without panic, the test passes
    }

    #[test_log::test]
    fn test_client_builder_build() {
        let builder = ClientBuilder::default();
        let result =
            GenericClientBuilder::<crate::ReqwestRequestBuilder, crate::ReqwestClient>::build(
                builder,
            );
        assert!(result.is_ok());
    }

    /// Run `future` on a Tokio runtime, which reqwest needs whatever backend the build
    /// selects (the simulator, with `--all-features`).
    fn on_tokio<F: std::future::Future>(future: F) -> F::Output {
        switchy_async::GenericRuntime::block_on(
            &switchy_async::tokio::runtime::Runtime::new(),
            future,
        )
    }

    /// Accepts connections on a local port and never responds.
    fn silent_server() -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_secs(2));
        });
        (addr, handle)
    }

    #[test_log::test]
    fn test_client_timeout_elapses() {
        on_tokio(async {
            let (addr, _server) = silent_server();
            let client = crate::ReqwestClient::builder()
                .timeout(Duration::from_millis(100))
                .build()
                .unwrap();
            let error = client
                .get(&format!("http://{addr}/"))
                .send()
                .await
                .err()
                .expect("request to a silent server should time out");
            assert!(error.is_timeout(), "{error:?}");
        });
    }

    #[test_log::test]
    fn test_request_timeout_overrides_client() {
        on_tokio(async {
            let (addr, _server) = silent_server();
            let client = crate::ReqwestClient::new();
            let error = client
                .get(&format!("http://{addr}/"))
                .timeout(Duration::from_millis(100))
                .send()
                .await
                .err()
                .expect("request to a silent server should time out");
            assert!(error.is_timeout(), "{error:?}");
        });
    }

    /// Answers one request on a local port with `204`, and hands over the
    /// request's head and body as it was received.
    #[cfg(feature = "json")]
    fn recording_server() -> (std::net::SocketAddr, std::thread::JoinHandle<String>) {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            // The head, then the body its content-length announces
            loop {
                let read = stream.read(&mut buffer).unwrap();
                request.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&request).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
                if read == 0 {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\n\r\n")
                .unwrap();
            String::from_utf8_lossy(&request).to_string()
        });
        (addr, handle)
    }

    #[cfg(feature = "json")]
    #[test_log::test]
    fn test_json_body_is_sent_as_json() {
        on_tokio(async {
            let (addr, server) = recording_server();
            let response = crate::ReqwestClient::new()
                .post(&format!("http://{addr}/items"))
                .json(&serde_json::json!({"type": "VIDEO"}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NoContent);

            let request = server.join().unwrap().to_ascii_lowercase();
            assert!(
                request.contains("content-type: application/json\r\n"),
                "{request}"
            );
            assert_eq!(request.matches("content-type").count(), 1, "{request}");
            assert!(request.ends_with(r#"{"type":"video"}"#), "{request}");
        });
    }

    /// A list of pairs is a form too: it once went through JSON, came out as
    /// nested arrays, and failed every request with a builder error.
    #[cfg(feature = "json")]
    #[test_log::test]
    fn test_form_of_pairs_is_sent_url_encoded() {
        on_tokio(async {
            let (addr, server) = recording_server();
            let response = crate::ReqwestClient::new()
                .post(&format!("http://{addr}/token"))
                .form(&[("grant_type", "jwt bearer"), ("assertion", "a&b=c")])
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NoContent);

            let request = server.join().unwrap();
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("content-type: application/x-www-form-urlencoded\r\n"),
                "{request}"
            );
            assert!(
                request.ends_with("grant_type=jwt+bearer&assertion=a%26b%3Dc"),
                "{request}"
            );
        });
    }

    #[cfg(feature = "json")]
    #[test_log::test]
    #[should_panic(expected = "a form must be a struct, a map, or a list of pairs")]
    fn test_form_that_cannot_be_url_encoded_panics_when_built() {
        let _ = crate::ReqwestClient::new()
            .post("http://localhost/token")
            .form(&serde_json::json!({"nested": {"a": 1}}));
    }

    #[test_log::test]
    fn test_decode_error_is_not_timeout() {
        assert!(!Error::Decode.is_timeout());
    }

    #[test]
    fn only_valid_certificates_are_taken() {
        let key = rcgen::KeyPair::generate().unwrap();
        let certificate = rcgen::CertificateParams::new(vec![])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let (good, der) = (certificate.pem(), certificate.der().to_vec());
        // The encoding is right, but there is no certificate in it
        let invalid = "-----BEGIN CERTIFICATE-----\nbm9wZQ==\n-----END CERTIFICATE-----\n";
        let garbled = "-----BEGIN CERTIFICATE-----\n!\n-----END CERTIFICATE-----\n";

        assert_eq!(
            valid_certificates(format!("{invalid}{garbled}{good}").as_bytes()),
            std::slice::from_ref(&der)
        );
        for useless in [invalid.as_bytes(), garbled.as_bytes(), b"", &der] {
            assert_eq!(valid_certificates(useless), [] as [Vec<u8>; 0]);
        }
    }
}
