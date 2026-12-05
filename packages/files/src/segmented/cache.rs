//! The encoded tracks segments are cut from, kept in memory.
//!
//! A track is encoded once per bitrate, the first time a manifest or segment
//! of it is asked for; requests that arrive while it encodes wait for that
//! encode rather than starting their own. Encoded tracks are evicted least
//! recently used first once they take more than the cache's byte budget. An
//! encode that fails is not kept, so the next request tries again.

use std::{
    collections::BTreeMap,
    future::Future,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use switchy_async::sync::OnceCell;

use super::{SegmentedError, adts::AacTrack};

/// The default byte budget of the cache.
pub const DEFAULT_BUDGET: u64 = 256 * 1024 * 1024;

struct Entry {
    track: Arc<OnceCell<Arc<AacTrack>>>,
    last_used: u64,
}

/// Encoded tracks by key (the track and its bitrate).
pub struct EncodedTracks {
    entries: Mutex<BTreeMap<String, Entry>>,
    budget: u64,
    clock: AtomicU64,
    encodes: AtomicU64,
}

static GLOBAL: LazyLock<Arc<EncodedTracks>> =
    LazyLock::new(|| Arc::new(EncodedTracks::new(DEFAULT_BUDGET)));

impl EncodedTracks {
    /// A cache that keeps its encoded tracks within `budget` bytes.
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

    /// How many encodes were started.
    #[must_use]
    pub fn encodes(&self) -> u64 {
        self.encodes.load(Ordering::Relaxed)
    }

    /// The track cached under `key`, or the one `encode` produces, which is
    /// then cached.
    ///
    /// # Errors
    ///
    /// * If `encode` fails
    pub async fn get_or_encode<F, Fut>(
        &self,
        key: &str,
        encode: F,
    ) -> Result<Arc<AacTrack>, SegmentedError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<AacTrack, SegmentedError>>,
    {
        let cell = {
            let now = self.clock.fetch_add(1, Ordering::Relaxed);
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = entries.entry(key.to_string()).or_insert_with(|| Entry {
                track: Arc::new(OnceCell::new()),
                last_used: now,
            });
            entry.last_used = now;
            let cell = Arc::clone(&entry.track);
            drop(entries);
            cell
        };
        let mut encoded = false;
        let result = cell
            .get_or_try_init(|| {
                encoded = true;
                self.encodes.fetch_add(1, Ordering::Relaxed);
                async move { encode().await.map(Arc::new) }
            })
            .await;
        let track = match result {
            Ok(track) => Arc::clone(track),
            Err(error) => {
                self.forget_failed(key, &cell);
                return Err(error);
            }
        };
        if encoded {
            self.evict(key);
        }
        Ok(track)
    }

    /// Drops the entry of `key` if it is still `cell` and nothing filled it,
    /// so tracks that fail to encode don't pile up as empty entries.
    fn forget_failed(&self, key: &str, cell: &Arc<OnceCell<Arc<AacTrack>>>) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if entries
            .get(key)
            .is_some_and(|entry| Arc::ptr_eq(&entry.track, cell) && entry.track.get().is_none())
        {
            entries.remove(key);
        }
    }

    /// Evicts encoded tracks other than `keep`, least recently used first,
    /// until the cache is within its budget.
    // Eviction holds the map's lock throughout, so nothing is added while it decides.
    #[allow(clippy::significant_drop_tightening)]
    fn evict(&self, keep: &str) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let size = |entry: &Entry| entry.track.get().map_or(0, |track| track.memory_size());
        let mut total: u64 = entries.values().map(size).sum();
        while total > self.budget {
            let Some((key, bytes)) = entries
                .iter()
                .filter(|(key, entry)| *key != keep && entry.track.get().is_some())
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, entry)| (key.clone(), size(entry)))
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
    use bytes::Bytes;
    use pretty_assertions::assert_eq;

    use super::*;

    /// A track of `count` small frames.
    fn track(count: usize) -> AacTrack {
        let frame = [0xFF, 0xF1, (1 << 6) | (4 << 2), 2 << 6, 1, 0x1F, 0xFC, 0];
        AacTrack::from_adts(Bytes::from(frame.repeat(count))).unwrap()
    }

    #[test_log::test(switchy_async::test)]
    async fn encodes_a_track_once() {
        let cache = EncodedTracks::new(u64::MAX);

        let first = cache
            .get_or_encode("a", || async { Ok(track(2)) })
            .await
            .unwrap();
        let second = cache
            .get_or_encode("a", || async { panic!("encoded twice") })
            .await
            .unwrap();

        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.encodes(), 1);
    }

    #[test_log::test(switchy_async::test)]
    async fn does_not_keep_a_failed_encode() {
        let cache = EncodedTracks::new(u64::MAX);

        let failed = cache
            .get_or_encode("a", || async { Err(SegmentedError::NotFound) })
            .await;
        assert!(failed.is_err());
        assert!(cache.is_empty());

        let retried = cache.get_or_encode("a", || async { Ok(track(1)) }).await;

        assert!(retried.is_ok());
        assert_eq!(cache.encodes(), 2);
    }

    #[test_log::test(switchy_async::test)]
    async fn evicts_the_least_recently_used_track_over_budget() {
        let size = track(10).memory_size();
        let cache = EncodedTracks::new(size * 2);

        for key in ["a", "b"] {
            cache
                .get_or_encode(key, || async { Ok(track(10)) })
                .await
                .unwrap();
        }
        // "a" is used again, so "b" is the least recently used
        cache
            .get_or_encode("a", || async { Ok(track(10)) })
            .await
            .unwrap();
        cache
            .get_or_encode("c", || async { Ok(track(10)) })
            .await
            .unwrap();

        assert_eq!(cache.len(), 2);
        assert_eq!(cache.encodes(), 3);
        cache
            .get_or_encode("a", || async { Ok(track(10)) })
            .await
            .unwrap();
        assert_eq!(cache.encodes(), 3);
    }
}
