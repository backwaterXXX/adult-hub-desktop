//! Artwork thumbnails: the request/outcome types, the shared in-flight cache,
//! the artwork-detail helpers and the re-exported batch and single-card entry
//! points. The fetch/refresh pipeline lives in `pipeline`, the home shelves in
//! `home` and the per-card state updates in `single`.
use crate::VideoCardData;
use slint::Model;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

mod home;
mod pipeline;
mod single;

pub(crate) use home::{refresh_home_thumbnails_async, retry_home_thumbnail_async};
pub(crate) use pipeline::{
    fetch_card_thumbnail, fetch_card_thumbnail_sized, refresh_catalog_thumbnails_async,
    refresh_channel_thumbnails_async,
};
pub(crate) use single::retry_thumbnail_async;

pub const THUMBNAIL_BATCH_SIZE: usize = 4;
/// Bounded recovery attempts for transient artwork failures (timeouts, 429,
/// 5xx). Runs on the thumbnail worker thread, never on the UI thread.
const THUMBNAIL_RETRY_ROUNDS: usize = 2;
const THUMBNAIL_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone)]
pub struct ThumbnailRequest {
    pub id: String,
    pub primary_url: String,
    pub fallback_url: String,
    pub alternate_url: String,
    pub provider: String,
    pub progress: f32,
}

#[derive(Clone)]
pub struct FetchedThumbnail {
    pub url: String,
    pub artwork: crate::thumbnails::DecodedArtwork,
}

/// A card artwork fetch result plus whether every attempt that failed did so
/// transiently. Transient failures qualify for bounded background retries;
/// permanent ones (missing data, 401/403/404, undecodable bodies) do not.
#[derive(Clone)]
pub struct CardFetchOutcome {
    pub thumbnail: Option<FetchedThumbnail>,
    pub transient: bool,
}

struct ThumbnailFlight {
    result: Mutex<Option<CardFetchOutcome>>,
    completed: Condvar,
}

static THUMBNAIL_FLIGHTS: OnceLock<Mutex<HashMap<String, Arc<ThumbnailFlight>>>> = OnceLock::new();

fn thumbnail_flight_key(request: &ThumbnailRequest, token: Option<&str>, max_width: u32) -> String {
    let mut key_context = ring::digest::Context::new(&ring::digest::SHA256);
    for value in [
        request.id.as_str(),
        request.primary_url.as_str(),
        request.fallback_url.as_str(),
        request.alternate_url.as_str(),
        request.provider.as_str(),
    ] {
        key_context.update(value.as_bytes());
        key_context.update(&[0]);
    }
    key_context.update(&request.progress.to_bits().to_le_bytes());
    key_context.update(&max_width.to_le_bytes());
    if let Some(token) = token {
        let token_digest = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
        key_context.update(token_digest.as_ref());
    }
    key_context
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
}

impl From<&VideoCardData> for ThumbnailRequest {
    fn from(card: &VideoCardData) -> Self {
        Self {
            id: card.id.to_string(),
            primary_url: card.thumbnail_url.to_string(),
            fallback_url: card.fallback_thumbnail_url.to_string(),
            alternate_url: card.alternate_thumbnail_url.to_string(),
            provider: card.provider.to_string(),
            progress: card.progress,
        }
    }
}

pub(crate) fn thumbnail_request_matches_card(
    request: &ThumbnailRequest,
    card: &VideoCardData,
) -> bool {
    if card.id != request.id || card.provider != request.provider {
        return false;
    }
    // Compare the three URL slots without allocating: this runs for every
    // row while thumbnails arrive.
    fn sorted(urls: [&str; 3]) -> [&str; 3] {
        let mut urls = urls;
        urls.sort_unstable();
        urls
    }
    sorted([
        request.primary_url.as_str(),
        request.fallback_url.as_str(),
        request.alternate_url.as_str(),
    ]) == sorted([
        card.thumbnail_url.as_str(),
        card.fallback_thumbnail_url.as_str(),
        card.alternate_thumbnail_url.as_str(),
    ])
}

pub(crate) fn card_index_by_request(
    model: &slint::ModelRc<VideoCardData>,
    request: &ThumbnailRequest,
) -> Option<usize> {
    (0..model.row_count()).find(|index| {
        model
            .row_data(*index)
            .is_some_and(|card| thumbnail_request_matches_card(request, &card))
    })
}

