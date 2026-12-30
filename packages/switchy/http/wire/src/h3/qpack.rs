//! QPACK field compression (RFC 9204).
//!
//! Unlike HPACK's, its dynamic table is filled over a stream of its own. A field section says
//! how much of it has to have arrived, and may have to wait for that ([`Decoder::decode`]).
//! The [`Encoder`] only refers to entries that the peer has confirmed, so nobody ever waits
//! for ours.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{DECODER_STREAM_ERROR, DECOMPRESSION_FAILED, ENCODER_STREAM_ERROR, Error};
use crate::h2::{Field, huffman};

/// The longest string taken.
const MAX_STRING: usize = 64 * 1024;

/// The static table (RFC 9204 appendix A).
pub const STATIC_TABLE: [(&str, &str); 99] = [
    (":authority", ""),
    (":path", "/"),
    ("age", "0"),
    ("content-disposition", ""),
    ("content-length", "0"),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("referer", ""),
    ("set-cookie", ""),
    (":method", "CONNECT"),
    (":method", "DELETE"),
    (":method", "GET"),
    (":method", "HEAD"),
    (":method", "OPTIONS"),
    (":method", "POST"),
    (":method", "PUT"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "103"),
    (":status", "200"),
    (":status", "304"),
    (":status", "404"),
    (":status", "503"),
    ("accept", "*/*"),
    ("accept", "application/dns-message"),
    ("accept-encoding", "gzip, deflate, br"),
    ("accept-ranges", "bytes"),
    ("access-control-allow-headers", "cache-control"),
    ("access-control-allow-headers", "content-type"),
    ("access-control-allow-origin", "*"),
    ("cache-control", "max-age=0"),
    ("cache-control", "max-age=2592000"),
    ("cache-control", "max-age=604800"),
    ("cache-control", "no-cache"),
    ("cache-control", "no-store"),
    ("cache-control", "public, max-age=31536000"),
    ("content-encoding", "br"),
    ("content-encoding", "gzip"),
    ("content-type", "application/dns-message"),
    ("content-type", "application/javascript"),
    ("content-type", "application/json"),
    ("content-type", "application/x-www-form-urlencoded"),
    ("content-type", "image/gif"),
    ("content-type", "image/jpeg"),
    ("content-type", "image/png"),
    ("content-type", "text/css"),
    ("content-type", "text/html; charset=utf-8"),
    ("content-type", "text/plain"),
    ("content-type", "text/plain;charset=utf-8"),
    ("range", "bytes=0-"),
    ("strict-transport-security", "max-age=31536000"),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains",
    ),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains; preload",
    ),
    ("vary", "accept-encoding"),
    ("vary", "origin"),
    ("x-content-type-options", "nosniff"),
    ("x-xss-protection", "1; mode=block"),
    (":status", "100"),
    (":status", "204"),
    (":status", "206"),
    (":status", "302"),
    (":status", "400"),
    (":status", "403"),
    (":status", "421"),
    (":status", "425"),
    (":status", "500"),
    ("accept-language", ""),
    ("access-control-allow-credentials", "FALSE"),
    ("access-control-allow-credentials", "TRUE"),
    ("access-control-allow-headers", "*"),
    ("access-control-allow-methods", "get"),
    ("access-control-allow-methods", "get, post, options"),
    ("access-control-allow-methods", "options"),
    ("access-control-expose-headers", "content-length"),
    ("access-control-request-headers", "content-type"),
    ("access-control-request-method", "get"),
    ("access-control-request-method", "post"),
    ("alt-svc", "clear"),
    ("authorization", ""),
    (
        "content-security-policy",
        "script-src 'none'; object-src 'none'; base-uri 'none'",
    ),
    ("early-data", "1"),
    ("expect-ct", ""),
    ("forwarded", ""),
    ("if-range", ""),
    ("origin", ""),
    ("purpose", "prefetch"),
    ("server", ""),
    ("timing-allow-origin", "*"),
    ("upgrade-insecure-requests", "1"),
    ("user-agent", ""),
    ("x-forwarded-for", ""),
    ("x-frame-options", "deny"),
    ("x-frame-options", "sameorigin"),
];

