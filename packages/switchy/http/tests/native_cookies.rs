//! The async client's cookie jar: cookies set by responses (redirects included) are
//! sent back, scoped by path and `Secure`.
// Loopback sockets: switchy's or Tokio's (the simulator's TCP cannot reach them).
#![cfg(all(
    feature = "cookies",
    any(feature = "net-switchy", feature = "net-tokio"),
    not(feature = "simulator")
))]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

use switchy_http::native::Client;
use switchy_http_wire::{Limits, Parsed, parse_request};

type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// A keep-alive server; each request's target and `Cookie` are recorded.
fn server() -> (String, Seen) {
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
                        record.lock().unwrap().push((
                            head.target.clone(),
                            head.headers.get("cookie").map(str::to_owned),
                        ));
                        let reply: &[u8] = match head.target.as_str() {
                            "/login" => {
                                b"HTTP/1.1 302 Found\r\nLocation: /account/home\r\n\
                                Set-Cookie: sid=abc; Path=/; HttpOnly\r\n\
                                Set-Cookie: scoped=1; Path=/account\r\n\
                                Set-Cookie: secure=1; Secure\r\n\
                                Content-Length: 0\r\n\r\n"
                            }
                            "/logout" => {
                                b"HTTP/1.1 200 OK\r\nSet-Cookie: sid=; Max-Age=0; Path=/\r\n\
                                Content-Length: 0\r\n\r\n"
                            }
                            _ => b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
                        };
                        if stream.write_all(reply).is_err() {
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

#[test]
fn cookies_round_trip_through_redirects() {
    common::block_on(async {
        let (base, seen) = server();
        let client = Client::builder().no_proxy().cookies().build().unwrap();
        let response = client.get(&format!("{base}/login")).send().await.unwrap();
        assert_eq!(response.status(), 200);
        drop(response);
        client.get(&format!("{base}/other")).send().await.unwrap();
        client.get(&format!("{base}/logout")).send().await.unwrap();
        client
            .get(&format!("{base}/account/x"))
            .send()
            .await
            .unwrap();
        // A request with its own Cookie keeps it.
        client
            .get(&format!("{base}/mine"))
            .header("Cookie", "mine=1")
            .send()
            .await
            .unwrap();
        let seen = seen.lock().unwrap().clone();
        let cookie = |target: &str| {
            seen.iter()
                .find(|(t, _)| t == target)
                .and_then(|(_, c)| c.clone())
        };
        assert_eq!(cookie("/login"), None);
        // The redirect's cookies reach the redirect target; the Secure one (set over
        // loopback, which counts as secure) is sent too.
        assert_eq!(
            cookie("/account/home").as_deref(),
            Some("scoped=1; sid=abc; secure=1")
        );
        assert_eq!(cookie("/other").as_deref(), Some("sid=abc; secure=1"));
        // After logout deleted `sid`.
        assert_eq!(cookie("/account/x").as_deref(), Some("scoped=1; secure=1"));
        assert_eq!(cookie("/mine").as_deref(), Some("mine=1"));
        let jar = client.cookie_jar().unwrap();
        assert_eq!(jar.lock().unwrap().len(), 2);
    });
}
