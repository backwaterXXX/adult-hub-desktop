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

/// Artwork image kept in this process so returning to a screen does not decode
/// the same file again. Slint images are bound to the UI thread, so this lives
/// in a thread-local and is only consulted from card builders on that thread.
struct MemoryImageCache {
    entries: HashMap<(String, u32), (slint::Image, usize)>,
    order: VecDeque<(String, u32)>,
    total_bytes: usize,
}

impl MemoryImageCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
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

    fn get(&mut self, key: &(String, u32)) -> Option<slint::Image> {
        let image = self.entries.get(key).map(|(image, _)| image.clone());
        if image.is_some() {
            if let Some(position) = self.order.iter().position(|entry| entry == key) {
                if let Some(entry) = self.order.remove(position) {
                    self.order.push_back(entry);
                }
            }
        }
        image
    }

    fn insert(&mut self, key: (String, u32), image: slint::Image, bytes: usize) {
        if let Some((_, previous)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(previous);
        }
        if let Some(position) = self.order.iter().position(|entry| entry == &key) {
            self.order.remove(position);
        }
        self.entries.insert(key.clone(), (image, bytes));
        self.order.push_back(key);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        let limit = self.limit();
        while self.total_bytes > limit {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some((_, removed)) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed);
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