/// Append `value` as an integer with a prefix of `prefix` bits, below the bits of `first`.
fn put_integer(value: u64, prefix: u8, first: u8, out: &mut Vec<u8>) {
    let max = u8::MAX >> (8 - prefix);
    if value < u64::from(max) {
        out.push(first | value.to_le_bytes()[0]);
        return;
    }
    out.push(first | max);
    let mut rest = value - u64::from(max);
    while rest >= 0x80 {
        out.push(rest.to_le_bytes()[0] | 0x80);
        rest >>= 7;
    }
    out.push(rest.to_le_bytes()[0]);
}

fn put_string(value: &[u8], prefix: u8, first: u8, out: &mut Vec<u8>) {
    let short = huffman::encoded_len(value);
    if short < value.len() {
        put_integer(short as u64, prefix, first | 1 << prefix, out);
        huffman::encode(value, out);
    } else {
        put_integer(value.len() as u64, prefix, first, out);
        out.extend_from_slice(value);
    }
}

/// Why something could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// There is more to come.
    Short,
    Wrong(&'static str),
}

/// Reads instructions from the start of a slice.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn first(&self) -> Result<u8, Fault> {
        self.0.first().copied().ok_or(Fault::Short)
    }

    fn integer(&mut self, prefix: u8) -> Result<u64, Fault> {
        let max = u8::MAX >> (8 - prefix);
        let first = self.first()? & max;
        if first < max {
            self.0 = &self.0[1..];
            return Ok(first.into());
        }
        let mut value = u64::from(max);
        for (at, byte) in self.0[1..].iter().enumerate() {
            // (More than 62 bits are never needed.)
            if at == 9 {
                break;
            }
            value += u64::from(byte & 0x7f) << (7 * at);
            if byte & 0x80 == 0 {
                self.0 = &self.0[at + 2..];
                return Ok(value);
            }
        }
        if self.0.len() > 10 {
            return Err(Fault::Wrong("an integer is too large"));
        }
        Err(Fault::Short)
    }

    fn string(&mut self, prefix: u8) -> Result<Vec<u8>, Fault> {
        let is_huffman = self.first()? & 1 << prefix != 0;
        let length = usize::try_from(self.integer(prefix)?).unwrap_or(usize::MAX);
        if length > MAX_STRING {
            return Err(Fault::Wrong("a string is too long"));
        }
        let (bytes, rest) = self.0.split_at_checked(length).ok_or(Fault::Short)?;
        self.0 = rest;
        if !is_huffman {
            return Ok(bytes.to_vec());
        }
        let mut out = Vec::new();
        huffman::decode(bytes, &mut out).map_err(|_| Fault::Wrong("malformed Huffman code"))?;
        if out.len() > MAX_STRING {
            return Err(Fault::Wrong("a string is too long"));
        }
        Ok(out)
    }
}

/// The dynamic table. Entries are numbered from the first there ever was.
#[derive(Debug, Default)]
struct Table {
    /// The oldest first.
    entries: VecDeque<(Vec<u8>, Vec<u8>)>,
    evicted: u64,
    size: usize,
    capacity: usize,
}

const fn size_of(name: &[u8], value: &[u8]) -> usize {
    name.len() + value.len() + 32
}

impl Table {
    /// How many entries were ever inserted.
    fn inserted(&self) -> u64 {
        self.evicted + self.entries.len() as u64
    }

    fn get(&self, number: u64) -> Option<&(Vec<u8>, Vec<u8>)> {
        let at = usize::try_from(number.checked_sub(self.evicted)?).ok()?;
        self.entries.get(at)
    }

    /// Evict until there is room for `size`, but nothing from entry `keep` on. Returns
    /// whether there is.
    fn make_room(&mut self, size: usize, keep: u64) -> bool {
        while self.size + size > self.capacity {
            if self.evicted >= keep {
                return false;
            }
            let Some((name, value)) = self.entries.pop_front() else {
                return false;
            };
            self.size -= size_of(&name, &value);
            self.evicted += 1;
        }
        true
    }

    fn insert(&mut self, name: Vec<u8>, value: Vec<u8>, keep: u64) -> bool {
        let size = size_of(&name, &value);
        if size > self.capacity || !self.make_room(size, keep) {
            return false;
        }
        self.size += size;
        self.entries.push_back((name, value));
        true
    }
}

/// The most entries a table of `capacity` has, by which section heads count.
const fn max_entries(capacity: usize) -> u64 {
    (capacity / 32) as u64
}

/// Why a field section gives no fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// The connection cannot go on.
    Connection(Error),
    /// The fields are larger than accepted, which only this message suffers from.
    TooLarge,
}

