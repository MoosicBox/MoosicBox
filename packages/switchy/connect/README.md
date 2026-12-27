# Switchy Connect

Connect to hosts by identity over whatever reaches them: hole-punched
peer-to-peer paths, relays, LAN sockets, or any transport a backend
provides. A link to a peer carries independent streams over the best route
it has, moves to a better one without breaking them, and survives losing
any one route.

## Quick start

A `Node` wires an identity, its backends and every setting below in one
builder:

```rust,ignore
use std::time::Duration;
use switchy_connect::homes::{Home, Homes};
use switchy_connect::node::Node;
use switchy_connect::resume::{DEFAULT_KIND, ResumeConfig};
use switchy_p2p::{PeerAddr, SecretKey};

// Homed on two relays: a route through each, so losing one loses nothing.
let homes = Homes::new([
    Home::new("primary", ["https://relay-a.example"]),
    Home::new("standby", ["https://relay-b.example"]),
]);
let node = Node::builder(SecretKey::generate())
    .protocol(b"chat/1")
    .resume(ResumeConfig::default())
    .dial_timeout(Duration::from_secs(10))
    .bind_iroh_homes(homes) // the `iroh` feature; or `bind_homes` with your own binder
    .await?
    .build();

// Dialing: one link per peer, shared by concurrent callers.
let link = node.connect(PeerAddr::new(peer_id)).await?;
let mut stream = link.open_resumable(DEFAULT_KIND).await?;

// Accepting: the links peers open.
while let Some(link) = node.accept().await {
    while let Some((kind, stream)) = link.accept_resumable().await { /* ... */ }
}
```

`examples/two_nodes.rs` runs the whole story on the switchy simulator (a
simulated network and clock, in one process, no network needed): two nodes
homed on two relays link up, open a resumable stream, lose the relay under
it, and carry on.

```sh
cargo run -p switchy_connect --example two_nodes --features resume
```

`examples/forward.rs` forwards a byte stream and datagrams between two
such nodes, is refused a target, and keeps its forward through a relay
dying:

```sh
cargo run -p switchy_connect --example forward --features forward
```

## The pieces

Every piece the builder wires stays reachable (`Node::connector`,
`Node::pool`, `Node::homes`), and each can be used on its own.

### Links and routes

- **Identity.** A host is its public key (`switchy_p2p::PeerId`); addresses
  (`PeerAddr`) are only hints for finding it.
- **`Connector`**: this host's identity over its backends. `connect` returns
  a `Link` to a peer; `accept` the links peers open.
- **`Link`**: one logical connection to a peer. It dials every backend that
  could reach the peer at once, comes up on the first route, and adds the
  others as standby routes. Streams (`open_bi`, `accept_bi`) and datagrams
  go over the current route.
- **`RoutePolicy`**: how routes are scored (latency, throughput, relayed or
  direct, a preferred order, throttling), how often, and by how much a
  candidate must win before the link moves. A move is make-before-break:
  new streams go to the new route while open ones finish on the old. When
  the current route fails, the link moves at once; with none left it
  redials, and closes only after `reconnect_window`, or once the peer
  answers that it no longer has the link (it was restarted, say).
- **Throttling.** Each side meters what it sends; a relay's rate limit
  shows as a throughput plateau with a rising round trip, and the link
  moves off the throttled route. Either side's evidence counts.

### Backends

