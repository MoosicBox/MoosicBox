# Switchy HTTP Wire

Transport-agnostic ("sans-IO") HTTP/1.1 and WebSocket wire protocol.

The crate parses and writes bytes; it never opens sockets, reads clocks or
spawns tasks. Clients and servers (`switchy_http`'s native backends) drive it
over whatever transport they have: std sockets, an async runtime's sockets, TLS
streams, or the simulator.

## What it covers

- **Messages** (RFC 9112): request and status lines, header fields, strict
  parsing with explicit size limits (`Limits`). `HeadReader` reads heads that
  come in pieces without looking at any byte twice.
- **Body framing** (RFC 9112 section 6): `Content-Length`, `chunked`, and
  close-delimited bodies, with a body size limit. Trailer fields are checked,
  and kept on request.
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
- **HTTP/2** (RFC 9113, feature `http2`): a frame codec for every frame type,
  the connection preface, `SETTINGS` negotiation, the stream state machine,
  connection and stream flow control (with `WINDOW_UPDATE` granting as data is
  released), `HEADERS` / `CONTINUATION` assembly and splitting, `PING`,
  `GOAWAY` and `RST_STREAM`, and field validation (RFC 9113 section 8). Priority
  signals are parsed and ignored; server push is disabled. `h2::Connection` is
  the state machine for either role: bytes in, events out, bytes to write out.
- **HPACK** (RFC 7541): integers, the static and dynamic tables, size updates,
  the canonical Huffman code, an encoder (indexing policy, never-indexed
  sensitive fields, Huffman when shorter) and a strictly validating decoder.
- **HTTP/3** (RFC 9114, feature `http3`): frames, settings, and the control and
  QPACK streams of a connection, for either role. QUIC, and with it streams and
  flow control, is somebody else's (`switchy_quic`). There is no server push.
- **QPACK** (RFC 9204): the static and dynamic tables, an encoder that never has
  the peer wait, and a strictly validating decoder.
- **`Alt-Svc`** (RFC 7838, feature `http3`): how a server says that it speaks
  HTTP/3.

## Conformance

- RFC 9204 Appendix B examples: all pass (unit tests in `h3::qpack`).
- RFC 7541 Appendix C examples (C.1-C.6): all pass (unit tests in `h2::hpack`).
- [hpack-test-case](https://github.com/http2jp/hpack-test-case) stories 00-19
  from five encoders (925 header blocks) decode exactly; the raw stories round
  trip through our encoder at table sizes 0, 256 and 4096
  (`tests/h2.rs`, data in `tests/data/hpack-test-case`).
- RFC 9113 connection rules (preface, first frame, settings validation, stream
  identifier rules, header block interleaving, flow-control errors, malformed
  messages, frames after reset) are covered by `tests/h2.rs`.

## Installation

```toml
[dependencies]
switchy_http_wire = "0.5.0"
```
