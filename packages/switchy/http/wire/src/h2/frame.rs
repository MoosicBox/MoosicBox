//! HTTP/2 frames (RFC 9113 sections 4 and 6): the 9-byte header, every frame type's
//! payload, padding, and the size and stream-identifier rules a single frame can be
//! checked against on its own.

use super::ErrorCode;

/// The client connection preface (RFC 9113 section 3.4).
pub const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// The frame header's size.
pub const HEADER_LEN: usize = 9;

/// The default and smallest `SETTINGS_MAX_FRAME_SIZE`.
pub const DEFAULT_MAX_FRAME_SIZE: u32 = 16_384;

/// The largest `SETTINGS_MAX_FRAME_SIZE`.
pub const MAX_MAX_FRAME_SIZE: u32 = 16_777_215;

/// The largest flow-control window.
pub const MAX_WINDOW: u32 = 0x7FFF_FFFF;

const DATA: u8 = 0x0;
const HEADERS: u8 = 0x1;
const PRIORITY: u8 = 0x2;
const RST_STREAM: u8 = 0x3;
const SETTINGS: u8 = 0x4;
const PUSH_PROMISE: u8 = 0x5;
const PING: u8 = 0x6;
const GOAWAY: u8 = 0x7;
const WINDOW_UPDATE: u8 = 0x8;
const CONTINUATION: u8 = 0x9;

const END_STREAM: u8 = 0x1;
const ACK: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const PADDED: u8 = 0x8;
const PRIORITY_FLAG: u8 = 0x20;

/// A stream dependency from a `PRIORITY` frame or `HEADERS` with the priority flag.
/// RFC 9113 deprecates the scheme; it is parsed and ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Priority {
    /// Whether the dependency is exclusive.
    pub exclusive: bool,
    /// The stream depended on.
    pub dependency: u32,
    /// The weight minus one.
    pub weight: u8,
}

/// A settings parameter (RFC 9113 section 6.5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Setting {
    /// `SETTINGS_HEADER_TABLE_SIZE` (0x1).
    HeaderTableSize(u32),
    /// `SETTINGS_ENABLE_PUSH` (0x2).
    EnablePush(u32),
    /// `SETTINGS_MAX_CONCURRENT_STREAMS` (0x3).
    MaxConcurrentStreams(u32),
    /// `SETTINGS_INITIAL_WINDOW_SIZE` (0x4).
    InitialWindowSize(u32),
    /// `SETTINGS_MAX_FRAME_SIZE` (0x5).
    MaxFrameSize(u32),
    /// `SETTINGS_MAX_HEADER_LIST_SIZE` (0x6).
    MaxHeaderListSize(u32),
    /// `SETTINGS_ENABLE_CONNECT_PROTOCOL` (0x8, RFC 8441).
    EnableConnectProtocol(u32),
    /// `SETTINGS_NO_RFC7540_PRIORITIES` (0x9, RFC 9218).
    NoRfc7540Priorities(u32),
    /// Any other identifier, which must be ignored.
    Unknown(u16, u32),
}

impl Setting {
    const fn from_wire(id: u16, value: u32) -> Self {
        match id {
            0x1 => Self::HeaderTableSize(value),
            0x2 => Self::EnablePush(value),
            0x3 => Self::MaxConcurrentStreams(value),
            0x4 => Self::InitialWindowSize(value),
            0x5 => Self::MaxFrameSize(value),
            0x6 => Self::MaxHeaderListSize(value),
            0x8 => Self::EnableConnectProtocol(value),
            0x9 => Self::NoRfc7540Priorities(value),
            other => Self::Unknown(other, value),
        }
    }