A `Backend` is one way of reaching hosts. The least it provides is an
ordered byte pipe: the connector then proves both identities (Noise XX, or
signatures over an encrypted pipe's channel binding), agrees on a protocol,
and multiplexes flow-controlled streams over it (`upgrade`). Backends with
their own sessions (QUIC) pass them through.

- `P2pBackend`: any `switchy_p2p` endpoint (iroh, or the simulated one).
- `TcpBackend` (the `tcp` feature): plain TCP pipes.
- `FedBackend`: never dials; another component that owns an endpoint (a
  listener with its own protocols and checks) hands it the connections
  meant for links through its `Feed`.

On backends that negotiate protocols (QUIC ALPNs), links use their own
protocol names (`link::link_protocol`), so a peer without links refuses
them cleanly, and raw connections for other protocols are handed over from
`Connector::accept_raw` on the same endpoint.

### Homes

A relay serves one connection per endpoint id, so to be reachable through
several relays a host binds one endpoint per `Home` (a named set of
relays), all with its key. `Homes::bind` (or `NodeBuilder::bind_homes`)
makes each a backend that dials only through its own home's relays, so a
link to a peer homed the same way has one route per relay. `Homes::addr`
adds every home's relays to a peer's address, `Homes::prefer` prefers
routes by their home's place, and `Homes::dial_with_retry` retries a plain
one-route dial once through a standby home.

### Relays

`relays::RelayPolicy` chooses which relays an application's endpoints use,
in code or from configuration:

- `Auto` (the default): iroh's public relays (run by n0) with n0's
  address lookup, and the application's own relays as a standby home, so
  peers stay reachable when n0's relays fail;
- `N0`: n0's relays and address lookup only;
- `Own`: the application's own relays only;
- `Disabled`: direct paths only;
- `Custom { urls, standby }`: these relays, and standby relays on a second
  home.

The application names its own relays (the crate has none built in), and
may name their home, which names their routes in link reports:

```rust,ignore
use switchy_connect::relays::{AddressLookup, RelayConfig, RelayPolicy, Relays};

let relays = Relays::new(config.relay) // a RelayPolicy or RelayConfig
    .own(["https://relay.example.com"])
    .own_name("example")
    .lookup(AddressLookup::Auto); // or On/Off: publish and look up through n0
let node = Node::builder(secret)
    .protocol(b"chat/1")
    .relays(relays) // the `iroh` feature; or `bind_relays` with your own binder
    .await?
    .build();
```

`Relays::relay_homes` lists the homes to bind (one endpoint per home, the
primary first; only the primary publishes its address) and `Relays::homes`
the `Homes` links route through, so under `Auto` a link has a route
through n0's relays and one through the application's, and moves to the
latter when n0's fail. An application binding a single endpoint instead
binds `Relays::single_home`: under `Auto`, n0's relays with the
application's as fallback relays, which join once the endpoint has had no
connected relay for `fallback_after` (30 seconds by default) or a relay
refuses it.

With the `serde` feature, `RelayPolicy` and `RelayConfig` read from any
format serde reads, tagged by `mode` (`auto`, `n0` or `default`, `own`,
`disabled`, `custom`):

```toml
[relay]
mode = "custom"
urls = ["https://relay-a.example.com"]
standby = ["https://relay-b.example.com"]
lookup = true             # RelayConfig: "auto" (the default), "on"/true, "off"/false
fallback_after_ms = 10000 # RelayConfig: how long a single endpoint waits for n0's relays
```

### Resumable streams (the `resume` feature)

`Link::open_resumable` and `Link::accept_resumable` hand out byte streams
that outlive their route: when the link switches or the route under a
stream fails, the stream moves to the link's current route and both sides
carry on from where the other got to, with no byte lost or repeated.
Streams have application-defined kinds, each with its own window and
per-link limit, share a link-wide budget of unacknowledged bytes, and stay
within each route's stream credit. `resume::ResumeConfig` configures them
(`Connector::set_resume`, `NodeBuilder::resume`).

### Forwarding (the `forward` feature)

A peer asks for a *target* by name (any bytes, or UTF-8 text) and the
accepting side decides what the name means and who may reach it: its
`forward::Resolver` answers with a byte stream to join (a TCP connection),
a datagram socket (a connected UDP socket), or a refusal (not found,
forbidden, unavailable with a reason, busy, or a code of the application's
own). The request, the answer and the length-prefixed datagrams are the
same on every route, and the protocol's names (its plain protocol, its
resumable stream kind, its version) are a `forward::ForwardConfig`, so an
application that already speaks this wire keeps its own.

