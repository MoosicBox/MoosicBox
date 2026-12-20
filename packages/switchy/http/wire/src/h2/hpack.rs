//! HPACK header compression (RFC 7541): integers, string literals, the static and
//! dynamic tables, a decoder and an encoder.
//!
//! The [`Decoder`] enforces every MUST in the RFC that a decoder can check: table size
//! updates only at the start of a block and within the negotiated limit, valid indexes,
//! bounded integers and strings, and valid Huffman padding. The [`Encoder`] indexes
//! fields it expects to repeat, never indexes sensitive fields, and uses Huffman coding
//! when it is shorter.

use std::collections::VecDeque;

use super::huffman;

/// A header field: name and value bytes, and whether it is sensitive (never indexed by
/// the encoder; RFC 7541 section 7.1.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// The field name (lowercase in HTTP/2).
    pub name: Vec<u8>,
    /// The field value.
    pub value: Vec<u8>,
    /// Encode as "never indexed", so no intermediary indexes it either.
    pub sensitive: bool,
}

impl Field {
    /// A field that may be indexed.
    #[must_use]
    pub fn new(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            sensitive: false,
        }
    }

    /// A sensitive field, which is never indexed.
    #[must_use]
    pub fn sensitive(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            sensitive: true,
        }
    }

    /// The size the field counts for in a table or header list: name, value and 32
    /// (RFC 7541 section 4.1).
    #[must_use]
    pub const fn size(&self) -> usize {
        self.name.len() + self.value.len() + 32
    }
}

/// Why a header block could not be decoded. Every one is a `COMPRESSION_ERROR` in
/// HTTP/2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HpackError {
    /// The block ended in the middle of a representation.
    Truncated,
    /// An integer is too large.
    IntegerOverflow,
    /// Index 0, or an index past the end of the tables.
    InvalidIndex,
    /// A dynamic table size update larger than the limit the decoder allows.
    InvalidTableSizeUpdate,
    /// A dynamic table size update after the first field of a block.
    LateTableSizeUpdate,
    /// The limit changed but the block did not start with the size update the encoder
    /// owed (RFC 7541 section 4.2).
    MissingTableSizeUpdate,
    /// A string literal is longer than the decoder's limit.
    StringTooLong,
    /// A Huffman string is malformed.
    Huffman(huffman::HuffmanError),
    /// The decoded header list is larger than the decoder's limit.
    HeaderListTooLarge,
}

impl std::fmt::Display for HpackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Truncated => "truncated header block",
            Self::IntegerOverflow => "integer overflow",
            Self::InvalidIndex => "invalid table index",
            Self::InvalidTableSizeUpdate => "table size update over the limit",
            Self::LateTableSizeUpdate => "table size update after a field",
            Self::MissingTableSizeUpdate => "missing table size update",
            Self::StringTooLong => "string literal too long",
            Self::Huffman(huffman::HuffmanError::Eos) => "EOS in Huffman string",
            Self::Huffman(huffman::HuffmanError::InvalidPadding) => "invalid Huffman padding",
            Self::HeaderListTooLarge => "header list too large",
        })
    }
}

impl std::error::Error for HpackError {}

/// The static table (RFC 7541 Appendix A), index 1 first.
pub const STATIC_TABLE: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// Encode `value` as an HPACK integer with an `prefix`-bit prefix, OR-ing `first` (the
/// representation's pattern bits) into the first byte (RFC 7541 section 5.1).
pub fn encode_integer(value: usize, prefix: u8, first: u8, out: &mut Vec<u8>) {
    let max = (1usize << prefix) - 1;
    if value < max {
        #[allow(clippy::cast_possible_truncation)]
        out.push(first | value as u8);
        return;
    }
    #[allow(clippy::cast_possible_truncation)]
    out.push(first | max as u8);
    let mut rest = value - max;
    while rest >= 128 {
        #[allow(clippy::cast_possible_truncation)]
        out.push((rest % 128) as u8 | 0x80);
        rest /= 128;
    }
    #[allow(clippy::cast_possible_truncation)]
    out.push(rest as u8);
}