fn thumbnail_generation_is_current(generation: &AtomicU64, request_id: u64) -> bool {
    generation.load(Ordering::SeqCst) == request_id
}

pub(crate) fn no_thumbnail_state(has_source_url: bool) -> &'static str {
    if has_source_url { "failed" } else { "missing" }
}

fn invalidate_thumbnail_request_cache(request: &ThumbnailRequest) {
    for url in [
        request.primary_url.as_str(),
        request.fallback_url.as_str(),
        request.alternate_url.as_str(),
    ] {
        crate::thumbnails::invalidate_cached_image(url);
    }
}

fn attempt_image_url(
    candidate: &str,
    token: Option<&str>,
    transient: &mut bool,
    max_width: u32,
) -> Option<(String, crate::thumbnails::DecodedArtwork)> {
    match crate::thumbnails::fetch_and_cache_artwork(candidate, token, max_width) {
        Ok(artwork) => Some((candidate.to_owned(), artwork)),
        Err(failure) => {
            *transient = *transient || failure.is_transient();
            None
        }
    }
}

fn ensure_thumbnail_variant_detail(
    url: &str,
    token: Option<&str>,
    max_width: u32,
) -> (Option<(String, crate::thumbnails::DecodedArtwork)>, bool) {
    let mut transient = false;
    if let Some(found) = attempt_image_url(url, token, &mut transient, max_width) {
        return (Some(found), transient);
    }
    let tagged_failed_transient = transient;
    // An ImageTags entry that no longer matches the stored artwork 404s on the
    // tagged URL but answers on the same URL without the tag.
    transient = false;
    let mut untagged_found = None;
    if let Some(candidate) = untagged_image_url(url) {
        untagged_found = attempt_image_url(&candidate, token, &mut transient, max_width);
    }
    match untagged_found {
        Some(found) => (Some(found), transient),
        None => (None, transient || tagged_failed_transient),
    }
}

pub(crate) fn untagged_image_url(url: &str) -> Option<String> {
    let mut untagged = url::Url::parse(url).ok()?;
    let params = untagged
        .query_pairs()
        .filter(|(key, _)| key != "tag")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    if params.len() == untagged.query_pairs().count() {
        return None;
    }
    untagged.set_query(None);
    if !params.is_empty() {
        untagged.query_pairs_mut().extend_pairs(params);
    }
    Some(untagged.to_string())
}

fn indexed_backdrop_url(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    let segments = parsed
        .path_segments()?
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let images_index = segments
        .iter()
        .rposition(|segment| segment.eq_ignore_ascii_case("Images"))?;
    if segments
        .get(images_index + 1)?
        .eq_ignore_ascii_case("Backdrop")
        && images_index + 2 == segments.len()
    {
        parsed.path_segments_mut().ok()?.push("0");
        Some(parsed.to_string())
    } else {
        None
    }
}

fn ensure_thumbnail_detail(
    url: &str,
    token: Option<&str>,
    max_width: u32,
) -> (Option<(String, crate::thumbnails::DecodedArtwork)>, bool) {
    if url.is_empty() {
        return (None, false);
    }
    let (found, transient) = ensure_thumbnail_variant_detail(url, token, max_width);
    if found.is_some() {
        return (found, false);
    }
    match indexed_backdrop_url(url) {
        Some(indexed) => {
            let (indexed_found, indexed_transient) =
                ensure_thumbnail_variant_detail(&indexed, token, max_width);
            if indexed_found.is_some() {
                (indexed_found, false)
            } else {
                (None, indexed_transient || transient)
            }
        }
        None => (None, transient),
    }
}

fn thumbnail_url_signature(urls: [&str; 3]) -> String {
    let mut parts = urls
        .into_iter()
        .filter(|url| !url.is_empty())
        .collect::<Vec<_>>();
    parts.sort_unstable();
    parts.dedup();
    parts.join("\u{1}")
}

fn card_thumbnail_key(card: &VideoCardData) -> String {
    format!(
        "{}\u{2}{}\u{2}{}",
        card.id,
        card.provider,
        thumbnail_url_signature([
            card.thumbnail_url.as_str(),
            card.fallback_thumbnail_url.as_str(),
            card.alternate_thumbnail_url.as_str(),
        ])
    )
}

