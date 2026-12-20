//! The zlib (RFC 1950) and gzip (RFC 1952) containers around DEFLATE.

use crate::{Adler32, Crc32, Error, StreamInflater};

/// The most bytes a gzip header (with its optional name, comment and extra field) may
/// take.
const MAX_GZIP_HEADER: usize = 64 * 1024;

/// What surrounds the DEFLATE data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Raw DEFLATE.
    Raw,
    /// zlib: a 2-byte header and an Adler-32 trailer. Data after the stream is an error.
    Zlib,
    /// zlib if the first two bytes are a valid zlib header, else raw DEFLATE, ignoring
    /// data after the stream: what browsers accept for `Content-Encoding: deflate`.
    ZlibOrRaw,
    /// gzip: a header, a CRC-32 and size trailer. Further members are decoded too;
    /// anything else after a member is ignored, as browsers do.
    Gzip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Header,
    Body,
    Trailer,
    /// The stream ended; later bytes are checked (gzip members) or ignored.
    Ended,
}

/// A streaming decompressor for one [`Format`], with an output limit.
#[derive(Debug, Clone)]
pub struct Decoder {
    format: Format,
    phase: Phase,
    zlib: bool,
    inflater: StreamInflater,
    buffer: Vec<u8>,
    crc: Crc32,
    adler: Adler32,
    member_out: u64,
    max_output: u64,
    produced_before: u64,
    members: usize,
}

impl Decoder {
    /// A decoder for `format` that fails once its output passes `max_output` bytes.
    #[must_use]
    pub fn new(format: Format, max_output: u64) -> Self {
        Self {
            format,
            phase: if format == Format::Raw {
                Phase::Body
            } else {
                Phase::Header
            },
            zlib: format == Format::Zlib,
            inflater: StreamInflater::new(max_output),
            buffer: Vec::new(),
            crc: Crc32::new(),
            adler: Adler32::new(),
            member_out: 0,
            max_output,
            produced_before: 0,
            members: 0,
        }
    }

    /// Whether the stream (or for gzip, at least one whole member) has ended.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.phase == Phase::Ended
    }

    /// Decode `input`, appending the output to `out`.
    ///
    /// # Errors
    ///
    /// * Any [`Error`]
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.buffer.extend_from_slice(input);
        loop {
            match self.phase {
                Phase::Header => {
                    let Some(used) = self.header()? else {
                        return Ok(());
                    };
                    self.buffer.drain(..used);
                    self.phase = Phase::Body;
                }
                Phase::Body => {
                    let data = std::mem::take(&mut self.buffer);
                    let start = out.len();
                    self.inflater.push(&data, out)?;
                    self.member_out += (out.len() - start) as u64;
                    match self.format {
                        Format::Gzip => self.crc.update(&out[start..]),
                        Format::Zlib | Format::ZlibOrRaw if self.zlib => {
                            self.adler.update(&out[start..]);
                        }
                        _ => {}
                    }
                    if !self.inflater.is_done() {
                        return Ok(());
                    }
                    self.buffer = self.inflater.take_trailing();
                    self.phase = if self.format == Format::Raw
                        || (self.format == Format::ZlibOrRaw && !self.zlib)
                    {
                        Phase::Ended
                    } else {
                        Phase::Trailer
                    };
                }
                Phase::Trailer => {
                    let need = if self.format == Format::Gzip { 8 } else { 4 };
                    if self.buffer.len() < need {
                        return Ok(());
                    }
                    let trailer: Vec<u8> = self.buffer.drain(..need).collect();
                    if self.format == Format::Gzip {
                        let crc =
                            u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
                        let size =
                            u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
                        if crc != self.crc.value() {
                            return Err(Error::ChecksumMismatch);
                        }
                        #[allow(clippy::cast_possible_truncation)]
                        if size != self.member_out as u32 {
                            return Err(Error::SizeMismatch);
                        }
                    } else {
                        let adler =
                            u32::from_be_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
                        if adler != self.adler.value() {
                            return Err(Error::ChecksumMismatch);
                        }
                    }
                    self.members += 1;
                    self.phase = Phase::Ended;
                }
                Phase::Ended => {
                    if self.buffer.is_empty() {
                        return Ok(());
                    }
                    match self.format {
                        Format::Zlib => return Err(Error::TrailingData),
                        Format::Gzip => {
                            if self.buffer.len() < 2 {
                                return Ok(());
                            }
                            if self.buffer[..2] != [0x1F, 0x8B] {
                                // Trailing garbage after a member is ignored.
                                self.buffer.clear();
                                return Ok(());
                            }
                            self.next_member();
                        }
                        Format::Raw | Format::ZlibOrRaw => {
                            self.buffer.clear();
                            return Ok(());
                        }
                    }
                }
            }
        }
    }

    fn next_member(&mut self) {
        self.produced_before += self.member_out;
        self.inflater = StreamInflater::new(self.max_output.saturating_sub(self.produced_before));
        self.crc = Crc32::new();
        self.member_out = 0;
        self.phase = Phase::Header;
    }

    /// Signal the end of input.
    ///
    /// # Errors
    ///
    /// * [`Error::Truncated`] if the stream has not ended
    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        let _ = out;
        match self.phase {
            Phase::Ended => Ok(()),
            // A gzip file may end after any whole member; a partial magic is garbage.
            Phase::Header if self.format == Format::Gzip && self.members > 0 => Ok(()),
            _ => Err(Error::Truncated),
        }
    }

    /// Parse the zlib or gzip header from the buffer: the bytes it used, or `None` if it
    /// is not complete yet.
    fn header(&mut self) -> Result<Option<usize>, Error> {
        let buffer = &self.buffer;
        match self.format {
            Format::Raw => Ok(Some(0)),
            Format::Zlib | Format::ZlibOrRaw => {
                if buffer.len() < 2 {
                    return Ok(None);
                }
                let (cmf, flg) = (buffer[0], buffer[1]);
                let valid = cmf & 0x0F == 8
                    && cmf >> 4 <= 7
                    && (u16::from(cmf) << 8 | u16::from(flg)) % 31 == 0
                    && flg & 0x20 == 0;
                if valid {
                    self.zlib = true;
                    Ok(Some(2))
                } else if self.format == Format::ZlibOrRaw {
                    self.zlib = false;
                    Ok(Some(0))
                } else {
                    Err(Error::InvalidHeader)
                }
            }
            Format::Gzip => parse_gzip_header(buffer),
        }
    }
}

