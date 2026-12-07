//! How `InnerTube` requests reach `YouTube`: a [`Transport`] posts one JSON
//! request and returns the raw response. [`HttpTransport`] does it over
//! `switchy_http`; tests use a fake that answers with captured fixtures.

use std::{collections::BTreeMap, time::Duration};

use async_trait::async_trait;
use thiserror::Error;

/// One `POST` with a JSON body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportRequest {
    /// The endpoint's full URL.
    pub url: String,
    /// Request headers (names as sent).
    pub headers: BTreeMap<String, String>,
    /// The JSON body.
    pub body: serde_json::Value,
}

impl TransportRequest {
    /// The value of header `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        header_value(&self.headers, name)
    }
}

/// A response, whatever its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportResponse {
    /// The HTTP status code.
    pub status: u16,
    /// Response headers (one value per name).
    pub headers: BTreeMap<String, String>,
    /// Every `Set-Cookie` header, in order (they repeat, so `headers` can't
    /// hold them).
    pub set_cookies: Vec<String>,
    /// The body as text.
    pub body: String,
}

impl TransportResponse {
    /// A response with `status` and `body` and no headers.
    #[must_use]
    pub fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: BTreeMap::new(),
            set_cookies: vec![],
            body: body.into(),
        }
    }

    /// This response with one more `Set-Cookie` header.
    #[must_use]
    pub fn with_set_cookie(mut self, value: impl Into<String>) -> Self {
        self.set_cookies.push(value.into());
        self
    }

    /// This response with header `name` set to `value`.
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// The value of header `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        header_value(&self.headers, name)
    }
}

fn header_value<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// The request never got a response.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct TransportError {
    /// What went wrong.
    pub message: String,
    /// Whether a timeout elapsed.
    pub timeout: bool,
}

impl TransportError {
    /// An error that isn't a timeout.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            timeout: false,
        }
    }
}

/// Sends `InnerTube` requests.
#[async_trait]
pub trait Transport: Send + Sync {
    /// Posts `request` and returns the response, whatever its status.
    ///
    /// # Errors
    ///
    /// * If no response arrives (connection failure, timeout, unreadable
    ///   body)
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError>;
}

/// [`Transport`] over `switchy_http`.
pub struct HttpTransport {
    client: switchy_http::Client,
}

impl HttpTransport {
    /// The default per-request timeout.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

    /// A transport whose requests time out after `timeout`.
    ///
    /// # Errors
    ///
    /// * If the HTTP client can't be built (no TLS backend)
    pub fn new(timeout: Duration) -> Result<Self, TransportError> {
        let client = switchy_http::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| TransportError::new(format!("Failed to build the HTTP client: {e}")))?;
        Ok(Self { client })
    }
}

impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpTransport").finish_non_exhaustive()
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn post(&self, request: TransportRequest) -> Result<TransportResponse, TransportError> {
        let mut builder = self.client.post(&request.url);
        // `switchy_http`'s JSON body doesn't set the content type.
        if request.header("Content-Type").is_none() {
            builder = builder.header("Content-Type", "application/json");
        }
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let mut response = builder
            .json(&request.body)
            .send()
            .await
            .map_err(|e| http_error(&e))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let set_cookies = response.header_values("Set-Cookie");
        let body = response.text().await.map_err(|e| http_error(&e))?;
        Ok(TransportResponse {
            status,
            headers,
            set_cookies,
            body,
        })
    }
}

fn http_error(error: &switchy_http::Error) -> TransportError {
    TransportError {
        timeout: error.is_timeout(),
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead as _, BufReader, Read as _, Write as _},
        net::TcpListener,
    };

    use pretty_assertions::assert_eq;

    use super::*;

    /// Serves one request on a local port with `response` (raw HTTP), and
    /// returns the request it read (head and body).
    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/youtubei/v1/search",
            listener.local_addr().unwrap()
        );
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                head.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = stream;
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            head + &String::from_utf8(body).unwrap()
        });
        (url, handle)
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn http_transport_posts_json_with_headers_and_reads_the_response() {
        let (url, server) = serve_once(
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 7\r\nSet-Cookie: A=1; Path=/\r\nSet-Cookie: B=2; Path=/\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
        );
        let transport = HttpTransport::new(HttpTransport::DEFAULT_TIMEOUT).unwrap();

        let response = transport
            .post(TransportRequest {
                url,
                headers: BTreeMap::from([("X-YouTube-Client-Name".into(), "1".into())]),
                body: serde_json::json!({"query": "blender"}),
            })
            .await
            .unwrap();

        assert_eq!(response.status, 429);
        assert_eq!(response.header("retry-after"), Some("7"));
        assert_eq!(response.header("RETRY-AFTER"), Some("7"));
        assert_eq!(response.body, "{\"ok\":true}");
        assert_eq!(response.set_cookies, ["A=1; Path=/", "B=2; Path=/"]);

        let request = server.join().unwrap().to_ascii_lowercase();
        assert!(
            request.starts_with("post /youtubei/v1/search "),
            "{request}"
        );
        assert!(request.contains("x-youtube-client-name: 1"), "{request}");
        assert!(
            request.contains("content-type: application/json"),
            "{request}"
        );
        assert!(request.ends_with("{\"query\":\"blender\"}"), "{request}");
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn http_transport_reports_an_unreachable_server() {
        // Bind and drop a listener so the port is closed.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let transport = HttpTransport::new(Duration::from_secs(5)).unwrap();

        let error = transport
            .post(TransportRequest {
                url: format!("http://127.0.0.1:{port}/youtubei/v1/search"),
                headers: BTreeMap::new(),
                body: serde_json::json!({}),
            })
            .await
            .unwrap_err();

        assert!(!error.timeout);
        assert_ne!(error.message, "");
    }

    #[test]
    fn headers_are_found_case_insensitively() {
        let request = TransportRequest {
            url: String::new(),
            headers: BTreeMap::from([("X-Goog-Visitor-Id".into(), "v".into())]),
            body: serde_json::Value::Null,
        };
        assert_eq!(request.header("x-goog-visitor-id"), Some("v"));
        assert_eq!(request.header("missing"), None);

        let response = TransportResponse::new(200, "{}")
            .with_header("Retry-After", "3")
            .with_set_cookie("A=1")
            .with_set_cookie("B=2");
        assert_eq!(response.header("retry-after"), Some("3"));
        assert_eq!(response.set_cookies, ["A=1", "B=2"]);
        assert_eq!(TransportError::new("boom").to_string(), "boom");
    }
}