```rust,ignore
use switchy_connect::forward::{ForwardConfig, ForwardLimits};

// Accepting: serve forwards on links, up to 8 per link, 256 at once.
let host = Node::builder(secret)
    .protocol(b"chat/1")
    .forwarding(MyResolver, ForwardLimits::new())
    .build();
while let Some(link) = host.accept().await {
    // Forwards are served; other resumable streams come out.
    while let Some((kind, stream)) = host.accept_stream(&link).await { /* ... */ }
}

// Requesting: over the link as a resumable stream, or by the fallback.
let client = Node::builder(secret)
    .protocol(b"chat/1")
    .forward_config(ForwardConfig::new())
    .forward_fallback(MyPlainDial) // a peer without links, or a full link
    .build();
let mut forwarded = client.forward_to(PeerAddr::new(host_id), b"api").await?;
```

- **Over links**, a forward is a resumable stream of its own kind: a
  forwarded TCP connection survives the link moving between routes, and
  each link takes up to `ForwardLimits::per_link` at once.
- **The fallback.** A peer whose links take no forwards (or that has no
  room on its link for another) is reached on a plain stream the
  application's `ForwardFallback` opens; `Forwarding::serve_session`
  serves a plain connection's streams on the other side, and
  `forward::request` asks on any stream. `Node::forward_over_link` stops at
  the link, for an application that goes the other way itself.
- **Limits.** One `Forwarding` serves every route within one limit of
  forwards at once; one past it is answered busy before its request is
  read.
- **Tunnels.** `forward::tunnel::serve` forwards every connection a local
  listener accepts; `forward::tunnel::offer` offers one forward on a fresh
  port for one connection that proves itself with a random token.
- **Counters.** `Node::forward_report` and `Forwarding::report` list the
  live forwards (target, route, bytes) and count every one; both have text
  forms for status pages.
- **Ending joined forwards.** The resolver is asked once per forward; to
  end forwards already joined when the target stops being the requester's
  (a grant revoked or expired), answer with `Destination::stream_until(stream,
  stop)` or `Destination::datagrams_until(socket, stop)` (a
  `forward::Stoppable`): when the `stop` future completes, the forward ends.
- **Peer text.** Refusal reasons and close reasons a peer sent are printed
  with control characters escaped, so they can't drive a terminal.

### Publishing (the `publish` feature)

A host behind NAT or a firewall publishes named targets on a public relay
it dials, and visitors reach them by link: the relay answers each publish
with `https://<slug>.<domain>/` and, for each visitor, opens a stream on
the host's connection that is a forward request for the slug, answered by
the host's `forward::Resolver` like any other forward. The relay's side is
the `switchy_share_relay` crate.

```rust,ignore
use switchy_connect::publish::{PublishConfig, Publisher, generate_secret};

let publisher = Publisher::connect(&endpoint, &relay_addr, PublishConfig::new(), timeout).await?;
let secret = generate_secret()?; // keep it: the same name and secret keep the same link
let published = publisher.publish("api", &secret).await?.expect("published");
println!("{}", published.url);
publisher.serve(&forwarding).await; // until the connection closes
```

- **Slugs** are `<name>-<token>`, the token a hash of a tag, the host's
  key and its secret (`publish::SlugScheme`), which the relay checks on
  every publish: only the host that made a slug can publish it again.
- **Long tokens.** `Publisher::publish_with_token_len(name, &secret,
  publish::LONG_TOKEN_LEN)` asks for a 100-bit token instead of the
  scheme's (60 bits by default): a different link, which no other host can
  find, and which the relay keeps for its maker. Links already handed out
  keep their tokens. A scheme whose tokens are `LONG_TOKEN_LEN` by default
  (`SlugScheme::with_token_len`) keeps every slug its maker's
  (`SlugScheme::kept_token_len`).
- **The wire** is a control stream of length-prefixed JSON messages
  (publish, withdraw; published, withdrawn, refused) and one forward
  stream per visitor. Its names and limits (protocol, slug tag, token and
  name lengths, message size, per-host quota, the forward configuration,
  timeouts, close code) are a `publish::PublishConfig`, so an application
  that already speaks it keeps its own. A host waits
  `PublishConfig::answer_timeout` (30 s by default) for each answer, then
  closes the connection.

An `Admission` decides which peers may join the links a connector accepts:
it sees each inbound channel (the peer, the backend, anything the backend
proved about it as a `Credential`) before the link handshake runs on it,
and refuses with a close code and reason, or admits, holding a value for
the channel's lifetime, granting the link a credential (`Link::grant`), and
setting the link's per-kind stream limits before it answers any stream.
`NodeBuilder::admission` (or `Connector::new_admitting`) puts it in place
before the connector accepts anything; `Connector::set_admission` applies
from then on.

