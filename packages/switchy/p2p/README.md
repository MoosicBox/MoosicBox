# Switchy P2P

Peer-to-peer connections between identities, behind one contract that every
backend implements.

A peer is its Ed25519 public key (`PeerId`); addresses (`PeerAddr`, a set of
`AddrHint`s) only say where to look. An `Endpoint` dials a peer by identity for
an application protocol (ALPN-style bytes) and accepts its peers' connections;
the handshake proves both identities. A `Connection` carries any number of
reliable, ordered bidirectional streams (`SendStream` / `RecvStream`, with
finish, reset, stop and stopped) and optionally unreliable datagrams, and
reports its routes (`RouteInfo`: direct or relayed, with counters and RTT) so
callers can see and score how it reaches the peer.

Stream errors carry a `StreamError` inside the `std::io::Error` they return
(read it back with `StreamError::of`), so a peer's reset or stop code reads the
same on every backend. The `std::io::Error`'s kind is `StreamError::io_kind`
on every backend: `ConnectionReset` when the peer reset or stopped the stream,
`NotConnected` when this side already closed it or the connection is gone.

## Runtimes

The core (identities, addresses, routes, errors, the endpoint contract and
observers) needs no particular async runtime: it depends on `switchy_async`
with its `native` backend only as the floor, so whichever runtime the build
selects (Tokio or the simulator, when anything in the build enables
`switchy_async/tokio` or `switchy_async/simulator`) is the one it uses. The
`iroh` feature enables Tokio (iroh runs on it); `simulator` enables
`switchy_async`'s simulator.

## Cargo Features

- `default` = `[]`
- `simulator`: `switchy_p2p::simulator`, a backend over `switchy_network`, the
  deterministic simulated network of switchy simulations. For tests and
  simulations only: it turns on `switchy_random/simulator`, which makes every
  key and nonce in the build come from the simulation's seeded generator.
- `serde`: `Serialize`/`Deserialize` for `PeerId` (hex text in human-readable
  formats, 32 bytes otherwise, as iroh's keys) and `SecretKey`. `PeerId` also
  parses iroh's base32 text.
- `test-utils`: `switchy_p2p::conformance`, the test suite every backend
  passes, generic over any `Endpoint`.
- `iroh`: `switchy_p2p::iroh`, the iroh backend. `IrohEndpoint` implements the
  `Endpoint` contract over iroh 1.5 (hole punching, relays with runtime control
  and fallback relays, per-path routes and statistics, QUIC datagrams). Runs on
  Tokio (the feature enables `switchy_async/tokio`), never in a simulation.
  It asks the router to open a port, as iroh does, unless
  `IrohConfig::port_mapping` is off. `IrohConfig::check` validates a configuration without binding;
  `PeerId`/`SecretKey` convert to and from iroh's `PublicKey`
  (`EndpointId`) and `SecretKey`. With `test-utils` it also has local
  endpoint pairs for tests.
- `iroh-test-relay`: local iroh relay servers for tests (implies `iroh` and
  `test-utils`).
- `fail-on-warnings`: treat warnings as errors (CI use).

## The simulator backend

`SimEndpoint` binds an endpoint to a UDP socket (`switchy_udp`) of a simulated
machine, which can have several, each on its own port. Since the network
loses, duplicates, delays and reorders datagrams as its link policies say,
connections run a small transport of their own:

- a three-way handshake in which each side signs the other's challenge, so a
  dial proves the `PeerId` it asked for (a wrong identity or an unaccepted
  protocol is refused; the latter with `NO_APPLICATION_PROTOCOL`);
- one reliable, ordered packet sequence per connection, with cumulative and
  selective acknowledgements, loss detection, retransmission timers and a
  congestion window;
- streams as frames on that sequence, each with its own receive window
  (`TransportLimits::stream_receive_window`, bounded by `receive_window`, as
  the simulator has no connection-wide window of its own), and a limit on
  concurrent streams
  (`TransportLimits::max_concurrent_bidi_streams`; there are no
  unidirectional streams, so `max_concurrent_uni_streams` is ignored);
- an idle timeout (`TransportLimits::max_idle_timeout`, closing with
  `CloseReason::TimedOut`), kept from firing on quiet connections by path
  probes;
- datagrams of up to `MAX_DATAGRAM` bytes.

An endpoint's address holds its socket's address (`AddrHint::Direct`) and its
relays (`AddrHint::Relay("https://<relay node>/")`). Relays given as fallback
ones (`SimEndpointConfig::with_fallback`) join once its own refuse it or stop
answering, as the iroh backend's do. `SimRelay` runs a relay on its own node, optionally rate limited (bytes per second from
each endpoint, behind a bounded queue: a sender past the limit sees its round
trip rise and its excess dropped, as behind a real throttled relay) to model
throttling, and (with `SimRelayConfig` and `RelayAccess`) refusing
endpoints it does not admit. A dial tries every route at once; the connection uses the
direct route whenever the peer answers on it, falls back to a relay when the
direct route goes quiet (a partition), and upgrades back to direct once the
nodes reach each other again, as hole punching would.

