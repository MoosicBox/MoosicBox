//! The async client's HTTP cache against a loopback server that counts requests:
//! freshness, conditional revalidation (`If-None-Match`, `If-Modified-Since`), request
//! `Cache-Control` directives, `Vary`, `no-store` and invalidation by unsafe methods.
// Loopback sockets: switchy's or Tokio's (the simulator's TCP cannot reach them).
#![cfg(all(
    feature = "native",
    feature = "cache",
    any(feature = "net-switchy", feature = "net-tokio"),
    not(feature = "simulator")
))]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

use switchy_http::native::Client;
use switchy_http_wire::{Limits, Parsed, parse_request};

#[derive(Default)]
struct Seen {
    /// Requests per path.
    hits: BTreeMap<String, usize>,
    /// The conditional fields of each request, in order.
    conditions: Vec<(String, Option<String>, Option<String>)>,
}

/// The response for a request: status, extra header lines and body.
fn respond(
    method: &str,
    path: &str,
    headers: &switchy_http_wire::Headers,
) -> (u16, String, String) {
    let if_none_match = headers.get("if-none-match");
    let if_modified_since = headers.get("if-modified-since");
    match path {
        "/fresh" => (
            200,
            "Cache-Control: max-age=60\r\n".into(),
            "fresh body".into(),
        ),
        "/etag" => {
            if if_none_match == Some("\"v1\"") {
                (
                    304,
                    "ETag: \"v1\"\r\nCache-Control: no-cache\r\n".into(),
                    String::new(),
                )
            } else {
                (
                    200,
                    "ETag: \"v1\"\r\nCache-Control: no-cache\r\n".into(),
                    "etag body".into(),
                )
            }
        }
        "/modified" => {
            let date =
                "Last-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\nCache-Control: max-age=0\r\n";
            if if_modified_since.is_some() {
                (304, date.into(), String::new())
            } else {
                (200, date.into(), "modified body".into())
            }
        }
        "/vary" => {
            let lang = headers.get("x-lang").unwrap_or("none").to_owned();
            (
                200,
                "Cache-Control: max-age=60\r\nVary: X-Lang\r\n".into(),
                format!("hello in {lang}"),
            )
        }
        "/no-store" => (
            200,
            "Cache-Control: no-store, max-age=60\r\n".into(),
            "secret".into(),
        ),
        _ if method == "POST" => (200, String::new(), "posted".into()),
        _ => (404, String::new(), String::new()),
    }
}

