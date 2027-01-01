# Switchy HTTP

A generic HTTP client abstraction library providing unified interfaces for HTTP operations with pluggable backend implementations.

## Features

- **Generic Client Interface**: Unified traits for HTTP clients, request builders, and responses
- **Multiple Backend Support**: Abstraction over different HTTP implementations (reqwest, simulator)
- **Request Building**: Fluent API for building HTTP requests with headers, query parameters, and body
- **Response Handling**: Unified response interface for status, headers, text, bytes, and streaming
- **JSON Support**: Built-in JSON serialization/deserialization support
- **Streaming Support**: Byte stream responses for large data handling
- **Method Support**: GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS methods with dedicated functions; CONNECT and TRACE via `request()` method
- **Error Handling**: Unified error types across different backends

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
# Default enables: reqwest + simulator + json + stream
switchy_http = "0.1.4"

# Real network backend
# switchy_http = { version = "0.1.4", default-features = false, features = ["reqwest", "json", "stream"] }

# Simulated backend (requests stay within the simulation run's network)
# switchy_http = { version = "0.1.4", default-features = false, features = ["simulator", "json", "stream"] }
```

When both `reqwest` and `simulator` are enabled, `switchy_http::Client` uses the simulator backend. Enable only one backend if you need deterministic backend selection.

## Usage

### Basic HTTP Requests

```rust
use switchy_http::{Client, Error};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let client = Client::new();

    // GET request
    let mut response = client
        .get("https://api.example.com/users")
        .header("Authorization", "Bearer token123")
        .query_param("page", "1")
        .query_param("limit", "10")
        .send()
        .await?;

    println!("Status: {:?}", response.status());
    let text = response.text().await?;
    println!("Response: {}", text);

    Ok(())
}
```

### POST with JSON Body

```rust
use switchy_http::Client;
use serde_json::json;

async fn create_user() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new();

    let user_data = json!({
        "name": "John Doe",
        "email": "john@example.com"
    });

    let response = client
        .post("https://api.example.com/users")
        .header("Content-Type", "application/json")
        .json(&user_data)
        .send()
        .await?;

    if response.status().is_success() {
        println!("User created successfully");
    }

    Ok(())
}
```

### Handling Different Response Types

```rust
use switchy_http::Client;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct User {
    id: u32,
    name: String,
    email: String,
}

async fn fetch_user_data() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new();

    // JSON response
    let user: User = client
        .get("https://api.example.com/users/1")
        .send()
        .await?
        .json()
        .await?;

    println!("User: {} ({})", user.name, user.email);

    // Raw bytes
    let image_data = client
        .get("https://api.example.com/users/1/avatar")
        .send()
        .await?
        .bytes()
        .await?;

    println!("Downloaded {} bytes", image_data.len());

    // Text response
    let readme = client
        .get("https://raw.githubusercontent.com/example/repo/README.md")
        .send()
        .await?
        .text()
        .await?;

    println!("README content: {}", readme);

    Ok(())
}
```

### Streaming Large Responses

```rust
use switchy_http::Client;
use futures::StreamExt;

async fn download_large_file() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new();

    let response = client
        .get("https://example.com/large-file.zip")
        .send()
        .await?;

    let mut stream = response.bytes_stream();
    let mut total_bytes = 0;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        total_bytes += chunk.len();
        println!("Downloaded {} bytes so far", total_bytes);

        // Process chunk (e.g., write to file)
    }

    println!("Download complete: {} total bytes", total_bytes);
    Ok(())
}
```

### Custom Headers and Query Parameters

```rust
use switchy_http::{Client, Header};

async fn api_request_with_auth() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new();

    let response = client
        .get("https://api.example.com/protected")
        .header(Header::Authorization.as_ref(), "Bearer secret-token")
        .header(Header::UserAgent.as_ref(), "MoosicBox/1.0")
        .query_param("format", "json")
        .query_param_opt("filter", Some("active"))
        .query_params(&[("sort", "name"), ("order", "asc")])
        .send()
        .await?;

    println!("Response status: {:?}", response.status());
    Ok(())
}
```

### Timeouts and Client Options

Requests have no timeout by default. Set one for the whole client, or per request:

```rust
use std::time::Duration;