fn request_thumbnail_key(request: &ThumbnailRequest) -> String {
    format!(
        "{}\u{2}{}\u{2}{}",
        request.id,
        request.provider,
        thumbnail_url_signature([
            request.primary_url.as_str(),
            request.fallback_url.as_str(),
            request.alternate_url.as_str(),
        ])
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn card(id: &str, title: &str) -> VideoCardData {
        VideoCardData {
            id: id.into(),
            title: title.into(),
            genre: String::new().into(),
            duration: String::new().into(),
            year: String::new().into(),
            is_played: false,
            provider: "telegram".into(),
            is_favorite: false,
            studio: String::new().into(),
            progress: 0.0,
            has_thumbnail: false,
            thumbnail_state: "not-requested".into(),
            thumbnail: slint::Image::default(),
            card_index: 0,
            thumbnail_url: String::new().into(),
            fallback_thumbnail_url: String::new().into(),
            alternate_thumbnail_url: String::new().into(),
        }
    }

    #[test]
    fn failed_and_missing_thumbnail_states_are_distinct() {
        assert_eq!(no_thumbnail_state(true), "failed");
        assert_eq!(no_thumbnail_state(false), "missing");
    }

    #[test]
    fn timeout_or_cancelled_request_with_a_known_source_is_not_missing() {
        assert_eq!(no_thumbnail_state(true), "failed");
        assert_eq!(no_thumbnail_state(false), "missing");
    }

    #[test]
    fn cancelled_generation_is_not_current_for_later_batches() {
        let generation = AtomicU64::new(7);
        assert!(thumbnail_generation_is_current(&generation, 7));
        generation.store(8, Ordering::SeqCst);
        assert!(!thumbnail_generation_is_current(&generation, 7));
    }

    #[test]
    fn stale_thumbnail_results_are_matched_by_id_after_reordering() {
        let model: slint::ModelRc<VideoCardData> = Rc::new(slint::VecModel::from(vec![
            card("item-b", "B"),
            card("item-a", "A"),
        ]))
        .into();
        let request = ThumbnailRequest::from(&card("item-a", "A"));
        assert_eq!(card_index_by_request(&model, &request), Some(1));
        let missing_request = ThumbnailRequest::from(&card("removed-item", "Missing"));
        assert_eq!(card_index_by_request(&model, &missing_request), None);
    }

    #[test]
    fn stale_thumbnail_result_is_rejected_when_same_id_now_has_another_source() {
        let mut original = card("same-id", "Original");
        original.thumbnail_url = "https://resolver.example/image/one".into();
        let request = ThumbnailRequest::from(&original);

        let mut replacement = card("same-id", "Replacement");
        replacement.thumbnail_url = "https://resolver.example/image/two".into();
        let model: slint::ModelRc<VideoCardData> =
            Rc::new(slint::VecModel::from(vec![replacement])).into();

        assert_eq!(card_index_by_request(&model, &request), None);
    }

    #[test]
    fn request_deduplication_key_is_stable_but_separated_by_credentials() {
        let mut request = ThumbnailRequest::from(&card("telegram:chan:1", "Video"));
        request.primary_url = "https://resolver.example/admin/thumb?id=anonymous".into();
        let first = thumbnail_flight_key(&request, Some("token-one"), 480);
        assert_eq!(
            first,
            thumbnail_flight_key(&request, Some("token-one"), 480)
        );
        assert_ne!(
            first,
            thumbnail_flight_key(&request, Some("token-two"), 480)
        );
        assert_ne!(first, thumbnail_flight_key(&request, None, 480));
        assert_ne!(
            first,
            thumbnail_flight_key(&request, Some("token-one"), 1280)
        );
    }

    #[test]
    fn thumbnail_downloads_are_globally_bounded() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let limit = crate::thumbnails::network_permit_limit_for_test();
        let active = AtomicUsize::new(0);
        let highest = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..(limit * 3) {
                let active = &active;
                let highest = &highest;
                scope.spawn(move || {
                    let _permit = crate::thumbnails::acquire_network_permit_for_test().unwrap();
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    highest.fetch_max(current, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(10));
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert!(highest.load(Ordering::SeqCst) <= limit);
    }
}