    /// The identifier and value on the wire.
    #[must_use]
    pub const fn to_wire(self) -> (u16, u32) {
        match self {
            Self::HeaderTableSize(v) => (0x1, v),
            Self::EnablePush(v) => (0x2, v),
            Self::MaxConcurrentStreams(v) => (0x3, v),
            Self::InitialWindowSize(v) => (0x4, v),
            Self::MaxFrameSize(v) => (0x5, v),
            Self::MaxHeaderListSize(v) => (0x6, v),
            Self::EnableConnectProtocol(v) => (0x8, v),
            Self::NoRfc7540Priorities(v) => (0x9, v),
            Self::Unknown(id, v) => (id, v),
        }
    }
}

/// One HTTP/2 frame, with padding removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// `DATA`. `flow_len` is the payload length including padding, which is what flow
    /// control counts.
    Data {
        /// The stream.
        stream: u32,
        /// The data, without padding.
        data: Vec<u8>,
        /// `END_STREAM`.
        end_stream: bool,
        /// The whole payload length, padding included.
        flow_len: u32,
    },
    /// `HEADERS`.
    Headers {
        /// The stream.
        stream: u32,
        /// The header block fragment.
        fragment: Vec<u8>,
        /// `END_STREAM`.
        end_stream: bool,
        /// `END_HEADERS`.
        end_headers: bool,
        /// The deprecated priority fields, if the flag was set.
        priority: Option<Priority>,
    },
    /// `PRIORITY` (deprecated; ignored).
    Priority {
        /// The stream.
        stream: u32,
        /// The dependency.
        priority: Priority,
    },
    /// `RST_STREAM`.
    RstStream {
        /// The stream.
        stream: u32,
        /// Why it was reset.
        code: ErrorCode,
    },
    /// `SETTINGS`.
    Settings {
        /// An acknowledgement (with no parameters).
        ack: bool,
        /// The parameters, in order.
        settings: Vec<Setting>,
    },
    /// `PUSH_PROMISE`.
    PushPromise {
        /// The associated stream.
        stream: u32,
        /// The reserved stream.
        promised: u32,
        /// The header block fragment.
        fragment: Vec<u8>,
        /// `END_HEADERS`.
        end_headers: bool,
    },
    /// `PING`.
    Ping {
        /// An acknowledgement.
        ack: bool,
        /// The opaque data.
        data: [u8; 8],
    },
    /// `GOAWAY`.
    GoAway {
        /// The last stream the sender may have processed.
        last_stream: u32,
        /// Why the connection is closing.
        code: ErrorCode,
        /// Opaque debug data.
        debug: Vec<u8>,
    },
    /// `WINDOW_UPDATE`.
    WindowUpdate {
        /// The stream, or 0 for the connection.
        stream: u32,
        /// The window increment (1 to 2^31 - 1; 0 is rejected by the connection).
        increment: u32,
    },
    /// `CONTINUATION`.
    Continuation {
        /// The stream.
        stream: u32,
        /// The header block fragment.
        fragment: Vec<u8>,
        /// `END_HEADERS`.
        end_headers: bool,
    },
    /// A frame of an unknown type, which must be ignored.
    Unknown {
        /// The type.
        kind: u8,
        /// The flags.
        flags: u8,
        /// The stream.
        stream: u32,
        /// The payload.
        payload: Vec<u8>,
    },
}

/// A frame that cannot be parsed. Stream errors carry the stream they reset; everything
/// else ends the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameError {
    /// The error code to send.
    pub code: ErrorCode,
    /// `Some(stream)` for a stream error, `None` for a connection error.
    pub stream: Option<u32>,
    /// What was wrong.
    pub reason: &'static str,
}

impl FrameError {
    const fn connection(code: ErrorCode, reason: &'static str) -> Self {
        Self {
            code,
            stream: None,
            reason,
        }
    }

    const fn stream(stream: u32, code: ErrorCode, reason: &'static str) -> Self {
        Self {
            code,
            stream: Some(stream),
            reason,
        }
    }
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.reason)
    }
}

impl std::error::Error for FrameError {}