use switchy_http::Client;

async fn fetch_with_timeouts() -> Result<(), switchy_http::Error> {
    let client = Client::builder()
        .timeout(Duration::from_secs(30)) // connect + send + read the whole body
        .connect_timeout(Duration::from_secs(5))
        .user_agent("MoosicBox/1.0")
        .build()?;

    match client
        .get("https://api.example.com/slow")
        .timeout(Duration::from_secs(60)) // overrides the client timeout
        .send()
        .await
    {
        Ok(response) => println!("Response status: {:?}", response.status()),
        Err(e) if e.is_timeout() => println!("Timed out"),
        Err(e) => return Err(e),
    }
    Ok(())
}
```

The simulator backend honours these options, on the simulated clock.

### Error Handling

```rust
use switchy_http::{Client, Error};

async fn handle_errors() {
    let client = Client::new();

    match client.get("https://invalid-url").send().await {
        Ok(response) => {
            println!("Request succeeded: {:?}", response.status());
        }
        Err(Error::Reqwest(e)) => {
            println!("Network error: {}", e);
        }
        Err(Error::Deserialize(e)) => {
            println!("JSON parsing error: {}", e);
        }
        Err(Error::Decode) => {
            println!("Response decoding error");
        }
    }
}
```

## Architecture

### Core Traits

- **`GenericClient<RB>`**: Main HTTP client interface with method shortcuts
- **`GenericRequestBuilder<R>`**: Request builder interface for headers, params, and body
- **`GenericResponse`**: Response interface for status, headers, and body access
- **`GenericClientBuilder<RB, C>`**: Client builder interface

### Wrapper Types

- **`ClientWrapper`**: Wraps backend-specific clients with unified interface
- **`RequestBuilderWrapper`**: Wraps backend-specific request builders
- **`ResponseWrapper`**: Wraps backend-specific responses

### Header Enumeration

Common HTTP headers are available as enum variants:

- `Authorization`
- `UserAgent`
- `Range`
- `ContentLength`

## Backend Features

### `reqwest` Feature

Enables integration with the popular `reqwest` HTTP client library.

### Native features (`blocking`, `native`, `server`)

Owned HTTP/1.1 over [`switchy_http_wire`](wire/README.md), with no reqwest, hyper or
actix underneath. TLS is `rustls` with the operating system's trust store
(`rustls-platform-verifier`) unless a configuration is supplied.

- `blocking`: `switchy_http::blocking`, a client over std sockets. Explicit policy: a
  deadline covering connect through the whole body, a connect timeout, a redirect limit,
  `https_only`, proxies from `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY`, keep-alive
  reuse.
- `native`: `switchy_http::native`, the same client over `switchy_tcp` and
  `switchy_rustls`, plus WebSocket connections (`Client::websocket`, `switchy_http::ws`).
  Connections are pooled per origin (`PoolConfig`): keep-alive reuse, an idle
  timeout, a cap on idle connections per host, and a cap on open connections per host
  (6 by default; requests past it wait for a connection).
- `http2`: HTTP/2 for `native` (the sans-IO `switchy_http_wire::h2`). TLS
  connections offer `h2` and `http/1.1` through ALPN; an HTTP/2 connection carries
  every request to its origin, multiplexed, driven by one `switchy_async` task.
  Concurrent first requests wait for the first connection instead of each opening
  one, refused streams (`REFUSED_STREAM`, `GOAWAY`) are retried on a new connection,
  dropped responses cancel their stream, and idle connections close after the pool
  idle timeout. `ClientBuilder::http2(false)` turns it off and
  `http2_prior_knowledge(true)` speaks h2c on cleartext `http` URLs.
- `http3`: HTTP/3 for `native` (`switchy_quic` with the sans-IO
  `switchy_http_wire::h3`), and `http2`. A server that says it speaks HTTP/3
  (`Alt-Svc`, remembered for the host that said so) is asked over it from then
  on: while there is a connection already, HTTP/3 connects beside it and no
  request waits for that. If there is none, HTTP/2 is tried as well if
  connecting takes over 300 ms (100 ms until HTTP/3 worked with some server, and
  at once while it does not), and where HTTP/3 fails, as behind a firewall that
  drops UDP, it is left alone for five minutes, then twice as long each time.
  Servers are remembered in memory; `Client::http3_servers` and
  `restore_http3_servers` carry them over to the next run.
  Requests through a proxy never use it. `ClientBuilder::http3(false)` turns it
  off.
- `cookies`: an RFC 6265bis cookie jar for `native`
  ([`switchy_http_cookie`](cookie/README.md)): `ClientBuilder::cookies()` or
  `cookie_store(jar)` stores every response's `Set-Cookie` (redirects included) and
  sends matching cookies with each request that does not set its own `Cookie`.
  `cookies-psl` adds the Public Suffix List.
- `server`: `switchy_http::server`, an HTTP/1.1 server with WebSocket upgrades that
  refuses request-smuggling framings.
- Sockets for `native` and `server`: `net-switchy` (`switchy_async::net`, switchy's own
  runtime), `net-tokio` (`switchy_tcp` on Tokio, for programs not yet on the native
  backend) or `net-simulator` (`switchy_tcp`'s simulated TCP under the switchy
  simulator, for deterministic tests; it selects the simulator backend for the whole
  build, so build it in its own cargo invocation). One of them is required.
  `tests/native_h2_simulated.rs` runs the HTTP/2 client (prior knowledge, multiplexed
  requests, a request body past the flow-control window) on it:
  `cargo test -p switchy_http --no-default-features --features net-simulator,http2
  --test native_h2_simulated`.

### `simulator` Feature

HTTP between the hosts of a simulation run. `switchy_http::Client` is the `native` client over
the run's simulated TCP, `server` listens on it, and both do so whichever `net-*` features the
build enables too. A request reaches the host it names, through the network's latency,
partitions and crashes; one nobody answers fails. `https` is carried in the clear unless the
client is given a TLS configuration, and the system's trust store and proxy variables are not
read. The `blocking` client is not simulated.

### `json` Feature

Adds JSON serialization/deserialization support using `serde_json`.

### `stream` Feature

Enables streaming response support for handling large responses.

### `cache` Feature

An HTTP cache (RFC 9111) for the async client, on `switchy_http_cache`:
`ClientBuilder::memory_cache(max_bytes)`, `ClientBuilder::cache(storage)` for any
`switchy_http_cache::Storage`, or `ClientBuilder::cache_store(shared)` to share one
`SharedCache` between clients (`Client::http_cache` returns it). Fresh responses are
served from the cache with an `Age` field; stale ones are revalidated with
`If-None-Match` / `If-Modified-Since` and a 304 freshens the stored entry; request
`Cache-Control` directives (`no-cache`, `max-age`, `min-fresh`, `max-stale`,
`only-if-cached`, which answers 504 when nothing is stored) and `Vary` are honoured;
`no-store` and other unstorable responses pass through; successful unsafe requests
invalidate the target, `Location` and `Content-Location`. Responses are stored
(decoded, up to 16 MiB) once their body has been read to the end. Times come from
`switchy_time`, so the cache follows the simulator's clock. `stale-while-revalidate`
serves the stale entry without a background revalidation.

### Compression Features

Enable automatic decompression of HTTP responses: through reqwest with the `reqwest`
feature, and with owned decoders for `native` (`switchy_deflate` for `gzip` and
`deflate`, `switchy_brotli` for `br`, `switchy_zstd` for `zstd` with windows up to
8 MiB as RFC 9659 allows; `Accept-Encoding` lists the enabled codings unless the
request sets its own, and `ClientBuilder::decompress(false)` turns it off):

- `brotli` - Brotli decompression
- `deflate` - Deflate decompression
- `gzip` - Gzip decompression
- `zstd` - Zstandard decompression

## Error Types

- `Error::Decode` - Response decoding failures
- `Error::Deserialize` - JSON deserialization errors (with `json` feature)
- `Error::Reqwest` - Reqwest-specific errors (with `reqwest` feature)

`Error::is_timeout()` reports whether a configured timeout elapsed.

## Thread Safety

All client types implement `Send + Sync` for safe usage across async tasks and threads.
