//! The async client's content decoding: `gzip` and `deflate` (zlib and raw) bodies
//! are decoded by `switchy_deflate`, `Accept-Encoding` is offered, and a request that
//! sets its own `Accept-Encoding` gets the body untouched.
#![cfg(all(feature = "native", feature = "gzip", feature = "deflate"))]
#![allow(clippy::unwrap_used)]

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

use switchy_http::native::{Client, Error};
use switchy_http_wire::{Limits, Parsed, parse_request};

fn body() -> Vec<u8> {
    b"compressible text, compressible text, compressible text! ".repeat(2000)
}

fn encode(coding: &str, data: &[u8]) -> Vec<u8> {
    match coding {
        "gzip" => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        }
        "deflate" => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        }
        "raw-deflate" => {
            let mut e =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        }
        _ => data.to_vec(),
    }
}

/// A keep-alive server answering `/<coding>` with the body in that coding, recording
/// the `Accept-Encoding` of each request.
fn server() -> (String, Arc<Mutex<Vec<Option<String>>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let record = Arc::clone(&record);
            thread::spawn(move || {
                let mut buffer = Vec::new();
                loop {
                    if let Parsed::Complete(head, used) =
                        parse_request(&buffer, &Limits::DEFAULT).unwrap()
                    {
                        buffer.drain(..used);
                        record
                            .lock()
                            .unwrap()
                            .push(head.headers.get("accept-encoding").map(str::to_owned));
                        let path = head.target.trim_start_matches('/');
                        let (coding, data) = match path {
                            "corrupt" => {
                                let mut data = encode("gzip", &body());
                                let at = data.len() / 2;
                                data[at] ^= 0xFF;
                                ("gzip", data)
                            }
                            "empty" => ("gzip", Vec::new()),
                            "raw-deflate" => ("deflate", encode("raw-deflate", &body())),
                            other => (other, encode(other, &body())),
                        };
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Encoding: {coding}\r\nContent-Length: {}\r\n\r\n",
                            data.len()
                        );
                        if stream.write_all(head.as_bytes()).is_err()
                            || stream.write_all(&data).is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    let mut chunk = [0; 4096];
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                    }
                }
            });
        }
    });
    (base, seen)
}

#[switchy_async::test(real_time)]
async fn gzip_and_deflate_bodies_are_decoded() {
    let (base, seen) = server();
    let client = Client::builder().no_proxy().build().unwrap();
    for coding in ["gzip", "deflate", "raw-deflate", "identity"] {
        let response = client
            .get(&format!("{base}/{coding}"))
            .send()
            .await
            .unwrap();
        if coding != "identity" {
            assert_eq!(response.headers().get("content-encoding"), None);
            assert_eq!(response.content_length(), None);
        }
        let decoded = response.bytes_limited(1 << 20).await.unwrap();
        assert_eq!(decoded, body(), "{coding}");
    }
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|value| value.as_deref() == Some("gzip, deflate"))
    );
    // An empty body with a coding is just empty.
    let empty = client.get(&format!("{base}/empty")).send().await.unwrap();
    assert_eq!(empty.bytes_limited(16).await.unwrap(), b"");
    // The decoded size counts against the limit.
    let error = client
        .get(&format!("{base}/gzip"))
        .send()
        .await
        .unwrap()
        .bytes_limited(1000)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        Error::Protocol(switchy_http_wire::Error::BodyTooLarge)
    ));
}

#[switchy_async::test(real_time)]
async fn corrupt_bodies_fail() {
    let (base, _) = server();
    let client = Client::builder().no_proxy().build().unwrap();
    let error = client
        .get(&format!("{base}/corrupt"))
        .send()
        .await
        .unwrap()
        .bytes_limited(1 << 20)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::ContentDecoding(_)), "{error}");
}

#[switchy_async::test(real_time)]
async fn explicit_accept_encoding_or_disabled_decoding_passes_bodies_through() {
    let (base, seen) = server();
    let client = Client::builder().no_proxy().build().unwrap();
    let response = client
        .get(&format!("{base}/gzip"))
        .header("Accept-Encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers().get("content-encoding"), Some("gzip"));
    let raw = response.bytes_limited(1 << 20).await.unwrap();
    assert_eq!(raw, encode("gzip", &body()));
    let client = Client::builder()
        .no_proxy()
        .decompress(false)
        .build()
        .unwrap();
    let raw = client
        .get(&format!("{base}/gzip"))
        .send()
        .await
        .unwrap()
        .bytes_limited(1 << 20)
        .await
        .unwrap();
    assert_eq!(raw, encode("gzip", &body()));
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].as_deref(), Some("gzip"));
    assert_eq!(seen[1], None);
}
