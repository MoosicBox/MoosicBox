//! Boxes: writing them into memory, and walking those of a file.

use crate::error::{Error, Result};

/// Writes a box of type `kind` whose data `body` writes.
pub fn write_box(
    out: &mut Vec<u8>,
    kind: [u8; 4],
    body: impl FnOnce(&mut Vec<u8>) -> Result<()>,
) -> Result<()> {
    let start = out.len();
    put_u32(out, 0);
    out.extend_from_slice(&kind);
    body(out)?;
    let size = to_u32(out.len() - start)?;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
    Ok(())
}

/// Writes a full box: one with a version and flags.
pub fn write_full_box(
    out: &mut Vec<u8>,
    kind: [u8; 4],
    version: u8,
    flags: u32,
    body: impl FnOnce(&mut Vec<u8>) -> Result<()>,
) -> Result<()> {
    write_box(out, kind, |out| {
        put_u32(out, (u32::from(version) << 24) | flags);
        body(out)
    })
}

pub fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// A size or count as a box field.
pub fn to_u32(value: usize) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::Invalid("more than 4 GiB in one box"))
}

/// A box in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxRef<'a> {
    /// The box type.
    pub kind: [u8; 4],
    /// Where the box starts, counted like the walk's offset.
    pub offset: usize,
    /// Where its data starts.
    pub data_offset: usize,
    /// Its data, after the size and type.
    pub data: &'a [u8],
}

impl<'a> BoxRef<'a> {
    /// The boxes directly in this one, which must be a plain container such as `moov`.
    #[must_use]
    pub const fn children(&self) -> Boxes<'a> {
        Boxes::new(self.data, self.data_offset)
    }

    /// The first box of type `kind` directly in this one.
    ///
    /// # Errors
    ///
    /// * If there is none, or the data before it is malformed
    pub fn child(&self, kind: [u8; 4]) -> Result<Self> {
        self.find(kind)?
            .ok_or_else(|| Error::malformed(self.offset, "a required child box is missing"))
    }

    /// The first box of type `kind` directly in this one, `None` when there is none.
    ///
    /// # Errors
    ///
    /// * If the data before it is malformed
    pub fn find(&self, kind: [u8; 4]) -> Result<Option<Self>> {
        for child in self.children() {
            let child = child?;
            if child.kind == kind {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }

    /// The box at the end of `path` below this one, by the first box of each type.
    ///
    /// # Errors
    ///
    /// * If a box on the way is missing or malformed
    pub fn descendant(&self, path: &[[u8; 4]]) -> Result<Self> {
        path.iter().try_fold(*self, |at, kind| at.child(*kind))
    }

    pub(crate) const fn fields(&self) -> Fields<'a> {
        Fields {
            data: self.data,
            offset: self.offset,
        }
    }

    /// The version and flags of a full box, and its fields after them.
    pub(crate) fn full(&self) -> Result<(u8, u32, Fields<'a>)> {
        let mut fields = self.fields();
        let word = fields.u32()?;
        let [version, ..] = word.to_be_bytes();
        Ok((version, word & 0x00FF_FFFF, fields))
    }
}

/// The boxes one after another in a buffer. After an error there are no more.
#[derive(Debug, Clone)]
pub struct Boxes<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Boxes<'a> {
    /// The boxes in `data`, counting offsets from `offset` at its start.
    #[must_use]
    pub const fn new(data: &'a [u8], offset: usize) -> Self {
        Self { data, offset }
    }

    fn parse(&mut self) -> Result<BoxRef<'a>> {
        let offset = self.offset;
        let data = std::mem::take(&mut self.data);
        let mut fields = Fields { data, offset };
        let size = fields.u32()?;
        let kind = fields.array()?;
        let size = match size {
            // To the end of the file
            0 => data.len(),
            1 => usize::try_from(fields.u64()?).unwrap_or(usize::MAX),
            size => size as usize,
        };
        let header = data.len() - fields.data.len();
        let content = data
            .get(header..size)
            .ok_or_else(|| Error::malformed(offset, "its size is impossible here"))?;
        self.data = &data[size..];
        self.offset = offset.saturating_add(size);
        Ok(BoxRef {
            kind,
            offset,
            data_offset: offset.saturating_add(header),
            data: content,
        })
    }
}

impl<'a> Iterator for Boxes<'a> {
    type Item = Result<BoxRef<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        (!self.data.is_empty()).then(|| self.parse())
    }
}

/// Reads a box's fields in order.
#[derive(Debug, Clone, Copy)]
pub struct Fields<'a> {
    data: &'a [u8],
    /// Where the box is, for errors.
    offset: usize,
}

impl<'a> Fields<'a> {
    pub fn bytes(&mut self, length: usize) -> Result<&'a [u8]> {
        let (bytes, rest) = self
            .data
            .split_at_checked(length)
            .ok_or_else(|| Error::malformed(self.offset, "it is cut off"))?;
        self.data = rest;
        Ok(bytes)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut array = [0; N];
        array.copy_from_slice(self.bytes(N)?);
        Ok(array)
    }

    pub fn u8(&mut self) -> Result<u8> {
        self.array().map(u8::from_be_bytes)
    }

    pub fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_be_bytes)
    }

    pub fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_be_bytes)
    }

    pub fn u64(&mut self) -> Result<u64> {
        self.array().map(u64::from_be_bytes)
    }

    /// A field with 64 bits in version 1 of a box, and 32 in version 0.
    pub fn versioned(&mut self, version: u8) -> Result<u64> {
        if version == 0 {
            self.u32().map(u64::from)
        } else {
            self.u64()
        }
    }

    pub const fn rest(&self) -> &'a [u8] {
        self.data
    }
}