/// The parsed 9-byte frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    /// The payload length.
    pub length: u32,
    /// The frame type.
    pub kind: u8,
    /// The flags.
    pub flags: u8,
    /// The stream identifier (reserved bit cleared).
    pub stream: u32,
}

impl FrameHeader {
    /// Parse a frame header from the first 9 bytes of `buf`, if there are that many.
    #[must_use]
    pub fn parse(buf: &[u8]) -> Option<Self> {
        let head: &[u8; HEADER_LEN] = buf.get(..HEADER_LEN)?.try_into().ok()?;
        Some(Self {
            length: u32::from_be_bytes([0, head[0], head[1], head[2]]),
            kind: head[3],
            flags: head[4],
            stream: u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & MAX_WINDOW,
        })
    }

    fn encode(self, out: &mut Vec<u8>) {
        let length = self.length.to_be_bytes();
        out.extend_from_slice(&length[1..]);
        out.push(self.kind);
        out.push(self.flags);
        out.extend_from_slice(&(self.stream & MAX_WINDOW).to_be_bytes());
    }
}

const fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Remove padding (RFC 9113 section 6.1): the first byte is the pad length.
fn strip_padding(stream: u32, payload: &[u8]) -> Result<&[u8], FrameError> {
    let (&pad, rest) = payload.split_first().ok_or(FrameError::connection(
        ErrorCode::FrameSizeError,
        "padded frame without a pad length",
    ))?;
    let _ = stream;
    if usize::from(pad) > rest.len() {
        return Err(FrameError::connection(
            ErrorCode::ProtocolError,
            "padding longer than the payload",
        ));
    }
    Ok(&rest[..rest.len() - usize::from(pad)])
}

const fn parse_priority(bytes: &[u8]) -> Priority {
    let word = read_u32(bytes);
    Priority {
        exclusive: word & 0x8000_0000 != 0,
        dependency: word & MAX_WINDOW,
        weight: bytes[4],
    }
}

/// Parse one frame from the front of `buf`, returning it and the bytes it used, or
/// `None` if `buf` does not yet hold a whole frame.
///
/// # Errors
///
/// * A [`FrameError`] for a frame larger than `max_frame_size`, a payload of the wrong
///   size for its type, a stream identifier the type forbids, or bad padding
pub fn parse_frame(buf: &[u8], max_frame_size: u32) -> Result<Option<(Frame, usize)>, FrameError> {
    let Some(header) = FrameHeader::parse(buf) else {
        return Ok(None);
    };
    if header.length > max_frame_size {
        return Err(FrameError::connection(
            ErrorCode::FrameSizeError,
            "frame larger than SETTINGS_MAX_FRAME_SIZE",
        ));
    }
    let total = HEADER_LEN + header.length as usize;
    let Some(payload) = buf.get(HEADER_LEN..total) else {
        return Ok(None);
    };
    Ok(Some((decode_payload(header, payload)?, total)))
}

