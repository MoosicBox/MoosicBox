//! Why connections end.

/// The error codes of the transport (RFC 9000 section 20.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// No error: the connection is closed as planned.
    None,
    /// The implementation cannot go on.
    Internal,
    /// The server does not take the connection.
    Refused,
    /// More data than was allowed.
    FlowControl,
    /// More streams than were allowed.
    StreamLimit,
    /// A frame for a stream that cannot have it.
    StreamState,
    /// A stream ended elsewhere than it said.
    FinalSize,
    /// A frame that cannot be read.
    FrameEncoding,
    /// Transport parameters that are missing or wrong.
    TransportParameter,
    /// More connection IDs than were allowed.
    ConnectionIdLimit,
    /// Anything else that the protocol does not allow.
    ProtocolViolation,
    /// A token that is not valid.
    InvalidToken,
    /// More handshake data than is kept.
    CryptoBufferExceeded,
    /// A key update that is not allowed.
    KeyUpdate,
    /// The keys were used as often as they may be.
    AeadLimit,
    /// The TLS alert of this number.
    Crypto(u8),
}

impl Code {
    /// The number that is sent.
    #[must_use]
    pub const fn number(self) -> u64 {
        match self {
            Self::None => 0x00,
            Self::Internal => 0x01,
            Self::Refused => 0x02,
            Self::FlowControl => 0x03,
            Self::StreamLimit => 0x04,
            Self::StreamState => 0x05,
            Self::FinalSize => 0x06,
            Self::FrameEncoding => 0x07,
            Self::TransportParameter => 0x08,
            Self::ConnectionIdLimit => 0x09,
            Self::ProtocolViolation => 0x0a,
            Self::InvalidToken => 0x0b,
            Self::CryptoBufferExceeded => 0x0d,
            Self::KeyUpdate => 0x0e,
            Self::AeadLimit => 0x0f,
            Self::Crypto(alert) => 0x100 + alert as u64,
        }
    }

    /// The error of this number; [`Self::Internal`] if there is none.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)] // the range is that of a byte
    pub const fn from_number(number: u64) -> Self {
        match number {
            0x00 => Self::None,
            0x02 => Self::Refused,
            0x03 => Self::FlowControl,
            0x04 => Self::StreamLimit,
            0x05 => Self::StreamState,
            0x06 => Self::FinalSize,
            0x07 => Self::FrameEncoding,
            0x08 => Self::TransportParameter,
            0x09 => Self::ConnectionIdLimit,
            0x0a => Self::ProtocolViolation,
            0x0b => Self::InvalidToken,
            0x0d => Self::CryptoBufferExceeded,
            0x0e => Self::KeyUpdate,
            0x0f => Self::AeadLimit,
            0x100..=0x1ff => Self::Crypto((number & 0xff) as u8),
            _ => Self::Internal,
        }
    }
}