/// Decodes field sections.
#[derive(Debug)]
pub struct Decoder {
    table: Table,
    /// What we told the peer that the capacity may be.
    max_capacity: usize,
    max_blocked: usize,
    max_fields: usize,
    /// Streams with sections that wait for entries.
    blocked: BTreeSet<u64>,
    /// An instruction of which there is more to come.
    partial: Vec<u8>,
    /// How many insertions the peer knows that we have.
    confirmed: u64,
    output: Vec<u8>,
}

impl Decoder {
    /// A decoder that allows a dynamic table of `max_capacity` bytes and `max_blocked` streams
    /// that wait for it, and takes sections of at most `max_fields` bytes, decoded.
    #[must_use]
    pub fn new(max_capacity: usize, max_blocked: usize, max_fields: usize) -> Self {
        Self {
            table: Table::default(),
            max_capacity,
            max_blocked,
            max_fields,
            blocked: BTreeSet::new(),
            partial: Vec::new(),
            confirmed: 0,
            output: Vec::new(),
        }
    }

    /// What to send on our decoder stream.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// Take what came on the peer's encoder stream.
    ///
    /// # Errors
    ///
    /// * If an instruction is malformed or impossible
    pub fn receive(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let mut input = std::mem::take(&mut self.partial);
        input.extend_from_slice(bytes);
        let mut rest = &input[..];
        while !rest.is_empty() {
            let mut reader = Reader(rest);
            match self.instruction(&mut reader) {
                Ok(()) => rest = reader.0,
                Err(Fault::Short) => break,
                Err(Fault::Wrong(reason)) => return Err(Error::new(ENCODER_STREAM_ERROR, reason)),
            }
        }
        self.partial = rest.to_vec();
        let inserted = self.table.inserted();
        if inserted > self.confirmed {
            put_integer(inserted - self.confirmed, 6, 0, &mut self.output);
            self.confirmed = inserted;
        }
        Ok(())
    }

    fn instruction(&mut self, reader: &mut Reader<'_>) -> Result<(), Fault> {
        const NONE: Fault = Fault::Wrong("no such entry");
        let first = reader.first()?;
        let relative = |table: &Table, index: u64| {
            let number = table.inserted().checked_sub(index)?.checked_sub(1)?;
            table.get(number).cloned()
        };
        let (name, value) = if first & 0x80 != 0 {
            let index = reader.integer(6)?;
            let name = if first & 0x40 != 0 {
                static_entry(index).ok_or(NONE)?.0.as_bytes().to_vec()
            } else {
                relative(&self.table, index).ok_or(NONE)?.0
            };
            (name, reader.string(7)?)
        } else if first & 0x40 != 0 {
            (reader.string(5)?, reader.string(7)?)
        } else if first & 0x20 != 0 {
            let capacity = usize::try_from(reader.integer(5)?).unwrap_or(usize::MAX);
            if capacity > self.max_capacity {
                return Err(Fault::Wrong("the table's capacity is not allowed"));
            }
            self.table.capacity = capacity;
            self.table.make_room(0, u64::MAX);
            return Ok(());
        } else {
            relative(&self.table, reader.integer(5)?).ok_or(NONE)?
        };
        if !self.table.insert(name, value, u64::MAX) {
            return Err(Fault::Wrong("an entry is larger than the table"));
        }
        Ok(())
    }

    /// Decode a field section of `stream`. `None` if it has to wait until more was
    /// [received](Self::receive).
    ///
    /// # Errors
    ///
    /// * If it is malformed, or its fields are too large
    pub fn decode(
        &mut self,
        stream: u64,
        section: &[u8],
    ) -> Result<Option<Vec<Field>>, DecodeError> {
        let wrong = |fault| {
            DecodeError::Connection(Error::new(
                DECOMPRESSION_FAILED,
                match fault {
                    Fault::Short => "a field section ends early",
                    Fault::Wrong(reason) => reason,
                },
            ))
        };
        let mut reader = Reader(section);
        let required = self.required(&mut reader).map_err(wrong)?;
        if required > self.table.inserted() {
            self.blocked.insert(stream);
            if self.blocked.len() > self.max_blocked {
                return Err(wrong(Fault::Wrong("too many streams wait")));
            }
            return Ok(None);
        }
        self.blocked.remove(&stream);
        let fields = self.fields(&mut reader, required).map_err(wrong)?;
        if required > 0 {
            put_integer(stream, 7, 0x80, &mut self.output);
            self.confirmed = self.confirmed.max(required);
        }
        fields.map(Some).ok_or(DecodeError::TooLarge)
    }