/// Decode an HPACK integer with a `prefix`-bit prefix from the start of `input`,
/// returning the value and the bytes read.
///
/// # Errors
///
/// * [`HpackError::Truncated`] if `input` ends first
/// * [`HpackError::IntegerOverflow`] past 2^32 - 1 (no HTTP/2 quantity is larger)
pub fn decode_integer(input: &[u8], prefix: u8) -> Result<(usize, usize), HpackError> {
    let max = (1usize << prefix) - 1;
    let first = *input.first().ok_or(HpackError::Truncated)?;
    let mut value = usize::from(first) & max;
    if value < max {
        return Ok((value, 1));
    }
    let mut shift = 0u32;
    for (index, &byte) in input[1..].iter().enumerate() {
        let add = usize::from(byte & 0x7F)
            .checked_shl(shift)
            .ok_or(HpackError::IntegerOverflow)?;
        value = value.checked_add(add).ok_or(HpackError::IntegerOverflow)?;
        if value > u32::MAX as usize || shift > 28 {
            return Err(HpackError::IntegerOverflow);
        }
        if byte & 0x80 == 0 {
            return Ok((value, index + 2));
        }
        shift += 7;
    }
    Err(HpackError::Truncated)
}

/// The dynamic table (RFC 7541 section 2.3.2): newest entry first, evicting the oldest
/// to stay within its maximum size.
#[derive(Debug, Clone)]
struct DynamicTable {
    entries: VecDeque<(Vec<u8>, Vec<u8>)>,
    size: usize,
    max_size: usize,
}

impl DynamicTable {
    const fn new(max_size: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            size: 0,
            max_size,
        }
    }

    fn set_max_size(&mut self, max_size: usize) {
        self.max_size = max_size;
        self.evict(0);
    }

    fn evict(&mut self, room: usize) {
        while self.size + room > self.max_size {
            let Some((name, value)) = self.entries.pop_back() else {
                break;
            };
            self.size -= name.len() + value.len() + 32;
        }
    }

    fn insert(&mut self, name: Vec<u8>, value: Vec<u8>) {
        let size = name.len() + value.len() + 32;
        if size > self.max_size {
            // An entry larger than the table empties it and is not added (section 4.4).
            self.entries.clear();
            self.size = 0;
            return;
        }
        self.evict(size);
        self.size += size;
        self.entries.push_front((name, value));
    }

    fn get(&self, index: usize) -> Option<(&[u8], &[u8])> {
        self.entries
            .get(index)
            .map(|(name, value)| (name.as_slice(), value.as_slice()))
    }
}

fn table_get(table: &DynamicTable, index: usize) -> Result<(&[u8], &[u8]), HpackError> {
    match index {
        0 => Err(HpackError::InvalidIndex),
        1..=61 => {
            let (name, value) = STATIC_TABLE[index - 1];
            Ok((name.as_bytes(), value.as_bytes()))
        }
        _ => table.get(index - 62).ok_or(HpackError::InvalidIndex),
    }
}

/// Decodes header blocks, keeping the dynamic table between blocks of one connection.
#[derive(Debug, Clone)]
pub struct Decoder {
    table: DynamicTable,
    /// The most the encoder may set the table to: our `SETTINGS_HEADER_TABLE_SIZE`.
    max_allowed: usize,
    /// Set when the limit dropped below the table's size, so the next block must start
    /// with a size update (RFC 7541 section 4.2).
    update_required: bool,
    max_string: usize,
    max_list: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(4096)
    }
}

impl Decoder {
    /// A decoder allowing a dynamic table of `max_table_size` bytes, the longest string
    /// 64 KiB and the largest header list 256 KiB.
    #[must_use]
    pub const fn new(max_table_size: usize) -> Self {
        Self {
            table: DynamicTable::new(max_table_size),
            max_allowed: max_table_size,
            update_required: false,
            max_string: 64 * 1024,
            max_list: 256 * 1024,
        }
    }

