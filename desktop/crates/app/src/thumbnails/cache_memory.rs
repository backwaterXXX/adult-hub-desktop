//! In-memory artwork cache, download/decode permits and counters.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use super::decode::{DecodedArtwork, artwork_to_image, memory_cache_key};
use super::fetch::MAX_CONCURRENT_IMAGE_DOWNLOADS;

const MEMORY_CACHE_LIMIT_BYTES: usize = 96 * 1024 * 1024;

const MEMORY_CACHE_LIMIT_BYTES_LOW_RAM: usize = 32 * 1024 * 1024;

pub(super) static LOW_RAM_MODE: AtomicBool = AtomicBool::new(false);

/// One cached image plus the `clock` generation it was last touched in.
struct MemoryEntry {
    image: slint::Image,
    bytes: usize,
    generation: u64,
}

/// Artwork image kept in this process so returning to a screen does not decode
/// the same file again. Slint images are bound to the UI thread, so this lives
/// in a thread-local and is only consulted from card builders on that thread.
struct MemoryImageCache {
    entries: HashMap<(String, u32), MemoryEntry>,
    /// Lazy LRU order: every access only appends `(key, generation)`; a queue
    /// entry whose generation no longer matches the map is stale and skipped
    /// for free on eviction, instead of scanning the queue to move keys.
    order: VecDeque<((String, u32), u64)>,
    /// Monotonically increasing access counter; larger means more recent.
    clock: u64,
    total_bytes: usize,
}

impl MemoryImageCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            clock: 0,
            total_bytes: 0,
        }
    }

    fn limit(&self) -> usize {
        if LOW_RAM_MODE.load(Ordering::Relaxed) {
            MEMORY_CACHE_LIMIT_BYTES_LOW_RAM
        } else {
            MEMORY_CACHE_LIMIT_BYTES
        }
    }

    /// Rebuilds the queue from the map (ascending generation), capping the
    /// growth the lazy appends cause. Amortised over the pushes that triggered
    /// it, compaction stays O(log n) per access.
    fn compact_order(&mut self) {
        let mut live: Vec<((String, u32), u64)> = self
            .entries
            .iter()
            .map(|(key, entry)| (key.clone(), entry.generation))
            .collect();
        live.sort_by_key(|(_, generation)| *generation);
        self.order = live.into_iter().collect();
    }

    fn compact_if_grown(&mut self) {
        if self.order.len() > 2 * self.entries.len() + 64 {
            self.compact_order();
        }
    }

    fn get(&mut self, key: &(String, u32)) -> Option<slint::Image> {
        let image = {
            let entry = self.entries.get_mut(key)?;
            self.clock += 1;
            entry.generation = self.clock;
            self.order.push_back((key.clone(), entry.generation));
            entry.image.clone()
        };
        self.compact_if_grown();
        Some(image)
    }

    fn insert(&mut self, key: (String, u32), image: slint::Image, bytes: usize) {
        if let Some(previous) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(previous.bytes);
        }
        self.clock += 1;
        let generation = self.clock;
        self.entries.insert(
            key.clone(),
            MemoryEntry {
                image,
                bytes,
                generation,
            },
        );
        self.order.push_back((key, generation));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.compact_if_grown();
        let limit = self.limit();
        while self.total_bytes > limit {
            let Some((evict_key, evict_generation)) = self.order.pop_front() else {
                break;
            };
            let is_current = self
                .entries
                .get(&evict_key)
                .is_some_and(|entry| entry.generation == evict_generation);
            if !is_current {
                // Superseded by a later access or insert; skipping costs
                // nothing because the live entry has a newer queue entry.
                continue;
            }
            if let Some(entry) = self.entries.remove(&evict_key) {
                self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
            }
        }
    }
}

thread_local! {
    static MEMORY_IMAGES: RefCell<MemoryImageCache> = RefCell::new(MemoryImageCache::new());
}

pub(crate) struct CountPermit {
    semaphore: &'static (Mutex<usize>, Condvar),
}

impl Drop for CountPermit {
    fn drop(&mut self) {
        let (active, available) = self.semaphore;
        if let Ok(mut count) = active.lock() {
            *count = count.saturating_sub(1);
            available.notify_one();
        }
    }
}

fn acquire_count_permit(
    semaphore: &'static (Mutex<usize>, Condvar),
    limit: usize,
) -> Option<CountPermit> {
    let (active, available) = semaphore;
    let mut count = active
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while *count >= limit.max(1) {
        count = available
            .wait(count)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    *count += 1;
    Some(CountPermit { semaphore })
}

static NETWORK_PERMITS: OnceLock<(Mutex<usize>, Condvar)> = OnceLock::new();

static DECODE_PERMITS: OnceLock<(Mutex<usize>, Condvar)> = OnceLock::new();

pub(super) static STAT_CACHE_HITS: AtomicUsize = AtomicUsize::new(0);

pub(super) static STAT_DOWNLOADS: AtomicUsize = AtomicUsize::new(0);

static STAT_DECODES: AtomicUsize = AtomicUsize::new(0);

static STAT_DECODE_MICROS: AtomicUsize = AtomicUsize::new(0);

/// Work performed by the artwork pipeline since the last call, for `--debug`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ArtworkStats {
    pub cache_hits: usize,
    pub downloads: usize,
    pub decodes: usize,
    pub decode_micros: usize,
}

