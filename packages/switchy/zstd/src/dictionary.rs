//! Dictionaries (RFC 8878 section 5): formatted (`zstd --train`) or raw content.

use crate::Error;
use crate::fse::Table;
use crate::huffman::Huffman;

const MAGIC: u32 = 0xEC30_A437;

/// A decoding dictionary: content that acts as data before each frame, and for
/// formatted dictionaries, entropy tables and repeat offsets to start from.
#[derive(Debug, Clone)]
pub struct Dictionary {
    pub(crate) id: u32,
    pub(crate) huffman: Option<Huffman>,
    pub(crate) offsets: Option<Table>,
    pub(crate) match_lengths: Option<Table>,
    pub(crate) literal_lengths: Option<Table>,
    pub(crate) repeats: Option<[u64; 3]>,
    pub(crate) content: Vec<u8>,
}

impl Dictionary {
    /// Parse a dictionary. Bytes starting with the dictionary magic number are a
    /// formatted dictionary with its ID; anything else is raw content, with ID 0 (used
    /// by frames that name no dictionary).
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidDictionary`] for a formatted dictionary with malformed tables
    ///   or repeat offsets
    pub fn new(bytes: &[u8]) -> Result<Self, Error> {
        let magic = bytes
            .get(..4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if magic != Some(MAGIC) || bytes.len() < 8 {
            return Ok(Self::raw(0, bytes));
        }
        let id = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let invalid = |_| Error::InvalidDictionary;
        let mut pos = 8;
        let (huffman, used) = Huffman::read(&bytes[pos..], 12).map_err(invalid)?;
        pos += used;
        let mut table = |max_log, max_symbol| -> Result<Table, Error> {
            let rest = bytes.get(pos..).ok_or(Error::InvalidDictionary)?;
            let (table, used) = Table::read(rest, max_log, max_symbol).map_err(invalid)?;
            pos += used;
            Ok(table)
        };
        let offsets = table(8, 31)?;
        let match_lengths = table(9, 52)?;
        let literal_lengths = table(9, 35)?;
        let repeat_bytes = bytes.get(pos..pos + 12).ok_or(Error::InvalidDictionary)?;
        let content = bytes[pos + 12..].to_vec();
        let mut repeats = [0; 3];
        for (i, repeat) in repeats.iter_mut().enumerate() {
            let b = &repeat_bytes[i * 4..i * 4 + 4];
            *repeat = u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            if *repeat == 0 || *repeat > content.len() as u64 {
                return Err(Error::InvalidDictionary);
            }
        }
        Ok(Self {
            id,
            huffman: Some(huffman),
            offsets: Some(offsets),
            match_lengths: Some(match_lengths),
            literal_lengths: Some(literal_lengths),
            repeats: Some(repeats),
            content,
        })
    }

    /// Raw content to use for frames naming dictionary `id` (0 for frames naming none).
    #[must_use]
    pub fn raw(id: u32, content: &[u8]) -> Self {
        Self {
            id,
            huffman: None,
            offsets: None,
            match_lengths: None,
            literal_lengths: None,
            repeats: None,
            content: content.to_vec(),
        }
    }

    /// The ID frames name this dictionary by (0 for raw content).
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.id
    }
}
