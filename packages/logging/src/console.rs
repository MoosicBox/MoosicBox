//! Tokio console support.
//!
//! Builds with the `console-subscriber` feature serve the
//! [tokio console](https://github.com/tokio-rs/console) by default. Set
//! `TOKIO_CONSOLE` to `0`, `false`, `no` or `off` to turn it off for a run.
//!
//! Task instrumentation also needs the `tokio_unstable` cfg, which the
//! workspace's `.cargo/config.toml` sets.

/// The environment variable that turns the tokio console off for a run.
pub const TOKIO_CONSOLE_ENV: &str = "TOKIO_CONSOLE";

/// Whether the tokio console should run, given the value of `TOKIO_CONSOLE`.
///
/// Unset, or any value other than `0`, `false`, `no` or `off` (in any case),
/// means it runs.
#[must_use]
pub fn tokio_console_enabled_for(value: Option<&str>) -> bool {
    value.is_none_or(|value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

/// Whether the tokio console should run, reading `TOKIO_CONSOLE` from the
/// environment.
#[must_use]
pub fn tokio_console_enabled() -> bool {
    tokio_console_enabled_for(switchy_env::var(TOKIO_CONSOLE_ENV).ok().as_deref())
}

/// The tokio console layer, unless `TOKIO_CONSOLE` turns it off.
///
/// Building the layer starts the console's server in the background, so call
/// this once, while setting up the subscriber.
pub fn console_subscriber_layer<S>() -> Option<impl tracing_subscriber::Layer<S> + Send + Sync>
where
    S: tracing_core::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    tokio_console_enabled().then(console_subscriber::spawn::<S>)
}

#[cfg(test)]
mod tests {
    use super::tokio_console_enabled_for;

    #[test]
    fn runs_when_unset() {
        assert!(tokio_console_enabled_for(None));
    }

    #[test]
    fn runs_when_set_to_anything_but_off() {
        for value in ["1", "true", "TRUE", "yes", "on", ""] {
            assert!(tokio_console_enabled_for(Some(value)), "{value:?}");
        }
    }

    #[test]
    fn turned_off_by_an_off_value() {
        for value in ["0", "false", "False", "no", "OFF", " off "] {
            assert!(!tokio_console_enabled_for(Some(value)), "{value:?}");
        }
    }
}
