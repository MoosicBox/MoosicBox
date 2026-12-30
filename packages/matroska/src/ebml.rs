//! EBML primitives (RFC 8794): variable-length integers, element headers, and typed values,
//! read from memory or from a seekable stream.

use std::io::{BufReader, Read, Seek, SeekFrom};

use bytes::Bytes;

use crate::error::{Error, Result};

/// The longest element id, in bytes (`EBMLMaxIDLength`).
pub const MAX_ID_LENGTH: usize = 4;
/// The longest element size, in bytes (`EBMLMaxSizeLength`).
pub const MAX_SIZE_LENGTH: usize = 8;

/// The bytes read ahead, enough to step over most frames without a seek.
const BUFFER_SIZE: usize = 64 * 1024;

/// The length in bytes of the vint that starts with `first`, or `None` for a zero byte (a
/// length above eight).
pub const fn vint_length(first: u8) -> Option<usize> {
    match first.leading_zeros() {
        8 => None,
        zeros => Some(zeros as usize + 1),
    }
}

/// The vint at the start of `bytes` without its length marker, and its length in bytes.
pub fn vint(bytes: &[u8]) -> Option<(u64, usize)> {
    let length = vint_length(*bytes.first()?)?;
    let raw = big_endian(bytes.get(..length)?);
    Some((raw & value_mask(length), length))
}

/// The signed vint at the start of `bytes` (EBML lacing's size differences), and its length.
pub fn signed_vint(bytes: &[u8]) -> Option<(i64, usize)> {
    let (value, length) = vint(bytes)?;
    // At most 56 value bits, so both terms fit an i64.
    let bias = i64::try_from(value_mask(length) >> 1).ok()?;
    Some((i64::try_from(value).ok()? - bias, length))
}

/// The value bits of a vint of `length` bytes.
const fn value_mask(length: usize) -> u64 {
    (1 << (7 * length)) - 1
}

/// Up to eight bytes as a big-endian number.
fn big_endian(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0, |value, byte| (value << 8) | u64::from(*byte))
}

/// The value of an unsigned integer element, or `None` when it is longer than eight bytes.
/// An empty element has the value `default`.
pub fn unsigned(data: &[u8], default: u64) -> Option<u64> {
    match data.len() {
        0 => Some(default),
        1..=8 => Some(big_endian(data)),
        _ => None,
    }
}

/// The value of a signed integer element, or `None` when it is longer than eight bytes.
pub fn signed(data: &[u8]) -> Option<i64> {
    match data.len() {
        0 => Some(0),
        length @ 1..=8 => {
            let unused = 64 - 8 * u32::try_from(length).ok()?;
            Some((big_endian(data) << unused).cast_signed() >> unused)
        }
        _ => None,
    }
}

/// The value of a float element, or `None` for a length that is no float's.
pub fn float(data: &[u8]) -> Option<f64> {
    match data.len() {
        0 => Some(0.0),
        4 => Some(f64::from(f32::from_be_bytes(data.try_into().ok()?))),
        8 => Some(f64::from_be_bytes(data.try_into().ok()?)),
        _ => None,
    }
}

/// The value of a string element: up to the first NUL, with invalid UTF-8 replaced.
pub fn string(data: &[u8]) -> String {
    let end = data.iter().position(|x| *x == 0).unwrap_or(data.len());
    String::from_utf8_lossy(&data[..end]).into_owned()
}

/// An element held in memory.
#[derive(Debug, Clone, Copy)]
pub struct Element<'a> {
    pub id: u32,
    pub data: &'a [u8],
    /// Where the element starts in the file.
    pub offset: u64,
    /// Where its data starts in the file.
    pub data_offset: u64,
}

impl<'a> Element<'a> {
    pub const fn children(&self) -> Elements<'a> {
        Elements::new(self.data, self.data_offset)
    }

    /// The unsigned value, `default` when empty.
    pub fn unsigned(&self, default: u64) -> Result<u64> {
        unsigned(self.data, default)
            .ok_or_else(|| Error::invalid(self.offset, "an integer of more than 8 bytes"))
    }

    pub fn float(&self) -> Result<f64> {
        float(self.data).ok_or_else(|| Error::invalid(self.offset, "a float of odd size"))
    }

    pub fn string(&self) -> String {
        string(self.data)
    }
}

/// The elements one after another in a buffer, ending after the first error.
#[derive(Debug, Clone)]
pub struct Elements<'a> {
    data: &'a [u8],
    offset: u64,
}

impl<'a> Elements<'a> {
    /// The elements in `data`, which starts at byte `offset` of the file.
    pub const fn new(data: &'a [u8], offset: u64) -> Self {
        Self { data, offset }
    }

