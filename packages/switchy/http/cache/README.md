# Switchy HTTP Cache

An HTTP cache (RFC 9111) as a sans-IO policy module: no I/O (but for the optional
`disk`), no clock (callers pass request and response times), so it behaves the same
under the switchy simulator.

- `directives`: `Cache-Control` (every RFC 9111 directive plus `immutable`,
  `stale-while-revalidate` and `stale-if-error`), `Pragma: no-cache`, HTTP-date
  parsing (IMF-fixdate, RFC 850, asctime) and formatting.
- `policy`: whether a response may be stored (section 3, private or shared
  cache), freshness lifetime (`s-maxage`, `max-age`, `Expires` against `Date`,
  invalid `Expires` as expired) and heuristic freshness (10% of the time since
  `Last-Modified`, capped), age (section 4.2.3), `Vary` matching with
  normalization and `Vary: *`, reuse decisions with `no-cache`, `max-age`,
  `min-fresh`, `max-stale`, `only-if-cached`, `must-revalidate` /
  `proxy-revalidate`, conditional request fields (`If-None-Match`,
  `If-Modified-Since`), validating and freshening from a 304, and invalidation
  of the target, `Location` and `Content-Location` by unsafe methods.
- `storage`: the `Storage` trait (entries keyed by URL, one per `Vary` variant)
  and `MemoryStorage`, bounded by bytes with LRU eviction.
- `disk` (feature `disk`): `DiskStorage`, whose entries are in files and are there
  for the next run of a program, with those used last in memory. A thread of its own
  writes them, over `switchy_fs` and `switchy_thread`; damaged files count as missing.
- `HttpCache`: `lookup` (fresh / stale-while-revalidate / revalidate / miss),
  `store`, `revalidated` (304 handling) and `invalidate`.

Tests are in `tests/cache.rs` and `tests/disk.rs` (`--features disk,simulator`).

## Installation

```toml
[dependencies]
switchy_http_cache = "0.6.0"
```
