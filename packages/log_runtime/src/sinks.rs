//! Where logs go, shared by every way of initializing them.

use std::path::Path;

use crate::LogRuntimePaths;
use crate::writer::{NonBlocking, WorkerGuard};

/// How a file sink names its file.
#[derive(Debug, Clone)]
pub enum FileMode<'a> {
    /// This file name in the log directory, appended to.
    Exact(&'a str),
    /// `{prefix}.{YYYY-MM-DD}` in the log directory, a new file each UTC day.
    RollingDaily(&'a str),
}

/// A file sink.
#[derive(Debug, Clone)]
pub struct FileSinkConfig<'a> {
    /// How the file is named.
    pub mode: FileMode<'a>,
}

/// Which sinks to write to.
#[derive(Debug, Clone)]
pub struct SinkConfig<'a> {
    /// Standard error, styled when it is a terminal.
    pub stderr: bool,
    /// A file in the log directory.
    pub file: Option<FileSinkConfig<'a>>,
}

impl Default for SinkConfig<'_> {
    fn default() -> Self {
        Self {
            stderr: true,
            file: None,
        }
    }
}

/// Opening a file sink failed.
#[derive(Debug)]
pub enum FileSinkError {
    /// Creating the log directory failed.
    CreateLogDir(std::io::Error),
    /// Opening or creating an exact log file failed.
    CreateLogFile(std::io::Error),
}

/// Opens a file sink behind a bounded background writer.
///
/// # Errors
///
/// [`FileSinkError`] when the directory or an exact file cannot be created.
pub fn open_file_sink(
    paths: &LogRuntimePaths,
    file_sink: &FileSinkConfig<'_>,
) -> Result<(NonBlocking, WorkerGuard), FileSinkError> {
    switchy_fs::sync::create_dir_all(&paths.log_dir).map_err(FileSinkError::CreateLogDir)?;
    Ok(match &file_sink.mode {
        FileMode::Exact(name) => crate::writer::non_blocking(
            open_append(&paths.log_dir.join(name)).map_err(FileSinkError::CreateLogFile)?,
        ),
        FileMode::RollingDaily(prefix) => {
            crate::writer::non_blocking(crate::daily::DailyFile::new(&paths.log_dir, prefix))
        }
    })
}

fn open_append(path: &Path) -> std::io::Result<switchy_fs::sync::File> {
    switchy_fs::sync::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

/// The filter directives to log with.
///
/// The configured ones, else `MOOSICBOX_LOG`, else `RUST_LOG` (each if enabled), else the
/// configured default, else `moosicbox=trace` in debug builds and `moosicbox=info` in release
/// builds.
#[must_use]
pub fn filter_directives(
    configured: Option<String>,
    use_moosicbox_log_env: bool,
    use_rust_log_env: bool,
    default: Option<String>,
) -> String {
    configured
        .or_else(|| {
            use_moosicbox_log_env
                .then(|| switchy_env::var("MOOSICBOX_LOG").ok())
                .flatten()
        })
        .or_else(|| {
            use_rust_log_env
                .then(|| switchy_env::var("RUST_LOG").ok())
                .flatten()
        })
        .or(default)
        .unwrap_or_else(|| {
            if cfg!(debug_assertions) {
                "moosicbox=trace".to_string()
            } else {
                "moosicbox=info".to_string()
            }
        })
}