### The pool

A `LinkPool` keeps one live link per application-chosen key: concurrent
callers share one dial, a closed link is dialed again, and a peer that
refuses the protocol ends the dial at once. It can remember such a refusal
for a while (`with_unsupported_memory`), tell a `Fallback` of every refusal
so the application can go another way, and call a hook on each new link.
`Node::dial` and `Node::connect` go through the node's pool.

### Overrides

`policy::RoutePolicyOverrides` and `resume::ResumeOverrides` override only
the knobs an application's configuration names, over the defaults set in
code. With the `serde` feature they read from any format serde reads
(`interval_ms`, `throttle_hold_ms`, a kind's `window` by its name...).

### Observability

- **Reports.** `Connector::report` and `Link::report` snapshot everything:
  backends with their relays and details, each link's routes with every
  path and its measurements, how each was secured, the latest route
  decision with each candidate's score by criterion (and the peer's, on the
  side that follows it), throttle evidence, traffic, resumable streams by
  kind, and recent history. With `serde` they serialize as they are.
- **Events.** `Connector::observer` and `Link::observer` stream what
  happens (dials per backend and why a backend was skipped, routes joining,
  decisions, switches and why, throttling, paths changing under a route),
  each with a bounded history.
- **Counters.** `ConnectorCounters`: dials and their outcomes, routes by
  kind, hole punches, switches by reason, throttling, bytes.
- **Text.** Routes, decisions, events, throttle evidence, connector reports
  and resumable stream reports have `Display` forms for logs and status
  pages; text a peer chose has its control characters escaped or replaced.
- **Logs** (the `switchy_log` feature). `logging::LinkLog` logs a link's
  events as structured records under the application's target and message
  prefix; `NodeBuilder::link_log` follows every link with one, on tasks the
  application's own spawner runs (`NodeBuilder::spawner`).

## Runtimes

Tasks and timers go through `switchy_async`, on the runtime the build
selects there (the simulator over Tokio over the native runtime). With no
feature selecting one, connectors run on `switchy_async`'s native runtime
and must be driven from it: enable `tokio` to drive them from a Tokio
runtime (`tcp` and `iroh` bring in Tokio too). A plugin loaded as a dynamic
library can run them on its host's executor (`switchy_async/injected`).

## Features

- `forward`: forwarding to named targets over links or a plain fallback,
  and loopback tunnels (`switchy_connect::forward`; needs `resume`).
- `publish`: publishing named targets on a public relay
  (`switchy_connect::publish`; needs `forward`).
- `iroh`: `NodeBuilder::bind_iroh_homes` and `NodeBuilder::relays`, an
  iroh endpoint per home, and `RelayHome::iroh_config`.
- `resume`: resumable streams over links (`switchy_connect::resume`).
- `serde`: `Serialize`/`Deserialize` for reports, events and counters, and
  for the overrides and relay policies.
- `switchy_log`: `logging::LinkLog` and `NodeBuilder::link_log`.
- `tcp`: `TcpBackend`, a pipe backend over TCP.
- `simulator`: deterministic tasks, timers, randomness and sockets for the
  switchy simulator.
- `test-utils`: `testing::pipe_pair`, in-memory pipes for tests.
- `tokio`: run on Tokio (through `switchy_async`).

## Tests

The tests run on the switchy simulator: links over an in-memory backend
(route switching, draining, failover, redial, throttling, and resumable
streams across failing and throttled routes), the pipe upgrade and
multiplexer, links across real backends in one simulation (the
`switchy_p2p` simulator endpoint, TCP pipes, and both at once, with routes
healed, slowed and partitioned), homes on simulated relays, relay
policies (each mode's homes, their configuration forms, and a link moving
from n0's relays to the application's when n0's die), the pool,
admission, nodes linked through two relays that survive one dying, and
forwarding (the wire, answers and refusals, datagrams, busy links and the
fallback, a forward outliving its relay, tunnels and counters), and
publishing (the control messages, slugs, and a publisher against a relay).
