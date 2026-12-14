//! Errors produced by binary distribution.

use std::{path::PathBuf, process::ExitStatus};

/// Result alias for binary distribution.
pub type Result<T, E = DistError> = std::result::Result<T, E>;

/// An error produced while planning, building, packaging or publishing.
#[derive(Debug, thiserror::Error)]
pub enum DistError {
    /// A filesystem operation failed.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// `clippier.toml` could not be parsed.
    #[error("invalid clippier.toml at {path}: {source}")]
    ConfigParse {
        /// The configuration file.
        path: PathBuf,
        /// The parse error.
        #[source]
        source: Box<toml::de::Error>,
    },
    /// The `[dist]` configuration is missing or inconsistent.
    #[error("invalid [dist] configuration: {0}")]
    Config(String),
    /// A product id did not match any configured product.
    #[error("unknown dist product `{0}`")]
    UnknownProduct(String),
    /// A target triple is not supported for distribution.
    #[error("unsupported dist target `{0}`")]
    UnsupportedTarget(String),
    /// A release payload or artifact failed validation.
    #[error("invalid release payload: {0}")]
    Payload(String),
    /// A version string could not be used.
    #[error("invalid version `{version}`: {reason}")]
    Version {
        /// The rejected version.
        version: String,
        /// Why it was rejected.
        reason: String,
    },
    /// An external command could not be started.
    #[error("failed to run `{program}`: {source}")]
    Spawn {
        /// The program.
        program: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// An external command exited unsuccessfully.
    #[error("`{command}` failed with {status}{}", stderr_suffix(.stderr))]
    Command {
        /// The command line.
        command: String,
        /// Its exit status.
        status: ExitStatus,
        /// Captured standard error, if it was captured.
        stderr: String,
    },
    /// JSON could not be read or written.
    #[error("JSON error in {context}: {source}")]
    Json {
        /// What was being read or written.
        context: String,
        /// The underlying error.
        #[source]
        source: serde_json::Error,
    },
    /// Cargo metadata could not be loaded.
    #[error("cargo metadata failed: {0}")]
    Metadata(#[from] cargo_metadata::Error),
    /// A zip archive could not be written or read.
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
}

fn stderr_suffix(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(":\n{trimmed}")
    }
}

impl DistError {
    /// Wraps an I/O error with what was being done.
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// Wraps a JSON error with what was being read or written.
    pub fn json(context: impl Into<String>, source: serde_json::Error) -> Self {
        Self::Json {
            context: context.into(),
            source,
        }
    }
}

/// Adds a context message to I/O results.
pub trait IoContext<T> {
    /// Converts an I/O error into a [`DistError::Io`] described by `context`.
    ///
    /// # Errors
    ///
    /// * Returns the wrapped error if `self` is an error
    fn context(self, context: impl FnOnce() -> String) -> Result<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn context(self, context: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|source| DistError::io(context(), source))
    }
}
