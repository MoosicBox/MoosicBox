//! The encodings segments are cut from, kept in memory.
//!
//! A track is encoded once per bitrate: the first request for it starts an
//! [`Encoding`], and every request after shares it, while it encodes and
//! after. Encodings that finished are evicted least recently used first once
//! they take more than the cache's byte budget. An encoding that couldn't
//! start (its source couldn't be read) is replaced by the next request for it,
//! so that request tries again.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use super::encoding::Encoding;

/// The default byte budget of the cache.
pub const DEFAULT_BUDGET: u64 = 256 * 1024 * 1024;

struct Entry {
    encoding: Arc<Encoding>,
    last_used: u64,
}

/// Encodings by key (the track and its bitrate).
pub struct EncodedTracks {
    entries: Mutex<BTreeMap<String, Entry>>,
    budget: u64,
    clock: AtomicU64,
    encodes: AtomicU64,
}

static GLOBAL: LazyLock<Arc<EncodedTracks>> =
    LazyLock::new(|| Arc::new(EncodedTracks::new(DEFAULT_BUDGET)));

impl EncodedTracks {
    /// A cache that keeps its finished encodings within `budget` bytes.
    #[must_use]
    pub const fn new(budget: u64) -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
            budget,
            clock: AtomicU64::new(0),
            encodes: AtomicU64::new(0),
        }
    }

    /// The server's cache.
    #[must_use]
    pub fn global() -> Arc<Self> {
        Arc::clone(&GLOBAL)
    }

    /// How many encodings were started.
    #[must_use]
    pub fn encodes(&self) -> u64 {
        self.encodes.load(Ordering::Relaxed)
    }

    /// The encoding cached under `key`, or the one `start` starts, which is
    /// then cached.
    pub fn get_or_start(&self, key: &str, start: impl FnOnce() -> Arc<Encoding>) -> Arc<Encoding> {
        let now = self.clock.fetch_add(1, Ordering::Relaxed);
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = entries.get_mut(key)
            && !entry.encoding.failed()
        {
            entry.last_used = now;
            return Arc::clone(&entry.encoding);
        }
        let encoding = start();
        self.encodes.fetch_add(1, Ordering::Relaxed);
        entries.insert(
            key.to_string(),
            Entry {
                encoding: Arc::clone(&encoding),
                last_used: now,
            },
        );
        Self::evict(&mut entries, self.budget, key);
        drop(entries);
        encoding
    }

    /// Evicts finished encodings other than `keep`, least recently used first,
    /// until the cache is within `budget`.
    fn evict(entries: &mut BTreeMap<String, Entry>, budget: u64, keep: &str) {
        entries.retain(|key, entry| key == keep || !entry.encoding.failed());
        let mut total: u64 = entries
            .values()
            .map(|entry| entry.encoding.memory_size())
            .sum();
        while total > budget {
            let Some((key, bytes)) = entries
                .iter()
                .filter(|(key, entry)| *key != keep && !entry.encoding.is_encoding())
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, entry)| (key.clone(), entry.encoding.memory_size()))
            else {
                break;
            };
            entries.remove(&key);
            total -= bytes;
        }
    }

    /// How many tracks are cached or being encoded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether nothing is cached or being encoded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
    use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality, TrackApiSource};
    use pretty_assertions::assert_eq;

    use super::*;

    #[test_log::test(switchy_async::test(real_fs))]
    async fn shares_an_encoding_and_replaces_one_that_failed() {
        let cache = EncodedTracks::new(u64::MAX);
        let source = MediaStreamSource::LocalFilePath {
            path: "/no/such/track.flac".to_string(),
            format: StreamFormat::from_audio_format(AudioFormat::Flac)
                .unwrap_or_else(StreamFormat::unknown_audio),
            media: MediaRef::track(0, TrackApiSource::Api(ApiSource::library())),
        };
        let quality = PlaybackQuality::new(AudioFormat::Aac).with_bitrate(Some(128));
        let start = || Encoding::start(source.clone(), quality);

        let first = cache.get_or_start("a", start);
        let again = cache.get_or_start("a", || panic!("started twice"));
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(cache.encodes(), 1);

        // The track can't be read, so the next request tries again
        assert!(first.header().await.is_err());
        let retried = cache.get_or_start("a", start);

        assert!(!Arc::ptr_eq(&first, &retried));
        assert_eq!(cache.encodes(), 2);
        assert_eq!(cache.len(), 1);
    }
}
