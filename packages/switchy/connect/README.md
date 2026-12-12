# Switchy Connect

Connect to hosts by identity over whatever reaches them: hole-punched
peer-to-peer paths, relays, LAN sockets, or any other transport a backend
provides. A `Link` to a peer carries independent streams and moves to a
better route (by a configurable `RoutePolicy`) without breaking the streams
already open.

With the `resume` feature, `Link::open_resumable` / `Link::accept_resumable`
hand out byte streams that outlive their route: when the link switches or a
route fails, the stream moves to the link's current route and both sides
carry on from where the other got to, with no byte lost or repeated. Streams
have application-defined kinds (each with its own window and per-link
limit), share a link-wide budget of unacknowledged bytes, stay within the
stream credit each route's backend reports, report data they hold back to
the link's throttle meter, and show up in `LinkReport::resumable`. The
configuration (`resume::ResumeConfig`: kinds, wire tag, budget, resume
window, handshake timeout) is set on the connector with
`Connector::set_resume`.

A backend may provide no more than an ordered byte pipe: `upgrade::dial` and
`upgrade::accept` prove both identities (Noise XX, or, when the pipe is
encrypted end to end and gives a channel binding, signatures over that
binding), agree on a protocol, and multiplex flow-controlled streams and
datagrams over it.

On backends that negotiate protocols themselves (QUIC ALPNs), links use
their own protocol names (`link_protocol`), so peers without links refuse
them cleanly, and a `Connector` can hand raw connections for other protocols
through `accept_raw` on the same endpoint.

## Runtimes

Tasks and timers go through `switchy_async`, on the runtime the build
selects there (the simulator over Tokio over the native runtime). With no
feature selecting one, connectors run on `switchy_async`'s native runtime
and must be driven from it: enable `tokio` to drive them from a Tokio
runtime (`tcp`, and `switchy_p2p`'s `iroh`, bring in Tokio too).

## Features

- `resume`: resumable streams over links (`switchy_connect::resume`).
- `serde`: `Serialize`/`Deserialize` for reports, events and counters, and
  for `policy::RoutePolicyOverrides` and `resume::ResumeOverrides` (partial
  overrides read from an application's configuration).
- `switchy_log`: `logging::LinkLog`, links' events as structured
  `switchy_log` records under the caller's target and message prefix.
- `tcp`: `TcpBackend`, a pipe backend over TCP.
- `simulator`: deterministic tasks, timers, randomness and sockets for the
  switchy simulator.
- `test-utils`: `testing::pipe_pair`, in-memory pipes for tests.
- `tokio`: run on Tokio (through `switchy_async`).

Backends in this crate: `P2pBackend` (any `switchy_p2p` endpoint, such as the
iroh or simulated one) and, with `tcp`, `TcpBackend`.

## Tests

The tests run on the switchy simulator: links over an in-memory backend
(route switching, draining, failover, redial, throttling, and resumable
streams across failing and throttled routes), the pipe upgrade
and multiplexer, and links across real backends in one simulation (the
`switchy_p2p` simulator endpoint, TCP pipes, and both at once, with routes
healed, slowed and partitioned).
