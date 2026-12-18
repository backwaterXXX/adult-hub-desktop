//! On-disk artwork cache: locations, pruning and atomic writes.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::UNIX_EPOCH;

use super::cache_memory::STAT_CACHE_HITS;
use super::decode::{DecodedArtwork, decode_artwork, encode_cache_jpeg, with_artwork_width};
use super::fetch::diagnostic_subject;
use super::{CARD_ARTWORK_WIDTH, DETAIL_ARTWORK_WIDTH};

const DEFAULT_CACHE_LIMIT_MB: usize = 256;

/// How many stored images trigger a prune check at the latest.
const PRUNE_EVERY_STORES: usize = 64;

static CACHE_LIMIT_MB: AtomicUsize = AtomicUsize::new(DEFAULT_CACHE_LIMIT_MB);

/// Bytes currently in the cache dir, maintained in memory as images are
/// written and removed; every prune re-syncs it with a directory scan. Zero
/// until the first prune of the session, so the first store always scans once.
static CACHE_SIZE_BYTES: AtomicU64 = AtomicU64::new(0);

static STORES_SINCE_PRUNE: AtomicUsize = AtomicUsize::new(0);

static PRUNE_SYNCED: AtomicBool = AtomicBool::new(false);

static CACHE_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Configure the persistent image cache. A zero limit keeps images in memory
/// for the current view and does not retain them on disk.
pub fn set_cache_limit_mb(limit_mb: usize) {
    let Ok(_guard) = CACHE_WRITE_LOCK.lock() else {
        return;
    };
    CACHE_LIMIT_MB.store(limit_mb, Ordering::Relaxed);
    if limit_mb == 0 {
        clear_cache_files();
    } else {
        prune_cache(limit_mb.saturating_mul(1024 * 1024), None);
    }
}

pub fn set_cache_limit_mb_async(limit_mb: usize) {
    std::thread::spawn(move || {
        set_cache_limit_mb(limit_mb);
    });
}

pub fn current_cache_size_bytes() -> u64 {
    let dir = cache_dir_path();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

pub fn format_cache_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Render a configured cache limit exactly as it is stored.
///
/// The label used to integer-divide by 1024, so a custom 1536 MB limit read
/// back as "1 GB" after a restart and looked like the value had been lost even
/// though the setting was persisted correctly.
pub fn format_cache_limit(megabytes: i32) -> String {
    if megabytes <= 0 {
        return "Off (RAM only)".to_string();
    }
    if megabytes < 1024 {
        return format!("{megabytes} MB");
    }
    let gigabytes = megabytes as f64 / 1024.0;
    if (gigabytes - gigabytes.round()).abs() < 0.05 {
        format!("{} GB", gigabytes.round() as i32)
    } else {
        format!("{gigabytes:.1} GB")
    }
}

/// Remove every persisted thumbnail while preserving the configured cache limit.
pub fn clear_cache() {
    let Ok(_guard) = CACHE_WRITE_LOCK.lock() else {
        return;
    };
    clear_cache_files();
}

/// Remove the exact image cache entries used for a card before an explicit
/// retry. The server may serve a tagged image URL and an untagged fallback.
pub fn invalidate_cached_image(url: &str) {
    let Ok(_guard) = CACHE_WRITE_LOCK.lock() else {
        return;
    };
    for variant in cache_url_variants(url) {
        let path = url_to_cache_path_without_create(&variant);
        remove_cached_file(&path);
        // Fetches store the resolver derivative keyed by the `w` URL.
        for width in [CARD_ARTWORK_WIDTH, DETAIL_ARTWORK_WIDTH] {
            let widened = with_artwork_width(&variant, width);
            if widened != variant {
                remove_cached_file(&url_to_cache_path_without_create(&widened));
            }
        }
    }
}

/// Deletes one cache entry and keeps the in-memory size accounting honest.
fn remove_cached_file(path: &std::path::Path) {
    let size = std::fs::metadata(path).map(|meta| meta.len()).ok();
    if std::fs::remove_file(path).is_ok() {
        if let Some(size) = size {
            CACHE_SIZE_BYTES.fetch_sub(
                size.min(CACHE_SIZE_BYTES.load(Ordering::Relaxed)),
                Ordering::Relaxed,
            );
        }
    }
}

pub(crate) fn cache_url_variants(url: &str) -> Vec<String> {
    let url = url.trim();
    if url.is_empty() {
        return Vec::new();
    }
    let mut variants = vec![url.to_owned()];
    if let Ok(mut parsed) = url::Url::parse(url) {
        let original_query_count = parsed.query_pairs().count();
        let params = parsed
            .query_pairs()
            .filter(|(key, _)| key != "tag")
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        if params.len() != original_query_count {
            parsed.set_query(None);
            if !params.is_empty() {
                parsed.query_pairs_mut().extend_pairs(params);
            }
            variants.push(parsed.to_string());
        }
    }
    variants
}

pub fn cache_dir() -> PathBuf {
    let dir = cache_dir_path();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn cache_dir_path() -> PathBuf {
    #[cfg(windows)]
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local_app_data)
            .join("AdultHubDesktop")
            .join("cache")
            .join("thumbnails");
    }

    #[cfg(not(windows))]
    {
        if let Some(xdg_cache_home) = std::env::var_os("XDG_CACHE_HOME") {
            return PathBuf::from(xdg_cache_home)
                .join("adult-hub-desktop")
                .join("thumbnails");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".cache")
                .join("adult-hub-desktop")
                .join("thumbnails");
        }
    }

    adult_hub_storage::default_db_path()
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("cache")
        .join("thumbnails")
}