A crashed node (`switchy_network::node_down`) closes its endpoint; its peers'
connections close with `CloseReason::Reset`.

Simulated endpoints and connections record every event of `switchy_p2p::observe`
that applies to them: relays connecting, lapsing and refusing, home relay and
address changes, each dial and incoming connection from start to success,
refusal or failure (with attempt numbers and durations), paths opening, going
silent and being selected (a relayed connection going direct is a
`PathSelected` from the relay to the direct path), and closes with their
reasons. `details()` on endpoints, connections, routes and `SimRelay` show the
rest: registrations, RTT estimates, congestion window, packets in flight,
retransmissions, streams, relay counters.

Everything runs on the simulated clock: in a simvar simulation, or with
`simulator::simulate`, which runs a future in a fresh simulation context whose
clock moves a millisecond per runtime step. The same seed replays the same run.

```rust
use switchy_p2p::simulator::{SimEndpoint, SimEndpointConfig, SimRelay, simulate};
use switchy_p2p::{Connection as _, Endpoint as _, EndpointConfig, Incoming as _, SecretKey};

simulate(1, || async {
    let _relay = SimRelay::spawn("relay", Some(1_000_000)).unwrap();
    let config = |node: &str| {
        let endpoint =
            EndpointConfig::new(SecretKey::generate()).with_protocols(vec![b"echo".to_vec()]);
        SimEndpointConfig::new(node, endpoint).with_relay("relay")
    };
    let alice = SimEndpoint::bind(config("alice")).unwrap();
    let bob = SimEndpoint::bind(config("bob")).unwrap();
    bob.online().await;

    // No direct route: the connection goes through the relay.
    switchy_network::partition(["alice"], ["bob"]);
    let bob_addr = bob.addr();
    switchy_async::task::spawn(async move {
        let connection = bob.accept().await.unwrap().accept().await.unwrap();
        connection.closed().await;
    });
    let connection = alice
        .connect(&bob_addr, b"echo", &Default::default())
        .await
        .unwrap();
    assert!(connection.routes().iter().any(|route| route.selected && route.kind.is_relayed()));
});
```

## Conformance

With `test-utils`, a backend's tests implement `conformance::Harness` (two
endpoints that reach each other) and run `conformance::run_all`, or its test
functions one by one: connect and accept by protocol, refusal of a wrong
protocol and of a wrong identity, stream round trips, multi-megabyte transfers,
many concurrent streams, reset and stop codes, close codes and reasons,
endpoint close, routes and datagrams, and what each of those lets callers
observe (dials and incoming connections from start to end, refusals, closes
with their reasons, the selected path's opening and selection, history,
subscriptions and replays). The simulator runs the suite directly,
through a relay, and over a lossy, duplicating, reordering network, plus its
own tests of loss, partitions, relay fallback and upgrade, throttling, crashes
and determinism. The iroh backend runs it over local endpoint pairs (with
`iroh` and `test-utils`, without `simulator`, since the suite runs on
`switchy_async`'s selected runtime and iroh needs Tokio).

## Installation

```toml
[dependencies]
switchy_p2p = "0.5.0"
```

## License

Licensed under the same terms as the parent project.
