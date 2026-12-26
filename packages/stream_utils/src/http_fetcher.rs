//! Fetching byte ranges over HTTP, as [`HttpRangeSource`] does.
//!
//! [`HttpFetcher`] is the seam: [`DefaultHttpFetcher`] requests ranges with
//! [`switchy_http::Client`]; tests and callers with headers supply their own (see
//! [`HeaderHttpFetcher`]).
//!
//! [`HttpRangeSource`]: crate::http_range_source::HttpRangeSource
//! [`HeaderHttpFetcher`]: crate::http_range_source::HeaderHttpFetcher

use bytes::Bytes;
use futures::StreamExt;
use switchy_http::{Client, models::StatusCode};

/// A server's answer that isn't the bytes asked for.
#[derive(Debug, thiserror::Error)]
#[error("{url} answered a request for bytes from {start} with {answer}")]
pub struct RefusedRange {
    url: String,
    start: u64,
    answer: String,
    /// Whether asking again may help.
    temporary: bool,
    /// The status, if that is what was wrong with the answer.
    status: Option<StatusCode>,
}

impl RefusedRange {
    pub(crate) fn status(url: &str, start: u64, status: StatusCode) -> Self {
        Self {
            url: url.to_string(),
            start,
            answer: status.to_string(),
            temporary: status.is_server_error()
                || matches!(
                    status,
                    StatusCode::RequestTimeout | StatusCode::TooManyRequests
                ),
            status: Some(status),
        }
    }

    /// Bytes that stop before the end of the resource.
    pub(crate) fn unfinished(url: &str, start: u64) -> Self {
        Self::other(url, start, "only a part of them")
    }

    /// An `answer` that isn't the bytes asked for, and won't be.
    pub(crate) fn other(url: &str, start: u64, answer: impl Into<String>) -> Self {
        Self {
            url: url.to_string(),
            start,
            answer: answer.into(),
            temporary: false,
            status: None,
        }
    }

    /// Whether the server may answer the same request with the bytes later (it is
    /// overloaded, or starting).
    #[must_use]
    pub const fn is_temporary(&self) -> bool {
        self.temporary
    }

    /// Whether the server refused the request itself (a 4xx status), so that nothing is
    /// wrong with the server.
    #[must_use]
    pub fn is_client_error(&self) -> bool {
        self.status.is_some_and(|status| status.is_client_error())
    }
}

/// Trait for HTTP fetching to enable dependency injection in tests.
///
/// Implementations can fetch byte ranges from HTTP URLs. The default implementation
/// uses [`switchy_http::Client`], but custom implementations can be provided for testing
/// or alternative HTTP clients.
#[async_trait::async_trait]
pub trait HttpFetcher: Send + Sync + Clone + 'static {
    /// Fetches a byte range from the specified URL.
    ///
    /// Returns a stream of bytes for the requested range. If `end` is `None`,
    /// fetches from `start` to the end of the resource.
    ///
    /// # Errors
    ///
    /// * If the HTTP request fails
    /// * If the server returns a non-success status code
    /// * If the response cannot be converted to a byte stream
    async fn fetch_range(
        &self,
        url: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<
        Box<
            dyn futures::Stream<Item = Result<Bytes, Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + Unpin,
        >,
        Box<dyn std::error::Error + Send + Sync>,
    >;

    /// The length in bytes of the resource at `url`, when the server says.
    /// The default doesn't ask.
    ///
    /// # Errors
    ///
    /// * If asking the server fails
    async fn resource_len(
        &self,
        url: &str,
    ) -> Result<Option<u64>, Box<dyn std::error::Error + Send + Sync>> {
        let _ = url;
        Ok(None)
    }
}

/// The length of the resource `request` asks for: its `Content-Length` from a
/// `HEAD`, else the total of a `Content-Range` from a ranged `GET` of its first
/// byte, for servers that answer `HEAD` without one.
///
/// # Errors
///
/// * If either request fails, or the server can't answer now (a 5xx status)
pub async fn probe_resource_len(
    url: &str,
    headers: &[(String, String)],
) -> Result<Option<u64>, Box<dyn std::error::Error + Send + Sync>> {
    let client = Client::new();

    let mut request = client.head(url);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let mut response = request.send().await?;
    if response.status().is_success()
        && let Some(len) = response
            .headers()
            .get("content-length")
            .and_then(|x| x.trim().parse().ok())
    {
        return Ok(Some(len));
    }

    let mut request = client.get(url).header("Range", "bytes=0-0");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let mut response = request.send().await?;
    let status = response.status();
    if status.is_server_error() {
        return Err(RefusedRange::status(url, 0, status).into());
    }
    // `Content-Range: bytes 0-0/<total>`
    Ok(response
        .headers()
        .get("content-range")
        .and_then(|x| x.rsplit_once('/'))
        .and_then(|(_, total)| total.trim().parse().ok()))
}

/// Default implementation of [`HttpFetcher`] using [`switchy_http::Client`].
///
/// Makes HTTP range requests using the `Range` header to fetch specific byte ranges.
#[derive(Clone)]
pub struct DefaultHttpFetcher;

#[async_trait::async_trait]
impl HttpFetcher for DefaultHttpFetcher {
    async fn fetch_range(
        &self,
        url: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<
        Box<
            dyn futures::Stream<Item = Result<Bytes, Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + Unpin,
        >,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        let bytes_range = format!(
            "bytes={}-{}",
            start,
            end.map_or_else(String::new, |n| n.to_string())
        );

        log::debug!("Fetching byte stream with range {bytes_range}");

        let mut response = Client::new()
            .get(url)
            .header("Range", &bytes_range)
            .send()
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;

        match response.status() {
            StatusCode::Ok | StatusCode::PartialContent => {
                // Log the actual Content-Length from server
                if let Some(content_length) = response.headers().get("content-length") {
                    log::debug!("Server reports Content-Length: {content_length:?}");
                } else {
                    log::debug!("No Content-Length header in response");
                }
            }
            status => return Err(RefusedRange::status(url, start, status).into()),
        }

        let stream = response.bytes_stream();
        Ok(Box::new(Box::pin(stream.map(|item| {
            item.map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
        }))))
    }

    async fn resource_len(
        &self,
        url: &str,
    ) -> Result<Option<u64>, Box<dyn std::error::Error + Send + Sync>> {
        probe_resource_len(url, &[]).await
    }
}