    fn parse(&mut self) -> Result<Element<'a>> {
        let offset = self.offset;
        let data = std::mem::take(&mut self.data);
        let id_length = data
            .first()
            .and_then(|x| vint_length(*x))
            .filter(|x| *x <= MAX_ID_LENGTH)
            .ok_or_else(|| Error::invalid(offset, "not an element id"))?;
        let id = data
            .get(..id_length)
            .and_then(|x| u32::try_from(big_endian(x)).ok())
            .ok_or_else(|| Error::invalid(offset, "an element id is cut off"))?;
        let (size, size_length) = vint(&data[id_length..])
            .ok_or_else(|| Error::invalid(offset, "not an element size"))?;
        if size == value_mask(size_length) {
            return Err(Error::invalid(offset, "this element needs a known size"));
        }
        let start = id_length + size_length;
        let end = usize::try_from(size)
            .ok()
            .and_then(|x| x.checked_add(start))
            .filter(|x| *x <= data.len())
            .ok_or_else(|| Error::invalid(offset, "an element is larger than its parent"))?;
        self.data = &data[end..];
        self.offset += end as u64;
        Ok(Element {
            id,
            data: &data[start..end],
            offset,
            data_offset: offset + start as u64,
        })
    }
}

impl<'a> Iterator for Elements<'a> {
    type Item = Result<Element<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        (!self.data.is_empty()).then(|| self.parse())
    }
}

/// The header of an element in a stream.
#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub id: u32,
    /// The size of the data, `None` when unknown.
    pub size: Option<u64>,
    /// Where the element starts.
    pub offset: u64,
    /// Where its data starts.
    pub data_offset: u64,
}

impl Header {
    /// Where the element ends, `None` when its size is unknown.
    pub fn end(&self) -> Result<Option<u64>> {
        self.size
            .map(|size| {
                self.data_offset
                    .checked_add(size)
                    .ok_or_else(|| Error::invalid(self.offset, "an element size overflows"))
            })
            .transpose()
    }

    /// Where the element ends, which must be known.
    pub fn known_end(&self) -> Result<u64> {
        self.end()?
            .ok_or_else(|| Error::invalid(self.offset, "this element needs a known size"))
    }
}

/// A buffered stream that knows its position and length.
#[derive(Debug)]
pub struct Stream<R> {
    inner: BufReader<R>,
    position: u64,
    length: u64,
}

impl<R: Read + Seek> Stream<R> {
    /// Reads `inner` from its first byte.
    pub fn new(mut inner: R) -> Result<Self> {
        let length = inner.seek(SeekFrom::End(0))?;
        inner.seek(SeekFrom::Start(0))?;
        Ok(Self {
            inner: BufReader::with_capacity(BUFFER_SIZE, inner),
            position: 0,
            length,
        })
    }

    pub const fn position(&self) -> u64 {
        self.position
    }

    pub const fn length(&self) -> u64 {
        self.length
    }

    pub fn into_inner(self) -> R {
        self.inner.into_inner()
    }

    /// Moves to byte `position`, keeping what is buffered where possible.
    pub fn seek_to(&mut self, position: u64) -> Result<()> {
        if position == self.position {
            return Ok(());
        }
        if position > self.length {
            return Err(Error::UnexpectedEof {
                offset: self.position,
            });
        }
        let relative = i128::from(position) - i128::from(self.position);
        match i64::try_from(relative) {
            Ok(relative) => self.inner.seek_relative(relative)?,
            Err(_) => {
                self.inner.seek(SeekFrom::Start(position))?;
            }
        }
        self.position = position;
        Ok(())
    }

    fn read_exact(&mut self, buffer: &mut [u8]) -> Result<()> {
        if buffer.len() as u64 > self.length - self.position {
            return Err(Error::UnexpectedEof {
                offset: self.position,
            });
        }
        self.inner.read_exact(buffer)?;
        self.position += buffer.len() as u64;
        Ok(())
    }

    /// Reads the next `size` bytes, at most `limit`.
    pub fn read_bytes(&mut self, size: u64, limit: u64) -> Result<Bytes> {
        let offset = self.position;
        if size > self.length - self.position {
            return Err(Error::UnexpectedEof { offset });
        }
        let length =
            usize::try_from(size)
                .ok()
                .filter(|_| size <= limit)
                .ok_or(Error::TooLarge {
                    offset,
                    size,
                    limit,
                })?;
        let mut buffer = vec![0; length];
        self.read_exact(&mut buffer)?;
        Ok(buffer.into())
    }

    /// Reads a vint with its length marker, and its length in bytes.
    fn read_vint(&mut self, max_length: usize, message: &'static str) -> Result<(u64, usize)> {
        let offset = self.position;
        let mut buffer = [0; MAX_SIZE_LENGTH];
        self.read_exact(&mut buffer[..1])?;
        let length = vint_length(buffer[0])
            .filter(|x| *x <= max_length)
            .ok_or_else(|| Error::invalid(offset, message))?;
        self.read_exact(&mut buffer[1..length])?;
        Ok((big_endian(&buffer[..length]), length))
    }