    /// How many insertions a section requires (section 4.5.1.1).
    fn required(&self, reader: &mut Reader<'_>) -> Result<u64, Fault> {
        const WRONG: Fault = Fault::Wrong("an impossible insert count");
        let encoded = reader.integer(8)?;
        if encoded == 0 {
            return Ok(0);
        }
        let max = max_entries(self.max_capacity);
        let full = 2 * max;
        if encoded > full {
            return Err(WRONG);
        }
        let highest = self.table.inserted() + max;
        let required = highest / full * full + encoded - 1;
        let required = if required > highest {
            required.checked_sub(full).ok_or(WRONG)?
        } else {
            required
        };
        if required == 0 {
            Err(WRONG)
        } else {
            Ok(required)
        }
    }

    /// The fields of a section, or `None` if they are too large.
    fn fields(&self, reader: &mut Reader<'_>, required: u64) -> Result<Option<Vec<Field>>, Fault> {
        const NONE: Fault = Fault::Wrong("no such entry");
        let is_below = reader.first()? & 0x80 != 0;
        let delta = reader.integer(7)?;
        let base = if is_below {
            required.checked_sub(delta).and_then(|x| x.checked_sub(1))
        } else {
            required.checked_add(delta)
        };
        let base = base.ok_or(Fault::Wrong("an impossible base"))?;
        let entry = |number: Option<u64>| {
            let number = number.filter(|number| *number < required).ok_or(NONE)?;
            self.table.get(number).ok_or(NONE)
        };
        let before = |index: u64| base.checked_sub(index)?.checked_sub(1);
        let mut fields = Vec::new();
        let mut size = 0;
        while let Ok(first) = reader.first() {
            let field = if first & 0x80 != 0 {
                let index = reader.integer(6)?;
                if first & 0x40 != 0 {
                    let (name, value) = static_entry(index).ok_or(NONE)?;
                    Field::new(*name, *value)
                } else {
                    let (name, value) = entry(before(index))?;
                    Field::new(name.clone(), value.clone())
                }
            } else if first & 0x40 != 0 {
                let index = reader.integer(4)?;
                let name = if first & 0x10 != 0 {
                    static_entry(index).ok_or(NONE)?.0.as_bytes().to_vec()
                } else {
                    entry(before(index))?.0.clone()
                };
                literal(name, reader.string(7)?, first & 0x20 != 0)
            } else if first & 0x20 != 0 {
                let name = reader.string(3)?;
                literal(name, reader.string(7)?, first & 0x10 != 0)
            } else if first & 0x10 != 0 {
                let (name, value) = entry(base.checked_add(reader.integer(4)?))?;
                Field::new(name.clone(), value.clone())
            } else {
                let name = entry(base.checked_add(reader.integer(3)?))?.0.clone();
                literal(name, reader.string(7)?, first & 0x08 != 0)
            };
            size += field.size();
            if size > self.max_fields {
                return Ok(None);
            }
            fields.push(field);
        }
        Ok(Some(fields))
    }

    /// A stream ends without all its sections having been decoded.
    pub fn cancel(&mut self, stream: u64) {
        self.blocked.remove(&stream);
        if self.max_capacity > 0 {
            put_integer(stream, 6, 0x40, &mut self.output);
        }
    }
}

fn static_entry(index: u64) -> Option<&'static (&'static str, &'static str)> {
    STATIC_TABLE.get(usize::try_from(index).ok()?)
}

const fn literal(name: Vec<u8>, value: Vec<u8>, sensitive: bool) -> Field {
    Field {
        name,
        value,
        sensitive,
    }
}

/// What a section that the peer did not confirm refers to.
#[derive(Debug, Clone, Copy)]
struct Sent {
    /// The oldest entry.
    oldest: u64,
    required: u64,
}

/// Encodes field sections.
#[derive(Debug)]
pub struct Encoder {
    table: Table,
    /// The most we use of what the peer allows.
    preferred: usize,
    /// The capacity that the peer allows, by which heads count.
    max_capacity: usize,
    /// How many insertions the peer has.
    confirmed: u64,
    sent: BTreeMap<u64, VecDeque<Sent>>,
    partial: Vec<u8>,
    output: Vec<u8>,
}