/// Decode a frame's payload given its header.
///
/// # Errors
///
/// * As [`parse_frame`]
#[allow(clippy::too_many_lines)]
pub fn decode_payload(header: FrameHeader, payload: &[u8]) -> Result<Frame, FrameError> {
    let FrameHeader {
        kind,
        flags,
        stream,
        ..
    } = header;
    let need_stream = |reason| {
        if stream == 0 {
            Err(FrameError::connection(ErrorCode::ProtocolError, reason))
        } else {
            Ok(())
        }
    };
    let need_zero = |reason| {
        if stream == 0 {
            Ok(())
        } else {
            Err(FrameError::connection(ErrorCode::ProtocolError, reason))
        }
    };
    Ok(match kind {
        DATA => {
            need_stream("DATA on stream 0")?;
            let data = if flags & PADDED != 0 {
                strip_padding(stream, payload)?
            } else {
                payload
            };
            Frame::Data {
                stream,
                data: data.to_vec(),
                end_stream: flags & END_STREAM != 0,
                flow_len: header.length,
            }
        }
        HEADERS => {
            need_stream("HEADERS on stream 0")?;
            let mut body = if flags & PADDED != 0 {
                strip_padding(stream, payload)?
            } else {
                payload
            };
            let priority = if flags & PRIORITY_FLAG != 0 {
                if body.len() < 5 {
                    return Err(FrameError::connection(
                        ErrorCode::FrameSizeError,
                        "HEADERS too short for its priority fields",
                    ));
                }
                let priority = parse_priority(body);
                body = &body[5..];
                Some(priority)
            } else {
                None
            };
            Frame::Headers {
                stream,
                fragment: body.to_vec(),
                end_stream: flags & END_STREAM != 0,
                end_headers: flags & END_HEADERS != 0,
                priority,
            }
        }
        PRIORITY => {
            need_stream("PRIORITY on stream 0")?;
            if payload.len() != 5 {
                return Err(FrameError::stream(
                    stream,
                    ErrorCode::FrameSizeError,
                    "PRIORITY payload is not 5 bytes",
                ));
            }
            Frame::Priority {
                stream,
                priority: parse_priority(payload),
            }
        }
        RST_STREAM => {
            need_stream("RST_STREAM on stream 0")?;
            if payload.len() != 4 {
                return Err(FrameError::connection(
                    ErrorCode::FrameSizeError,
                    "RST_STREAM payload is not 4 bytes",
                ));
            }
            Frame::RstStream {
                stream,
                code: ErrorCode::from(read_u32(payload)),
            }
        }
        SETTINGS => {
            need_zero("SETTINGS on a stream")?;
            let ack = flags & ACK != 0;
            if ack && !payload.is_empty() {
                return Err(FrameError::connection(
                    ErrorCode::FrameSizeError,
                    "SETTINGS acknowledgement with a payload",
                ));
            }
            if !payload.len().is_multiple_of(6) {
                return Err(FrameError::connection(
                    ErrorCode::FrameSizeError,
                    "SETTINGS payload is not a multiple of 6 bytes",
                ));
            }
            let settings = payload
                .as_chunks::<6>()
                .0
                .iter()
                .map(|entry| {
                    Setting::from_wire(
                        u16::from_be_bytes([entry[0], entry[1]]),
                        read_u32(&entry[2..]),
                    )
                })
                .collect();
            Frame::Settings { ack, settings }
        }
        PUSH_PROMISE => {
            need_stream("PUSH_PROMISE on stream 0")?;
            let body = if flags & PADDED != 0 {
                strip_padding(stream, payload)?
            } else {
                payload
            };
            if body.len() < 4 {
                return Err(FrameError::connection(
                    ErrorCode::FrameSizeError,
                    "PUSH_PROMISE too short",
                ));
            }
            Frame::PushPromise {
                stream,
                promised: read_u32(body) & MAX_WINDOW,
                fragment: body[4..].to_vec(),
                end_headers: flags & END_HEADERS != 0,
            }
        }
        PING => {
            need_zero("PING on a stream")?;
            let data: [u8; 8] = payload.try_into().map_err(|_| {
                FrameError::connection(ErrorCode::FrameSizeError, "PING payload is not 8 bytes")
            })?;
            Frame::Ping {
                ack: flags & ACK != 0,
                data,
            }
        }
        GOAWAY => {
            need_zero("GOAWAY on a stream")?;
            if payload.len() < 8 {
                return Err(FrameError::connection(
                    ErrorCode::FrameSizeError,
                    "GOAWAY too short",
                ));
            }
            Frame::GoAway {
                last_stream: read_u32(payload) & MAX_WINDOW,
                code: ErrorCode::from(read_u32(&payload[4..])),
                debug: payload[8..].to_vec(),
            }
        }
        WINDOW_UPDATE => {
            if payload.len() != 4 {
                return Err(FrameError::connection(
                    ErrorCode::FrameSizeError,
                    "WINDOW_UPDATE payload is not 4 bytes",
                ));
            }
            Frame::WindowUpdate {
                stream,
                increment: read_u32(payload) & MAX_WINDOW,
            }
        }
        CONTINUATION => {
            need_stream("CONTINUATION on stream 0")?;
            Frame::Continuation {
                stream,
                fragment: payload.to_vec(),
                end_headers: flags & END_HEADERS != 0,
            }
        }
        _ => Frame::Unknown {
            kind,
            flags,
            stream,
            payload: payload.to_vec(),
        },
    })
}

