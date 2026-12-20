# Switchy HTTP Cookie

An RFC 6265bis (draft 20) cookie jar, sans-IO and deterministic.

- **Parsing** (section 5.6): `parse_set_cookie` follows the user-agent algorithm,
  more permissive than the server grammar: control characters reject the field,
  name + value is limited to 4096 bytes, attribute values to 1024, and later
  attributes win. `parse_cookie_date` is the section 5.1.1 date algorithm
  (RFC 1123, RFC 850, asctime and sloppy variants, two-digit years).
- **Storage** (section 5.7): domain matching and host-only cookies, IP hosts,
  public-suffix rejection, default paths, `Secure` (secure origins are `https`,
  `wss` and loopback hosts), `HttpOnly` against non-HTTP APIs, the rule that an
  insecure origin may not shadow a secure cookie, `SameSite` (`Strict`, `Lax`,
  `None` requiring `Secure`, `Default`), the `__Secure-` and `__Host-` prefixes
  (case-insensitive), `Max-Age` over `Expires`, the 400-day lifetime cap,
  replacement keeping the creation time, and eviction (expired first, then
  insecure cookies of crowded domains, then least recently used).
- **Retrieval** (section 5.8): host-only / domain / path / `Secure` / `HttpOnly`
  / `SameSite` filtering with lax-allowing top-level safe navigations, the
  recommended order (longer paths first, then earlier creation), last-access
  updates, and the `Cookie` header string.
- **Clock**: every operation takes the current `SystemTime`; the `time` feature
  adds `set_now` / `header_now` reading `switchy_time::now()`, which follows the
  switchy simulator.
- **Persistence**: `CookieJar::persistent` / `CookieJar::load`, and serde
  derives on `Cookie` with the `serde` feature.
- **Public Suffix List** (feature `psl`): `psl::is_public_suffix`,
  `psl::public_suffix` and `psl::registrable_domain` over the ICANN and private
  sections, compiled into sorted tables (a rule blob with offsets, wildcard and
  exception lists) by `tests/generate_psl.rs`. Without the feature, only
  single-label domains count as public suffixes.

## Tests

- `tests/jar.rs`: storage and retrieval rules, including every prefix example of
  section 5.4.
- `tests/psl.rs`: the Public Suffix List's own test vectors
  (`tests/data/psl-tests.txt`, public domain): all pass.

## Refreshing the Public Suffix List

`src/psl/data.rs` is generated from list version 2026-12-18_13-31-53_UTC.
Download <https://publicsuffix.org/list/public_suffix_list.dat> and run

```sh
SWITCHY_PSL_FILE=/path/to/public_suffix_list.dat \
    cargo test -p switchy_http_cookie --features psl --test generate_psl -- --ignored
```

The list is licensed under the MPL 2.0; the test vectors are public domain.

## Installation

```toml
[dependencies]
switchy_http_cookie = "0.6.0"
```
