# moosicbox_log_runtime

Generic log runtime paths and initialization.

## Description

`moosicbox_log_runtime` provides:

- OS-aware state and log directory resolution with environment variable overrides
- directory creation helpers for resolved paths
- optional tracing initialization (console or rolling file output)

## Features

- `simulator`: resolves platform base directories from the selected `switchy_fs`
  filesystem. Native lookup is used otherwise; dependency feature unification can
  also enable the simulator. Application environment overrides (including
  `XDG_STATE_HOME`) still take precedence exactly as in native builds.

This selects **directory discovery only**. `ensure_paths` and tracing file sinks
still perform real filesystem I/O. Simulation users should test `resolve_paths`
without initializing sinks or creating paths unless real I/O is intentional.
Missing simulated locations use the same relative fallback paths as missing native
locations, never the host user's home. Filesystem scopes must wrap each async task
that resolves paths.

- `init`: enables `init` module and tracing subscriber initialization APIs
- `file`: implies `init`, including exact and UTC daily file output. Both use the
  package-owned bounded [`writer`](src/writer.rs). See [migration and validation](WRITER-MIGRATION.md).
- `writer`: the bounded background writer and the sink configuration (`sinks`) alone,
  without any subscriber.
- `switchy-log`: enables `switchy_init`, the same sinks and filter directives through
  `switchy_log` instead of `tracing` (identical output); `switchy_init::install` installs a
  hand-built `switchy_log` registry.
- `log-bridge` / `tracing-bridge`: with `switchy-log`, records of the `log` and `tracing`
  crates (third-party dependencies) reach the same sinks.

## Installation

```toml
[dependencies]
moosicbox_log_runtime = "0.1.0"
```

With optional features:

```toml
[dependencies]
moosicbox_log_runtime = { version = "0.1.0", features = ["init", "file"] }
```

## Usage

Resolve and create runtime directories:

```rust
use moosicbox_log_runtime::{ensure_paths, resolve_paths, LogRuntimePathsConfig};

let paths = resolve_paths(&LogRuntimePathsConfig {
    app_name: "my_app",
    state_dir_env: "MY_APP_STATE_DIR",
    log_dir_env: "MY_APP_LOG_DIR",
});

ensure_paths(&paths)?;
```

Initialize tracing (requires `init`):

```rust
use moosicbox_log_runtime::init::{init, InitConfig, LogLevel};
use moosicbox_log_runtime::{resolve_paths, LogRuntimePathsConfig};

let paths = resolve_paths(&LogRuntimePathsConfig {
    app_name: "my_app",
    state_dir_env: "MY_APP_STATE_DIR",
    log_dir_env: "MY_APP_LOG_DIR",
});

let _handle = init(InitConfig {
    paths: &paths,
    level: LogLevel::Info,
    with_target: false,
    #[cfg(feature = "file")]
    file_prefix: "my_app",
})?;
```

Core public API:

- `LogRuntimePaths` (`state_dir`, `log_dir`)
- `LogRuntimePathsConfig` (`app_name`, `state_dir_env`, `log_dir_env`)
- `resolve_paths(&LogRuntimePathsConfig) -> LogRuntimePaths`
- `ensure_paths(&LogRuntimePaths) -> std::io::Result<()>`
- `init` feature module: `LogLevel`, `InitConfig`, `InitError`, `LoggingHandle`, `init(...)`

## License

MPL-2.0