    /// Change the largest table the encoder may use, after our `SETTINGS` carrying it
    /// was acknowledged. A smaller limit than the current table requires the encoder to
    /// send a size update at the start of its next block.
    pub const fn set_max_allowed_table_size(&mut self, size: usize) {
        if size < self.table.max_size {
            self.update_required = true;
        }
        self.max_allowed = size;
    }

    /// The longest string literal accepted.
    pub const fn set_max_string_len(&mut self, len: usize) {
        self.max_string = len;
    }

    /// The largest header list (sum of [`Field::size`]) accepted.
    pub const fn set_max_header_list_size(&mut self, size: usize) {
        self.max_list = size;
    }

    /// The dynamic table's current size in bytes.
    #[must_use]
    pub const fn table_size(&self) -> usize {
        self.table.size
    }

    /// The dynamic table's current maximum size.
    #[must_use]
    pub const fn table_max_size(&self) -> usize {
        self.table.max_size
    }

    /// The dynamic table's entries, newest first.
    pub fn table_entries(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.table
            .entries
            .iter()
            .map(|(name, value)| (name.as_slice(), value.as_slice()))
    }

    /// Decode one complete header block, appending its fields to `out`.
    ///
    /// The whole block is always processed so the dynamic table stays in step with the
    /// encoder, even when the header list is too large; that error is reported at the
    /// end.
    ///
    /// # Errors
    ///
    /// * Any [`HpackError`]; all but [`HpackError::HeaderListTooLarge`] leave the
    ///   decoder unusable (the connection must end)
    pub fn decode(&mut self, mut block: &[u8], out: &mut Vec<Field>) -> Result<(), HpackError> {
        let mut list_size = 0usize;
        let mut too_large = false;
        let mut fields_seen = false;
        while let Some(&first) = block.first() {
            if first & 0x80 != 0 {
                // Indexed field (section 6.1).
                let (index, used) = decode_integer(block, 7)?;
                block = &block[used..];
                self.check_update_done()?;
                let (name, value) = table_get(&self.table, index)?;
                fields_seen = true;
                list_size += name.len() + value.len() + 32;
                if list_size > self.max_list {
                    too_large = true;
                } else {
                    out.push(Field::new(name, value));
                }
            } else if first & 0xE0 == 0x20 {
                // Dynamic table size update (section 6.3).
                if fields_seen {
                    return Err(HpackError::LateTableSizeUpdate);
                }
                let (size, used) = decode_integer(block, 5)?;
                block = &block[used..];
                if size > self.max_allowed {
                    return Err(HpackError::InvalidTableSizeUpdate);
                }
                self.table.set_max_size(size);
                self.update_required = false;
            } else {
                // Literal: with incremental indexing (01), never indexed (0001) or
                // without indexing (0000) (sections 6.2.1-6.2.3).
                let (prefix, indexing, sensitive) = if first & 0xC0 == 0x40 {
                    (6, true, false)
                } else {
                    (4, false, first & 0x10 != 0)
                };
                self.check_update_done()?;
                let (index, used) = decode_integer(block, prefix)?;
                block = &block[used..];
                let name = if index == 0 {
                    let (name, used) = self.decode_string(block)?;
                    block = &block[used..];
                    name
                } else {
                    table_get(&self.table, index)?.0.to_vec()
                };
                let (value, used) = self.decode_string(block)?;
                block = &block[used..];
                fields_seen = true;
                list_size += name.len() + value.len() + 32;
                let field = Field {
                    name,
                    value,
                    sensitive,
                };
                if indexing {
                    self.table.insert(field.name.clone(), field.value.clone());
                }
                if list_size > self.max_list {
                    too_large = true;
                } else {
                    out.push(field);
                }
            }
        }
        self.check_update_done()?;
        if too_large {
            return Err(HpackError::HeaderListTooLarge);
        }
        Ok(())
    }

    const fn check_update_done(&self) -> Result<(), HpackError> {
        if self.update_required {
            Err(HpackError::MissingTableSizeUpdate)
        } else {
            Ok(())
        }
    }

