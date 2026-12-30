//! The async client's HTTP/1.1 connection pool: per-host connection limits, idle
//! reuse, and the idle timeout.
// Loopback sockets: switchy's or Tokio's (the simulator's TCP cannot reach them).
#![cfg(all(
    feature = "native",
    any(feature = "net-switchy", feature = "net-tokio"),
    not(feature = "simulator")
))]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use switchy_http::native::{Client, Error, PoolConfig};
use switchy_http_wire::{Limits, Parsed, parse_request};

/// A keep-alive server answering every request on every connection, counting
/// connections and requests.
fn keep_alive_server() -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let (c, r) = (Arc::clone(&connections), Arc::clone(&requests));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            c.fetch_add(1, Ordering::SeqCst);
            let r = Arc::clone(&r);
            thread::spawn(move || {
                let mut buffer = Vec::new();
                loop {
                    if let Parsed::Complete(_, used) =
                        parse_request(&buffer, &Limits::DEFAULT).unwrap()
                    {
                        buffer.drain(..used);
                        r.fetch_add(1, Ordering::SeqCst);
                        // Slow enough that concurrent requests overlap.
                        thread::sleep(Duration::from_millis(20));
                        if stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    let mut chunk = [0; 1024];
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                    }
                }
            });
        }
    });
    (base, connections, requests)
}

async fn fetch_all(client: &Client, url: &str, count: usize) {
    let requests = (0..count).map(|_| {
        let client = client.clone();
        let url = url.to_owned();
        async move {
            let body = client
                .get(&url)
                .send()
                .await
                .unwrap()
                .bytes_limited(16)
                .await
                .unwrap();
            assert_eq!(body, b"ok");
        }
    });
    futures_util::future::join_all(requests).await;
}

#[test]
fn the_per_host_limit_queues_requests_on_one_connection() {
    common::block_on(async {
        let (base, connections, requests) = keep_alive_server();
        let client = Client::builder()
            .no_proxy()
            .pool(PoolConfig {
                max_connections_per_host: 1,
                ..PoolConfig::default()
            })
            .build()
            .unwrap();
        fetch_all(&client, &format!("{base}/"), 5).await;
        assert_eq!(requests.load(Ordering::SeqCst), 5);
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        assert_eq!(client.open_connections(&base), 1);
    });
}

#[test]
fn concurrent_requests_open_up_to_the_limit() {
    common::block_on(async {
        let (base, connections, _) = keep_alive_server();
        let client = Client::builder()
            .no_proxy()
            .pool(PoolConfig {
                max_connections_per_host: 3,
                ..PoolConfig::default()
            })
            .build()
            .unwrap();
        fetch_all(&client, &format!("{base}/"), 9).await;
        let opened = connections.load(Ordering::SeqCst);
        assert!((1..=3).contains(&opened), "{opened} connections");
        // They are all idle now, and reused by the next batch.
        fetch_all(&client, &format!("{base}/"), 3).await;
        assert_eq!(connections.load(Ordering::SeqCst), opened);
    });
}

#[test]
fn idle_connections_expire() {
    common::block_on(async {
        let (base, connections, _) = keep_alive_server();
        let client = Client::builder()
            .no_proxy()
            .pool(PoolConfig {
                idle_timeout: Some(Duration::from_millis(50)),
                ..PoolConfig::default()
            })
            .build()
            .unwrap();
        fetch_all(&client, &format!("{base}/"), 1).await;
        fetch_all(&client, &format!("{base}/"), 1).await;
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        common::time::sleep(Duration::from_millis(120)).await;
        fetch_all(&client, &format!("{base}/"), 1).await;
        assert_eq!(connections.load(Ordering::SeqCst), 2);
        assert_eq!(client.open_connections(&base), 1);
    });
}

