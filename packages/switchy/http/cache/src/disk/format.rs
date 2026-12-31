//! What is in a file: a mark, a sum of the rest, the URL and its entries. Numbers are little
//! endian, and texts have their length before them.

use std::time::{Duration, SystemTime};

use switchy_http_wire::Headers;

use crate::policy::Entry;

/// (The last digit is the version.)
const MARK: &[u8; 8] = b"swhttpc1";
const HEAD: usize = MARK.len() + 8;

/// A 64-bit sum of `bytes`, to notice damage and to spread names with. It is not made to
/// withstand somebody who looks for two that are the same.
fn sum(bytes: &[u8], seed: u64) -> u64 {
    const FACTOR: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut state = seed ^ (bytes.len() as u64).wrapping_mul(FACTOR);
    let mut add = |word: [u8; 8]| {
        state = (state ^ u64::from_le_bytes(word)).wrapping_mul(FACTOR);
        state ^= state >> 29;
    };
    let (words, rest) = bytes.as_chunks::<8>();
    for word in words {
        add(*word);
    }
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    add(last);
    add(seed.to_le_bytes());
    state
}

/// The name of the file of `url`.
pub fn name_of(url: &str) -> String {
    let (a, b) = (sum(url.as_bytes(), 1), sum(url.as_bytes(), 2));
    format!("{a:016x}{b:016x}")
}

/// About what [`encode`] gives.
pub fn size_of(entries: &[&Entry]) -> usize {
    let fields = |entry: &Entry| -> usize {
        let headers = entry.headers.iter().map(|(n, v)| n.len() + v.len() + 8);
        let vary =
            (entry.vary.iter()).map(|(n, v)| n.len() + v.as_ref().map_or(0, String::len) + 9);
        headers.sum::<usize>() + vary.sum::<usize>()
    };
    let url = entries.first().map_or(0, |entry| entry.url.len());
    let entries = entries.iter().map(|e| e.body.len() + fields(e) + 64);
    HEAD + url + 8 + entries.sum::<usize>()
}

struct Out(Vec<u8>);

impl Out {
    fn number(&mut self, number: usize) {
        self.0.extend_from_slice(&(number as u64).to_le_bytes());
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.number(bytes.len());
        self.0.extend_from_slice(bytes);
    }

    fn time(&mut self, time: SystemTime) {
        // (None is before 1970.)
        let since = (time.duration_since(SystemTime::UNIX_EPOCH)).unwrap_or_default();
        self.0.extend_from_slice(&since.as_secs().to_le_bytes());
        self.0
            .extend_from_slice(&since.subsec_nanos().to_le_bytes());
    }
}

/// The file of `url` with `entries`, which are all of it.
pub fn encode(url: &str, entries: &[&Entry]) -> Vec<u8> {
    let mut out = Out(Vec::with_capacity(size_of(entries)));
    out.0.extend_from_slice(MARK);
    out.0.extend_from_slice(&[0; 8]);
    out.bytes(url.as_bytes());
    out.number(entries.len());
    for entry in entries {
        out.number(usize::from(entry.status));
        out.time(entry.request_time);
        out.time(entry.response_time);
        out.number(entry.headers.iter().count());
        for (name, value) in entry.headers.iter() {
            out.bytes(name.as_bytes());
            out.bytes(value);
        }
        out.number(entry.vary.len());
        for (name, value) in &entry.vary {
            out.bytes(name.as_bytes());
            out.0.push(u8::from(value.is_some()));
            out.bytes(value.as_deref().unwrap_or_default().as_bytes());
        }
        out.bytes(&entry.body);
    }
    let sum = sum(&out.0[HEAD..], 0);
    out.0[MARK.len()..HEAD].copy_from_slice(&sum.to_le_bytes());
    out.0
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn number(&mut self) -> Option<usize> {
        usize::try_from(u64::from_le_bytes(self.array()?)).ok()
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let count = self.number()?;
        self.take(count)
    }

    fn text(&mut self) -> Option<&'a str> {
        std::str::from_utf8(self.bytes()?).ok()
    }

    fn time(&mut self) -> Option<SystemTime> {
        let seconds = u64::from_le_bytes(self.array()?);
        let nanos = u32::from_le_bytes(self.array()?);
        let since = Duration::from_secs(seconds).checked_add(Duration::from_nanos(nanos.into()))?;
        SystemTime::UNIX_EPOCH.checked_add(since)
    }
}

/// The entries in `file`, if it is a whole one of `url`.
pub fn decode(file: &[u8], url: &str) -> Option<Vec<Entry>> {
    let mut from = In(file);
    if from.take(MARK.len())? != MARK || u64::from_le_bytes(from.array()?) != sum(from.0, 0) {
        return None;
    }
    if from.bytes()? != url.as_bytes() {
        return None;
    }
    let mut entries = Vec::new();
    for _ in 0..from.number()? {
        let status = u16::try_from(from.number()?).ok()?;
        let request_time = from.time()?;
        let response_time = from.time()?;
        let mut headers = Headers::new();
        for _ in 0..from.number()? {
            let name = from.text()?;
            headers.append(name, from.bytes()?).ok()?;
        }
        let mut vary = Vec::new();
        for _ in 0..from.number()? {
            let name = from.text()?.to_owned();
            let is_there = from.array::<1>()? == [1];
            let value = from.text()?;
            vary.push((name, is_there.then(|| value.to_owned())));
        }
        entries.push(Entry {
            url: url.to_owned(),
            status,
            headers,
            body: from.bytes()?.to_vec(),
            vary,
            request_time,
            response_time,
        });
    }
    from.0.is_empty().then_some(entries)
}