    fn decode_string(&self, input: &[u8]) -> Result<(Vec<u8>, usize), HpackError> {
        let huffman = input.first().ok_or(HpackError::Truncated)? & 0x80 != 0;
        let (len, used) = decode_integer(input, 7)?;
        if len > self.max_string {
            return Err(HpackError::StringTooLong);
        }
        let end = used.checked_add(len).ok_or(HpackError::Truncated)?;
        let bytes = input.get(used..end).ok_or(HpackError::Truncated)?;
        let value = if huffman {
            let mut out = Vec::new();
            huffman::decode(bytes, &mut out).map_err(HpackError::Huffman)?;
            if out.len() > self.max_string {
                return Err(HpackError::StringTooLong);
            }
            out
        } else {
            bytes.to_vec()
        };
        Ok((value, end))
    }
}

/// When the encoder uses Huffman coding for string literals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HuffmanPolicy {
    /// Whenever it is shorter than the raw string.
    Auto,
    /// Never.
    Never,
    /// Always.
    Always,
}

/// Encodes header blocks, keeping the dynamic table between blocks of one connection.
#[derive(Debug, Clone)]
pub struct Encoder {
    table: DynamicTable,
    /// The table size we choose to use, at most what the peer allows.
    preferred: usize,
    /// The smallest and last limit since the previous block, owed as size updates.
    pending_update: Option<(usize, usize)>,
    huffman: HuffmanPolicy,
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Encoder {
    /// An encoder for a peer that allows the default 4096-byte table.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            table: DynamicTable::new(4096),
            preferred: 4096,
            pending_update: None,
            huffman: HuffmanPolicy::Auto,
        }
    }

    /// Choose when to use Huffman coding.
    pub const fn set_huffman(&mut self, policy: HuffmanPolicy) {
        self.huffman = policy;
    }

    /// Cap the table we use at `size`, even if the peer allows more.
    pub fn set_preferred_table_size(&mut self, size: usize) {
        self.preferred = size;
        let target = size.min(self.table.max_size);
        if target != self.table.max_size {
            self.resize(target);
        }
    }

    /// Apply the peer's `SETTINGS_HEADER_TABLE_SIZE`; the size update is sent at the
    /// start of the next block.
    pub fn set_peer_max_table_size(&mut self, size: usize) {
        let target = size.min(self.preferred);
        if target != self.table.max_size || self.pending_update.is_some() {
            self.resize(target);
        }
    }

    fn resize(&mut self, size: usize) {
        self.pending_update = Some(match self.pending_update {
            Some((smallest, _)) => (smallest.min(size), size),
            None => (size, size),
        });
        self.table.set_max_size(size);
    }

    /// The dynamic table's current size in bytes.
    #[must_use]
    pub const fn table_size(&self) -> usize {
        self.table.size
    }

    /// Encode `fields` as one header block, appending it to `out`.
    pub fn encode<'a>(&mut self, fields: impl IntoIterator<Item = &'a Field>, out: &mut Vec<u8>) {
        if let Some((smallest, last)) = self.pending_update.take() {
            if smallest < last {
                encode_integer(smallest, 5, 0x20, out);
            }
            encode_integer(last, 5, 0x20, out);
        }
        for field in fields {
            self.encode_field(field, out);
        }
    }

    fn find(&self, name: &[u8], value: &[u8]) -> (Option<usize>, Option<usize>) {
        let mut name_index = None;
        for (index, (n, v)) in STATIC_TABLE.iter().enumerate() {
            if n.as_bytes() == name {
                if v.as_bytes() == value {
                    return (Some(index + 1), Some(index + 1));
                }
                name_index.get_or_insert(index + 1);
            }
        }
        for (index, (n, v)) in self.table.entries.iter().enumerate() {
            if n == name {
                if v == value {
                    return (Some(index + 62), Some(index + 62));
                }
                name_index.get_or_insert(index + 62);
            }
        }
        (None, name_index)
    }

    fn encode_field(&mut self, field: &Field, out: &mut Vec<u8>) {
        let (exact, name_index) = self.find(&field.name, &field.value);
        if let Some(index) = exact
            && !field.sensitive
        {
            encode_integer(index, 7, 0x80, out);
            return;
        }
        let index_it =
            !field.sensitive && should_index(field) && field.size() <= self.table.max_size;
        let (prefix, pattern) = if field.sensitive {
            (4, 0x10)
        } else if index_it {
            (6, 0x40)
        } else {
            (4, 0x00)
        };
        if let Some(index) = name_index {
            encode_integer(index, prefix, pattern, out);
        } else {
            out.push(pattern);
            self.encode_string(&field.name, out);
        }
        self.encode_string(&field.value, out);
        if index_it {
            self.table.insert(field.name.clone(), field.value.clone());
        }
    }

    fn encode_string(&self, value: &[u8], out: &mut Vec<u8>) {
        let huffman_len = match self.huffman {
            HuffmanPolicy::Never => None,
            HuffmanPolicy::Always => Some(huffman::encoded_len(value)),
            HuffmanPolicy::Auto => {
                Some(huffman::encoded_len(value)).filter(|&len| len < value.len())
            }
        };
        if let Some(len) = huffman_len {
            encode_integer(len, 7, 0x80, out);
            huffman::encode(value, out);
        } else {
            encode_integer(value.len(), 7, 0x00, out);
            out.extend_from_slice(value);
        }
    }
}

