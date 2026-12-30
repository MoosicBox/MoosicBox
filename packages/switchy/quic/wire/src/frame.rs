//! Frames (RFC 9000 section 19).

use crate::error::Code;
use crate::packet::{ConnectionId, Kind};
use crate::ranges::Ranges;
use crate::varint::{self, Malformed, Reader};

/// The bytes of a stateless reset token.
pub const RESET_TOKEN: usize = 16;

/// Which way a stream goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Direction {
    /// Both sides send.
    Both,
    /// Only the side that opened it sends.
    One,
}

/// Counts of packets that arrived with marks of congestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EcnCounts {
    /// Marked ECT(0).
    pub ect0: u64,
    /// Marked ECT(1).
    pub ect1: u64,
    /// Marked CE: congestion.
    pub ce: u64,
}

/// A frame. Names and fields are the RFC's.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Frame<'a> {
    Padding,
    Ping,
    Ack {
        /// What arrived. (Bounded by the size of a packet.)
        ranges: Ranges,
        /// How long the largest was held back, in units the peer named.
        delay: u64,
        ecn: Option<EcnCounts>,
    },
    ResetStream {
        id: u64,
        code: u64,
        final_size: u64,
    },
    StopSending {
        id: u64,
        code: u64,
    },
    Crypto {
        offset: u64,
        data: &'a [u8],
    },
    NewToken(&'a [u8]),
    Stream {
        id: u64,
        offset: u64,
        data: &'a [u8],
        fin: bool,
    },
    MaxData(u64),
    MaxStreamData {
        id: u64,
        limit: u64,
    },
    MaxStreams {
        direction: Direction,
        limit: u64,
    },
    DataBlocked(u64),
    StreamDataBlocked {
        id: u64,
        limit: u64,
    },
    StreamsBlocked {
        direction: Direction,
        limit: u64,
    },
    NewConnectionId {
        sequence: u64,
        retire_before: u64,
        id: ConnectionId,
        token: [u8; RESET_TOKEN],
    },
    RetireConnectionId(u64),
    PathChallenge([u8; 8]),
    PathResponse([u8; 8]),
    Close {
        code: u64,
        /// The type of the frame that was wrong; `None` when the application closed.
        frame: Option<u64>,
        reason: &'a [u8],
    },
    HandshakeDone,
}

const ACK: u64 = 0x02;
const STREAM: u64 = 0x08;
const STREAM_LAST: u64 = 0x0f;
const FIN: u64 = 1;
const LENGTH: u64 = 2;
const OFFSET: u64 = 4;

impl From<Malformed> for Code {
    fn from(_: Malformed) -> Self {
        Self::FrameEncoding
    }
}

impl<'a> Frame<'a> {
    /// The next frame of a packet, and its type.
    ///
    /// # Errors
    ///
    /// * [`Code::FrameEncoding`] if it is malformed or of a type that is not known
    pub fn read(reader: &mut Reader<'a>) -> Result<(u64, Self), Code> {
        let kind = reader.varint()?;
        let direction = if kind & 1 == 0 {
            Direction::Both
        } else {
            Direction::One
        };
        let frame = match kind {
            0x00 => Self::Padding,
            0x01 => Self::Ping,
            0x02 | 0x03 => Self::read_ack(reader, kind == 0x03)?,
            0x04 => Self::ResetStream {
                id: reader.varint()?,
                code: reader.varint()?,
                final_size: reader.varint()?,
            },
            0x05 => Self::StopSending {
                id: reader.varint()?,
                code: reader.varint()?,
            },
            0x06 => {
                let offset = reader.varint()?;
                let data = reader.bytes()?;
                in_range(offset, data)?;
                Self::Crypto { offset, data }
            }
            0x07 => {
                let token = reader.bytes()?;
                if token.is_empty() {
                    return Err(Code::FrameEncoding);
                }
                Self::NewToken(token)
            }
            STREAM..=STREAM_LAST => {
                let id = reader.varint()?;
                let offset = if kind & OFFSET == 0 {
                    0
                } else {
                    reader.varint()?
                };
                let data = if kind & LENGTH == 0 {
                    reader.rest()
                } else {
                    reader.bytes()?
                };
                in_range(offset, data)?;
                Self::Stream {
                    id,
                    offset,
                    data,
                    fin: kind & FIN != 0,
                }
            }
            0x10 => Self::MaxData(reader.varint()?),
            0x11 => Self::MaxStreamData {
                id: reader.varint()?,
                limit: reader.varint()?,
            },
            0x12 | 0x13 => Self::MaxStreams {
                direction,
                limit: streams(reader)?,
            },
            0x14 => Self::DataBlocked(reader.varint()?),
            0x15 => Self::StreamDataBlocked {
                id: reader.varint()?,
                limit: reader.varint()?,
            },
            0x16 | 0x17 => Self::StreamsBlocked {
                direction,
                limit: streams(reader)?,
            },
            0x18 => {
                let (sequence, retire_before) = (reader.varint()?, reader.varint()?);
                let length = usize::from(reader.u8()?);
                let id = ConnectionId::new(reader.take(length)?).ok_or(Malformed)?;
                if retire_before > sequence || id.is_empty() {
                    return Err(Code::FrameEncoding);
                }
                Self::NewConnectionId {
                    sequence,
                    retire_before,
                    id,
                    token: array(reader)?,
                }
            }
            0x19 => Self::RetireConnectionId(reader.varint()?),
            0x1a => Self::PathChallenge(array(reader)?),
            0x1b => Self::PathResponse(array(reader)?),
            0x1c | 0x1d => Self::Close {
                code: reader.varint()?,
                frame: if kind == 0x1c {
                    Some(reader.varint()?)
                } else {
                    None
                },
                reason: reader.bytes()?,
            },
            0x1e => Self::HandshakeDone,
            _ => return Err(Code::FrameEncoding),
        };
        Ok((kind, frame))
    }