fn clear_cache_files() {
    let dir = cache_dir();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    CACHE_SIZE_BYTES.store(0, Ordering::Relaxed);
    STORES_SINCE_PRUNE.store(0, Ordering::Relaxed);
    PRUNE_SYNCED.store(true, Ordering::Relaxed);
}

fn prune_cache(limit_bytes: usize, keep: Option<&std::path::PathBuf>) {
    let dir = cache_dir();
    let Ok(entries) = std::fs::read_dir(dir) else {
        // Nothing on disk: the accounting is a settled zero.
        CACHE_SIZE_BYTES.store(0, Ordering::Relaxed);
        STORES_SINCE_PRUNE.store(0, Ordering::Relaxed);
        PRUNE_SYNCED.store(true, Ordering::Relaxed);
        return;
    };

    let mut files = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            Some((
                path,
                metadata.len() as usize,
                metadata.modified().unwrap_or(UNIX_EPOCH),
            ))
        })
        .collect::<Vec<_>>();
    let mut total = files.iter().map(|(_, size, _)| *size).sum::<usize>();
    if total > limit_bytes {
        files.sort_by_key(|(_, _, modified)| *modified);
        for (path, size, _) in files {
            if total <= limit_bytes {
                break;
            }
            if keep.is_some_and(|keep| keep == &path) {
                continue;
            }
            if std::fs::remove_file(path).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
    // One scan maintains the in-memory accounting instead of rescanning the
    // directory on every stored image.
    CACHE_SIZE_BYTES.store(total as u64, Ordering::Relaxed);
    STORES_SINCE_PRUNE.store(0, Ordering::Relaxed);
    PRUNE_SYNCED.store(true, Ordering::Relaxed);
}

pub fn url_to_cache_path(url: &str) -> PathBuf {
    let hash = ring::digest::digest(&ring::digest::SHA256, url.as_bytes());
    let hex: String = hash.as_ref().iter().map(|b| format!("{:02x}", b)).collect();
    cache_dir().join(format!("{hex}.jpg"))
}

pub(crate) fn url_to_cache_path_without_create(url: &str) -> PathBuf {
    let hash = ring::digest::digest(&ring::digest::SHA256, url.as_bytes());
    let hex: String = hash
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    cache_dir_path().join(format!("{hex}.jpg"))
}

/// Persist a cache entry via a temporary file and a rename. A direct
/// `fs::write` that is interrupted (disk full, crash) leaves a half-written
/// PNG that still decodes into a damaged picture — the "corrupt thumbnail"
/// reports — and that entry then survives every later load instead of being
/// re-fetched.
pub(crate) fn write_cache_atomically(path: &std::path::Path, bytes: &[u8]) -> bool {
    let temp_path = cache_temp_path(path);
    if std::fs::write(&temp_path, bytes).is_err() {
        let _ = std::fs::remove_file(&temp_path);
        return false;
    }
    if std::fs::rename(&temp_path, path).is_err() {
        let _ = std::fs::remove_file(&temp_path);
        return false;
    }
    true
}

fn cache_temp_path(path: &std::path::Path) -> PathBuf {
    static TEMP_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".into());
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!("{name}.{}.{sequence}.tmp", std::process::id()))
}