fn put(out: &mut Vec<u8>, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
    #[allow(clippy::cast_possible_truncation)]
    FrameHeader {
        length: payload.len() as u32,
        kind,
        flags,
        stream,
    }
    .encode(out);
    out.extend_from_slice(payload);
}

const fn flag(set: bool, bit: u8) -> u8 {
    if set { bit } else { 0 }
}

impl Frame {
    /// Append the frame to `out`, without padding. The caller keeps payloads within the
    /// peer's maximum frame size.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Data {
                stream,
                data,
                end_stream,
                ..
            } => put(out, DATA, flag(*end_stream, END_STREAM), *stream, data),
            Self::Headers {
                stream,
                fragment,
                end_stream,
                end_headers,
                priority,
            } => {
                let mut flags = flag(*end_stream, END_STREAM) | flag(*end_headers, END_HEADERS);
                if let Some(priority) = priority {
                    flags |= PRIORITY_FLAG;
                    let mut payload = Vec::with_capacity(5 + fragment.len());
                    encode_priority(*priority, &mut payload);
                    payload.extend_from_slice(fragment);
                    put(out, HEADERS, flags, *stream, &payload);
                } else {
                    put(out, HEADERS, flags, *stream, fragment);
                }
            }
            Self::Priority { stream, priority } => {
                let mut payload = Vec::with_capacity(5);
                encode_priority(*priority, &mut payload);
                put(out, PRIORITY, 0, *stream, &payload);
            }
            Self::RstStream { stream, code } => {
                put(out, RST_STREAM, 0, *stream, &u32::from(*code).to_be_bytes());
            }
            Self::Settings { ack, settings } => {
                let mut payload = Vec::with_capacity(settings.len() * 6);
                for setting in settings {
                    let (id, value) = setting.to_wire();
                    payload.extend_from_slice(&id.to_be_bytes());
                    payload.extend_from_slice(&value.to_be_bytes());
                }
                put(out, SETTINGS, flag(*ack, ACK), 0, &payload);
            }
            Self::PushPromise {
                stream,
                promised,
                fragment,
                end_headers,
            } => {
                let mut payload = Vec::with_capacity(4 + fragment.len());
                payload.extend_from_slice(&(promised & MAX_WINDOW).to_be_bytes());
                payload.extend_from_slice(fragment);
                put(
                    out,
                    PUSH_PROMISE,
                    flag(*end_headers, END_HEADERS),
                    *stream,
                    &payload,
                );
            }
            Self::Ping { ack, data } => put(out, PING, flag(*ack, ACK), 0, data),
            Self::GoAway {
                last_stream,
                code,
                debug,
            } => {
                let mut payload = Vec::with_capacity(8 + debug.len());
                payload.extend_from_slice(&(last_stream & MAX_WINDOW).to_be_bytes());
                payload.extend_from_slice(&u32::from(*code).to_be_bytes());
                payload.extend_from_slice(debug);
                put(out, GOAWAY, 0, 0, &payload);
            }
            Self::WindowUpdate { stream, increment } => {
                put(
                    out,
                    WINDOW_UPDATE,
                    0,
                    *stream,
                    &(increment & MAX_WINDOW).to_be_bytes(),
                );
            }
            Self::Continuation {
                stream,
                fragment,
                end_headers,
            } => put(
                out,
                CONTINUATION,
                flag(*end_headers, END_HEADERS),
                *stream,
                fragment,
            ),
            Self::Unknown {
                kind,
                flags,
                stream,
                payload,
            } => put(out, *kind, *flags, *stream, payload),
        }
    }
}

