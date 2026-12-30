# Switchy QUIC

QUIC endpoints, connections and streams over `switchy_udp`.

```toml
[dependencies]
switchy_quic = { version = "0.6.0" }
```

```rust,no_run
use std::{net::SocketAddr, sync::Arc};

use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_quic::{EndpointConfig, connect};

async fn ask(
    address: SocketAddr,
    tls: Arc<rustls::ClientConfig>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let connection = connect(address, "example.com", &EndpointConfig::client(tls)).await?;
    let (mut send, mut receive) = connection.open_bi().await?;
    send.write_all(b"question").await?;
    send.finish()?;
    let mut answer = Vec::new();
    receive.read_to_end(&mut answer).await?;
    Ok(answer)
}
```

Servers, and clients with many connections on one socket, use `Endpoint`.
Dropping a sending half finishes it, dropping a receiving half stops it, and
dropping the last clone of a connection closes it.

## Features

- `native` (default), `tokio`: the runtime and its sockets.
- `simulator`: a simulated network (`switchy_network`), clock and randomness. It
  is the same protocol, but **nothing is encrypted**.
- `quinn`, `noq`: the protocol of `quinn-proto` or `noq-proto` as well, chosen
  with `EndpointConfig::backend`. Our own, `switchy_quic_wire`, is the default.
- `test-utils`: `conformance`, the tests every backend passes.

## Tests

- `tests/cores.rs`: every pair of backends over a network with faults, in
  virtual time. Needs `quinn` and `noq` for all pairs.
- `tests/conformance.rs`: the public API on the runtime of the build, over
  loopback or simulated. Needs `test-utils`.
- `tests/simulator.rs`: loss, latency and partitions, the same each time. Needs
  `simulator` and `test-utils`.

Run those in simulation on their own, with `--no-default-features`.