pub(crate) fn discard_corrupt_cache_entry(url: &str, path: &std::path::Path) {
    let removed = CACHE_WRITE_LOCK.lock().ok().is_some_and(|_guard| {
        let size = std::fs::metadata(path).map(|meta| meta.len()).ok();
        std::fs::remove_file(path)
            .map(|()| {
                if let Some(size) = size {
                    CACHE_SIZE_BYTES.fetch_sub(
                        size.min(CACHE_SIZE_BYTES.load(Ordering::Relaxed)),
                        Ordering::Relaxed,
                    );
                }
            })
            .is_ok()
    });
    crate::diagnostics::GLOBAL_LOG.w(
        "Thumbnail",
        &format!(
            "{}: cached image failed decoding{}",
            diagnostic_subject(url),
            if removed {
                " and the corrupt entry was removed"
            } else {
                ""
            }
        ),
    );
}

pub(crate) fn store_cached_artwork(url: &str, image: &image::RgbaImage) {
    let Ok(_guard) = CACHE_WRITE_LOCK.lock() else {
        return;
    };
    let limit_mb = CACHE_LIMIT_MB.load(Ordering::Relaxed);
    if limit_mb == 0 {
        return;
    }
    let Some(encoded) = encode_cache_jpeg(image) else {
        return;
    };
    let limit_bytes = limit_mb.saturating_mul(1024 * 1024);
    if encoded.len() > limit_bytes {
        return;
    }
    let path = url_to_cache_path(url);
    if !write_cache_atomically(&path, &encoded) {
        return;
    }
    CACHE_SIZE_BYTES.fetch_add(encoded.len() as u64, Ordering::Relaxed);
    let stores = STORES_SINCE_PRUNE.fetch_add(1, Ordering::Relaxed) + 1;
    // Pruning is amortised: on the first store of the session (which resyncs
    // the accounting with the directory), when the accounting crosses the
    // limit, or every PRUNE_EVERY_STORES writes. The previous code scanned the
    // whole cache directory twice per stored image.
    let over_limit = CACHE_SIZE_BYTES.load(Ordering::Relaxed) > limit_bytes as u64;
    if !PRUNE_SYNCED.load(Ordering::Relaxed) || over_limit || stores >= PRUNE_EVERY_STORES {
        prune_cache(limit_bytes, Some(&path));
    }
}

/// Age of a cached image file, used to decide whether artwork should be
/// revalidated with the server. `None` when nothing is cached for this URL.
pub(crate) fn cached_entry_age(url: &str) -> Option<std::time::Duration> {
    let path = url_to_cache_path_without_create(url);
    let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
    std::time::SystemTime::now().duration_since(modified).ok()
}

pub(crate) fn load_cached_artwork(url: &str, max_width: u32) -> Option<DecodedArtwork> {
    let path = url_to_cache_path_without_create(url);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            crate::diagnostics::GLOBAL_LOG.w(
                "Thumbnail",
                &format!(
                    "{}: cached image could not be read ({})",
                    diagnostic_subject(url),
                    error.kind()
                ),
            );
            return None;
        }
    };
    match decode_artwork(&bytes, max_width) {
        Some(artwork) => {
            STAT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            Some(artwork)
        }
        None => {
            discard_corrupt_cache_entry(url, &path);
            None
        }
    }
}
