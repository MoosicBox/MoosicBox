# Vendored conformance data

| File | Source | License |
| --- | --- | --- |
| `urltestdata.json` | WPT `url/resources/urltestdata.json` | BSD-3-Clause (`LICENSE-WPT.md`) |
| `urltestdata-javascript-only.json` | WPT `url/resources/urltestdata-javascript-only.json` | BSD-3-Clause |
| `setters_tests.json` | WPT `url/resources/setters_tests.json` | BSD-3-Clause |
| `toascii.json` | WPT `url/resources/toascii.json` | BSD-3-Clause |
| `IdnaTestV2.json` | WPT `url/resources/IdnaTestV2.json` (generated from Unicode's file) | BSD-3-Clause / Unicode |
| `IdnaTestV2-removed.json` | WPT `url/resources/IdnaTestV2-removed.json` | BSD-3-Clause / Unicode |
| `IdnaTestV2.txt` | `https://www.unicode.org/Public/idna/latest/IdnaTestV2.txt` (18.0.0) | Unicode (`LICENSE-UNICODE.txt`) |

Fetched 2026-12-20. To refresh, download the same paths from
`https://raw.githubusercontent.com/web-platform-tests/wpt/master/` and from unicode.org, then
run `cargo test -p switchy_url -- --nocapture`. Keep `IdnaTestV2.txt` at the Unicode version
of `src/idna/tables.rs`.

`tests/wpt.rs` mirrors WPT's `url-constructor.any.js`, `url-origin.any.js`,
`url-setters.any.js`, `toascii.window.js` and `IdnaTestV2.any.js`; `tests/uts46.rs` runs
`IdnaTestV2.txt` against `switchy_url::idna` with the URL Standard's flags.
