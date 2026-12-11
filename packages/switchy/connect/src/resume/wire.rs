//! What resumable streams write on their carriers: a header naming the
//! stream, the answer to it, then frames (see the module docs of
//! [`crate::resume`] for the layout).

use std::io;

use switchy_async::io::AsyncReadExt as _;

use super::{CarrierRecv, KindId, StreamId};

/// A new stream of the configured default kind (no kind byte).
pub const OP_NEW: u8 = 0;
/// A new carrier for an open stream.
pub const OP_RESUME: u8 = 1;
/// A new stream of the kind named after the header.
pub const OP_NEW_KIND: u8 = 2;
/// Which kinds the acceptor takes.
pub const OP_KINDS: u8 = 3;

pub const STATUS_OK: u8 = 0;
pub const STATUS_UNKNOWN: u8 = 1;
pub const STATUS_BUSY: u8 = 2;
pub const STATUS_UNSUPPORTED: u8 = 3;

pub const FRAME_DATA: u8 = 1;
pub const FRAME_ACK: u8 = 2;
pub const FRAME_END: u8 = 3;
pub const FRAME_RESET: u8 = 4;

/// The fixed part of a header: tag, op, stream id, received.
pub const HEADER_LEN: usize = 29;

/// The largest data frame.
pub const MAX_FRAME: usize = 64 * 1024;

pub fn protocol_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub fn len_u64(length: usize) -> u64 {
    u64::try_from(length).unwrap_or(u64::MAX)
}

/// A carrier's header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub op: u8,
    pub id: StreamId,
    pub received: u64,
    /// The kind, for [`OP_NEW_KIND`] (the default kind for [`OP_NEW`],
    /// zero otherwise).
    pub kind: KindId,
}

impl Header {
    /// The header that opens a new stream of `kind`: [`OP_NEW`] for the
    /// default kind (what any acceptor takes), [`OP_NEW_KIND`] otherwise.
    pub const fn new_stream(kind: KindId, default_kind: KindId, id: StreamId) -> Self {
        Self {
            op: if kind == default_kind {
                OP_NEW
            } else {
                OP_NEW_KIND
            },
            id,
            received: 0,
            kind,
        }
    }

    /// The question of which kinds the acceptor takes.
    pub const fn kinds() -> Self {
        Self {
            op: OP_KINDS,
            id: [0; 16],
            received: 0,
            kind: 0,
        }
    }

    pub fn encode(&self, tag: [u8; 4]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(HEADER_LEN + 1);
        bytes.extend_from_slice(&tag);
        bytes.push(self.op);
        bytes.extend_from_slice(&self.id);
        bytes.extend_from_slice(&self.received.to_be_bytes());
        if self.op == OP_NEW_KIND {
            bytes.push(self.kind);
        }
        bytes
    }

    pub async fn read(
        recv: &mut CarrierRecv,
        tag: [u8; 4],
        default_kind: KindId,
    ) -> io::Result<Self> {
        let mut bytes = [0; HEADER_LEN];
        recv.read_exact(&mut bytes).await?;
        if bytes[..4] != tag {
            return Err(protocol_error("not a resumable stream"));
        }
        let op = bytes[4];
        if !matches!(op, OP_NEW | OP_RESUME | OP_NEW_KIND | OP_KINDS) {
            return Err(protocol_error("unknown resumable stream operation"));
        }
        let mut id = [0; 16];
        id.copy_from_slice(&bytes[5..21]);
        let mut received = [0; 8];
        received.copy_from_slice(&bytes[21..]);
        let kind = if op == OP_NEW_KIND {
            recv.read_u8().await?
        } else {
            default_kind
        };
        Ok(Self {
            op,
            id,
            received: u64::from_be_bytes(received),
            kind,
        })
    }
}

/// An acceptor's answer to a header.
pub fn reply(status: u8, received: u64) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(9);
    bytes.push(status);
    bytes.extend_from_slice(&received.to_be_bytes());
    bytes
}

/// An acceptor's answer to [`OP_KINDS`]: the kinds it takes.
pub fn kinds_reply(kinds: &[KindId]) -> Vec<u8> {
    let mut answer = reply(STATUS_OK, 0);
    let count = kinds.len().min(usize::from(u8::MAX));
    answer.push(u8::try_from(count).unwrap_or(u8::MAX));
    answer.extend_from_slice(&kinds[..count]);
    answer
}

/// One frame after the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    Data { offset: u64, bytes: Vec<u8> },
    Ack { delivered: u64, end: bool },
    End { offset: u64 },
    Reset,
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Data { offset, bytes } => {
                let mut out = Vec::with_capacity(13 + bytes.len());
                out.push(FRAME_DATA);
                out.extend_from_slice(&offset.to_be_bytes());
                // Data frames are cut at `MAX_FRAME`, far below `u32::MAX`.
                out.extend_from_slice(
                    &u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes(),
                );
                out.extend_from_slice(bytes);
                out
            }
            Self::Ack { delivered, end } => {
                let mut out = Vec::with_capacity(10);
                out.push(FRAME_ACK);
                out.extend_from_slice(&delivered.to_be_bytes());
                out.push(u8::from(*end));
                out
            }
            Self::End { offset } => {
                let mut out = Vec::with_capacity(9);
                out.push(FRAME_END);
                out.extend_from_slice(&offset.to_be_bytes());
                out
            }
            Self::Reset => vec![FRAME_RESET],
        }
    }

    /// The next frame; `None` at a clean end of the carrier.
    pub async fn read(recv: &mut CarrierRecv) -> io::Result<Option<Self>> {
        let mut kind = [0; 1];
        if recv.read(&mut kind).await? == 0 {
            return Ok(None);
        }
        let frame = match kind[0] {
            FRAME_DATA => {
                let offset = recv.read_u64().await?;
                let length = usize::try_from(recv.read_u32().await?)
                    .map_err(|_| protocol_error("data frame too large"))?;
                if length == 0 || length > MAX_FRAME {
                    return Err(protocol_error("data frame of an invalid size"));
                }
                let mut bytes = vec![0; length];
                recv.read_exact(&mut bytes).await?;
                Self::Data { offset, bytes }
            }
            FRAME_ACK => {
                let delivered = recv.read_u64().await?;
                let end = match recv.read_u8().await? {
                    0 => false,
                    1 => true,
                    _ => return Err(protocol_error("invalid acknowledgement")),
                };
                Self::Ack { delivered, end }
            }
            FRAME_END => Self::End {
                offset: recv.read_u64().await?,
            },
            FRAME_RESET => Self::Reset,
            _ => return Err(protocol_error("unknown frame")),
        };
        Ok(Some(frame))
    }
}
