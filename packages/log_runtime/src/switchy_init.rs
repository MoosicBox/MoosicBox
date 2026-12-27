//! Logging initialization through `switchy_log`: the sinks and directives of
//! [`init`](crate::init), with `switchy_log`'s filter, subscriber and text layer.
//!
//! Records look the same as through `init`. With `log-bridge` and `tracing-bridge`, records
//! of the `log` and `tracing` crates reach the same sinks.

use switchy_log::filter::Filter;
use switchy_log::fmt::{Clock, FmtLayer};
use switchy_log::registry::{Layer, Registry};
use switchy_process::IsTerminal as _;

use crate::sinks::{SinkConfig, filter_directives, open_file_sink};
use crate::{LogRuntimePaths, ensure_paths};

/// What to log, and where.
pub struct InitConfig<'a> {
    /// Where the log directory is.
    pub paths: &'a LogRuntimePaths,
    /// Filter directives; when `None`, from the environment or `default_env_filter`.
    pub env_filter: Option<String>,
    /// Directives when neither `env_filter` nor an enabled environment variable gives any.
    pub default_env_filter: Option<String>,
    /// Whether `MOOSICBOX_LOG` may give the directives.
    pub use_moosicbox_log_env: bool,
    /// Whether `RUST_LOG` may give the directives.
    pub use_rust_log_env: bool,
    /// Whether the built-in sinks show each record's target.
    pub with_target: bool,
    /// The built-in sinks.
    pub sinks: SinkConfig<'a>,
    /// More layers, after the built-in sinks.
    pub extra_layers: Vec<Box<dyn Layer>>,
}

impl<'a> InitConfig<'a> {
    /// Standard error only, directives from the environment.
    #[must_use]
    pub fn new(paths: &'a LogRuntimePaths) -> Self {
        Self {
            paths,
            env_filter: None,
            default_env_filter: None,
            use_moosicbox_log_env: true,
            use_rust_log_env: true,
            with_target: false,
            sinks: SinkConfig::default(),
            extra_layers: Vec::new(),
        }
    }
}

/// Errors that can occur while initializing runtime logging.
#[derive(Debug, switchy_error_derive::Error)]
pub enum InitError {
    /// Creating one of the required runtime directories failed.
    #[error("failed ensuring log directories")]
    EnsurePaths(#[source] std::io::Error),
    /// Creating the configured log file directory failed.
    #[error("failed creating log file directory")]
    CreateLogDir(#[source] std::io::Error),
    /// Opening or creating the configured exact log file failed.
    #[error("failed creating log file")]
    CreateLogFile(#[source] std::io::Error),
    /// A subscriber was already installed.
    #[error("failed to initialize global tracing subscriber")]
    Subscriber(#[source] switchy_log::SetGlobalDefaultError),
}

impl From<crate::sinks::FileSinkError> for InitError {
    fn from(error: crate::sinks::FileSinkError) -> Self {
        match error {
            crate::sinks::FileSinkError::CreateLogDir(error) => Self::CreateLogDir(error),
            crate::sinks::FileSinkError::CreateLogFile(error) => Self::CreateLogFile(error),
        }
    }
}

/// Keeps file writers running; drop it last.
#[derive(Debug)]
pub struct LoggingHandle {
    _guards: Vec<crate::writer::WorkerGuard>,
}

/// Installs `registry` as the process's subscriber, with the bridges the features enable.
///
/// # Errors
///
/// [`InitError::Subscriber`] if a subscriber is already installed.
pub fn install(registry: Registry) -> Result<(), InitError> {
    switchy_log::set_global_default(registry).map_err(InitError::Subscriber)?;
    // Only fails when the crate already has a logger or subscriber, which then keeps it.
    #[cfg(feature = "log-bridge")]
    let _ = switchy_log::log_bridge::LogBridge::init();
    #[cfg(feature = "tracing-bridge")]
    let _ = switchy_log::tracing_bridge::TracingBridge::init();
    Ok(())
}

/// Initializes logging: standard error (styled on a terminal) and the file sink, then the
/// extra layers, under the configured directives.
///
/// # Errors
///
/// Returns [`InitError`] when initialization cannot complete:
/// * [`InitError::EnsurePaths`] if a file sink is configured and the runtime directories cannot be created.
/// * [`InitError::CreateLogDir`] if the configured file sink directory cannot be created.
/// * [`InitError::CreateLogFile`] if an exact file sink cannot open its output file.
/// * [`InitError::Subscriber`] if a subscriber is already installed.
pub fn init(config: InitConfig<'_>) -> Result<LoggingHandle, InitError> {
    // Only a log file needs the directories, which may not be writable: an
    // Android app's home and working directory is the read-only `/`.
    if config.sinks.file.is_some() {
        ensure_paths(config.paths).map_err(InitError::EnsurePaths)?;
    }
    let filter = Filter::new(&filter_directives(
        config.env_filter,
        config.use_moosicbox_log_env,
        config.use_rust_log_env,
        config.default_env_filter,
    ));

    let mut guards = Vec::new();
    let mut layers: Vec<Box<dyn Layer>> = Vec::new();
    if config.sinks.stderr {
        layers.push(Box::new(
            FmtLayer::new(switchy_process::stderr)
                .with_timer(Clock(switchy_time::now))
                .with_ansi(switchy_process::stderr().is_terminal())
                .with_target(config.with_target),
        ));
    }
    if let Some(file_sink) = &config.sinks.file {
        let (writer, guard) = open_file_sink(config.paths, file_sink)?;
        guards.push(guard);
        layers.push(Box::new(
            FmtLayer::new(writer)
                .with_timer(Clock(switchy_time::now))
                .with_ansi(false)
                .with_target(config.with_target),
        ));
    }
    layers.extend(config.extra_layers);

    install(Registry::new(filter, layers))?;
    Ok(LoggingHandle { _guards: guards })
}
