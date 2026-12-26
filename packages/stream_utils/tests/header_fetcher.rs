#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "http-range-source")]
//! `HeaderHttpFetcher` sends its headers and never mistakes a whole body for a range.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::TcpListener,
    sync::mpsc,
};

use futures::StreamExt as _;
use moosicbox_stream_utils::{http_fetcher::HttpFetcher, http_range_source::HeaderHttpFetcher};

/// Serves one request with `status`, sending back the request's header lines.
fn serve_once(status: &str) -> (String, mpsc::Receiver<Vec<String>>) {
    serve([status])
}

/// Serves a request with each of `statuses`, sending back the requests' header lines.
fn serve<const N: usize>(statuses: [&str; N]) -> (String, mpsc::Receiver<Vec<String>>) {
    let statuses = statuses.map(str::to_string);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/track", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for status in statuses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut lines = vec![];
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                lines.push(line.trim().to_ascii_lowercase());
            }
            let body = "0123456789";
            write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            sender.send(lines).unwrap();
        }
    });
    (url, receiver)
}

fn fetcher() -> HeaderHttpFetcher {
    HeaderHttpFetcher::new([("moosicbox-profile".to_string(), "master".to_string())])
}

#[test]
fn headers_are_sent_and_a_partial_response_is_read() {
    switchy_async::runtime::Builder::new()
        .build()
        .unwrap()
        .block_on(async {
            let (url, request) = serve_once("206 Partial Content");
            let mut body = fetcher().fetch_range(&url, 5, None).await.unwrap();
            let mut bytes = vec![];
            while let Some(chunk) = body.next().await {
                bytes.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(bytes, b"0123456789");
            let lines = request.recv().unwrap();
            assert!(
                lines.contains(&"moosicbox-profile: master".to_string()),
                "{lines:?}"
            );
            assert!(lines.contains(&"range: bytes=5-".to_string()), "{lines:?}");
        });
}

#[test]
fn a_whole_body_answering_a_range_is_refused() {
    switchy_async::runtime::Builder::new()
        .build()
        .unwrap()
        .block_on(async {
            let (url, _request) = serve_once("200 OK");
            let error = fetcher().fetch_range(&url, 5, None).await.err().unwrap();
            assert!(error.to_string().contains("bytes from 5"), "{error}");
            // From the start, a 200 is the answer expected.
            let (url, _request) = serve_once("200 OK");
            assert!(fetcher().fetch_range(&url, 0, None).await.is_ok());
            // Nor is the part there is so far of what is still being made taken for the rest
            let (url, _request) = serve_once("206 Partial Content\r\ncontent-range: bytes 5-14/*");
            let error = fetcher().fetch_range(&url, 5, None).await.err().unwrap();
            assert!(error.to_string().contains("only a part"), "{error}");
            // Nor bytes from elsewhere
            let (url, _request) = serve_once("206 Partial Content\r\ncontent-range: bytes 0-9/20");
            let error = fetcher().fetch_range(&url, 5, None).await.err().unwrap();
            assert!(error.to_string().contains("those from 0"), "{error}");
        });
}

/// The resource is replaced between two requests: its rest isn't joined to what was there.
#[test]
fn another_version_of_the_resource_is_refused() {
    switchy_async::runtime::Builder::new()
        .build()
        .unwrap()
        .block_on(async {
            let first = "206 Partial Content\r\ncontent-range: bytes 0-9/20\r\netag: \"a\"";
            for (then, is_same) in [
                ("bytes 10-19/20\r\netag: \"a\"", true),
                ("bytes 10-19/20", true),
                ("bytes 10-19/21", false),
                ("bytes 10-19/20\r\netag: \"b\"", false),
            ] {
                let fetcher = fetcher();
                let then = format!("206 Partial Content\r\ncontent-range: {then}");
                let (url, _requests) = serve([first, &then]);
                assert!(fetcher.fetch_range(&url, 0, None).await.is_ok());
                // Another resource is one of its own
                let (other, _request) = serve_once("200 OK");
                assert!(fetcher.fetch_range(&other, 0, None).await.is_ok());
                // As the source does, which clones it for each request
                let answer = fetcher.clone().fetch_range(&url, 10, None).await;
                assert_eq!(answer.is_ok(), is_same, "{:?}", answer.err());
            }
        });
}