    /// Reads a vint's value, and its length in bytes.
    pub fn read_value(&mut self) -> Result<(u64, usize)> {
        let (raw, length) = self.read_vint(MAX_SIZE_LENGTH, "not a variable-length integer")?;
        Ok((raw & value_mask(length), length))
    }

    /// Reads `N` bytes.
    pub fn read_array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut buffer = [0; N];
        self.read_exact(&mut buffer)?;
        Ok(buffer)
    }

    /// Reads the header of the element here.
    pub fn read_header(&mut self) -> Result<Header> {
        let offset = self.position;
        let (id, _) = self.read_vint(MAX_ID_LENGTH, "not an element id")?;
        let (size, length) = self.read_value()?;
        Ok(Header {
            // An id has at most four bytes.
            id: u32::try_from(id).map_err(|_| Error::invalid(offset, "not an element id"))?,
            size: (size != value_mask(length)).then_some(size),
            offset,
            data_offset: self.position,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn vints_of_every_length_decode() {
        assert_eq!(vint(&[0x81]), Some((1, 1)));
        assert_eq!(vint(&[0x40, 0x01]), Some((1, 2)));
        assert_eq!(vint(&[0x10, 0, 0, 0x7F]), Some((0x7F, 4)));
        assert_eq!(
            vint(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE]),
            Some(((1 << 56) - 2, 8))
        );
    }

    #[test]
    fn bad_vints_are_refused() {
        assert_eq!(vint(&[]), None);
        assert_eq!(vint(&[0x00, 0x80]), None);
        assert_eq!(vint(&[0x40]), None);
    }

    #[test]
    fn signed_vints_are_biased() {
        assert_eq!(signed_vint(&[0xBF]), Some((0, 1)));
        assert_eq!(signed_vint(&[0x80]), Some((-63, 1)));
        assert_eq!(signed_vint(&[0xFE]), Some((63, 1)));
        assert_eq!(signed_vint(&[0x5F, 0xFF]), Some((0, 2)));
        assert_eq!(signed_vint(&[0x60, 0x00]), Some((1, 2)));
    }

    #[test]
    fn values_decode_by_length() {
        assert_eq!(unsigned(&[], 7), Some(7));
        assert_eq!(unsigned(&[1, 0], 7), Some(256));
        assert_eq!(unsigned(&[0; 9], 0), None);
        assert_eq!(signed(&[0xFF]), Some(-1));
        assert_eq!(signed(&[0x00, 0x80]), Some(128));
        assert_eq!(signed(&[0x80, 0, 0, 0, 0, 0, 0, 0]), Some(i64::MIN));
        assert_eq!(signed(&[0; 9]), None);
        assert_eq!(float(&1.5_f32.to_be_bytes()), Some(1.5));
        assert_eq!(float(&2.5_f64.to_be_bytes()), Some(2.5));
        assert_eq!(float(&[0; 3]), None);
        assert_eq!(string(b"eng\0\0"), "eng");
    }

    #[test]
    fn elements_stop_after_an_error() {
        // An empty Void, then an element of 5 bytes with 1 left
        let mut elements = Elements::new(&[0xEC, 0x80, 0xEC, 0x85, 0], 100);
        assert_eq!(elements.next().unwrap().unwrap().offset, 100);
        assert!(matches!(
            elements.next(),
            Some(Err(Error::Invalid { offset: 102, .. }))
        ));
        assert!(elements.next().is_none());
    }

    #[test]
    fn headers_tell_unknown_sizes() {
        let bytes = [0x1F, 0x43, 0xB6, 0x75, 0xFF, 0xE7, 0x81, 0];
        let mut stream = Stream::new(Cursor::new(bytes)).unwrap();
        let cluster = stream.read_header().unwrap();
        assert_eq!((cluster.id, cluster.size), (0x1F43_B675, None));
        assert!(cluster.known_end().is_err());
        let timestamp = stream.read_header().unwrap();
        assert_eq!((timestamp.id, timestamp.size), (0xE7, Some(1)));
        assert_eq!(timestamp.known_end().unwrap(), 8);
        assert!(matches!(
            stream.read_bytes(2, 10),
            Err(Error::UnexpectedEof { offset: 7 })
        ));
        assert!(matches!(
            stream.read_bytes(1, 0),
            Err(Error::TooLarge { .. })
        ));
        assert!(stream.seek_to(9).is_err());
        stream.seek_to(0).unwrap();
        assert_eq!(stream.read_header().unwrap().id, 0x1F43_B675);
    }
}
