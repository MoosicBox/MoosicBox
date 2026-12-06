# `no_std` audit

Which workspace crates can build without the standard library, what stops the
rest, and roughly what each would take. Follow-up to issue #300, which found
`hyperchad_template` pulling in `std` through its dependencies. The
`hyperchad_template` chain (`hyperchad_actions`, `hyperchad_color`,
`hyperchad_transformer`, `hyperchad_transformer_models`) is being handled on its
own and isn't covered here.

## How a crate is converted

* Crates that use nothing from `std` are `no_std` outright:
  `#![cfg_attr(not(test), no_std)]` and `extern crate alloc;` when they allocate.
* Crates that use `std` for something optional get a default-on `std` feature and
  `#![cfg_attr(not(any(feature = "std", test)), no_std)]`. The feature also turns
  on the `std` features of dependencies that have them.
* Paths move from `std::` to `core::`/`alloc::`, and allocating types (`String`,
  `Vec`, `Box`, `ToString`, `format!`, `vec!`) are imported from `alloc`.
* Every existing user keeps building unchanged with default features.
* The crate is added to `CRATES` in `.github/workflows/no-std.yml`, which builds it
  with `--no-default-features` for `thumbv7em-none-eabihf`, `x86_64-unknown-none`
  and `aarch64-unknown-none`.

A package can't turn off a default feature that its workspace entry leaves on,
so a dependency only works without `std` once its workspace entry sets
`default-features = false`. That is now true of `serde`, `thiserror`, `url` and
`roxmltree`; every crate that needs their `std` feature asks for it.

## Converted

| Crate                             | How                                                                               |
| --------------------------------- | --------------------------------------------------------------------------------- |
| `moosicbox_env_utils`             | `no_std` outright: const parsing over `env!`/`option_env!`                        |
| `moosicbox_parsing_utils`         | `no_std` outright (`alloc`); `thiserror` without `std`                            |
| `moosicbox_stream_utils_models`   | `no_std` outright (`alloc`); `serde` with `alloc`                                 |
| `moosicbox_audio_pipeline_models` | `no_std` outright (`alloc`), with or without its `serde` feature                  |
| `moosicbox_fft`                   | `std` feature; without it the float functions come from `libm`                    |
| `switchy_digest`                  | `std` feature: runtime CPU detection and `io::Write`; without it a build script compiles a hardware backend only when the target enables its features |
| `moosicbox_scan_models`           | `std` feature; `openapi` needs it (utoipa is std-only)                            |
| `moosicbox_backup_models`         | `std` feature; `openapi` needs it                                                 |
| `moosicbox_dash`                  | `std` feature forwards to `roxmltree`, `url` and `thiserror`                      |

## Candidates

Effort: **S** is an afternoon, **M** a few days, **L** a project.

| Crate | Blockers | Effort | Value |
| ----- | -------- | ------ | ----- |
| `moosicbox_music_models` | Hard dependencies on `moosicbox_json_utils` (with `serde_json`), `moosicbox_date_utils` (chrono with `clock`) and `serde_json`; `strum` with `std`. The database, tantivy and JSON glue would move behind features, leaving the plain models. | M | High: most other `_models` crates depend on it |
| `moosicbox_session_models`, `moosicbox_library_models`, `moosicbox_music_api_models`, `moosicbox_menu_models`, `moosicbox_playlist_models` | `moosicbox_music_models` first; then the same `switchy_database`/`json_utils` split (session, library, music_api) and `moosicbox_paging` (music_api). | S-M each after music_models | Medium |
| `moosicbox_audio_zone_models` | Unconditional `switchy_database` and `moosicbox_json_utils` (database) dependencies for its row conversions; they'd move behind a `db` feature. | S | Medium |
| `moosicbox_date_utils` | The workspace `chrono` entry enables `clock` (std) and `serde` for everyone; it needs `default-features = false` with each user opting in, as was done for `serde`. Without its `chrono` feature the crate is already std-free. | S | Low |
| `moosicbox_paging` | `futures`, `switchy_async` and `utoipa`. The `Page` types could be `no_std` with the async helpers and OpenAPI behind features. | M | Medium |
| `moosicbox_opus_native` | ~70 float method calls (`sin`, `powi`, `log10`, `round`, `sqrt`) would go through `libm`, which must stay bit-exact against the conformance vectors; a `OnceLock` table in `encoder/celt/fix/vq.rs`; an `Arc<Mutex>` coefficient memo in `silk/decoder.rs`; test and qualification modules that read env vars, files and spawn processes. The encoder is also changing quickly, so it is best done with that work. | L | High: a pure-Rust Opus codec for embedded targets |
| `moosicbox_ogg_opus` | The whole API is `std::io::Read`/`Seek`/`Write`. Needs its own I/O traits (or a page-level API underneath the `std::io` one). | M-L | Medium |
| `switchy_regex` | A `Mutex` and atomics in the matcher pool, a `OnceLock` lazy DFA, `Arc` programs, and `HashMap`s. Needs a lock-free or single-threaded pool without `std`. | M | Low |
| `switchy_random` | The `rand`/`getrandom` backends and the simulator's global state. The deterministic generator itself could be `no_std`. | M | Low |
| `switchy_time`, `switchy_env`, `switchy_uuid` | Already have features named `std`, but those pick the real backend rather than make the crate `no_std`; the simulators keep global and thread-local state. | M each | Low |
| `serde_json`, `strum`, `chrono`, `utoipa` (workspace entries) | Default `std` features left on in the workspace, like `serde` was. `utoipa` has no `no_std` mode, so OpenAPI support always needs `std`. | S each (mechanical) | Enabler for the models above |

## Not a fit

These do I/O, talk to the OS or wrap std-only libraries, so `no_std` would mean a
different crate:

* Services and servers: `moosicbox_server`, `moosicbox_player`, `moosicbox_library`,
  `moosicbox_scan`, `moosicbox_files`, `moosicbox_downloader`, the tunnel crates,
  the music sources (`moosicbox_tidal`, `moosicbox_qobuz`, `moosicbox_yt`)
* Platform crates: `switchy_fs`, `switchy_tcp`, `switchy_http`, `switchy_database`,
  `switchy_async`, `switchy_clock_probe` (OS clock FFI), `switchy_pty`,
  `switchy_mdns`, `switchy_upnp`, `moosicbox_audio_output`
* Wrappers of std-only libraries: `moosicbox_resampler` (rubato, symphonia),
  `moosicbox_audio_decoder`, `moosicbox_json_utils` (database, tantivy),
  `switchy_age`, `moosicbox_channel_utils` (`futures-channel` mpsc)
* Development tools: `clippier`, `moosicbox_assert`, `moosicbox_arb`, `bloaty`