/// Return the counters collected since the previous call.
pub fn take_artwork_stats() -> ArtworkStats {
    ArtworkStats {
        cache_hits: STAT_CACHE_HITS.swap(0, Ordering::Relaxed),
        downloads: STAT_DOWNLOADS.swap(0, Ordering::Relaxed),
        decodes: STAT_DECODES.swap(0, Ordering::Relaxed),
        decode_micros: STAT_DECODE_MICROS.swap(0, Ordering::Relaxed),
    }
}

pub(super) fn record_decode(started: std::time::Instant) {
    STAT_DECODES.fetch_add(1, Ordering::Relaxed);
    STAT_DECODE_MICROS.fetch_add(
        started.elapsed().as_micros().min(usize::MAX as u128) as usize,
        Ordering::Relaxed,
    );
}

pub(super) fn network_permit() -> Option<CountPermit> {
    acquire_count_permit(
        NETWORK_PERMITS.get_or_init(|| (Mutex::new(0), Condvar::new())),
        MAX_CONCURRENT_IMAGE_DOWNLOADS,
    )
}

fn decode_limit() -> usize {
    std::thread::available_parallelism()
        .map(|threads| threads.get())
        .unwrap_or(4)
        .clamp(2, 8)
}

pub(super) fn decode_permit() -> Option<CountPermit> {
    acquire_count_permit(
        DECODE_PERMITS.get_or_init(|| (Mutex::new(0), Condvar::new())),
        decode_limit(),
    )
}

#[cfg(test)]
pub(crate) fn acquire_network_permit_for_test() -> Option<CountPermit> {
    network_permit()
}

#[cfg(test)]
pub(crate) fn network_permit_limit_for_test() -> usize {
    MAX_CONCURRENT_IMAGE_DOWNLOADS
}

pub fn set_low_ram_mode(enabled: bool) {
    LOW_RAM_MODE.store(enabled, Ordering::Relaxed);
}

/// Return a previously decoded image for this URL, if it is still in memory.
pub fn cached_memory_image(url: &str, max_width: u32) -> Option<slint::Image> {
    if url.trim().is_empty() {
        return None;
    }
    let key = memory_cache_key(url, max_width);
    MEMORY_IMAGES.with(|cache| cache.borrow_mut().get(&key))
}

/// Build the UI image and remember it so the next screen build skips decoding.
pub fn remember_artwork_image(url: &str, max_width: u32, artwork: &DecodedArtwork) -> slint::Image {
    let image = artwork_to_image(artwork);
    if !url.trim().is_empty() {
        let key = memory_cache_key(url, max_width);
        MEMORY_IMAGES.with(|cache| {
            cache
                .borrow_mut()
                .insert(key, image.clone(), artwork.byte_len())
        });
    }
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> (String, u32) {
        (name.to_string(), 0)
    }

    #[test]
    fn lru_generation_queue_evicts_recency_order() {
        let mut cache = MemoryImageCache::new();
        // Byte counts are bookkeeping numbers, not allocations; half the limit
        // per entry makes every third insert cross the eviction threshold.
        let half = cache.limit() / 2;

        cache.insert(key("a"), slint::Image::default(), half);
        cache.insert(key("b"), slint::Image::default(), half);
        // a is the oldest entry and must be evicted first.
        cache.insert(key("c"), slint::Image::default(), half);
        assert!(cache.get(&key("a")).is_none(), "oldest entry evicted");
        assert!(cache.get(&key("b")).is_some());
        assert!(cache.get(&key("c")).is_some());

        // Refreshing b's recency must save it: c is evicted even though its
        // queue entry sits behind b's stale one from the first insert.
        cache.get(&key("b"));
        cache.insert(key("d"), slint::Image::default(), half);
        assert!(cache.get(&key("b")).is_some(), "access refreshes recency");
        assert!(cache.get(&key("c")).is_none(), "stale queue entry skipped");
        assert!(cache.get(&key("d")).is_some());

        assert!(cache.get(&key("missing")).is_none());
    }

    #[test]
    fn compaction_rebuilds_the_queue_without_losing_recency() {
        let mut cache = MemoryImageCache::new();
        let quarter = cache.limit() / 4;
        let over_half = cache.limit() / 2 + 1;

        cache.insert(key("a"), slint::Image::default(), quarter);
        cache.insert(key("b"), slint::Image::default(), quarter);
        for _ in 0..40 {
            cache.get(&key("a"));
        }
        cache.compact_order();
        assert_eq!(cache.order.len(), cache.entries.len());
        // b has the smaller generation, so it is the eviction candidate again.
        assert_eq!(
            cache.order.front().map(|(key, _)| key.clone()),
            Some(key("b"))
        );

        cache.insert(key("c"), slint::Image::default(), over_half);
        assert!(
            cache.get(&key("b")).is_none(),
            "lru evicted after compaction"
        );
        assert!(
            cache.get(&key("a")).is_some(),
            "recency survived compaction"
        );
        assert!(cache.get(&key("c")).is_some());
    }

    #[test]
    fn repeated_accesses_keep_the_queue_bounded() {
        let mut cache = MemoryImageCache::new();
        cache.insert(key("a"), slint::Image::default(), 1024);
        for _ in 0..200 {
            cache.get(&key("a"));
        }
        // Every access appends; compaction must have kept the queue bounded.
        assert!(
            cache.order.len() <= 2 * cache.entries.len() + 64,
            "queue grew to {} for {} entries",
            cache.order.len(),
            cache.entries.len()
        );
        assert!(cache.get(&key("a")).is_some());
    }
}
