//! Where entries live: the [`Storage`] trait and an in-memory LRU implementation.

use std::collections::BTreeMap;

use crate::policy::Entry;

/// Storage for cache entries, keyed by URL. One URL may hold several entries (variants
/// selected by `Vary`).
pub trait Storage {
    /// Every entry stored for `url`.
    fn get(&mut self, url: &str) -> Vec<Entry>;

    /// Store `entry`, replacing any entry for the same URL with the same `Vary`
    /// selecting fields.
    fn put(&mut self, entry: Entry);

    /// Remove every entry for `url`.
    fn remove(&mut self, url: &str);

    /// Remove everything.
    fn clear(&mut self);
}

/// An in-memory [`Storage`] bounded by total size, evicting least recently used URLs.
#[derive(Debug, Clone)]
pub struct MemoryStorage {
    entries: BTreeMap<String, (Vec<Entry>, u64)>,
    max_bytes: usize,
    bytes: usize,
    clock: u64,
}

fn entry_size(entry: &Entry) -> usize {
    entry.url.len()
        + entry.body.len()
        + entry
            .headers
            .iter()
            .map(|(name, value)| name.len() + value.len() + 4)
            .sum::<usize>()
        + entry
            .vary
            .iter()
            .map(|(name, value)| name.len() + value.as_ref().map_or(0, String::len))
            .sum::<usize>()
        + 64
}

impl MemoryStorage {
    /// A storage holding at most `max_bytes` (bodies, fields and bookkeeping).
    #[must_use]
    pub const fn new(max_bytes: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            max_bytes,
            bytes: 0,
            clock: 0,
        }
    }

    /// The bytes in use.
    #[must_use]
    pub const fn size(&self) -> usize {
        self.bytes
    }

    /// The number of URLs stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every entry stored for `url`, without a note that they were used.
    #[cfg(feature = "disk")]
    pub(crate) fn peek(&self, url: &str) -> &[Entry] {
        self.entries.get(url).map_or(&[], |(entries, _)| entries)
    }

    fn evict(&mut self) {
        while self.bytes > self.max_bytes {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(url, _)| url.clone())
            else {
                break;
            };
            self.remove(&oldest);
        }
    }
}

impl Storage for MemoryStorage {
    fn get(&mut self, url: &str) -> Vec<Entry> {
        self.clock += 1;
        let clock = self.clock;
        self.entries.get_mut(url).map_or_default(|(entries, used)| {
            *used = clock;
            entries.clone()
        })
    }

    fn put(&mut self, entry: Entry) {
        let size = entry_size(&entry);
        // The older one goes even if there is no room for this one: it is out of date.
        if let Some((entries, _)) = self.entries.get_mut(&entry.url)
            && let Some(index) = entries.iter().position(|e| e.vary == entry.vary)
        {
            self.bytes -= entry_size(&entries.remove(index));
            if entries.is_empty() {
                self.entries.remove(&entry.url);
            }
        }
        if size > self.max_bytes {
            return;
        }
        self.clock += 1;
        let clock = self.clock;
        let (entries, used) = self
            .entries
            .entry(entry.url.clone())
            .or_insert_with(|| (Vec::new(), clock));
        *used = clock;
        entries.push(entry);
        self.bytes += size;
        self.evict();
    }

    fn remove(&mut self, url: &str) {
        if let Some((entries, _)) = self.entries.remove(url) {
            self.bytes -= entries.iter().map(entry_size).sum::<usize>();
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}