    fn read_ack(reader: &mut Reader<'_>, has_ecn: bool) -> Result<Self, Code> {
        let largest = reader.varint()?;
        let delay = reader.varint()?;
        let more = reader.varint()?;
        let mut ranges = Ranges::default();
        let mut end = largest + 1;
        for at in 0..=more {
            if at > 0 {
                // (The gap is one less than the packets missing, and one more is between.)
                let gap = reader.varint()?;
                let last = ranges.first().ok_or(Malformed)?.start;
                end = last.checked_sub(gap + 1).ok_or(Malformed)?;
            }
            let length = reader.varint()? + 1;
            let start = end.checked_sub(length).ok_or(Malformed)?;
            ranges.insert(start..end);
        }
        let ecn = if has_ecn {
            Some(EcnCounts {
                ect0: reader.varint()?,
                ect1: reader.varint()?,
                ce: reader.varint()?,
            })
        } else {
            None
        };
        Ok(Self::Ack { ranges, delay, ecn })
    }

    /// Append the frame. Stream frames get a length, so that others can follow.
    pub fn put(&self, out: &mut Vec<u8>) {
        let mut fields = |kind: u64, values: &[u64]| {
            varint::put(out, kind);
            for value in values {
                varint::put(out, *value);
            }
        };
        match self {
            Self::Padding => fields(0x00, &[]),
            Self::Ping => fields(0x01, &[]),
            Self::Ack { ranges, delay, ecn } => put_ack(out, ranges, *delay, *ecn),
            Self::ResetStream {
                id,
                code,
                final_size,
            } => fields(0x04, &[*id, *code, *final_size]),
            Self::StopSending { id, code } => fields(0x05, &[*id, *code]),
            Self::Crypto { offset, data } => {
                fields(0x06, &[*offset]);
                varint::put_bytes(out, data);
            }
            Self::NewToken(token) => {
                fields(0x07, &[]);
                varint::put_bytes(out, token);
            }
            Self::Stream {
                id,
                offset,
                data,
                fin,
            } => {
                let has_offset = *offset > 0;
                let kind = STREAM | LENGTH | u64::from(*fin) | if has_offset { OFFSET } else { 0 };
                fields(kind, &[*id]);
                if has_offset {
                    varint::put(out, *offset);
                }
                varint::put_bytes(out, data);
            }
            Self::MaxData(limit) => fields(0x10, &[*limit]),
            Self::MaxStreamData { id, limit } => fields(0x11, &[*id, *limit]),
            Self::MaxStreams { direction, limit } => fields(0x12 | one(*direction), &[*limit]),
            Self::DataBlocked(limit) => fields(0x14, &[*limit]),
            Self::StreamDataBlocked { id, limit } => fields(0x15, &[*id, *limit]),
            Self::StreamsBlocked { direction, limit } => fields(0x16 | one(*direction), &[*limit]),
            Self::NewConnectionId {
                sequence,
                retire_before,
                id,
                token,
            } => {
                fields(0x18, &[*sequence, *retire_before]);
                #[allow(clippy::cast_possible_truncation)]
                out.push(id.len() as u8);
                out.extend_from_slice(id);
                out.extend_from_slice(token);
            }
            Self::RetireConnectionId(sequence) => fields(0x19, &[*sequence]),
            Self::PathChallenge(data) => {
                fields(0x1a, &[]);
                out.extend_from_slice(data);
            }
            Self::PathResponse(data) => {
                fields(0x1b, &[]);
                out.extend_from_slice(data);
            }
            Self::Close {
                code,
                frame,
                reason,
            } => {
                match frame {
                    Some(frame) => fields(0x1c, &[*code, *frame]),
                    None => fields(0x1d, &[*code]),
                }
                varint::put_bytes(out, reason);
            }
            Self::HandshakeDone => fields(0x1e, &[]),
        }
    }