fn server() -> (String, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Seen::default()));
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
                        let length: usize = head
                            .headers
                            .get("content-length")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        while buffer.len() < used + length {
                            let mut chunk = [0; 4096];
                            let read = stream.read(&mut chunk).unwrap_or(0);
                            if read == 0 {
                                return;
                            }
                            buffer.extend_from_slice(&chunk[..read]);
                        }
                        buffer.drain(..used + length);
                        {
                            let mut seen = record.lock().unwrap();
                            *seen.hits.entry(head.target.clone()).or_default() += 1;
                            seen.conditions.push((
                                head.target.clone(),
                                head.headers.get("if-none-match").map(str::to_owned),
                                head.headers.get("if-modified-since").map(str::to_owned),
                            ));
                        }
                        let (status, extra, body) =
                            respond(&head.method, &head.target, &head.headers);
                        let reply = format!(
                            "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                        if stream.write_all(reply.as_bytes()).is_err() {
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

async fn get(
    client: &Client,
    url: &str,
    headers: &[(&str, &str)],
) -> (u16, String, Option<String>) {
    let mut request = client.get(url);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let age = response.headers().get("age").map(str::to_owned);
    let body = response.bytes_limited(1 << 20).await.unwrap();
    (status, String::from_utf8(body).unwrap(), age)
}

fn hits(seen: &Mutex<Seen>, path: &str) -> usize {
    seen.lock().unwrap().hits.get(path).copied().unwrap_or(0)
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .memory_cache(1 << 20)
        .build()
        .unwrap()
}

#[test]
fn fresh_responses_are_served_from_the_cache() {
    common::block_on(async {
        let (base, seen) = server();
        let client = client();
        let url = format!("{base}/fresh");
        assert_eq!(get(&client, &url, &[]).await.1, "fresh body");
        let (status, body, age) = get(&client, &url, &[]).await;
        assert_eq!((status, body.as_str()), (200, "fresh body"));
        assert!(age.is_some(), "a cached response carries Age");
        assert_eq!(hits(&seen, "/fresh"), 1);
        // Without a cache every request reaches the server.
        let plain = Client::builder().no_proxy().build().unwrap();
        get(&plain, &url, &[]).await;
        assert_eq!(hits(&seen, "/fresh"), 2);
    });
}

#[test]
fn stale_responses_are_revalidated() {
    common::block_on(async {
        let (base, seen) = server();
        let client = client();
        for _ in 0..3 {
            assert_eq!(
                get(&client, &format!("{base}/etag"), &[]).await.1,
                "etag body"
            );
            assert_eq!(
                get(&client, &format!("{base}/modified"), &[]).await.1,
                "modified body"
            );
        }
        // Every request went out (no-cache / max-age=0), but only the first unconditionally.
        assert_eq!(hits(&seen, "/etag"), 3);
        assert_eq!(hits(&seen, "/modified"), 3);
        let seen = seen.lock().unwrap();
        let etag: Vec<_> = seen.conditions.iter().filter(|c| c.0 == "/etag").collect();
        assert_eq!(etag[0].1, None);
        assert!(etag[1..].iter().all(|c| c.1.as_deref() == Some("\"v1\"")));
        let modified: Vec<_> = seen
            .conditions
            .iter()
            .filter(|c| c.0 == "/modified")
            .collect();
        assert_eq!(modified[0].2, None);
        assert!(
            modified[1..]
                .iter()
                .all(|c| c.2.as_deref() == Some("Mon, 01 Jan 2024 00:00:00 GMT"))
        );
    });
}

#[test]
fn request_directives_are_honoured() {
    common::block_on(async {
        let (base, seen) = server();
        let client = client();
        let url = format!("{base}/fresh");
        // only-if-cached with nothing stored: 504 without touching the network.
        let (status, _, _) = get(&client, &url, &[("Cache-Control", "only-if-cached")]).await;
        assert_eq!(status, 504);
        assert_eq!(hits(&seen, "/fresh"), 0);
        get(&client, &url, &[]).await;
        assert_eq!(hits(&seen, "/fresh"), 1);
        // only-if-cached with a fresh entry: served.
        let (status, body, _) = get(&client, &url, &[("Cache-Control", "only-if-cached")]).await;
        assert_eq!((status, body.as_str()), (200, "fresh body"));
        // no-cache forces a trip to the server (the entry has no validator to send).
        get(&client, &url, &[("Cache-Control", "no-cache")]).await;
        assert_eq!(hits(&seen, "/fresh"), 2);
        // max-age=30 accepts the (young) stored response; so does max-age=0 while its age
        // is still 0 seconds.
        get(&client, &url, &[("Cache-Control", "max-age=30")]).await;
        assert_eq!(hits(&seen, "/fresh"), 2);
        // min-fresh asks for more freshness than the 60 seconds the entry has.
        get(&client, &url, &[("Cache-Control", "min-fresh=120")]).await;
        assert_eq!(hits(&seen, "/fresh"), 3);
    });
}

#[test]
fn vary_keeps_one_entry_per_variant() {
    common::block_on(async {
        let (base, seen) = server();
        let client = client();
        let url = format!("{base}/vary");
        for (lang, expected_hits) in [("en", 1), ("en", 1), ("fr", 2), ("en", 2), ("fr", 2)] {
            let body = get(&client, &url, &[("X-Lang", lang)]).await.1;
            assert_eq!(body, format!("hello in {lang}"));
            assert_eq!(hits(&seen, "/vary"), expected_hits, "{lang}");
        }
    });
}

#[test]
fn no_store_and_unsafe_methods() {
    common::block_on(async {
        let (base, seen) = server();
        let client = client();
        get(&client, &format!("{base}/no-store"), &[]).await;
        get(&client, &format!("{base}/no-store"), &[]).await;
        assert_eq!(hits(&seen, "/no-store"), 2);
        let url = format!("{base}/fresh");
        get(&client, &url, &[]).await;
        get(&client, &url, &[]).await;
        assert_eq!(hits(&seen, "/fresh"), 1);
        // A successful POST to the URL invalidates what is stored for it.
        let response = client.post(&url).body("x").send().await.unwrap();
        response.bytes_limited(1024).await.unwrap();
        get(&client, &url, &[]).await;
        assert_eq!(hits(&seen, "/fresh"), 3);
        // The cache is the client's, and can be cleared.
        let cache = client.http_cache().unwrap();
        {
            use switchy_http_cache::Storage as _;
            cache.lock().unwrap().storage().clear();
        }
        get(&client, &url, &[]).await;
        assert_eq!(hits(&seen, "/fresh"), 4);
    });
}
