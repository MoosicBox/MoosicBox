# Switchy Share Relay

A public relay for links to apps on machines that dial it: ngrok-style
sharing, from your own code, or with the `switchy-share-relay` binary.

A host behind NAT or a firewall dials the relay and publishes apps on its
connection (`switchy_connect`'s `publish` feature); the relay answers each
publish with a link, `https://<slug>.<domain>/`. A visitor opening the link
reaches the relay's public port, which routes the request by host name to
the host's connection and opens a stream to the slug there; the host's
resolver decides, on every stream, what the slug still reaches.

## Quick start

```rust,ignore
use std::sync::Arc;
use std::time::Duration;
use switchy_connect::publish::PublishConfig;
use switchy_share_relay::front::{DefaultSite, load_tls};
use switchy_share_relay::server::Server;
use switchy_share_relay::{PublicBase, ShareRelay, load_or_create_key};

let config = PublishConfig::new();
// The key lives in a file, so the address hosts dial survives restarts.
let key = load_or_create_key("relay.key".as_ref())?;
let endpoint = /* any switchy_p2p endpoint with `key`, for config.protocol */;
let listener = switchy_tcp::TcpListener::bind("0.0.0.0:443").await?;

let relay = ShareRelay::new(PublicBase::new("https", "share.example.com"), config);
let running = Server::new(relay, Arc::new(DefaultSite { contact: Some("abuse@example.com".into()) }))
    .with_tls(load_tls("wildcard.pem".as_ref(), "wildcard-key.pem".as_ref())?)
    .with_blocklist("blocked.txt", Duration::from_secs(30))
    .start(endpoint, listener)?;
```

And a host, with `switchy_connect`:

```rust,ignore
let publisher = Publisher::connect(&endpoint, &relay_addr, PublishConfig::new(), timeout).await?;
let published = publisher.publish("api", &secret).await??; // keep `secret`: same name, same link
println!("{}", published.url);
publisher.serve(&forwarding).await; // visitors' streams, through your resolver
```

`examples/share.rs` runs all of it on loopback: a relay, a host publishing
a local HTTP app, and a visitor fetching it by its link.

```sh
cargo run -p switchy_share_relay --example share --features server
```

## The pieces

- **`ShareRelay`**, the core: serves hosts' connections (`serve_host`, or
  `accept_hosts` on any `switchy_p2p` endpoint), checks every publish, and
  opens visitors' streams by slug (`open`). A slug is `<name>-<token>`,
  the token a hash of the host's key and a secret it keeps, so only that
  host can publish it again, and it keeps its link across reconnects and
  relay restarts. Names, secrets, a per-host quota (`max_per_host`) and a
  blocklist (`set_blocked`) are checked on every publish; a host whose
  connection closes takes its slugs offline with it. The relay never lists
  what it carries. `HostLimits` (`ShareRelay::with_limits`) bounds hosts:
  10,000 connections at once and 64 per IP address, 30 s for a handshake
  and 60 s to open the control stream, and control requests answered 64
  in a burst then 8 a second. A host has one live connection: a newer one
  replaces the older. `host_transport_limits` are the QUIC limits to
  accept hosts with. A slug published with a long token
  (`Publisher::publish_with_token_len`) stays its maker's; another host
  publishing over it is refused.
- **`PublicBase`**: how links are written (`<scheme>://<slug>.<domain>[:<port>]/`)
  and read back from host names.
- **`front::Front`** (the `front` feature): the public front. One port
  serves HTTP and HTTPS (a TLS handshake starts with a byte no HTTP request
  does); a request is routed by its `Host`, its head replayed on the
  slug's stream, and bytes relayed both ways (keep-alive and WebSockets
  included). The application's part is a `front::Site`:
  - `accepts`: which slugs it routes at all;
  - `screen`: let a request through, rewrite its head, or answer it at the
    relay (a notice before a link's first page, say);
  - `wrap`: change what the app sends back (scope its cookies, add HSTS);
  - `page` and `render`: the text of the index, not-found, forbidden,
    unreachable, bad-request and too-large pages.
  `front::DefaultSite` routes everything, with plain pages and an abuse
  contact.

  `front::FrontLimits` (`Front::with_limits`, `Server::with_limits`)
  bounds visitors: 15 s for a connection's first byte, TLS handshake and
  request head together; 3,500 connections waiting for that at once (one
  more is answered `503`); 192 connections relayed to one slug at once;
  and a relayed connection closed after 10 minutes with no bytes either
  way.

  `Visit::peer` is where the visitor came from, for a site to pass on (an
  `X-Forwarded-For` it adds, say): the connection's peer
  (`Front::serve_from`; `Server` hands it over), or, behind a proxy you
  trust, a header it sets (`ClientAddr::Header("Fly-Client-IP")`) or a
  PROXY protocol header (`ClientAddr::ProxyProtocol`), set with
  `with_client_addr`.
- **`server::Server`** (the `server` feature): a whole relay over any
  endpoint and any listener (`switchy_connect::forward::tunnel::Listener`),
  with a blocklist file read again on an interval, every task run by the
  application's spawner (`with_spawner`), and `Running::stop`.
- **Files**: `load_or_create_key` (64 hex digits, created readable by this
  user alone), `parse_blocked` and `read_blocklist` (one key per line, `#`
  comments).

The wire (protocol name, slug tag, token and name lengths, message size,
quotas, timeouts, close code) is `switchy_connect::publish::PublishConfig`,
shared by both sides, so an application that already speaks this protocol
under its own names keeps them.

The relay terminates visitors' HTTPS (it needs a certificate for
`*.<domain>`), so it sees the traffic it carries, as any HTTPS proxy does.

## The binary

```sh
switchy-share-relay --domain share.example.com \
    --tls-cert wildcard.pem --tls-key wildcard-key.pem --http 0.0.0.0:443 \
    --contact abuse@example.com --blocked blocked.txt
```

It binds an iroh endpoint on `--quic` (UDP, `0.0.0.0:4433` by default)
with its key from `--key-file`, prints its id and addresses, and serves
`DefaultSite`. Point `*.<domain>` at it.

## Features

- `front`: the public HTTP(S) front.
- `server`: a whole relay (`server::Server`).
- `bin`: the `switchy-share-relay` binary (Tokio, iroh).

## Tests

The tests run relays and hosts on loopback (iroh endpoints for hosts, TCP
for visitors): links reached until withdrawn, refused, or their host goes
offline; slugs kept across reconnects and distinct per host; names,
quotas and the blocklist file; a site's routing, screening, wrapping and
pages; HTTPS and HTTP on one port; slow, crowded and idle visitors cut
off; hosts' connections replaced and timed out; long tokens kept by their
makers; and visitors' addresses from the socket, a header or a PROXY
header.
