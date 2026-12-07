//! Fetching release files: the [`ReleaseFetcher`] seam, and
//! [`HttpReleaseFetcher`] over `switchy_http`.

use std::{io::Write, time::Duration};

use async_trait::async_trait;
use switchy_async::futures::StreamExt as _;
use thiserror::Error;

/// The most a text file (`SHA2-256SUMS`) may hold.
pub const MAX_TEXT_SIZE: usize = 1024 * 1024;

/// Why a release file couldn't be fetched.
#[derive(Debug, Error)]
pub enum FetchError {
    /// No response, or the body broke off
    #[error("Failed to fetch {url}: {message}")]
    Request {
        /// The URL
        url: String,
        /// What went wrong
        message: String,
    },
    /// The response wasn't a success
    #[error("Failed to fetch {url}: HTTP {status}")]
    Status {
        /// The URL
        url: String,
        /// The HTTP status code
        status: u16,
    },
    /// A text file was too large or not UTF-8
    #[error("Failed to fetch {url}: {message}")]
    InvalidText {
        /// The URL
        url: String,
        /// What is wrong with it
        message: String,
    },
    /// The downloaded bytes couldn't be written
    #[error("Failed to write the download of {url}: {source}")]
    Write {
        /// The URL
        url: String,
        /// The write error
        #[source]
        source: std::io::Error,
    },
}

/// Fetches release files. Tests replace it with a fake.
#[async_trait]
pub trait ReleaseFetcher: Send + Sync {
    /// The text at `url` (at most [`MAX_TEXT_SIZE`] bytes).
    ///
    /// # Errors
    ///
    /// * [`FetchError::Request`] or [`FetchError::Status`] if it can't be
    ///   fetched
    /// * [`FetchError::InvalidText`] if it is too large or not UTF-8
    async fn fetch_text(&self, url: &str) -> Result<String, FetchError>;

    /// Streams the bytes at `url` into `sink`, returning how many there were.
    ///
    /// # Errors
    ///
    /// * [`FetchError::Request`] or [`FetchError::Status`] if it can't be
    ///   fetched, or the body breaks off
    /// * [`FetchError::Write`] if `sink` refuses the bytes
    async fn download(&self, url: &str, sink: &mut (dyn Write + Send)) -> Result<u64, FetchError>;
}

/// [`ReleaseFetcher`] over `switchy_http`. Redirects (GitHub's
/// `releases/latest/download` answers with one) are followed.
pub struct HttpReleaseFetcher {
    client: switchy_http::Client,
}

impl std::fmt::Debug for HttpReleaseFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpReleaseFetcher").finish_non_exhaustive()
    }
}

impl HttpReleaseFetcher {
    /// How long one fetch, a binary's whole download included, may take.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_mins(10);

    /// A fetcher whose fetches time out after `timeout`.
    ///
    /// # Errors
    ///
    /// * If the HTTP client can't be built (no TLS backend)
    pub fn new(timeout: Duration) -> Result<Self, FetchError> {
        let client = switchy_http::Client::builder()
            .timeout(timeout)
            .user_agent(concat!("moosicbox_youtube/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| FetchError::Request {
                url: String::new(),
                message: format!("Failed to build the HTTP client: {e}"),
            })?;
        Ok(Self { client })
    }

    async fn get(&self, url: &str) -> Result<switchy_http::Response, FetchError> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| request_error(url, &e))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(FetchError::Status {
                url: url.to_string(),
                status,
            });
        }
        Ok(response)
    }
}

fn request_error(url: &str, error: &switchy_http::Error) -> FetchError {
    FetchError::Request {
        url: url.to_string(),
        message: error.to_string(),
    }
}

