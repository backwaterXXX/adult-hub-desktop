//! Artwork thumbnails: resolver URLs, HTTP fetch, decode and the two caches.

/// Width the card grid asks for. Cards are a few hundred logical pixels wide,
/// so decoding full-resolution artwork for them only wastes CPU and RAM.
pub const CARD_ARTWORK_WIDTH: u32 = 480;

/// Width the details screen asks for: its poster fills a large panel.
pub const DETAIL_ARTWORK_WIDTH: u32 = 1280;

mod cache_disk;
mod cache_memory;
mod decode;
mod fetch;
mod resolver;

pub use cache_disk::{
    clear_cache, current_cache_size_bytes, format_cache_bytes, format_cache_limit,
    invalidate_cached_image, set_cache_limit_mb_async,
};
#[cfg(test)]
pub(crate) use cache_memory::{acquire_network_permit_for_test, network_permit_limit_for_test};
pub use cache_memory::{
    cached_memory_image, remember_artwork_image, set_low_ram_mode, take_artwork_stats,
};
pub use decode::DecodedArtwork;
pub use fetch::{
    ThumbnailFailure, fetch_and_cache_artwork, fetch_and_cache_artwork_revalidated, probe_image,
};
pub use resolver::{
    legacy_phash_thumbnail_url, phash_thumbnail_url, resolve_resolver_thumbnail_url,
    set_resolver_auth_token, set_resolver_base_url,
};

#[cfg(test)]
mod tests;

// The moved test module reaches the private helpers through `super::`.
#[cfg(test)]
pub(crate) use cache_disk::{
    cache_url_variants, discard_corrupt_cache_entry, url_to_cache_path_without_create,
    write_cache_atomically,
};
#[cfg(test)]
pub(crate) use decode::{
    decode_artwork, decode_dynamic_image, memory_cache_key, with_artwork_width,
};
#[cfg(test)]
pub(crate) use fetch::{
    conditional_headers, diagnostic_subject, is_non_image_content_type, is_resolver_origin_request,
    legacy_phash_fallback, retryable_image_status, send_image_request,
    should_revalidate_cached_artwork,
};
#[cfg(test)]
pub(crate) use resolver::resolve_resolver_thumbnail_url_at;
