//! Message bodies: length-delimited, chunked and close-delimited (RFC 9112 sections 6-7).

use crate::{Error, Headers, Limits, head};

/// How a message body is delimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    /// No body.
    Empty,
    /// Exactly this many bytes.
    Length(u64),
    /// The chunked transfer coding.
    Chunked,
    /// Everything until the connection closes (responses only). The connection cannot be
    /// reused.
    CloseDelimited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extension {
    /// Still reading the size.
    None,
    /// Whitespace after the size: only more whitespace or `;` may follow (BWS).
    Space,
    /// After `;`: extension names, values and further extensions.
    Body,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    /// Reading the chunk-size line; `size` so far, `digits` read, where in the extensions
    /// the line is, bytes of the line so far.
    Size {
        size: u64,
        digits: u8,
        extension: Extension,
        line: usize,
    },
    /// Saw CR ending the size line.
    SizeLf {
        size: u64,
    },
    /// Reading chunk data.
    Data {
        remaining: u64,
    },
    /// Expecting CR after chunk data.
    DataCr,
    /// Expecting LF after chunk data.
    DataLf,
    /// Reading the trailer section: bytes so far, bytes in the current line, whether the
    /// previous byte was CR.
    Trailer {
        total: usize,
        line: usize,
        cr: bool,
    },
    Done,
}

/// Incremental decoder of the chunked transfer coding (RFC 9112 section 7.1). Chunk
/// extensions are validated and dropped, and so are trailer fields unless they are kept
/// ([`ChunkedDecoder::keep_trailers`]).
#[derive(Debug, Clone)]
pub struct ChunkedDecoder {
    state: ChunkState,
    limits: Limits,
    /// The trailer section so far, if it is kept.
    section: Option<Vec<u8>>,
    trailers: Headers,
}

impl ChunkedDecoder {
    /// A decoder at the start of a chunked body.
    #[must_use]
    pub const fn new(limits: Limits) -> Self {
        Self {
            state: ChunkState::Size {
                size: 0,
                digits: 0,
                extension: Extension::None,
                line: 0,
            },
            limits,
            section: None,
            trailers: Headers::new(),
        }
    }

    /// Keep the trailer fields, for [`ChunkedDecoder::trailers`]. What they say is the peer's
    /// word: they must not replace fields of the head (RFC 9110 section 6.5.1).
    #[must_use]
    pub fn keep_trailers(mut self) -> Self {
        self.section = Some(Vec::new());
        self
    }

    /// The trailer fields, once the body is done and if they are kept.
    #[must_use]
    pub const fn trailers(&self) -> &Headers {
        &self.trailers
    }

