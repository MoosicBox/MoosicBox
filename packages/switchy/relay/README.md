# Switchy Relay

Host an iroh relay server from your own code, or run one with the
`switchy-relay` binary. Peers of `switchy_p2p`'s iroh backend (and the
`switchy_connect` nodes over it) reach each other through relays until
they find a direct path; this crate runs iroh-relay's own server, at the
version iroh's clients speak, behind a typed configuration.

## Quick start

```rust,ignore
use switchy_relay::{Access, Limits, RateLimit, Relay, RelayConfig, TlsConfig};

// A public relay: Let's Encrypt certificates, QUIC address discovery,
// each client's sending rate limited.
let relay = Relay::spawn(
    RelayConfig::new()
        .with_tls(TlsConfig::lets_encrypt(
            ["relay.example.com"],
            "ops@example.com",
            "/var/lib/relay/certs",
        ))
        .with_quic_addr_discovery(true)
        .with_limits(Limits::new().with_client_rx(
            RateLimit::new(4_194_304.try_into()?).with_max_burst_bytes(16_777_216.try_into()?),
        ))
        .with_access(Access::Everyone),
)
.await?;

println!("relaying at {:?}", relay.url());
relay.shutdown().await?;
```

`Relay::spawn` runs on the current Tokio runtime and returns a
`RelayHandle`: its URL and bound addresses (`http_addr`, `https_addr`,
`quic_addr`, `metrics_addr`), the URLs of its health endpoints, its
counters (`metrics`), and a graceful `shutdown`.

## Configuration

`RelayConfig` covers what iroh-relay's TOML file does, with iroh-relay's
defaults (relaying on, plain HTTP on `[::]:80`, metrics on `[::]:9090`,
open to everyone):

| Setting                                          | Builder                                     | TOML                                               |
| ------------------------------------------------ | ------------------------------------------- | -------------------------------------------------- |
| Relaying on or off (QUIC address discovery only) | `with_relay`                                | `enable_relay`                                     |
| HTTP listener                                    | `with_http_bind_addr`                       | `http_bind_addr`                                   |
| HTTPS listener and certificate                   | `with_tls(TlsConfig::...)`                  | `[tls]`                                            |
| QUIC address discovery (iroh's STUN)             | `with_quic_addr_discovery`                  | `enable_quic_addr_discovery`, `tls.quic_bind_addr` |
| Rate limits                                      | `with_limits(Limits::...)`                  | `[limits]`, `[limits.client.rx]`                   |
| Prometheus metrics                               | `with_metrics_bind_addr`, `without_metrics` | `enable_metrics`, `metrics_bind_addr`              |
| Key cache                                        | `with_key_cache_capacity`                   | `key_cache_capacity`                               |
| Who may relay                                    | `with_access(Access::...)`                  | `access`                                           |

Certificates (`TlsConfig`) come from PEM files read once
(`TlsConfig::manual`) or re-read as they are renewed
(`TlsConfig::reloading`), from Let's Encrypt or another ACME directory
(`TlsConfig::lets_encrypt`), or from memory (`TlsConfig::provided` with a
`Certificate`, which can be self-signed).

Access (`Access`) is everyone, an allowlist or denylist of endpoint ids,
shared bearer tokens, or your own decision: `Access::from_fn` with a
closure over the client's id and token, or `Access::custom` with an
`AccessPolicy` that is also told when admitted connections end.

### Health endpoints

iroh-relay always serves `/ping` (200) and `/healthz` (200, JSON) on the
relay's listener, and `/generate_204` (204, iroh's captive portal check)
on plain HTTP. `RelayHandle::ping_url`, `healthz_url` and
`generate_204_url` give their URLs.

## iroh-relay's TOML files

With the `toml` feature, `RelayConfig::from_toml` and `RelayConfig::load`
read iroh-relay's configuration files as iroh-relay does, so an existing
`relay.toml` works unchanged:

```toml
enable_relay = true
http_bind_addr = "[::]:8080"
enable_quic_addr_discovery = false
enable_metrics = false

[limits]
accept_conn_limit = 20.0
accept_conn_burst = 100

[limits.client.rx]
bytes_per_second = 4194304
max_burst_bytes = 16777216
```

Differences from iroh-relay 1.5's binary:

* `access.http` (asking an HTTP service per connection) is not supported;
  use `Access::custom` in code.
* `[limits.client.rx]` needs `bytes_per_second` (iroh-relay ignores an `rx`
  table without it).
* `tls.cert_mode` may be left out (`"Manual"`), and `tls.acme_directory_url`
  sets an ACME directory (iroh-relay reads `IROH_RELAY_ACME_URL`, which the
  binary also honours).
* A `--config` file that does not exist is an error, not the defaults.

## The binary

```sh
cargo install switchy_relay --features bin
switchy-relay --config relay.toml   # or --config-path, as iroh-relay
switchy-relay --dev                  # plain HTTP on [::]:3340
```

It logs per `RUST_LOG`, honours `IROH_RELAY_ACCESS_TOKEN` and
`IROH_RELAY_ACME_URL` as iroh-relay does, and stops gracefully on Ctrl-C or
SIGTERM.

## Local relays for tests

`Relay::local()` starts a relay on `127.0.0.1` at a free port over plain
HTTP. iroh endpoints (and `switchy_p2p`'s, with
`RelayMode::Custom { urls: vec![relay.url().unwrap().into()] }`) accept
`http://` relay URLs, so nothing needs trusting; what they relay is
end-to-end encrypted QUIC either way. `RelayConfig::local()` is the same
configuration, to add access control or limits to.

`Relay::local_tls()` serves HTTPS and QUIC address discovery on loopback
with a new self-signed certificate; clients trust
`RelayHandle::certificate()` (with iroh, `CaTlsConfig::custom_roots`).

`examples/local_relay.rs` links two `switchy_connect` nodes through a relay
the example hosts:

```sh
cargo run -p switchy_relay --example local_relay
```

## Features

* `serde`: `Serialize`/`Deserialize` for the configuration and `Metrics`.
* `toml`: `RelayConfig::from_toml`, `to_toml` and `load`.
* `bin`: the `switchy-relay` binary.
