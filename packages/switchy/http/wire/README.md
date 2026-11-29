# Switchy HTTP Wire

Transport-agnostic ("sans-IO") HTTP/1.1 and WebSocket wire protocol.

The crate parses and writes bytes; it never opens sockets, reads clocks or
spawns tasks. Clients and servers (`switchy_http`'s native backends) drive it
over whatever transport they have: std sockets, an async runtime's sockets, TLS
streams, or the simulator.

## What it covers

- **Messages** (RFC 9112): request and status lines, header fields, strict
  parsing with explicit size limits (`Limits`).
- **Body framing** (RFC 9112 section 6): `Content-Length`, `chunked`, and
  close-delimited bodies, with a body size limit.
- **Request smuggling defences**: a request carrying both `Content-Length` and
  `Transfer-Encoding`, differing `Content-Length` values, `Transfer-Encoding`
  whose final coding is not `chunked`, obs-fold, whitespace before a colon,
  bare CR or LF, and oversized heads are all rejected, with the status a server
  should answer (`Error::status`).
- **Connection reuse**: `keep_alive` from the version and `Connection` header.
- **URLs** (RFC 3986): absolute `http`/`https`/`ws`/`wss` URLs, reference
  resolution with dot-segment removal, query encoding.
- **Redirects** (RFC 9110 section 15.4): method rewriting, credential stripping
  across origins, and limits, as a pure decision function.
- **WebSocket** (RFC 6455): handshake keys and validation, frame encoding and
  decoding, masking, fragmentation, control frames, close codes, message size
  limits.

## Installation

```toml
[dependencies]
switchy_http_wire = "0.5.0"
```