fn encode_priority(priority: Priority, out: &mut Vec<u8>) {
    let word =
        (priority.dependency & MAX_WINDOW) | if priority.exclusive { 0x8000_0000 } else { 0 };
    out.extend_from_slice(&word.to_be_bytes());
    out.push(priority.weight);
}

/// Append a padded `DATA` frame (for tests and for senders hiding lengths).
pub fn encode_padded_data(stream: u32, data: &[u8], pad: u8, end_stream: bool, out: &mut Vec<u8>) {
    let mut payload = Vec::with_capacity(1 + data.len() + usize::from(pad));
    payload.push(pad);
    payload.extend_from_slice(data);
    payload.resize(payload.len() + usize::from(pad), 0);
    put(
        out,
        DATA,
        flag(end_stream, END_STREAM) | PADDED,
        stream,
        &payload,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(frame: &Frame) {
        let mut out = Vec::new();
        frame.encode(&mut out);
        let (parsed, used) = parse_frame(&out, MAX_MAX_FRAME_SIZE).unwrap().unwrap();
        assert_eq!(used, out.len());
        assert_eq!(&parsed, frame);
        // Every strict prefix is incomplete.
        for end in 0..out.len() {
            assert_eq!(parse_frame(&out[..end], MAX_MAX_FRAME_SIZE).unwrap(), None);
        }
    }

    #[test]
    fn every_frame_type_round_trips() {
        round_trip(&Frame::Data {
            stream: 1,
            data: b"hello".to_vec(),
            end_stream: true,
            flow_len: 5,
        });
        round_trip(&Frame::Headers {
            stream: 3,
            fragment: vec![0x82, 0x86],
            end_stream: false,
            end_headers: true,
            priority: Some(Priority {
                exclusive: true,
                dependency: 1,
                weight: 15,
            }),
        });
        round_trip(&Frame::Headers {
            stream: 3,
            fragment: vec![0x82],
            end_stream: true,
            end_headers: false,
            priority: None,
        });
        round_trip(&Frame::Priority {
            stream: 5,
            priority: Priority {
                exclusive: false,
                dependency: 3,
                weight: 200,
            },
        });
        round_trip(&Frame::RstStream {
            stream: 7,
            code: ErrorCode::Cancel,
        });
        round_trip(&Frame::Settings {
            ack: false,
            settings: vec![
                Setting::HeaderTableSize(0),
                Setting::EnablePush(0),
                Setting::MaxConcurrentStreams(100),
                Setting::InitialWindowSize(1 << 20),
                Setting::MaxFrameSize(1 << 15),
                Setting::MaxHeaderListSize(1 << 16),
                Setting::EnableConnectProtocol(1),
                Setting::NoRfc7540Priorities(1),
                Setting::Unknown(0xF0F0, 7),
            ],
        });
        round_trip(&Frame::Settings {
            ack: true,
            settings: vec![],
        });
        round_trip(&Frame::PushPromise {
            stream: 1,
            promised: 2,
            fragment: vec![0x82],
            end_headers: true,
        });
        round_trip(&Frame::Ping {
            ack: true,
            data: *b"12345678",
        });
        round_trip(&Frame::GoAway {
            last_stream: 9,
            code: ErrorCode::EnhanceYourCalm,
            debug: b"slow down".to_vec(),
        });
        round_trip(&Frame::WindowUpdate {
            stream: 0,
            increment: MAX_WINDOW,
        });
        round_trip(&Frame::Continuation {
            stream: 3,
            fragment: vec![0x84],
            end_headers: true,
        });
        round_trip(&Frame::Unknown {
            kind: 0xFA,
            flags: 0x3,
            stream: 1,
            payload: b"ext".to_vec(),
        });
    }

    #[test]
    fn padding_is_stripped_but_counted() {
        let mut out = Vec::new();
        encode_padded_data(1, b"abc", 4, false, &mut out);
        let (frame, _) = parse_frame(&out, DEFAULT_MAX_FRAME_SIZE).unwrap().unwrap();
        assert_eq!(
            frame,
            Frame::Data {
                stream: 1,
                data: b"abc".to_vec(),
                end_stream: false,
                flow_len: 8,
            }
        );
        // Pad length equal to the remaining payload is fine; one more is an error.
        let bad = [0, 0, 2, DATA, PADDED, 0, 0, 0, 1, 2, 0];
        assert_eq!(
            parse_frame(&bad, DEFAULT_MAX_FRAME_SIZE).unwrap_err().code,
            ErrorCode::ProtocolError
        );
    }

    #[test]
    fn size_and_stream_rules() {
        let check = |bytes: &[u8], code: ErrorCode, stream: Option<u32>| {
            let error = parse_frame(bytes, DEFAULT_MAX_FRAME_SIZE).unwrap_err();
            assert_eq!(
                (error.code, error.stream),
                (code, stream),
                "{}",
                error.reason
            );
        };
        // Too large for the frame size limit.
        let mut big = vec![0, 0x40, 0x01, DATA, 0, 0, 0, 0, 1];
        big.resize(9 + 16_385, 0);
        check(&big, ErrorCode::FrameSizeError, None);
        // DATA on stream 0.
        check(
            &[0, 0, 0, DATA, 0, 0, 0, 0, 0],
            ErrorCode::ProtocolError,
            None,
        );
        // SETTINGS on a stream, odd length, ACK with payload.
        check(
            &[0, 0, 0, SETTINGS, 0, 0, 0, 0, 1],
            ErrorCode::ProtocolError,
            None,
        );
        check(
            &[0, 0, 3, SETTINGS, 0, 0, 0, 0, 0, 1, 2, 3],
            ErrorCode::FrameSizeError,
            None,
        );
        check(
            &[0, 0, 6, SETTINGS, ACK, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0],
            ErrorCode::FrameSizeError,
            None,
        );
        // PING with 7 bytes, on a stream.
        check(
            &[0, 0, 7, PING, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            ErrorCode::FrameSizeError,
            None,
        );
        check(
            &[0, 0, 8, PING, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0],
            ErrorCode::ProtocolError,
            None,
        );
        // PRIORITY of the wrong size is a stream error.
        check(
            &[0, 0, 4, PRIORITY, 0, 0, 0, 0, 3, 0, 0, 0, 0],
            ErrorCode::FrameSizeError,
            Some(3),
        );
        // RST_STREAM of the wrong size, WINDOW_UPDATE of the wrong size.
        check(
            &[0, 0, 3, RST_STREAM, 0, 0, 0, 0, 3, 0, 0, 0],
            ErrorCode::FrameSizeError,
            None,
        );
        check(
            &[0, 0, 3, WINDOW_UPDATE, 0, 0, 0, 0, 3, 0, 0, 0],
            ErrorCode::FrameSizeError,
            None,
        );
        // GOAWAY on a stream.
        check(
            &[0, 0, 8, GOAWAY, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0],
            ErrorCode::ProtocolError,
            None,
        );
    }

    #[test]
    fn reserved_bit_is_ignored() {
        let bytes = [0, 0, 4, WINDOW_UPDATE, 0, 0x80, 0, 0, 1, 0x80, 0, 0, 1];
        let (frame, _) = parse_frame(&bytes, DEFAULT_MAX_FRAME_SIZE)
            .unwrap()
            .unwrap();
        assert_eq!(
            frame,
            Frame::WindowUpdate {
                stream: 1,
                increment: 1
            }
        );
    }
}
