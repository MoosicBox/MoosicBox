# Switchy QUIC wire

QUIC version 1 (RFC 9000, 9001 and 9002) without sockets, clocks or tasks.

`endpoint::Endpoint` turns received datagrams into events, and requests into
datagrams to send. Whoever drives it passes in the time and a source of random
bytes, so the same code serves real and simulated networks. `switchy_quic` is
such a driver.

## What it does

- Clients and servers, with streams both ways and one way, flow control, resets
  and stops.
- Loss recovery, CUBIC congestion control (RFC 9438) and pacing.
- Key updates, stateless resets, version negotiation, and address validation
  with Retry.
- Discovery of larger datagrams that arrive, up to `Config::max_datagram`.

It does not do connection migration, 0-RTT, datagrams (RFC 9221) or ECN.

## Encryption

- `tls` (default): TLS 1.3. All cryptography is that of `rustls` and `ring`.
- `plain`: **nothing is encrypted or authenticated.** For simulated networks
  only.