    /// The bytes a stream frame takes beside its data, at most.
    #[must_use]
    pub const fn stream_overhead(id: u64, offset: u64) -> usize {
        // (Two bytes are enough for the length of what fits a datagram.)
        1 + varint::size(id) + varint::size(offset) + 2
    }

    /// Whether a packet with this frame has to be acknowledged (RFC 9002 section 2).
    #[must_use]
    pub const fn elicits_ack(&self) -> bool {
        !matches!(self, Self::Padding | Self::Ack { .. } | Self::Close { .. })
    }

    /// Whether a packet of `kind` may have this frame (RFC 9000 section 12.4).
    #[must_use]
    pub const fn may_be_in(&self, kind: Kind) -> bool {
        match kind {
            Kind::OneRtt => true,
            Kind::Initial | Kind::Handshake => matches!(
                self,
                Self::Padding
                    | Self::Ping
                    | Self::Ack { .. }
                    | Self::Crypto { .. }
                    | Self::Close { frame: Some(_), .. }
            ),
            Kind::ZeroRtt => !matches!(
                self,
                Self::Ack { .. }
                    | Self::Crypto { .. }
                    | Self::HandshakeDone
                    | Self::NewToken(_)
                    | Self::PathResponse(_)
                    | Self::RetireConnectionId(_)
            ),
        }
    }
}

const fn one(direction: Direction) -> u64 {
    matches!(direction, Direction::One) as u64
}

/// Streams and crypto data end where a number still holds it.
const fn in_range(offset: u64, data: &[u8]) -> Result<(), Code> {
    if offset + data.len() as u64 > varint::MAX {
        return Err(Code::FrameEncoding);
    }
    Ok(())
}

/// A number of streams.
fn streams(reader: &mut Reader<'_>) -> Result<u64, Code> {
    let limit = reader.varint()?;
    if limit > 1 << 60 {
        return Err(Code::FrameEncoding);
    }
    Ok(limit)
}

fn array<const N: usize>(reader: &mut Reader<'_>) -> Result<[u8; N], Malformed> {
    reader.take(N)?.try_into().map_err(|_| Malformed)
}

