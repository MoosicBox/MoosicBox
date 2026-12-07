//! Why connections end and dials fail.

use std::fmt;

/// The close code a peer uses when it accepts none of the protocols offered.
pub const NO_APPLICATION_PROTOCOL: u64 = 0x100 | 0x78;

/// Why a connection closed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum CloseReason {
    /// The peer's application closed it.
    #[error("closed by peer: {code} ({})", String::from_utf8_lossy(reason))]
    ApplicationClosed {
        /// The application's code.
        code: u64,
        /// The application's reason.
        reason: Vec<u8>,
    },
    /// The peer's transport aborted it.
    #[error("aborted by peer: {code:#x} ({})", String::from_utf8_lossy(reason))]
    ConnectionClosed {
        /// The transport's code.
        code: u64,
        /// The transport's reason.
        reason: Vec<u8>,
    },
    /// This side's transport failed.
    #[error("transport error {code:#x}: {reason}")]
    TransportError {
        /// The transport's code.
        code: u64,
        /// What failed.
        reason: String,
    },
    /// This side closed it.
    #[error("closed")]
    LocallyClosed,
    /// The peer stopped answering.
    #[error("timed out")]
    TimedOut,
    /// The peer reset it.
    #[error("reset by peer")]
    Reset,
    /// The peer speaks no version this side does.
    #[error("peer doesn't implement any supported version")]
    VersionMismatch,
    /// Anything else.
    #[error("{message}")]
    Other {
        /// What happened.
        message: String,
    },
}

impl CloseReason {
    /// The application's code, when the peer's application closed it.
    #[must_use]
    pub const fn application_code(&self) -> Option<u64> {
        match self {
            Self::ApplicationClosed { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// Whether the peer refused every protocol offered.
    #[must_use]
    pub const fn is_no_application_protocol(&self) -> bool {
        matches!(
            self,
            Self::ConnectionClosed { code, .. } | Self::TransportError { code, .. }
                if *code == NO_APPLICATION_PROTOCOL
        )
    }
}

/// Where a dial failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ConnectStage {
    /// Before the peer answered: no route, bad address, closed endpoint.
    Dial,
    /// While establishing the connection with the peer.
    Handshake,
}

/// A failed dial or accept.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ConnectError {
    /// Where it failed.
    pub stage: ConnectStage,
    /// How the connection closed, when it got that far.
    pub closed: Option<CloseReason>,
    /// What happened.
    pub message: String,
}

impl ConnectError {
    /// A failure before the peer answered.
    #[must_use]
    pub fn dial(message: impl fmt::Display) -> Self {
        Self {
            stage: ConnectStage::Dial,
            closed: None,
            message: message.to_string(),
        }
    }

    /// A failure while establishing the connection.
    #[must_use]
    pub fn handshake(message: impl fmt::Display, closed: Option<CloseReason>) -> Self {
        Self {
            stage: ConnectStage::Handshake,
            closed,
            message: message.to_string(),
        }
    }

    /// Whether the peer refused every protocol offered.
    #[must_use]
    pub fn is_no_application_protocol(&self) -> bool {
        self.closed
            .as_ref()
            .is_some_and(CloseReason::is_no_application_protocol)
    }
}

impl fmt::Display for ConnectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ConnectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.closed
            .as_ref()
            .map(|closed| closed as &(dyn std::error::Error + 'static))
    }
}

/// A datagram that could not be sent or received.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum DatagramError {
    /// The connection (or its peer) does not carry datagrams.
    #[error("datagrams are not supported on this connection")]
    Unsupported,
    /// The datagram is larger than the connection's limit.
    #[error("datagram of {size} bytes exceeds the limit of {limit}")]
    TooLarge {
        /// Its size.
        size: usize,
        /// The connection's limit.
        limit: usize,
    },
    /// The connection closed.
    #[error("connection closed: {0}")]
    Closed(CloseReason),
}

/// Why a stream operation failed.
///
/// Backends carry it inside the [`std::io::Error`] a
/// [`SendStream`](crate::SendStream) or [`RecvStream`](crate::RecvStream)
/// returns, so callers (and the conformance suite) can read the peer's codes
/// whatever the backend. Read it back with [`StreamError::of`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum StreamError {
    /// The peer reset the stream it was sending, with this code.
    #[error("stream reset by peer: code {code}")]
    Reset {
        /// The peer's code.
        code: u64,
    },
    /// The peer stopped reading the stream, with this code.
    #[error("stream stopped by peer: code {code}")]
    Stopped {
        /// The peer's code.
        code: u64,
    },
    /// This side already finished, reset or stopped the stream.
    #[error("stream already closed")]
    ClosedStream,
    /// The connection closed.
    #[error("connection lost: {0}")]
    ConnectionLost(CloseReason),
}

impl StreamError {
    /// The stream error inside `error`, when a backend put one there.
    #[must_use]
    pub fn of(error: &std::io::Error) -> Option<&Self> {
        error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Self>())
    }

    /// The [`std::io::ErrorKind`] backends report this error with.
    #[must_use]
    pub const fn kind(&self) -> std::io::ErrorKind {
        match self {
            Self::Reset { .. } => std::io::ErrorKind::ConnectionReset,
            Self::Stopped { .. } => std::io::ErrorKind::BrokenPipe,
            Self::ClosedStream => std::io::ErrorKind::NotConnected,
            Self::ConnectionLost(_) => std::io::ErrorKind::ConnectionAborted,
        }
    }
}

impl From<StreamError> for std::io::Error {
    fn from(error: StreamError) -> Self {
        Self::new(error.kind(), error)
    }
}
