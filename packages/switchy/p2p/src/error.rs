//! Why connections end and dials fail.

use std::fmt;

/// `text` with control and bidirectional-formatting characters escaped
/// (`escape_debug`), the rest as it is: text a peer chose (a close reason)
/// can't drive the terminal it is printed to, and honest text reads the
/// same.
pub(crate) struct Printable<'a>(pub(crate) &'a str);

impl fmt::Display for Printable<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        use fmt::Write as _;
        for character in self.0.chars() {
            if character.is_control()
                || matches!(character, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                write!(formatter, "{}", character.escape_debug())?;
            } else {
                formatter.write_char(character)?;
            }
        }
        Ok(())
    }
}

/// The close code a peer uses when it accepts none of the protocols offered.
pub const NO_APPLICATION_PROTOCOL: u64 = 0x100 | 0x78;

/// Why a connection closed.
///
/// Its text escapes control characters in what the peer sent (its reason).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum CloseReason {
    /// The peer's application closed it.
    #[error("closed by peer: {code} ({})", Printable(&String::from_utf8_lossy(reason)))]
    ApplicationClosed {
        /// The application's code.
        code: u64,
        /// The application's reason.
        reason: Vec<u8>,
    },
    /// The peer's transport aborted it.
    #[error("aborted by peer: {code:#x} ({})", Printable(&String::from_utf8_lossy(reason)))]
    ConnectionClosed {
        /// The transport's code.
        code: u64,
        /// The transport's reason.
        reason: Vec<u8>,
    },
    /// This side's transport failed.
    #[error("transport error {code:#x}: {}", Printable(reason))]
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
    #[error("{}", Printable(message))]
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
        Printable(&self.message).fmt(formatter)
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
/// whatever the backend. Read it back with [`StreamError::of`]; the
/// [`std::io::Error`]'s kind is always [`StreamError::io_kind`], so callers
/// that only need to tell a reset stream from a closed one match on
/// [`std::io::Error::kind`] alone.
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

    /// The [`std::io::ErrorKind`] backends report this error with, so
    /// callers can tell a stream the peer abandoned from one that is simply
    /// over without matching on [`StreamError`]:
    ///
    /// * [`Self::Reset`] and [`Self::Stopped`]:
    ///   [`ConnectionReset`](std::io::ErrorKind::ConnectionReset). The peer
    ///   abandoned the stream, from its sending side (reset) or its receiving
    ///   side (stop); either way the data on it is cut off, as a TCP reset
    ///   cuts off a socket. Both are the same kind so callers handle "the
    ///   peer gave up on this stream" once, whichever half noticed.
    /// * [`Self::ClosedStream`]:
    ///   [`NotConnected`](std::io::ErrorKind::NotConnected). This side
    ///   already finished, reset or stopped the stream: it carries nothing
    ///   more, but nothing failed.
    /// * [`Self::ConnectionLost`]:
    ///   [`NotConnected`](std::io::ErrorKind::NotConnected). The stream's
    ///   connection is gone (its [`CloseReason`] says why, read it with
    ///   [`StreamError::of`]); as with a stream this side closed, there is
    ///   nothing left to read or write on it.
    #[must_use]
    pub const fn io_kind(&self) -> std::io::ErrorKind {
        match self {
            Self::Reset { .. } | Self::Stopped { .. } => std::io::ErrorKind::ConnectionReset,
            Self::ClosedStream | Self::ConnectionLost(_) => std::io::ErrorKind::NotConnected,
        }
    }
}

impl From<StreamError> for std::io::Error {
    fn from(error: StreamError) -> Self {
        Self::new(error.io_kind(), error)
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[test]
    fn stream_errors_become_io_errors_of_their_kind() {
        for (error, kind) in [
            (
                StreamError::Reset { code: 1 },
                io::ErrorKind::ConnectionReset,
            ),
            (
                StreamError::Stopped { code: 2 },
                io::ErrorKind::ConnectionReset,
            ),
            (StreamError::ClosedStream, io::ErrorKind::NotConnected),
            (
                StreamError::ConnectionLost(CloseReason::TimedOut),
                io::ErrorKind::NotConnected,
            ),
        ] {
            assert_eq!(error.io_kind(), kind);
            let io_error = io::Error::from(error.clone());
            assert_eq!(io_error.kind(), kind);
            assert_eq!(StreamError::of(&io_error), Some(&error));
        }
        assert_eq!(StreamError::of(&io::Error::other("other")), None);
    }

    #[test]
    fn peer_text_is_printed_escaped() {
        let closed = CloseReason::ApplicationClosed {
            code: 7,
            reason: b"it's \x1b]52;c;evil\x07 \xe2\x80\xae done".to_vec(),
        };
        assert_eq!(
            closed.to_string(),
            "closed by peer: 7 (it's \\u{1b}]52;c;evil\\u{7} \\u{202e} done)"
        );
        assert_eq!(
            CloseReason::ApplicationClosed {
                code: 0,
                reason: b"done".to_vec()
            }
            .to_string(),
            "closed by peer: 0 (done)"
        );
        assert_eq!(ConnectError::dial("no\nroute").to_string(), "no\\nroute");
    }
}
