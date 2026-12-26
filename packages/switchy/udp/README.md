# Switchy UDP

UDP sockets with Tokio's API, natively or simulated.

With `net`, `UdpSocket` is `switchy_async::net`'s: the operating system's, on
whichever runtime the build selects (`native` and `tokio` also select one). The
`simulator` feature takes precedence.

## The simulator

A simulated socket belongs to the node of the run's network (`switchy_network`)
that binds it, and its datagrams have that network's faults: they take the
link's latency, and may be lost, duplicated, overtaken by later ones, or cut off
by a partition. A node that crashes loses its sockets.

- A node has the address `switchy_network::address_of` gives its name (an IPv6
  one too), and loopback addresses reach only itself. `UdpSocket::bind` fails
  with an address of another node.
- A socket bound to a loopback address hears only its own node; one bound to an
  unspecified address hears everyone.
- A connected socket hears only its peer. Sending from it to a port nobody is
  bound to makes its next operation fail with `ConnectionRefused`, unless the
  network keeps the answer from arriving, as on Unix.
- A datagram longer than the buffer it is received into is cut, as on Unix.
- A port is one socket's, even where a system would share it between addresses.

There is no multicast or broadcast, and socket options are not simulated.

`tests/conformance.rs` runs the same scenarios natively and simulated.