#[test]
fn no_idle_connections_kept_when_disabled() {
    common::block_on(async {
        let (base, connections, _) = keep_alive_server();
        let client = Client::builder()
            .no_proxy()
            .pool(PoolConfig {
                max_idle_per_host: 0,
                ..PoolConfig::default()
            })
            .build()
            .unwrap();
        fetch_all(&client, &format!("{base}/"), 1).await;
        fetch_all(&client, &format!("{base}/"), 1).await;
        assert_eq!(connections.load(Ordering::SeqCst), 2);
        assert_eq!(client.open_connections(&base), 0);
    });
}

/// The addresses a request may not connect to hear nothing, and it uses no connection to them
/// that another request opened.
#[test]
fn requests_connect_only_to_allowed_addresses() {
    common::block_on(async {
        let (base, connections, requests) = keep_alive_server();
        // (Kept connections take up all places here.)
        let client = Client::builder()
            .no_proxy()
            .pool(PoolConfig {
                max_connections_per_host: 1,
                ..PoolConfig::default()
            })
            .build()
            .unwrap();
        let named = base.replace("127.0.0.1", "localhost");
        let refused = async |base: &str| {
            let request = client
                .get(base)
                .connect_to(|address| !address.is_loopback());
            let answer = common::time::timeout(Duration::from_secs(5), request.send()).await;
            let error = answer.expect("it does not wait").err();
            assert!(matches!(error, Some(Error::Address(_))), "{error:?}");
        };
        refused(&base).await;
        refused(&named).await;
        assert_eq!(connections.load(Ordering::SeqCst), 0);

        fetch_all(&client, &base, 1).await;
        refused(&base).await;
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        assert_eq!(requests.load(Ordering::SeqCst), 1);

        fetch_all(&client, &base, 1).await;
        let opened = connections.load(Ordering::SeqCst);
        let allowed = client
            .get(&base)
            .connect_to(|address| address.is_loopback());
        let response = allowed.send().await.unwrap();
        let address = response.remote_addr().unwrap();
        assert_eq!(format!("http://{address}"), base);
        assert_eq!(connections.load(Ordering::SeqCst), opened);
    });
}

#[test]
fn redirects_lead_only_to_allowed_addresses() {
    common::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 1024]).unwrap();
            let head = "HTTP/1.1 302 Found\r\nContent-Length: 0";
            write!(
                stream,
                "{head}\r\nLocation: http://127.0.0.2:{port}/\r\n\r\n"
            )
            .unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let request = client.get(&format!("http://127.0.0.1:{port}/"));
        let request = request.connect_to(|address| address.to_string() == "127.0.0.1");
        match request.send().await {
            Err(Error::Address(address)) => assert_eq!(address.to_string(), "127.0.0.2"),
            other => panic!("{other:?}"),
        }
        server.join().unwrap();
    });
}

/// A proxy finds the host, so there is no address to ask about.
#[test]
fn proxies_connect_where_they_like() {
    common::block_on(async {
        let (proxy, _, requests) = keep_alive_server();
        let client = Client::builder().proxy(&proxy).unwrap().build().unwrap();
        let request = client.get("http://origin.test/").connect_to(|_| false);
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.remote_addr(), None);
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn a_connection_made_ahead_takes_the_next_request() {
    common::block_on(async {
        let (base, connections, requests) = keep_alive_server();
        let client = Client::builder().no_proxy().build().unwrap();
        client.preconnect(&base, |_| true).await.unwrap();
        assert_eq!(client.open_connections(&base), 1);
        // There is one already.
        client.preconnect(&base, |_| true).await.unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        fetch_all(&client, &format!("{base}/"), 1).await;
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(connections.load(Ordering::SeqCst), 1);

        // Nothing goes to an address that is not allowed, and nothing is left of a failure.
        let (base, connections, _) = keep_alive_server();
        let refused = client.preconnect(&base, |_| false).await;
        assert!(matches!(refused, Err(Error::Address(_))), "{refused:?}");
        assert_eq!(connections.load(Ordering::SeqCst), 0);
        assert_eq!(client.open_connections(&base), 0);
        assert!(client.preconnect("nonsense", |_| true).await.is_err());
    });
}