impl Encoder {
    /// An encoder that uses a dynamic table of up to `preferred` bytes once the peer
    /// [allows](Self::allow) one.
    #[must_use]
    pub fn new(preferred: usize) -> Self {
        Self {
            table: Table::default(),
            preferred,
            max_capacity: 0,
            confirmed: 0,
            sent: BTreeMap::new(),
            partial: Vec::new(),
            output: Vec::new(),
        }
    }

    /// The peer allows a table of `max_capacity` bytes. (It says so once.)
    pub fn allow(&mut self, max_capacity: usize) {
        self.max_capacity = max_capacity;
        self.table.capacity = max_capacity.min(self.preferred);
        if self.table.capacity > 0 {
            put_integer(self.table.capacity as u64, 5, 0x20, &mut self.output);
        }
    }

    /// What to send on our encoder stream.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// Append the field section for `fields`, which goes to `stream`.
    pub fn encode(&mut self, stream: u64, fields: &[Field], out: &mut Vec<u8>) {
        let mut lines = Vec::new();
        let mut used: Option<(u64, u64)> = None;
        let mut new = Vec::new();
        // All that is referred to is confirmed, so indexes count back from there.
        let base = self.confirmed;
        for field in fields {
            let found = find_static(field);
            if let Some((index, true)) = found
                && !field.sensitive
            {
                put_integer(index, 6, 0xc0, &mut lines);
                continue;
            }
            let (whole, name) = self.find(field);
            if let Some(number) = whole.filter(|_| !field.sensitive) {
                if number < base {
                    put_integer(base - number - 1, 6, 0x80, &mut lines);
                    used = Some(widen(used, number));
                    continue;
                }
            } else if !field.sensitive && should_insert(field) {
                new.push(field);
            }
            let never = if field.sensitive { 0x20 } else { 0 };
            if let Some((index, _)) = found {
                put_integer(index, 4, 0x50 | never, &mut lines);
            } else if let Some(number) = name {
                put_integer(base - number - 1, 4, 0x40 | never, &mut lines);
                used = Some(widen(used, number));
            } else {
                put_string(&field.name, 3, 0x20 | never >> 1, &mut lines);
            }
            put_string(&field.value, 7, 0, &mut lines);
        }
        if let Some((oldest, newest)) = used {
            let required = newest + 1;
            let encoded = required % (2 * max_entries(self.max_capacity)) + 1;
            put_integer(encoded, 8, 0, out);
            put_integer(base - required, 7, 0, out);
            self.sent
                .entry(stream)
                .or_default()
                .push_back(Sent { oldest, required });
        } else {
            out.extend_from_slice(&[0, 0]);
        }
        out.append(&mut lines);
        for field in new {
            self.insert(field);
        }
    }

    /// The entry that is `field` (perhaps not confirmed), and a confirmed one of its name.
    fn find(&self, field: &Field) -> (Option<u64>, Option<u64>) {
        let mut same_name = None;
        for (number, (name, value)) in (self.table.evicted..).zip(&self.table.entries) {
            if *name == field.name {
                if *value == field.value {
                    return (Some(number), None);
                }
                if number < self.confirmed {
                    same_name = Some(number);
                }
            }
        }
        (None, same_name)
    }

    /// Insert `field` for later sections, if there is room.
    fn insert(&mut self, field: &Field) {
        let oldest = self.sent.values().flatten().map(|sent| sent.oldest).min();
        let keep = oldest.map_or(self.confirmed, |oldest| oldest.min(self.confirmed));
        let (name, value) = (field.name.clone(), field.value.clone());
        if !self.table.insert(name, value, keep) {
            return;
        }
        // (A name in the dynamic table might have just been evicted.)
        if let Some((index, _)) = find_static(field) {
            put_integer(index, 6, 0xc0, &mut self.output);
        } else {
            put_string(&field.name, 5, 0x40, &mut self.output);
        }
        put_string(&field.value, 7, 0, &mut self.output);
    }

    /// Take what came on the peer's decoder stream.
    ///
    /// # Errors
    ///
    /// * If an instruction is malformed or confirms what was never sent
    pub fn receive(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let mut input = std::mem::take(&mut self.partial);
        input.extend_from_slice(bytes);
        let mut rest = &input[..];
        while !rest.is_empty() {
            let mut reader = Reader(rest);
            match self.instruction(&mut reader) {
                Ok(()) => rest = reader.0,
                Err(Fault::Short) => break,
                Err(Fault::Wrong(reason)) => return Err(Error::new(DECODER_STREAM_ERROR, reason)),
            }
        }
        self.partial = rest.to_vec();
        Ok(())
    }

