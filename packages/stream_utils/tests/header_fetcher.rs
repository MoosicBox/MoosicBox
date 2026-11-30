#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "http-range-source")]
//! `HeaderHttpFetcher` sends its headers and never mistakes a whole body for a range.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::TcpListener,
    sync::mpsc,
};

use futures::StreamExt as _;
use moosicbox_stream_utils::{
    http_range_source::HeaderHttpFetcher, remote_bytestream::HttpFetcher,
};

/// Serves one request with `status`, sending back the request's header lines.
fn serve_once(status: &'static str) -> (String, mpsc::Receiver<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/track", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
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
        let mut stream = stream;
        write!(
            stream,
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        sender.send(lines).unwrap();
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
        });
}