/// Append an ACK frame of `ranges`.
///
/// # Panics
///
/// * If `ranges` is empty
fn put_ack(out: &mut Vec<u8>, ranges: &Ranges, delay: u64, ecn: Option<EcnCounts>) {
    let mut descending = ranges.iter().rev();
    let first = descending
        .next()
        .expect("an acknowledgement is of something");
    varint::put(out, if ecn.is_some() { ACK | 1 } else { ACK });
    varint::put(out, first.end - 1);
    varint::put(out, delay);
    varint::put(out, ranges.len() as u64 - 1);
    varint::put(out, first.end - first.start - 1);
    let mut last = first.start;
    for range in descending {
        varint::put(out, last - range.end - 1);
        varint::put(out, range.end - range.start - 1);
        last = range.start;
    }
    if let Some(ecn) = ecn {
        for count in [ecn.ect0, ecn.ect1, ecn.ce] {
            varint::put(out, count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<Frame<'static>> {
        let mut ranges = Ranges::default();
        for range in [0..1, 3..10, 11..12, 500..90_000] {
            ranges.insert(range);
        }
        let ecn = EcnCounts {
            ect0: 1,
            ect1: 2,
            ce: 70,
        };
        vec![
            Frame::Padding,
            Frame::Ping,
            Frame::Ack {
                ranges: ranges.clone(),
                delay: 9,
                ecn: None,
            },
            Frame::Ack {
                ranges,
                delay: 0,
                ecn: Some(ecn),
            },
            Frame::ResetStream {
                id: 4,
                code: 5,
                final_size: 6000,
            },
            Frame::StopSending { id: 4, code: 0x10c },
            Frame::Crypto {
                offset: 0,
                data: b"hello",
            },
            Frame::NewToken(b"token"),
            Frame::Stream {
                id: 0,
                offset: 0,
                data: b"",
                fin: true,
            },
            Frame::Stream {
                id: 9,
                offset: 77,
                data: b"data",
                fin: false,
            },
            Frame::MaxData(1 << 40),
            Frame::MaxStreamData { id: 3, limit: 9 },
            Frame::MaxStreams {
                direction: Direction::Both,
                limit: 100,
            },
            Frame::MaxStreams {
                direction: Direction::One,
                limit: 3,
            },
            Frame::DataBlocked(8),
            Frame::StreamDataBlocked { id: 1, limit: 2 },
            Frame::StreamsBlocked {
                direction: Direction::Both,
                limit: 1,
            },
            Frame::StreamsBlocked {
                direction: Direction::One,
                limit: 1,
            },
            Frame::NewConnectionId {
                sequence: 2,
                retire_before: 1,
                id: ConnectionId::new(&[1, 2, 3]).unwrap(),
                token: [9; 16],
            },
            Frame::RetireConnectionId(1),
            Frame::PathChallenge([1; 8]),
            Frame::PathResponse([2; 8]),
            Frame::Close {
                code: 10,
                frame: Some(6),
                reason: b"why",
            },
            Frame::Close {
                code: 256,
                frame: None,
                reason: b"",
            },
            Frame::HandshakeDone,
        ]
    }

    #[test]
    fn frames_read_as_they_were_written() {
        let mut out = Vec::new();
        let mut ends = vec![];
        for frame in all() {
            frame.put(&mut out);
            ends.push(out.len());
        }
        let mut reader = Reader::new(&out);
        for (frame, end) in all().into_iter().zip(&ends) {
            assert_eq!(Frame::read(&mut reader).unwrap().1, frame);
            assert_eq!(reader.position(), *end);
        }
        // Cut anywhere within a frame, there is an error instead of a frame.
        let mut start = 0;
        for end in ends {
            for cut in start..end {
                let read = Frame::read(&mut Reader::new(&out[start..cut]));
                assert_eq!(read, Err(Code::FrameEncoding), "{:?}", &out[start..cut]);
            }
            start = end;
        }
    }

    #[test]
    fn what_makes_no_sense_is_refused() {
        for bytes in [
            &[0x21][..],                        // no such type
            &[0x02, 5, 0, 0, 6],                // more packets than there are numbers
            &[0x02, 5, 0, 1, 2, 2, 0],          // a gap below zero
            &[0x07, 0],                         // an empty token
            &[0x12, 0xd0, 0, 0, 0, 0, 0, 0, 1], // more streams than there can be
            &[
                0x18, 1, 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ], // retires later ones
            &[
                0x0e, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 0,
            ], // past the end
        ] {
            assert_eq!(
                Frame::read(&mut Reader::new(bytes)),
                Err(Code::FrameEncoding),
                "{bytes:x?}"
            );
        }
    }

    /// Whatever the bytes, reading them ends, and without a panic.
    #[test]
    fn random_bytes_do_no_harm() {
        let mut state = 1_u64;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            state >> 33
        };
        for _ in 0..200_000 {
            #[allow(clippy::cast_possible_truncation)]
            let bytes: Vec<u8> = (0..next() % 40)
                .map(|at| {
                    if at == 0 {
                        next() as u8 % 0x20
                    } else {
                        next() as u8
                    }
                })
                .collect();
            let mut reader = Reader::new(&bytes);
            while !reader.is_empty() && Frame::read(&mut reader).is_ok() {}
            let _ = crate::packet::Header::read(&bytes, 8);
        }
    }
}
