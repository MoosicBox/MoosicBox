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
use switchy_http::Client;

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
            switchy_http::models::StatusCode::Ok
            | switchy_http::models::StatusCode::PartialContent => {
                // Log the actual Content-Length from server
                if let Some(content_length) = response.headers().get("content-length") {
                    log::debug!("Server reports Content-Length: {content_length:?}");
                } else {
                    log::debug!("No Content-Length header in response");
                }
            }
            _ => {
                let error_msg = format!("Received error response ({})", response.status());
                log::error!("{error_msg}");
                return Err(error_msg.into());
            }
        }

        let stream = response.bytes_stream();
        Ok(Box::new(Box::pin(stream.map(|item| {
            item.map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
        }))))
    }
}