    fn instruction(&mut self, reader: &mut Reader<'_>) -> Result<(), Fault> {
        let first = reader.first()?;
        if first & 0x80 != 0 {
            let stream = reader.integer(7)?;
            let sent = self.sent.get_mut(&stream).and_then(VecDeque::pop_front);
            let sent = sent.ok_or(Fault::Wrong("confirms a section never sent"))?;
            self.confirmed = self.confirmed.max(sent.required);
            self.sent.retain(|_, sent| !sent.is_empty());
        } else if first & 0x40 != 0 {
            self.sent.remove(&reader.integer(6)?);
        } else {
            let count = reader.integer(6)?;
            let confirmed = self.confirmed.saturating_add(count);
            if count == 0 || confirmed > self.table.inserted() {
                return Err(Fault::Wrong("confirms insertions never made"));
            }
            self.confirmed = confirmed;
        }
        Ok(())
    }
}

fn widen(range: Option<(u64, u64)>, number: u64) -> (u64, u64) {
    range.map_or((number, number), |(oldest, newest)| {
        (oldest.min(number), newest.max(number))
    })
}

/// The index of an entry of the field's name, and whether it also has its value.
fn find_static(field: &Field) -> Option<(u64, bool)> {
    let mut same_name = None;
    for (index, (name, value)) in (0..).zip(&STATIC_TABLE) {
        if name.as_bytes() == field.name {
            if value.as_bytes() == field.value {
                return Some((index, true));
            }
            same_name.get_or_insert((index, false));
        }
    }
    same_name
}

