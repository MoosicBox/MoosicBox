# switchy_log

Structured logging for the switchy stack: leveled events and spans with typed fields, and
(with the `fmt` feature) directive filters, a subscriber that fans records out to layers, and
a text layer.

## Usage

```rust
let user = "ada";
switchy_log::info!(%user, attempts = 3, "signed in after {} tries", 3);

let span = switchy_log::debug_span!("request", id = 7, status = switchy_log::field::Empty);
let _entered = span.enter();
switchy_log::warn!(path = ?"/tmp", "slow");
span.record("status", 200);
```

Writing them (feature `fmt`):

```rust,ignore
use switchy_log::{filter::Filter, fmt::{FmtLayer, Stderr}, registry::Registry};

switchy_log::set_global_default(Registry::new(
    Filter::new("info,app::db=debug"),
    vec![Box::new(FmtLayer::new(Stderr).with_ansi(true))],
))?;
```

## Features

- `fmt`: `Filter` (`target[span{field=value}]=level` directives; a `value` that is not a
  boolean or number is a regular expression, compiled by `switchy_regex`), `Registry`, `FmtLayer`
  (`2026-12-01T09:30:00.123456Z  INFO span{a=1}: target: message key=value`).
- `log`: the `log` crate's records reach the subscriber (`LogBridge`); without a subscriber,
  this crate's events reach the `log` crate's logger.
- `tracing`: the `tracing` crate's events and spans reach the subscriber (`TracingBridge`).

The output, filtering and bridges are checked against fixtures pinned from
`tracing-subscriber` 0.3.23 (`tests/fixtures/`).