/// Whether a non-sensitive field is worth a table entry: values that rarely repeat
/// (paths with queries, content lengths, dates) are sent without indexing.
fn should_index(field: &Field) -> bool {
    !matches!(
        field.name.as_slice(),
        b":path"
            | b"content-length"
            | b"date"
            | b"etag"
            | b"if-modified-since"
            | b"if-none-match"
            | b"last-modified"
            | b"location"
            | b"age"
    ) || field.value.len() < 16 && field.name.as_slice() != b"content-length"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        let text: String = text.split_whitespace().collect();
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn pairs(fields: &[Field]) -> Vec<(String, String)> {
        fields
            .iter()
            .map(|f| {
                (
                    String::from_utf8(f.name.clone()).unwrap(),
                    String::from_utf8(f.value.clone()).unwrap(),
                )
            })
            .collect()
    }

    fn decode(decoder: &mut Decoder, wire: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        decoder.decode(&hex(wire), &mut out).unwrap();
        pairs(&out)
    }

    fn table(decoder: &Decoder) -> Vec<(String, String)> {
        decoder
            .table_entries()
            .map(|(n, v)| {
                (
                    String::from_utf8(n.to_vec()).unwrap(),
                    String::from_utf8(v.to_vec()).unwrap(),
                )
            })
            .collect()
    }

    fn owned(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect()
    }

    // ---- C.1 integers ----

    #[test]
    fn c1_integers() {
        let mut out = Vec::new();
        encode_integer(10, 5, 0, &mut out);
        assert_eq!(out, [0x0A]);
        out.clear();
        encode_integer(1337, 5, 0, &mut out);
        assert_eq!(out, [0x1F, 0x9A, 0x0A]);
        out.clear();
        encode_integer(42, 8, 0, &mut out);
        assert_eq!(out, [0x2A]);
        assert_eq!(decode_integer(&[0x0A], 5).unwrap(), (10, 1));
        assert_eq!(decode_integer(&[0x1F, 0x9A, 0x0A], 5).unwrap(), (1337, 3));
        assert_eq!(decode_integer(&[0x2A], 8).unwrap(), (42, 1));
        assert_eq!(decode_integer(&[0x1F, 0x9A], 5), Err(HpackError::Truncated));
        assert_eq!(
            decode_integer(&[0x1F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F], 5),
            Err(HpackError::IntegerOverflow)
        );
        // Redundant zero continuation bytes past 32 bits are rejected too.
        assert_eq!(
            decode_integer(&[0x1F, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00], 5),
            Err(HpackError::IntegerOverflow)
        );
    }

    // ---- C.2 header field representations ----

    #[test]
    fn c2_1_literal_with_indexing() {
        let mut decoder = Decoder::default();
        let wire = "400a 6375 7374 6f6d 2d6b 6579 0d63 7573 746f 6d2d 6865 6164 6572";
        assert_eq!(
            decode(&mut decoder, wire),
            owned(&[("custom-key", "custom-header")])
        );
        assert_eq!(table(&decoder), owned(&[("custom-key", "custom-header")]));
        assert_eq!(decoder.table_size(), 55);
    }

    #[test]
    fn c2_2_literal_without_indexing() {
        let mut decoder = Decoder::default();
        assert_eq!(
            decode(&mut decoder, "040c 2f73 616d 706c 652f 7061 7468"),
            owned(&[(":path", "/sample/path")])
        );
        assert_eq!(decoder.table_size(), 0);
    }

    #[test]
    fn c2_3_never_indexed() {
        let mut decoder = Decoder::default();
        let mut out = Vec::new();
        decoder
            .decode(&hex("1008 7061 7373 776f 7264 0673 6563 7265 74"), &mut out)
            .unwrap();
        assert_eq!(pairs(&out), owned(&[("password", "secret")]));
        assert!(out[0].sensitive);
        assert_eq!(decoder.table_size(), 0);
    }

    #[test]
    fn c2_4_indexed() {
        let mut decoder = Decoder::default();
        assert_eq!(decode(&mut decoder, "82"), owned(&[(":method", "GET")]));
        assert_eq!(decoder.table_size(), 0);
    }

    // ---- C.3 / C.4 requests ----

    fn request_sequence(blocks: [&str; 3]) {
        let mut decoder = Decoder::default();
        assert_eq!(
            decode(&mut decoder, blocks[0]),
            owned(&[
                (":method", "GET"),
                (":scheme", "http"),
                (":path", "/"),
                (":authority", "www.example.com"),
            ])
        );
        assert_eq!(table(&decoder), owned(&[(":authority", "www.example.com")]));
        assert_eq!(decoder.table_size(), 57);
        assert_eq!(
            decode(&mut decoder, blocks[1]),
            owned(&[
                (":method", "GET"),
                (":scheme", "http"),
                (":path", "/"),
                (":authority", "www.example.com"),
                ("cache-control", "no-cache"),
            ])
        );
        assert_eq!(
            table(&decoder),
            owned(&[
                ("cache-control", "no-cache"),
                (":authority", "www.example.com")
            ])
        );
        assert_eq!(decoder.table_size(), 110);
        assert_eq!(
            decode(&mut decoder, blocks[2]),
            owned(&[
                (":method", "GET"),
                (":scheme", "https"),
                (":path", "/index.html"),
                (":authority", "www.example.com"),
                ("custom-key", "custom-value"),
            ])
        );
        assert_eq!(
            table(&decoder),
            owned(&[
                ("custom-key", "custom-value"),
                ("cache-control", "no-cache"),
                (":authority", "www.example.com"),
            ])
        );
        assert_eq!(decoder.table_size(), 164);
    }

    #[test]
    fn c3_requests_without_huffman() {
        request_sequence([
            "8286 8441 0f77 7777 2e65 7861 6d70 6c65 2e63 6f6d",
            "8286 84be 5808 6e6f 2d63 6163 6865",
            "8287 85bf 400a 6375 7374 6f6d 2d6b 6579 0c63 7573 746f 6d2d 7661 6c75 65",
        ]);
    }

    #[test]
    fn c4_requests_with_huffman() {
        request_sequence([
            "8286 8441 8cf1 e3c2 e5f2 3a6b a0ab 90f4 ff",
            "8286 84be 5886 a8eb 1064 9cbf",
            "8287 85bf 4088 25a8 49e9 5ba9 7d7f 8925 a849 e95b b8e8 b4bf",
        ]);
    }

    // ---- C.5 / C.6 responses with a 256-byte table ----

    fn response_sequence(blocks: [&str; 3]) {
        let mut decoder = Decoder::new(256);
        assert_eq!(
            decode(&mut decoder, blocks[0]),
            owned(&[
                (":status", "302"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("location", "https://www.example.com"),
            ])
        );
        assert_eq!(
            table(&decoder),
            owned(&[
                ("location", "https://www.example.com"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("cache-control", "private"),
                (":status", "302"),
            ])
        );
        assert_eq!(decoder.table_size(), 222);
        assert_eq!(
            decode(&mut decoder, blocks[1]),
            owned(&[
                (":status", "307"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("location", "https://www.example.com"),
            ])
        );
        assert_eq!(
            table(&decoder),
            owned(&[
                (":status", "307"),
                ("location", "https://www.example.com"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("cache-control", "private"),
            ])
        );
        assert_eq!(decoder.table_size(), 222);
        assert_eq!(
            decode(&mut decoder, blocks[2]),
            owned(&[
                (":status", "200"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:22 GMT"),
                ("location", "https://www.example.com"),
                ("content-encoding", "gzip"),
                (
                    "set-cookie",
                    "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1"
                ),
            ])
        );
        assert_eq!(
            table(&decoder),
            owned(&[
                (
                    "set-cookie",
                    "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1"
                ),
                ("content-encoding", "gzip"),
                ("date", "Mon, 21 Oct 2013 20:13:22 GMT"),
            ])
        );
        assert_eq!(decoder.table_size(), 215);
    }

    #[test]
    fn c5_responses_without_huffman() {
        response_sequence([
            "4803 3330 3258 0770 7269 7661 7465 611d 4d6f 6e2c 2032 3120 4f63 7420 3230 3133
             2032 303a 3133 3a32 3120 474d 546e 1768 7474 7073 3a2f 2f77 7777 2e65 7861 6d70
             6c65 2e63 6f6d",
            "4803 3330 37c1 c0bf",
            "88c1 611d 4d6f 6e2c 2032 3120 4f63 7420 3230 3133 2032 303a 3133 3a32 3220 474d
             54c0 5a04 677a 6970 7738 666f 6f3d 4153 444a 4b48 514b 425a 584f 5157 454f 5049
             5541 5851 5745 4f49 553b 206d 6178 2d61 6765 3d33 3630 303b 2076 6572 7369 6f6e
             3d31",
        ]);
    }

    #[test]
    fn c6_responses_with_huffman() {
        response_sequence([
            "4882 6402 5885 aec3 771a 4b61 96d0 7abe 9410 54d4 44a8 2005 9504 0b81 66e0 82a6
             2d1b ff6e 919d 29ad 1718 63c7 8f0b 97c8 e9ae 82ae 43d3",
            "4883 640e ff c1 c0 bf",
            "88c1 6196 d07a be94 1054 d444 a820 0595 040b 8166 e084 a62d 1bff c05a 839b d9ab
             77ad 94e7 821d d7f2 e6c7 b335 dfdf cd5b 3960 d5af 2708 7f36 72c1 ab27 0fb5 291f
             9587 3160 65c0 03ed 4ee5 b106 3d50 07",
        ]);
    }

    // ---- encoder ----

    #[test]
    fn encoder_round_trips_and_reuses_the_table() {
        let mut encoder = Encoder::new();
        let mut decoder = Decoder::default();
        let block1 = vec![
            Field::new(":method", "GET"),
            Field::new(":scheme", "https"),
            Field::new(":path", "/a?b=c"),
            Field::new(":authority", "example.com"),
            Field::new("user-agent", "switchy/1"),
            Field::sensitive("authorization", "Bearer secret"),
        ];
        let mut wire1 = Vec::new();
        encoder.encode(&block1, &mut wire1);
        let mut out = Vec::new();
        decoder.decode(&wire1, &mut out).unwrap();
        assert_eq!(out, block1);
        let mut wire2 = Vec::new();
        encoder.encode(&block1, &mut wire2);
        assert!(
            wire2.len() < wire1.len() / 2,
            "{} vs {}",
            wire2.len(),
            wire1.len()
        );
        out.clear();
        decoder.decode(&wire2, &mut out).unwrap();
        assert_eq!(out, block1);
        // The sensitive value is never in the table.
        assert!(decoder.table_entries().all(|(_, v)| v != b"Bearer secret"));
    }

    #[test]
    fn encoder_sends_size_updates() {
        let mut encoder = Encoder::new();
        let mut decoder = Decoder::default();
        let fields = vec![Field::new("x-a", "1"), Field::new("x-b", "2")];
        let mut wire = Vec::new();
        encoder.encode(&fields, &mut wire);
        let mut out = Vec::new();
        decoder.decode(&wire, &mut out).unwrap();
        // Peer shrinks to 0 then grows to 100 between blocks: both updates are sent.
        encoder.set_peer_max_table_size(0);
        encoder.set_peer_max_table_size(100);
        decoder.set_max_allowed_table_size(100);
        wire.clear();
        encoder.encode(&fields, &mut wire);
        assert_eq!(&wire[..2], &[0x20, 0x3F]);
        out.clear();
        decoder.decode(&wire, &mut out).unwrap();
        assert_eq!(out, fields);
        assert_eq!(decoder.table_max_size(), 100);
    }

    #[test]
    fn decoder_requires_size_update_after_shrinking() {
        let mut decoder = Decoder::default();
        decoder.set_max_allowed_table_size(0);
        let mut out = Vec::new();
        assert_eq!(
            decoder.decode(&[0x82], &mut out),
            Err(HpackError::MissingTableSizeUpdate)
        );
        let mut decoder = Decoder::default();
        decoder.set_max_allowed_table_size(0);
        decoder.decode(&[0x20, 0x82], &mut out).unwrap();
    }

    #[test]
    fn decoder_errors() {
        let mut out = Vec::new();
        // Index 0.
        assert_eq!(
            Decoder::default().decode(&[0x80], &mut out),
            Err(HpackError::InvalidIndex)
        );
        // Index past the tables.
        assert_eq!(
            Decoder::default().decode(&[0xBE], &mut out),
            Err(HpackError::InvalidIndex)
        );
        // Size update over the limit.
        assert_eq!(
            Decoder::default().decode(&[0x3F, 0xE2, 0x1F], &mut out),
            Err(HpackError::InvalidTableSizeUpdate)
        );
        // Size update after a field.
        assert_eq!(
            Decoder::default().decode(&[0x82, 0x20], &mut out),
            Err(HpackError::LateTableSizeUpdate)
        );
        // Truncated string.
        assert_eq!(
            Decoder::default().decode(&[0x40, 0x05, b'a'], &mut out),
            Err(HpackError::Truncated)
        );
        // String over the limit.
        let mut decoder = Decoder::default();
        decoder.set_max_string_len(2);
        assert_eq!(
            decoder.decode(&[0x40, 0x03, b'a', b'b', b'c', 0x00], &mut out),
            Err(HpackError::StringTooLong)
        );
        // Header list over the limit still updates the table.
        let mut decoder = Decoder::default();
        decoder.set_max_header_list_size(40);
        assert_eq!(
            decoder.decode(
                &hex("400a 6375 7374 6f6d 2d6b 6579 0d63 7573 746f 6d2d 6865 6164 6572"),
                &mut out
            ),
            Err(HpackError::HeaderListTooLarge)
        );
        assert_eq!(decoder.table_size(), 55);
    }

    #[test]
    fn large_entries_empty_the_table() {
        let mut decoder = Decoder::new(64);
        decode(&mut decoder, "4003 6162 6301 31");
        assert_eq!(decoder.table_size(), 36);
        // A 40-byte name: entry larger than the table.
        let mut block = vec![0x40, 40];
        block.extend_from_slice(&[b'x'; 40]);
        block.push(0);
        let mut out = Vec::new();
        decoder.decode(&block, &mut out).unwrap();
        assert_eq!(decoder.table_size(), 0);
    }
}
