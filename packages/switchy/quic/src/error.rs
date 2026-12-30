//! What can go wrong.

use std::io;

use crate::core::Closed;

/// Why a connection could not be made or used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The connection ended.
    #[error(transparent)]
    Closed(#[from] Closed),
    /// The configuration, or the name of the server, is of no use.
    #[error("{0}")]
    Config(String),
    /// The socket failed.
    #[error("the socket failed: {1}")]
    Io(io::ErrorKind, String),
    /// The endpoint was closed.
    #[error("the endpoint is closed")]
    Endpoint,
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind(), error.to_string())
    }
}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::Closed(Closed::TimedOut) => io::ErrorKind::TimedOut,
            Error::Closed(Closed::Here) | Error::Endpoint => io::ErrorKind::NotConnected,
            Error::Closed(_) => io::ErrorKind::ConnectionReset,
            Error::Config(_) => io::ErrorKind::InvalidInput,
            Error::Io(kind, _) => *kind,
        };
        Self::new(kind, error)
    }
}

/// Why a stream could not be read or written. It is inside the [`io::Error`] that a read or a
/// write fails with, unless that has an [`Error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    /// The peer abandoned what it was sending, with this code.
    #[error("the peer reset the stream with code {0}")]
    Reset(u64),
    /// The peer stopped reading, with this code.
    #[error("the peer stopped the stream with code {0}")]
    Stopped(u64),
    /// It was finished, reset or stopped here.
    #[error("the stream is closed")]
    Closed,
}

impl StreamError {
    /// The one inside `error`.
    #[must_use]
    pub fn of(error: &io::Error) -> Option<Self> {
        error.get_ref()?.downcast_ref().copied()
    }
}

impl From<StreamError> for io::Error {
    fn from(error: StreamError) -> Self {
        let kind = match error {
            StreamError::Reset(_) => io::ErrorKind::ConnectionReset,
            StreamError::Stopped(_) => io::ErrorKind::BrokenPipe,
            StreamError::Closed => io::ErrorKind::NotConnected,
        };
        Self::new(kind, error)
    }
}
