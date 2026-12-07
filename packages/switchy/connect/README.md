# Switchy Connect

Connect to hosts by identity over whatever reaches them: hole-punched
peer-to-peer paths, relays, LAN sockets, or any other transport a backend
provides. A `Link` to a peer carries independent streams and moves to a
better route (by a configurable `RoutePolicy`) without breaking the streams
already open.

A backend may provide no more than an ordered byte pipe: `upgrade::dial` and
`upgrade::accept` prove both identities (Noise XX, or signed nonces when the
pipe is already encrypted), agree on a protocol, and multiplex flow-controlled
streams and datagrams over it.

## Features

- `tcp`: `TcpBackend`, a pipe backend over TCP.
- `simulator`: deterministic tasks, timers, randomness and sockets for the
  switchy simulator.
- `test-utils`: `testing::pipe_pair`, in-memory pipes for tests.