/// Whether a field is likely to come again as it is.
const fn should_insert(field: &Field) -> bool {
    !matches!(
        field.name.as_slice(),
        b":path"
            | b"age"
            | b"content-length"
            | b"date"
            | b"etag"
            | b"if-modified-since"
            | b"if-none-match"
            | b"last-modified"
            | b"location"
            | b"range"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        let text: String = text.split_whitespace().collect();
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    fn fields(all: &[(&str, &str)]) -> Vec<Field> {
        (all.iter())
            .map(|(name, value)| Field::new(*name, *value))
            .collect()
    }

    /// The examples of RFC 9204 appendix B, in order.
    #[test]
    fn the_examples_of_the_standard() {
        let mut decoder = Decoder::new(220, 1, 1000);
        // B.1
        let section = hex("0000 510b 2f69 6e64 6578 2e68 746d 6c");
        let expected = fields(&[(":path", "/index.html")]);
        assert_eq!(decoder.decode(0, &section), Ok(Some(expected)));
        assert_eq!(decoder.take_output(), []);
        // B.2, the section before what it refers to.
        let section = hex("0381 10 11");
        assert_eq!(decoder.decode(4, &section), Ok(None));
        let inserts = hex("3fbd01 c00f 7777 772e 6578 616d 706c 652e 636f 6d
             c10c 2f73 616d 706c 652f 7061 7468");
        for byte in inserts {
            decoder.receive(&[byte]).unwrap();
        }
        assert_eq!(decoder.table.size, 106);
        assert_eq!(decoder.take_output(), [1, 1]);
        let expected = fields(&[(":authority", "www.example.com"), (":path", "/sample/path")]);
        assert_eq!(decoder.decode(4, &section), Ok(Some(expected)));
        assert_eq!(decoder.take_output(), [0x84]);
        // B.3
        decoder
            .receive(&hex(
                "4a63 7573 746f 6d2d 6b65 790c 6375 7374 6f6d 2d76 616c 7565",
            ))
            .unwrap();
        assert_eq!(decoder.table.size, 160);
        assert_eq!(decoder.take_output(), [1]);
        // B.4
        let section = hex("0500 80 c1 81");
        assert_eq!(decoder.decode(8, &section), Ok(None));
        decoder.receive(&[2]).unwrap();
        assert_eq!(decoder.table.size, 217);
        decoder.take_output();
        let expected = fields(&[
            (":authority", "www.example.com"),
            (":path", "/"),
            ("custom-key", "custom-value"),
        ]);
        assert_eq!(decoder.decode(8, &section), Ok(Some(expected)));
        decoder.take_output();
        decoder.cancel(8);
        assert_eq!(decoder.take_output(), [0x48]);
        // B.5
        decoder
            .receive(&hex("810d 6375 7374 6f6d 2d76 616c 7565 32"))
            .unwrap();
        assert_eq!(decoder.table.size, 215);
        assert_eq!(decoder.table.evicted, 1);
        let last = (b"custom-key".to_vec(), b"custom-value2".to_vec());
        assert_eq!(decoder.table.get(4), Some(&last));
    }

    /// Sections of an encoder come back, whatever arrives when and whatever the table's size.
    #[test]
    fn sections_come_back() {
        for capacity in [0, 40, 100, 300, 4096] {
            let mut encoder = Encoder::new(4096);
            let mut decoder = Decoder::new(capacity, 0, 100_000);
            encoder.allow(capacity);
            let mut seed = 1_u32;
            let mut random = |below: u32| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (seed >> 16) % below
            };
            let (mut to_decoder, mut to_encoder) = (Vec::new(), Vec::new());
            let mut waiting = VecDeque::new();
            let mut sizes = Vec::new();
            for stream in 0..2000_u64 {
                let sent: Vec<_> = (0..random(8))
                    .map(|_| Field {
                        name: format!("name-{}", random(6)).into_bytes(),
                        value: format!("value-{}", random(5)).into_bytes(),
                        sensitive: random(10) == 0,
                    })
                    .chain(fields(&[(":method", "GET"), (":authority", "example.com")]))
                    .collect();
                let mut section = Vec::new();
                encoder.encode(stream * 4, &sent, &mut section);
                sizes.push(section.len());
                waiting.push_back((stream * 4, sent, section));
                to_decoder.append(&mut encoder.take_output());
                if random(3) == 0 {
                    let count = random(20).min(to_decoder.len().try_into().unwrap());
                    let bytes: Vec<_> = to_decoder.drain(..count as usize).collect();
                    decoder.receive(&bytes).unwrap();
                }
                while random(3) > 0
                    && let Some((stream, sent, section)) = waiting.pop_front()
                {
                    // (None is allowed to wait, so this fails if one refers to what is not
                    // confirmed.)
                    if random(20) == 0 {
                        decoder.cancel(stream);
                    } else {
                        assert_eq!(decoder.decode(stream, &section), Ok(Some(sent)));
                    }
                }
                to_encoder.append(&mut decoder.take_output());
                if random(3) == 0 {
                    encoder.receive(&std::mem::take(&mut to_encoder)).unwrap();
                }
                assert!(encoder.table.size <= capacity);
            }
            let late: usize = sizes[1000..].iter().sum();
            let early: usize = sizes[..5].iter().sum::<usize>() * 200;
            assert_eq!(
                late < early / 2,
                capacity == 4096,
                "{late} {early} {capacity}"
            );
        }
    }

    #[test]
    fn what_is_wrong_is_refused() {
        for (instructions, capacity) in [
            ("3fbe01", 220),
            // An entry without a capacity, and those of entries there are not.
            ("4163 0163", 220),
            ("00", 220),
            ("80 01 63", 220),
            ("ff 24 01 63", 220),
            ("3fff ffff ffff ffff ffff ff01", 220),
        ] {
            let error = Decoder::new(capacity, 1, 1000).receive(&hex(instructions));
            assert_eq!(
                error.unwrap_err().code,
                ENCODER_STREAM_ERROR,
                "{instructions}"
            );
        }
        for section in [
            "",
            "00",
            "0000 80",
            "0000 ff 24",
            "0000 51",
            "0f00",
            "0180",
            "0000 10",
        ] {
            let result = Decoder::new(220, 1, 1000).decode(0, &hex(section));
            let Err(DecodeError::Connection(error)) = result else {
                panic!("{section}: {result:?}");
            };
            assert_eq!(error.code, DECOMPRESSION_FAILED);
        }
        let mut decoder = Decoder::new(220, 1, 100);
        let large = hex("0000 d1 d1 d1");
        assert_eq!(decoder.decode(0, &large), Err(DecodeError::TooLarge));
        assert_eq!(decoder.decode(0, &hex("0200")), Ok(None));
        assert!(decoder.decode(4, &hex("0200")).is_err(), "one may wait");
        for instructions in ["80", "00", "01"] {
            let error = Encoder::new(100).receive(&hex(instructions)).unwrap_err();
            assert_eq!(error.code, DECODER_STREAM_ERROR);
        }
    }
}