#[async_trait]
impl ReleaseFetcher for HttpReleaseFetcher {
    async fn fetch_text(&self, url: &str) -> Result<String, FetchError> {
        let response = self.get(url).await?;
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| request_error(url, &e))?;
            if bytes.len() + chunk.len() > MAX_TEXT_SIZE {
                return Err(FetchError::InvalidText {
                    url: url.to_string(),
                    message: format!("more than {MAX_TEXT_SIZE} bytes"),
                });
            }
            bytes.extend_from_slice(&chunk);
        }
        String::from_utf8(bytes).map_err(|_| FetchError::InvalidText {
            url: url.to_string(),
            message: "not UTF-8".to_string(),
        })
    }

    async fn download(&self, url: &str, sink: &mut (dyn Write + Send)) -> Result<u64, FetchError> {
        let response = self.get(url).await?;
        let mut stream = response.bytes_stream();
        let mut total = 0;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| request_error(url, &e))?;
            sink.write_all(&chunk).map_err(|source| FetchError::Write {
                url: url.to_string(),
                source,
            })?;
            total += u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        }
        sink.flush().map_err(|source| FetchError::Write {
            url: url.to_string(),
            source,
        })?;
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead as _, BufReader},
        net::TcpListener,
    };

    use pretty_assertions::assert_eq;

    use super::*;

    /// Serves `responses` (raw HTTP) to one request each, in order, and
    /// returns the request lines it read.
    fn serve(responses: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut requests = vec![];
            for response in responses {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    head.push_str(&line);
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                }
                requests.push(head);
                let mut stream = stream;
                // The client may hang up early (a refused body).
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
            requests
        });
        (base, handle)
    }

    fn ok(body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn text_and_downloads_follow_redirects() {
        let body = vec![42_u8; 100_000];
        let (base, server) = serve(vec![
            b"HTTP/1.1 302 Found\r\nLocation: /real/SHA2-256SUMS\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            ok(b"abc  yt-dlp\n"),
            ok(&body),
        ]);
        let fetcher = HttpReleaseFetcher::new(Duration::from_secs(10)).unwrap();

        let text = fetcher
            .fetch_text(&format!("{base}/latest/SHA2-256SUMS"))
            .await
            .unwrap();
        assert_eq!(text, "abc  yt-dlp\n");

        let mut sink = Vec::new();
        let written = fetcher
            .download(&format!("{base}/latest/yt-dlp_linux"), &mut sink)
            .await
            .unwrap();
        assert_eq!(written, 100_000);
        assert_eq!(sink, body);

        let requests = server.join().unwrap();
        assert!(
            requests[0].starts_with("GET /latest/SHA2-256SUMS "),
            "{requests:?}"
        );
        assert!(
            requests[1].starts_with("GET /real/SHA2-256SUMS "),
            "{requests:?}"
        );
        assert!(
            requests[2]
                .to_ascii_lowercase()
                .contains("user-agent: moosicbox_youtube/"),
            "{requests:?}"
        );
    }

    /// Refuses every write.
    struct Full;

    impl std::io::Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("disk full"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn failures_are_reported() {
        let (base, server) = serve(vec![
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            ok(&[0xff, 0xfe]),
            ok(&vec![b'a'; MAX_TEXT_SIZE + 1]),
            ok(b"0123456789"),
            // The body breaks off before its length.
            b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\nshort".to_vec(),
        ]);
        let fetcher = HttpReleaseFetcher::new(Duration::from_secs(10)).unwrap();

        let error = fetcher.fetch_text(&format!("{base}/a")).await.unwrap_err();
        assert!(
            matches!(&error, FetchError::Status { status: 404, url } if url.ends_with("/a")),
            "{error:?}"
        );
        assert!(error.to_string().contains("HTTP 404"), "{error}");

        let error = fetcher.fetch_text(&format!("{base}/b")).await.unwrap_err();
        assert!(
            matches!(&error, FetchError::InvalidText { message, .. } if message == "not UTF-8"),
            "{error:?}"
        );

        let error = fetcher.fetch_text(&format!("{base}/c")).await.unwrap_err();
        assert!(
            matches!(&error, FetchError::InvalidText { message, .. } if message.starts_with("more than")),
            "{error:?}"
        );

        let error = fetcher
            .download(&format!("{base}/d"), &mut Full)
            .await
            .unwrap_err();
        assert!(matches!(&error, FetchError::Write { .. }), "{error:?}");
        assert!(error.to_string().contains("disk full"), "{error}");

        let mut sink = Vec::new();
        let error = fetcher
            .download(&format!("{base}/e"), &mut sink)
            .await
            .unwrap_err();
        assert!(matches!(&error, FetchError::Request { .. }), "{error:?}");

        server.join().unwrap();

        // Nothing listens on a closed port.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let error = fetcher
            .fetch_text(&format!("http://127.0.0.1:{port}/x"))
            .await
            .unwrap_err();
        assert!(matches!(&error, FetchError::Request { .. }), "{error:?}");
    }
}