/// Parse a gzip member header (RFC 1952 section 2.3).
fn parse_gzip_header(buffer: &[u8]) -> Result<Option<usize>, Error> {
    const FHCRC: u8 = 0x02;
    const FEXTRA: u8 = 0x04;
    const FNAME: u8 = 0x08;
    const FCOMMENT: u8 = 0x10;
    if buffer.len() < 10 {
        if buffer.len() >= 2 && buffer[..2] != [0x1F, 0x8B] {
            return Err(Error::InvalidHeader);
        }
        return Ok(None);
    }
    if buffer[..2] != [0x1F, 0x8B] || buffer[2] != 8 {
        return Err(Error::InvalidHeader);
    }
    let flags = buffer[3];
    if flags & 0xE0 != 0 {
        return Err(Error::InvalidHeader);
    }
    let mut pos = 10;
    if flags & FEXTRA != 0 {
        let Some(len) = buffer.get(pos..pos + 2) else {
            return Ok(None);
        };
        pos += 2 + usize::from(u16::from_le_bytes([len[0], len[1]]));
    }
    for flag in [FNAME, FCOMMENT] {
        if flags & flag != 0 {
            let Some(rest) = buffer.get(pos..) else {
                return Ok(None);
            };
            match rest.iter().position(|&b| b == 0) {
                Some(end) => pos += end + 1,
                None if buffer.len() > MAX_GZIP_HEADER => return Err(Error::InvalidHeader),
                None => return Ok(None),
            }
        }
    }
    if flags & FHCRC != 0 {
        if buffer.len() < pos + 2 {
            return Ok(None);
        }
        let expected = u16::from_le_bytes([buffer[pos], buffer[pos + 1]]);
        #[allow(clippy::cast_possible_truncation)]
        if crate::crc32(&buffer[..pos]) as u16 != expected {
            return Err(Error::ChecksumMismatch);
        }
        pos += 2;
    }
    if pos > MAX_GZIP_HEADER {
        return Err(Error::InvalidHeader);
    }
    if buffer.len() < pos {
        return Ok(None);
    }
    Ok(Some(pos))
}