    /// Whether the last chunk and trailer section have been read.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        matches!(self.state, ChunkState::Done)
    }

    /// Decode from `input`, appending data to `out`. Returns how many bytes of `input`
    /// were consumed; when the body ends, the bytes after it are left unconsumed.
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidChunk`] for a malformed or oversized chunk-size line
    /// * [`Error::InvalidTrailer`] for a malformed or oversized trailer section
    #[allow(clippy::too_many_lines)] // One byte-level state machine reads best in one place.
    pub fn decode(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<usize, Error> {
        let mut index = 0;
        while index < input.len() {
            let byte = input[index];
            match &mut self.state {
                ChunkState::Size {
                    size,
                    digits,
                    extension,
                    line,
                } => {
                    *line += 1;
                    if *line > self.limits.max_chunk_line_bytes {
                        return Err(Error::InvalidChunk);
                    }
                    index += 1;
                    if byte == b'\r' {
                        if *digits == 0 {
                            return Err(Error::InvalidChunk);
                        }
                        self.state = ChunkState::SizeLf { size: *size };
                    } else if *extension == Extension::Body {
                        // chunk-ext: tokens, quoted strings, `;`, `=` and whitespace.
                        if !(byte == b'\t' || (0x20..=0x7E).contains(&byte) || byte >= 0x80) {
                            return Err(Error::InvalidChunk);
                        }
                    } else if *digits > 0 && byte == b';' {
                        *extension = Extension::Body;
                    } else if *digits > 0 && (byte == b' ' || byte == b'\t') {
                        *extension = Extension::Space;
                    } else if *extension == Extension::None
                        && let Some(value) = hex(byte)
                    {
                        // At most 16 hex digits fit in a u64; leading zeros are allowed
                        // but bounded by the line limit.
                        if *size >> 60 != 0 {
                            return Err(Error::InvalidChunk);
                        }
                        *size = (*size << 4) | u64::from(value);
                        *digits = digits.saturating_add(1);
                    } else {
                        return Err(Error::InvalidChunk);
                    }
                }
                ChunkState::SizeLf { size } => {
                    if byte != b'\n' {
                        return Err(Error::InvalidChunk);
                    }
                    index += 1;
                    self.state = if *size == 0 {
                        ChunkState::Trailer {
                            total: 0,
                            line: 0,
                            cr: false,
                        }
                    } else {
                        ChunkState::Data { remaining: *size }
                    };
                }
                ChunkState::Data { remaining } => {
                    let available = input.len() - index;
                    let take = usize::try_from(*remaining).map_or(available, |r| r.min(available));
                    out.extend_from_slice(&input[index..index + take]);
                    index += take;
                    *remaining -= take as u64;
                    if *remaining == 0 {
                        self.state = ChunkState::DataCr;
                    }
                }
                ChunkState::DataCr => {
                    if byte != b'\r' {
                        return Err(Error::InvalidChunk);
                    }
                    index += 1;
                    self.state = ChunkState::DataLf;
                }
                ChunkState::DataLf => {
                    if byte != b'\n' {
                        return Err(Error::InvalidChunk);
                    }
                    index += 1;
                    self.state = ChunkState::Size {
                        size: 0,
                        digits: 0,
                        extension: Extension::None,
                        line: 0,
                    };
                }
                ChunkState::Trailer { total, line, cr } => {
                    index += 1;
                    *total += 1;
                    if *total > self.limits.max_trailer_bytes {
                        return Err(Error::InvalidTrailer);
                    }
                    if let Some(section) = &mut self.section {
                        section.push(byte);
                    }
                    if *cr {
                        if byte != b'\n' {
                            return Err(Error::InvalidTrailer);
                        }
                        if *line == 0 {
                            self.state = ChunkState::Done;
                            if let Some(section) = self.section.take() {
                                self.trailers = head::trailers(&section, &self.limits)?;
                            }
                            return Ok(index);
                        }
                        *line = 0;
                        *cr = false;
                    } else if byte == b'\r' {
                        *cr = true;
                    } else if byte == b'\n'
                        || !(byte == b'\t' || (0x20..=0x7E).contains(&byte) || byte >= 0x80)
                        // A trailer line may not be folded either.
                        || (*line == 0 && (byte == b' ' || byte == b'\t'))
                    {
                        return Err(Error::InvalidTrailer);
                    } else {
                        *line += 1;
                    }
                }
                ChunkState::Done => return Ok(index),
            }
        }
        Ok(index)
    }
}

const fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Debug, Clone)]
enum Framing {
    Empty,
    Length(u64),
    Chunked(ChunkedDecoder),
    Close { ended: bool },
}

/// Reads one message body of any framing, under an optional size limit.
#[derive(Debug, Clone)]
pub struct BodyDecoder {
    framing: Framing,
    max_body: Option<u64>,
    received: u64,
}

impl BodyDecoder {
    /// A decoder for a body of `kind`. `max_body` bounds the decoded size; a declared
    /// `Content-Length` over it fails at once.
    ///
    /// # Errors
    ///
    /// * [`Error::BodyTooLarge`] if `kind` declares a length over `max_body`
    pub fn new(kind: BodyKind, limits: Limits, max_body: Option<u64>) -> Result<Self, Error> {
        let framing = match kind {
            BodyKind::Empty => Framing::Empty,
            BodyKind::Length(length) => {
                if max_body.is_some_and(|max| length > max) {
                    return Err(Error::BodyTooLarge);
                }
                Framing::Length(length)
            }
            BodyKind::Chunked => Framing::Chunked(ChunkedDecoder::new(limits)),
            BodyKind::CloseDelimited => Framing::Close { ended: false },
        };
        Ok(Self {
            framing,
            max_body,
            received: 0,
        })
    }

    /// Keep the trailer fields of a chunked body, for [`BodyDecoder::trailers`].
    #[must_use]
    pub fn keep_trailers(mut self) -> Self {
        if let Framing::Chunked(decoder) = self.framing {
            self.framing = Framing::Chunked(decoder.keep_trailers());
        }
        self
    }

    /// The trailer fields of a chunked body, once it is done and if they are kept.
    #[must_use]
    pub const fn trailers(&self) -> Option<&Headers> {
        match &self.framing {
            Framing::Chunked(decoder) => Some(decoder.trailers()),
            _ => None,
        }
    }

    /// Whether the body is complete.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        match &self.framing {
            Framing::Empty => true,
            Framing::Length(remaining) => *remaining == 0,
            Framing::Chunked(decoder) => decoder.is_done(),
            Framing::Close { ended } => *ended,
        }
    }

    /// Whether the connection can carry another message once this body is read.
    #[must_use]
    pub const fn reusable(&self) -> bool {
        !matches!(self.framing, Framing::Close { .. })
    }

    /// Decode from `input`, appending body bytes to `out`. Returns how many bytes of
    /// `input` were consumed; bytes after the body are left unconsumed.
    ///
    /// # Errors
    ///
    /// * [`Error::BodyTooLarge`] once the body passes the limit
    /// * Chunked-coding errors
    pub fn decode(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<usize, Error> {
        let before = out.len();
        let consumed = match &mut self.framing {
            Framing::Empty | Framing::Close { ended: true } => 0,
            Framing::Length(remaining) => {
                let take = usize::try_from(*remaining).map_or(input.len(), |r| r.min(input.len()));
                out.extend_from_slice(&input[..take]);
                *remaining -= take as u64;
                take
            }
            Framing::Chunked(decoder) => decoder.decode(input, out)?,
            Framing::Close { ended: false } => {
                out.extend_from_slice(input);
                input.len()
            }
        };
        self.received += (out.len() - before) as u64;
        if self.max_body.is_some_and(|max| self.received > max) {
            return Err(Error::BodyTooLarge);
        }
        Ok(consumed)
    }

    /// The transport reached end of stream.
    ///
    /// # Errors
    ///
    /// * [`Error::IncompleteBody`] unless the body was complete or close-delimited
    pub const fn finish(&mut self) -> Result<(), Error> {
        if let Framing::Close { ended } = &mut self.framing {
            *ended = true;
        }
        if self.is_done() {
            Ok(())
        } else {
            Err(Error::IncompleteBody)
        }
    }
}

/// Write one chunk of the chunked coding. An empty `data` writes nothing (an empty chunk
/// would end the body).
pub fn encode_chunk(data: &[u8], out: &mut Vec<u8>) {
    if data.is_empty() {
        return;
    }
    out.extend_from_slice(format!("{:x}\r\n", data.len()).as_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(b"\r\n");
}

/// Write the last chunk and an empty trailer section.
pub fn encode_last_chunk(out: &mut Vec<u8>) {
    encode_trailers(&Headers::new(), out);
}

/// Write the last chunk and a trailer section with `trailers`.
pub fn encode_trailers(trailers: &Headers, out: &mut Vec<u8>) {
    out.extend_from_slice(b"0\r\n");
    trailers.encode(out);
}
